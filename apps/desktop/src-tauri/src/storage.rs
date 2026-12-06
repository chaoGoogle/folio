use jiff::Zoned;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};

static LOG_LOCK: Mutex<()> = Mutex::new(());
static HISTORY_LOCK: Mutex<()> = Mutex::new(());
static SETTINGS_LOCK: Mutex<()> = Mutex::new(());
static SETTINGS_CACHE: OnceLock<RwLock<AppSettings>> = OnceLock::new();
static RECORD_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub theme: String,
    pub close_action: String,
    pub gitee_repo: String,
    pub use_cn_mirror: bool,
    pub auto_check_updates: bool,
    pub enable_splash: bool,
    pub plugin_dir: String,
    pub log_dir: String,
    pub onboarding_completed: bool,
    pub pp_device: String,
}

impl Default for AppSettings {
    /// 返回 `storage` 结构的默认配置实例。
    fn default() -> Self {
        Self {
            theme: "system".to_string(),
            close_action: "ask".to_string(),
            gitee_repo: String::new(),
            use_cn_mirror: true,
            auto_check_updates: true,
            enable_splash: true,
            plugin_dir: String::new(),
            log_dir: String::new(),
            onboarding_completed: false,
            pp_device: "auto".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversionRecord {
    pub id: String,
    pub timestamp: String,
    pub tool: String,
    pub tool_label: String,
    pub inputs: Vec<String>,
    pub output: String,
    pub success: bool,
    pub duration_ms: u64,
    pub summary: String,
    pub error: Option<String>,
}

/// 执行 `app data dir` 内部处理逻辑（所属模块：`storage`）。
pub fn app_data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("Folio")
}

/// 执行 `data dir` 内部处理逻辑（所属模块：`storage`）。
pub fn data_dir() -> PathBuf {
    app_data_dir().join("data")
}

/// 检测目录是否具备实际写入权限（用于规避 Windows Program Files 安装目录只读导致日志无法写入）。
fn is_dir_writable(dir: &PathBuf) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".folio_write_probe");
    if fs::write(&probe, b"ok").is_ok() {
        let _ = fs::remove_file(&probe);
        true
    } else {
        false
    }
}

static DEFAULT_LOGS_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 获取默认的 `logs dir`（进程生命周期内仅探测一次写入权限，避免每写一条日志都竞争 `.folio_write_probe`）。
pub fn default_logs_dir() -> PathBuf {
    DEFAULT_LOGS_DIR
        .get_or_init(|| {
            if let Ok(exe) = std::env::current_exe() {
                if let Some(parent) = exe.parent() {
                    let candidate = parent.join("logs");
                    if is_dir_writable(&candidate) {
                        return candidate;
                    }
                }
            }
            app_data_dir().join("logs")
        })
        .clone()
}

/// 执行 `logs dir` 内部处理逻辑（所属模块：`storage`）。
pub fn logs_dir() -> PathBuf {
    let custom = load_settings().log_dir;
    let trimmed = custom.trim();
    if !trimmed.is_empty() {
        PathBuf::from(trimmed)
    } else {
        default_logs_dir()
    }
}

/// 获取默认的 `plugin dir`（所属模块：`storage`）。
pub fn default_plugin_dir() -> PathBuf {
    app_data_dir().join("plugins")
}

/// 执行 `settings path` 内部处理逻辑（所属模块：`storage`）。
fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

/// 执行 `history path` 内部处理逻辑（所属模块：`storage`）。
fn history_path() -> PathBuf {
    data_dir().join("history.json")
}

/// 执行 `settings cache` 内部处理逻辑（所属模块：`storage`）。
fn settings_cache() -> &'static RwLock<AppSettings> {
    SETTINGS_CACHE.get_or_init(|| {
        let _g = SETTINGS_LOCK.lock();
        let path = settings_path();
        let loaded = match fs::read_to_string(&path) {
            Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
            Err(_) => AppSettings::default(),
        };
        RwLock::new(loaded)
    })
}

/// 加载 `settings`（所属模块：`storage`）。
pub fn load_settings() -> AppSettings {
    settings_cache()
        .read()
        .map(|s| s.clone())
        .unwrap_or_default()
}

/// 保存 `settings`（所属模块：`storage`）。
pub fn save_settings(settings: &AppSettings) -> Result<(), String> {
    // 必须先确保 SETTINGS_CACHE 已初始化再获取 SETTINGS_LOCK，避免同线程重入死锁
    let cache = settings_cache();
    let _g = SETTINGS_LOCK.lock();
    let dir = data_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建配置目录失败: {}", e))?;
    let json = serde_json::to_string_pretty(settings)
        .map_err(|e| format!("序列化配置失败: {}", e))?;
    let tmp = dir.join("settings.json.tmp");
    fs::write(&tmp, json).map_err(|e| format!("写入临时配置失败: {}", e))?;
    fs::rename(&tmp, settings_path()).map_err(|e| format!("保存配置文件失败: {}", e))?;
    if let Ok(mut guard) = cache.write() {
        *guard = settings.clone();
    }
    Ok(())
}

