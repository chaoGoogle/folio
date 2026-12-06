//! Folio 轻笺桌面端主入口与 Tauri IPC 命令层：
//! - 负责本地配置/历史/日志读写、静默热替换自动更新、按需插件管理（ONLYOFFICE x2t 与原生 ONNX OCR）
//! - 所有耗时文档处理均通过 spawn_blocking 在后台线程执行，不阻塞 UI 主线程

mod plugins;
mod storage;

use core_ipc::*;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::copy;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, WindowEvent};

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const GITHUB_REPO: &str = "chaoGoogle/folio";

static ENGINE_CACHE: Mutex<Option<Vec<core_convert::EngineInfo>>> = Mutex::new(None);

/// 将阻塞型文件处理或网络任务放入 Tokio 阻塞线程池执行，避免卡住主线程。
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> IpcResponse<T> + Send + 'static,
) -> IpcResponse<T> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .unwrap_or_else(|e| {
            let msg = format!("后台任务异常: {}", e);
            storage::log_line("ERROR", "runtime", &msg);
            IpcResponse::fail(msg)
        })
}

/// 记录 `tool run`（所属模块：`lib`）。
fn record_tool_run<T>(
    tool: &str,
    tool_label: &str,
    inputs: Vec<String>,
    output: String,
    started: Instant,
    res: &IpcResponse<T>,
    summary: String,
) {
    let duration_ms = started.elapsed().as_millis() as u64;
    if res.ok {
        storage::log_line(
            "INFO",
            tool,
            &format!("{} 成功 ({}ms): {}", tool_label, duration_ms, summary),
        );
    } else {
        storage::log_line(
            "ERROR",
            tool,
            &format!(
                "{} 失败 ({}ms): {}",
                tool_label,
                duration_ms,
                res.error.as_deref().unwrap_or("未知错误")
            ),
        );
    }
    storage::append_history(storage::ConversionRecord {
        id: storage::new_record_id(),
        timestamp: storage::now_timestamp(),
        tool: tool.to_string(),
        tool_label: tool_label.to_string(),
        inputs,
        output,
        success: res.ok,
        duration_ms,
        summary: if res.ok {
            summary
        } else {
            res.error.clone().unwrap_or_else(|| "执行失败".to_string())
        },
        error: res.error.clone(),
    });
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppInfo {
    pub version: String,
    pub os: String,
    pub arch: String,
    pub repo: String,
    pub data_dir: String,
    pub logs_dir: String,
    pub default_logs_dir: String,
    pub default_plugin_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PickFilesReq {
    pub title: String,
    pub extensions: Vec<String>,
    pub multiple: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveFileReq {
    pub title: String,
    pub default_name: String,
    pub extensions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub release_name: String,
    pub release_notes: String,
    pub release_url: String,
    pub published_at: String,
    pub asset_name: Option<String>,
    pub asset_download_url: Option<String>,
    pub asset_size_bytes: Option<u64>,
    pub source_used: String,
}

#[derive(Debug, Clone, Deserialize)]
struct LatestManifestAsset {
    name: String,
    url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct LatestManifest {
    version: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    published_at: String,
    #[serde(default)]
    release_url: String,
    #[serde(default)]
    assets: Vec<LatestManifestAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullUpdateReq {
    pub download_url: String,
    pub file_name: String,
    pub launch_after_download: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullUpdateResult {
    pub saved_path: String,
    pub bytes_written: u64,
    pub launched: bool,
    pub silent_inplace: bool,
}

/// 解析 `semver`（支持剥离 `+build` 元数据并区分稳定版与 `-prerelease` 优先级）。
/// 预发布段按 semver 规则逐段比较：数字段按数值、字母段按字典序，且数字段优先级低于字母段。
/// 返回元组可直接用 `>` 比较（rc10 > rc9 不再被字典序误判）。
fn parse_semver(v: &str) -> (u64, u64, u64, bool, Vec<(bool, u64, String)>) {
    let clean = v.trim().trim_start_matches('v').trim_start_matches('V');
    let no_build = clean.split('+').next().unwrap_or(clean);
    let (main, prerelease) = match no_build.split_once('-') {
        Some((m, pre)) => (m, pre.to_string()),
        None => (no_build, String::new()),
    };
    let mut parts = main.split('.').map(|s| s.parse::<u64>().unwrap_or(0));
    let pre_segments: Vec<(bool, u64, String)> = if prerelease.is_empty() {
        Vec::new()
    } else {
        prerelease
            .split('.')
            .map(|seg| match seg.parse::<u64>() {
                // (false, n, _) 数字段：按数值比较，且低于字母段
                Ok(n) => (false, n, String::new()),
                // (true, _, s) 字母段：按字典序比较
                Err(_) => (true, 0, seg.to_string()),
            })
            .collect()
    };
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        prerelease.is_empty(),
        pre_segments,
    )
}

/// 执行 `pick platform asset` 内部处理逻辑（所属模块：`lib`）。
fn pick_platform_asset(assets: &[LatestManifestAsset]) -> Option<(&str, &str, u64)> {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;

    // On Windows, prefer the atomic single-binary hot-swap update zip (0.5s silent swap, zero NSIS wizard)
    if os == "windows" {
        for asset in assets {
            if asset.name.eq_ignore_ascii_case("folio-update-win-x64.zip") && !asset.url.is_empty() {
                return Some((&asset.name, &asset.url, asset.size));
            }
        }
    }

    let preferred_exts: &[&str] = match os {
        "windows" => &[".exe", ".msi"],
        "macos" => &[".dmg"],
        "linux" => &[".deb", ".AppImage", ".rpm"],
        _ => &[".zip", ".tar.gz"],
    };

    let arch_hints: &[&str] = match (os, arch) {
        ("windows", "x86_64") => &["x64", "x86_64", "64"],
        ("windows", "x86") => &["x86", "i686", "32"],
        ("macos", "aarch64") => &["aarch64", "arm64"],
        ("macos", "x86_64") => &["x64", "x86_64"],
        ("linux", "x86_64") => &["amd64", "x86_64", "x64"],
        _ => &[],
    };

    for ext in preferred_exts {
        for asset in assets {
            if asset.name.ends_with(ext) && !asset.url.is_empty() && !asset.name.to_lowercase().contains("folio-x2t") && !asset.name.to_lowercase().contains("folio-ocr") {
                let lower = asset.name.to_lowercase();
                if arch_hints.is_empty() || arch_hints.iter().any(|h| lower.contains(h)) {
                    return Some((&asset.name, &asset.url, asset.size));
                }
            }
        }
    }

    for ext in preferred_exts {
        for asset in assets {
            if asset.name.ends_with(ext) && !asset.url.is_empty() && !asset.name.to_lowercase().contains("folio-x2t") && !asset.name.to_lowercase().contains("folio-ocr") {
                return Some((&asset.name, &asset.url, asset.size));
            }
        }
    }
    None
}

/// 清洗并规范化 `filename`（所属模块：`lib`）。
fn sanitize_filename(name: &str) -> String {
    let base = std::path::Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Folio-update.bin");
    base.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// 打开 `path with os`（所属模块：`lib`）。
fn open_path_with_os(path: &PathBuf) -> bool {
    let target = if path.is_file() {
        path.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| path.clone())
    } else {
        path.clone()
    };
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg(&target)
            .spawn()
            .is_ok()
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(&target).spawn().is_ok()
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(&target)
            .spawn()
            .is_ok()
    }
}

/// 执行 `launch installer inplace` 内部处理逻辑（所属模块：`lib`）。
fn launch_installer_inplace(installer_path: &PathBuf) -> (bool, bool) {
    #[cfg(target_os = "windows")]
    {
        use std::io::Read;
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let ext = installer_path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        // 1. Atomic single-binary hot-swap from folio-update-win-x64.zip (0.5s silent swap, zero NSIS wizard)
        if ext == "zip" {
            if let Ok(cur_exe) = std::env::current_exe() {
                let staged_exe = installer_path
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new("."))
                    .join("folio-new.exe");
                let extracted_ok = (|| -> Result<(), String> {
                    let f = File::open(installer_path).map_err(|e| e.to_string())?;
                    let mut z = zip::ZipArchive::new(f).map_err(|e| e.to_string())?;
                    for i in 0..z.len() {
                        let mut entry = z.by_index(i).map_err(|e| e.to_string())?;
                        let name = entry.name().map_err(|e| e.to_string())?.to_ascii_lowercase();
                        if name.ends_with(".exe") {
                            let mut out = File::create(&staged_exe).map_err(|e| e.to_string())?;
                            copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
                            let mut magic = [0u8; 2];
                            let mut chk = File::open(&staged_exe).map_err(|e| e.to_string())?;
                            chk.read_exact(&mut magic).map_err(|e| e.to_string())?;
                            if magic == *b"MZ" && std::fs::metadata(&staged_exe).map(|m| m.len() > 1_000_000).unwrap_or(false) {
                                return Ok(());
                            }
                        }
                    }
                    Err("update zip missing valid exe".to_string())
                })()
                .is_ok();

                if extracted_ok {
                    let pid = std::process::id();
                    let new_esc = staged_exe.to_string_lossy().replace("'", "''");
                    let cur_esc = cur_exe.to_string_lossy().replace("'", "''");
                    let zip_esc = installer_path.to_string_lossy().replace("'", "''");
                    let script = format!(
                        "Wait-Process -Id {pid} -Timeout 15 -ErrorAction SilentlyContinue;                          for ($i = 0; $i -lt 25; $i++) {{                            try {{ Move-Item -LiteralPath '{new_esc}' -Destination '{cur_esc}' -Force -ErrorAction Stop; break }}                            catch {{ Start-Sleep -Milliseconds 200 }}                          }};                          Remove-Item -LiteralPath '{zip_esc}' -Force -ErrorAction SilentlyContinue;                          Start-Process -FilePath '{cur_esc}'"
                    );
                    storage::log_line(
                        "INFO",
                        "updater",
                        &format!("启动 0.5 秒无感热替换更新并自动重启: {}", cur_exe.display()),
                    );
                    if std::process::Command::new("powershell.exe")
                        .creation_flags(CREATE_NO_WINDOW)
                        .args(["-NoProfile", "-NonInteractive", "-WindowStyle", "Hidden", "-Command", &script])
                        .spawn()
                        .is_ok()
                    {
                        return (true, true);
                    }
                } else {
                    let _ = std::fs::remove_file(&staged_exe);
                    storage::log_line("ERROR", "updater", "热更新压缩包解压校验失败，已终止安装");
                }
            }
            return (false, false);
        }

        // 2. Fallback for NSIS setup.exe (already compiled with SilentInstall silent + auto-launch hook)
        let ok = std::process::Command::new(installer_path)
            .creation_flags(CREATE_NO_WINDOW)
            .arg("/S")
            .spawn()
            .is_ok();
        (ok, ok)
    }
    #[cfg(target_os = "macos")]
    {
        (
            std::process::Command::new("open")
                .arg(installer_path)
                .spawn()
                .is_ok(),
            false,
        )
    }
    #[cfg(target_os = "linux")]
    {
        (
            std::process::Command::new("xdg-open")
                .arg(installer_path)
                .spawn()
                .is_ok(),
            false,
        )
    }
}

/// 判断是否 `allowed update url`（仅允许官方 GitHub / 已配置的 Gitee 仓库及加速代理）。
fn is_allowed_update_url(url: &str) -> bool {
    let settings = storage::load_settings();
    let gitee = settings.gitee_repo.trim().trim_matches('/');
    let effective_gitee = if gitee.is_empty() { "nizhongchao/folio" } else { gitee };
    let gh_prefix = format!("https://github.com/{}/", GITHUB_REPO);
    let gh_proxy_prefix = format!("https://gh-proxy.com/https://github.com/{}/", GITHUB_REPO);
    let gitee_prefix = format!("https://gitee.com/{}/", effective_gitee);
    url.starts_with(&gh_prefix)
        || url.starts_with(&gh_proxy_prefix)
        || url.starts_with(&gitee_prefix)
        || url.starts_with("https://objects.githubusercontent.com/")
}

/// IPC 接口：返回应用版本、默认插件目录及默认日志目录信息。
#[tauri::command]
async fn cmd_get_app_info() -> IpcResponse<AppInfo> {
    blocking(|| {
        IpcResponse::success(AppInfo {
            version: APP_VERSION.to_string(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            repo: GITHUB_REPO.to_string(),
            data_dir: storage::app_data_dir().to_string_lossy().to_string(),
            logs_dir: storage::logs_dir().to_string_lossy().to_string(),
            default_logs_dir: storage::default_logs_dir().to_string_lossy().to_string(),
            default_plugin_dir: storage::default_plugin_dir().to_string_lossy().to_string(),
        })
    })
    .await
}

/// IPC 接口：读取当前持久化的应用设置。
#[tauri::command]
async fn cmd_get_settings() -> IpcResponse<storage::AppSettings> {
    blocking(|| IpcResponse::success(storage::load_settings())).await
}

/// IPC 接口：校验并保存前端提交的应用设置。
#[tauri::command]
async fn cmd_save_settings(settings: storage::AppSettings) -> IpcResponse<storage::AppSettings> {
    blocking(move || {
        let prev_plugin_dir = storage::load_settings().plugin_dir;
        match storage::save_settings(&settings) {
            Ok(()) => {
                if prev_plugin_dir.trim() != settings.plugin_dir.trim() {
                    plugins::release_native_ocr_engine();
                }
                storage::log_line("INFO", "settings", "已保存用户配置");
                IpcResponse::success(settings)
            }
            Err(e) => {
                storage::log_line("ERROR", "settings", &e);
                IpcResponse::fail(e)
            }
        }
    })
    .await
}

/// IPC 接口：获取本地历史转换记录列表。
#[tauri::command]
async fn cmd_get_history() -> IpcResponse<Vec<storage::ConversionRecord>> {
    blocking(|| IpcResponse::success(storage::load_history())).await
}

/// IPC 接口：清空本地历史转换记录。
#[tauri::command]
async fn cmd_clear_history() -> IpcResponse<bool> {
    blocking(|| match storage::clear_history() {
        Ok(()) => {
            storage::log_line("INFO", "history", "已清空转换历史记录");
            IpcResponse::success(true)
        }
        Err(e) => IpcResponse::fail(e),
    })
    .await
}

/// IPC 接口：读取最近指定行数的本地运行日志。
#[tauri::command]
async fn cmd_get_recent_logs(max_lines: Option<usize>) -> IpcResponse<String> {
    blocking(move || IpcResponse::success(storage::read_recent_logs(max_lines.unwrap_or(120)))).await
}

/// IPC 接口：在安全白名单校验后调用系统默认程序打开本地文档或文件夹。
#[tauri::command]
async fn cmd_open_path(path: String) -> IpcResponse<bool> {
    blocking(move || {
        let trimmed = path.trim();
        if trimmed.is_empty()
            || trimmed.contains("://")
            || trimmed.starts_with("\\\\")
            || trimmed.starts_with("//")
            || trimmed.starts_with('/')
        {
            return IpcResponse::fail("仅允许打开本地已存在的文档或文件夹路径");
        }
        let pb = PathBuf::from(trimmed);
        if !pb.exists() {
            return IpcResponse::fail(format!("路径不存在: {}", trimmed));
        }
        if pb.is_file() {
            let ext = pb
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            const BLOCKED_EXTS: &[&str] = &[
                "exe", "bat", "cmd", "ps1", "vbs", "vbe", "js", "jse", "msi", "msp",
                "scr", "com", "pif", "lnk", "reg", "hta", "dll", "sh", "url", "cpl",
                "msc", "wsf", "wsh", "jar", "chm", "scf", "iso",
            ];
            if BLOCKED_EXTS.contains(&ext.as_str()) {
                return IpcResponse::fail(format!("安全策略已拦截打开可执行/脚本文件 (.{})", ext));
            }
        }
        if open_path_with_os(&pb) {
            IpcResponse::success(true)
        } else {
            IpcResponse::fail(format!("无法打开路径: {}", trimmed))
        }
    })
    .await
}

/// IPC 接口：根据用户选择执行最小化至托盘或彻底退出应用。
#[tauri::command]
async fn cmd_perform_close(
    app: tauri::AppHandle,
    action: String,
    remember: bool,
) -> IpcResponse<bool> {
    if remember && (action == "tray" || action == "exit") {
        let mut s = storage::load_settings();
        s.close_action = action.clone();
        let _ = storage::save_settings(&s);
    }
    if action == "tray" {
        if let Some(win) = app.get_webview_window("main") {
            let _ = win.hide();
        }
        storage::log_line("INFO", "window", "主窗口已隐藏至系统托盘");
        IpcResponse::success(true)
    } else {
        storage::log_line("INFO", "window", "用户选择直接退出 Folio");
        app.exit(0);
        IpcResponse::success(true)
    }
}

/// IPC 接口：弹出系统文件选择对话框并返回选中路径列表。
#[tauri::command]
async fn cmd_pick_files(req: PickFilesReq) -> IpcResponse<Vec<String>> {
    blocking(move || {
        let mut dialog = rfd::FileDialog::new().set_title(&req.title);
        if !req.extensions.is_empty() {
            let ext_refs: Vec<&str> = req.extensions.iter().map(|s| s.as_str()).collect();
            dialog = dialog.add_filter("支持的文档", &ext_refs);
        }
        let paths = if req.multiple {
            dialog
                .pick_files()
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect()
        } else {
            dialog
                .pick_file()
                .map(|p| vec![p.to_string_lossy().to_string()])
                .unwrap_or_default()
        };
        IpcResponse::success(paths)
    })
    .await
}

/// IPC 接口：弹出系统文件夹选择对话框并返回选中目录。
#[tauri::command]
async fn cmd_pick_folder(title: String) -> IpcResponse<Option<String>> {
    blocking(move || {
        let picked = rfd::FileDialog::new()
            .set_title(&title)
            .pick_folder()
            .map(|p| p.to_string_lossy().to_string());
        IpcResponse::success(picked)
    })
    .await
}

/// IPC 接口：弹出系统文件保存对话框并返回目标输出路径。
#[tauri::command]
async fn cmd_save_file(req: SaveFileReq) -> IpcResponse<Option<String>> {
    blocking(move || {
        let mut dialog = rfd::FileDialog::new()
            .set_title(&req.title)
            .set_file_name(&req.default_name);
        if !req.extensions.is_empty() {
            let ext_refs: Vec<&str> = req.extensions.iter().map(|s| s.as_str()).collect();
            dialog = dialog.add_filter("输出文件", &ext_refs);
        }
        let picked = dialog
            .save_file()
            .map(|p| p.to_string_lossy().to_string());
        IpcResponse::success(picked)
    })
    .await
}

/// IPC 接口：优先探测 Gitee 与 GitHub Release 检查最新可用版本。
#[tauri::command]
async fn cmd_check_for_updates() -> IpcResponse<UpdateCheckResult> {
    blocking(|| {
        let settings = storage::load_settings();
        let official_url = format!(
            "https://github.com/{}/releases/latest/download/latest.json",
            GITHUB_REPO
        );

        let mut sources: Vec<(String, String)> = Vec::new();
        let gitee = settings.gitee_repo.trim().trim_matches('/');
        let effective_gitee = if gitee.is_empty() { "nizhongchao/folio" } else { gitee };
        let gitee_manifest_url = format!(
            "https://gitee.com/{}/releases/download/latest/latest.json",
            effective_gitee
        );
        // 不再使用容易被 Gitee 防火墙拦截返回 403/405 的 HEAD 探测，直接以标准浏览器 UA 发起 GET 请求，失败自动回退国内镜像与 GitHub
        if settings.use_cn_mirror || !gitee.is_empty() {
            sources.push(("Gitee 国内源".to_string(), gitee_manifest_url));
        }
        if settings.use_cn_mirror {
            sources.push((
                "国内加速源".to_string(),
                format!("https://gh-proxy.com/{}", official_url),
            ));
        }
        sources.push(("GitHub 官方源".to_string(), official_url));

        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(8)))
            .build()
            .into();

        let mut last_err = String::new();
        let mut fetched: Option<(String, LatestManifest)> = None;
        let browser_ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

        for (label, url) in &sources {
            match agent
                .get(url)
                .header("User-Agent", browser_ua)
                .header("Accept", "application/json, */*")
                .call()
            {
                Ok(mut r) => match r.body_mut().read_json::<LatestManifest>() {
                    Ok(m) => {
                        storage::log_line(
                            "INFO",
                            "updater",
                            &format!("成功从 {} 获取更新清单: v{}", label, m.version),
                        );
                        fetched = Some((label.clone(), m));
                        break;
                    }
                    Err(e) => {
                        last_err = format!("{} 解析失败: {}", label, e);
                        storage::log_line("WARN", "updater", &last_err);
                    }
                },
                Err(ureq::Error::StatusCode(404)) => {
                    last_err = format!("{} 尚未发布 latest.json (404)", label);
                    storage::log_line("WARN", "updater", &last_err);
                }
                Err(e) => {
                    last_err = format!("{} 连接失败: {}", label, e);
                    storage::log_line("WARN", "updater", &last_err);
                }
            }
        }

        let Some((source_used, manifest)) = fetched else {
            return IpcResponse::fail(format!(
                "无法获取更新清单（离线不影响本地功能）: {}",
                last_err
            ));
        };

        let latest_clean = manifest
            .version
            .trim()
            .trim_start_matches('v')
            .trim_start_matches('V')
            .to_string();
        let has_update = parse_semver(&latest_clean) > parse_semver(APP_VERSION);
        let release_name = if manifest.name.is_empty() {
            if manifest.tag.is_empty() {
                format!("Folio v{}", latest_clean)
            } else {
                manifest.tag.clone()
            }
        } else {
            manifest.name.clone()
        };
        let release_url = if manifest.release_url.is_empty() {
            format!("https://github.com/{}/releases", GITHUB_REPO)
        } else {
            manifest.release_url.clone()
        };

        let picked = pick_platform_asset(&manifest.assets);

        IpcResponse::success(UpdateCheckResult {
            current_version: APP_VERSION.to_string(),
            latest_version: latest_clean,
            has_update,
            release_name,
            release_notes: manifest.notes,
            release_url,
            published_at: manifest.published_at,
            asset_name: picked.map(|(n, _, _)| n.to_string()),
            asset_download_url: picked.map(|(_, u, _)| u.to_string()),
            asset_size_bytes: picked.map(|(_, _, s)| s),
            source_used,
        })
    })
    .await
}

/// IPC 接口：拉取受信任更新源的安装包并触发静默热替换或静默安装。
#[tauri::command]
async fn cmd_pull_update(
    app: tauri::AppHandle,
    req: PullUpdateReq,
) -> IpcResponse<PullUpdateResult> {
    let res = blocking(move || {
        if !is_allowed_update_url(&req.download_url) {
            return IpcResponse::fail("仅允许从受信任的 GitHub / Gitee Release 域名拉取安装包更新");
        }

        let settings = storage::load_settings();
        let mut urls: Vec<String> = Vec::new();
        let gitee = settings.gitee_repo.trim().trim_matches('/');
        let effective_gitee = if gitee.is_empty() { "nizhongchao/folio" } else { gitee };
        let safe_dl_name = sanitize_filename(&req.file_name);
        let gitee_asset_url = format!(
            "https://gitee.com/{}/releases/download/latest/{}",
            effective_gitee, safe_dl_name
        );

        let probe_agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(4)))
            .build()
            .into();
        // Gitee WAF 会对 HEAD 返回 403/405，改用带浏览器 UA 的 Range GET 探测，并尊重 use_cn_mirror 设置
        let gitee_ok = if settings.use_cn_mirror {
            probe_agent
                .get(&gitee_asset_url)
                .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
                .header("Range", "bytes=0-0")
                .call()
                .is_ok()
        } else {
            false
        };

        if gitee_ok {
            storage::log_line("INFO", "updater", &format!("Gitee 连通性检测通畅，优先从国内 Gitee 下载更新: {}", gitee_asset_url));
            urls.push(gitee_asset_url);
        } else if settings.use_cn_mirror {
            storage::log_line("INFO", "updater", "Gitee 更新包暂不可达，自动切换 GitHub 线路");
            if req.download_url.starts_with("https://github.com/") {
                urls.push(format!("https://gh-proxy.com/{}", req.download_url));
            }
        }
        urls.push(req.download_url.clone());

        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(120)))
            .build()
            .into();

        let mut last_err = String::new();
        let mut resp_opt = None;
        for url in &urls {
            storage::log_line("INFO", "updater", &format!("开始下载安装包: {}", url));
            match agent
                .get(url)
                .header("User-Agent", &format!("Folio/{}", APP_VERSION))
                .call()
            {
                Ok(r) => {
                    resp_opt = Some(r);
                    break;
                }
                Err(e) => {
                    last_err = format!("{}", e);
                    storage::log_line("WARN", "updater", &format!("安装包下载源失败: {}", last_err));
                }
            }
        }

        let Some(resp) = resp_opt else {
            return IpcResponse::fail(format!("拉取更新包失败: {}", last_err));
        };

        let update_dir = std::env::temp_dir().join("folio-updates");
        if let Err(e) = std::fs::create_dir_all(&update_dir) {
            return IpcResponse::fail(format!("创建更新缓存目录失败: {}", e));
        }

        let safe_name = sanitize_filename(&req.file_name);
        let target_path = update_dir.join(&safe_name);
        let part_path = update_dir.join(format!("{}.part", safe_name));
        let mut out = match File::create(&part_path) {
            Ok(f) => f,
            Err(e) => return IpcResponse::fail(format!("写入更新包失败: {}", e)),
        };

        let mut reader = resp.into_body().into_reader();
        let bytes_written = match copy(&mut reader, &mut out) {
            Ok(n) => n,
            Err(e) => {
                drop(out);
                let _ = std::fs::remove_file(&part_path);
                return IpcResponse::fail(format!("下载更新包中断: {}", e));
            }
        };
        drop(out);
        if let Err(e) = std::fs::rename(&part_path, &target_path) {
            let _ = std::fs::remove_file(&part_path);
            return IpcResponse::fail(format!("保存更新包失败: {}", e));
        }

        storage::log_line(
            "INFO",
            "updater",
            &format!(
                "安装包下载完成: {} ({} bytes)",
                target_path.display(),
                bytes_written
            ),
        );

        let (launched, silent_inplace) = if req.launch_after_download {
            launch_installer_inplace(&target_path)
        } else {
            (false, false)
        };

        if req.launch_after_download && !launched {
            return IpcResponse::fail(format!(
                "更新包已下载至 {}，但自动启动安装程序失败，请手动解压/运行安装包",
                target_path.display()
            ));
        }

        IpcResponse::success(PullUpdateResult {
            saved_path: target_path.to_string_lossy().to_string(),
            bytes_written,
            launched,
            silent_inplace,
        })
    })
    .await;

    if res.ok {
        if let Some(data) = &res.data {
            if data.launched && data.silent_inplace {
                let app_clone = app.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(600));
                    app_clone.exit(0);
                });
            }
        }
    }

    res
}

