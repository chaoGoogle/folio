import { invoke } from "@tauri-apps/api/core";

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
  return invoke<EngineInfo[]>("detect_engines");
}

export async function runPdfMerge(inputs: string[], output: string): Promise<number> {
  return invoke<number>("cmd_merge_pdfs", { inputs, output });
}

export async function runPdfCompress(input: string, output: string): Promise<string> {
  return invoke<string>("cmd_compress_pdf", { input, output });
}

export async function runDocxReplace(
  input: string,
  output: string,
  find: string,
  replace: string
): Promise<number> {
  return invoke<number>("cmd_replace_docx", { input, output, find, replace });
}
