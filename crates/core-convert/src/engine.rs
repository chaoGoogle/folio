use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::error::ConvertError;

/// 支持的本机文档转换引擎类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConvertEngine {
    WordCom,
    WpsCom,
    LibreOffice,
}

impl std::fmt::Display for ConvertEngine {
    /// 格式化输出 `engine` 对象的可读文本表示。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConvertEngine::WordCom => write!(f, "word_com"),
            ConvertEngine::WpsCom => write!(f, "wps_com"),
            ConvertEngine::LibreOffice => write!(f, "libreoffice"),
        }
    }
}

/// 单个转换引擎的探测结果
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineInfo {
    pub engine: ConvertEngine,
    pub available: bool,
    pub executable_path: Option<PathBuf>,
    pub detail: String,
}

/// Word 转 PDF 选项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WordToPdfOptions {
    /// 可选指定优先引擎；若为 `None`，则按 Word COM -> WPS COM -> LibreOffice 顺序自动选择
    pub preferred_engine: Option<ConvertEngine>,
    /// 当首选引擎不可用或执行失败时，是否允许回退到其他可用引擎
    pub allow_fallback: bool,
}

impl Default for WordToPdfOptions {
    /// 返回 `engine` 结构的默认配置实例。
    fn default() -> Self {
        Self {
            preferred_engine: None,
            allow_fallback: true,
        }
    }
}

/// Word 转 PDF 的结构化输出结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WordToPdfResult {
    pub input_path: PathBuf,
    pub output_path: PathBuf,
    pub engine_used: ConvertEngine,
    pub elapsed_ms: u128,
    pub file_size_bytes: u64,
}

/// 自动探测本机可用的文档转换引擎（Word COM / WPS COM / LibreOffice `soffice`）
pub fn detect_available_engines() -> Vec<EngineInfo> {
    vec![
        detect_word_com(),
        detect_wps_com(),
        detect_libreoffice(),
    ]
}

/// 检测 `word com`（所属模块：`engine`）。
fn detect_word_com() -> EngineInfo {
    #[cfg(windows)]
    {
        if is_windows_com_progid_available("Word.Application") {
            return EngineInfo {
                engine: ConvertEngine::WordCom,
                available: true,
                executable_path: find_executable_in_path(&["powershell.exe", "pwsh.exe"]),
                detail: "检测到 Microsoft Word COM (Word.Application)".to_string(),
            };
        }
        EngineInfo {
            engine: ConvertEngine::WordCom,
            available: false,
            executable_path: None,
            detail: "未注册 Word.Application COM 组件".to_string(),
        }
    }
    #[cfg(not(windows))]
    {
        EngineInfo {
            engine: ConvertEngine::WordCom,
            available: false,
            executable_path: None,
            detail: "Word COM 仅在 Windows 平台可用".to_string(),
        }
    }
}

/// 检测 `wps com`（所属模块：`engine`）。
fn detect_wps_com() -> EngineInfo {
    #[cfg(windows)]
    {
        for prog_id in ["KWPS.Application", "WPS.Application"] {
            if is_windows_com_progid_available(prog_id) {
                return EngineInfo {
                    engine: ConvertEngine::WpsCom,
                    available: true,
                    executable_path: find_executable_in_path(&["powershell.exe", "pwsh.exe"]),
                    detail: format!("检测到 WPS Office COM ({prog_id})"),
                };
            }
        }
        EngineInfo {
            engine: ConvertEngine::WpsCom,
            available: false,
            executable_path: None,
            detail: "未注册 KWPS.Application / WPS.Application COM 组件".to_string(),
        }
    }
    #[cfg(not(windows))]
    {
        EngineInfo {
            engine: ConvertEngine::WpsCom,
            available: false,
            executable_path: None,
            detail: "WPS COM 仅在 Windows 平台可用".to_string(),
        }
    }
}

/// 检测 `libreoffice`（所属模块：`engine`）。
fn detect_libreoffice() -> EngineInfo {
    if let Some(path) = find_libreoffice_binary() {
        EngineInfo {
            engine: ConvertEngine::LibreOffice,
            available: true,
            detail: format!("检测到 LibreOffice: {}", path.display()),
            executable_path: Some(path),
        }
    } else {
        EngineInfo {
            engine: ConvertEngine::LibreOffice,
            available: false,
            executable_path: None,
            detail: "未在 PATH 或默认安装路径中找到 soffice / libreoffice".to_string(),
        }
    }
}

/// 判断是否 `windows com progid available`（所属模块：`engine`）。
#[cfg(windows)]
fn is_windows_com_progid_available(prog_id: &str) -> bool {
    use winreg::enums::HKEY_CLASSES_ROOT;
    use winreg::RegKey;
    RegKey::predef(HKEY_CLASSES_ROOT)
        .open_subkey(prog_id)
        .is_ok()
}

/// 查找 `executable in path`（所属模块：`engine`）。
fn find_executable_in_path(candidates: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for candidate in candidates {
            let full = dir.join(candidate);
            if full.is_file() {
                return Some(full);
            }
        }
    }
    None
}

