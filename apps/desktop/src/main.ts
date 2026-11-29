import {
  callIpc,
  checkForUpdates,
  detectEngines,
  getAppInfo,
  getPluginStatus,
  isTauriRuntime,
  pickFiles,
  pickFolder,
  pickSaveFile,
  pullUpdate,
  subscribeNativeDragDrop,
  type UpdateCheckResult,
} from "./tauriBridge";

const SECTION_META: Record<string, { title: string; desc: string }> = {
  home: {
    title: "工作台概览",
    desc: "内置纯 Rust 核心，渲染插件按需下载，无需安装 WPS / Office，拖入文件即可处理。",
  },
  pdf: {
    title: "PDF 工具",
    desc: "拖入或选择 PDF 文件即可合并、拆分、压缩与加水印，全程本地离线。",
  },
  word: {
    title: "Word 工具",
    desc: "无需 Office 即可批量无损替换、对外脱敏清理、图片瘦身与损坏修复。",
  },
  convert: {
    title: "转换与批量",
    desc: "PDF / Word / Markdown / OFD 互转与文件夹批量重命名预检。",
  },
};

let currentSection = "home";
let currentTool = "pdf-merge";
let latestUpdateInfo: UpdateCheckResult | null = null;

function $(id: string): HTMLElement {
  const el = document.getElementById(id);
  if (!el) throw new Error(`Missing element #${id}`);
  return el;
}

function setVal(id: string, value: string) {
  const el = document.getElementById(id) as HTMLInputElement | HTMLTextAreaElement | null;
  if (el) el.value = value;
}

function val(id: string): string {
  return ((document.getElementById(id) as HTMLInputElement | HTMLTextAreaElement | null)?.value ?? "").trim();
}

function deriveOutputPath(inputPath: string, suffix: string, newExt?: string): string {
  const sep = inputPath.includes("\\") ? "\\" : "/";
  const idx = Math.max(inputPath.lastIndexOf("\\"), inputPath.lastIndexOf("/"));
  const dir = idx >= 0 ? inputPath.slice(0, idx) : ".";
  const name = idx >= 0 ? inputPath.slice(idx + 1) : inputPath;
  const dot = name.lastIndexOf(".");
  const stem = dot > 0 ? name.slice(0, dot) : name;
  const ext = newExt ?? (dot > 0 ? name.slice(dot + 1) : "out");
  return `${dir}${sep}${stem}${suffix}.${ext}`;
}

function deriveParentDir(inputPath: string): string {
  const idx = Math.max(inputPath.lastIndexOf("\\"), inputPath.lastIndexOf("/"));
  return idx > 0 ? inputPath.slice(0, idx) : ".";
}

function autoFillOutputForInput(inputId: string, selectedPath: string) {
  if (!selectedPath) return;
  const map: Record<string, () => void> = {
    "pdf-merge-inputs": () => {
      if (!val("pdf-merge-output")) {
        const sep = selectedPath.includes("\\") ? "\\" : "/";
        setVal("pdf-merge-output", `${deriveParentDir(selectedPath)}${sep}合并输出.pdf`);
      }
    },
    "pdf-split-input": () => setVal("pdf-split-outdir", deriveParentDir(selectedPath)),
    "pdf-compress-input": () => setVal("pdf-compress-output", deriveOutputPath(selectedPath, "_压缩版", "pdf")),
    "pdf-wm-input": () => setVal("pdf-wm-output", deriveOutputPath(selectedPath, "_水印", "pdf")),
    "docx-rep-input": () => setVal("docx-rep-output", deriveOutputPath(selectedPath, "_替换后", "docx")),
    "docx-clean-input": () => setVal("docx-clean-output", deriveOutputPath(selectedPath, "_已脱敏", "docx")),
    "docx-slim-input": () => setVal("docx-slim-output", deriveOutputPath(selectedPath, "_瘦身版", "docx")),
    "docx-repair-input": () => setVal("docx-repair-output", deriveOutputPath(selectedPath, "_已修复", "docx")),
    "conv-p2w-input": () => setVal("conv-p2w-output", deriveOutputPath(selectedPath, "", "docx")),
    "conv-p2i-input": () => setVal("conv-p2i-outdir", deriveParentDir(selectedPath)),
    "conv-p2m-input": () => setVal("conv-p2m-output", deriveOutputPath(selectedPath, "", "md")),
    "conv-ofd-input": () => setVal("conv-ofd-output", deriveOutputPath(selectedPath, "", "pdf")),
  };
  map[inputId]?.();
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
  currentSection = section;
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
  } else if (section !== "home") {
    const activeTab = $(`section-${section}`).querySelector<HTMLButtonElement>(".tab-btn.active");
    if (activeTab?.dataset.tool) currentTool = activeTab.dataset.tool;
  }
}