/// 检测 `engines`（所属模块：`lib`）。
#[tauri::command]
async fn detect_engines(force: Option<bool>) -> IpcResponse<Vec<core_convert::EngineInfo>> {
    blocking(move || {
        let do_force = force.unwrap_or(false);
        if !do_force {
            if let Ok(guard) = ENGINE_CACHE.lock() {
                if let Some(cached) = guard.as_ref() {
                    return IpcResponse::success(cached.clone());
                }
            }
        }
        let res = ipc_detect_engines();
        if res.ok {
            if let Some(data) = &res.data {
                if let Ok(mut guard) = ENGINE_CACHE.lock() {
                    *guard = Some(data.clone());
                }
            }
        }
        res
    })
    .await
}

/// IPC 接口：查询全部按需插件的安装、校验及实时下载状态。
#[tauri::command]
async fn cmd_plugin_status() -> IpcResponse<Vec<plugins::PluginStatus>> {
    blocking(|| IpcResponse::success(plugins::plugin_statuses())).await
}

/// 查找 `plugin status`（所属模块：`lib`）。
fn find_plugin_status(id: &str) -> Option<plugins::PluginStatus> {
    plugins::plugin_statuses().into_iter().find(|p| p.id == id)
}

/// IPC 接口：采集当前本机 CPU、内存及 NVIDIA GPU/显存实时占用。
#[tauri::command]
async fn cmd_get_system_usage() -> IpcResponse<plugins::SystemUsage> {
    blocking(|| IpcResponse::success(plugins::get_system_usage())).await
}