/// 查找 `libreoffice binary`（所属模块：`engine`）。
fn find_libreoffice_binary() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(found) = find_executable_in_path(&["soffice.exe", "soffice.com"]) {
            return Some(found);
        }
        let defaults = [
            r"C:\Program Files\LibreOffice\program\soffice.exe",
            r"C:\Program Files (x86)\LibreOffice\program\soffice.exe",
        ];
        for p in defaults {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        if let Some(found) = find_executable_in_path(&["soffice", "libreoffice"]) {
            return Some(found);
        }
        let defaults = [
            "/usr/bin/soffice",
            "/usr/bin/libreoffice",
            "/usr/local/bin/soffice",
            "/Applications/LibreOffice.app/Contents/MacOS/soffice",
        ];
        for p in defaults {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(pb);
            }
        }
        None
    }
}

/// 构造 Windows PowerShell COM 自动化导出脚本（Word COM / WPS COM 通用适配层）
pub fn build_windows_com_powershell_script(
    prog_id: &str,
    input: &Path,
    output_pdf: &Path,
) -> String {
    let in_escaped = input.to_string_lossy().replace('\'', "''");
    let out_escaped = output_pdf.to_string_lossy().replace('\'', "''");
    format!(
        r#"$ErrorActionPreference = 'Stop'
$app = $null
$doc = $null
try {{
    $app = New-Object -ComObject '{prog_id}'
    $app.Visible = $false
    $doc = $app.Documents.Open('{in_escaped}', $false, $true)
    # wdFormatPDF = 17
    $doc.SaveAs([ref]'{out_escaped}', [ref]17)
}} finally {{
    if ($doc -ne $null) {{ $doc.Close($false) | Out-Null }}
    if ($app -ne $null) {{ $app.Quit() | Out-Null }}
}}"#
    )
}

/// 将 Word 文档（`.doc` / `.docx` / `.rtf` / `.odt`）转换为 PDF。
///
/// - Windows 平台优先尝试 Word COM / WPS COM（通过 PowerShell COM 适配层），失败或不可用时回退至 LibreOffice。
/// - Linux/macOS 平台自动使用 LibreOffice `--headless --convert-to pdf` 并在隔离临时配置目录下执行，避免用户目录锁冲突。
pub fn word_to_pdf(
    input: &Path,
    output_dir: &Path,
    options: &WordToPdfOptions,
) -> Result<WordToPdfResult, ConvertError> {
    if !input.is_file() {
        return Err(ConvertError::InputNotFound(input.to_path_buf()));
    }

    let ext = input
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(ext.as_str(), "doc" | "docx" | "rtf" | "odt") {
        return Err(ConvertError::UnsupportedFormat(format!(
            "word_to_pdf 仅支持 doc/docx/rtf/odt，收到: .{ext}"
        )));
    }

    std::fs::create_dir_all(output_dir)?;

    let detected = detect_available_engines();
    let candidate_order = resolve_engine_order(&detected, options);
    if candidate_order.is_empty() {
        return Err(ConvertError::NoAvailableEngine);
    }

    let stem = input
        .file_stem()
        .ok_or_else(|| ConvertError::UnsupportedFormat("无法解析输入文件名".to_string()))?;
    let expected_pdf = output_dir.join(format!("{}.pdf", stem.to_string_lossy()));

    let mut last_err: Option<ConvertError> = None;

    for info in candidate_order {
        let started = Instant::now();
        let attempt = match info.engine {
            ConvertEngine::WordCom => run_windows_com("Word.Application", input, &expected_pdf),
            ConvertEngine::WpsCom => run_windows_com("KWPS.Application", input, &expected_pdf)
                .or_else(|_| run_windows_com("WPS.Application", input, &expected_pdf)),
            ConvertEngine::LibreOffice => {
                let bin = info
                    .executable_path
                    .as_deref()
                    .unwrap_or_else(|| Path::new("soffice"));
                run_libreoffice_convert(bin, input, output_dir, &expected_pdf)
            }
        };

        match attempt {
            Ok(()) => {
                let meta = std::fs::metadata(&expected_pdf)?;
                return Ok(WordToPdfResult {
                    input_path: input.to_path_buf(),
                    output_path: expected_pdf,
                    engine_used: info.engine,
                    elapsed_ms: started.elapsed().as_millis(),
                    file_size_bytes: meta.len(),
                });
            }
            Err(err) => {
                last_err = Some(err);
                if !options.allow_fallback {
                    break;
                }
            }
        }
    }

    Err(last_err.unwrap_or(ConvertError::NoAvailableEngine))
}

/// 解析确定 `engine order`（所属模块：`engine`）。
fn resolve_engine_order(detected: &[EngineInfo], options: &WordToPdfOptions) -> Vec<EngineInfo> {
    let mut ordered = Vec::new();
    if let Some(pref) = options.preferred_engine {
        if let Some(info) = detected.iter().find(|e| e.engine == pref && e.available) {
            ordered.push(info.clone());
        }
        if !options.allow_fallback {
            return ordered;
        }
    }
    for info in detected {
        if info.available && !ordered.iter().any(|x| x.engine == info.engine) {
            ordered.push(info.clone());
        }
    }
    ordered
}

