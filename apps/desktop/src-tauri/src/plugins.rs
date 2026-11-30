use crate::storage;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::copy;
use std::path::PathBuf;
use std::time::Duration;

const MIN_PDFIUM_BYTES: u64 = 100 * 1024;
const MIN_PDF2DOCX_BYTES: u64 = 5 * 1024 * 1024;
const GITHUB_REPO: &str = "chaoGoogle/folio";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginStatus {
    pub id: String,
    pub name: String,
    pub installed: bool,
    pub valid: bool,
    pub path: String,
    pub size_bytes: u64,
    pub approx_size_mb: f64,
}

pub fn plugins_dir() -> PathBuf {
    let custom = storage::load_settings().plugin_dir;
    let trimmed = custom.trim();
    if !trimmed.is_empty() {
        return PathBuf::from(trimmed);
    }
    storage::default_plugin_dir()
}

pub fn pdfium_lib_filename() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "pdfium.dll"
    }
    #[cfg(target_os = "macos")]
    {
        "libpdfium.dylib"
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        "libpdfium.so"
    }
}

pub fn pdfium_path() -> PathBuf {
    plugins_dir().join(pdfium_lib_filename())
}

fn pdfium_part_path() -> PathBuf {
    plugins_dir().join(format!("{}.part", pdfium_lib_filename()))
}

pub fn verify_pdfium() -> Result<PathBuf, String> {
    let target = pdfium_path();
    let part = pdfium_part_path();
    if part.exists() {
        let _ = fs::remove_file(&part);
    }
    if !target.is_file() {
        return Err("Pdfium 渲染插件尚未安装".to_string());
    }
    let meta = fs::metadata(&target).map_err(|e| format!("无法读取 Pdfium 插件信息: {}", e))?;
    if meta.len() < MIN_PDFIUM_BYTES {
        let _ = fs::remove_file(&target);
        return Err(format!(
            "Pdfium 插件文件不完整（仅 {} 字节），已清理并需重新下载",
            meta.len()
        ));
    }
    Ok(target)
}

pub fn pdf2docx_filename() -> &'static str {
    #[cfg(target_os = "windows")]
    { "folio-pdf2docx.exe" }
    #[cfg(not(target_os = "windows"))]
    { "folio-pdf2docx" }
}

pub fn pdf2docx_path() -> PathBuf {
    plugins_dir().join(pdf2docx_filename())
}

fn pdf2docx_part_path() -> PathBuf {
    plugins_dir().join(format!("{}.part", pdf2docx_filename()))
}

pub fn verify_pdf2docx() -> Result<PathBuf, String> {
    let target = pdf2docx_path();
    let part = pdf2docx_part_path();
    if part.exists() {
        let _ = fs::remove_file(&part);
    }
    if !target.is_file() {
        return Err("PDF 转 Word 高保真引擎 (pdf2docx) 尚未安装".to_string());
    }
    let meta = fs::metadata(&target).map_err(|e| format!("无法读取 pdf2docx 插件信息: {}", e))?;
    if meta.len() < MIN_PDF2DOCX_BYTES {
        let _ = fs::remove_file(&target);
        return Err(format!(
            "pdf2docx 插件文件不完整（仅 {} 字节），已清理并需重新下载",
            meta.len()
        ));
    }
    #[cfg(target_os = "windows")]
    {
        use std::io::Read;
        let mut magic = [0u8; 2];
        let valid_pe = File::open(&target).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && magic == *b"MZ";
        if !valid_pe {
            let _ = fs::remove_file(&target);
            return Err("pdf2docx 插件文件头损坏，已自动清理，请重新下载".to_string());
        }
    }
    Ok(target)
}

pub fn delete_pdf2docx() -> Result<(), String> {
    let target = pdf2docx_path();
    let part = pdf2docx_part_path();
    if part.exists() {
        let _ = fs::remove_file(&part);
    }
    if target.exists() {
        fs::remove_file(&target).map_err(|e| format!("删除 pdf2docx 插件失败（可能正被占用）: {}", e))?;
        storage::log_line("INFO", "plugins", &format!("已删除 pdf2docx 插件: {}", target.display()));
    }
    Ok(())
}