/// IPC 接口：返回本机硬件画像及原生 ONNX OCR 推理设备信息。
#[tauri::command]
async fn cmd_get_hardware_profile() -> IpcResponse<plugins::HardwareProfile> {
    blocking(|| IpcResponse::success(plugins::detect_hardware_profile())).await
}

/// IPC 接口：对指定插件及缓存模型权重执行完整性校验。
#[tauri::command]
async fn cmd_verify_plugin(id: String) -> IpcResponse<plugins::PluginStatus> {
    blocking(move || {
        match id.as_str() {
            "x2t" => { let _ = plugins::verify_x2t(); }
            "native-ocr" => {
                let _ = plugins::verify_native_ocr();
            }
            _ => return IpcResponse::fail(format!("未知插件 ID: {}", id)),
        }
        match find_plugin_status(&id) {
            Some(s) => IpcResponse::success(s),
            None => IpcResponse::fail(format!("未找到插件: {}", id)),
        }
    })
    .await
}

/// IPC 接口：按需下载、解压并校验指定扩展插件。
#[tauri::command]
async fn cmd_install_plugin(app: tauri::AppHandle, id: String) -> IpcResponse<plugins::PluginStatus> {
    blocking(move || {
        let settings = storage::load_settings();
        let app_emit = app.clone();
        let res: Result<(), String> = match id.as_str() {
            "x2t" => plugins::install_x2t_with_progress(settings.use_cn_mirror, move |ev| {
                let _ = app_emit.emit("folio://plugin-progress", ev);
            }).map(|_| ()),
            "native-ocr" => plugins::install_native_ocr_with_progress(settings.use_cn_mirror, move |ev| {
                let _ = app_emit.emit("folio://plugin-progress", ev);
            }).map(|_| ()),
            _ => return IpcResponse::fail(format!("未知插件 ID: {}", id)),
        };
        match res {
            Ok(()) => match find_plugin_status(&id) {
                Some(s) => IpcResponse::success(s),
                None => IpcResponse::fail(format!("未找到插件: {}", id)),
            },
            Err(e) => {
                storage::log_line("ERROR", "plugins", &e);
                IpcResponse::fail(e)
            }
        }
    })
    .await
}

