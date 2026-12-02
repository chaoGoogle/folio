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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MIN_X2T_BIN_BYTES: u64 = 5 * 1024 * 1024;
const MIN_X2T_ZIP_BYTES: u64 = 10 * 1024 * 1024;
const MIN_OCR_ZIP_BYTES: u64 = 10 * 1024 * 1024;
const GITHUB_REPO: &str = "chaoGoogle/folio";

static ACTIVE_DOWNLOADS: OnceLock<Mutex<HashMap<String, PluginProgressEvent>>> = OnceLock::new();
static ACTIVE_PP_CONVERTS: AtomicUsize = AtomicUsize::new(0);
static NVIDIA_GPU_CACHE: OnceLock<(bool, String, String)> = OnceLock::new();
static TOTAL_RAM_CACHE: OnceLock<f64> = OnceLock::new();
static PROBE_AGENT: OnceLock<ureq::Agent> = OnceLock::new();
static DOWNLOAD_AGENT: OnceLock<ureq::Agent> = OnceLock::new();
#[cfg(target_os = "windows")]
static PREV_CPU_TIMES: OnceLock<Mutex<Option<(u64, u64, u64)>>> = OnceLock::new();

/// 执行 `probe agent` 内部处理逻辑（所属模块：`plugins`）。
fn probe_agent() -> &'static ureq::Agent {
    PROBE_AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(4)))
            .build()
            .into()
    })
}

/// 下载 `agent`（所属模块：`plugins`）。
fn download_agent() -> &'static ureq::Agent {
    DOWNLOAD_AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(600)))
            .build()
            .into()
    })
}

struct ActiveConvertGuard;
impl ActiveConvertGuard {
    /// 执行 `enter` 内部处理逻辑（所属模块：`plugins`）。
    fn enter() -> Self {
        ACTIVE_PP_CONVERTS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}
impl Drop for ActiveConvertGuard {
    /// 对象析构时自动释放 `plugins` 占用的锁或系统资源。
    fn drop(&mut self) {
        ACTIVE_PP_CONVERTS.fetch_sub(1, Ordering::SeqCst);
    }
}

struct TempPathGuard {
    paths: Vec<PathBuf>,
    disarmed: bool,
}
impl TempPathGuard {
    /// 构造并初始化 `plugins` 模块实例。
    fn new(paths: Vec<PathBuf>) -> Self {
        Self { paths, disarmed: false }
    }
    /// 执行 `disarm` 内部处理逻辑（所属模块：`plugins`）。
    fn disarm(&mut self) {
        self.disarmed = true;
    }
}
impl Drop for TempPathGuard {
    /// 对象析构时自动释放 `plugins` 占用的锁或系统资源。
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        for p in &self.paths {
            if p.is_dir() {
                let _ = fs::remove_dir_all(p);
            } else if p.is_file() {
                let _ = fs::remove_file(p);
            }
        }
    }
}

/// 执行 `active downloads map` 内部处理逻辑（所属模块：`plugins`）。
fn active_downloads_map() -> &'static Mutex<HashMap<String, PluginProgressEvent>> {
    ACTIVE_DOWNLOADS.get_or_init(|| Mutex::new(HashMap::new()))
}

struct ActiveDownloadGuard {
    id: String,
}

impl ActiveDownloadGuard {
    /// 执行 `acquire` 内部处理逻辑（所属模块：`plugins`）。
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
    /// 对象析构时自动释放 `plugins` 占用的锁或系统资源。
    fn drop(&mut self) {
        if let Ok(mut map) = active_downloads_map().lock() {
            map.remove(&self.id);
        }
    }
}

