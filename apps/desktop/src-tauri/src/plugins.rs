//! 按需下载插件管理与本机硬件画像模块：
//! - 支持 ONLYOFFICE x2t 与飞桨 PaddleOCR PP-StructureV3 的并发流式下载、解压、版本校验与清理
//! - 维护全局活跃下载状态（ACTIVE_DOWNLOADS），防止同插件重复下载并支持 UI 切换后实时恢复进度条
//! - 自动检测 CPU / 内存 / GPU，为飞桨推荐「轻量模型」或「全量模型」档位

use crate::storage;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{copy, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MIN_X2T_BIN_BYTES: u64 = 5 * 1024 * 1024;
const MIN_X2T_ZIP_BYTES: u64 = 10 * 1024 * 1024;
const MIN_PP_ZIP_BYTES: u64 = 20 * 1024 * 1024;
const PP_RUNTIME_STAMP: &str = "v2-doc-parser-nomkldnn";
const GITHUB_REPO: &str = "chaoGoogle/folio";

static ACTIVE_DOWNLOADS: OnceLock<Mutex<HashMap<String, PluginProgressEvent>>> = OnceLock::new();

fn active_downloads_map() -> &'static Mutex<HashMap<String, PluginProgressEvent>> {
    ACTIVE_DOWNLOADS.get_or_init(|| Mutex::new(HashMap::new()))
}

struct ActiveDownloadGuard {
    id: String,
}

impl ActiveDownloadGuard {
    fn acquire(id: &str) -> Result<Self, String> {
        let mut map = active_downloads_map()
            .lock()
            .map_err(|_| "插件下载锁异常".to_string())?;
        if map.contains_key(id) {
            return Err("该插件正在下载中，请勿重复点击".to_string());
        }
        map.insert(
            id.to_string(),
            PluginProgressEvent {
                id: id.to_string(),
                phase: "connecting".to_string(),
                percent: 2,
                downloaded_bytes: 0,
                total_bytes: 0,
            },
        );
        Ok(Self { id: id.to_string() })
    }
}

impl Drop for ActiveDownloadGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = active_downloads_map().lock() {
            map.remove(&self.id);
        }
    }
}

fn record_download_progress(ev: &PluginProgressEvent) {
    if let Ok(mut map) = active_downloads_map().lock() {
        map.insert(ev.id.clone(), ev.clone());
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginStatus {
    pub id: String,
    pub name: String,
    pub installed: bool,
    pub valid: bool,
    pub path: String,
    pub size_bytes: u64,
    pub approx_size_mb: f64,
    #[serde(default)]
    pub downloading: bool,
    #[serde(default)]
    pub progress_percent: u8,
    #[serde(default)]
    pub progress_phase: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginProgressEvent {
    pub id: String,
    pub phase: String,
    pub percent: u8,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareProfile {
    pub cpu_cores: usize,
    pub total_ram_gb: f64,
    pub has_nvidia_gpu: bool,
    pub gpu_name: String,
    /// Recommended PP-StructureV3 tier: "full" | "lite"
    pub recommended_tier: String,
    pub reason: String,
}

pub fn detect_hardware_profile() -> HardwareProfile {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);

    let total_ram_gb = detect_total_ram_gb();
    let (has_nvidia_gpu, gpu_name) = detect_nvidia_gpu();
    let gpu_note = if has_nvidia_gpu {
        format!(" · 检测到 GPU: {}（当前便携包采用 CPU 多线程推理，免装 2 GB CUDA）", gpu_name)
    } else {
        " · 当前便携包采用 CPU 多线程推理（免装 CUDA）".to_string()
    };

    let (recommended_tier, reason) = if total_ram_gb >= 15.5 && cpu_cores >= 8 {
        (
            "full".to_string(),
            format!(
                "检测到 {} 核 CPU / {:.1} GB 内存{}，推荐使用全量模型（最高排版与复杂表格精度）",
                cpu_cores, total_ram_gb, gpu_note
            ),
        )
    } else {
        (
            "lite".to_string(),
            format!(
                "检测到 {} 核 CPU / {:.1} GB 内存{}，自动推荐轻量模型（PP-DocLayout-M + PP-OCRv5_mobile，省内存且响应快）",
                cpu_cores, total_ram_gb, gpu_note
            ),
        )
    };

    HardwareProfile {
        cpu_cores,
        total_ram_gb: (total_ram_gb * 10.0).round() / 10.0,
        has_nvidia_gpu,
        gpu_name,
        recommended_tier,
        reason,
    }
}

pub fn resolve_pp_tier(setting_tier: &str) -> &'static str {
    match setting_tier.trim().to_ascii_lowercase().as_str() {
        "full" => "full",
        "lite" => "lite",
        _ => {
            if detect_hardware_profile().recommended_tier == "full" {
                "full"
            } else {
                "lite"
            }
        }
    }
}

fn detect_total_ram_gb() -> f64 {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let out = Command::new("powershell.exe")
            .creation_flags(0x0800_0000)
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "(Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory",
            ])
            .output();
        if let Ok(o) = out {
            if o.status.success() {
                if let Ok(bytes) = String::from_utf8_lossy(&o.stdout).trim().parse::<u64>() {
                    return bytes as f64 / (1024.0 * 1024.0 * 1024.0);
                }
            }
        }
        8.0
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(content) = fs::read_to_string("/proc/meminfo") {
            for line in content.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:") {
                    if let Some(kb_str) = rest.split_whitespace().next() {
                        if let Ok(kb) = kb_str.parse::<u64>() {
                            return kb as f64 / (1024.0 * 1024.0);
                        }
                    }
                }
            }
        }
        8.0
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        8.0
    }
}