pub fn install_pdf2docx(use_cn_mirror: bool) -> Result<PathBuf, String> {
    let dir = plugins_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建插件目录失败 ({}): {}", dir.display(), e))?;
    if let Ok(p) = verify_pdf2docx() {
        return Ok(p);
    }

    let settings = storage::load_settings();
    let fname = pdf2docx_filename();
    let official_url = format!(
        "https://github.com/{}/releases/latest/download/{}",
        GITHUB_REPO, fname
    );
    let mut urls: Vec<String> = Vec::new();
    let gitee = settings.gitee_repo.trim().trim_matches('/');
    let effective_gitee = if gitee.is_empty() { "nizhongchao/folio" } else { gitee };
    if use_cn_mirror {
        urls.push(format!("https://gitee.com/{}/releases/download/latest/{}", effective_gitee, fname));
        urls.push(format!("https://gh-proxy.com/{}", official_url));
    }
    urls.push(official_url);

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(240)))
        .build()
        .into();

    let mut last_err = String::new();
    let mut resp_opt = None;
    for url in &urls {
        storage::log_line("INFO", "plugins", &format!("开始下载 pdf2docx 插件: {}", url));
        match agent
            .get(url)
            .header("User-Agent", &format!("Folio/{}", env!("CARGO_PKG_VERSION")))
            .call()
        {
            Ok(r) => {
                resp_opt = Some(r);
                break;
            }
            Err(e) => {
                last_err = format!("{}", e);
                storage::log_line("WARN", "plugins", &format!("pdf2docx 下载源失败 ({}): {}", url, last_err));
            }
        }
    }

    let resp = resp_opt.ok_or_else(|| format!("下载 pdf2docx 高保真引擎失败（请检查网络）: {}", last_err))?;
    let part_path = pdf2docx_part_path();
    let target = pdf2docx_path();
    {
        let mut out = File::create(&part_path).map_err(|e| format!("创建临时插件文件失败: {}", e))?;
        let mut reader = resp.into_body().into_reader();
        copy(&mut reader, &mut out).map_err(|e| format!("写入 pdf2docx 插件失败: {}", e))?;
    }

    let written_size = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    if written_size < MIN_PDF2DOCX_BYTES {
        let _ = fs::remove_file(&part_path);
        return Err(format!("下载的 pdf2docx 插件异常过小 ({} 字节)，请重试", written_size));
    }

    if target.exists() {
        let _ = fs::remove_file(&target);
    }
    fs::rename(&part_path, &target).map_err(|e| format!("安装 pdf2docx 插件失败: {}", e))?;
    storage::log_line(
        "INFO",
        "plugins",
        &format!("pdf2docx 插件安装完成: {} ({} bytes)", target.display(), written_size),
    );
    Ok(target)
}

pub fn plugin_statuses() -> Vec<PluginStatus> {
    let p = pdfium_path();
    let meta = fs::metadata(&p).ok();
    let installed = p.is_file();
    let size_bytes = meta.map(|m| m.len()).unwrap_or(0);
    let valid = installed && size_bytes >= MIN_PDFIUM_BYTES;

    let p2 = pdf2docx_path();
    let meta2 = fs::metadata(&p2).ok();
    let installed2 = p2.is_file();
    let size_bytes2 = meta2.map(|m| m.len()).unwrap_or(0);
    let valid2 = installed2 && size_bytes2 >= MIN_PDF2DOCX_BYTES;

    vec![
        PluginStatus {
            id: "pdfium".to_string(),
            name: "Pdfium 高清渲染插件（PDF 转图片）".to_string(),
            installed,
            valid,
            path: p.to_string_lossy().to_string(),
            size_bytes,
            approx_size_mb: 4.0,
        },
        PluginStatus {
            id: "pdf2docx".to_string(),
            name: "pdf2docx 高保真排版引擎（PDF 转 Word 零错位）".to_string(),
            installed: installed2,
            valid: valid2,
            path: p2.to_string_lossy().to_string(),
            size_bytes: size_bytes2,
            approx_size_mb: 28.0,
        },
    ]
}