/// 记录 `download progress`（所属模块：`plugins`）；`done` 阶段主动移除活跃标记，防止下载完成后永久锁死删除与重装。
fn record_download_progress(ev: &PluginProgressEvent) {
    if let Ok(mut map) = active_downloads_map().lock() {
        if ev.phase == "done" {
            map.remove(&ev.id);
        } else {
            map.insert(ev.id.clone(), ev.clone());
        }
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
    #[serde(default)]
    pub detail: String,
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
    #[serde(default)]
    pub nvidia_cuda_version: String,
    #[serde(default)]
    pub paddle_cuda_enabled: bool,
    /// Recommended PP-StructureV3 tier: "full" | "lite"
    pub recommended_tier: String,
    pub reason: String,
}

/// 检测 `hardware profile`（所属模块：`plugins`）。
pub fn detect_hardware_profile() -> HardwareProfile {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);

    let total_ram_gb = detect_total_ram_gb();
    let (has_nvidia_gpu, gpu_name, nvidia_cuda_version) = detect_nvidia_gpu();
    let paddle_cuda_enabled = is_paddle_cuda_installed();
    let gpu_note = if has_nvidia_gpu {
        if paddle_cuda_enabled {
            format!(" · NVIDIA 独显 {}（CUDA {} GPU 加速已就绪，优先使用独显推理）", gpu_name, nvidia_cuda_version)
        } else {
            format!(" · 检测到 NVIDIA 独显 {}（驱动支持 CUDA {}，当前为 CPU 便携版，可在设置页一键开启 NVIDIA GPU 加速）", gpu_name, nvidia_cuda_version)
        }
    } else {
        " · 未检测到 NVIDIA 独显，自动回退多核 CPU 优化推理".to_string()
    };

    let (recommended_tier, reason) = if total_ram_gb >= 15.5 && (has_nvidia_gpu || cpu_cores >= 8) {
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
        nvidia_cuda_version,
        paddle_cuda_enabled,
        recommended_tier,
        reason,
    }
}

#[cfg(target_os = "windows")]
#[repr(C)]
struct MemoryStatusEx {
    dw_length: u32,
    dw_memory_load: u32,
    ull_total_phys: u64,
    ull_avail_phys: u64,
    ull_total_page_file: u64,
    ull_avail_page_file: u64,
    ull_total_virtual: u64,
    ull_avail_virtual: u64,
    ull_avail_extended_virtual: u64,
}

#[cfg(target_os = "windows")]
#[repr(C)]
#[derive(Copy, Clone, Default)]
struct FileTime {
    dw_low_date_time: u32,
    dw_high_date_time: u32,
}

#[cfg(target_os = "windows")]
extern "system" {
    /// 执行 `GlobalMemoryStatusEx` 内部处理逻辑（所属模块：`plugins`）。
    fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
    /// 执行 `GetSystemTimes` 内部处理逻辑（所属模块：`plugins`）。
    fn GetSystemTimes(
        lp_idle_time: *mut FileTime,
        lp_kernel_time: *mut FileTime,
        lp_user_time: *mut FileTime,
    ) -> i32;
}

/// 执行 `win32 memory gb` 内部处理逻辑（所属模块：`plugins`）。
#[cfg(target_os = "windows")]
fn win32_memory_gb() -> Option<(f64, f64)> {
    let mut mem = MemoryStatusEx {
        dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
        dw_memory_load: 0,
        ull_total_phys: 0,
        ull_avail_phys: 0,
        ull_total_page_file: 0,
        ull_avail_page_file: 0,
        ull_total_virtual: 0,
        ull_avail_virtual: 0,
        ull_avail_extended_virtual: 0,
    };
    let ok = unsafe { GlobalMemoryStatusEx(&mut mem) };
    if ok != 0 && mem.ull_total_phys > 0 {
        let total = mem.ull_total_phys as f64 / (1024.0 * 1024.0 * 1024.0);
        let used = mem.ull_total_phys.saturating_sub(mem.ull_avail_phys) as f64
            / (1024.0 * 1024.0 * 1024.0);
        Some((used, total))
    } else {
        None
    }
}