function activateToolTab(group: string, tool: string) {
  currentTool = tool;
  const section = $(`section-${group}`);
  section.querySelectorAll<HTMLButtonElement>(".tab-btn").forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.tool === tool);
  });
  section.querySelectorAll<HTMLElement>(".tool-panel").forEach((panel) => {
    panel.classList.toggle("hidden", panel.id !== `panel-${tool}`);
  });
}

function applyDroppedPaths(paths: string[]) {
  if (paths.length === 0) return;
  if (currentSection === "home") {
    const first = paths[0].toLowerCase();
    if (first.endsWith(".docx")) {
      switchSection("word", "docx-replace");
    } else if (first.endsWith(".ofd")) {
      switchSection("convert", "ofd-to-pdf");
    } else if (first.endsWith(".pdf")) {
      switchSection("pdf", paths.length > 1 ? "pdf-merge" : "pdf-compress");
    } else {
      switchSection("convert", "batch-rename");
    }
  }

  const toolInputMap: Record<string, { id: string; multi?: boolean }> = {
    "pdf-merge": { id: "pdf-merge-inputs", multi: true },
    "pdf-split": { id: "pdf-split-input" },
    "pdf-compress": { id: "pdf-compress-input" },
    "pdf-watermark": { id: "pdf-wm-input" },
    "docx-replace": { id: "docx-rep-input" },
    "docx-clean": { id: "docx-clean-input" },
    "docx-slim": { id: "docx-slim-input" },
    "docx-repair": { id: "docx-repair-input" },
    "pdf-to-docx": { id: "conv-p2w-input" },
    "pdf-to-images": { id: "conv-p2i-input" },
    "pdf-to-md": { id: "conv-p2m-input" },
    "ofd-to-pdf": { id: "conv-ofd-input" },
    "batch-rename": { id: "rename-dir" },
  };

  const target = toolInputMap[currentTool];
  if (!target) return;

  if (target.multi) {
    const existing = val(target.id).split(/\r?\n/).filter(Boolean);
    const merged = Array.from(new Set([...existing, ...paths]));
    setVal(target.id, merged.join("\n"));
    autoFillOutputForInput(target.id, merged[0]);
  } else {
    setVal(target.id, paths[0]);
    autoFillOutputForInput(target.id, paths[0]);
  }
}

let cachedExternalEngines: string[] | null = null;
let cachedPdfiumInstalled: boolean | null = null;

