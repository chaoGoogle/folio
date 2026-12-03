//! High-fidelity layout conversion adapter powered by ONLYOFFICE `x2t` + native fallbacks:
//! Priority order for PDF -> Word (.docx):
//! 1. On-demand ONLYOFFICE `x2t` C++ universal converter (`x2t.exe` / `x2t`)
//! 2. Windows Microsoft Word COM native PDF reflow (`Word.Application` -> `wdFormatXMLDocument = 16`)
//! 3. Local LibreOffice Writer PDF Import (`--infilter="writer_pdf_import" --convert-to docx`)
//! 4. Pure-Rust Layout + Image + Style Engine (`crate::pdf_to_docx`, 100% offline zero-dep)
//!
//! Also provides ONLYOFFICE `x2t` adapters for:
//! - OFD -> PDF (`x2t_ofd_to_pdf`)
//! - PDF -> PNG / JPG / Long Image (`x2t_pdf_to_images`)

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use image::{GenericImage, GenericImageView, ImageFormat, RgbaImage};
use serde::{Deserialize, Serialize};

use crate::error::ConvertError;
use crate::ofd_to_pdf::OfdToPdfResult;
use crate::pdf_to_docx::{pdf_to_docx, PdfToDocxOptions};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PdfToDocxEngine {
    OnlyOfficeX2t,
    WordCom,
    LibreOfficeWriterImport,
    RustTextFallback,
}

