import { invoke } from "@tauri-apps/api/core";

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

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export async function getAppInfo(): Promise<AppInfo> {
  if (!isTauriRuntime()) {
    return {
      version: "0.2.0",
      os: "browser-preview",
      arch: "x86_64",
      repo: "chaoGoogle/local-doc-toolkit",
    };
  }
  const res = await invoke<IpcResponse<AppInfo>>("cmd_get_app_info");
  return (
    res.data ?? {
      version: "0.2.0",
      os: "unknown",
      arch: "unknown",
      repo: "chaoGoogle/local-doc-toolkit",
    }
  );
}

export async function detectEngines(): Promise<EngineInfo[]> {
  if (!isTauriRuntime()) {
    return [
      { engine: "PureRust", available: true, detail: "内置 Rust 引擎（PDF / DOCX 无损高速处理）" },
      { engine: "Pdfium", available: true, detail: "内置 Pdfium 渲染引擎（高清转图 / 长图）" },
      { engine: "LibreOffice", available: false, detail: "可选本机 Office / WPS / LibreOffice 排版引擎" },
    ];
  }
  const res = await invoke<IpcResponse<EngineInfo[]>>("detect_engines");
  return res.data ?? [];
}

export async function checkForUpdates(): Promise<IpcResponse<UpdateCheckResult>> {
  if (!isTauriRuntime()) {
    return {
      ok: true,
      data: {
        current_version: "0.2.0",
        latest_version: "0.2.0",
        has_update: false,
        release_name: "v0.2.0 · 现代极简桌面端与拉取更新",
        release_notes: "浏览器预览模式：桌面客户端运行时会直接拉取 GitHub Releases 最新版本并自动匹配当前系统安装包。",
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