/// 去除 `win verbatim prefix`（所属模块：`engine`）。
#[cfg(windows)]
fn strip_win_verbatim_prefix(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

/// 执行 `windows com`（所属模块：`engine`）。
#[cfg(windows)]
fn run_windows_com(prog_id: &str, input: &Path, output_pdf: &Path) -> Result<(), ConvertError> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let abs_input = strip_win_verbatim_prefix(std::fs::canonicalize(input)?);
    let abs_output_dir = output_pdf
        .parent()
        .map(std::fs::canonicalize)
        .transpose()?
        .map(strip_win_verbatim_prefix)
        .unwrap_or_else(|| PathBuf::from("."));
    let abs_output = abs_output_dir.join(
        output_pdf
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("output.pdf")),
    );

    let script = build_windows_com_powershell_script(prog_id, &abs_input, &abs_output);
    let output = Command::new("powershell")
        .creation_flags(CREATE_NO_WINDOW)
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()?;

    if !output.status.success() {
        return Err(ConvertError::EngineExecutionFailed {
            engine: prog_id.to_string(),
            message: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    if !abs_output.is_file() {
        return Err(ConvertError::EngineExecutionFailed {
            engine: prog_id.to_string(),
            message: "COM 执行完成但未生成目标 PDF 文件".to_string(),
        });
    }
    Ok(())
}

/// 执行 `windows com`（所属模块：`engine`）。
#[cfg(not(windows))]
fn run_windows_com(prog_id: &str, _input: &Path, _output_pdf: &Path) -> Result<(), ConvertError> {
    Err(ConvertError::EngineExecutionFailed {
        engine: prog_id.to_string(),
        message: "非 Windows 平台不支持 COM 自动化调用".to_string(),
    })
}

/// 执行 `libreoffice convert`（所属模块：`engine`）。
fn run_libreoffice_convert(
    soffice_bin: &Path,
    input: &Path,
    output_dir: &Path,
    expected_pdf: &Path,
) -> Result<(), ConvertError> {
    let profile_dir = tempfile::Builder::new()
        .prefix("folio_lo_")
        .tempdir()?;
    let norm_profile = profile_dir.path().to_string_lossy().replace('\\', "/");
    let profile_url = if norm_profile.starts_with('/') {
        format!("file://{norm_profile}")
    } else {
        format!("file:///{norm_profile}")
    };

    let mut cmd = Command::new(soffice_bin);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd
        .env("HOME", profile_dir.path())
        .env("TMPDIR", profile_dir.path())
        .arg(format!("-env:UserInstallation={profile_url}"))
        .args(["--headless", "--norestore", "--nofirststartwizard", "--convert-to", "pdf", "--outdir"])
        .arg(output_dir)
        .arg(input)
        .output()?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        return Err(ConvertError::EngineExecutionFailed {
            engine: "libreoffice".to_string(),
            message: if stderr.is_empty() { stdout } else { stderr },
        });
    }

    if !expected_pdf.is_file() {
        return Err(ConvertError::EngineExecutionFailed {
            engine: "libreoffice".to_string(),
            message: format!("LibreOffice 未输出预期 PDF 文件: {}", expected_pdf.display()),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_available_engines_returns_all_three() {
        let engines = detect_available_engines();
        assert_eq!(engines.len(), 3);
        assert_eq!(engines[0].engine, ConvertEngine::WordCom);
        assert_eq!(engines[1].engine, ConvertEngine::WpsCom);
        assert_eq!(engines[2].engine, ConvertEngine::LibreOffice);

        #[cfg(not(windows))]
        {
            assert!(!engines[0].available);
            assert!(!engines[1].available);
        }
    }

    #[test]
    fn test_build_windows_com_script_contains_progid_and_wd_format_pdf() {
        let script = build_windows_com_powershell_script(
            "Word.Application",
            Path::new(r"C:\docs\o'hara.docx"),
            Path::new(r"C:\out\o'hara.pdf"),
        );
        assert!(script.contains("New-Object -ComObject 'Word.Application'"));
        assert!(script.contains("o''hara.docx"));
        assert!(script.contains("[ref]17"));
    }

    #[test]
    fn test_word_to_pdf_rejects_missing_or_invalid_ext() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("nope.docx");
        let err = word_to_pdf(&missing, dir.path(), &WordToPdfOptions::default()).unwrap_err();
        assert!(matches!(err, ConvertError::InputNotFound(_)));

        let bad_ext = dir.path().join("note.txt");
        std::fs::write(&bad_ext, "hello").unwrap();
        let err = word_to_pdf(&bad_ext, dir.path(), &WordToPdfOptions::default()).unwrap_err();
        assert!(matches!(err, ConvertError::UnsupportedFormat(_)));
    }
}