/// 加载 `history`（所属模块：`storage`）。
pub fn load_history() -> Vec<ConversionRecord> {
    let _g = HISTORY_LOCK.lock();
    let path = history_path();
    match fs::read_to_string(&path) {
        Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// 追加 `history`（所属模块：`storage`）。
pub fn append_history(record: ConversionRecord) {
    let _g = HISTORY_LOCK.lock();
    let dir = data_dir();
    let _ = fs::create_dir_all(&dir);
    let path = history_path();
    let mut items: Vec<ConversionRecord> = fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    items.insert(0, record);
    if items.len() > 200 {
        items.truncate(200);
    }
    if let Ok(json) = serde_json::to_string_pretty(&items) {
        let tmp = dir.join("history.json.tmp");
        if fs::write(&tmp, json).is_ok() {
            let _ = fs::rename(&tmp, &path);
        }
    }
}

/// 清空 `history`（所属模块：`storage`）。
pub fn clear_history() -> Result<(), String> {
    let _g = HISTORY_LOCK.lock();
    let dir = data_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建数据目录失败: {}", e))?;
    let tmp = dir.join("history.json.tmp");
    fs::write(&tmp, "[]").map_err(|e| format!("写入临时历史文件失败: {}", e))?;
    fs::rename(&tmp, history_path()).map_err(|e| format!("清空历史记录失败: {}", e))
}

/// 获取当前 `timestamp`（所属模块：`storage`）。
pub fn now_timestamp() -> String {
    Zoned::now().strftime("%Y-%m-%d %H:%M:%S").to_string()
}

/// 创建新的 `record id`（所属模块：`storage`）。
pub fn new_record_id() -> String {
    let seq = RECORD_SEQ.fetch_add(1, Ordering::Relaxed) % 10_000;
    format!("{}-{:04}", Zoned::now().strftime("%Y%m%d%H%M%S%3f"), seq)
}

/// 写入日志 `line`（所属模块：`storage`）。
pub fn log_line(level: &str, module: &str, msg: &str) {
    let primary_dir = logs_dir();
    let _g = LOG_LOCK.lock();
    let today = Zoned::now().strftime("%Y-%m-%d").to_string();
    let dir = if fs::create_dir_all(&primary_dir).is_ok() {
        primary_dir
    } else {
        let fallback = app_data_dir().join("logs");
        if fs::create_dir_all(&fallback).is_err() {
            return;
        }
        fallback
    };
    let log_file = dir.join(format!("folio-{}.log", today));
    let opened = OpenOptions::new().create(true).append(true).open(&log_file).or_else(|_| {
        let fallback = app_data_dir().join("logs");
        let _ = fs::create_dir_all(&fallback);
        OpenOptions::new().create(true).append(true).open(fallback.join(format!("folio-{}.log", today)))
    });
    if let Ok(mut file) = opened {
        let ts = now_timestamp();
        let clean_msg = msg.replace('\r', " ").replace('\n', " | ");
        let _ = writeln!(file, "[{}] [{}] [{}] {}", ts, level, module, clean_msg);
        let _ = file.flush();
    }
}

/// 在指定目录中定位最新的运行日志文件。
fn find_latest_log_in_dir(dir: &PathBuf, today: &str) -> Option<PathBuf> {
    let today_file = dir.join(format!("folio-{}.log", today));
    if today_file.is_file() {
        return Some(today_file);
    }
    fs::read_dir(dir).ok().and_then(|entries| {
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|s| s.to_str())
                    .map(|n| n.starts_with("folio-") && n.ends_with(".log"))
                    .unwrap_or(false)
            })
            .collect();
        files.sort();
        files.pop()
    })
}

/// 读取 `recent logs`（所属模块：`storage`）。
pub fn read_recent_logs(max_lines: usize) -> String {
    let dir = logs_dir();
    let fallback_dir = app_data_dir().join("logs");
    let today = Zoned::now().strftime("%Y-%m-%d").to_string();
    let target = find_latest_log_in_dir(&dir, &today)
        .or_else(|| find_latest_log_in_dir(&fallback_dir, &today));

    let Some(path) = target else {
        return "暂无运行日志。".to_string();
    };
    let Ok(mut file) = File::open(&path) else {
        return "读取日志失败。".to_string();
    };
    let file_len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let tail_bytes: u64 = 64 * 1024;
    let truncated = file_len > tail_bytes;
    if truncated {
        let _ = file.seek(SeekFrom::Start(file_len - tail_bytes));
    }
    let mut buf = Vec::new();
    match file.read_to_end(&mut buf) {
        Ok(_) => {
            let content = String::from_utf8_lossy(&buf);
            let mut lines: Vec<&str> = content.lines().collect();
            // 若从文件尾部截断读取且 seek 偏移落在行中间，首行是残缺片段（含 UTF-8 截断乱码）需丢弃；
            // 窗口恰好从行首开始时（content 以 \n 开头）保留首行，避免误丢一条完整行。
            if truncated && !content.starts_with('\n') && !lines.is_empty() {
                lines.remove(0);
            }
            let start = lines.len().saturating_sub(max_lines);
            let joined = lines[start..].join("\n");
            if joined.trim().is_empty() {
                "暂无运行日志。".to_string()
            } else {
                joined
            }
        }
        Err(e) => format!("读取日志失败: {}", e),
    }
}