impl PdfToDocxEngine {
    /// 执行 `display label` 内部处理逻辑（所属模块：`high_fidelity`）。
    pub fn display_label(&self) -> &'static str {
        match self {
            PdfToDocxEngine::OnlyOfficeX2t => "ONLYOFFICE x2t 全能排版引擎",
            PdfToDocxEngine::WordCom => "Microsoft Word 原生 PDF 重排引擎",
            PdfToDocxEngine::LibreOfficeWriterImport => "LibreOffice Writer 排版引擎",
            PdfToDocxEngine::RustTextFallback => "Folio 内置排版引擎（纯 Rust 图文样式保留）",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HighFidelityDocxResult {
    pub output_path: PathBuf,
    pub engine_used: PdfToDocxEngine,
    pub file_size_bytes: u64,
    #[serde(default)]
    pub page_count: usize,
    #[serde(default)]
    pub images_extracted: usize,
}

/// 去除 `verbatim prefix`（所属模块：`high_fidelity`）。
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

/// 查找 `soffice`（所属模块：`high_fidelity`）。
fn find_soffice() -> Option<PathBuf> {
    for info in crate::engine::detect_available_engines() {
        if info.engine == crate::engine::ConvertEngine::LibreOffice && info.available {
            if let Some(p) = info.executable_path {
                return Some(p);
            }
        }
    }
    None
}

/// 执行 `path to file uri` 内部处理逻辑（所属模块：`high_fidelity`）。
fn path_to_file_uri(path: &Path) -> String {
    let normalized = path.to_string_lossy().replace('\\', "/");
    if normalized.starts_with('/') {
        format!("file://{normalized}")
    } else {
        format!("file:///{normalized}")
    }
}

/// 执行 `xml escape` 内部处理逻辑（所属模块：`high_fidelity`）。
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// 构建 `x2t command`（所属模块：`high_fidelity`）。
fn build_x2t_command(x2t_bin: &Path) -> Command {
    let mut cmd = Command::new(x2t_bin);
    if let Some(dir) = x2t_bin.parent() {
        cmd.current_dir(dir);
        #[cfg(target_os = "linux")]
        {
            let existing = std::env::var("LD_LIBRARY_PATH").unwrap_or_default();
            let new_val = if existing.is_empty() {
                dir.to_string_lossy().to_string()
            } else {
                format!("{}:{}", dir.to_string_lossy(), existing)
            };
            cmd.env("LD_LIBRARY_PATH", new_val);
        }
        #[cfg(target_os = "macos")]
        {
            let existing = std::env::var("DYLD_LIBRARY_PATH").unwrap_or_default();
            let new_val = if existing.is_empty() {
                dir.to_string_lossy().to_string()
            } else {
                format!("{}:{}", dir.to_string_lossy(), existing)
            };
            cmd.env("DYLD_LIBRARY_PATH", new_val);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
            let existing = std::env::var("PATH").unwrap_or_default();
            cmd.env("PATH", format!("{};{}", dir.to_string_lossy(), existing));
        }
    } else {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
    }
    cmd
}

/// 查找 `x2t cli`（所属模块：`high_fidelity`）。
fn find_x2t_cli() -> Option<PathBuf> {
    if let Ok(env_bin) = std::env::var("FOLIO_X2T_BIN") {
        let p = PathBuf::from(env_bin.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// 执行 `x2t pair`（所属模块：`high_fidelity`）。
fn run_x2t_pair(x2t_bin: &Path, input: &Path, output: &Path) -> Result<(), ConvertError> {
    let in_abs = strip_verbatim_prefix(fs::canonicalize(input).unwrap_or_else(|_| input.to_path_buf()));
    let out_abs = if output.is_absolute() {
        strip_verbatim_prefix(output.to_path_buf())
    } else {
        strip_verbatim_prefix(
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(output),
        )
    };
    if let Some(parent) = out_abs.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let mut cmd = build_x2t_command(x2t_bin);
    cmd.arg(&in_abs).arg(&out_abs);
    let out = cmd.output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let detail = stderr
            .lines()
            .chain(stdout.lines())
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("x2t 进程非零退出");
        return Err(ConvertError::PdfError(format!(
            "ONLYOFFICE x2t 转换失败 (code={:?})：{}",
            out.status.code(),
            detail
        )));
    }
    Ok(())
}

/// 执行 `try word com pdf to docx` 内部处理逻辑（所属模块：`high_fidelity`）。
#[cfg(windows)]
fn try_word_com_pdf_to_docx(input: &Path, output: &Path) -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let has_word = crate::engine::detect_available_engines()
        .iter()
        .any(|e| e.engine == crate::engine::ConvertEngine::WordCom && e.available);
    if !has_word {
        return false;
    }

    let in_abs = strip_verbatim_prefix(fs::canonicalize(input).unwrap_or_else(|_| input.to_path_buf()));
    let out_abs = if output.is_absolute() {
        strip_verbatim_prefix(output.to_path_buf())
    } else {
        strip_verbatim_prefix(
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(output),
        )
    };
    let in_str = in_abs.to_string_lossy().replace('\'', "''");
    let out_str = out_abs.to_string_lossy().replace('\'', "''");

    let script = format!(
        "$ErrorActionPreference = 'Stop'; \
         $word = New-Object -ComObject Word.Application; \
         $word.Visible = $false; \
         $word.DisplayAlerts = 0; \
         try {{ \
           $doc = $word.Documents.Open('{in_str}', $false, $true); \
           $doc.SaveAs2('{out_str}', 16); \
           $doc.Close($false); \
         }} finally {{ \
           $word.Quit(); \
         }}"
    );

    let status = Command::new("powershell.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .status();

    status.map(|s| s.success()).unwrap_or(false)
        && output.exists()
        && fs::metadata(output).map(|m| m.len() > 500).unwrap_or(false)
}

/// 执行 `try word com pdf to docx` 内部处理逻辑（所属模块：`high_fidelity`）。
#[cfg(not(windows))]
fn try_word_com_pdf_to_docx(_input: &Path, _output: &Path) -> bool {
    false
}

/// 统计 `docx media images`（所属模块：`high_fidelity`）。
fn count_docx_media_images(docx_path: &Path) -> usize {
    let Ok(f) = fs::File::open(docx_path) else {
        return 0;
    };
    let Ok(mut z) = zip::ZipArchive::new(f) else {
        return 0;
    };
    let mut count = 0;
    for i in 0..z.len() {
        if let Ok(entry) = z.by_index(i) {
            if entry
                .name()
                .map(|n| n.starts_with("word/media/"))
                .unwrap_or(false)
            {
                count += 1;
            }
        }
    }
    count
}

/// 统计 `pdf pages`（所属模块：`high_fidelity`）。
fn count_pdf_pages(pdf_path: &Path) -> usize {
    lopdf::Document::load(pdf_path)
        .map(|d| d.get_pages().len())
        .unwrap_or(1)
}

/// Strictly validate that a generated `.docx` is a valid ZIP OOXML archive containing
/// `[Content_Types].xml` and `word/document.xml` (prevents false positives).
/// 判断是否 `valid docx archive`（所属模块：`high_fidelity`）。
pub fn is_valid_docx_archive(path: &Path) -> bool {
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let Ok(mut z) = zip::ZipArchive::new(file) else {
        return false;
    };
    let has_ct = z.by_name("[Content_Types].xml").is_ok();
    let has_doc = z
        .by_name("word/document.xml")
        .map(|e| e.size() > 80)
        .unwrap_or(false);
    has_ct && has_doc
}

/// Convert PDF to Word (.docx) using the highest-fidelity local engine available.
/// 执行 `pdf to docx high fidelity` 内部处理逻辑（所属模块：`high_fidelity`）。
pub fn pdf_to_docx_high_fidelity(
    input: &Path,
    output: &Path,
) -> Result<HighFidelityDocxResult, ConvertError> {
    pdf_to_docx_high_fidelity_with_cli(input, output, None)
}

/// Convert PDF to Word (.docx), optionally preferring an on-demand downloaded ONLYOFFICE `x2t` binary.
/// 执行 `pdf to docx high fidelity with cli` 内部处理逻辑（所属模块：`high_fidelity`）。
pub fn pdf_to_docx_high_fidelity_with_cli(
    input: &Path,
    output: &Path,
    preferred_x2t_bin: Option<&Path>,
) -> Result<HighFidelityDocxResult, ConvertError> {
    if !input.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("file not found: {}", input.display()),
        )
        .into());
    }
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let page_count = count_pdf_pages(input);

    // 1. Try ONLYOFFICE x2t C++ converter first (if installed)
    let x2t_opt = preferred_x2t_bin
        .filter(|p| p.is_file())
        .map(|p| p.to_path_buf())
        .or_else(find_x2t_cli);
    if let Some(x2t_bin) = x2t_opt {
        if run_x2t_pair(&x2t_bin, input, output).is_ok() && is_valid_docx_archive(output) {
            return Ok(HighFidelityDocxResult {
                output_path: output.to_path_buf(),
                engine_used: PdfToDocxEngine::OnlyOfficeX2t,
                file_size_bytes: fs::metadata(output)?.len(),
                page_count,
                images_extracted: count_docx_media_images(output),
            });
        } else {
            let _ = fs::remove_file(output);
        }
    }

    // 2. Try Microsoft Word COM native PDF reflow on Windows
    if try_word_com_pdf_to_docx(input, output) && is_valid_docx_archive(output) {
        return Ok(HighFidelityDocxResult {
            output_path: output.to_path_buf(),
            engine_used: PdfToDocxEngine::WordCom,
            file_size_bytes: fs::metadata(output)?.len(),
            page_count,
            images_extracted: count_docx_media_images(output),
        });
    }

    // 3. Try LibreOffice Writer PDF Import
    if let Some(soffice) = find_soffice() {
        if let (Ok(tmp_profile), Ok(tmp_out_dir)) = (
            tempfile::Builder::new().prefix("lo_hf_prof_").tempdir(),
            tempfile::Builder::new().prefix("lo_hf_out_").tempdir(),
        ) {
            let mut cmd = Command::new(soffice);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let status = cmd
                .arg(format!(
                    "-env:UserInstallation={}",
                    path_to_file_uri(tmp_profile.path())
                ))
                .arg("--headless")
                .arg("--nologo")
                .arg("--nofirststartwizard")
                .arg("--infilter=writer_pdf_import")
                .arg("--convert-to")
                .arg("docx")
                .arg("--outdir")
                .arg(tmp_out_dir.path())
                .arg(input)
                .env("HOME", std::env::temp_dir())
                .status();

            let stem = input
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("output");
            let generated = tmp_out_dir.path().join(format!("{stem}.docx"));
            let ok = status.map(|s| s.success()).unwrap_or(false) && is_valid_docx_archive(&generated);
            if ok {
                fs::copy(&generated, output)?;
                return Ok(HighFidelityDocxResult {
                    output_path: output.to_path_buf(),
                    engine_used: PdfToDocxEngine::LibreOfficeWriterImport,
                    file_size_bytes: fs::metadata(output)?.len(),
                    page_count,
                    images_extracted: count_docx_media_images(output),
                });
            }
        }
    }

    // 4. Built-in Pure-Rust Layout + Image + Style Engine (100% offline)
    let res = pdf_to_docx(input, output, &PdfToDocxOptions::default())?;
    Ok(HighFidelityDocxResult {
        output_path: res.output_path,
        engine_used: PdfToDocxEngine::RustTextFallback,
        file_size_bytes: res.file_size_bytes,
        page_count: res.page_count,
        images_extracted: res.images_extracted,
    })
}

/// Convert PDF to Word (.docx) with an explicit engine mode:
/// `"auto"` | `"x2t"` | `"word_com"` | `"libreoffice"` | `"rust"`
/// 执行 `pdf to docx with engine` 内部处理逻辑（所属模块：`high_fidelity`）。
pub fn pdf_to_docx_with_engine(
    input: &Path,
    output: &Path,
    engine_mode: &str,
    preferred_x2t_bin: Option<&Path>,
) -> Result<HighFidelityDocxResult, ConvertError> {
    let mode = engine_mode.trim().to_ascii_lowercase();
    if mode.is_empty() || mode == "auto" {
        return pdf_to_docx_high_fidelity_with_cli(input, output, preferred_x2t_bin);
    }

    if !input.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("file not found: {}", input.display()),
        )
        .into());
    }
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let page_count = count_pdf_pages(input);

    match mode.as_str() {
        "x2t" => {
            let x2t_bin = preferred_x2t_bin
                .filter(|p| p.is_file())
                .map(|p| p.to_path_buf())
                .or_else(find_x2t_cli)
                .ok_or_else(|| {
                    ConvertError::PdfError(
                        "未检测到 ONLYOFFICE x2t 插件，请先在「设置 → 按需插件管理」中下载".to_string(),
                    )
                })?;
            run_x2t_pair(&x2t_bin, input, output)?;
            if is_valid_docx_archive(output) {
                Ok(HighFidelityDocxResult {
                    output_path: output.to_path_buf(),
                    engine_used: PdfToDocxEngine::OnlyOfficeX2t,
                    file_size_bytes: fs::metadata(output)?.len(),
                    page_count,
                    images_extracted: count_docx_media_images(output),
                })
            } else {
                let _ = fs::remove_file(output);
                Err(ConvertError::PdfError(
                    "ONLYOFFICE x2t 转换输出的 .docx 校验失败".to_string(),
                ))
            }
        }
        "word_com" => {
            if try_word_com_pdf_to_docx(input, output) && is_valid_docx_archive(output) {
                Ok(HighFidelityDocxResult {
                    output_path: output.to_path_buf(),
                    engine_used: PdfToDocxEngine::WordCom,
                    file_size_bytes: fs::metadata(output)?.len(),
                    page_count,
                    images_extracted: count_docx_media_images(output),
                })
            } else {
                let _ = fs::remove_file(output);
                Err(ConvertError::PdfError(
                    "Microsoft Word 原生重排引擎不可用或输出校验失败（需本机安装正版 Microsoft Word）"
                        .to_string(),
                ))
            }
        }
        "libreoffice" => {
            let soffice = find_soffice().ok_or_else(|| {
                ConvertError::PdfError("本机未检测到 LibreOffice (soffice)，无法使用该引擎".to_string())
            })?;
            let tmp_profile = tempfile::Builder::new().prefix("lo_hf_prof_").tempdir()?;
            let tmp_out_dir = tempfile::Builder::new().prefix("lo_hf_out_").tempdir()?;
            let mut cmd = Command::new(soffice);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let status = cmd
                .arg(format!(
                    "-env:UserInstallation={}",
                    path_to_file_uri(tmp_profile.path())
                ))
                .arg("--headless")
                .arg("--nologo")
                .arg("--nofirststartwizard")
                .arg("--infilter=writer_pdf_import")
                .arg("--convert-to")
                .arg("docx")
                .arg("--outdir")
                .arg(tmp_out_dir.path())
                .arg(input)
                .env("HOME", std::env::temp_dir())
                .status();
            let stem = input
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("output");
            let generated = tmp_out_dir.path().join(format!("{stem}.docx"));
            let ok =
                status.map(|s| s.success()).unwrap_or(false) && is_valid_docx_archive(&generated);
            if ok {
                fs::copy(&generated, output)?;
                Ok(HighFidelityDocxResult {
                    output_path: output.to_path_buf(),
                    engine_used: PdfToDocxEngine::LibreOfficeWriterImport,
                    file_size_bytes: fs::metadata(output)?.len(),
                    page_count,
                    images_extracted: count_docx_media_images(output),
                })
            } else {
                Err(ConvertError::PdfError(
                    "LibreOffice PDF 导入转换失败或输出文件无效".to_string(),
                ))
            }
        }
        "rust" => {
            let res = pdf_to_docx(input, output, &PdfToDocxOptions::default())?;
            Ok(HighFidelityDocxResult {
                output_path: res.output_path,
                engine_used: PdfToDocxEngine::RustTextFallback,
                file_size_bytes: res.file_size_bytes,
                page_count: res.page_count,
                images_extracted: res.images_extracted,
            })
        }
        other => Err(ConvertError::PdfError(format!(
            "不支持的 PDF 转 Word 引擎模式: {other}"
        ))),
    }
}