/// 执行 `win32 cpu percent` 内部处理逻辑（所属模块：`plugins`）。
#[cfg(target_os = "windows")]
fn win32_cpu_percent() -> f32 {
    let mut idle = FileTime::default();
    let mut kernel = FileTime::default();
    let mut user = FileTime::default();
    let ok = unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) };
    if ok == 0 {
        return 0.0;
    }
    let to_u64 = |ft: FileTime| ((ft.dw_high_date_time as u64) << 32) | (ft.dw_low_date_time as u64);
    let cur = (to_u64(idle), to_u64(kernel), to_u64(user));
    let lock = PREV_CPU_TIMES.get_or_init(|| Mutex::new(None));
    let mut prev = match lock.lock() {
        Ok(g) => g,
        Err(_) => return 0.0,
    };
    let pct = if let Some((pi, pk, pu)) = *prev {
        let di = cur.0.saturating_sub(pi);
        let dk = cur.1.saturating_sub(pk);
        let du = cur.2.saturating_sub(pu);
        let total = dk.saturating_add(du);
        if total > 0 {
            (((total.saturating_sub(di)) as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
        } else {
            0.0
        }
    } else {
        0.0
    };
    *prev = Some(cur);
    pct
}

/// 检测 `total ram gb`（所属模块：`plugins`）。
fn detect_total_ram_gb() -> f64 {
    *TOTAL_RAM_CACHE.get_or_init(|| {
        #[cfg(target_os = "windows")]
        {
            if let Some((_, total)) = win32_memory_gb() {
                return total;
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
    })
}

/// 查找 `nvidia smi`（所属模块：`plugins`）。
fn find_nvidia_smi() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        for cand in [
            r"C:\Windows\System32\nvidia-smi.exe",
            r"C:\Program Files\NVIDIA Corporation\NVSMI\nvidia-smi.exe",
        ] {
            let p = PathBuf::from(cand);
            if p.is_file() {
                return p;
            }
        }
    }
    PathBuf::from("nvidia-smi")
}

/// 检测 `nvidia gpu`（所属模块：`plugins`）。
fn detect_nvidia_gpu() -> (bool, String, String) {
    NVIDIA_GPU_CACHE
        .get_or_init(|| {
            let smi_bin = find_nvidia_smi();
            let mut cmd = Command::new(&smi_bin);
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
                        let mut cuda_ver = String::new();
                        let mut vcmd = Command::new(&smi_bin);
                        #[cfg(windows)]
                        {
                            use std::os::windows::process::CommandExt;
                            vcmd.creation_flags(0x0800_0000);
                        }
                        if let Ok(vo) = vcmd.output() {
                            let txt = String::from_utf8_lossy(&vo.stdout);
                            if let Some(pos) = txt.find("CUDA Version:") {
                                let rest = &txt[pos + "CUDA Version:".len()..];
                                cuda_ver = rest
                                    .split_whitespace()
                                    .next()
                                    .unwrap_or("")
                                    .trim_matches(|c: char| !c.is_ascii_digit() && c != '.')
                                    .to_string();
                            }
                        }
                        if cuda_ver.is_empty() {
                            cuda_ver = "11.8+".to_string();
                        }
                        return (true, name, cuda_ver);
                    }
                }
            }
            (false, String::new(), String::new())
        })
        .clone()
}


#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemUsage {
    pub cpu_percent: f32,
    pub ram_used_gb: f64,
    pub ram_total_gb: f64,
    pub gpu_percent: Option<u32>,
    pub gpu_vram_used_mb: Option<u64>,
    pub gpu_vram_total_mb: Option<u64>,
    pub gpu_name: String,
    pub paddle_cuda_enabled: bool,
}

/// 判断原生 ONNX Runtime DirectML 显卡加速引擎是否已安装就绪。
pub fn is_paddle_cuda_installed() -> bool {
    cfg!(target_os = "windows") && verify_native_ocr().is_ok()
}

