import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";

export interface IpcResponse<T> {
  ok: boolean;
  data: T | null;
  error: string | null;
}

export interface EngineInfo {
  engine: string;
  available: boolean;
  detail: string;
}

export interface AppInfo {
  version: string;
  os: string;
  arch: string;
  repo: string;
  data_dir: string;
  logs_dir: string;
  default_logs_dir: string;
  default_plugin_dir: string;
}

export interface AppSettings {
  theme: "system" | "light" | "dark";
  close_action: "ask" | "tray" | "exit";
  gitee_repo: string;
  use_cn_mirror: boolean;
  auto_check_updates: boolean;
  enable_splash: boolean;
  plugin_dir: string;
  log_dir: string;
  onboarding_completed: boolean;
  pp_device: "auto" | "gpu" | "cpu";
}

export interface ConversionRecord {
  id: string;
  timestamp: string;
  tool: string;
  tool_label: string;
  inputs: string[];
  output: string;
  success: boolean;
  duration_ms: number;
  summary: string;
  error: string | null;
}

export interface UpdateCheckResult {
  current_version: string;
  latest_version: string;
  has_update: boolean;
  release_name: string;
  release_notes: string;
  release_url: string;
  published_at: string;
  asset_name: string | null;
  asset_download_url: string | null;
  asset_size_bytes: number | null;
  source_used: string;
}

export interface PullUpdateResult {
  saved_path: string;
  bytes_written: number;
  launched: boolean;
  silent_inplace: boolean;
}

export interface PluginStatus {
  id: string;
  name: string;
  installed: boolean;
  valid: boolean;
  path: string;
  size_bytes: number;
  approx_size_mb: number;
  downloading?: boolean;
  progress_percent?: number;
  progress_phase?: string;
  detail?: string;
}

const DEFAULT_SETTINGS: AppSettings = {
  theme: "system",
  close_action: "ask",
  gitee_repo: "",
  use_cn_mirror: true,
  auto_check_updates: true,
  enable_splash: true,
  plugin_dir: "",
  log_dir: "",
  onboarding_completed: false,
  pp_device: "auto",
};

/** 执行 `isTauriRuntime` 内部处理逻辑（所属模块：`tauriBridge`）。 */
export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/** 获取应用版本号、默认插件目录与默认日志目录等基础信息。 */
export async function getAppInfo(): Promise<AppInfo> {
  if (!isTauriRuntime()) {
    return {
      version: "0.8.6",
      os: "browser-preview",
      arch: "x86_64",
      repo: "chaoGoogle/folio",
      data_dir: "%LOCALAPPDATA%\\Folio",
      logs_dir: "<安装目录>\\logs",
      default_logs_dir: "<安装目录>\\logs",
      default_plugin_dir: "%LOCALAPPDATA%\\Folio\\plugins",
    };
  }
  const res = await invoke<IpcResponse<AppInfo>>("cmd_get_app_info");
  return (
    res.data ?? {
      version: "0.8.6",
      os: "unknown",
      arch: "unknown",
      repo: "chaoGoogle/folio",
      data_dir: "",
      logs_dir: "",
      default_logs_dir: "<安装目录>\\logs",
      default_plugin_dir: "%LOCALAPPDATA%\\Folio\\plugins",
    }
  );
}

/** 读取持久化保存的应用设置。 */
export async function getSettings(): Promise<AppSettings> {
  if (!isTauriRuntime()) {
    try {
      const raw = localStorage.getItem("folio_settings");
      if (raw) return { ...DEFAULT_SETTINGS, ...JSON.parse(raw) };
    } catch {
      // ignore
    }
    return { ...DEFAULT_SETTINGS };
  }
  const res = await invoke<IpcResponse<AppSettings>>("cmd_get_settings");
  return res.data ?? { ...DEFAULT_SETTINGS };
}

/** 将最新应用设置持久化写入本地配置文件。 */
export async function saveSettings(settings: AppSettings): Promise<IpcResponse<AppSettings>> {
  if (!isTauriRuntime()) {
    try {
      localStorage.setItem("folio_settings", JSON.stringify(settings));
    } catch {
      // ignore
    }
    return { ok: true, data: settings, error: null };
  }
  try {
    return await invoke<IpcResponse<AppSettings>>("cmd_save_settings", { settings });
  } catch (err) {
    return { ok: false, data: settings, error: err instanceof Error ? err.message : String(err) };
  }
}

/** 读取本地转换历史记录列表。 */
export async function getHistory(): Promise<ConversionRecord[]> {
  if (!isTauriRuntime()) return [];
  try {
    const res = await invoke<IpcResponse<ConversionRecord[]>>("cmd_get_history");
    return res.data ?? [];
  } catch {
    return [];
  }
}

