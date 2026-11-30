use chrono::Local;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

static LOG_LOCK: Mutex<()> = Mutex::new(());
static HISTORY_LOCK: Mutex<()> = Mutex::new(());
static SETTINGS_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub theme: String,
    pub close_action: String,
    pub gitee_repo: String,
    pub use_cn_mirror: bool,
    pub first_launch_done: bool,
    pub auto_check_updates: bool,
    pub enable_splash: bool,
    pub plugin_dir: String,
    pub log_dir: String,
    pub onboarding_completed: bool,
    pub pp_tier: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: "system".to_string(),
            close_action: "ask".to_string(),
            gitee_repo: String::new(),
            use_cn_mirror: true,
            first_launch_done: false,
            auto_check_updates: true,
            enable_splash: true,
            plugin_dir: String::new(),
            log_dir: String::new(),
            onboarding_completed: false,
            pp_tier: "auto".to_string(),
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

pub fn app_data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("Folio")
}

pub fn data_dir() -> PathBuf {
    app_data_dir().join("data")
}

pub fn default_logs_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            return parent.join("logs");
        }
    }
    app_data_dir().join("logs")
}

pub fn logs_dir() -> PathBuf {
    let custom = load_settings().log_dir;
    let trimmed = custom.trim();
    if !trimmed.is_empty() {
        PathBuf::from(trimmed)
    } else {
        default_logs_dir()
    }
}

pub fn default_plugin_dir() -> PathBuf {
    app_data_dir().join("plugins")
}

fn settings_path() -> PathBuf {
    data_dir().join("settings.json")
}

fn history_path() -> PathBuf {
    data_dir().join("history.json")
}

pub fn load_settings() -> AppSettings {
    let _g = SETTINGS_LOCK.lock();
    let path = settings_path();
    match fs::read_to_string(&path) {
        Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
        Err(_) => AppSettings::default(),
    }
}

pub fn save_settings(settings: &AppSettings) -> Result<(), String> {
    let _g = SETTINGS_LOCK.lock();
    let dir = data_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建配置目录失败: {}", e))?;
    let json = serde_json::to_string_pretty(settings)
        .map_err(|e| format!("序列化配置失败: {}", e))?;
    let tmp = dir.join("settings.json.tmp");
    fs::write(&tmp, json).map_err(|e| format!("写入临时配置失败: {}", e))?;
    fs::rename(&tmp, settings_path()).map_err(|e| format!("保存配置文件失败: {}", e))?;
    Ok(())
}

pub fn load_history() -> Vec<ConversionRecord> {
    let _g = HISTORY_LOCK.lock();
    let path = history_path();
    match fs::read_to_string(&path) {
        Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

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

pub fn clear_history() -> Result<(), String> {
    let _g = HISTORY_LOCK.lock();
    let dir = data_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("创建数据目录失败: {}", e))?;
    fs::write(history_path(), "[]").map_err(|e| format!("清空历史记录失败: {}", e))
}

pub fn now_timestamp() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

pub fn new_record_id() -> String {
    Local::now().format("%Y%m%d%H%M%S%3f").to_string()
}

pub fn log_line(level: &str, module: &str, msg: &str) {
    let _g = LOG_LOCK.lock();
    let primary_dir = logs_dir();
    let today = Local::now().format("%Y-%m-%d").to_string();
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
    }
}

pub fn read_recent_logs(max_lines: usize) -> String {
    let _g = LOG_LOCK.lock();
    let dir = logs_dir();
    let today = Local::now().format("%Y-%m-%d").to_string();
    let today_file = dir.join(format!("folio-{}.log", today));
    let target = if today_file.is_file() {
        Some(today_file)
    } else {
        fs::read_dir(&dir)
            .ok()
            .and_then(|entries| {
                let mut files: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("log"))
                    .collect();
                files.sort();
                files.pop()
            })
    };

    let Some(path) = target else {
        return "暂无运行日志。".to_string();
    };
    match fs::read_to_string(&path) {
        Ok(content) => {
            let lines: Vec<&str> = content.lines().collect();
            let start = lines.len().saturating_sub(max_lines);
            lines[start..].join("\n")
        }
        Err(e) => format!("读取日志失败: {}", e),
    }
}