/// Convert OFD -> PDF using ONLYOFFICE `x2t` native `OFDFile.dll` / `libOFDFile.so`.
/// 执行 `x2t ofd to pdf` 内部处理逻辑（所属模块：`high_fidelity`）。
pub fn x2t_ofd_to_pdf(
    x2t_bin: &Path,
    input: &Path,
    output: &Path,
) -> Result<OfdToPdfResult, ConvertError> {
    if !input.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("file not found: {}", input.display()),
        )
        .into());
    }
    run_x2t_pair(x2t_bin, input, output)?;
    let doc = lopdf::Document::load(output).map_err(|e| {
        let _ = fs::remove_file(output);
        ConvertError::PdfError(format!("ONLYOFFICE x2t 输出的 PDF 校验失败: {e}"))
    })?;
    let page_count = doc.get_pages().len().max(1);
    let file_size_bytes = fs::metadata(output)?.len();
    Ok(OfdToPdfResult {
        output_path: output.to_path_buf(),
        page_count,
        extracted_text_blocks: 0,
        file_size_bytes,
    })
}

/// 提取 `numeric index`（所属模块：`high_fidelity`）。
fn extract_numeric_index(name: &str) -> usize {
    let digits: String = name.chars().filter(|c| c.is_ascii_digit()).collect();
    digits.parse::<usize>().unwrap_or(usize::MAX)
}