/** 清空本地转换历史记录。 */
export async function clearHistory(): Promise<IpcResponse<boolean>> {
  if (!isTauriRuntime()) return { ok: true, data: true, error: null };
  try {
    return await invoke<IpcResponse<boolean>>("cmd_clear_history");
  } catch (err) {
    return { ok: false, data: false, error: err instanceof Error ? err.message : String(err) };
  }
}

/** 读取最近若干行本地运行日志内容。 */
export async function getRecentLogs(maxLines = 120): Promise<string> {
  if (!isTauriRuntime()) return "[浏览器预览模式] 运行日志默认保存在当前程序安装目录的 logs 文件夹内，可在上方自定义路径";
  const res = await invoke<IpcResponse<string>>("cmd_get_recent_logs", { maxLines });
  return res.data ?? "暂无日志";
}

/** 请求系统安全打开指定本地文件或文件夹。 */
export async function openPath(path: string): Promise<IpcResponse<boolean>> {
  if (!isTauriRuntime()) return { ok: true, data: true, error: null };
  return invoke<IpcResponse<boolean>>("cmd_open_path", { path });
}

/** 执行窗口关闭动作（最小化到系统托盘或直接退出）并可记住偏好。 */
export async function performClose(action: "tray" | "exit", remember: boolean): Promise<void> {
  if (!isTauriRuntime()) return;
  await invoke("cmd_perform_close", { action, remember });
}

/** 执行 `subscribeCloseRequested` 内部处理逻辑（所属模块：`tauriBridge`）。 */
export async function subscribeCloseRequested(onCloseRequested: () => void): Promise<void> {
  if (!isTauriRuntime()) return;
  try {
    await listen("folio://close-requested", () => onCloseRequested());
  } catch {
    // ignore
  }
}

/** 调用系统原生文件选择器选取一个或多个本地文件。 */
export async function pickFiles(
  title: string,
  extensions: string[],
  multiple = false
): Promise<string[]> {
  if (!isTauriRuntime()) {
    const ext = extensions[0] || "pdf";
    return multiple
      ? [`D:\\文档\\示例_01.${ext}`, `D:\\文档\\示例_02.${ext}`]
      : [`D:\\文档\\示例文档.${ext}`];
  }
  const res = await invoke<IpcResponse<string[]>>("cmd_pick_files", {
    req: { title, extensions, multiple },
  });
  return res.data ?? [];
}

/** 调用系统原生目录选择器选取本地文件夹。 */
export async function pickFolder(title: string): Promise<string | null> {
  if (!isTauriRuntime()) {
    return "D:\\文档\\输出目录";
  }
  const res = await invoke<IpcResponse<string | null>>("cmd_pick_folder", { title });
  return res.data ?? null;
}

/** 执行 `pickSaveFile` 内部处理逻辑（所属模块：`tauriBridge`）。 */
export async function pickSaveFile(
  title: string,
  defaultName: string,
  extensions: string[]
): Promise<string | null> {
  if (!isTauriRuntime()) {
    return `D:\\文档\\${defaultName}`;
  }
  const res = await invoke<IpcResponse<string | null>>("cmd_save_file", {
    req: { title, default_name: defaultName, extensions },
  });
  return res.data ?? null;
}

/** 执行 `subscribeNativeDragDrop` 内部处理逻辑（所属模块：`tauriBridge`）。 */
export async function subscribeNativeDragDrop(
  onDrop: (paths: string[]) => void,
  onHoverChange?: (hovering: boolean) => void
): Promise<void> {
  if (!isTauriRuntime()) return;
  try {
    const webview = getCurrentWebview();
    await webview.onDragDropEvent((event) => {
      if (event.payload.type === "over" || event.payload.type === "enter") {
        onHoverChange?.(true);
      } else if (event.payload.type === "leave") {
        onHoverChange?.(false);
      } else if (event.payload.type === "drop") {
        onHoverChange?.(false);
        if (event.payload.paths && event.payload.paths.length > 0) {
          onDrop(event.payload.paths);
        }
      }
    });
  } catch {
    // Fallback gracefully if webview drag-drop listener is unavailable
  }
}

/** 探测本机安装的 Word COM、WPS COM 与 LibreOffice 转换引擎。 */
export async function detectEngines(force = false): Promise<EngineInfo[]> {
  if (!isTauriRuntime()) {
    return [
      { engine: "WordCom", available: false, detail: "可选增强通道（未安装时自动使用内置引擎）" },
      { engine: "WpsCom", available: false, detail: "可选增强通道（未安装时自动使用内置引擎）" },
      { engine: "LibreOffice", available: false, detail: "免费开源可选排版引擎（未安装不影响本地核心功能）" },
    ];
  }
  const res = await invoke<IpcResponse<EngineInfo[]>>("detect_engines", { force });
  return res.data ?? [];
}

