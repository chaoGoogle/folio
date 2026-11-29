mod plugins;

use core_ipc::*;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::copy;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const GITHUB_REPO: &str = "chaoGoogle/folio";

static ENGINE_CACHE: Mutex<Option<Vec<core_convert::EngineInfo>>> = Mutex::new(None);

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> IpcResponse<T> + Send + 'static,
) -> IpcResponse<T> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .unwrap_or_else(|e| IpcResponse::fail(format!("后台任务异常: {}", e)))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppInfo {
    pub version: String,
    pub os: String,
    pub arch: String,
    pub repo: String,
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
}

fn parse_semver(v: &str) -> (u64, u64, u64) {
    let clean = v.trim().trim_start_matches('v').trim_start_matches('V');
    let main = clean.split('-').next().unwrap_or(clean);
    let mut parts = main.split('.').map(|s| s.parse::<u64>().unwrap_or(0));
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

fn pick_platform_asset(assets: &[LatestManifestAsset]) -> Option<(&str, &str, u64)> {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;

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
            if asset.name.ends_with(ext) && !asset.url.is_empty() {
                let lower = asset.name.to_lowercase();
                if arch_hints.is_empty() || arch_hints.iter().any(|h| lower.contains(h)) {
                    return Some((&asset.name, &asset.url, asset.size));
                }
            }
        }
    }

    for ext in preferred_exts {
        for asset in assets {
            if asset.name.ends_with(ext) && !asset.url.is_empty() {
                return Some((&asset.name, &asset.url, asset.size));
            }
        }
    }
    None
}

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

fn open_file_with_os(path: &PathBuf) -> bool {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", &path.to_string_lossy()])
            .spawn()
            .is_ok()
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(path).spawn().is_ok()
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(path)
            .spawn()
            .is_ok()
    }
}

#[tauri::command]
fn cmd_get_app_info() -> IpcResponse<AppInfo> {
    IpcResponse::success(AppInfo {
        version: APP_VERSION.to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        repo: GITHUB_REPO.to_string(),
    })
}

#[tauri::command]
async fn cmd_pick_files(req: PickFilesReq) -> IpcResponse<Vec<String>> {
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
}

#[tauri::command]
async fn cmd_pick_folder(title: String) -> IpcResponse<Option<String>> {
    let picked = rfd::FileDialog::new()
        .set_title(&title)
        .pick_folder()
        .map(|p| p.to_string_lossy().to_string());
    IpcResponse::success(picked)
}

#[tauri::command]
async fn cmd_save_file(req: SaveFileReq) -> IpcResponse<Option<String>> {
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
}

#[tauri::command]
async fn cmd_check_for_updates() -> IpcResponse<UpdateCheckResult> {
    blocking(|| {
        let manifest_url = format!(
            "https://github.com/{}/releases/latest/download/latest.json",
            GITHUB_REPO
        );
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(8)))
            .build()
            .into();
        let resp = agent
            .get(&manifest_url)
            .header("User-Agent", &format!("Folio/{}", APP_VERSION))
            .call();

        let manifest: LatestManifest = match resp {
            Ok(mut r) => match r.body_mut().read_json() {
                Ok(v) => v,
                Err(e) => return IpcResponse::fail(format!("解析更新清单失败: {}", e)),
            },
            Err(ureq::Error::StatusCode(404)) => {
                return IpcResponse::success(UpdateCheckResult {
                    current_version: APP_VERSION.to_string(),
                    latest_version: APP_VERSION.to_string(),
                    has_update: false,
                    release_name: format!("v{}（当前已是最新）", APP_VERSION),
                    release_notes: "远端尚未发布更高版本的更新清单。".to_string(),
                    release_url: format!("https://github.com/{}/releases", GITHUB_REPO),
                    published_at: String::new(),
                    asset_name: None,
                    asset_download_url: None,
                    asset_size_bytes: None,
                });
            }
            Err(e) => {
                return IpcResponse::fail(format!(
                    "无法获取更新清单（离线不影响本地功能）: {}",
                    e
                ));
            }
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
        })
    })
    .await
}

#[tauri::command]
async fn cmd_pull_update(req: PullUpdateReq) -> IpcResponse<PullUpdateResult> {
    blocking(move || {
        if !req.download_url.starts_with("https://github.com/")
            && !req.download_url.starts_with("https://objects.githubusercontent.com/")
        {
            return IpcResponse::fail("仅允许从 GitHub 官方 Release 域名拉取安装包更新");
        }

        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(120)))
            .build()
            .into();
        let resp = match agent
            .get(&req.download_url)
            .header("User-Agent", &format!("Folio/{}", APP_VERSION))
            .call()
        {
            Ok(r) => r,
            Err(e) => return IpcResponse::fail(format!("拉取更新包失败: {}", e)),
        };

        let update_dir = std::env::temp_dir().join("folio-updates");
        if let Err(e) = std::fs::create_dir_all(&update_dir) {
            return IpcResponse::fail(format!("创建更新缓存目录失败: {}", e));
        }

        let safe_name = sanitize_filename(&req.file_name);
        let target_path = update_dir.join(safe_name);
        let mut out = match File::create(&target_path) {
            Ok(f) => f,
            Err(e) => return IpcResponse::fail(format!("写入更新包失败: {}", e)),
        };

        let mut reader = resp.into_body().into_reader();
        let bytes_written = match copy(&mut reader, &mut out) {
            Ok(n) => n,
            Err(e) => return IpcResponse::fail(format!("下载更新包中断: {}", e)),
        };

        let launched = if req.launch_after_download {
            open_file_with_os(&target_path)
        } else {
            false
        };

        IpcResponse::success(PullUpdateResult {
            saved_path: target_path.to_string_lossy().to_string(),
            bytes_written,
            launched,
        })
    })
    .await
}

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

