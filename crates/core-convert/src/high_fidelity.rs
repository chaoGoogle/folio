//! High-fidelity layout conversion adapter for PDF -> Word (.docx):
//! Priority order:
//! 1. Local `pdf2docx` sidecar CLI (MIT Python/PyMuPDF layout/table/image engine, if installed)
//! 2. Windows Microsoft Word COM native PDF reflow (`Word.Application` -> `wdFormatXMLDocument = 16`)
//! 3. Local LibreOffice Writer PDF Import (`--infilter="writer_pdf_import" --convert-to docx`)
//! 4. Pure-Rust Layout + Image + Style Engine (`crate::pdf_to_docx`, 100% offline zero-dep)

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::error::ConvertError;
use crate::pdf_to_docx::{pdf_to_docx, PdfToDocxOptions};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PdfToDocxEngine {
    Pdf2DocxSidecar,
    WordCom,
    LibreOfficeWriterImport,
    RustTextFallback,
}

impl PdfToDocxEngine {
    pub fn display_label(&self) -> &'static str {
        match self {
            PdfToDocxEngine::Pdf2DocxSidecar => "pdf2docx 高保真引擎",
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

fn find_soffice() -> Option<PathBuf> {
    for info in crate::engine::detect_available_engines() {
        if info.engine == crate::engine::ConvertEngine::LibreOffice && info.available {
            if let Some(p) = info.executable_path {
                return Some(p);
            }
        }
    }
    for cand in ["soffice", "libreoffice", "/usr/bin/soffice", "/usr/bin/libreoffice"] {
        if Command::new(cand).arg("--version").output().map(|o| o.status.success()).unwrap_or(false) {
            return Some(PathBuf::from(cand));
        }
    }
    None
}

fn path_to_file_uri(path: &Path) -> String {
    let normalized = path.to_string_lossy().replace('\\', "/");
    if normalized.starts_with('/') {
        format!("file://{normalized}")
    } else {
        format!("file:///{normalized}")
    }
}

fn find_pdf2docx_cli() -> Option<PathBuf> {
    for cand in ["pdf2docx", "pdf2docx.exe"] {
        if Command::new(cand).arg("--version").output().map(|o| o.status.success()).unwrap_or(false) {
            return Some(PathBuf::from(cand));
        }
    }
    None
}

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

    let in_abs = fs::canonicalize(input).unwrap_or_else(|_| input.to_path_buf());
    let in_str = in_abs.to_string_lossy().replace('\'', "''");
    let out_str = output.to_string_lossy().replace('\'', "''");

    // Word COM native PDF reflow: Open(FileName, ConfirmConversions=false, ReadOnly=true) -> SaveAs2(..., wdFormatXMLDocument=16)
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

#[cfg(not(windows))]
fn try_word_com_pdf_to_docx(_input: &Path, _output: &Path) -> bool {
    false
}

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
            if entry.name().map(|n| n.starts_with("word/media/")).unwrap_or(false) {
                count += 1;
            }
        }
    }
    count
}

fn count_pdf_pages(pdf_path: &Path) -> usize {
    lopdf::Document::load(pdf_path)
        .map(|d| d.get_pages().len())
        .unwrap_or(1)
}

