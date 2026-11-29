import { detectEngines, isTauriRuntime } from "./tauriBridge";

declare global {
  interface Window {
    __DOC_TOOLKIT_BRIDGE__?: {
      isTauriRuntime: typeof isTauriRuntime;
      detectEngines: typeof detectEngines;
    };
  }
}

window.__DOC_TOOLKIT_BRIDGE__ = {
  isTauriRuntime,
  detectEngines,
};

document.addEventListener("DOMContentLoaded", async () => {
  const engines = await detectEngines();
  const statusEl = document.getElementById("status-text");
  if (statusEl && engines.length > 0) {
    const avail = engines.filter((e) => e.available).map((e) => e.engine).join(" / ");
    statusEl.textContent = `引擎就绪（可用转换通道：${avail || "纯 Rust 引擎"}）· 100% 本地离线`;
  }
});