/// 获取 `system usage`（所属模块：`plugins`）。
pub fn get_system_usage() -> SystemUsage {
    #[allow(unused_assignments)]
    let mut cpu_percent = 0.0f32;
    let mut ram_total_gb = detect_total_ram_gb();
    let mut ram_used_gb = 0.0f64;

    #[cfg(target_os = "windows")]
    {
        cpu_percent = win32_cpu_percent();
        if let Some((used, total)) = win32_memory_gb() {
            ram_used_gb = used;
            ram_total_gb = total;
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(mem) = fs::read_to_string("/proc/meminfo") {
            let mut tot = 0.0f64;
            let mut avail = 0.0f64;
            for line in mem.lines() {
                if let Some(r) = line.strip_prefix("MemTotal:") {
                    tot = r.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
                } else if let Some(r) = line.strip_prefix("MemAvailable:") {
                    avail = r.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
                }
            }
            if tot > 0.0 {
                ram_total_gb = tot / (1024.0 * 1024.0);
                ram_used_gb = (tot - avail).max(0.0) / (1024.0 * 1024.0);
            }
        }
    }

    let mut gpu_percent: Option<u32> = None;
    let mut gpu_vram_used_mb: Option<u64> = None;
    let mut gpu_vram_total_mb: Option<u64> = None;
    let (has_nv, cached_gpu_name, _) = detect_nvidia_gpu();
    let mut gpu_name = cached_gpu_name;

    if has_nv {
        let mut smi = Command::new(find_nvidia_smi());
        smi.args(["--query-gpu=name,utilization.gpu,memory.used,memory.total", "--format=csv,noheader,nounits"]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            smi.creation_flags(0x0800_0000);
        }
        if let Ok(out) = smi.output() {
            if out.status.success() {
                if let Some(line) = String::from_utf8_lossy(&out.stdout).lines().next() {
                    let cols: Vec<&str> = line.split(',').map(|c| c.trim()).collect();
                    if cols.len() >= 4 {
                        gpu_name = cols[0].to_string();
                        gpu_percent = cols[1].parse::<u32>().ok();
                        gpu_vram_used_mb = cols[2].parse::<u64>().ok();
                        gpu_vram_total_mb = cols[3].parse::<u64>().ok();
                    }
                }
            }
        }
    }

    SystemUsage {
        cpu_percent: (cpu_percent * 10.0).round() / 10.0,
        ram_used_gb: (ram_used_gb * 10.0).round() / 10.0,
        ram_total_gb: (ram_total_gb * 10.0).round() / 10.0,
        gpu_percent,
        gpu_vram_used_mb,
        gpu_vram_total_mb,
        gpu_name,
        paddle_cuda_enabled: is_paddle_cuda_installed(),
    }
}

/// 执行 `plugins dir` 内部处理逻辑（所属模块：`plugins`）。
pub fn plugins_dir() -> PathBuf {
    let custom = storage::load_settings().plugin_dir;
    let trimmed = custom.trim();
    if !trimmed.is_empty() {
        return PathBuf::from(trimmed);
    }
    storage::default_plugin_dir()
}

/// 执行 `x2t dir` 内部处理逻辑（所属模块：`plugins`）。
pub fn x2t_dir() -> PathBuf {
    plugins_dir().join("x2t")
}

/// 执行 `x2t bin filename` 内部处理逻辑（所属模块：`plugins`）。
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

/// 执行 `x2t bin path` 内部处理逻辑（所属模块：`plugins`）。
pub fn x2t_bin_path() -> PathBuf {
    x2t_dir().join(x2t_bin_filename())
}

/// 执行 `x2t archive filename` 内部处理逻辑（所属模块：`plugins`）。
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

/// 返回原生 ONNX Runtime OCR 插件安装目录。
pub fn native_ocr_dir() -> PathBuf {
    plugins_dir().join("native-ocr")
}

/// 返回 ONNX Runtime 动态库文件路径（Windows 为 `onnxruntime.dll`）。
pub fn native_ocr_dll_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        native_ocr_dir().join("onnxruntime.dll")
    }
    #[cfg(not(target_os = "windows"))]
    {
        native_ocr_dir().join("libonnxruntime.so")
    }
}

/// 返回原生 ONNX OCR 插件压缩包文件名。
fn native_ocr_archive_filename() -> &'static str {
    "folio-ocr-win-x64.zip"
}

/// 执行 `dir size bytes` 内部处理逻辑（所属模块：`plugins`）。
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

/// 下载 `and extract zip`（所属模块：`plugins`）。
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

    // Fast 4s reachability check on Gitee first (using Range GET + browser UA to avoid Gitee WAF 403/405 on HEAD)
    let gitee_ok = if use_cn_mirror {
        probe_agent()
            .get(&gitee_url)
            .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .header("Range", "bytes=0-0")
            .call()
            .is_ok()
    } else {
        false
    };
    if gitee_ok {
        storage::log_line("INFO", "plugins", &format!("Gitee 连通性检测通畅，优先从国内 Gitee 下载: {}", gitee_url));
        urls.push(gitee_url);
    } else if use_cn_mirror {
        storage::log_line("INFO", "plugins", &format!("Gitee 暂不可达或文件超限未同步，自动切换 GitHub 线路: {}", official_url));
        urls.push(format!("https://gh-proxy.com/{}", official_url));
    }
    urls.push(official_url);

    let agent = download_agent();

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
    let staging_dir = base_dir.join(format!("{}.staging", plugin_id));
    let mut temp_guard = TempPathGuard::new(vec![part_zip.clone(), staging_dir.clone()]);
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
            let Some(enclosed) = entry.enclosed_name() else {
                continue;
            };
            let raw_name = enclosed.to_string_lossy().replace('\\', "/");
            let mut trimmed = raw_name.as_str();
            for pfx in strip_prefixes {
                if let Some(rest) = trimmed.strip_prefix(pfx) {
                    trimmed = rest;
                    break;
                }
            }
            if trimmed.is_empty() {
                continue;
            }
            let out_path = staging_dir.join(trimmed);
            if entry.is_dir() {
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

    // Atomic backup-swap: preserve working install if rename fails on Windows
    let backup_dir = base_dir.join(format!("{}.bak", plugin_id));
    if backup_dir.exists() {
        let _ = fs::remove_dir_all(&backup_dir);
    }
    let had_existing = target_dir.exists();
    if had_existing {
        fs::rename(target_dir, &backup_dir)
            .map_err(|e| format!("备份旧插件目录失败（文件可能正在使用中）: {}", e))?;
    }
    if let Err(e) = fs::rename(&staging_dir, target_dir) {
        if had_existing {
            let _ = fs::rename(&backup_dir, target_dir);
        }
        return Err(format!("安装插件目录失败: {}", e));
    }
    if backup_dir.exists() {
        let _ = fs::remove_dir_all(&backup_dir);
    }
    temp_guard.disarm();
    Ok(())
}

