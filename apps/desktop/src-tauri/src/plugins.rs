use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::copy;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginStatus {
    pub id: String,
    pub name: String,
    pub installed: bool,
    pub path: String,
    pub approx_size_mb: f64,
}

pub fn plugins_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("Folio").join("plugins")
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

pub fn plugin_statuses() -> Vec<PluginStatus> {
    let p = pdfium_path();
    vec![PluginStatus {
        id: "pdfium".to_string(),
        name: "Pdfium 高清渲染插件".to_string(),
        installed: p.is_file(),
        path: p.to_string_lossy().to_string(),
        approx_size_mb: 4.0,
    }]
}

pub fn ensure_pdfium() -> Result<PathBuf, String> {
    let target = pdfium_path();
    if target.is_file() {
        return Ok(target);
    }
    install_pdfium()
}

pub fn install_pdfium() -> Result<PathBuf, String> {
    let dir = plugins_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建插件目录失败 ({}): {}", dir.display(), e))?;

    let target = pdfium_path();
    if target.is_file() {
        return Ok(target);
    }

    #[cfg(target_os = "windows")]
    let (download_url, entry_suffix) = (
        "https://github.com/bblanchon/pdfium-binaries/releases/latest/download/pdfium-win-x64.tgz",
        "bin/pdfium.dll",
    );
    #[cfg(target_os = "macos")]
    let (download_url, entry_suffix) = (
        "https://github.com/bblanchon/pdfium-binaries/releases/latest/download/pdfium-mac-arm64.tgz",
        "lib/libpdfium.dylib",
    );
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    let (download_url, entry_suffix) = (
        "https://github.com/bblanchon/pdfium-binaries/releases/latest/download/pdfium-linux-x64.tgz",
        "lib/libpdfium.so",
    );

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .into();

    let resp = agent
        .get(download_url)
        .header("User-Agent", &format!("Folio/{}", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| format!("下载 Pdfium 插件失败（请检查网络）: {}", e))?;

    let gz = flate2::read::GzDecoder::new(resp.into_body().into_reader());
    let mut archive = tar::Archive::new(gz);

    let part_path = dir.join(format!("{}.part", pdfium_lib_filename()));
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

    if target.exists() {
        let _ = fs::remove_file(&target);
    }
    fs::rename(&part_path, &target)
        .map_err(|e| format!("安装 Pdfium 插件失败: {}", e))?;

    Ok(target)
}
