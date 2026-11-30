//! 按需下载插件管理与本机硬件画像模块：
//! - 支持 ONLYOFFICE x2t 与飞桨 PaddleOCR PP-StructureV3 的并发流式下载、解压、版本校验与清理
//! - 维护全局活跃下载状态（ACTIVE_DOWNLOADS），防止同插件重复下载并支持 UI 切换后实时恢复进度条
//! - 自动检测 CPU / 内存 / GPU，为飞桨推荐「轻量模型」或「全量模型」档位

use crate::storage;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{copy, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const MIN_X2T_BIN_BYTES: u64 = 5 * 1024 * 1024;
const MIN_X2T_ZIP_BYTES: u64 = 10 * 1024 * 1024;
const MIN_PP_ZIP_BYTES: u64 = 20 * 1024 * 1024;
const PP_RUNTIME_STAMP: &str = "v2-doc-parser-nomkldnn";
const GITHUB_REPO: &str = "chaoGoogle/folio";
const EMBEDDED_PP_WORKER_PY: &str = include_str!("../../../../scripts/pp_structure_worker.py");

static ACTIVE_DOWNLOADS: OnceLock<Mutex<HashMap<String, PluginProgressEvent>>> = OnceLock::new();
static ACTIVE_PP_CONVERTS: AtomicUsize = AtomicUsize::new(0);
static NVIDIA_GPU_CACHE: OnceLock<(bool, String, String, Option<u64>)> = OnceLock::new();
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

/// 记录 `download progress`（所属模块：`plugins`）。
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
    pub gpu_vram_mb: Option<u64>,
    #[serde(default)]
    pub nvidia_cuda_version: String,
    #[serde(default)]
    pub paddle_cuda_enabled: bool,
    /// Recommended PP-StructureV3 tier: "full" | "lite"
    pub recommended_tier: String,
    pub reason: String,
}

/// 检测 `hardware profile`（所属模块：`plugins`）。
fn can_recommend_full_tier(
    total_ram_gb: f64,
    cpu_cores: usize,
    has_nvidia_gpu: bool,
    gpu_vram_mb: Option<u64>,
) -> bool {
    if total_ram_gb < 15.5 {
        return false;
    }
    if has_nvidia_gpu {
        gpu_vram_mb.is_some_and(|mb| mb >= 8 * 1024)
    } else {
        cpu_cores >= 8
    }
}

pub fn detect_hardware_profile() -> HardwareProfile {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);

    let total_ram_gb = detect_total_ram_gb();
    let (has_nvidia_gpu, gpu_name, nvidia_cuda_version, gpu_vram_mb) = detect_nvidia_gpu();
    let paddle_cuda_enabled = is_paddle_cuda_installed();
    let vram_note = gpu_vram_mb
        .map(|mb| format!(" / {:.1} GB 显存", mb as f64 / 1024.0))
        .unwrap_or_default();
    let gpu_note = if has_nvidia_gpu {
        if paddle_cuda_enabled {
            format!(" · NVIDIA 独显 {}{}（CUDA {} 组件已安装）", gpu_name, vram_note, nvidia_cuda_version)
        } else {
            format!(" · 检测到 NVIDIA 独显 {}{}（驱动支持 CUDA {}，GPU 推理组件尚未安装）", gpu_name, vram_note, nvidia_cuda_version)
        }
    } else {
        " · 未检测到 NVIDIA 独显，自动回退多核 CPU 优化推理".to_string()
    };

    let (recommended_tier, reason) = if can_recommend_full_tier(
        total_ram_gb,
        cpu_cores,
        has_nvidia_gpu,
        gpu_vram_mb,
    ) {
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
                "检测到 {} 核 CPU / {:.1} GB 内存{}，自动推荐轻量模型（显存不足或未知、或系统内存/CPU 不足时避免全量模型拖慢或显存溢出）",
                cpu_cores, total_ram_gb, gpu_note
            ),
        )
    };

    HardwareProfile {
        cpu_cores,
        total_ram_gb: (total_ram_gb * 10.0).round() / 10.0,
        has_nvidia_gpu,
        gpu_name,
        gpu_vram_mb,
        nvidia_cuda_version,
        paddle_cuda_enabled,
        recommended_tier,
        reason,
    }
}

/// 解析确定 `pp tier`（所属模块：`plugins`）。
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