/// 校验 `x2t`（所属模块：`plugins`）。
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

/// 判断是否 `plugin downloading`（所属模块：`plugins`）。
fn is_plugin_downloading(id: &str) -> bool {
    active_downloads_map()
        .lock()
        .map(|m| m.contains_key(id))
        .unwrap_or(false)
}

/// 删除 `x2t`（所属模块：`plugins`）。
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

/// 确保就绪 `x2t`（所属模块：`plugins`）。
pub fn ensure_x2t(use_cn_mirror: bool) -> Result<PathBuf, String> {
    if let Ok(p) = verify_x2t() {
        return Ok(p);
    }
    install_x2t_with_progress(use_cn_mirror, |_| {})
}

/// 下载并安装 `x2t with progress`（所属模块：`plugins`）。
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
    let ev = PluginProgressEvent {
        id: "x2t".to_string(),
        phase: "done".to_string(),
        percent: 100,
        downloaded_bytes: 0,
        total_bytes: 0,
    };
    record_download_progress(&ev);
    on_progress(ev);
    storage::log_line(
        "INFO",
        "plugins",
        &format!("ONLYOFFICE x2t 插件安装完成: {}", verified.display()),
    );
    Ok(verified)
}

static NATIVE_OCR_CACHE: OnceLock<Mutex<Option<(String, core_ocr::NativeOcrEngine)>>> = OnceLock::new();

/// 获取进程内热缓存的原生 ONNX OCR 引擎互斥槽位（避免重复加载模型）。
fn native_ocr_cache() -> &'static Mutex<Option<(String, core_ocr::NativeOcrEngine)>> {
    NATIVE_OCR_CACHE.get_or_init(|| Mutex::new(None))
}

/// 释放进程内热缓存的原生 OCR 引擎以解除模型与 DLL 文件占用。
pub fn release_native_ocr_engine() {
    if let Ok(mut guard) = native_ocr_cache().lock() {
        guard.take();
    }
}

/// 校验原生 ONNX Runtime OCR 插件（动态库、PP-OCRv4 检测/识别模型与字典）是否完整。
pub fn verify_native_ocr() -> Result<core_ocr::OcrEngineConfig, String> {
    let dir = native_ocr_dir();
    let dll = native_ocr_dll_path();
    let det = dir.join("ch_PP-OCRv4_det_infer.onnx");
    let rec = dir.join("ch_PP-OCRv4_rec_server_infer.onnx");
    let layout_model = dir.join("yolov8n_layout_general6.onnx");
    let table_model = dir.join("slanet-plus.onnx");
    let dict = dir.join("ppocr_keys_v1.txt");

    if !dll.is_file() {
        return Err("原生 ONNX OCR 引擎尚未安装（缺少 onnxruntime 动态库）".to_string());
    }
    #[cfg(target_os = "windows")]
    {
        let dml_dll = dir.join("DirectML.dll");
        let dml_ok = fs::metadata(&dml_dll).map(|m| m.len() > 5 * 1024 * 1024).unwrap_or(false);
        if !dml_ok {
            return Err("原生 ONNX OCR 插件缺少 DirectML 1.15 运行库，请升级插件包以启用 GPU 加速".to_string());
        }
    }
    let det_ok = fs::metadata(&det).map(|m| m.len() > 2 * 1024 * 1024).unwrap_or(false);
    let rec_ok = fs::metadata(&rec).map(|m| m.len() > 50 * 1024 * 1024).unwrap_or(false);
    let layout_ok = fs::metadata(&layout_model).map(|m| m.len() > 5 * 1024 * 1024).unwrap_or(false);
    let table_ok = fs::metadata(&table_model).map(|m| m.len() > 3 * 1024 * 1024).unwrap_or(false);
    let dict_ok = fs::metadata(&dict).map(|m| m.len() > 10 * 1024).unwrap_or(false);
    if !det_ok || !rec_ok || !layout_ok || !table_ok || !dict_ok {
        return Err("原生 ONNX OCR 插件需要升级至新版（含 YOLOv8 版面分析 + SLANet_plus 表格结构模型）".to_string());
    }
    Ok(core_ocr::OcrEngineConfig {
        dll_path: dll,
        det_model_path: det,
        rec_model_path: rec,
        dict_path: dict,
        device_mode: "auto".to_string(),
        layout_model_path: Some(layout_model),
        table_model_path: Some(table_model),
        cpu_threads: std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(8),
    })
}