#[tauri::command]
async fn cmd_plugin_status() -> IpcResponse<Vec<plugins::PluginStatus>> {
    blocking(|| IpcResponse::success(plugins::plugin_statuses())).await
}

#[tauri::command]
async fn cmd_install_plugin(id: String) -> IpcResponse<plugins::PluginStatus> {
    blocking(move || {
        if id != "pdfium" {
            return IpcResponse::fail(format!("未知插件 ID: {}", id));
        }
        match plugins::install_pdfium() {
            Ok(p) => IpcResponse::success(plugins::PluginStatus {
                id: "pdfium".to_string(),
                name: "Pdfium 高清渲染插件".to_string(),
                installed: true,
                path: p.to_string_lossy().to_string(),
                approx_size_mb: 4.0,
            }),
            Err(e) => IpcResponse::fail(e),
        }
    })
    .await
}

#[tauri::command]
async fn cmd_pdf_to_images(mut req: PdfToImagesReq) -> IpcResponse<Vec<String>> {
    blocking(move || {
        let pdfium_lib = match plugins::ensure_pdfium() {
            Ok(p) => p,
            Err(e) => return IpcResponse::fail(e),
        };
        req.pdfium_lib_path = Some(pdfium_lib.to_string_lossy().to_string());
        ipc_pdf_to_images(req)
    })
    .await
}

#[tauri::command]
async fn cmd_merge_pdfs(req: PdfMergeReq) -> IpcResponse<usize> {
    blocking(move || ipc_merge_pdfs(req)).await
}

#[tauri::command]
async fn cmd_split_pdf_ranges(req: PdfSplitRangesReq) -> IpcResponse<Vec<String>> {
    blocking(move || ipc_split_pdf_ranges(req)).await
}

#[tauri::command]
async fn cmd_edit_pdf_pages(req: PdfEditReq) -> IpcResponse<usize> {
    blocking(move || ipc_edit_pdf_pages(req)).await
}

#[tauri::command]
async fn cmd_add_watermark(req: PdfWatermarkReq) -> IpcResponse<usize> {
    blocking(move || ipc_add_watermark(req)).await
}

#[tauri::command]
async fn cmd_remove_watermark(req: PathPairReq) -> IpcResponse<usize> {
    blocking(move || ipc_remove_watermark(req)).await
}

#[tauri::command]
async fn cmd_compress_pdf(req: PathPairReq) -> IpcResponse<CompressPdfData> {
    blocking(move || ipc_compress_pdf(req)).await
}

#[tauri::command]
async fn cmd_replace_docx(req: DocxReplaceReq) -> IpcResponse<core_docx::ReplaceReport> {
    blocking(move || ipc_replace_docx(req)).await
}

#[tauri::command]
async fn cmd_clean_docx(req: PathPairReq) -> IpcResponse<core_docx::CleanMetadataReport> {
    blocking(move || ipc_clean_docx(req)).await
}

#[tauri::command]
async fn cmd_slim_docx(req: PathPairReq) -> IpcResponse<core_docx::SlimReport> {
    blocking(move || ipc_slim_docx(req)).await
}

#[tauri::command]
async fn cmd_diff_docx(req: DocxDiffReq) -> IpcResponse<core_docx::DocxDiffReport> {
    blocking(move || ipc_diff_docx(req)).await
}

#[tauri::command]
async fn cmd_repair_docx(req: PathPairReq) -> IpcResponse<core_docx::RepairReport> {
    blocking(move || ipc_repair_docx(req)).await
}

#[tauri::command]
async fn cmd_pdf_to_markdown(req: PathPairReq) -> IpcResponse<core_convert::PdfToMarkdownResult> {
    blocking(move || ipc_pdf_to_markdown(req)).await
}

#[tauri::command]
async fn cmd_pdf_to_docx(req: PathPairReq) -> IpcResponse<core_convert::PdfToDocxResult> {
    blocking(move || ipc_pdf_to_docx(req)).await
}

#[tauri::command]
async fn cmd_ofd_to_pdf(req: PathPairReq) -> IpcResponse<core_convert::OfdToPdfResult> {
    blocking(move || ipc_ofd_to_pdf(req)).await
}

#[tauri::command]
async fn cmd_preview_batch_rename(req: BatchRenameReq) -> IpcResponse<core_batch::BatchRenamePreview> {
    blocking(move || ipc_preview_batch_rename(req)).await
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            cmd_get_app_info,
            cmd_pick_files,
            cmd_pick_folder,
            cmd_save_file,
            cmd_check_for_updates,
            cmd_pull_update,
            detect_engines,
            cmd_plugin_status,
            cmd_install_plugin,
            cmd_pdf_to_images,
            cmd_merge_pdfs,
            cmd_split_pdf_ranges,
            cmd_edit_pdf_pages,
            cmd_add_watermark,
            cmd_remove_watermark,
            cmd_compress_pdf,
            cmd_replace_docx,
            cmd_clean_docx,
            cmd_slim_docx,
            cmd_diff_docx,
            cmd_repair_docx,
            cmd_pdf_to_markdown,
            cmd_pdf_to_docx,
            cmd_ofd_to_pdf,
            cmd_preview_batch_rename
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