/// IPC 接口：卸载指定插件并清理残留临时文件。
#[tauri::command]
async fn cmd_delete_plugin(id: String) -> IpcResponse<plugins::PluginStatus> {
    blocking(move || {
        let res = match id.as_str() {
            "x2t" => plugins::delete_x2t(),
            "native-ocr" => plugins::delete_native_ocr(),
            _ => return IpcResponse::fail(format!("未知插件 ID: {}", id)),
        };
        match res {
            Ok(()) => match find_plugin_status(&id) {
                Some(s) => IpcResponse::success(s),
                None => IpcResponse::fail(format!("未找到插件: {}", id)),
            },
            Err(e) => {
                storage::log_line("ERROR", "plugins", &e);
                IpcResponse::fail(e)
            }
        }
    })
    .await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfToImagesReq {
    pub input: String,
    pub output_dir: String,
    pub dpi: u32,
    pub format: String,
}

/// IPC 接口：调用 x2t 将 PDF 渲染为高清图片或纵向拼接长图。
#[tauri::command]
async fn cmd_pdf_to_images(req: PdfToImagesReq) -> IpcResponse<Vec<String>> {
    blocking(move || {
        let started = Instant::now();
        let inputs = vec![req.input.clone()];
        let output = req.output_dir.clone();
        let settings = storage::load_settings();
        let x2t_bin = match plugins::ensure_x2t(settings.use_cn_mirror) {
            Ok(p) => p,
            Err(e) => {
                let fail: IpcResponse<Vec<String>> = IpcResponse::fail(e);
                record_tool_run("pdf-to-images", "PDF 转图片", inputs, output, started, &fail, String::new());
                return fail;
            }
        };
        let res: IpcResponse<Vec<String>> = match core_convert::x2t_pdf_to_images(
            &x2t_bin,
            &PathBuf::from(&req.input),
            &PathBuf::from(&req.output_dir),
            &req.format,
            req.dpi,
            false,
        ) {
            Ok(paths) => IpcResponse::success(
                paths.into_iter().map(|p| p.to_string_lossy().to_string()).collect(),
            ),
            Err(e) => IpcResponse::fail(e),
        };
        let summary = format!("导出 {} 张图片（ONLYOFFICE x2t）", res.data.as_ref().map(|v| v.len()).unwrap_or(0));
        record_tool_run("pdf-to-images", "PDF 转图片", inputs, output, started, &res, summary);
        res
    })
    .await
}

/// IPC 接口：合并多个 PDF 文件为单一输出文档。
#[tauri::command]
async fn cmd_merge_pdfs(req: PdfMergeReq) -> IpcResponse<usize> {
    blocking(move || {
        let started = Instant::now();
        let inputs = req.inputs.clone();
        let output = req.output.clone();
        let res = ipc_merge_pdfs(req);
        let summary = format!("合并完成，共 {} 页", res.data.unwrap_or(0));
        record_tool_run("pdf-merge", "合并 PDF", inputs, output, started, &res, summary);
        res
    })
    .await
}

/// IPC 接口：按自定义页码范围或固定页数拆分 PDF 文档。
#[tauri::command]
async fn cmd_split_pdf_ranges(req: PdfSplitRangesReq) -> IpcResponse<Vec<String>> {
    blocking(move || {
        let started = Instant::now();
        let inputs = vec![req.input.clone()];
        let output = req.output_dir.clone();
        let res = ipc_split_pdf_ranges(req);
        let summary = format!("拆分出 {} 个文件", res.data.as_ref().map(|v| v.len()).unwrap_or(0));
        record_tool_run("pdf-split", "拆分 PDF", inputs, output, started, &res, summary);
        res
    })
    .await
}

/// IPC 接口：为 PDF 批量叠加防篡改中文平铺水印。
#[tauri::command]
async fn cmd_add_watermark(req: PdfWatermarkReq) -> IpcResponse<usize> {
    blocking(move || {
        let started = Instant::now();
        let inputs = vec![req.input.clone()];
        let output = req.output.clone();
        let res = ipc_add_watermark(req);
        let summary = format!("处理 {} 页水印", res.data.unwrap_or(0));
        record_tool_run("pdf-watermark", "PDF 添加水印", inputs, output, started, &res, summary);
        res
    })
    .await
}

/// IPC 接口：压缩优化 PDF 体积并返回压缩前后字节统计。
#[tauri::command]
async fn cmd_compress_pdf(req: PathPairReq) -> IpcResponse<CompressPdfData> {
    blocking(move || {
        let started = Instant::now();
        let inputs = vec![req.input.clone()];
        let output = req.output.clone();
        let res = ipc_compress_pdf(req);
        let summary = res
            .data
            .as_ref()
            .map(|d| format!("{} KB → {} KB", d.original_bytes / 1024, d.compressed_bytes / 1024))
            .unwrap_or_default();
        record_tool_run("pdf-compress", "压缩 PDF", inputs, output, started, &res, summary);
        res
    })
    .await
}

/// IPC 接口：在 Word 文档中执行跨 Run 无损文本/正则替换。
#[tauri::command]
async fn cmd_replace_docx(req: DocxReplaceReq) -> IpcResponse<core_docx::ReplaceReport> {
    blocking(move || {
        let started = Instant::now();
        let inputs = vec![req.input.clone()];
        let output = req.output.clone();
        let res = ipc_replace_docx(req);
        let summary = res
            .data
            .as_ref()
            .map(|r| format!("替换 {} 处", r.total_replacements))
            .unwrap_or_default();
        record_tool_run("docx-replace", "Word 批量替换", inputs, output, started, &res, summary);
        res
    })
    .await
}

/// IPC 接口：清理 Word 文档作者、修订记录、批注等敏感元数据。
#[tauri::command]
async fn cmd_clean_docx(req: PathPairReq) -> IpcResponse<core_docx::CleanMetadataReport> {
    blocking(move || {
        let started = Instant::now();
        let inputs = vec![req.input.clone()];
        let output = req.output.clone();
        let res = ipc_clean_docx(req);
        let summary = "脱敏清理完成".to_string();
        record_tool_run("docx-clean", "Word 脱敏清理", inputs, output, started, &res, summary);
        res
    })
    .await
}

/// IPC 接口：压缩 Word 内嵌大图以显著减小文档体积。
#[tauri::command]
async fn cmd_slim_docx(req: PathPairReq) -> IpcResponse<core_docx::SlimReport> {
    blocking(move || {
        let started = Instant::now();
        let inputs = vec![req.input.clone()];
        let output = req.output.clone();
        let res = ipc_slim_docx(req);
        let summary = res
            .data
            .as_ref()
            .map(|r| format!("瘦身 {} 张图片", r.images_compressed))
            .unwrap_or_default();
        record_tool_run("docx-slim", "Word 文档瘦身", inputs, output, started, &res, summary);
        res
    })
    .await
}

/// IPC 接口：重建并修复损坏的 Word ZIP 归档与畸形 XML 结构。
#[tauri::command]
async fn cmd_repair_docx(req: PathPairReq) -> IpcResponse<core_docx::RepairReport> {
    blocking(move || {
        let started = Instant::now();
        let inputs = vec![req.input.clone()];
        let output = req.output.clone();
        let res = ipc_repair_docx(req);
        let summary = "Word 损坏修复完成".to_string();
        record_tool_run("docx-repair", "Word 损坏修复", inputs, output, started, &res, summary);
        res
    })
    .await
}

#[derive(Deserialize)]
struct PdfToMarkdownCmdReq {
    input: String,
    output: String,
    #[serde(default)]
    use_ocr: bool,
}

#[derive(Deserialize)]
struct OcrImagesCmdReq {
    inputs: Vec<String>,
    output: String,
    format: String,
}

#[derive(Serialize)]
struct OcrImagesResultData {
    output_path: PathBuf,
    page_count: usize,
    line_count: usize,
    engine_used: String,
    text_preview: String,
}

/// IPC 接口：将单张或多张图片通过原生 ONNX OCR 转换为 Word、Markdown 或纯文本。
#[tauri::command]
async fn cmd_ocr_images(app: tauri::AppHandle, req: OcrImagesCmdReq) -> IpcResponse<OcrImagesResultData> {
    blocking(move || {
        let started = Instant::now();
        let settings = storage::load_settings();
        if plugins::verify_native_ocr().is_err() {
            let app_emit = app.clone();
            if let Err(e) = plugins::install_native_ocr_with_progress(settings.use_cn_mirror, move |ev| {
                let _ = app_emit.emit("folio://plugin-progress", ev);
            }) {
                let fail: IpcResponse<OcrImagesResultData> = IpcResponse::fail(e);
                record_tool_run("image-ocr", "图片 OCR 识别", req.inputs.clone(), req.output.clone(), started, &fail, String::new());
                return fail;
            }
        }
        let in_paths: Vec<PathBuf> = req.inputs.iter().map(PathBuf::from).collect();
        let target_ext = match req.format.trim().to_ascii_lowercase().as_str() {
            "md" | "markdown" => "md",
            "txt" | "text" => "txt",
            _ => "docx",
        };
        let mut out_pb = PathBuf::from(&req.output);
        if out_pb.extension().and_then(|e| e.to_str()).map(|e| !e.eq_ignore_ascii_case(target_ext)).unwrap_or(true) {
            out_pb.set_extension(target_ext);
        }
        let app_prog = app.clone();
        let actual_out = out_pb.to_string_lossy().to_string();
        let res = match plugins::run_native_ocr_images(&in_paths, &out_pb, &req.format, &settings.pp_device, move |percent, message| {
            let _ = app_prog.emit("folio://convert-progress", serde_json::json!({ "percent": percent, "message": message }));
        }) {
            Ok((pages, lines, dev, preview)) => {
                let tag = if dev == "directml" { "DirectML GPU 加速" } else { "多核 CPU 原生推理" };
                IpcResponse::success(OcrImagesResultData {
                    output_path: out_pb,
                    page_count: pages,
                    line_count: lines,
                    engine_used: format!("原生 ONNX PP-OCRv4（{}）", tag),
                    text_preview: preview,
                })
            }
            Err(e) => IpcResponse::fail(e),
        };
        let summary = res.data.as_ref().map(|r| format!("识别 {} 张图片共 {} 行", r.page_count, r.line_count)).unwrap_or_default();
        record_tool_run("image-ocr", "图片 OCR 识别", req.inputs, actual_out, started, &res, summary);
        res
    })
    .await
}

/// IPC 接口：将扫描件 PDF 通过原生 ONNX OCR 转换为带隐形可搜索文字层的双层 PDF。
#[tauri::command]
async fn cmd_pdf_to_searchable_pdf(app: tauri::AppHandle, req: PathPairReq) -> IpcResponse<OcrImagesResultData> {
    blocking(move || {
        let started = Instant::now();
        let settings = storage::load_settings();
        let inputs = vec![req.input.clone()];
        if plugins::verify_native_ocr().is_err() {
            let app_emit = app.clone();
            if let Err(e) = plugins::install_native_ocr_with_progress(settings.use_cn_mirror, move |ev| {
                let _ = app_emit.emit("folio://plugin-progress", ev);
            }) {
                let fail: IpcResponse<OcrImagesResultData> = IpcResponse::fail(e);
                record_tool_run("pdf-searchable", "扫描件转双层 PDF", inputs, req.output.clone(), started, &fail, String::new());
                return fail;
            }
        }
        let in_pb = PathBuf::from(&req.input);
        let mut out_pb = PathBuf::from(&req.output);
        if out_pb.extension().and_then(|e| e.to_str()).map(|e| !e.eq_ignore_ascii_case("pdf")).unwrap_or(true) {
            out_pb.set_extension("pdf");
        }
        let actual_out = out_pb.to_string_lossy().to_string();
        let app_prog = app.clone();
        let res = match plugins::run_native_ocr_searchable_pdf(&in_pb, &out_pb, &settings.pp_device, settings.use_cn_mirror, move |percent, message| {
            let _ = app_prog.emit("folio://convert-progress", serde_json::json!({ "percent": percent, "message": message }));
        }) {
            Ok(s) => {
                let tag = if s.actual_device == "directml" { "DirectML GPU 加速" } else { "多核 CPU 原生推理" };
                IpcResponse::success(OcrImagesResultData {
                    output_path: out_pb,
                    page_count: s.page_count,
                    line_count: s.line_count,
                    engine_used: format!("原生 ONNX 双层可搜索 PDF（{}）", tag),
                    text_preview: String::new(),
                })
            }
            Err(e) => IpcResponse::fail(e),
        };
        let summary = res.data.as_ref().map(|r| format!("为 {} 页扫描件叠加可搜索文字层（{} 行）", r.page_count, r.line_count)).unwrap_or_default();
        record_tool_run("pdf-searchable", "扫描件转双层 PDF", inputs, actual_out, started, &res, summary);
        res
    })
    .await
}

/// 统计文本中异常替换字符或私有区乱码数量，用于判断主转换输出是否需要 OCR 修复。
fn count_garbled_chars_in_text(text: &str) -> usize {
    text.chars()
        .filter(|&c| c == '\u{FFFD}' || ('\u{E000}'..='\u{F8FF}').contains(&c))
        .count()
}

/// IPC 接口：将 PDF 转换为结构化 Markdown（先走 x2t/原生高保真转换并体检，仅在扫描件/缺字/乱码时自动触发原生 ONNX OCR 优化）。
#[tauri::command]
async fn cmd_pdf_to_markdown(app: tauri::AppHandle, req: PdfToMarkdownCmdReq) -> IpcResponse<core_convert::PdfToMarkdownResult> {
    blocking(move || {
        let started = Instant::now();
        let inputs = vec![req.input.clone()];
        let output = req.output.clone();
        let in_pb = PathBuf::from(&req.input);
        let out_pb = PathBuf::from(&req.output);

        // 第 1 步：始终先走 ONLYOFFICE x2t / 纯 Rust 原生提取，完整保留原文档标题、列表、表格与插图结构
        let _ = app.emit(
            "folio://convert-progress",
            serde_json::json!({ "percent": 15, "message": "第 1 步：正在执行高保真 Markdown 主转换（保留原文档结构）…" }),
        );
        let x2t_res = if let Ok(x2t_bin) = plugins::verify_x2t() {
            match core_convert::x2t_pdf_to_markdown(&x2t_bin, &in_pb, &out_pb) {
                Ok(r) => Some(r),
                Err(e) => {
                    storage::log_line("WARN", "convert", &format!("x2t PDF 转 Markdown 失败，回退纯 Rust: {}", e));
                    None
                }
            }
        } else {
            None
        };
        let primary_res = match x2t_res {
            Some(r) => IpcResponse::success(r),
            None => ipc_pdf_to_markdown(PathPairReq { input: req.input.clone(), output: req.output.clone() }),
        };

        // 第 2 步：体检主转换结果；剥离合成的 ![](...) 图片链接与 ## Page N / --- 分隔符后再统计真实文字密度，避免多页扫描件漏触发 OCR
        let needs_ocr = match &primary_res.data {
            Some(r) => {
                let garbled = count_garbled_chars_in_text(&r.markdown);
                let real_chars: usize = r
                    .markdown
                    .lines()
                    .map(|l| l.trim())
                    .filter(|l| {
                        !l.is_empty()
                            && *l != "---"
                            && !l.starts_with("![")
                            && !l.starts_with("## Page ")
                            && !l.starts_with("<!-- Page ")
                    })
                    .map(|l| l.chars().filter(|c| !c.is_whitespace()).count())
                    .sum();
                let low_text = real_chars < r.total_pages.max(1) * 20;
                low_text || garbled >= 15
            }
            None => true,
        };

        if !req.use_ocr || !needs_ocr {
            let summary = primary_res
                .data
                .as_ref()
                .map(|r| {
                    if req.use_ocr {
                        format!("先转后优：主转换结构完整（{} 页，{} 字），无需 OCR 覆写", r.extracted_pages, r.char_count)
                    } else {
                        format!("提取 {} 页 Markdown（{} 字）", r.extracted_pages, r.char_count)
                    }
                })
                .unwrap_or_default();
            record_tool_run("pdf-to-md", "PDF 转 Markdown", inputs, output, started, &primary_res, summary);
            return primary_res;
        }

        storage::log_line("INFO", "pdf-to-md", "主转换检测到扫描件/文字极少或乱码，自动启用原生 ONNX OCR 导出 Markdown");
        let _ = app.emit(
            "folio://convert-progress",
            serde_json::json!({ "percent": 25, "message": "第 2 步：检测到扫描件或文字缺失，自动启用原生 ONNX OCR 重建 Markdown…" }),
        );
        let settings = storage::load_settings();
        if plugins::verify_native_ocr().is_err() {
            let app_emit = app.clone();
            if let Err(e) = plugins::install_native_ocr_with_progress(settings.use_cn_mirror, move |ev| {
                let _ = app_emit.emit("folio://plugin-progress", ev);
            }) {
                let fail: IpcResponse<core_convert::PdfToMarkdownResult> = IpcResponse::fail(e);
                record_tool_run("pdf-to-md", "PDF 转 Markdown（原生 OCR）", inputs, output, started, &fail, String::new());
                return fail;
            }
        }
        let app_prog = app.clone();
        let res = match plugins::run_native_ocr_pdf_to_markdown(&in_pb, &out_pb, &settings.pp_device, settings.use_cn_mirror, move |percent, message| {
            let _ = app_prog.emit("folio://convert-progress", serde_json::json!({ "percent": percent, "message": message }));
        }) {
            Ok(s) => match std::fs::read_to_string(&out_pb) {
                Ok(md_text) => {
                    let char_cnt = md_text.chars().count();
                    IpcResponse::success(core_convert::PdfToMarkdownResult {
                        markdown: md_text,
                        total_pages: s.page_count,
                        extracted_pages: s.page_count,
                        char_count: char_cnt,
                    })
                }
                Err(e) => IpcResponse::fail(format!("读取原生 OCR 导出的 Markdown 文件失败: {}", e)),
            },
            Err(e) => IpcResponse::fail(e),
        };
        let summary = res
            .data
            .as_ref()
            .map(|r| format!("原生 OCR 导出 {} 页为 Markdown（共 {} 字）", r.extracted_pages, r.char_count))
            .unwrap_or_default();
        record_tool_run("pdf-to-md", "PDF 转 Markdown（原生 OCR）", inputs, output, started, &res, summary);
        res
    })
    .await
}

/// PDF 转 Word 命令请求参数（支持开始前直接选择是否开启原生 OCR 深度优化）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfToDocxCmdReq {
    pub input: String,
    pub output: String,
    #[serde(default)]
    pub engine: Option<String>,
    /// 为 true 时启用深度优化：先 x2t 主转换 + 质检，仅在扫描件/乱码/缺字时触发原生 ONNX OCR；否则仅走主引擎
    #[serde(default)]
    pub use_native_ocr: bool,
    /// 推理计算设备偏好："auto"（优先 DirectML GPU）| "gpu"（强制 DirectML）| "cpu"（仅 CPU）
    #[serde(default)]
    pub pp_device: Option<String>,
}

