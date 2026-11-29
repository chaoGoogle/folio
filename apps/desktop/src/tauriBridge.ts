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

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export async function detectEngines(): Promise<EngineInfo[]> {
  if (!isTauriRuntime()) {
    return [
      { engine: "WordCom", available: true, detail: "浏览器预览模式（桌面端自动探测本机 Word COM）" },
      { engine: "WpsCom", available: true, detail: "浏览器预览模式（桌面端自动探测本机 WPS COM）" },
      { engine: "LibreOffice", available: true, detail: "浏览器预览模式（无 Office 时自动回退）" },
    ];
  }
  const res = await invoke<IpcResponse<EngineInfo[]>>("detect_engines");
  return res.data ?? [];
}

export async function callIpc<T>(cmd: string, req: Record<string, unknown>): Promise<IpcResponse<T>> {
  return invoke<IpcResponse<T>>(cmd, { req });
}