fn detect_nvidia_gpu() -> (bool, String) {
    let mut cmd = Command::new("nvidia-smi");
    cmd.args(["--query-gpu=name", "--format=csv,noheader"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    if let Ok(out) = cmd.output() {
        if out.status.success() {
            let name = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            if !name.is_empty() {
                return (true, name);
            }
        }
    }
    (false, String::new())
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

pub fn ppstructure_dir() -> PathBuf {
    plugins_dir().join("pp-structurev3")
}

pub fn ppstructure_python_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        ppstructure_dir().join("python.exe")
    }
    #[cfg(not(target_os = "windows"))]
    {
        ppstructure_dir().join("bin").join("python3")
    }
}

pub fn ppstructure_worker_path() -> PathBuf {
    ppstructure_dir().join("pp_structure_worker.py")
}

pub fn ppstructure_models_dir() -> PathBuf {
    ppstructure_dir().join("models")
}

fn ppstructure_archive_filename() -> &'static str {
    "folio-ppstructurev3-win-x64.zip"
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

fn download_and_extract_zip<F>(
    plugin_id: &str,
    archive_name: &str,
    min_zip_bytes: u64,
    default_est_bytes: u64,
    strip_prefixes: &[&str],
    target_dir: &Path,
    use_cn_mirror: bool,
    on_progress: &mut F,
) -> Result<(), String>
where
    F: FnMut(PluginProgressEvent),
{
    let _guard = ActiveDownloadGuard::acquire(plugin_id)?;
    let emit = |on_progress: &mut F, ev: PluginProgressEvent| {
        record_download_progress(&ev);
        on_progress(ev);
    };

    let base_dir = plugins_dir();
    fs::create_dir_all(&base_dir)
        .map_err(|e| format!("创建插件目录失败 ({}): {}", base_dir.display(), e))?;

    emit(
        on_progress,
        PluginProgressEvent {
            id: plugin_id.to_string(),
            phase: "connecting".to_string(),
            percent: 2,
            downloaded_bytes: 0,
            total_bytes: default_est_bytes,
        },
    );

    let settings = storage::load_settings();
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
    let gitee_url = format!(
        "https://gitee.com/{}/releases/download/latest/{}",
        effective_gitee, archive_name
    );

    // Fast 4s reachability check on Gitee first: if smooth, prefer domestic Gitee; otherwise fallback to GitHub
    let probe_agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(4)))
        .build()
        .into();
    let gitee_ok = probe_agent
        .head(&gitee_url)
        .header("User-Agent", &format!("Folio/{}", env!("CARGO_PKG_VERSION")))
        .call()
        .is_ok();
    if gitee_ok {
        storage::log_line("INFO", "plugins", &format!("Gitee 连通性检测通畅，优先从国内 Gitee 下载: {}", gitee_url));
        urls.push(gitee_url);
    } else {
        storage::log_line("INFO", "plugins", &format!("Gitee 暂不可达或文件超限未同步，自动切换 GitHub 线路: {}", official_url));
        if use_cn_mirror {
            urls.push(format!("https://gh-proxy.com/{}", official_url));
        }
    }
    urls.push(official_url);

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(600)))
        .build()
        .into();

    let mut last_err = String::new();
    let mut resp_opt = None;
    for url in &urls {
        storage::log_line(
            "INFO",
            "plugins",
            &format!("开始下载插件 [{}]: {}", plugin_id, url),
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
                    &format!("插件 [{}] 下载源失败 ({}): {}", plugin_id, url, last_err),
                );
            }
        }
    }

    let resp = resp_opt
        .ok_or_else(|| format!("下载插件 [{}] 失败（请检查网络）: {}", plugin_id, last_err))?;

    let total_bytes: u64 = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(default_est_bytes);

    let part_zip = base_dir.join(format!("{}.zip.part", plugin_id));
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
                .map_err(|e| format!("读取插件下载流失败: {}", e))?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])
                .map_err(|e| format!("写入插件压缩包失败: {}", e))?;
            downloaded = downloaded.saturating_add(n as u64);
            let pct = (((downloaded as f64 / total_bytes.max(1) as f64) * 82.0) as u8).clamp(3, 85);
            if pct != last_pct || last_emit.elapsed() >= Duration::from_millis(180) {
                last_pct = pct;
                last_emit = Instant::now();
                emit(
                    on_progress,
                    PluginProgressEvent {
                        id: plugin_id.to_string(),
                        phase: "downloading".to_string(),
                        percent: pct,
                        downloaded_bytes: downloaded,
                        total_bytes,
                    },
                );
            }
        }
    }

    let zip_size = fs::metadata(&part_zip).map(|m| m.len()).unwrap_or(0);
    if zip_size < min_zip_bytes {
        let _ = fs::remove_file(&part_zip);
        return Err(format!(
            "下载的插件包异常过小 ({} 字节)，请重试",
            zip_size
        ));
    }

    emit(
        on_progress,
        PluginProgressEvent {
            id: plugin_id.to_string(),
            phase: "extracting".to_string(),
            percent: 87,
            downloaded_bytes: zip_size,
            total_bytes: zip_size,
        },
    );

    let staging_dir = base_dir.join(format!("{}.staging", plugin_id));
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    fs::create_dir_all(&staging_dir)
        .map_err(|e| format!("创建临时解压目录失败: {}", e))?;

    {
        let f = File::open(&part_zip).map_err(|e| format!("打开压缩包失败: {}", e))?;
        let mut archive = zip::ZipArchive::new(f)
            .map_err(|e| format!("解析压缩包失败: {}", e))?;
        let total_entries = archive.len().max(1);
        for i in 0..archive.len() {
            let mut entry = archive
                .by_index(i)
                .map_err(|e| format!("读取归档条目失败: {}", e))?;
            let raw_name = entry
                .name()
                .map_err(|e| format!("读取条目名失败: {}", e))?
                .replace('\\', "/");
            let mut trimmed = raw_name.as_str();
            for pfx in strip_prefixes {
                if let Some(rest) = trimmed.strip_prefix(pfx) {
                    trimmed = rest;
                    break;
                }
            }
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
            if i % 20 == 0 {
                let epct = 87 + (((i + 1) as f64 / total_entries as f64) * 11.0) as u8;
                emit(
                    on_progress,
                    PluginProgressEvent {
                        id: plugin_id.to_string(),
                        phase: "extracting".to_string(),
                        percent: epct.clamp(87, 98),
                        downloaded_bytes: zip_size,
                        total_bytes: zip_size,
                    },
                );
            }
        }
    }
    let _ = fs::remove_file(&part_zip);

    if target_dir.exists() {
        let _ = fs::remove_dir_all(target_dir);
    }
    fs::rename(&staging_dir, target_dir)
        .map_err(|e| format!("安装插件目录失败: {}", e))?;

    emit(
        on_progress,
        PluginProgressEvent {
            id: plugin_id.to_string(),
            phase: "done".to_string(),
            percent: 100,
            downloaded_bytes: zip_size,
            total_bytes: zip_size,
        },
    );
    Ok(())
}