/// Strictly validate that a generated `.docx` is a valid ZIP OOXML archive containing
/// `[Content_Types].xml` and `word/document.xml` (prevents WPS/Word COM false positives).
fn is_valid_docx_archive(path: &Path) -> bool {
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
pub fn pdf_to_docx_high_fidelity(
    input: &Path,
    output: &Path,
) -> Result<HighFidelityDocxResult, ConvertError> {
    pdf_to_docx_high_fidelity_with_cli(input, output, None)
}

/// Convert PDF to Word (.docx), optionally preferring an on-demand downloaded `folio-pdf2docx.exe` plugin path.
pub fn pdf_to_docx_high_fidelity_with_cli(
    input: &Path,
    output: &Path,
    preferred_pdf2docx_cli: Option<&Path>,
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

    // 1. Try on-demand folio-pdf2docx plugin or local pdf2docx CLI first (MIT PyMuPDF layout engine)
    let cli_opt = preferred_pdf2docx_cli
        .filter(|p| p.is_file())
        .map(|p| p.to_path_buf())
        .or_else(find_pdf2docx_cli);
    if let Some(cli) = cli_opt {
        let mut cmd = Command::new(cli);
        cmd.arg("convert").arg(input).arg(output);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let status = cmd.status();
        if let Ok(st) = status {
            if st.success() && is_valid_docx_archive(output) {
                return Ok(HighFidelityDocxResult {
                    output_path: output.to_path_buf(),
                    engine_used: PdfToDocxEngine::Pdf2DocxSidecar,
                    file_size_bytes: fs::metadata(output)?.len(),
                    page_count,
                    images_extracted: count_docx_media_images(output),
                });
            } else {
                let _ = fs::remove_file(output);
            }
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
        let tmp_profile = std::env::temp_dir().join(format!("lo_hf_{}", std::process::id()));
        let tmp_out_dir = std::env::temp_dir().join(format!("lo_hf_out_{}", std::process::id()));
        let _ = fs::create_dir_all(&tmp_out_dir);
        let status = Command::new(soffice)
            .arg(format!("-env:UserInstallation={}", path_to_file_uri(&tmp_profile)))
            .arg("--headless")
            .arg("--nologo")
            .arg("--nofirststartwizard")
            .arg("--infilter=writer_pdf_import")
            .arg("--convert-to")
            .arg("docx")
            .arg("--outdir")
            .arg(&tmp_out_dir)
            .arg(input)
            .env("HOME", std::env::temp_dir())
            .status();

        let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("output");
        let generated = tmp_out_dir.join(format!("{stem}.docx"));
        let ok = status.map(|s| s.success()).unwrap_or(false) && is_valid_docx_archive(&generated);
        if ok {
            fs::copy(&generated, output)?;
            let _ = fs::remove_dir_all(&tmp_out_dir);
            let _ = fs::remove_dir_all(&tmp_profile);
            return Ok(HighFidelityDocxResult {
                output_path: output.to_path_buf(),
                engine_used: PdfToDocxEngine::LibreOfficeWriterImport,
                file_size_bytes: fs::metadata(output)?.len(),
                page_count,
                images_extracted: count_docx_media_images(output),
            });
        }
        let _ = fs::remove_dir_all(&tmp_out_dir);
        let _ = fs::remove_dir_all(&tmp_profile);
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


/// Convert PDF to Word (.docx) with an explicit engine mode for A/B comparison:
/// `"auto"` | `"pdf2docx"` | `"word_com"` | `"libreoffice"` | `"rust"`
pub fn pdf_to_docx_with_engine(
    input: &Path,
    output: &Path,
    engine_mode: &str,
    preferred_pdf2docx_cli: Option<&Path>,
) -> Result<HighFidelityDocxResult, ConvertError> {
    let mode = engine_mode.trim().to_ascii_lowercase();
    if mode.is_empty() || mode == "auto" {
        return pdf_to_docx_high_fidelity_with_cli(input, output, preferred_pdf2docx_cli);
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
        "pdf2docx" => {
            let cli = preferred_pdf2docx_cli
                .filter(|p| p.is_file())
                .map(|p| p.to_path_buf())
                .or_else(find_pdf2docx_cli)
                .ok_or_else(|| {
                    ConvertError::PdfError(
                        "未检测到 pdf2docx 高保真插件，请先在「设置 → 按需渲染依赖管理」中下载".to_string(),
                    )
                })?;
            let mut cmd = Command::new(cli);
            cmd.arg("convert").arg(input).arg(output);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            let out = cmd.output()?;
            if out.status.success() && is_valid_docx_archive(output) {
                Ok(HighFidelityDocxResult {
                    output_path: output.to_path_buf(),
                    engine_used: PdfToDocxEngine::Pdf2DocxSidecar,
                    file_size_bytes: fs::metadata(output)?.len(),
                    page_count,
                    images_extracted: count_docx_media_images(output),
                })
            } else {
                let _ = fs::remove_file(output);
                let err_tail = String::from_utf8_lossy(&out.stderr);
                let detail = err_tail.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("输出文件无效");
                Err(ConvertError::PdfError(format!("pdf2docx 引擎转换失败：{}", detail)))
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
                    "Microsoft Word 原生重排引擎不可用或输出校验失败（需本机安装正版 Microsoft Word）".to_string(),
                ))
            }
        }
        "libreoffice" => {
            let soffice = find_soffice().ok_or_else(|| {
                ConvertError::PdfError("本机未检测到 LibreOffice (soffice)，无法使用该引擎".to_string())
            })?;
            let tmp_profile = std::env::temp_dir().join(format!("lo_hf_{}", std::process::id()));
            let tmp_out_dir = std::env::temp_dir().join(format!("lo_hf_out_{}", std::process::id()));
            let _ = fs::create_dir_all(&tmp_out_dir);
            let status = Command::new(soffice)
                .arg(format!("-env:UserInstallation={}", path_to_file_uri(&tmp_profile)))
                .arg("--headless")
                .arg("--nologo")
                .arg("--nofirststartwizard")
                .arg("--infilter=writer_pdf_import")
                .arg("--convert-to")
                .arg("docx")
                .arg("--outdir")
                .arg(&tmp_out_dir)
                .arg(input)
                .env("HOME", std::env::temp_dir())
                .status();
            let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("output");
            let generated = tmp_out_dir.join(format!("{stem}.docx"));
            let ok = status.map(|s| s.success()).unwrap_or(false) && is_valid_docx_archive(&generated);
            if ok {
                fs::copy(&generated, output)?;
                let _ = fs::remove_dir_all(&tmp_out_dir);
                let _ = fs::remove_dir_all(&tmp_profile);
                Ok(HighFidelityDocxResult {
                    output_path: output.to_path_buf(),
                    engine_used: PdfToDocxEngine::LibreOfficeWriterImport,
                    file_size_bytes: fs::metadata(output)?.len(),
                    page_count,
                    images_extracted: count_docx_media_images(output),
                })
            } else {
                let _ = fs::remove_dir_all(&tmp_out_dir);
                let _ = fs::remove_dir_all(&tmp_profile);
                Err(ConvertError::PdfError("LibreOffice PDF 导入转换失败或输出文件无效".to_string()))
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
        other => Err(ConvertError::PdfError(format!("不支持的 PDF 转 Word 引擎模式: {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Document, Object, Stream};
    use tempfile::tempdir;

    #[test]
    fn test_pdf_to_docx_high_fidelity_uses_libreoffice_or_sidecar() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("hf_layout.pdf");
        let out = dir.path().join("hf_layout.docx");

        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let content = b"BT /F1 18 Tf 72 720 Td (High Fidelity Layout Test) Tj ET".to_vec();
        let cid = doc.add_object(Stream::new(dictionary! {}, content));
        let pid = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => cid,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![pid.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        doc.save(&pdf).unwrap();

        let res = pdf_to_docx_high_fidelity(&pdf, &out).unwrap();
        assert!(out.exists() && res.file_size_bytes > 500);
        let archive = zip::ZipArchive::new(fs::File::open(&out).unwrap()).unwrap();
        assert!(archive.len() > 2);
        println!(
            "[HF PDF->DOCX] engine_used={:?}, size={}B",
            res.engine_used, res.file_size_bytes
        );
    }
}