/** 获取所有按需扩展插件的安装、校验与下载进度状态。 */
export async function getPluginStatus(): Promise<PluginStatus[]> {
  if (!isTauriRuntime()) {
    return [
      {
        id: "x2t",
        name: "ONLYOFFICE x2t 全能转换引擎（PDF 转 Word / OFD 转 PDF / PDF 转图片）",
        installed: false,
        valid: false,
        path: "%LOCALAPPDATA%\\Folio\\plugins\\x2t\\x2t.exe",
        size_bytes: 0,
        approx_size_mb: 47.5,
      },
      {
        id: "native-ocr",
        name: "原生 ONNX 深度 OCR 引擎（DirectML 全显卡加速 · 离线 PP-OCRv4 · 零 Python）",
        installed: false,
        valid: false,
        path: "%LOCALAPPDATA%\\Folio\\plugins\\native-ocr\\onnxruntime.dll",
        size_bytes: 0,
        approx_size_mb: 78.0,
      },
    ];
  }
  try {
    const res = await invoke<IpcResponse<PluginStatus[]>>("cmd_plugin_status");
    return res.data ?? [];
  } catch {
    return [];
  }
}

/** 校验指定按需插件的核心文件与模型权重完整性。 */
export async function verifyPlugin(id: string): Promise<IpcResponse<PluginStatus>> {
  if (!isTauriRuntime()) {
    const isOcr = id === "native-ocr";
    return {
      ok: true,
      data: {
        id,
        name: isOcr
          ? "原生 ONNX 深度 OCR 引擎（DirectML 全显卡加速 · 离线 PP-OCRv4 · 零 Python）"
          : "ONLYOFFICE x2t 主转换引擎（PDF 转 Word / OFD / 图片 / Markdown）",
        installed: false,
        valid: false,
        path: isOcr
          ? "%LOCALAPPDATA%\\Folio\\plugins\\native-ocr\\onnxruntime.dll"
          : "%LOCALAPPDATA%\\Folio\\plugins\\x2t\\x2t.exe",
        size_bytes: 0,
        approx_size_mb: isOcr ? 78.0 : 47.5,
      },
      error: null,
    };
  }
  try {
    return await invoke<IpcResponse<PluginStatus>>("cmd_verify_plugin", { id });
  } catch (err) {
    return { ok: false, data: null, error: err instanceof Error ? err.message : String(err) };
  }
}

/** 按需下载、解压并校验指定扩展插件。 */
export async function installPlugin(id: string): Promise<IpcResponse<PluginStatus>> {
  if (!isTauriRuntime()) {
    return { ok: false, data: null, error: "请在桌面客户端中安装插件。" };
  }
  return invoke<IpcResponse<PluginStatus>>("cmd_install_plugin", { id });
}

/** 卸载并清理指定按需扩展插件释放磁盘空间。 */
export async function deletePlugin(id: string): Promise<IpcResponse<PluginStatus>> {
  if (!isTauriRuntime()) {
    return { ok: false, data: null, error: "请在桌面客户端中删除插件。" };
  }
  return invoke<IpcResponse<PluginStatus>>("cmd_delete_plugin", { id });
}

/** 请求后端检查最新版本信息与可用下载源。 */
export async function checkForUpdates(): Promise<IpcResponse<UpdateCheckResult>> {
  if (!isTauriRuntime()) {
    return {
      ok: true,
      data: {
        current_version: "0.8.6",
        latest_version: "0.8.6",
        has_update: false,
        release_name: "Folio v0.8.6",
        release_notes: "浏览器预览模式：桌面客户端运行时会拉取静态 latest.json 更新清单。",
        release_url: "https://github.com/chaoGoogle/folio/releases",
        published_at: new Date().toISOString(),
        asset_name: null,
        asset_download_url: null,
        asset_size_bytes: null,
        source_used: "本地预览",
      },
      error: null,
    };
  }
  try {
    return await invoke<IpcResponse<UpdateCheckResult>>("cmd_check_for_updates");
  } catch (err) {
    return { ok: false, data: null, error: err instanceof Error ? err.message : String(err) };
  }
}