/// PDF 转 Word 统一入口：
/// - 若用户开启深度优化，则先走 x2t 主转换 + 无损版面修整 + 质检，仅在扫描件/乱码/缺字时触发原生 ONNX OCR
/// - 若未开启，则走 ONLYOFFICE x2t 主引擎极速转换（离线时回退 Word / LibreOffice / 纯 Rust）
/// - 两条路径完成后均自动执行纯 Rust Folio 质量体检
#[tauri::command]
async fn cmd_pdf_to_docx(
    app: tauri::AppHandle,
    req: PdfToDocxCmdReq,
) -> IpcResponse<core_convert::PdfToDocxResult> {
    blocking(move || {
        let started = Instant::now();
        let inputs = vec![req.input.clone()];
        let output = req.output.clone();
        let settings = storage::load_settings();
        let in_pb = PathBuf::from(&req.input);
        let out_pb = PathBuf::from(&req.output);

        // 路径 A：先走 ONLYOFFICE x2t 高保真主转换 + 质量体检；仅当检测到扫描件/图片型/乱码/缺字时才调用原生 ONNX OCR 深度优化
        if req.use_native_ocr {
            let _ = app.emit(
                "folio://convert-progress",
                serde_json::json!({ "percent": 12, "message": "第 1 步：正在通过 ONLYOFFICE x2t 执行高保真主转换（保留原排版与真实表格）…" }),
            );
            let req_engine = req.engine.as_deref().unwrap_or("auto");
            let x2t_bin = if matches!(req_engine, "auto" | "x2t") {
                plugins::ensure_x2t(settings.use_cn_mirror).ok()
            } else {
                None
            };

            let x2t_attempt = core_convert::pdf_to_docx_with_engine(
                &in_pb,
                &out_pb,
                req_engine,
                x2t_bin.as_deref(),
            );

            let ocr_trigger_reason: Option<String> = match &x2t_attempt {
                Ok(hf) => {
                    // 对主转换结果执行无损 XML 版面修整（收窄超宽表格与大图，完整保留原生排版）
                    let opt = core_convert::optimize_docx_layout(&hf.output_path).unwrap_or_default();
                    let q = core_convert::inspect_docx_quality(&in_pb, &hf.output_path);
                    let severe_garbled = q.garbled_chars >= 20 && q.garbled_chars * 100 >= q.output_chars.max(1) * 5;
                    let low_retention = q.source_chars >= 100 && q.char_retention_pct < 65.0;
                    let needs_ocr = q.likely_scanned
                        || q.recommend_ocr
                        || severe_garbled
                        || low_retention
                        || (q.output_chars < 40 && q.page_count_pdf > 0);
                    if !needs_ocr {
                        let opt_note = if opt.fixed_tables > 0 || opt.fixed_images > 0 {
                            format!(" · 已无损收窄 {} 个超宽表格 / {} 张超宽图", opt.fixed_tables, opt.fixed_images)
                        } else {
                            String::new()
                        };
                        let _ = app.emit(
                            "folio://convert-progress",
                            serde_json::json!({ "percent": 100, "message": format!("主转换质量优秀（评分 {} 分，提取 {} 字{}），已完整保留原排版", q.score, q.output_chars, opt_note) }),
                        );
                        let para_count = q.paragraph_count;
                        let new_size = std::fs::metadata(&hf.output_path).map(|m| m.len()).unwrap_or(hf.file_size_bytes);
                        let res = IpcResponse::success(core_convert::PdfToDocxResult {
                            output_path: hf.output_path.clone(),
                            page_count: hf.page_count,
                            paragraph_count: para_count,
                            images_extracted: hf.images_extracted,
                            file_size_bytes: new_size,
                            engine_used: format!("{}（原排版完整保留{}）", hf.engine_used.display_label(), opt_note),
                            quality: Some(q),
                        });
                        let summary = format!("先转后优：主转换高保真通过（{} 页{}）", hf.page_count, opt_note);
                        record_tool_run("pdf-to-docx", "PDF 转 Word（智能排版优化）", inputs, output, started, &res, summary);
                        return res;
                    }
                    let reason = if q.likely_scanned || q.output_chars < 40 {
                        format!("检测到扫描件/图片型 PDF（主转换仅提取 {} 字）", q.output_chars)
                    } else if q.garbled_chars >= 15 {
                        format!("检测到 {} 处编码乱码", q.garbled_chars)
                    } else {
                        format!("文本保留率偏低 ({:.0}%)", q.char_retention_pct)
                    };
                    storage::log_line("INFO", "pdf-to-docx", &format!("主转换后触发原生 OCR 深度优化: {}", reason));
                    Some(reason)
                }
                Err(e) => {
                    let reason = format!("主转换引擎未能处理（{}）", e);
                    storage::log_line("WARN", "pdf-to-docx", &format!("{}，自动回退原生 OCR", reason));
                    Some(reason)
                }
            };

            let trigger_note = ocr_trigger_reason.unwrap_or_else(|| "需要 OCR 深度识别".to_string());
            let _ = app.emit(
                "folio://convert-progress",
                serde_json::json!({ "percent": 22, "message": format!("第 2 步：{}，正在调用原生 ONNX OCR 深度重建版面…", trigger_note) }),
            );

            if plugins::verify_native_ocr().is_err() {
                let app_emit = app.clone();
                if let Err(e) = plugins::install_native_ocr_with_progress(settings.use_cn_mirror, move |ev| {
                    let _ = app_emit.emit("folio://plugin-progress", ev);
                }) {
                    let fail: IpcResponse<core_convert::PdfToDocxResult> = IpcResponse::fail(e);
                    record_tool_run("pdf-to-docx", "PDF 转 Word（原生 OCR）", inputs, output, started, &fail, String::new());
                    return fail;
                }
            }
            let device_mode = req
                .pp_device
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(settings.pp_device.as_str());
            let res = match {
                let app_prog = app.clone();
                plugins::run_native_ocr_pdf_to_docx(&in_pb, &out_pb, device_mode, settings.use_cn_mirror, move |percent, message| {
                    let _ = app_prog.emit("folio://convert-progress", serde_json::json!({ "percent": percent, "message": message }));
                })
            } {
                Ok((actual_dev, fallback_reason)) => {
                    let actual_tag = if actual_dev == "directml" {
                        "DirectML GPU 加速"
                    } else if fallback_reason.is_some() {
                        "多核 CPU（DirectML 回退）"
                    } else {
                        "多核 CPU 原生推理"
                    };
                    let quality = core_convert::inspect_docx_quality(&in_pb, &out_pb);
                    let size = std::fs::metadata(&out_pb).map(|m| m.len()).unwrap_or(0);
                    IpcResponse::success(core_convert::PdfToDocxResult {
                        output_path: out_pb,
                        page_count: quality.page_count_pdf,
                        paragraph_count: quality.paragraph_count,
                        images_extracted: quality.image_count,
                        file_size_bytes: size,
                        engine_used: format!("原生 ONNX PP-OCRv4 深度重建（{} · {}）", actual_tag, trigger_note),
                        quality: Some(quality),
                    })
                }
                Err(e) => IpcResponse::fail(e),
            };
            let summary = res
                .data
                .as_ref()
                .map(|r| format!("转换 {} 页为 Word（{}）", r.page_count, r.engine_used))
                .unwrap_or_default();
            record_tool_run("pdf-to-docx", "PDF 转 Word（原生 OCR）", inputs, output, started, &res, summary);
            return res;
        }

        // 路径 B：默认走 ONLYOFFICE x2t 主转换引擎 + Folio 质量体检
        let req_engine = req.engine.as_deref().unwrap_or("auto");
        let x2t_bin = if matches!(req_engine, "auto" | "x2t") {
            plugins::ensure_x2t(settings.use_cn_mirror).ok()
        } else {
            None
        };
        let res = match core_convert::pdf_to_docx_with_engine(
            &in_pb,
            &out_pb,
            req_engine,
            x2t_bin.as_deref(),
        ) {
            Ok(hf) => {
                let _ = core_convert::optimize_docx_layout(&hf.output_path);
                let quality = core_convert::inspect_docx_quality(&in_pb, &hf.output_path);
                let para_count = quality.paragraph_count;
                let final_size = std::fs::metadata(&hf.output_path)
                    .map(|m| m.len())
                    .unwrap_or(hf.file_size_bytes);
                IpcResponse::success(core_convert::PdfToDocxResult {
                    output_path: hf.output_path,
                    page_count: hf.page_count,
                    paragraph_count: para_count,
                    images_extracted: hf.images_extracted,
                    file_size_bytes: final_size,
                    engine_used: hf.engine_used.display_label().to_string(),
                    quality: Some(quality),
                })
            }
            Err(e) => IpcResponse::fail(e),
        };
        let summary = res
            .data
            .as_ref()
            .map(|r| format!("转换 {} 页为 Word（{}）", r.page_count, r.engine_used))
            .unwrap_or_default();
        record_tool_run("pdf-to-docx", "PDF 转 Word", inputs, output, started, &res, summary);
        res
    })
    .await
}