/// 卸载并清理原生 ONNX Runtime OCR 插件目录及临时文件。
pub fn delete_native_ocr() -> Result<(), String> {
    if is_plugin_downloading("native-ocr") {
        return Err("原生 ONNX OCR 引擎正在下载中，请等待完成后再删除".to_string());
    }
    release_native_ocr_engine();
    let dir = native_ocr_dir();
    let part_zip = plugins_dir().join("native-ocr.zip.part");
    let staging_dir = plugins_dir().join("native-ocr.staging");
    if part_zip.exists() {
        let _ = fs::remove_file(&part_zip);
    }
    if staging_dir.exists() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    if dir.exists() {
        fs::remove_dir_all(&dir)
            .map_err(|e| format!("删除原生 ONNX OCR 插件失败（可能正被占用）: {}", e))?;
        storage::log_line("INFO", "plugins", &format!("已删除原生 ONNX OCR 插件: {}", dir.display()));
    }
    // 顺手清理旧版遗留的 Python 飞桨目录释放磁盘空间
    let legacy_pp = plugins_dir().join("pp-structurev3");
    if legacy_pp.exists() {
        let _ = fs::remove_dir_all(&legacy_pp);
    }
    Ok(())
}

/// 按需下载、解压并校验原生 ONNX Runtime (DirectML) OCR 插件包。
pub fn install_native_ocr_with_progress<F>(
    use_cn_mirror: bool,
    mut on_progress: F,
) -> Result<core_ocr::OcrEngineConfig, String>
where
    F: FnMut(PluginProgressEvent),
{
    if let Ok(cfg) = verify_native_ocr() {
        on_progress(PluginProgressEvent {
            id: "native-ocr".to_string(),
            phase: "done".to_string(),
            percent: 100,
            downloaded_bytes: 0,
            total_bytes: 0,
        });
        return Ok(cfg);
    }
    // 升级或重装前必须先释放进程内热缓存的 ONNX Runtime / DirectML 引擎句柄，避免 Windows 文件锁导致目录替换失败
    release_native_ocr_engine();
    download_and_extract_zip(
        "native-ocr",
        native_ocr_archive_filename(),
        MIN_OCR_ZIP_BYTES,
        78 * 1024 * 1024,
        &["native-ocr/", "ocr/"],
        &native_ocr_dir(),
        use_cn_mirror,
        &mut on_progress,
    )?;
    let verified = verify_native_ocr()?;
    let ev = PluginProgressEvent {
        id: "native-ocr".to_string(),
        phase: "done".to_string(),
        percent: 100,
        downloaded_bytes: 0,
        total_bytes: 0,
    };
    record_download_progress(&ev);
    on_progress(ev);
    storage::log_line("INFO", "plugins", &format!("原生 ONNX OCR 插件安装完成: {}", verified.dll_path.display()));
    Ok(verified)
}