/** 请求后端下载更新包并启动静默安装或原地热替换。 */
export async function pullUpdate(
  download_url: string,
  file_name: string,
  launch_after_download = true
): Promise<IpcResponse<PullUpdateResult>> {
  if (!isTauriRuntime()) {
    return {
      ok: false,
      data: null,
      error: "请在桌面客户端中使用一键拉取并安装更新。",
    };
  }
  try {
    return await invoke<IpcResponse<PullUpdateResult>>("cmd_pull_update", {
      req: { download_url, file_name, launch_after_download },
    });
  } catch (err) {
    return { ok: false, data: null, error: err instanceof Error ? err.message : String(err) };
  }
}

/** 统一调用后端 Tauri IPC 命令并处理非桌面环境的降级返回。 */
export async function callIpc<T>(
  cmd: string,
  req: Record<string, unknown>
): Promise<IpcResponse<T>> {
  if (!isTauriRuntime()) {
    return {
      ok: true,
      data: ({ preview: true, command: cmd, request: req } as unknown) as T,
      error: null,
    };
  }
  return invoke<IpcResponse<T>>(cmd, { req });
}

export interface PluginProgressEvent {
  id: string;
  phase: "connecting" | "downloading" | "extracting" | "done";
  percent: number;
  downloaded_bytes: number;
  total_bytes: number;
}

/** 订阅后端推送的插件下载与解压实时进度事件。 */
export async function subscribePluginProgress(
  onProgress: (ev: PluginProgressEvent) => void
): Promise<() => void> {
  if (!isTauriRuntime()) return () => {};
  const unlisten = await listen<PluginProgressEvent>("folio://plugin-progress", (e) => {
    if (e.payload) onProgress(e.payload);
  });
  return unlisten;
}

export interface HardwareProfile {
  cpu_cores: number;
  total_ram_gb: number;
  has_nvidia_gpu: boolean;
  gpu_name: string;
  nvidia_cuda_version?: string;
  native_ocr_ready?: boolean;
  recommended_tier: string;
  reason: string;
}

/** 获取本机 CPU 核数、物理内存与 DirectML GPU 硬件画像。 */
export async function getHardwareProfile(): Promise<HardwareProfile> {
  if (!isTauriRuntime()) {
    return {
      cpu_cores: 8,
      total_ram_gb: 16.0,
      has_nvidia_gpu: true,
      gpu_name: "DirectML GPU（演示）",
      nvidia_cuda_version: "",
      native_ocr_ready: true,
      recommended_tier: "auto",
      reason: "检测到 8 核 CPU / 16.0 GB 内存 · 支持 Windows DirectML GPU 加速与多核 CPU 自动回退",
    };
  }
  const res = await invoke<IpcResponse<HardwareProfile>>("cmd_get_hardware_profile");
  return res.data ?? {
    cpu_cores: 4,
    total_ram_gb: 8.0,
    has_nvidia_gpu: false,
    gpu_name: "",
    nvidia_cuda_version: "",
    native_ocr_ready: false,
    recommended_tier: "auto",
    reason: "自动启用 DirectML GPU / 多核 CPU 原生推理",
  };
}

export interface SystemUsage {
  cpu_percent: number;
  ram_used_gb: number;
  ram_total_gb: number;
  gpu_percent: number | null;
  gpu_vram_used_mb: number | null;
  gpu_vram_total_mb: number | null;
  gpu_name: string;
  native_ocr_ready: boolean;
}

/** 实时采样本机 CPU、内存与 NVIDIA GPU 算力及显存占用。 */
export async function getSystemUsage(): Promise<SystemUsage> {
  if (!isTauriRuntime()) {
    return {
      cpu_percent: 42.5,
      ram_used_gb: 8.4,
      ram_total_gb: 16.0,
      gpu_percent: 0,
      gpu_vram_used_mb: 512,
      gpu_vram_total_mb: 8192,
      gpu_name: "NVIDIA GeForce RTX（演示）",
      native_ocr_ready: false,
    };
  }
  const res = await invoke<IpcResponse<SystemUsage>>("cmd_get_system_usage");
  return res.data ?? {
    cpu_percent: 0,
    ram_used_gb: 0,
    ram_total_gb: 8,
    gpu_percent: null,
    gpu_vram_used_mb: null,
    gpu_vram_total_mb: null,
    gpu_name: "",
    native_ocr_ready: false,
  };
}

/** 订阅后端推送的原生 OCR 深度转换实时进度事件。 */
export async function subscribeConvertProgress(
  onProgress: (ev: { percent: number; message: string }) => void
): Promise<() => void> {
  if (!isTauriRuntime()) return () => {};
  const unlisten = await listen<{ percent: number; message: string }>("folio://convert-progress", (e) => {
    if (e.payload) onProgress(e.payload);
  });
  return unlisten;
}