/// IPC 接口：将国标 OFD 电子发票/公文转换为标准 PDF 文档。
#[tauri::command]
async fn cmd_ofd_to_pdf(req: PathPairReq) -> IpcResponse<core_convert::OfdToPdfResult> {
    blocking(move || {
        let started = Instant::now();
        let inputs = vec![req.input.clone()];
        let output = req.output.clone();
        // Prefer ONLYOFFICE x2t native OFDFile.dll when installed; fallback to pure Rust
        let x2t_res = if let Ok(x2t_bin) = plugins::verify_x2t() {
            match core_convert::x2t_ofd_to_pdf(&x2t_bin, &PathBuf::from(&req.input), &PathBuf::from(&req.output)) {
                Ok(r) => Some(r),
                Err(e) => {
                    storage::log_line("WARN", "convert", &format!("x2t OFD 转 PDF 失败，回退纯 Rust: {}", e));
                    None
                }
            }
        } else {
            None
        };
        let res = match x2t_res {
            Some(r) => IpcResponse::success(r),
            None => ipc_ofd_to_pdf(req),
        };
        let summary = res
            .data
            .as_ref()
            .map(|r| format!("转换 {} 页 PDF", r.page_count))
            .unwrap_or_default();
        record_tool_run("ofd-to-pdf", "OFD 转 PDF", inputs, output, started, &res, summary);
        res
    })
    .await
}