/// Render PDF pages to PNG/JPG (or stitched long image) using ONLYOFFICE `x2t` XML `<TaskQueueDataConvert>`.
/// 执行 `x2t pdf to images` 内部处理逻辑（所属模块：`high_fidelity`）。
pub fn x2t_pdf_to_images(
    x2t_bin: &Path,
    input: &Path,
    output_dir: &Path,
    format: &str,
    dpi: u32,
    long_image: bool,
) -> Result<Vec<PathBuf>, ConvertError> {
    if !input.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("file not found: {}", input.display()),
        )
        .into());
    }
    fs::create_dir_all(output_dir)?;

    let fmt_lower = format.trim().to_ascii_lowercase();
    let is_jpg = fmt_lower == "jpg" || fmt_lower == "jpeg";
    let ext = if is_jpg { "jpg" } else { "png" };
    // OfficeFileFormats.h: AVS_OFFICESTUDIO_FILE_IMAGE_JPG = 1025 (0x401), PNG = 1029 (0x405)
    let format_code = if is_jpg { 1025 } else { 1029 };
    // Thumbnail format enum: 3 = JPG, 4 = PNG
    let thumb_fmt = if is_jpg { 3 } else { 4 };
    let clamped_dpi = dpi.clamp(72, 300);
    // 读取源 PDF 实际页面 MediaBox 尺寸（单位 pt），避免横屏/宽屏 PPT 被强行按 A4 竖屏压缩导致有效 DPI 骤降
    let (page_w_in, page_h_in) = (|| -> Option<(f64, f64)> {
        let doc = lopdf::Document::load(input).ok()?;
        let mut max_w_pt = 0.0f64;
        let mut max_h_pt = 0.0f64;
        for &page_id in doc.get_pages().values() {
            let mut cur_id = Some(page_id);
            let mut mb_opt = None;
            let mut rotate_opt: Option<i64> = None;
            let mut hops = 0;
            while let Some(oid) = cur_id {
                if hops > 12 { break; }
                hops += 1;
                if let Ok(dict) = doc.get_dictionary(oid) {
                    if rotate_opt.is_none() {
                        if let Ok(r_obj) = dict.get(b"Rotate") {
                            let resolved = doc.dereference(r_obj).map(|(_, o)| o).unwrap_or(r_obj);
                            if let Ok(r) = resolved.as_i64() {
                                rotate_opt = Some(r);
                            }
                        }
                    }
                    if mb_opt.is_none() {
                        if let Ok(mb_obj) = dict.get(b"MediaBox") {
                            let resolved = doc.dereference(mb_obj).map(|(_, o)| o).unwrap_or(mb_obj);
                            if let Ok(arr) = resolved.as_array() {
                                if arr.len() >= 4 {
                                    let num = |o: &lopdf::Object| -> Option<f64> {
                                        o.as_float().map(|v| v as f64).or_else(|_| o.as_i64().map(|v| v as f64)).ok()
                                    };
                                    if let (Some(x0), Some(y0), Some(x1), Some(y1)) = (num(&arr[0]), num(&arr[1]), num(&arr[2]), num(&arr[3])) {
                                        mb_opt = Some(((x1 - x0).abs(), (y1 - y0).abs()));
                                    }
                                }
                            }
                        }
                    }
                    if mb_opt.is_some() && rotate_opt.is_some() { break; }
                    cur_id = dict.get(b"Parent").ok().and_then(|o| o.as_reference().ok());
                } else {
                    break;
                }
            }
            if let Some((mut w_pt, mut h_pt)) = mb_opt {
                if rotate_opt.unwrap_or(0).rem_euclid(180) == 90 {
                    std::mem::swap(&mut w_pt, &mut h_pt);
                }
                if w_pt > max_w_pt { max_w_pt = w_pt; }
                if h_pt > max_h_pt { max_h_pt = h_pt; }
            }
        }
        if max_w_pt >= 72.0 && max_h_pt >= 72.0 {
            Some(((max_w_pt / 72.0).clamp(3.0, 24.0), (max_h_pt / 72.0).clamp(3.0, 24.0)))
        } else {
            None
        }
    })().unwrap_or((8.27, 11.69));
    let target_w = ((page_w_in * clamped_dpi as f64).round() as u32).clamp(595, 4200);
    let target_h = ((page_h_in * clamped_dpi as f64).round() as u32).clamp(595, 4200);

    let tmp_dir = tempfile::tempdir()?;
    let in_abs = strip_verbatim_prefix(fs::canonicalize(input).unwrap_or_else(|_| input.to_path_buf()));
    let raw_out = strip_verbatim_prefix(tmp_dir.path().join(format!("pages.{ext}")));
    let xml_path = strip_verbatim_prefix(tmp_dir.path().join("params.xml"));

    let x2t_tmp = strip_verbatim_prefix(tmp_dir.path().to_path_buf());
    let xml_body = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<TaskQueueDataConvert xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xmlns:xsd="http://www.w3.org/2001/XMLSchema">
  <m_sFileFrom>{}</m_sFileFrom>
  <m_sFileTo>{}</m_sFileTo>
  <m_sTempDir>{}</m_sTempDir>
  <m_nFormatTo>{}</m_nFormatTo>
  <m_oThumbnail>
    <format>{}</format>
    <aspect>2</aspect>
    <first>false</first>
    <width>{}</width>
    <height>{}</height>
  </m_oThumbnail>