/// 内部公共方法：复用进程内热缓存的原生 ONNX OCR 引擎并执行回调任务。
fn with_cached_ocr_engine<T, F>(device_mode: &str, f: F) -> Result<T, String>
where
    F: FnOnce(&mut core_ocr::NativeOcrEngine) -> Result<T, String>,
{
    let mut cfg = verify_native_ocr()?;
    let eff_mode = match device_mode.trim().to_ascii_lowercase().as_str() {
        "gpu" => "gpu",
        "cpu" => "cpu",
        _ => "auto",
    };
    cfg.device_mode = eff_mode.to_string();

    let mut guard = native_ocr_cache()
        .lock()
        .map_err(|_| "原生 OCR 引擎锁异常".to_string())?;
    let need_load = match guard.as_ref() {
        Some((cached_mode, _)) => cached_mode != eff_mode,
        None => true,
    };
    if need_load {
        let engine = core_ocr::NativeOcrEngine::load(&cfg).map_err(|e| {
            let msg = e.to_string();
            storage::log_line("ERROR", "ocr", &format!("原生 OCR 引擎加载失败 (mode={}): {}", eff_mode, msg));
            msg
        })?;
        if let Some(reason) = engine.fallback_reason() {
            storage::log_line("WARN", "ocr", &format!("DirectML GPU 回退至 CPU (mode={}): {}", eff_mode, reason));
        } else {
            storage::log_line("INFO", "ocr", &format!("原生 OCR 引擎已就绪: device={} (requested={})", engine.actual_device(), eff_mode));
        }
        *guard = Some((eff_mode.to_string(), engine));
    }
    let (_, engine) = guard.as_mut().ok_or_else(|| "原生 OCR 引擎未就绪".to_string())?;
    f(engine)
}