function renderEngineCards(availExternal: string[] | null, pdfiumInstalled: boolean | null) {
  cachedExternalEngines = availExternal;
  cachedPdfiumInstalled = pdfiumInstalled;

  if (availExternal !== null) {
    $("status-text").textContent =
      availExternal.length > 0
        ? `内置核心引擎就绪 · 增强通道：${availExternal.join(" / ")}`
        : "内置纯 Rust 核心就绪（无需 WPS / Office）";
  }

  const list = $("engine-list");
  list.innerHTML = "";

  const pdfiumBadge =
    pdfiumInstalled === true
      ? "已安装"
      : "首次使用时自动下载（约 4 MB）";

  const extBadge =
    availExternal === null
      ? "按需检测"
      : availExternal.length > 0
        ? `可用：${availExternal.join("/")}`
        : "按需可选";

  const extDetail =
    availExternal === null
      ? "点击「重新探测」检测本机 Office / WPS / LibreOffice（启动时不扫描，确保秒开）。"
      : availExternal.length > 0
        ? "复杂 Word/PDF 互转将自动优先调用本机已安装的 Office / WPS / LibreOffice。"
        : "未检测到 WPS/Office/LibreOffice，不影响内置核心使用。";

  const cards = [
    {
      name: "内置 Rust 核心引擎",
      badge: "已内置 · 就绪",
      active: true,
      detail: "PDF 合并/拆分/压缩/水印、Word 替换/脱敏/瘦身/修复、OFD 转 PDF 零依赖运行。",
    },
    {
      name: "Pdfium 渲染插件",
      badge: pdfiumBadge,
      active: pdfiumInstalled === true,
      detail:
        pdfiumInstalled === true
          ? "已缓存至 %LOCALAPPDATA%\\Folio\\plugins，离线支持高清 PDF 转图。"
          : "仅在首次使用「PDF 转图片」时自动下载至本地插件目录，之后永久离线复用。",
    },
    {
      name: "可选外部排版引擎",
      badge: extBadge,
      active: (availExternal?.length ?? 0) > 0,
      detail: extDetail,
    },
  ];

  for (const c of cards) {
    const item = document.createElement("div");
    item.className = "engine-item";
    item.innerHTML = `
      <div class="engine-item-head">
        <span>${c.name}</span>
        <span class="update-badge" style="${c.active ? "" : "background:var(--surface-hover);color:var(--text-muted);"}">${c.badge}</span>
      </div>
      <div class="engine-detail">${c.detail}</div>
    `;
    list.appendChild(item);
  }
}