</TaskQueueDataConvert>"#,
        xml_escape(&in_abs.to_string_lossy()),
        xml_escape(&raw_out.to_string_lossy()),
        xml_escape(&x2t_tmp.to_string_lossy()),
        format_code,
        thumb_fmt,
        target_w,
        target_h
    );
    fs::write(&xml_path, xml_body)?;

    let mut cmd = build_x2t_command(x2t_bin);
    cmd.arg(&xml_path);
    let out = cmd.output()?;
    if !out.status.success() || !raw_out.is_file() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(ConvertError::PdfError(format!(
            "ONLYOFFICE x2t PDF 转图片失败 (code={:?})：{}",
            out.status.code(),
            stderr.trim()
        )));
    }

    // Check magic bytes: multi-page x2t writes a ZIP archive containing image1.png, image2.png...
    let mut magic = [0u8; 4];
    {
        let mut f = fs::File::open(&raw_out)?;
        let _ = f.read(&mut magic)?;
    }

    let mut page_files: Vec<PathBuf> = Vec::new();
    if magic == [b'P', b'K', 0x03, 0x04] {
        let f = fs::File::open(&raw_out)?;
        let mut archive = zip::ZipArchive::new(f)
            .map_err(|e| ConvertError::PdfError(format!("解压 x2t 图片归档失败: {e}")))?;
        let mut entries: Vec<(usize, usize)> = Vec::new();
        for i in 0..archive.len() {
            if let Ok(entry) = archive.by_index(i) {
                if let Ok(name) = entry.name() {
                    let lower = name.to_ascii_lowercase();
                    if lower.ends_with(".png") || lower.ends_with(".jpg") || lower.ends_with(".jpeg")
                    {
                        entries.push((extract_numeric_index(&name), i));
                    }
                }
            }
        }
        entries.sort_by_key(|(idx, orig)| (*idx, *orig));
        for (page_no, (_, zip_idx)) in entries.into_iter().enumerate() {
            let mut entry = archive
                .by_index(zip_idx)
                .map_err(|e| ConvertError::PdfError(format!("读取图片条目失败: {e}")))?;
            let dest = output_dir.join(format!("page_{:03}.{ext}", page_no + 1));
            let mut out_f = fs::File::create(&dest)?;
            std::io::copy(&mut entry, &mut out_f)?;
            page_files.push(dest);
        }
    } else {
        let dest = output_dir.join(format!("page_001.{ext}"));
        fs::copy(&raw_out, &dest)?;
        page_files.push(dest);
    }

    if page_files.is_empty() {
        return Err(ConvertError::PdfError(
            "ONLYOFFICE x2t 未导出任何图片页面".to_string(),
        ));
    }

    if long_image {
        let mut decoded = Vec::with_capacity(page_files.len());
        let mut max_w = 0u32;
        let mut total_h = 0u32;
        for p in &page_files {
            let img = image::open(p)
                .map_err(|e| ConvertError::PdfError(format!("读取渲染图片失败: {e}")))?;
            let (w, h) = img.dimensions();
            max_w = max_w.max(w);
            total_h = total_h.saturating_add(h);
            decoded.push(img.to_rgba8());
        }
        let mut canvas = RgbaImage::from_pixel(max_w, total_h, image::Rgba([255, 255, 255, 255]));
        let mut y_offset = 0u32;
        for img in &decoded {
            let x_offset = (max_w.saturating_sub(img.width())) / 2;
            canvas
                .copy_from(img, x_offset, y_offset)
                .map_err(|e| ConvertError::PdfError(format!("拼接长图失败: {e}")))?;
            y_offset = y_offset.saturating_add(img.height());
        }
        let long_path = output_dir.join(format!("long_image.{ext}"));
        let img_fmt = if is_jpg {
            ImageFormat::Jpeg
        } else {
            ImageFormat::Png
        };
        if is_jpg {
            image::DynamicImage::ImageRgba8(canvas)
                .to_rgb8()
                .save_with_format(&long_path, img_fmt)
                .map_err(|e| ConvertError::PdfError(format!("保存长图失败: {e}")))?;
        } else {
            canvas
                .save_with_format(&long_path, img_fmt)
                .map_err(|e| ConvertError::PdfError(format!("保存长图失败: {e}")))?;
        }
        for p in &page_files {
            let _ = fs::remove_file(p);
        }
        return Ok(vec![long_path]);
    }

    Ok(page_files)
}


/// Pure-Rust OOXML (.docx) -> GitHub-Flavored Markdown converter (preserves headings,
/// GFM tables, bullet lists, bold/italic emphasis, page breaks, and optional embedded images).
/// 执行 `docx to markdown` 内部处理逻辑（所属模块：`high_fidelity`）。
pub fn docx_to_markdown(docx_path: &Path) -> Result<String, ConvertError> {
    let (md, _) = docx_to_markdown_with_assets(docx_path, None, "")?;
    Ok(md)
}