/// 内部公共方法：使用 ONLYOFFICE x2t 将 PDF 渲染为临时 PNG 页面列表。
fn render_pdf_pages_for_ocr(
    input: &Path,
    use_cn_mirror: bool,
) -> Result<(TempPathGuard, Vec<PathBuf>), String> {
    let x2t_bin = ensure_x2t(use_cn_mirror)?;
    let render_dir = std::env::temp_dir().join(format!(
        "folio_ocr_pages_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    ));
    let guard = TempPathGuard::new(vec![render_dir.clone()]);
    let _ = fs::create_dir_all(&render_dir);
    let page_images = core_convert::x2t_pdf_to_images(&x2t_bin, input, &render_dir, "png", 220, false)
        .map_err(|e| format!("渲染 PDF 页面图像失败: {}", e))?;
    if page_images.is_empty() {
        return Err("未能从 PDF 渲染出可识别页面图像".to_string());
    }
    Ok((guard, page_images))
}

/// 使用纯 Rust + ONNX Runtime (DirectML/CPU) 原生引擎将扫描件 PDF 转换为可编辑 Word 文档。
pub fn run_native_ocr_pdf_to_docx<F>(
    input: &Path,
    output: &Path,
    device_mode: &str,
    use_cn_mirror: bool,
    mut on_progress: F,
) -> Result<(String, Option<String>), String>
where
    F: FnMut(u8, String),
{
    let _active = ActiveConvertGuard::enter();
    on_progress(12, "正在通过 ONLYOFFICE x2t 将 PDF 渲染为高清页面图像…".to_string());
    let (_guard, page_images) = render_pdf_pages_for_ocr(input, use_cn_mirror)?;
    on_progress(
        32,
        format!("已渲染 {} 页，正在调用原生 ONNX Runtime 引擎（多栏/插图/表格重建）…", page_images.len()),
    );
    let summary = with_cached_ocr_engine(device_mode, |engine| {
        if let Some(reason) = engine.fallback_reason() {
            on_progress(38, format!("DirectML GPU 不可用（{}），已自动切换多核 CPU 原生推理…", reason));
        }
        engine
            .ocr_images_to_docx(&page_images, output, &mut on_progress)
            .map_err(|e| format!("原生 ONNX OCR 转换失败: {}", e))
    })?;
    if !core_convert::is_valid_docx_archive(output) {
        return Err("原生 ONNX OCR 生成的 Word 文档不完整".to_string());
    }
    Ok((summary.actual_device, summary.fallback_reason))
}

/// 使用纯 Rust + ONNX Runtime 原生引擎将扫描件 PDF 转换为结构化 Markdown 并自动提取插图。
pub fn run_native_ocr_pdf_to_markdown<F>(
    input: &Path,
    output: &Path,
    device_mode: &str,
    use_cn_mirror: bool,
    mut on_progress: F,
) -> Result<core_ocr::OcrMarkdownSummary, String>
where
    F: FnMut(u8, String),
{
    let _active = ActiveConvertGuard::enter();
    on_progress(12, "正在渲染 PDF 页面用于原生 OCR Markdown 识别…".to_string());
    let (_guard, page_images) = render_pdf_pages_for_ocr(input, use_cn_mirror)?;
    with_cached_ocr_engine(device_mode, |engine| {
        engine
            .ocr_images_to_markdown(&page_images, output, &mut on_progress)
            .map_err(|e| format!("原生 ONNX OCR 导出 Markdown 失败: {}", e))
    })
}

/// 使用纯 Rust + ONNX Runtime 原生引擎将扫描件 PDF 转换为带隐形可搜索文字层的双层 PDF。
pub fn run_native_ocr_searchable_pdf<F>(
    input: &Path,
    output: &Path,
    device_mode: &str,
    use_cn_mirror: bool,
    mut on_progress: F,
) -> Result<core_ocr::OcrDocxSummary, String>
where
    F: FnMut(u8, String),
{
    let _active = ActiveConvertGuard::enter();
    on_progress(12, "正在渲染扫描件 PDF 页面以构建双层可搜索文本层…".to_string());
    let (_guard, page_images) = render_pdf_pages_for_ocr(input, use_cn_mirror)?;
    with_cached_ocr_engine(device_mode, |engine| {
        engine
            .ocr_images_to_searchable_pdf(&page_images, output, &mut on_progress)
            .map_err(|e| format!("生成双层可搜索 PDF 失败: {}", e))
    })
}

/// 使用纯 Rust + ONNX Runtime 原生引擎将单张或多张图片识别并导出为 Word、Markdown 或纯文本。
pub fn run_native_ocr_images<F>(
    inputs: &[PathBuf],
    output: &Path,
    format: &str,
    device_mode: &str,
    mut on_progress: F,
) -> Result<(usize, usize, String, String), String>
where
    F: FnMut(u8, String),
{
    let _active = ActiveConvertGuard::enter();
    on_progress(20, format!("正在初始化原生 ONNX OCR 引擎处理 {} 张图片…", inputs.len()));
    with_cached_ocr_engine(device_mode, |engine| match format.trim().to_ascii_lowercase().as_str() {
        "md" | "markdown" => {
            let s = engine
                .ocr_images_to_markdown(inputs, output, &mut on_progress)
                .map_err(|e| format!("图片 OCR 导出 Markdown 失败: {}", e))?;
            Ok((s.page_count, s.line_count, s.actual_device, String::new()))
        }
        "txt" | "text" => {
            let s = engine
                .ocr_images_to_text(inputs, output, &mut on_progress)
                .map_err(|e| format!("图片 OCR 提取纯文本失败: {}", e))?;
            Ok((s.page_count, s.line_count, s.actual_device, s.text_preview))
        }
        _ => {
            let s = engine
                .ocr_images_to_docx(inputs, output, &mut on_progress)
                .map_err(|e| format!("图片 OCR 导出 Word 失败: {}", e))?;
            Ok((s.page_count, s.line_count, s.actual_device, String::new()))
        }
    })
}

/// 汇总返回所有按需扩展插件（ONLYOFFICE x2t 与原生 ONNX OCR）的当前状态。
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

    let o_dir = native_ocr_dir();
    let o_dll = native_ocr_dll_path();
    let o_installed = o_dll.is_file();
    let o_valid = verify_native_ocr().is_ok();
    let o_size = if o_dir.is_dir() { dir_size_bytes(&o_dir) } else { 0 };
    let o_dl = active_snapshot.get("native-ocr");

    let ocr_detail = if o_valid {
        "已校验：ONNX Runtime DirectML（通吃 NVIDIA/AMD/Intel 显卡）+ 离线 PP-OCRv4 模型就绪".to_string()
    } else {
        "未安装（含 DirectML GPU 加速动态库 + 离线中英文 PP-OCRv4 模型，零 Python）".to_string()
    };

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
            detail: if x_valid { "核心可执行文件与动态库校验通过".to_string() } else { "未安装或文件不完整".to_string() },
        },
        PluginStatus {
            id: "native-ocr".to_string(),
            name: "原生 ONNX 深度 OCR 引擎（DirectML 全显卡加速 · 离线 PP-OCRv4 · 零 Python）".to_string(),
            installed: o_installed,
            valid: o_valid,
            path: o_dll.to_string_lossy().to_string(),
            size_bytes: o_size,
            approx_size_mb: 26.5,
            downloading: o_dl.is_some(),
            progress_percent: o_dl.map(|e| e.percent).unwrap_or(0),
            progress_phase: o_dl.map(|e| e.phase.clone()).unwrap_or_default(),
            detail: ocr_detail,
        },
    ]
}
