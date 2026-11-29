import {
  callIpc,
  checkForUpdates,
  detectEngines,
  getAppInfo,
  isTauriRuntime,
  pullUpdate,
  type UpdateCheckResult,
} from "./tauriBridge";

const SECTION_META: Record<string, { title: string; desc: string }> = {
  home: {
    title: "工作台概览",
    desc: "纯本地高速处理 PDF 与 Word 文档，无页数限制、无文件上传。",
  },
  pdf: {
    title: "PDF 工具",
    desc: "合并、拆分、压缩与水印处理，全程在本地内存中完成。",
  },
  word: {
    title: "Word 工具",
    desc: "无损跨 Run 批量替换、对外脱敏清理、图片瘦身与损坏修复。",
  },
  convert: {
    title: "转换与批量",
    desc: "高保真 PDF/Word/Markdown/OFD 互转与批量文件重命名预检。",
  },
};

let latestUpdateInfo: UpdateCheckResult | null = null;

function $(id: string): HTMLElement {
  const el = document.getElementById(id);
  if (!el) throw new Error(`Missing element #${id}`);
  return el;
}

function val(id: string): string {
  return ((document.getElementById(id) as HTMLInputElement | HTMLTextAreaElement | null)?.value ?? "").trim();
}

function showResult(boxId: string, ok: boolean, message: string, payload?: unknown) {
  const box = $(boxId);
  box.className = `result-box show ${ok ? "ok" : "err"}`;
  box.innerHTML = "";
  const title = document.createElement("div");
  title.style.fontWeight = "600";
  title.textContent = message;
  box.appendChild(title);
  if (payload !== undefined && payload !== null) {
    const pre = document.createElement("pre");
    pre.className = "result-pre";
    pre.textContent = typeof payload === "string" ? payload : JSON.stringify(payload, null, 2);
    box.appendChild(pre);
  }
}

function switchSection(section: string, tool?: string) {
  document.querySelectorAll<HTMLButtonElement>(".nav-item").forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.section === section);
  });
  ["home", "pdf", "word", "convert"].forEach((name) => {
    $(`section-${name}`).classList.toggle("hidden", name !== section);
  });
  const meta = SECTION_META[section] ?? SECTION_META.home;
  $("page-title").textContent = meta.title;
  $("page-desc").textContent = meta.desc;

  if (tool) {
    activateToolTab(section, tool);
  }
}

function activateToolTab(group: string, tool: string) {
  const section = $(`section-${group}`);
  section.querySelectorAll<HTMLButtonElement>(".tab-btn").forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.tool === tool);
  });
  section.querySelectorAll<HTMLElement>(".tool-panel").forEach((panel) => {
    panel.classList.toggle("hidden", panel.id !== `panel-${tool}`);
  });
}

async function refreshEngines() {
  const engines = await detectEngines();
  const avail = engines.filter((e) => e.available).map((e) => e.engine);
  $("status-text").textContent = `本地离线就绪 · ${avail.length > 0 ? avail.join(" / ") : "纯 Rust 引擎"}`;

  const list = $("engine-list");
  list.innerHTML = "";
  for (const e of engines) {
    const item = document.createElement("div");
    item.className = "engine-item";
    item.innerHTML = `
      <div class="engine-item-head">
        <span>${e.engine}</span>
        <span class="update-badge" style="${e.available ? "" : "background:var(--surface-hover);color:var(--text-muted);"}">${e.available ? "可用" : "未安装"}</span>
      </div>
      <div class="engine-detail">${e.detail}</div>
    `;
    list.appendChild(item);
  }
}

async function runCheckUpdates(silent = false) {
  const checkBtn = $("btn-check-update-now") as HTMLButtonElement;
  const pullBtn = $("btn-pull-update-now") as HTMLButtonElement;
  const badge = $("sidebar-update-badge");

  checkBtn.disabled = true;
  checkBtn.textContent = "正在拉取版本清单…";
  pullBtn.classList.add("hidden");

  try {
    const res = await checkForUpdates();
    if (!res.ok || !res.data) {
      if (!silent) {
        showResult("upd-status", false, res.error ?? "检查更新失败");
      }
      badge.textContent = "离线";
      badge.classList.remove("has-new");
      return;
    }

    const info = res.data;
    latestUpdateInfo = info;
    $("upd-current").textContent = `v${info.current_version}`;
    $("upd-latest").textContent = `v${info.latest_version}`;
    $("upd-notes").textContent = info.release_notes || info.release_name || "无更新说明";

    if (info.has_update) {
      badge.textContent = `发现 v${info.latest_version}`;
      badge.classList.add("has-new");
      const sizeText = info.asset_size_bytes
        ? `（${(info.asset_size_bytes / 1048576).toFixed(2)} MB）`
        : "";
      if (info.asset_download_url && info.asset_name) {
        pullBtn.classList.remove("hidden");
        pullBtn.textContent = `立即拉取 ${info.asset_name}${sizeText}`;
      }
      if (!silent) {
        showResult("upd-status", true, `检测到新版本 v${info.latest_version}，可直接点击右下角拉取并启动安装。`);
      }
    } else {
      badge.textContent = "已是最新";
      badge.classList.remove("has-new");
      if (!silent) {
        showResult("upd-status", true, `当前 v${info.current_version} 已是最新正式版本。`);
      }
    }
  } finally {
    checkBtn.disabled = false;
    checkBtn.textContent = "检查最新 Release";
  }
}