/// Pure-Rust OOXML (.docx) -> GFM Markdown converter that also extracts embedded `word/media/*`
/// images into `assets_dir` and inserts relative `![](<assets_rel_prefix>/img_001.ext)` links.
/// 执行 `docx to markdown with assets` 内部处理逻辑（所属模块：`high_fidelity`）。
pub fn docx_to_markdown_with_assets(
    docx_path: &Path,
    assets_dir: Option<&Path>,
    assets_rel_prefix: &str,
) -> Result<(String, usize), ConvertError> {
    use quick_xml::events::Event;
    use quick_xml::Reader;
    use std::collections::HashMap;

    let file = fs::File::open(docx_path)?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| ConvertError::PdfError(format!("读取中间态 DOCX 失败: {e}")))?;

    // 1. Parse word/_rels/document.xml.rels to map rId -> word/<target>
    let mut rel_map: HashMap<String, String> = HashMap::new();
    if let Ok(mut rels_entry) = archive.by_name("word/_rels/document.xml.rels") {
        let mut rels_xml = String::new();
        if rels_entry.read_to_string(&mut rels_xml).is_ok() {
            let mut r = Reader::from_str(&rels_xml);
            let mut b = Vec::new();
            loop {
                match r.read_event_into(&mut b) {
                    Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                        if e.name().as_ref().ends_with(b"Relationship") {
                            let mut id = String::new();
                            let mut target = String::new();
                            for attr in e.attributes().flatten() {
                                let k = attr.key.as_ref();
                                if k == b"Id" {
                                    id = String::from_utf8_lossy(attr.value.as_ref()).to_string();
                                } else if k == b"Target" {
                                    target = String::from_utf8_lossy(attr.value.as_ref()).to_string();
                                }
                            }
                            if !id.is_empty() && !target.is_empty() {
                                let norm = target.trim_start_matches('/').to_string();
                                let zip_path = if norm.starts_with("word/") {
                                    norm
                                } else {
                                    format!("word/{norm}")
                                };
                                rel_map.insert(id, zip_path);
                            }
                        }
                    }
                    Ok(Event::Eof) | Err(_) => break,
                    _ => {}
                }
                b.clear();
            }
        }
    }

    // Read word/document.xml
    let mut doc_xml = String::new();
    archive
        .by_name("word/document.xml")
        .map_err(|e| ConvertError::PdfError(format!("缺少 word/document.xml: {e}")))?
        .read_to_string(&mut doc_xml)?;

    // Helper to extract an image rId lazily from archive
    let mut extracted_map: HashMap<String, String> = HashMap::new();
    let mut img_counter: usize = 0;

    let mut reader = Reader::from_str(&doc_xml);
    let mut buf = Vec::new();
    let mut blocks: Vec<String> = Vec::new();

    let mut tbl_depth: usize = 0;
    let mut tbl_rows: Vec<Vec<String>> = Vec::new();
    let mut cur_row: Vec<String> = Vec::new();
    let mut in_tc = false;
    let mut cur_cell_parts: Vec<String> = Vec::new();
    let mut cur_cell_grid_span: usize = 1;

    // 使用段落栈支持文本框 (<w:txbxContent>) 内部嵌套 <w:p>，避免外层段落后续文字/图片被静默丢弃
    let mut p_stack: Vec<(usize, bool, String)> = Vec::new();
    let mut in_p = false;
    let mut p_heading: usize = 0;
    let mut p_is_list = false;
    let mut p_text = String::new();

    let mut in_r = false;
    let mut r_bold = false;
    let mut r_italic = false;
    let mut r_text = String::new();
    let mut in_t = false;

    let flush_run = |r_text: &mut String, r_bold: bool, r_italic: bool, p_text: &mut String| {
        if r_text.is_empty() {
            return;
        }
        let content = std::mem::take(r_text);
        if content.trim().is_empty() {
            p_text.push_str(&content);
        } else if r_bold || r_italic {
            let lead_ws = &content[..content.len() - content.trim_start().len()];
            let trail_ws = &content[content.trim_end().len()..];
            let core = content.trim();
            let marker = if r_bold && r_italic {
                "***"
            } else if r_bold {
                "**"
            } else {
                "*"
            };
            p_text.push_str(&format!("{lead_ws}{marker}{core}{marker}{trail_ws}"));
        } else {
            p_text.push_str(&content);
        }
    };

    let mut handle_blip = |e: &quick_xml::events::BytesStart<'_>,
                           p_text: &mut String,
                           archive: &mut zip::ZipArchive<fs::File>| {
        let Some(out_dir) = assets_dir else { return };
        let mut rid = String::new();
        for attr in e.attributes().flatten() {
            let k = attr.key.as_ref();
            if k == b"r:embed" || k.ends_with(b":embed") || k == b"embed" {
                rid = String::from_utf8_lossy(attr.value.as_ref()).to_string();
                break;
            }
        }
        if rid.is_empty() {
            return;
        }
        if let Some(rel_link) = extracted_map.get(&rid) {
            p_text.push_str(&format!("\n![]({rel_link})\n"));
            return;
        }
        if let Some(zip_path) = rel_map.get(&rid) {
            if let Ok(mut img_entry) = archive.by_name(zip_path) {
                let mut bytes = Vec::new();
                if img_entry.read_to_end(&mut bytes).is_ok() && !bytes.is_empty() {
                    if fs::create_dir_all(out_dir).is_ok() {
                        img_counter += 1;
                        let ext = Path::new(zip_path)
                            .extension()
                            .and_then(|s| s.to_str())
                            .map(|s| s.to_ascii_lowercase())
                            .filter(|s| matches!(s.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp"))
                            .unwrap_or_else(|| "png".to_string());
                        let fname = format!("img_{:03}.{ext}", img_counter);
                        if fs::write(out_dir.join(&fname), &bytes).is_ok() {
                            let rel_link = if assets_rel_prefix.is_empty() {
                                fname
                            } else {
                                format!("{assets_rel_prefix}/{fname}")
                            };
                            extracted_map.insert(rid, rel_link.clone());
                            p_text.push_str(&format!("\n![]({rel_link})\n"));
                        }
                    }
                }
            }
        }
    };

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = e.name();
                let n = name.as_ref();
                if n == b"w:tbl" || n.ends_with(b":tbl") {
                    tbl_depth += 1;
                    if tbl_depth == 1 {
                        tbl_rows.clear();
                    }
                } else if tbl_depth == 1 && (n == b"w:tr" || n.ends_with(b":tr")) {
                    cur_row.clear();
                } else if tbl_depth == 1 && (n == b"w:tc" || n.ends_with(b":tc")) {
                    in_tc = true;
                    cur_cell_parts.clear();
                    cur_cell_grid_span = 1;
                } else if n == b"w:p" || n.ends_with(b":p") {
                    if in_p {
                        flush_run(&mut r_text, r_bold, r_italic, &mut p_text);
                        p_stack.push((p_heading, p_is_list, std::mem::take(&mut p_text)));
                    }
                    in_p = true;
                    p_heading = 0;
                    p_is_list = false;
                    p_text.clear();
                } else if in_p && n.ends_with(b"numPr") {
                    p_is_list = true;
                } else if in_p && (n == b"w:r" || n.ends_with(b":r")) {
                    in_r = true;
                    r_bold = false;
                    r_italic = false;
                    r_text.clear();
                } else if in_r && (n == b"w:t" || n.ends_with(b":t")) {
                    in_t = true;
                } else if in_r && (n == b"w:b" || n.ends_with(b":b")) {
                    r_bold = true;
                } else if in_r && (n == b"w:i" || n.ends_with(b":i")) {
                    r_italic = true;
                } else if in_p && n.ends_with(b"blip") {
                    flush_run(&mut r_text, r_bold, r_italic, &mut p_text);
                    handle_blip(&e, &mut p_text, &mut archive);
                }
            }
            Ok(Event::Empty(e)) => {
                let name = e.name();
                let n = name.as_ref();
                if in_p && n.ends_with(b"pStyle") {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref().ends_with(b"val") {
                            if let Ok(v) = std::str::from_utf8(attr.value.as_ref()) {
                                let low = v.to_ascii_lowercase();
                                if let Some(rest) = low.strip_prefix("heading") {
                                    if let Ok(lvl) = rest.trim().parse::<usize>() {
                                        p_heading = lvl.clamp(1, 6);
                                    }
                                } else if low.starts_with("title") {
                                    p_heading = 1;
                                }
                            }
                        }
                    }
                } else if in_p && n.ends_with(b"blip") {
                    flush_run(&mut r_text, r_bold, r_italic, &mut p_text);
                    handle_blip(&e, &mut p_text, &mut archive);
                } else if in_r && (n == b"w:b" || n.ends_with(b":b")) {
                    let is_off = e.attributes().flatten().any(|a| {
                        a.key.as_ref().ends_with(b"val")
                            && matches!(a.value.as_ref(), b"0" | b"false")
                    });
                    if !is_off {
                        r_bold = true;
                    }
                } else if in_r && (n == b"w:i" || n.ends_with(b":i")) {
                    let is_off = e.attributes().flatten().any(|a| {
                        a.key.as_ref().ends_with(b"val")
                            && matches!(a.value.as_ref(), b"0" | b"false")
                    });
                    if !is_off {
                        r_italic = true;
                    }
                } else if in_tc && tbl_depth == 1 && n.ends_with(b"gridSpan") {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref().ends_with(b"val") {
                            if let Ok(v) = std::str::from_utf8(attr.value.as_ref()) {
                                if let Ok(span) = v.trim().parse::<usize>() {
                                    cur_cell_grid_span = span.clamp(1, 20);
                                }
                            }
                        }
                    }
                } else if in_r && (n == b"w:br" || n.ends_with(b":br")) {
                    let is_page = e
                        .attributes()
                        .flatten()
                        .any(|a| a.key.as_ref().ends_with(b"type") && a.value.as_ref() == b"page");
                    if is_page && tbl_depth == 0 {
                        flush_run(&mut r_text, r_bold, r_italic, &mut p_text);
                        p_text.push_str("\n\n---\n\n");
                    } else {
                        r_text.push(' ');
                    }
                } else if in_r && (n == b"w:tab" || n.ends_with(b":tab")) {
                    r_text.push(' ');
                }
            }
            Ok(Event::Text(t)) => {
                if in_t {
                    if let Ok(text) = t.xml_content(quick_xml::XmlVersion::Implicit1_0) {
                        r_text.push_str(&text);
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = e.name();
                let n = name.as_ref();
                if n == b"w:t" || n.ends_with(b":t") {
                    in_t = false;
                } else if in_r && (n == b"w:r" || n.ends_with(b":r")) {
                    flush_run(&mut r_text, r_bold, r_italic, &mut p_text);
                    in_r = false;
                } else if in_p && (n == b"w:p" || n.ends_with(b":p")) {
                    flush_run(&mut r_text, r_bold, r_italic, &mut p_text);
                    let trimmed = p_text.trim().to_string();
                    if !trimmed.is_empty() {
                        if in_tc {
                            cur_cell_parts.push(trimmed.replace('|', "\\|").replace('\n', " "));
                        } else if p_heading > 0 {
                            let clean = trimmed.replace("**", "");
                            blocks.push(format!("{} {}", "#".repeat(p_heading), clean));
                        } else if p_is_list {
                            blocks.push(format!("- {trimmed}"));
                        } else {
                            blocks.push(trimmed);
                        }
                    }
                    if let Some((prev_h, prev_list, prev_text)) = p_stack.pop() {
                        p_heading = prev_h;
                        p_is_list = prev_list;
                        p_text = prev_text;
                        in_p = true;
                    } else {
                        p_text.clear();
                        in_p = false;
                    }
                } else if in_tc && tbl_depth == 1 && (n == b"w:tc" || n.ends_with(b":tc")) {
                    cur_row.push(cur_cell_parts.join(" "));
                    for _ in 1..cur_cell_grid_span {
                        cur_row.push(String::new());
                    }
                    cur_cell_grid_span = 1;
                    in_tc = false;
                } else if tbl_depth == 1 && (n == b"w:tr" || n.ends_with(b":tr")) {
                    if !cur_row.is_empty() {
                        tbl_rows.push(std::mem::take(&mut cur_row));
                    }
                } else if tbl_depth > 0 && (n == b"w:tbl" || n.ends_with(b":tbl")) {
                    tbl_depth -= 1;
                    if tbl_depth == 0 {
                        if !tbl_rows.is_empty() {
                            let cols = tbl_rows.iter().map(|r| r.len()).max().unwrap_or(1);
                            let mut md_tbl = Vec::new();
                            for (idx, row) in tbl_rows.iter().enumerate() {
                                let mut padded = row.clone();
                                padded.resize(cols, String::new());
                                md_tbl.push(format!("| {} |", padded.join(" | ")));
                                if idx == 0 {
                                    let sep = vec!["---"; cols].join(" | ");
                                    md_tbl.push(format!("| {sep} |"));
                                }
                            }
                            blocks.push(md_tbl.join("\n"));
                        }
                        tbl_rows.clear();
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    Ok((blocks.join("\n\n"), img_counter))
}

/// Convert PDF -> structured Markdown via ONLYOFFICE `x2t` (PDF -> DOCX -> pure-Rust GFM Markdown
/// with automatic extraction of embedded images to `<stem>_assets/`).
/// 执行 `x2t pdf to markdown` 内部处理逻辑（所属模块：`high_fidelity`）。
pub fn x2t_pdf_to_markdown(
    x2t_bin: &Path,
    input: &Path,
    output: &Path,
) -> Result<crate::pdf_to_md::PdfToMarkdownResult, ConvertError> {
    if !input.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("file not found: {}", input.display()),
        )
        .into());
    }
    let total_pages = count_pdf_pages(input);
    let tmp = tempfile::tempdir()?;
    let tmp_docx = tmp.path().join("x2t_mid.docx");
    run_x2t_pair(x2t_bin, input, &tmp_docx)?;
    if !is_valid_docx_archive(&tmp_docx) {
        return Err(ConvertError::PdfError(
            "ONLYOFFICE x2t 中间态 DOCX 校验失败".to_string(),
        ));
    }
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let stem = output
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");
    let assets_rel = format!("{stem}_assets");
    let assets_dir = output
        .parent()
        .map(|p| p.join(&assets_rel))
        .unwrap_or_else(|| PathBuf::from(&assets_rel));

    let (markdown, _img_count) =
        docx_to_markdown_with_assets(&tmp_docx, Some(&assets_dir), &assets_rel)?;
    if markdown.trim().is_empty() {
        return Err(ConvertError::PdfError(
            "ONLYOFFICE x2t 未提取到有效文本内容".to_string(),
        ));
    }
    fs::write(output, &markdown)?;
    let char_count = markdown.chars().count();
    Ok(crate::pdf_to_md::PdfToMarkdownResult {
        markdown,
        total_pages,
        extracted_pages: total_pages,
        char_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Document, Object, Stream};
    use tempfile::tempdir;

    fn make_test_pdf(path: &Path, pages: &[&str]) {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let mut kids = Vec::new();
        for text in pages {
            let content = format!("BT /F1 18 Tf 72 720 Td ({text}) Tj ET").into_bytes();
            let cid = doc.add_object(Stream::new(dictionary! {}, content));
            let pid = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
                "Contents" => cid,
            });
            kids.push(pid.into());
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => pages.len() as i64,
            }),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        doc.save(path).unwrap();
    }

    #[test]
    fn test_pdf_to_docx_high_fidelity_uses_best_available_engine() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("hf_layout.pdf");
        let out = dir.path().join("hf_layout.docx");
        make_test_pdf(&pdf, &["High Fidelity Layout Test"]);

        let res = pdf_to_docx_high_fidelity(&pdf, &out).unwrap();
        assert!(out.exists() && res.file_size_bytes > 500);
        assert!(is_valid_docx_archive(&out));
        println!(
            "[HF PDF->DOCX] engine_used={:?}, size={}B",
            res.engine_used, res.file_size_bytes
        );
    }

    #[test]
    fn test_x2t_end_to_end_when_binary_provided() {
        let Some(x2t_bin) = find_x2t_cli() else {
            println!("FOLIO_X2T_BIN not set, skipping live x2t E2E test");
            return;
        };
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("two_page.pdf");
        make_test_pdf(&pdf, &["Folio X2T Page One", "Folio X2T Page Two"]);

        // 1. PDF -> DOCX
        let docx = dir.path().join("out.docx");
        let r_docx = pdf_to_docx_with_engine(&pdf, &docx, "x2t", Some(&x2t_bin)).unwrap();
        assert_eq!(r_docx.engine_used, PdfToDocxEngine::OnlyOfficeX2t);
        assert!(is_valid_docx_archive(&docx));

        // 2. Multi-page PDF -> PNG
        let img_dir = dir.path().join("imgs");
        let imgs = x2t_pdf_to_images(&x2t_bin, &pdf, &img_dir, "png", 150, false).unwrap();
        assert_eq!(imgs.len(), 2);
        for img in &imgs {
            assert!(fs::metadata(img).unwrap().len() > 500);
        }

        // 3. Multi-page PDF -> Long PNG
        let long_dir = dir.path().join("long");
        let long_imgs = x2t_pdf_to_images(&x2t_bin, &pdf, &long_dir, "png", 150, true).unwrap();
        assert_eq!(long_imgs.len(), 1);
        let stitched = image::open(&long_imgs[0]).unwrap();
        assert!(stitched.height() > 1500);

        // 4. OFD -> PDF
        let ofd = dir.path().join("sample.ofd");
        {
            let f = fs::File::create(&ofd).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("OFD.xml", opts).unwrap();
            std::io::Write::write_all(&mut z, br#"<?xml version="1.0" encoding="UTF-8"?><ofd:OFD xmlns:ofd="http://www.ofdspec.org/2016" DocType="OFD" Version="1.1"><ofd:DocBody><ofd:DocInfo><ofd:DocID>1</ofd:DocID></ofd:DocInfo><ofd:DocRoot>Doc_0/Document.xml</ofd:DocRoot></ofd:DocBody></ofd:OFD>"#).unwrap();
            z.start_file("Doc_0/Document.xml", opts).unwrap();
            std::io::Write::write_all(&mut z, br#"<?xml version="1.0" encoding="UTF-8"?><ofd:Document xmlns:ofd="http://www.ofdspec.org/2016"><ofd:CommonData><ofd:MaxUnitID>10</ofd:MaxUnitID><ofd:PageArea><ofd:PhysicalBox>0 0 210 297</ofd:PhysicalBox></ofd:PageArea></ofd:CommonData><ofd:Pages><ofd:Page ID="1" BaseLoc="Pages/Page_0/Content.xml"/></ofd:Pages></ofd:Document>"#).unwrap();
            z.start_file("Doc_0/Pages/Page_0/Content.xml", opts).unwrap();
            std::io::Write::write_all(&mut z, br#"<?xml version="1.0" encoding="UTF-8"?><ofd:Page xmlns:ofd="http://www.ofdspec.org/2016"><ofd:Content><ofd:Layer ID="2"><ofd:TextObject ID="3" Boundary="20 30 150 15" Font="1" Size="6"><ofd:TextCode X="0" Y="5">OFD X2T Test</ofd:TextCode></ofd:TextObject></ofd:Layer></ofd:Content></ofd:Page>"#).unwrap();
            z.finish().unwrap();
        }
        let ofd_pdf = dir.path().join("ofd.pdf");
        let r_ofd = x2t_ofd_to_pdf(&x2t_bin, &ofd, &ofd_pdf).unwrap();
        assert_eq!(r_ofd.page_count, 1);
        assert!(r_ofd.file_size_bytes > 500);
        println!("[X2T E2E] PDF->DOCX, PDF->PNG(2p), PDF->LongPNG, OFD->PDF: ALL PASS");
    }

    #[test]
    fn test_docx_to_markdown_extracts_headings_tables_and_lists() {
        let dir = tempdir().unwrap();
        let docx = dir.path().join("sample.docx");
        {
            let f = fs::File::create(&docx).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("[Content_Types].xml", opts).unwrap();
            std::io::Write::write_all(&mut z, b"<Types/>").unwrap();
            z.start_file("word/document.xml", opts).unwrap();
            std::io::Write::write_all(&mut z, br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
              <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Folio Report</w:t></w:r></w:p>
              <w:p><w:r><w:b/><w:t>Summary</w:t></w:r><w:r><w:t>: works great.</w:t></w:r></w:p>
              <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/></w:numPr></w:pPr><w:r><w:t>First item</w:t></w:r></w:p>
              <w:tbl><w:tr><w:tc><w:p><w:r><w:t>Col A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Col B</w:t></w:r></w:p></w:tc></w:tr>
              <w:tr><w:tc><w:p><w:r><w:t>100</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>PASS</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
            </w:body></w:document>"#).unwrap();
            z.finish().unwrap();
        }
        let md = docx_to_markdown(&docx).unwrap();
        assert!(md.contains("# Folio Report"));
        assert!(md.contains("**Summary**"));
        assert!(md.contains("- First item"));
        assert!(md.contains("| Col A | Col B |"));
        assert!(md.contains("| 100 | PASS |"));
    }

    #[test]
    fn test_docx_to_markdown_extracts_images_to_assets_folder() {
        let dir = tempdir().unwrap();
        let docx = dir.path().join("with_img.docx");
        let assets = dir.path().join("with_img_assets");
        {
            let f = fs::File::create(&docx).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("[Content_Types].xml", opts).unwrap();
            std::io::Write::write_all(&mut z, b"<Types/>").unwrap();
            z.start_file("word/_rels/document.xml.rels", opts).unwrap();
            std::io::Write::write_all(&mut z, br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId5" Target="media/image1.png"/></Relationships>"#).unwrap();
            z.start_file("word/media/image1.png", opts).unwrap();
            std::io::Write::write_all(&mut z, b"\x89PNG\r\n\x1a\nFAKEPNGDATA").unwrap();
            z.start_file("word/document.xml", opts).unwrap();
            std::io::Write::write_all(&mut z, br#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body><w:p><w:r><w:t>Before image</w:t></w:r><w:r><w:drawing><a:blip r:embed="rId5"/></w:drawing></w:r></w:p></w:body></w:document>"#).unwrap();
            z.finish().unwrap();
        }
        let (md, count) = docx_to_markdown_with_assets(&docx, Some(&assets), "with_img_assets").unwrap();
        assert_eq!(count, 1);
        assert!(md.contains("![](with_img_assets/img_001.png)"));
        assert!(assets.join("img_001.png").is_file());
    }
}
