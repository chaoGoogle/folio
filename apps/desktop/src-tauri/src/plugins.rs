use crate::storage;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{copy, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MIN_X2T_BIN_BYTES: u64 = 5 * 1024 * 1024;
const MIN_X2T_ZIP_BYTES: u64 = 10 * 1024 * 1024;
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginProgressEvent {
    pub id: String,
    pub phase: String,
    pub percent: u8,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
}

pub fn plugins_dir() -> PathBuf {
    let custom = storage::load_settings().plugin_dir;
    let trimmed = custom.trim();
    if !trimmed.is_empty() {
        return PathBuf::from(trimmed);
    }
    storage::default_plugin_dir()
}

pub fn x2t_dir() -> PathBuf {
    plugins_dir().join("x2t")
}

pub fn x2t_bin_filename() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "x2t.exe"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "x2t"
    }
}

pub fn x2t_bin_path() -> PathBuf {
    x2t_dir().join(x2t_bin_filename())
}

fn x2t_archive_filename() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "folio-x2t-win-x64.zip"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "folio-x2t-linux-x64.zip"
    }
}

fn dir_size_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total = total.saturating_add(dir_size_bytes(&p));
        } else if let Ok(m) = entry.metadata() {
            total = total.saturating_add(m.len());
        }
    }
    total
}

pub fn verify_x2t() -> Result<PathBuf, String> {
    let target = x2t_bin_path();
    let part_zip = plugins_dir().join("folio-x2t.zip.part");
    if part_zip.exists() {
        let _ = fs::remove_file(&part_zip);
    }
    if !target.is_file() {
        return Err("ONLYOFFICE x2t 全能转换引擎尚未安装".to_string());
    }
    let meta = fs::metadata(&target).map_err(|e| format!("无法读取 x2t 插件信息: {}", e))?;
    if meta.len() < MIN_X2T_BIN_BYTES {
        return Err(format!(
            "x2t 核心文件不完整（仅 {} 字节），请重新下载",
            meta.len()
        ));
    }
    #[cfg(target_os = "windows")]
    {
        let mut magic = [0u8; 2];
        let valid_pe = File::open(&target)
            .and_then(|mut f| f.read_exact(&mut magic))
            .is_ok()
            && magic == *b"MZ";
        if !valid_pe {
            return Err("x2t.exe 文件头损坏，请删除后重新下载".to_string());
        }
        let pdf_dll = x2t_dir().join("PdfFile.dll");
        let kernel_dll = x2t_dir().join("kernel.dll");
        if !pdf_dll.is_file() || !kernel_dll.is_file() {
            return Err("x2t 插件缺少配套动态库 (PdfFile.dll / kernel.dll)，请重新下载".to_string());
        }
    }
    Ok(target)
}

pub fn delete_x2t() -> Result<(), String> {
    let dir = x2t_dir();
    let part_zip = plugins_dir().join("folio-x2t.zip.part");
    let staging_dir = plugins_dir().join("x2t.staging");
    if part_zip.exists() {
        let _ = fs::remove_file(&part_zip);
    }
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    if dir.exists() {
        fs::remove_dir_all(&dir)
            .map_err(|e| format!("删除 ONLYOFFICE x2t 插件失败（可能正被占用）: {}", e))?;
        storage::log_line(
            "INFO",
            "plugins",
            &format!("已删除 ONLYOFFICE x2t 插件: {}", dir.display()),
        );
    }
    Ok(())
}

pub fn ensure_x2t(use_cn_mirror: bool) -> Result<PathBuf, String> {
    if let Ok(p) = verify_x2t() {
        return Ok(p);
    }
    install_x2t_with_progress(use_cn_mirror, |_| {})
}