pub fn verify_x2t() -> Result<PathBuf, String> {
    let target = x2t_bin_path();
    let part_zip = plugins_dir().join("x2t.zip.part");
    if part_zip.exists() && !is_plugin_downloading("x2t") {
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

fn is_plugin_downloading(id: &str) -> bool {
    active_downloads_map()
        .lock()
        .map(|m| m.contains_key(id))
        .unwrap_or(false)
}

pub fn delete_x2t() -> Result<(), String> {
    if is_plugin_downloading("x2t") {
        return Err("ONLYOFFICE x2t 正在下载中，请等待完成后再删除".to_string());
    }
    let dir = x2t_dir();
    let part_zip = plugins_dir().join("x2t.zip.part");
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
    download_and_extract_zip(
        "x2t",
        x2t_archive_filename(),
        MIN_X2T_ZIP_BYTES,
        50 * 1024 * 1024,
        &["converter/", "x2t/"],
        &x2t_dir(),
        use_cn_mirror,
        &mut on_progress,
    )?;
    let verified = verify_x2t()?;
    storage::log_line(
        "INFO",
        "plugins",
        &format!("ONLYOFFICE x2t 插件安装完成: {}", verified.display()),
    );
    Ok(verified)
}

pub fn verify_ppstructure() -> Result<(PathBuf, PathBuf), String> {
    let py = ppstructure_python_path();
    let worker = ppstructure_worker_path();
    let stamp = ppstructure_dir().join(".folio_pp_ver");
    if !py.is_file() || !worker.is_file() {
        return Err("PaddleOCR PP-StructureV3 深度排版引擎尚未安装".to_string());
    }
    let stamp_ok = fs::read_to_string(&stamp)
        .map(|s| s.trim() == PP_RUNTIME_STAMP)
        .unwrap_or(false);
    let worker_ok = fs::read_to_string(&worker)
        .map(|s| s.contains("enable_mkldnn=False"))
        .unwrap_or(false);
    if !stamp_ok || !worker_ok {
        return Err("检测到旧版飞桨插件缺少 doc-parser 依赖，需要自动更新插件包".to_string());
    }
    Ok((py, worker))
}

pub fn delete_ppstructure() -> Result<(), String> {
    if is_plugin_downloading("pp-structurev3") {
        return Err("飞桨 PP-StructureV3 正在下载中，请等待完成后再删除".to_string());
    }
    let dir = ppstructure_dir();
    let part_zip = plugins_dir().join("pp-structurev3.zip.part");
    let staging_dir = plugins_dir().join("pp-structurev3.staging");
    if part_zip.exists() {
        let _ = fs::remove_file(&part_zip);
    }
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    if dir.exists() {
        fs::remove_dir_all(&dir)
            .map_err(|e| format!("删除 PaddleOCR PP-StructureV3 插件失败（可能正被占用）: {}", e))?;
        storage::log_line(
            "INFO",
            "plugins",
            &format!("已删除 PaddleOCR PP-StructureV3 插件: {}", dir.display()),
        );
    }
    Ok(())
}

pub fn install_ppstructure_with_progress<F>(
    use_cn_mirror: bool,
    mut on_progress: F,
) -> Result<(PathBuf, PathBuf), String>
where
    F: FnMut(PluginProgressEvent),
{
    if let Ok(pair) = verify_ppstructure() {
        on_progress(PluginProgressEvent {
            id: "pp-structurev3".to_string(),
            phase: "done".to_string(),
            percent: 100,
            downloaded_bytes: 0,
            total_bytes: 0,
        });
        return Ok(pair);
    }
    download_and_extract_zip(
        "pp-structurev3",
        ppstructure_archive_filename(),
        MIN_PP_ZIP_BYTES,
        280 * 1024 * 1024,
        &["pp-structurev3/"],
        &ppstructure_dir(),
        use_cn_mirror,
        &mut on_progress,
    )?;
    let _ = fs::write(ppstructure_dir().join(".folio_pp_ver"), PP_RUNTIME_STAMP);
    let verified = verify_ppstructure()?;
    storage::log_line(
        "INFO",
        "plugins",
        &format!("PaddleOCR PP-StructureV3 便携运行时安装完成: {}", verified.0.display()),
    );
    Ok(verified)
}

pub fn run_ppstructure_convert(
    input: &Path,
    output: &Path,
    tier: &str,
    use_cn_mirror: bool,
) -> Result<(), String> {
    let (py, worker) = verify_ppstructure()?;
    let models_dir = ppstructure_models_dir();
    let _ = fs::create_dir_all(&models_dir);

    let mut cmd = Command::new(&py);
    cmd.current_dir(ppstructure_dir())
        .arg(&worker)
        .arg("convert")
        .arg(input)
        .arg(output)
        .arg("--tier")
        .arg(tier)
        .arg("--models-dir")
        .arg(&models_dir);
    if use_cn_mirror {
        cmd.arg("--cn-mirror");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("启动 PaddleOCR PP-StructureV3 进程失败: {}", e))?;
    if !out.status.success() || !core_convert::is_valid_docx_archive(output) {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let detail = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("转换输出无效");
        return Err(format!("PaddleOCR PP-StructureV3 深度恢复失败: {}", detail));
    }
    Ok(())
}

pub fn plugin_statuses() -> Vec<PluginStatus> {
    let active_snapshot = active_downloads_map()
        .lock()
        .map(|m| m.clone())
        .unwrap_or_default();

    let x_dir = x2t_dir();
    let x_bin = x2t_bin_path();
    let x_installed = x_bin.is_file();
    let x_valid = verify_x2t().is_ok();
    let x_size = if x_dir.is_dir() { dir_size_bytes(&x_dir) } else { 0 };
    let x_dl = active_snapshot.get("x2t");

    let p_dir = ppstructure_dir();
    let p_py = ppstructure_python_path();
    let p_installed = p_py.is_file();
    let p_valid = verify_ppstructure().is_ok();
    let p_size = if p_dir.is_dir() { dir_size_bytes(&p_dir) } else { 0 };
    let p_dl = active_snapshot.get("pp-structurev3");

    vec![
        PluginStatus {
            id: "x2t".to_string(),
            name: "ONLYOFFICE x2t 主转换引擎（PDF 转 Word / OFD / 图片 / Markdown）".to_string(),
            installed: x_installed,
            valid: x_valid,
            path: x_bin.to_string_lossy().to_string(),
            size_bytes: x_size,
            approx_size_mb: 47.5,
            downloading: x_dl.is_some(),
            progress_percent: x_dl.map(|e| e.percent).unwrap_or(0),
            progress_phase: x_dl.map(|e| e.phase.clone()).unwrap_or_default(),
        },
        PluginStatus {
            id: "pp-structurev3".to_string(),
            name: "飞桨 PaddleOCR PP-StructureV3 深度排版引擎（扫描件 / 复杂表格 / 多栏，自动分档）".to_string(),
            installed: p_installed,
            valid: p_valid,
            path: p_py.to_string_lossy().to_string(),
            size_bytes: p_size,
            approx_size_mb: 288.6,
            downloading: p_dl.is_some(),
            progress_percent: p_dl.map(|e| e.percent).unwrap_or(0),
            progress_phase: p_dl.map(|e| e.phase.clone()).unwrap_or_default(),
        },
    ]
}