pub fn delete_pdfium() -> Result<(), String> {
    let target = pdfium_path();
    let part = pdfium_part_path();
    if part.exists() {
        let _ = fs::remove_file(&part);
    }
    if target.exists() {
        fs::remove_file(&target).map_err(|e| format!("删除 Pdfium 插件失败（可能正被占用）: {}", e))?;
        storage::log_line("INFO", "plugins", &format!("已删除 Pdfium 插件: {}", target.display()));
    }
    Ok(())
}

pub fn ensure_pdfium(use_cn_mirror: bool) -> Result<PathBuf, String> {
    if let Ok(p) = verify_pdfium() {
        return Ok(p);
    }
    install_pdfium(use_cn_mirror)
}

pub fn install_pdfium(use_cn_mirror: bool) -> Result<PathBuf, String> {
    let dir = plugins_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建插件目录失败 ({}): {}", dir.display(), e))?;

    if let Ok(p) = verify_pdfium() {
        return Ok(p);
    }

    #[cfg(target_os = "windows")]
    let (official_url, entry_suffix) = (
        "https://github.com/bblanchon/pdfium-binaries/releases/latest/download/pdfium-win-x64.tgz",
        "bin/pdfium.dll",
    );
    #[cfg(target_os = "macos")]
    let (official_url, entry_suffix) = (
        "https://github.com/bblanchon/pdfium-binaries/releases/latest/download/pdfium-mac-arm64.tgz",
        "lib/libpdfium.dylib",
    );
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let (official_url, entry_suffix) = (
        "https://github.com/bblanchon/pdfium-binaries/releases/latest/download/pdfium-linux-x64.tgz",
        "lib/libpdfium.so",
    );

    let mut urls: Vec<String> = Vec::new();
    if use_cn_mirror {
        urls.push(format!("https://gh-proxy.com/{}", official_url));
    }
    urls.push(official_url.to_string());

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .into();

    let mut last_err = String::new();
    let mut resp_opt = None;

    for url in &urls {
        storage::log_line("INFO", "plugins", &format!("开始下载 Pdfium: {}", url));
        match agent
            .get(url)
            .header("User-Agent", &format!("Folio/{}", env!("CARGO_PKG_VERSION")))
            .call()
        {
            Ok(r) => {
                resp_opt = Some(r);
                break;
            }
            Err(e) => {
                last_err = format!("{}", e);
                storage::log_line("WARN", "plugins", &format!("下载源失败 ({}): {}", url, last_err));
            }
        }
    }

    let resp = resp_opt.ok_or_else(|| format!("下载 Pdfium 插件失败（请检查网络）: {}", last_err))?;

    let gz = flate2::read::GzDecoder::new(resp.into_body().into_reader());
    let mut archive = tar::Archive::new(gz);

    let part_path = pdfium_part_path();
    let target = pdfium_path();
    let mut found = false;

    let entries = archive
        .entries()
        .map_err(|e| format!("解析 Pdfium 压缩包失败: {}", e))?;

    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| format!("读取 Pdfium 归档条目失败: {}", e))?;
        let path_str = entry
            .path()
            .map_err(|e| format!("读取条目路径失败: {}", e))?
            .to_string_lossy()
            .replace('\\', "/");

        if path_str.ends_with(entry_suffix) {
            let mut out = File::create(&part_path)
                .map_err(|e| format!("创建临时插件文件失败: {}", e))?;
            copy(&mut entry, &mut out)
                .map_err(|e| format!("解压 Pdfium 插件失败: {}", e))?;
            found = true;
            break;
        }
    }

    if !found {
        let _ = fs::remove_file(&part_path);
        return Err(format!("Pdfium 归档中未找到 {}", entry_suffix));
    }

    let written_size = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    if written_size < MIN_PDFIUM_BYTES {
        let _ = fs::remove_file(&part_path);
        return Err(format!("解压出的 Pdfium 文件异常过小 ({} 字节)", written_size));
    }

    if target.exists() {
        let _ = fs::remove_file(&target);
    }
    fs::rename(&part_path, &target)
        .map_err(|e| format!("安装 Pdfium 插件失败: {}", e))?;

    storage::log_line(
        "INFO",
        "plugins",
        &format!("Pdfium 插件安装完成: {} ({} bytes)", target.display(), written_size),
    );
    Ok(target)
}