/// 检测是否存在 `nvidia gpu`（所属模块：`plugins`）。
pub fn has_nvidia_gpu() -> bool {
    detect_nvidia_gpu().0
}

/// 检测 `nvidia gpu`（所属模块：`plugins`）。
fn detect_nvidia_gpu() -> (bool, String, String, Option<u64>) {
    NVIDIA_GPU_CACHE
        .get_or_init(|| {
            let smi_bin = find_nvidia_smi();
            let mut cmd = Command::new(&smi_bin);
            cmd.args([
                "--query-gpu=name,memory.total",
                "--format=csv,noheader,nounits",
            ]);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            if let Ok(out) = cmd.output() {
                if out.status.success() {
                    let line = String::from_utf8_lossy(&out.stdout)
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_string();
                    let mut columns = line.splitn(2, ',');
                    let name = columns.next().unwrap_or("").trim().to_string();
                    let gpu_vram_mb = columns
                        .next()
                        .and_then(|value| value.trim().parse::<u64>().ok());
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
                        return (true, name, cuda_ver, gpu_vram_mb);
                    }
                }
            }
            (false, String::new(), String::new(), None)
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

/// 判断是否 `paddle cuda installed`（所属模块：`plugins`）。
pub fn is_paddle_cuda_installed() -> bool {
    if !ppstructure_python_path().is_file() {
        return false;
    }
    let pp_dir = ppstructure_dir();
    if pp_dir.join(".folio_pp_cuda").is_file() {
        return true;
    }
    let site_packages = pp_dir.join("Lib").join("site-packages");
    if let Ok(entries) = fs::read_dir(site_packages.join("paddle").join("libs")) {
        for e in entries.flatten() {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            if n.contains("cudart") || n.contains("cublas") {
                return true;
            }
        }
    }
    // Paddle 3.x GPU wheels install CUDA DLLs under site-packages/nvidia/*/bin/
    if let Ok(nv_dirs) = fs::read_dir(site_packages.join("nvidia")) {
        for d in nv_dirs.flatten() {
            let bin_dir = d.path().join("bin");
            if let Ok(files) = fs::read_dir(&bin_dir) {
                for f in files.flatten() {
                    let n = f.file_name().to_string_lossy().to_ascii_lowercase();
                    if n.starts_with("cudart64_") || n.starts_with("cublas64_") {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// 获取 `system usage`（所属模块：`plugins`）。
pub fn get_system_usage() -> SystemUsage {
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
    let (has_nv, cached_gpu_name, _, _) = detect_nvidia_gpu();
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

/// 执行 `ppstructure dir` 内部处理逻辑（所属模块：`plugins`）。
pub fn ppstructure_dir() -> PathBuf {
    plugins_dir().join("pp-structurev3")
}

/// 执行 `ppstructure python path` 内部处理逻辑（所属模块：`plugins`）。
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

/// 执行 `ppstructure worker path` 内部处理逻辑（所属模块：`plugins`）。
pub fn ppstructure_worker_path() -> PathBuf {
    ppstructure_dir().join("pp_structure_worker.py")
}

/// 执行 `ppstructure models dir` 内部处理逻辑（所属模块：`plugins`）。
pub fn ppstructure_models_dir() -> PathBuf {
    let new_dir = plugins_dir().join("pp-structurev3-models");
    let legacy_dir = ppstructure_dir().join("models");
    if !new_dir.exists() && legacy_dir.is_dir() {
        if fs::rename(&legacy_dir, &new_dir).is_ok() {
            storage::log_line("INFO", "plugins", "已迁移飞桨大模型缓存目录至独立路径以防升级清空");
            return new_dir;
        }
        return legacy_dir;
    }
    new_dir
}

/// 同步 `pp worker script`（所属模块：`plugins`）。
pub fn sync_pp_worker_script() -> Result<PathBuf, String> {
    let worker = ppstructure_worker_path();
    let needs_write = match fs::read_to_string(&worker) {
        Ok(existing) => existing != EMBEDDED_PP_WORKER_PY,
        Err(_) => true,
    };
    if needs_write {
        if let Some(parent) = worker.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建飞桨脚本目录失败: {}", e))?;
        }
        fs::write(&worker, EMBEDDED_PP_WORKER_PY)
            .map_err(|e| format!("同步最新飞桨转换脚本失败: {}", e))?;
        storage::log_line("INFO", "plugins", "已自动同步最新内置 pp_structure_worker.py（无需重下运行时）");
    }
    Ok(worker)
}

/// 执行 `ppstructure archive filename` 内部处理逻辑（所属模块：`plugins`）。
fn ppstructure_archive_filename() -> &'static str {
    "folio-ppstructurev3-win-x64.zip"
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

    // Fast 4s reachability check on Gitee first: if smooth, prefer domestic Gitee; otherwise fallback to GitHub
    let gitee_ok = probe_agent()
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

/// 检查并分析 `pp models inner`（所属模块：`plugins`）。
fn inspect_pp_models_inner(prune: bool) -> (usize, u64, usize) {
    let official_dir = ppstructure_models_dir().join("official_models");
    if !official_dir.is_dir() {
        return (0, 0, 0);
    }
    let allow_prune = prune && ACTIVE_PP_CONVERTS.load(Ordering::SeqCst) == 0;
    let mut valid_count = 0usize;
    let mut valid_bytes = 0u64;
    let mut pruned_count = 0usize;

    if let Ok(entries) = fs::read_dir(&official_dir) {
        for entry in entries.flatten() {
            let mdir = entry.path();
            if !mdir.is_dir() {
                continue;
            }
            let has_weights = mdir.join("inference.pdiparams").metadata().map(|m| m.len() > 50 * 1024).unwrap_or(false)
                || fs::read_dir(&mdir)
                    .ok()
                    .map(|it| {
                        it.flatten().any(|f| {
                            let n = f.file_name().to_string_lossy().to_ascii_lowercase();
                            (n.ends_with(".pdiparams") || n.ends_with(".onnx") || n.ends_with(".safetensors"))
                                && f.metadata().map(|m| m.len() > 50 * 1024).unwrap_or(false)
                        })
                    })
                    .unwrap_or(false);
            let has_cfg = mdir.join("inference.json").is_file()
                || mdir.join("inference.pdmodel").is_file()
                || mdir.join("inference.yml").is_file();
            if has_weights && has_cfg {
                valid_count += 1;
                valid_bytes = valid_bytes.saturating_add(dir_size_bytes(&mdir));
            } else if allow_prune {
                pruned_count += 1;
                let _ = fs::remove_dir_all(&mdir);
                storage::log_line("WARN", "plugins", &format!("已清理残缺的飞桨模型目录: {}", mdir.display()));
            }
        }
    }
    (valid_count, valid_bytes, pruned_count)
}

/// 校验已缓存的飞桨大模型权重目录（仅在无活跃转换时自动清理残缺模型文件夹）
pub fn inspect_and_prune_pp_models() -> (usize, u64, usize) {
    inspect_pp_models_inner(true)
}

/// 校验 `ppstructure`（所属模块：`plugins`）。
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
    if !stamp_ok {
        return Err("检测到旧版飞桨插件缺少 doc-parser 依赖，需要自动更新插件包".to_string());
    }
    Ok((py, worker))
}

/// 删除 `ppstructure`（所属模块：`plugins`）。
pub fn delete_ppstructure() -> Result<(), String> {
    shutdown_pp_daemon();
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

/// 下载并安装 `ppstructure with progress`（所属模块：`plugins`）。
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
    fs::write(ppstructure_dir().join(".folio_pp_ver"), PP_RUNTIME_STAMP)
        .map_err(|e| format!("写入飞桨插件版本标记失败: {}", e))?;
    let _ = sync_pp_worker_script()?;
    let verified = verify_ppstructure()?;
    let ev = PluginProgressEvent {
        id: "pp-structurev3".to_string(),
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
        &format!("PaddleOCR PP-StructureV3 便携运行时安装完成: {}", verified.0.display()),
    );
    Ok(verified)
}

/// 为已检测到 NVIDIA 独显的机器按需安装飞桨 CUDA GPU 加速版（无需重装主包）
pub fn upgrade_ppstructure_to_cuda_with_progress<F>(mut on_progress: F) -> Result<(), String>
where
    F: FnMut(PluginProgressEvent),
{
    let (has_nv, gpu_name, cuda_ver, _) = detect_nvidia_gpu();
    if !has_nv {
        return Err("未检测到 NVIDIA 独立显卡，无法启用 CUDA GPU 加速（将继续使用多核 CPU 推理）".to_string());
    }
    let (py, worker) = verify_ppstructure()?;
    let _guard = ActiveDownloadGuard::acquire("pp-structurev3")?;
    let mut emit = |phase: &str, percent: u8| {
        let ev = PluginProgressEvent {
            id: "pp-structurev3".to_string(),
            phase: phase.to_string(),
            percent,
            downloaded_bytes: 0,
            total_bytes: 0,
        };
        record_download_progress(&ev);
        on_progress(ev);
    };

    shutdown_pp_daemon();
    let major_minor: f32 = cuda_ver.parse::<f32>().unwrap_or(11.8);
    let gpu_lower = gpu_name.to_ascii_lowercase();
    let is_rtx50 = gpu_lower.contains("rtx 50")
        || gpu_lower.contains("5060")
        || gpu_lower.contains("5070")
        || gpu_lower.contains("5080")
        || gpu_lower.contains("5090");
    let (cuda_tag, index_url) = if is_rtx50 || major_minor >= 12.8 {
        ("cu129", "https://www.paddlepaddle.org.cn/packages/stable/cu129/")
    } else if major_minor >= 12.6 {
        ("cu126", "https://www.paddlepaddle.org.cn/packages/stable/cu126/")
    } else {
        ("cu118", "https://www.paddlepaddle.org.cn/packages/stable/cu118/")
    };
    storage::log_line(
        "INFO",
        "plugins",
        &format!("开始为 NVIDIA {} (CUDA {}) 安装飞桨 GPU 版 ({})", gpu_name, cuda_ver, cuda_tag),
    );
    emit("connecting", 5);

    // Step 1: Cleanly uninstall CPU paddlepaddle first so it never conflicts with paddlepaddle-gpu
    let mut uninst = Command::new(&py);
    uninst
        .current_dir(ppstructure_dir())
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .args(["-m", "pip", "uninstall", "-y", "paddlepaddle"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        uninst.creation_flags(0x0800_0000);
    }
    let _ = uninst.output();
    emit("downloading", 10);

    // Step 2: Install paddlepaddle-gpu with Paddle CUDA index + PyPI/Tsinghua extra index for nvidia-* deps
    let mut cmd = Command::new(&py);
    cmd.current_dir(ppstructure_dir())
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .args([
            "-m",
            "pip",
            "install",
            "--no-cache-dir",
            "--no-warn-script-location",
            "paddlepaddle-gpu",
            "-i",
            index_url,
            "--extra-index-url",
            "https://pypi.tuna.tsinghua.edu.cn/simple",
            "--extra-index-url",
            "https://pypi.org/simple",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动飞桨 CUDA 加速安装进程失败: {}", e))?;

    let (tx, rx) = mpsc::channel::<(bool, String)>();
    if let Some(out) = child.stdout.take() {
        let tx_out = tx.clone();
        std::thread::spawn(move || pump_lossy_lines(out, false, tx_out));
    }
    if let Some(err) = child.stderr.take() {
        let tx_err = tx.clone();
        std::thread::spawn(move || pump_lossy_lines(err, true, tx_err));
    }
    drop(tx);

    let mut pct: u8 = 10;
    let mut err_tail: VecDeque<String> = VecDeque::with_capacity(64);
    for (is_err, line) in rx {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if is_err {
            if err_tail.len() >= 64 {
                err_tail.pop_front();
            }
            err_tail.push_back(t.to_string());
        }
        let lower = t.to_ascii_lowercase();
        if lower.contains("downloading") {
            pct = (pct + 6).min(68);
            emit("downloading", pct);
        } else if lower.contains("installing collected") || lower.contains("unpacking") {
            pct = (pct + 10).min(88);
            emit("extracting", pct);
        }
    }

    let status = child
        .wait()
        .map_err(|e| format!("等待 CUDA 加速安装结束失败: {}", e))?;
    if !status.success() {
        let detail = err_tail.back().map(|s| s.as_str()).unwrap_or("pip 安装失败");
        return Err(format!("安装飞桨 NVIDIA CUDA 加速版失败: {}", detail));
    }

    emit("extracting", 94);
    let _ = sync_pp_worker_script();
    let mut chk = Command::new(&py);
    chk.current_dir(ppstructure_dir())
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .arg(&worker)
        .arg("--self-check");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        chk.creation_flags(0x0800_0000);
    }
    let chk_out = chk
        .output()
        .map_err(|e| format!("校验 CUDA 加速环境失败: {}", e))?;
    let stdout_s = String::from_utf8_lossy(&chk_out.stdout);
    if !chk_out.status.success() || !stdout_s.contains("cuda=True") {
        return Err(format!(
            "飞桨 GPU 包已安装但 CUDA 自检未通过（请确认 NVIDIA 驱动为最新）：{}",
            stdout_s.trim()
        ));
    }
    fs::write(ppstructure_dir().join(".folio_pp_cuda"), cuda_tag)
        .map_err(|e| format!("写入 CUDA 加速标记失败: {}", e))?;
    emit("done", 100);
    storage::log_line("INFO", "plugins", &format!("飞桨 NVIDIA GPU ({}) 加速已就绪", cuda_tag));
    Ok(())
}

/// 流式读取并转发 `lossy lines`（所属模块：`plugins`）。
fn send_pump_line(
    buf: &mut Vec<u8>,
    is_stderr: bool,
    tx: &mpsc::Sender<(bool, String)>,
) -> bool {
    if buf.is_empty() {
        return true;
    }
    let line = String::from_utf8_lossy(buf).trim().to_string();
    buf.clear();
    line.is_empty() || tx.send((is_stderr, line)).is_ok()
}

fn pump_lossy_lines<R: Read>(mut reader: R, is_stderr: bool, tx: mpsc::Sender<(bool, String)>) {
    let mut chunk = [0u8; 4096];
    let mut buf = Vec::with_capacity(512);
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                for byte in &chunk[..n] {
                    if *byte == b'\n' || *byte == b'\r' {
                        if !send_pump_line(&mut buf, is_stderr, &tx) {
                            return;
                        }
                    } else {
                        buf.push(*byte);
                        if buf.len() >= 4096 && !send_pump_line(&mut buf, is_stderr, &tx) {
                            return;
                        }
                    }
                }
            }
            Err(_) => break,
        }
    }
    let _ = send_pump_line(&mut buf, is_stderr, &tx);
}

struct PpDaemon {
    child: Child,
    stdin: ChildStdin,
    rx: mpsc::Receiver<(bool, String)>,
    worker_path: PathBuf,
}

static PP_DAEMON: OnceLock<Mutex<Option<PpDaemon>>> = OnceLock::new();

/// 执行 `pp daemon slot` 内部处理逻辑（所属模块：`plugins`）。
fn pp_daemon_slot() -> &'static Mutex<Option<PpDaemon>> {
    PP_DAEMON.get_or_init(|| Mutex::new(None))
}

/// 优雅关闭 `pp daemon`（所属模块：`plugins`）。
pub fn shutdown_pp_daemon() {
    if let Ok(mut guard) = pp_daemon_slot().lock() {
        if let Some(mut d) = guard.take() {
            let _ = writeln!(d.stdin, "QUIT");
            let _ = d.stdin.flush();
            let _ = d.child.kill();
            let _ = d.child.wait();
        }
    }
}

/// 启动子进程 `pp daemon`（所属模块：`plugins`）。
fn spawn_pp_daemon(py: &Path, worker: &Path, models_dir: &Path, use_cn_mirror: bool) -> Result<PpDaemon, String> {
    let mut cmd = Command::new(py);
    cmd.current_dir(ppstructure_dir())
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .env("PADDLE_PDX_DISABLE_MODEL_SOURCE_CHECK", "True")
        .env("DISABLE_MODEL_SOURCE_CHECK", "True")
        .env("PADDLE_PDX_HUGGING_FACE_ENDPOINT", "https://hf-mirror.com")
        .env("FLAGS_use_mkldnn", "0")
        .arg("-u")
        .arg(worker)
        .arg("serve")
        .arg("--models-dir")
        .arg(models_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if use_cn_mirror {
        cmd.env("PADDLE_PDX_MODEL_SOURCE", "BOS");
        cmd.arg("--cn-mirror");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 PaddleOCR PP-StructureV3 常驻引擎失败: {}", e))?;

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "无法接管飞桨常驻引擎标准输入".to_string())?;
    let (tx, rx) = mpsc::channel::<(bool, String)>();
    if let Some(out) = child.stdout.take() {
        let tx_out = tx.clone();
        std::thread::spawn(move || pump_lossy_lines(out, false, tx_out));
    }
    if let Some(err) = child.stderr.take() {
        let tx_err = tx.clone();
        std::thread::spawn(move || pump_lossy_lines(err, true, tx_err));
    }
    drop(tx);

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let remain = deadline.saturating_duration_since(Instant::now());
        if remain.is_zero() {
            let _ = child.kill();
            let _ = child.wait();
            return Err("飞桨常驻引擎初始化超时".to_string());
        }
        match rx.recv_timeout(remain) {
            Ok((false, line)) if line.trim() == "FOLIO_DAEMON_READY" => {
                return Ok(PpDaemon {
                    child,
                    stdin,
                    rx,
                    worker_path: worker.to_path_buf(),
                });
            }
            Ok(_) => continue,
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("飞桨常驻引擎启动异常退出".to_string());
            }
        }
    }
}

/// 执行 `ppstructure convert`（所属模块：`plugins`）。
pub fn run_ppstructure_convert<F>(
    input: &Path,
    output: &Path,
    tier: &str,
    device_mode: &str,
    use_cn_mirror: bool,
    mut on_progress: F,
) -> Result<String, String>
where
    F: FnMut(u8, String),
{
    let _active = ActiveConvertGuard::enter();
    let (py, _) = verify_ppstructure()?;
    let worker = sync_pp_worker_script()?;
    let models_dir = ppstructure_models_dir();
    let _ = fs::create_dir_all(&models_dir);

    let effective_dev = match device_mode.trim().to_ascii_lowercase().as_str() {
        "gpu" => "gpu",
        "cpu" => "cpu",
        _ => "auto",
    };

    let mut guard = pp_daemon_slot()
        .lock()
        .map_err(|_| "飞桨引擎状态锁异常".to_string())?;

    let need_spawn = match guard.as_mut() {
        Some(d) => d.worker_path != worker || d.child.try_wait().ok().flatten().is_some(),
        None => true,
    };
    if need_spawn {
        if let Some(mut old) = guard.take() {
            let _ = old.child.kill();
            let _ = old.child.wait();
        }
        *guard = Some(spawn_pp_daemon(&py, &worker, &models_dir, use_cn_mirror)?);
    }

    let daemon = guard.as_mut().ok_or_else(|| "飞桨常驻引擎未就绪".to_string())?;
    let payload = serde_json::json!({
        "input": input.to_string_lossy(),
        "output": output.to_string_lossy(),
        "tier": tier,
        "device": effective_dev,
        "models_dir": models_dir.to_string_lossy(),
        "cn_mirror": use_cn_mirror,
    });
    if writeln!(daemon.stdin, "{}", payload).is_err() || daemon.stdin.flush().is_err() {
        // Retry once with a fresh daemon
        if let Some(mut old) = guard.take() {
            let _ = old.child.kill();
            let _ = old.child.wait();
        }
        *guard = Some(spawn_pp_daemon(&py, &worker, &models_dir, use_cn_mirror)?);
        let d2 = guard.as_mut().ok_or_else(|| "飞桨常驻引擎重启失败".to_string())?;
        writeln!(d2.stdin, "{}", payload).map_err(|e| format!("写入飞桨任务失败: {}", e))?;
        d2.stdin.flush().map_err(|e| format!("刷新飞桨任务失败: {}", e))?;
    }

    let daemon = guard.as_mut().ok_or_else(|| "飞桨常驻引擎不可用".to_string())?;
    let mut model_step = 18u8;
    let mut err_lines: VecDeque<String> = VecDeque::with_capacity(200);
    let mut last_model_emit = Instant::now() - Duration::from_secs(1);
    let mut actual_device = "cpu".to_string();
    let mut job_ok = false;
    let mut job_err: Option<String> = None;

    let mut last_message = "飞桨进程正在启动".to_string();
    let mut last_percent = model_step;
    let process_started = Instant::now();
    let mut last_activity = Instant::now();
    loop {
        let (is_stderr, line) = match daemon.rx.recv_timeout(Duration::from_secs(5)) {
            Ok(message) => {
                last_activity = Instant::now();
                message
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let idle_secs = last_activity.elapsed().as_secs();
                on_progress(
                    last_percent,
                    format!(
                        "{last_message}（仍在运行，静默 {idle_secs} 秒，已运行 {} 秒）",
                        process_started.elapsed().as_secs()
                    ),
                );
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if is_stderr {
            if err_lines.len() >= 200 {
                err_lines.pop_front();
            }
            err_lines.push_back(line.clone());
        } else if let Some(json_str) = line.strip_prefix("FOLIO_JOB_OK:") {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(json_str) {
                if let Some(dev) = v.get("device").and_then(|x| x.as_str()) {
                    actual_device = dev.to_string();
                }
            }
            job_ok = true;
            break;
        } else if let Some(err_str) = line.strip_prefix("FOLIO_JOB_ERR:") {
            job_err = Some(err_str.trim().to_string());
            break;
        }

        if let Some(rest) = line.strip_prefix("FOLIO_PROGRESS:") {
            if let Some((pct_s, msg)) = rest.split_once(':') {
                let pct = pct_s.trim().parse::<u8>().unwrap_or(50);
                last_percent = pct;
                last_message = msg.trim().to_string();
                on_progress(pct, last_message.clone());
            }
        } else if line.contains("Creating model:") {
            model_step = (model_step + 4).min(48);
            last_percent = model_step;
            last_message = format!("正在加载/下载飞桨模型：{}", line);
            on_progress(model_step, last_message.clone());
        } else if (line.contains("Downloading") || line.contains("Fetching") || line.contains("download"))
            && last_model_emit.elapsed() >= Duration::from_millis(600)
        {
            last_model_emit = Instant::now();
            model_step = (model_step + 1).min(49);
            let short = if line.chars().count() > 64 {
                format!("{}…", line.chars().take(64).collect::<String>())
            } else {
                line
            };
            last_percent = model_step;
            last_message = format!("正在拉取飞桨模型权重：{}", short);
            on_progress(model_step, last_message.clone());
        }
    }

    if !job_ok {
        if let Some(mut broken) = guard.take() {
            let _ = broken.child.kill();
            let _ = broken.child.wait();
        }
        let detail = job_err
            .or_else(|| err_lines.iter().rev().find(|l| !l.trim().is_empty()).cloned())
            .unwrap_or_else(|| "转换输出无效或进程异常退出".to_string());
        return Err(format!("PaddleOCR PP-StructureV3 深度恢复失败: {}", detail));
    }

    if !core_convert::is_valid_docx_archive(output) {
        return Err("PaddleOCR PP-StructureV3 生成的 Word 文档不完整".to_string());
    }
    Ok(actual_device)
}

/// 执行 `plugin statuses` 内部处理逻辑（所属模块：`plugins`）。
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_tier_recommendation_accounts_for_gpu_memory() {
        assert!(!can_recommend_full_tier(16.0, 16, true, Some(4096)));
        assert!(!can_recommend_full_tier(16.0, 16, true, None));
        assert!(can_recommend_full_tier(16.0, 16, true, Some(8192)));
        assert!(can_recommend_full_tier(16.0, 8, false, None));
        assert!(!can_recommend_full_tier(8.0, 16, false, None));
    }

    #[test]
    fn progress_reader_splits_carriage_returns_and_newlines() {
        let (tx, rx) = mpsc::channel();
        pump_lossy_lines(
            &b"Downloading model 1%\rDownloading model 2%\r\nReady\n"[..],
            false,
            tx,
        );
        let lines: Vec<String> = rx.into_iter().map(|(_, line)| line).collect();
        assert_eq!(
            lines,
            ["Downloading model 1%", "Downloading model 2%", "Ready"]
        );
    }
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

    let (pp_models_cnt, pp_models_bytes, _) = inspect_pp_models_inner(false);
    let cuda_tag = if is_paddle_cuda_installed() { "NVIDIA CUDA GPU" } else { "CPU 多线程" };
    let pp_detail = if p_valid {
        if pp_models_cnt > 0 {
            format!(
                "运行时已校验（{}） · 已校验 {} 个大模型权重（{:.1} MB）",
                cuda_tag,
                pp_models_cnt,
                pp_models_bytes as f64 / 1048576.0
            )
        } else {
            format!("运行时已校验（{}） · 大模型权重将在首次启用飞桨转换时按需下载校验", cuda_tag)
        }
    } else {
        "未安装或需升级（含 Python 3.11 + PaddleOCR 3.x + doc-parser）".to_string()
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
            detail: pp_detail,
        },
    ]
}