async function runPullUpdate() {
  if (!latestUpdateInfo?.asset_download_url || !latestUpdateInfo?.asset_name) return;
  const pullBtn = $("btn-pull-update-now") as HTMLButtonElement;
  pullBtn.disabled = true;
  pullBtn.textContent = "正在从 GitHub 拉取安装包…";

  try {
    const res = await pullUpdate(
      latestUpdateInfo.asset_download_url,
      latestUpdateInfo.asset_name,
      true
    );
    if (res.ok && res.data) {
      const mb = (res.data.bytes_written / 1048576).toFixed(2);
      showResult(
        "upd-status",
        true,
        res.data.launched
          ? `安装包已拉取完成（${mb} MB）并已自动启动安装程序：`
          : `安装包已拉取完成（${mb} MB），请打开以下路径安装：`,
        res.data.saved_path
      );
    } else {
      showResult("upd-status", false, res.error ?? "拉取更新失败");
    }
  } finally {
    pullBtn.disabled = false;
    pullBtn.textContent = "重新拉取并启动安装";
  }
}

async function runTool(action: string) {
  if (action === "pdf-merge") {
    const inputs = val("pdf-merge-inputs").split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
    const output = val("pdf-merge-output");
    if (inputs.length < 2 || !output) {
      return showResult("result-pdf", false, "请填写至少 2 个源 PDF 路径以及输出路径。");
    }
    const res = await callIpc<number>("cmd_merge_pdfs", { inputs, output });
    return showResult("result-pdf", res.ok, res.ok ? `合并完成，共 ${res.data ?? 0} 页` : (res.error ?? "执行失败"), res.data);
  }

  if (action === "pdf-split") {
    const input = val("pdf-split-input");
    const ranges = val("pdf-split-ranges");
    const out_dir = val("pdf-split-outdir");
    const prefix = val("pdf-split-prefix") || "part";
    if (!input || !ranges || !out_dir) {
      return showResult("result-pdf", false, "请填写源 PDF、页码范围与输出目录。");
    }
    const res = await callIpc<string[]>("cmd_split_pdf_ranges", { input, ranges, out_dir, prefix });
    return showResult("result-pdf", res.ok, res.ok ? "拆分完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "pdf-compress") {
    const input = val("pdf-compress-input");
    const output = val("pdf-compress-output");
    if (!input || !output) return showResult("result-pdf", false, "请填写源 PDF 与输出路径。");
    const res = await callIpc("cmd_compress_pdf", { input, output });
    return showResult("result-pdf", res.ok, res.ok ? "压缩完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "pdf-watermark") {
    const input = val("pdf-wm-input");
    const output = val("pdf-wm-output");
    const text = val("pdf-wm-text");
    const opacity = Number(val("pdf-wm-opacity") || "0.25");
    if (!input || !output || !text) return showResult("result-pdf", false, "请填写源 PDF、输出路径与水印文字。");
    const res = await callIpc("cmd_add_watermark", { input, output, text, opacity });
    return showResult("result-pdf", res.ok, res.ok ? "水印添加完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "docx-replace") {
    const input = val("docx-rep-input");
    const output = val("docx-rep-output");
    const find = val("docx-rep-find");
    const replace = val("docx-rep-replace");
    if (!input || !output || !find) return showResult("result-word", false, "请填写源文档、输出路径与查找文本。");
    const res = await callIpc("cmd_replace_docx", { input, output, find, replace, use_regex: false });
    return showResult("result-word", res.ok, res.ok ? "无损替换完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "docx-clean") {
    const input = val("docx-clean-input");
    const output = val("docx-clean-output");
    if (!input || !output) return showResult("result-word", false, "请填写源文档与脱敏输出路径。");
    const res = await callIpc("cmd_clean_docx", { input, output });
    return showResult("result-word", res.ok, res.ok ? "脱敏清理完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "docx-slim") {
    const input = val("docx-slim-input");
    const output = val("docx-slim-output");
    if (!input || !output) return showResult("result-word", false, "请填写源文档与瘦身输出路径。");
    const res = await callIpc("cmd_slim_docx", { input, output });
    return showResult("result-word", res.ok, res.ok ? "文档瘦身完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "docx-repair") {
    const input = val("docx-repair-input");
    const output = val("docx-repair-output");
    if (!input || !output) return showResult("result-word", false, "请填写源文档与修复输出路径。");
    const res = await callIpc("cmd_repair_docx", { input, output });
    return showResult("result-word", res.ok, res.ok ? "文档修复完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "pdf-to-docx") {
    const input = val("conv-p2w-input");
    const output = val("conv-p2w-output");
    if (!input || !output) return showResult("result-convert", false, "请填写源 PDF 与输出 Word 路径。");
    const res = await callIpc("cmd_pdf_to_docx", { input, output });
    return showResult("result-convert", res.ok, res.ok ? "PDF 转 Word 完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "pdf-to-md") {
    const input = val("conv-p2m-input");
    const output = val("conv-p2m-output");
    if (!input || !output) return showResult("result-convert", false, "请填写源 PDF 与输出 Markdown 路径。");
    const res = await callIpc("cmd_pdf_to_markdown", { input, output });
    return showResult("result-convert", res.ok, res.ok ? "Markdown 导出完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "ofd-to-pdf") {
    const input = val("conv-ofd-input");
    const output = val("conv-ofd-output");
    if (!input || !output) return showResult("result-convert", false, "请填写源 OFD 与输出 PDF 路径。");
    const res = await callIpc("cmd_ofd_to_pdf", { input, output });
    return showResult("result-convert", res.ok, res.ok ? "OFD 转 PDF 完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "batch-rename") {
    const dir = val("rename-dir");
    const prefix = val("rename-prefix");
    const start = Number(val("rename-start") || "1");
    if (!dir) return showResult("result-convert", false, "请填写目标文件夹路径。");
    const res = await callIpc("cmd_preview_batch_rename", { dir, prefix, start, pad: 3 });
    return showResult("result-convert", res.ok, res.ok ? "重命名计划预览已生成" : (res.error ?? "执行失败"), res.data);
  }
}

document.addEventListener("DOMContentLoaded", async () => {
  // Navigation
  document.querySelectorAll<HTMLButtonElement>(".nav-item").forEach((btn) => {
    btn.addEventListener("click", () => switchSection(btn.dataset.section || "home"));
  });

  // Home quick jump cards
  document.querySelectorAll<HTMLButtonElement>(".feature-card").forEach((card) => {
    card.addEventListener("click", () => {
      switchSection(card.dataset.jump || "home", card.dataset.tool);
    });
  });

  // Tool tabs
  document.querySelectorAll<HTMLElement>(".tabs").forEach((groupEl) => {
    const group = groupEl.dataset.tabGroup || "";
    groupEl.querySelectorAll<HTMLButtonElement>(".tab-btn").forEach((btn) => {
      btn.addEventListener("click", () => activateToolTab(group, btn.dataset.tool || ""));
    });
  });

  // Action buttons
  document.querySelectorAll<HTMLButtonElement>("[data-run]").forEach((btn) => {
    btn.addEventListener("click", () => runTool(btn.dataset.run || ""));
  });

  // Theme toggle
  const themeBtn = $("btn-toggle-theme");
  themeBtn.addEventListener("click", () => {
    const isDark = document.documentElement.getAttribute("data-theme") === "dark";
    document.documentElement.setAttribute("data-theme", isDark ? "light" : "dark");
    themeBtn.textContent = isDark ? "深色" : "浅色";
  });

  // Update modal open/close
  const modal = $("update-modal");
  const openModal = () => {
    modal.classList.add("open");
    void runCheckUpdates(false);
  };
  $("btn-open-update").addEventListener("click", openModal);
  $("btn-top-update").addEventListener("click", openModal);
  $("btn-close-update").addEventListener("click", () => modal.classList.remove("open"));
  modal.addEventListener("click", (e) => {
    if (e.target === modal) modal.classList.remove("open");
  });
  $("btn-check-update-now").addEventListener("click", () => void runCheckUpdates(false));
  $("btn-pull-update-now").addEventListener("click", () => void runPullUpdate());
  $("btn-refresh-engines").addEventListener("click", () => void refreshEngines());

  // Initialize app info & engines
  const info = await getAppInfo();
  $("sidebar-version").textContent = `v${info.version}`;
  $("upd-current").textContent = `v${info.version}`;
  await refreshEngines();
  if (isTauriRuntime()) {
    void runCheckUpdates(true);
  }
});