pub fn install_x2t_with_progress<F>(use_cn_mirror: bool, mut on_progress: F) -> Result<PathBuf, String>
where
    F: FnMut(PluginProgressEvent),
{
    let base_dir = plugins_dir();
    fs::create_dir_all(&base_dir)
        .map_err(|e| format!("创建插件目录失败 ({}): {}", base_dir.display(), e))?;
    if let Ok(p) = verify_x2t() {
        on_progress(PluginProgressEvent {
            id: "x2t".to_string(),
            phase: "done".to_string(),
            percent: 100,
            downloaded_bytes: 0,
            total_bytes: 0,
        });
        return Ok(p);
    }

    on_progress(PluginProgressEvent {
        id: "x2t".to_string(),
        phase: "connecting".to_string(),
        percent: 2,
        downloaded_bytes: 0,
        total_bytes: 0,
    });

    let settings = storage::load_settings();
    let archive_name = x2t_archive_filename();
    let official_url = format!(
        "https://github.com/{}/releases/latest/download/{}",
        GITHUB_REPO, archive_name
    );
    let mut urls: Vec<String> = Vec::new();
    let gitee = settings.gitee_repo.trim().trim_matches('/');
    let effective_gitee = if gitee.is_empty() {
        "nizhongchao/folio"
    } else {
        gitee
    };
    if use_cn_mirror {
        urls.push(format!(
            "https://gitee.com/{}/releases/download/latest/{}",
            effective_gitee, archive_name
        ));
        urls.push(format!("https://gh-proxy.com/{}", official_url));
    }
    urls.push(official_url);

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(300)))
        .build()
        .into();

    let mut last_err = String::new();
    let mut resp_opt = None;
    for url in &urls {
        storage::log_line(
            "INFO",
            "plugins",
            &format!("开始下载 ONLYOFFICE x2t 插件: {}", url),
        );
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
                storage::log_line(
                    "WARN",
                    "plugins",
                    &format!("x2t 下载源失败 ({}): {}", url, last_err),
                );
            }
        }
    }

    let resp = resp_opt
        .ok_or_else(|| format!("下载 ONLYOFFICE x2t 全能引擎失败（请检查网络）: {}", last_err))?;

    let total_bytes: u64 = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(50 * 1024 * 1024);

    let part_zip = base_dir.join("folio-x2t.zip.part");
    {
        let mut out =
            File::create(&part_zip).map_err(|e| format!("创建临时插件压缩包失败: {}", e))?;
        let mut reader = resp.into_body().into_reader();
        let mut buf = vec![0u8; 64 * 1024];
        let mut downloaded: u64 = 0;
        let mut last_pct: u8 = 2;
        let mut last_emit = Instant::now();
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("读取 x2t 插件下载流失败: {}", e))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])
                .map_err(|e| format!("写入 x2t 插件压缩包失败: {}", e))?;
            downloaded = downloaded.saturating_add(n as u64);
            let pct = (((downloaded as f64 / total_bytes.max(1) as f64) * 82.0) as u8).clamp(3, 85);
            if pct != last_pct || last_emit.elapsed() >= Duration::from_millis(150) {
                last_pct = pct;
                last_emit = Instant::now();
                on_progress(PluginProgressEvent {
                    id: "x2t".to_string(),
                    phase: "downloading".to_string(),
                    percent: pct,
                    downloaded_bytes: downloaded,
                    total_bytes,
                });
            }
        }
    }

    let zip_size = fs::metadata(&part_zip).map(|m| m.len()).unwrap_or(0);
    if zip_size < MIN_X2T_ZIP_BYTES {
        let _ = fs::remove_file(&part_zip);
        return Err(format!(
            "下载的 x2t 插件包异常过小 ({} 字节)，请重试",
            zip_size
        ));
    }

    on_progress(PluginProgressEvent {
        id: "x2t".to_string(),
        phase: "extracting".to_string(),
        percent: 87,
        downloaded_bytes: zip_size,
        total_bytes: zip_size,
    });

    let staging_dir = base_dir.join("x2t.staging");
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    fs::create_dir_all(&staging_dir)
        .map_err(|e| format!("创建临时解压目录失败: {}", e))?;

    {
        let f = File::open(&part_zip).map_err(|e| format!("打开 x2t 压缩包失败: {}", e))?;
        let mut archive = zip::ZipArchive::new(f)
            .map_err(|e| format!("解析 x2t 压缩包失败: {}", e))?;
        let total_entries = archive.len().max(1);
        for i in 0..archive.len() {
            let mut entry = archive
                .by_index(i)
                .map_err(|e| format!("读取 x2t 归档条目失败: {}", e))?;
            let raw_name = entry
                .name()
                .map_err(|e| format!("读取条目名失败: {}", e))?
                .replace('\\', "/");
            let trimmed = raw_name
                .strip_prefix("converter/")
                .or_else(|| raw_name.strip_prefix("x2t/"))
                .unwrap_or(&raw_name);
            if trimmed.is_empty() || trimmed.contains("..") || trimmed.starts_with('/') {
                continue;
            }
            let out_path = staging_dir.join(trimmed);
            if raw_name.ends_with('/') {
                fs::create_dir_all(&out_path)
                    .map_err(|e| format!("创建插件子目录失败: {}", e))?;
            } else {
                if let Some(parent) = out_path.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("创建插件父目录失败: {}", e))?;
                }
                let mut out_file = File::create(&out_path)
                    .map_err(|e| format!("解压插件文件失败 ({}): {}", trimmed, e))?;
                copy(&mut entry, &mut out_file)
                    .map_err(|e| format!("写入解压文件失败 ({}): {}", trimmed, e))?;
            }
            if i % 4 == 0 {
                let epct = 87 + (((i + 1) as f64 / total_entries as f64) * 10.0) as u8;
                on_progress(PluginProgressEvent {
                    id: "x2t".to_string(),
                    phase: "extracting".to_string(),
                    percent: epct.clamp(87, 97),
                    downloaded_bytes: zip_size,
                    total_bytes: zip_size,
                });
            }
        }
    }
    let _ = fs::remove_file(&part_zip);

    let final_dir = x2t_dir();
    if final_dir.exists() {
        let _ = fs::remove_dir_all(&final_dir);
    }
    fs::rename(&staging_dir, &final_dir)
        .map_err(|e| format!("安装 x2t 插件目录失败: {}", e))?;

    let verified = verify_x2t()?;
    let total_bytes_dir = dir_size_bytes(&final_dir);
    on_progress(PluginProgressEvent {
        id: "x2t".to_string(),
        phase: "done".to_string(),
        percent: 100,
        downloaded_bytes: zip_size,
        total_bytes: zip_size,
    });
    storage::log_line(
        "INFO",
        "plugins",
        &format!(
            "ONLYOFFICE x2t 插件安装完成: {} (共 {} bytes)",
            verified.display(),
            total_bytes_dir
        ),
    );
    Ok(verified)
}

pub fn plugin_statuses() -> Vec<PluginStatus> {
    let dir = x2t_dir();
    let bin = x2t_bin_path();
    let installed = bin.is_file();
    let valid = verify_x2t().is_ok();
    let size_bytes = if dir.is_dir() { dir_size_bytes(&dir) } else { 0 };

    vec![PluginStatus {
        id: "x2t".to_string(),
        name: "ONLYOFFICE x2t 全能转换引擎（PDF 转 Word / OFD 转 PDF / PDF 转图片 / Markdown）".to_string(),
        installed,
        valid,
        path: bin.to_string_lossy().to_string(),
        size_bytes,
        approx_size_mb: 47.5,
    }]
}
