import { invoke } from "@tauri-apps/api/core";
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
}

export interface PullUpdateResult {
  saved_path: string;
  bytes_written: number;
  launched: boolean;
}

export interface PluginStatus {
  id: string;
  name: string;
  installed: boolean;
  path: string;
  approx_size_mb: number;
}

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export async function getAppInfo(): Promise<AppInfo> {
  if (!isTauriRuntime()) {
    return {
      version: "0.4.0",
      os: "browser-preview",
      arch: "x86_64",
      repo: "chaoGoogle/local-doc-toolkit",
    };
  }
  const res = await invoke<IpcResponse<AppInfo>>("cmd_get_app_info");
  return (
    res.data ?? {
      version: "0.4.0",
      os: "unknown",
      arch: "unknown",
      repo: "chaoGoogle/local-doc-toolkit",
    }
  );
}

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

export async function pickFolder(title: string): Promise<string | null> {
  if (!isTauriRuntime()) {
    return "D:\\文档\\输出目录";
  }
  const res = await invoke<IpcResponse<string | null>>("cmd_pick_folder", { title });
  return res.data ?? null;
}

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

export async function getPluginStatus(): Promise<PluginStatus[]> {
  if (!isTauriRuntime()) {
    return [
      {
        id: "pdfium",
        name: "Pdfium 高清渲染插件",
        installed: false,
        path: "%LOCALAPPDATA%\\Folio\\plugins\\pdfium.dll",
        approx_size_mb: 4.0,
      },
    ];
  }
  const res = await invoke<IpcResponse<PluginStatus[]>>("cmd_plugin_status");
  return res.data ?? [];
}

export async function installPlugin(id: string): Promise<IpcResponse<PluginStatus>> {
  if (!isTauriRuntime()) {
    return { ok: false, data: null, error: "请在桌面客户端中安装插件。" };
  }
  return invoke<IpcResponse<PluginStatus>>("cmd_install_plugin", { id });
}

export async function checkForUpdates(): Promise<IpcResponse<UpdateCheckResult>> {
  if (!isTauriRuntime()) {
    return {
      ok: true,
      data: {
        current_version: "0.4.0",
        latest_version: "0.4.0",
        has_update: false,
        release_name: "Folio v0.4.0 · 微内核与按需渲染插件",
        release_notes: "浏览器预览模式：桌面客户端运行时会拉取静态 latest.json 更新清单。",
        release_url: "https://github.com/chaoGoogle/local-doc-toolkit/releases",
        published_at: new Date().toISOString(),
        asset_name: null,
        asset_download_url: null,
        asset_size_bytes: null,
      },
      error: null,
    };
  }
  return invoke<IpcResponse<UpdateCheckResult>>("cmd_check_for_updates");
}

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
  return invoke<IpcResponse<PullUpdateResult>>("cmd_pull_update", {
    req: { download_url, file_name, launch_after_download },
  });
}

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