/// IPC 接口：预检批量重命名规则并检测重名或磁盘冲突。
#[tauri::command]
async fn cmd_preview_batch_rename(req: BatchRenameReq) -> IpcResponse<core_batch::BatchRenamePreview> {
    blocking(move || {
        let started = Instant::now();
        let inputs = req.files.clone();
        let res = ipc_preview_batch_rename(req);
        let summary = format!("预检 {} 项重命名", res.data.as_ref().map(|p| p.items.len()).unwrap_or(0));
        record_tool_run("batch-rename", "批量重命名预检", inputs, String::new(), started, &res, summary);
        res
    })
    .await
}

/// IPC 接口：按确认后的重命名计划安全执行文件批量改名。
#[tauri::command]
async fn cmd_execute_batch_rename(req: BatchRenameReq) -> IpcResponse<core_batch::BatchRenameReport> {
    blocking(move || {
        let started = Instant::now();
        let inputs = req.files.clone();
        let out_dir = inputs.first().cloned().unwrap_or_default();
        let res = ipc_execute_batch_rename(req);
        let summary = res
            .data
            .as_ref()
            .map(|r| format!("成功重命名 {} 个文件", r.renamed_count))
            .unwrap_or_default();
        record_tool_run("batch-rename", "批量重命名执行", inputs, out_dir, started, &res, summary);
        res
    })
    .await
}