async function refreshEngines(force = true) {
  const [external, plugins] = await Promise.all([detectEngines(force), getPluginStatus()]);
  const availExternal = external.filter((e) => e.available).map((e) => e.engine);
  const pdfiumInstalled = plugins.some((p) => p.id === "pdfium" && p.installed);
  renderEngineCards(availExternal, pdfiumInstalled);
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
      badge.textContent = `新版 v${info.latest_version}`;
      badge.classList.add("has-new");
      const sizeText = info.asset_size_bytes
        ? `（${(info.asset_size_bytes / 1048576).toFixed(2)} MB）`
        : "";
      if (info.asset_download_url && info.asset_name) {
        pullBtn.classList.remove("hidden");
        pullBtn.textContent = `立即拉取 ${info.asset_name}${sizeText}`;
      }
      if (!silent) {
        showResult("upd-status", true, `检测到新版本 v${info.latest_version}，点击右下角即可拉取并启动安装。`);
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
      return showResult("result-pdf", false, "请选择至少 2 个 PDF 文件并确认输出路径。");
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
      return showResult("result-pdf", false, "请选择源 PDF、页码范围与输出文件夹。");
    }
    const res = await callIpc<string[]>("cmd_split_pdf_ranges", { input, ranges, out_dir, prefix });
    return showResult("result-pdf", res.ok, res.ok ? "拆分完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "pdf-compress") {
    const input = val("pdf-compress-input");
    const output = val("pdf-compress-output");
    if (!input || !output) return showResult("result-pdf", false, "请选择源 PDF 文件。");
    const res = await callIpc("cmd_compress_pdf", { input, output });
    return showResult("result-pdf", res.ok, res.ok ? "压缩完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "pdf-watermark") {
    const input = val("pdf-wm-input");
    const output = val("pdf-wm-output");
    const text = val("pdf-wm-text");
    const opacity = Number(val("pdf-wm-opacity") || "0.25");
    if (!input || !output || !text) return showResult("result-pdf", false, "请选择源 PDF 并填写水印文字。");
    const res = await callIpc("cmd_add_watermark", { input, output, text, opacity });
    return showResult("result-pdf", res.ok, res.ok ? "水印添加完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "docx-replace") {
    const input = val("docx-rep-input");
    const output = val("docx-rep-output");
    const find = val("docx-rep-find");
    const replace = val("docx-rep-replace");
    if (!input || !output || !find) return showResult("result-word", false, "请选择源 Word 文档并填写查找文本。");
    const res = await callIpc("cmd_replace_docx", { input, output, find, replace, use_regex: false });
    return showResult("result-word", res.ok, res.ok ? "无损替换完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "docx-clean") {
    const input = val("docx-clean-input");
    const output = val("docx-clean-output");
    if (!input || !output) return showResult("result-word", false, "请选择源 Word 文档。");
    const res = await callIpc("cmd_clean_docx", { input, output });
    return showResult("result-word", res.ok, res.ok ? "脱敏清理完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "docx-slim") {
    const input = val("docx-slim-input");
    const output = val("docx-slim-output");
    if (!input || !output) return showResult("result-word", false, "请选择源 Word 文档。");
    const res = await callIpc("cmd_slim_docx", { input, output });
    return showResult("result-word", res.ok, res.ok ? "文档瘦身完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "docx-repair") {
    const input = val("docx-repair-input");
    const output = val("docx-repair-output");
    if (!input || !output) return showResult("result-word", false, "请选择损坏的 Word 文档。");
    const res = await callIpc("cmd_repair_docx", { input, output });
    return showResult("result-word", res.ok, res.ok ? "文档修复完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "pdf-to-docx") {
    const input = val("conv-p2w-input");
    const output = val("conv-p2w-output");
    if (!input || !output) return showResult("result-convert", false, "请选择源 PDF 文件。");
    const res = await callIpc("cmd_pdf_to_docx", { input, output });
    return showResult("result-convert", res.ok, res.ok ? "PDF 转 Word 完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "pdf-to-images") {
    const input = val("conv-p2i-input");
    const output_dir = val("conv-p2i-outdir");
    const dpi = Number(val("conv-p2i-dpi") || "150");
    const format = (document.getElementById("conv-p2i-format") as HTMLSelectElement | null)?.value || "png";
    if (!input || !output_dir) {
      return showResult("result-convert", false, "请选择源 PDF 文件与输出文件夹。");
    }
    const plugins = await getPluginStatus();
    const pdfiumInstalled = plugins.some((p) => p.id === "pdfium" && p.installed);
    if (!pdfiumInstalled) {
      showResult("result-convert", true, "首次使用：正在自动下载 Pdfium 渲染插件（约 4 MB），之后永久离线复用…");
    }
    const res = await callIpc<string[]>("cmd_pdf_to_images", { input, output_dir, dpi, format });
    if (res.ok) {
      renderEngineCards(cachedExternalEngines, true);
    }
    return showResult(
      "result-convert",
      res.ok,
      res.ok ? `已导出 ${res.data?.length ?? 0} 张高清图片` : (res.error ?? "导出失败"),
      res.data
    );
  }

  if (action === "pdf-to-md") {
    const input = val("conv-p2m-input");
    const output = val("conv-p2m-output");
    if (!input || !output) return showResult("result-convert", false, "请选择源 PDF 文件。");
    const res = await callIpc("cmd_pdf_to_markdown", { input, output });
    return showResult("result-convert", res.ok, res.ok ? "Markdown 导出完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "ofd-to-pdf") {
    const input = val("conv-ofd-input");
    const output = val("conv-ofd-output");
    if (!input || !output) return showResult("result-convert", false, "请选择源 OFD 文件。");
    const res = await callIpc("cmd_ofd_to_pdf", { input, output });
    return showResult("result-convert", res.ok, res.ok ? "OFD 转 PDF 完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "batch-rename") {
    const dir = val("rename-dir");
    const prefix = val("rename-prefix");
    const start = Number(val("rename-start") || "1");
    if (!dir) return showResult("result-convert", false, "请选择目标文件夹。");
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

  // Native file picker bindings (buttons + dropzones)
  document.querySelectorAll<HTMLElement>("[data-pick]").forEach((el) => {
    el.addEventListener("click", async () => {
      const targetId = el.dataset.pick || "";
      const ext = el.dataset.ext ? el.dataset.ext.split(",") : [];
      const multi = el.dataset.multi === "true";
      const paths = await pickFiles(multi ? "选择多个文档" : "选择文档", ext, multi);
      if (paths.length === 0) return;
      if (multi) {
        const existing = val(targetId).split(/\r?\n/).filter(Boolean);
        const merged = Array.from(new Set([...existing, ...paths]));
        setVal(targetId, merged.join("\n"));
        autoFillOutputForInput(targetId, merged[0]);
      } else {
        setVal(targetId, paths[0]);
        autoFillOutputForInput(targetId, paths[0]);
      }
    });
  });

  // Native folder picker bindings
  document.querySelectorAll<HTMLElement>("[data-folder]").forEach((el) => {
    el.addEventListener("click", async () => {
      const targetId = el.dataset.folder || "";
      const folder = await pickFolder("选择文件夹");
      if (folder) setVal(targetId, folder);
    });
  });

  // Native save file dialog bindings
  document.querySelectorAll<HTMLElement>("[data-save]").forEach((el) => {
    el.addEventListener("click", async () => {
      const targetId = el.dataset.save || "";
      const ext = el.dataset.ext ? el.dataset.ext.split(",") : [];
      const defName = el.dataset.default || "output.pdf";
      const saved = await pickSaveFile("选择保存位置", defName, ext);
      if (saved) setVal(targetId, saved);
    });
  });

  // Action buttons
  document.querySelectorAll<HTMLButtonElement>("[data-run]").forEach((btn) => {
    btn.addEventListener("click", () => void runTool(btn.dataset.run || ""));
  });

  // Theme toggle
  const themeBtn = $("btn-toggle-theme");
  themeBtn.addEventListener("click", () => {
    const isDark = document.documentElement.getAttribute("data-theme") === "dark";
    document.documentElement.setAttribute("data-theme", isDark ? "light" : "dark");
    themeBtn.textContent = isDark ? "深色" : "浅色";
  });

  // Single update modal trigger
  const modal = $("update-modal");
  $("btn-open-update").addEventListener("click", () => {
    modal.classList.add("open");
    void runCheckUpdates(false);
  });
  $("btn-close-update").addEventListener("click", () => modal.classList.remove("open"));
  modal.addEventListener("click", (e) => {
    if (e.target === modal) modal.classList.remove("open");
  });
  $("btn-check-update-now").addEventListener("click", () => void runCheckUpdates(false));
  $("btn-pull-update-now").addEventListener("click", () => void runPullUpdate());
  $("btn-refresh-engines").addEventListener("click", () => void refreshEngines(true));

  // Native Tauri Drag & Drop
  await subscribeNativeDragDrop(
    (paths) => applyDroppedPaths(paths),
    (hovering) => {
      document.querySelectorAll(".dropzone").forEach((z) => z.classList.toggle("drag-over", hovering));
    }
  );

  // Initialize UI immediately (no blocking subprocess/network on startup)
  renderEngineCards(null, null);
  const info = await getAppInfo();
  $("sidebar-version").textContent = `v${info.version}`;
  $("upd-current").textContent = `v${info.version}`;
  if (isTauriRuntime()) {
    void getPluginStatus().then((plugins) => {
      const pdfiumInstalled = plugins.some((p) => p.id === "pdfium" && p.installed);
      renderEngineCards(cachedExternalEngines, pdfiumInstalled);
    });
    setTimeout(() => void runCheckUpdates(true), 2500);
  }
});