/// 初始化 Tauri 应用实例、系统托盘、窗口拦截事件并注册全部 IPC 命令。
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    storage::log_line("INFO", "app", &format!("Folio v{} 启动", APP_VERSION));
    tauri::Builder::default()
        .setup(|app| {
            let show_i = MenuItem::with_id(app, "show", "显示 Folio 主窗口", true, None::<&str>)?;
            let quit_i = MenuItem::with_id(app, "quit", "退出 Folio", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_i, &quit_i])?;

            let mut tray_builder = TrayIconBuilder::new()
                .menu(&menu)
                .tooltip("Folio 轻笺 · 本地离线文档工具")
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => {
                        if let Some(win) = app.get_webview_window("main") {
                            let _ = win.show();
                            let _ = win.unminimize();
                            let _ = win.set_focus();
                        }
                    }
                    "quit" => {
                        storage::log_line("INFO", "tray", "用户从托盘退出 Folio");
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        if let Some(win) = tray.app_handle().get_webview_window("main") {
                            let _ = win.show();
                            let _ = win.unminimize();
                            let _ = win.set_focus();
                        }
                    }
                });

            if let Some(icon) = app.default_window_icon() {
                tray_builder = tray_builder.icon(icon.clone());
            }
            let _ = tray_builder.build(app)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let settings = storage::load_settings();
                match settings.close_action.as_str() {
                    "tray" => {
                        api.prevent_close();
                        let _ = window.hide();
                        storage::log_line("INFO", "window", "关闭按钮触发最小化至托盘");
                    }
                    "exit" => {
                        storage::log_line("INFO", "window", "关闭按钮触发直接退出");
                    }
                    _ => {
                        api.prevent_close();
                        let _ = window.emit("folio://close-requested", ());
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            cmd_get_app_info,
            cmd_get_settings,
            cmd_save_settings,
            cmd_get_history,
            cmd_clear_history,
            cmd_get_recent_logs,
            cmd_open_path,
            cmd_perform_close,
            cmd_pick_files,
            cmd_pick_folder,
            cmd_save_file,
            cmd_check_for_updates,
            cmd_pull_update,
            detect_engines,
            cmd_get_system_usage,
            cmd_get_hardware_profile,
            cmd_plugin_status,
            cmd_verify_plugin,
            cmd_install_plugin,
            cmd_delete_plugin,
            cmd_pdf_to_images,
            cmd_merge_pdfs,
            cmd_split_pdf_ranges,
            cmd_add_watermark,
            cmd_compress_pdf,
            cmd_replace_docx,
            cmd_clean_docx,
            cmd_slim_docx,
            cmd_repair_docx,
            cmd_pdf_to_markdown,
            cmd_ocr_images,
            cmd_pdf_to_searchable_pdf,
            cmd_pdf_to_docx,
            cmd_ofd_to_pdf,
            cmd_preview_batch_rename,
            cmd_execute_batch_rename
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
