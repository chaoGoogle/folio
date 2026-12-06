import {
  callIpc,
  checkForUpdates,
  clearHistory,
  deletePlugin,
  detectEngines,
  getAppInfo,
  getHistory,
  getHardwareProfile,
  getSystemUsage,
  subscribeConvertProgress,
  getPluginStatus,
  getRecentLogs,
  getSettings,
  installPlugin,
  isTauriRuntime,
  openPath,
  performClose,
  pickFiles,
  pickFolder,
  pickSaveFile,
  pullUpdate,
  saveSettings,
  subscribeCloseRequested,
  subscribePluginProgress,
  type PluginProgressEvent,
  subscribeNativeDragDrop,
  verifyPlugin,
  type AppInfo,
  type AppSettings,
  type IpcResponse,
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
    desc: "PDF / Word / 图片 / Markdown / OFD 互转与文件夹批量重命名预检。",
  },
  history: {
    title: "转换记录",
    desc: "查看本地持久化的文档处理历史，快速定位输出文件与排查异常。",
  },
  settings: {
    title: "系统设置",
    desc: "管理主题外观、托盘常驻、更新源与国内加速、按需依赖插件及运行日志。",
  },
};

const UPDATE_RETRY_DELAYS_MS = [15_000, 60_000, 180_000];

let currentSection = "home";
let currentTool = "pdf-merge";
let latestUpdateInfo: UpdateCheckResult | null = null;
let currentAppInfo: AppInfo | null = null;
let currentSettings: AppSettings = {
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
let updateRetryCount = 0;
let updateRetryTimer: number | null = null;

/** 对插入 HTML 模板的动态文本执行实体转义，防止 DOM XSS 注入。 */
function escapeHtml(raw: string): string {
  return String(raw)
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function $(id: string): HTMLElement {
  const el = document.getElementById(id);
  if (!el) throw new Error(`Missing element #${id}`);
  return el;
}

/** 设置指定表单输入元素的值，并同步刷新自定义下拉框显示。 */
function setVal(id: string, value: string) {
  const el = document.getElementById(id) as HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement | null;
  if (el) el.value = value;
}

/** 读取指定表单输入元素的去空白字符串值。 */
function val(id: string): string {
  return ((document.getElementById(id) as HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement | null)?.value ?? "").trim();
}

/** 执行 `deriveOutputPath` 内部处理逻辑（所属模块：`main`）。 */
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

/** 执行 `deriveParentDir` 内部处理逻辑（所属模块：`main`）。 */
function deriveParentDir(inputPath: string): string {
  const idx = Math.max(inputPath.lastIndexOf("\\"), inputPath.lastIndexOf("/"));
  return idx > 0 ? inputPath.slice(0, idx) : ".";
}

/** 执行 `autoFillOutputForInput` 内部处理逻辑（所属模块：`main`）。 */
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
    "pdf-search-input": () => setVal("pdf-search-output", deriveOutputPath(selectedPath, "_可搜索", "pdf")),
    "docx-rep-input": () => setVal("docx-rep-output", deriveOutputPath(selectedPath, "_替换后", "docx")),
    "docx-clean-input": () => setVal("docx-clean-output", deriveOutputPath(selectedPath, "_已脱敏", "docx")),
    "docx-slim-input": () => setVal("docx-slim-output", deriveOutputPath(selectedPath, "_瘦身版", "docx")),
    "docx-repair-input": () => setVal("docx-repair-output", deriveOutputPath(selectedPath, "_已修复", "docx")),
    "conv-p2w-input": () => setVal("conv-p2w-output", deriveOutputPath(selectedPath, "", "docx")),
    "conv-p2i-input": () => setVal("conv-p2i-outdir", deriveParentDir(selectedPath)),
    "conv-p2m-input": () => setVal("conv-p2m-output", deriveOutputPath(selectedPath, "", "md")),
    "conv-ofd-input": () => setVal("conv-ofd-output", deriveOutputPath(selectedPath, "", "pdf")),
    "conv-img-ocr-inputs": () => {
      const fmt = val("conv-img-ocr-format") || "docx";
      const ext = fmt === "md" ? "md" : fmt === "txt" ? "txt" : "docx";
      setVal("conv-img-ocr-output", deriveOutputPath(selectedPath, "_OCR识别", ext));
    },
  };
  map[inputId]?.();
}

let lastToastMsg = "";
let lastToastAt = 0;
let activeToastTimer: number | null = null;

/** 顶部悬浮提示：全局最多同时保留 1 个弹窗（新提示自动替换旧提示），并对相同提示做 1.2 秒节流防抖 */
function showToast(type: "ok" | "err" | "info", message: string, durationMs = 2600) {
  const container = document.getElementById("folio-toast-container");
  if (!container) return;
  const now = Date.now();
  if (message === lastToastMsg && now - lastToastAt < 1200) {
    return;
  }
  lastToastMsg = message;
  lastToastAt = now;

  if (activeToastTimer !== null) {
    window.clearTimeout(activeToastTimer);
    activeToastTimer = null;
  }
  container.innerHTML = "";

  const toast = document.createElement("div");
  toast.className = `folio-toast ${type}`;
  const dot = document.createElement("span");
  dot.className = "folio-toast-dot";
  const text = document.createElement("span");
  text.textContent = message;
  toast.appendChild(dot);
  toast.appendChild(text);
  container.appendChild(toast);

  activeToastTimer = window.setTimeout(() => {
    toast.classList.add("hide");
    window.setTimeout(() => {
      if (toast.parentElement === container) toast.remove();
    }, 220);
    activeToastTimer = null;
  }, durationMs);
}

/** 在指定结果容器中渲染或更新实时任务进度条与阶段文案。 */
function showTaskProgress(boxId: string, label: string, pct: number, state: "running" | "done" | "fail" = "running") {
  const box = $(boxId);
  const clamped = Math.min(100, Math.max(0, pct));
  box.className = `result-box show ${state === "done" ? "ok" : state === "fail" ? "err" : ""}`;
  let labelEl = box.querySelector<HTMLElement>(".task-progress-label");
  let pctEl = box.querySelector<HTMLElement>(".task-progress-pct");
  let fillEl = box.querySelector<HTMLElement>(".task-progress-fill");
  if (!labelEl || !pctEl || !fillEl) {
    box.innerHTML = `
      <div class="task-progress" style="margin-bottom:0;background:transparent;border:none;padding:0;">
        <div class="task-progress-head">
          <span class="task-progress-label"></span>
          <span class="task-progress-pct"></span>
        </div>
        <div class="task-progress-track">
          <div class="task-progress-fill"></div>
        </div>
      </div>
    `;
    labelEl = box.querySelector<HTMLElement>(".task-progress-label");
    pctEl = box.querySelector<HTMLElement>(".task-progress-pct");
    fillEl = box.querySelector<HTMLElement>(".task-progress-fill");
  }
  if (labelEl) labelEl.textContent = label;
  if (pctEl) pctEl.textContent = `${Math.round(clamped)}%`;
  if (fillEl) {
    fillEl.className = `task-progress-fill ${state === "done" ? "done" : state === "fail" ? "fail" : ""}`;
    fillEl.style.width = `${clamped}%`;
  }
}

/** 执行 `formatBytes` 内部处理逻辑（所属模块：`main`）。 */
function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1048576) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1048576).toFixed(2)} MB`;
}

/** 执行 `buildHumanChips` 内部处理逻辑（所属模块：`main`）。 */
function buildHumanChips(payload: unknown): { chips: string[]; outputPath?: string } {
  const chips: string[] = [];
  let outputPath: string | undefined;
  if (payload === null || payload === undefined) return { chips };
  if (typeof payload === "string") {
    if (payload.includes("\\") || payload.includes("/")) {
      outputPath = payload;
    } else if (payload.trim()) {
      chips.push(payload.trim());
    }
    return { chips, outputPath };
  }
  if (typeof payload === "number") {
    chips.push(`处理数量：${payload}`);
    return { chips };
  }
  if (Array.isArray(payload)) {
    chips.push(`生成文件数：${payload.length} 个`);
    if (typeof payload[0] === "string") outputPath = payload[0];
    return { chips, outputPath };
  }
  if (typeof payload === "object") {
    const obj = payload as Record<string, unknown>;
    if (obj.preview === true) {
      chips.push("浏览器预览模式（桌面客户端将执行真实本地内核）");
      const req = (obj.request ?? {}) as Record<string, unknown>;
      if (typeof req.output === "string") outputPath = req.output;
      else if (typeof req.output_dir === "string") outputPath = req.output_dir;
      return { chips, outputPath };
    }
    const origBytes = typeof obj.original_bytes === "number"
      ? obj.original_bytes
      : typeof obj.original_size_bytes === "number"
        ? obj.original_size_bytes
        : null;
    const compBytes = typeof obj.compressed_bytes === "number"
      ? obj.compressed_bytes
      : typeof obj.new_size_bytes === "number"
        ? obj.new_size_bytes
        : null;
    if (origBytes !== null && compBytes !== null) {
      const saved = origBytes > 0
        ? (((origBytes - compBytes) / origBytes) * 100).toFixed(1)
        : "0.0";
      chips.push(`原体积：${formatBytes(origBytes)}`);
      chips.push(`压缩后：${formatBytes(compBytes)}`);
      chips.push(`节省：${saved}%`);
    }
    const repCount = typeof obj.total_replacements === "number"
      ? obj.total_replacements
      : typeof obj.replacements === "number"
        ? obj.replacements
        : null;
    if (repCount !== null) chips.push(`替换处数：${repCount} 处`);
    if (typeof obj.pages_processed === "number") chips.push(`处理页数：${obj.pages_processed} 页`);
    if (typeof obj.page_count === "number") chips.push(`总页数：${obj.page_count} 页`);
    if (typeof obj.line_count === "number" && obj.line_count > 0) chips.push(`识别文本行：${obj.line_count} 行`);
    if (typeof obj.images_extracted === "number" && obj.images_extracted > 0) chips.push(`保留图片：${obj.images_extracted} 张`);
    if (typeof obj.engine_used === "string" && obj.engine_used.trim()) chips.push(`引擎：${obj.engine_used}`);
    if (typeof obj.extracted_pages === "number") chips.push(`提取页数：${obj.extracted_pages} 页`);
    if (typeof obj.char_count === "number") chips.push(`提取字数：${obj.char_count} 字`);
    if (typeof obj.paragraph_count === "number" && obj.paragraph_count > 0) chips.push(`段落：${obj.paragraph_count} 段`);
    if (typeof obj.paragraphs === "number") chips.push(`提取段落：${obj.paragraphs} 段`);
    if (typeof obj.salvaged_paragraphs === "number") chips.push(`抢救段落：${obj.salvaged_paragraphs} 段`);
    if (typeof obj.salvaged_images === "number" && obj.salvaged_images > 0) chips.push(`抢救图片：${obj.salvaged_images} 张`);
    if (typeof obj.images_compressed === "number") chips.push(`优化图片：${obj.images_compressed} 张`);
    const removedComments = typeof obj.removed_comments === "number"
      ? obj.removed_comments
      : (Array.isArray(obj.removed_comment_files) || typeof obj.removed_comment_markers === "number")
        ? (Array.isArray(obj.removed_comment_files) ? obj.removed_comment_files.length : 0)
          + (typeof obj.removed_comment_markers === "number" ? obj.removed_comment_markers : 0)
        : null;
    if (removedComments !== null) chips.push(`清除批注：${removedComments} 项`);
    const scrubbedTotal = (typeof obj.scrubbed_core_fields === "number" ? obj.scrubbed_core_fields : 0)
      + (typeof obj.scrubbed_app_fields === "number" ? obj.scrubbed_app_fields : 0);
    if (typeof obj.scrubbed_core_fields === "number" || typeof obj.scrubbed_app_fields === "number") {
      chips.push(`脱敏属性：${scrubbedTotal} 项`);
    }
    if (typeof obj.renamed_count === "number") chips.push(`已重命名：${obj.renamed_count} 个`);
    if (Array.isArray(obj.items)) chips.push(`匹配文件：${obj.items.length} 个`);
    if (typeof obj.conflict_count === "number") {
      chips.push(obj.conflict_count > 0 ? `发现冲突：${obj.conflict_count} 处` : "无重名冲突");
    } else if (Array.isArray(obj.conflicts)) {
      chips.push(obj.conflicts.length > 0 ? `发现冲突：${obj.conflicts.length} 处` : "无重名冲突");
    }
    if (typeof obj.output_path === "string") outputPath = obj.output_path;
    else if (typeof obj.output === "string") outputPath = obj.output;
  }
  return { chips, outputPath };
}

/** 在指定结果容器中展示任务执行结果、耗时、质量体检卡片及打开路径按钮。 */
function showResult(boxId: string, ok: boolean, message: string, payload?: unknown, fallbackOutputPath?: string) {
  const box = $(boxId);
  box.className = `result-box show ${ok ? "ok" : "err"}`;
  box.innerHTML = "";

  // Completed 100% progress bar strip
  const barWrap = document.createElement("div");
  barWrap.className = "task-progress";
  barWrap.style.marginBottom = "10px";
  barWrap.style.background = "transparent";
  barWrap.style.border = "none";
  barWrap.style.padding = "0";
  barWrap.innerHTML = `
    <div class="task-progress-head">
      <span>${escapeHtml(message)}</span>
      <span class="task-progress-pct" style="color:${ok ? "var(--success)" : "var(--danger)"}">${ok ? "100%" : "中断"}</span>
    </div>
    <div class="task-progress-track">
      <div class="task-progress-fill ${ok ? "done" : "fail"}" style="width:100%"></div>
    </div>
  `;
  box.appendChild(barWrap);

  const { chips, outputPath } = buildHumanChips(payload);
  const finalOut = outputPath || fallbackOutputPath;

  if (chips.length > 0) {
    const chipRow = document.createElement("div");
    chipRow.className = "result-meta-chips";
    for (const text of chips) {
      const span = document.createElement("span");
      span.className = "result-chip";
      span.textContent = text;
      chipRow.appendChild(span);
    }
    box.appendChild(chipRow);
  }

  if (ok && payload && typeof payload === "object" && (payload as Record<string, unknown>).quality) {
    const q = (payload as Record<string, unknown>).quality as {
      score: number;
      grade: string;
      paragraph_count: number;
      table_count: number;
      image_count: number;
      textbox_count: number;
      char_retention_pct: number;
      fonts_detected?: string[];
      issues?: string[];
    };
    const qCard = document.createElement("div");
    qCard.className = "quality-card";
    const scoreCls = q.score >= 85 ? "good" : q.score >= 65 ? "warn" : "bad";
    const fontsText = q.fonts_detected && q.fonts_detected.length > 0
      ? `字体 ${q.fonts_detected.slice(0, 3).join(" / ")}`
      : "默认字体";
    const metricsLine = `段落 ${q.paragraph_count} · 表格 ${q.table_count} · 图片 ${q.image_count} · 文本保留 ${q.char_retention_pct}% · ${fontsText}`;
    const issuesHtml = q.issues && q.issues.length > 0
      ? `<ul class="quality-issues">${q.issues.map((i) => `<li>${escapeHtml(i)}</li>`).join("")}</ul>`
      : `<div class="quality-ok-note">✓ 未检测到页面溢出、乱码或明显内容缺失</div>`;
    qCard.innerHTML = `
      <div class="quality-head">
        <span>Folio 转换质量体检</span>
        <span class="quality-score ${scoreCls}">${escapeHtml(String(q.score))} 分 · ${escapeHtml(q.grade)}</span>
      </div>
      <div style="color:var(--text-muted);font-size:12px;">${escapeHtml(metricsLine)}</div>
      ${issuesHtml}
    `;
    if ((q as Record<string, unknown>).recommend_ocr === true) {
      const tip = document.createElement("div");
      tip.style.cssText = "margin-top:6px;font-size:12px;color:var(--text-muted);";
      tip.textContent = "提示：检测到疑似扫描件或复杂版面，可开启上方「深度优化（原生 ONNX OCR）」开关后重新转换。";
      qCard.appendChild(tip);
    }
    box.appendChild(qCard);
  }

  if (ok && payload && typeof payload === "object") {
    const obj = payload as Record<string, unknown>;
    if (typeof obj.text_preview === "string" && obj.text_preview.trim()) {
      const prevWrap = document.createElement("div");
      prevWrap.style.cssText = "margin-top:8px;padding:10px 12px;border-radius:8px;background:var(--surface-subtle);border:1px solid var(--border);";
      const prevHead = document.createElement("div");
      prevHead.style.cssText = "display:flex;justify-content:space-between;align-items:center;margin-bottom:6px;font-size:12px;color:var(--text-muted);";
      prevHead.innerHTML = `<span>OCR 文本预览</span>`;
      const copyBtn = document.createElement("button");
      copyBtn.type = "button";
      copyBtn.className = "btn btn-sm";
      copyBtn.textContent = "复制文本";
      const previewText = obj.text_preview;
      copyBtn.addEventListener("click", () => {
        void navigator.clipboard?.writeText(previewText).then(() => showToast("ok", "已复制识别文本"));
      });
      prevHead.appendChild(copyBtn);
      const pre = document.createElement("pre");
      pre.style.cssText = "margin:0;max-height:160px;overflow-y:auto;white-space:pre-wrap;word-break:break-word;font-size:12px;line-height:1.5;color:var(--text);font-family:inherit;";
      pre.textContent = previewText;
      prevWrap.appendChild(prevHead);
      prevWrap.appendChild(pre);
      box.appendChild(prevWrap);
    }
    if (Array.isArray(obj.items) && obj.items.length > 0 && typeof obj.items[0] === "object" && obj.items[0] !== null && "original_name" in (obj.items[0] as Record<string, unknown>)) {
      const listWrap = document.createElement("div");
      listWrap.style.cssText = "margin-top:8px;max-height:180px;overflow-y:auto;padding:8px 10px;border-radius:8px;background:var(--surface-subtle);border:1px solid var(--border);font-size:12px;display:flex;flex-direction:column;gap:4px;";
      const items = obj.items as Array<{ original_name: string; new_name: string; conflict?: unknown }>;
      for (const it of items.slice(0, 80)) {
        const row = document.createElement("div");
        row.style.cssText = "display:flex;justify-content:space-between;gap:8px;align-items:center;";
        const left = document.createElement("span");
        left.style.cssText = "color:var(--text-muted);overflow:hidden;text-overflow:ellipsis;white-space:nowrap;";
        left.textContent = `${it.original_name} → ${it.new_name}`;
        row.appendChild(left);
        if (it.conflict) {
          const badge = document.createElement("span");
          badge.className = "update-badge has-new";
          badge.textContent = "冲突";
          row.appendChild(badge);
        }
        listWrap.appendChild(row);
      }
      if (items.length > 80) {
        const more = document.createElement("div");
        more.style.cssText = "color:var(--text-muted);font-size:11px;margin-top:4px;";
        more.textContent = `… 仅展示前 80 条（共 ${items.length} 个文件）`;
        listWrap.appendChild(more);
      }
      box.appendChild(listWrap);
    }
  }

  if (ok && finalOut) {
    const pathRow = document.createElement("div");
    pathRow.className = "result-path-row";
    const pText = document.createElement("span");
    pText.className = "result-path-text";
    pText.title = finalOut;
    pText.textContent = `输出位置：${finalOut}`;
    const openBtn = document.createElement("button");
    openBtn.className = "btn btn-soft btn-sm";
    openBtn.type = "button";
    openBtn.textContent = "打开位置";
    openBtn.addEventListener("click", () => void openPath(finalOut));
    pathRow.appendChild(pText);
    pathRow.appendChild(openBtn);
    box.appendChild(pathRow);
  }
}

/** 将主题配置（含 system）解析为实际生效的 light 或 dark。 */
function resolveEffectiveTheme(mode: "system" | "light" | "dark"): "light" | "dark" {
  if (mode === "system") {
    return window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
  }
  return mode;
}

/** 应用浅色、深色或跟随系统主题样式。 */
function applyTheme(mode: "system" | "light" | "dark") {
  const effective = resolveEffectiveTheme(mode);
  document.documentElement.setAttribute("data-theme", effective);
  $("btn-toggle-theme").textContent = effective === "dark" ? "浅色" : "深色";
  setVal("set-theme", mode);
}

/** 切换主界面导航分区并同步侧边栏选中态与顶部标题。 */
function switchSection(section: string, tool?: string) {
  currentSection = section;
  document.querySelectorAll<HTMLButtonElement>(".nav-item").forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.section === section);
  });
  ["home", "pdf", "word", "convert", "history", "settings"].forEach((name) => {
    $(`section-${name}`).classList.toggle("hidden", name !== section);
  });
  $("main-area").classList.toggle("home-fit", section === "home");

  const meta = SECTION_META[section] ?? SECTION_META.home;
  $("page-title").textContent = meta.title;
  $("page-desc").textContent = meta.desc;

  if (tool) {
    activateToolTab(section, tool);
  } else if (["pdf", "word", "convert"].includes(section)) {
    const activeTab = $(`section-${section}`).querySelector<HTMLButtonElement>(".tab-btn.active");
    if (activeTab?.dataset.tool) currentTool = activeTab.dataset.tool;
  }

  if (section === "history") {
    void loadHistoryUI();
  } else if (section === "settings") {
    void loadSettingsUI();
  }
}

/** 执行 `activateToolTab` 内部处理逻辑（所属模块：`main`）。 */
function activateToolTab(group: string, tool: string) {
  const section = $(`section-${group}`);
  // 重复点击当前已激活标签（或再次跳转同一工具）时直接返回：
  // 结果框为分组共享元素，无条件清空会把刚完成任务的结果与「打开位置」按钮一并抹掉。
  const activeBtn = section.querySelector<HTMLButtonElement>(".tab-btn.active");
  if (currentTool === tool && activeBtn?.dataset.tool === tool) {
    return;
  }
  currentTool = tool;
  section.querySelectorAll<HTMLButtonElement>(".tab-btn").forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.tool === tool);
  });
  section.querySelectorAll<HTMLElement>(".tool-panel").forEach((panel) => {
    panel.classList.toggle("hidden", panel.id !== `panel-${tool}`);
  });
  // 切换同分组工具标签时清空并隐藏上一个工具的残留结果框
  const resBox = document.getElementById(`result-${group}`);
  if (resBox) {
    resBox.className = "result-box";
    resBox.innerHTML = "";
  }
}

/** 合并文件路径列表，按 Windows 大小写不敏感规则去重并保持插入顺序（`a.pdf` 与 `A.PDF` 视为同一路径）。 */
function mergeUniquePaths(existing: string[], added: string[]): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const p of [...existing, ...added]) {
    const key = p.trim().toLowerCase();
    if (!key || seen.has(key)) continue;
    seen.add(key);
    out.push(p);
  }
  return out;
}

/** 执行 `applyDroppedPaths` 内部处理逻辑（所属模块：`main`）。 */
function applyDroppedPaths(paths: string[]) {
  if (paths.length === 0) return;
  if (currentSection === "home" || currentSection === "history" || currentSection === "settings") {
    const first = paths[0].toLowerCase();
    if (first.endsWith(".docx")) {
      switchSection("word", "docx-replace");
    } else if (first.endsWith(".ofd")) {
      switchSection("convert", "ofd-to-pdf");
    } else if (first.endsWith(".pdf")) {
      switchSection("pdf", paths.length > 1 ? "pdf-merge" : "pdf-compress");
    } else if (/\.(png|jpe?g|bmp|webp)$/i.test(first)) {
      switchSection("convert", "image-ocr");
    } else {
      switchSection("convert", "batch-rename");
    }
  }

  const toolInputMap: Record<string, { id: string; multi?: boolean }> = {
    "pdf-merge": { id: "pdf-merge-inputs", multi: true },
    "pdf-split": { id: "pdf-split-input" },
    "pdf-compress": { id: "pdf-compress-input" },
    "pdf-watermark": { id: "pdf-wm-input" },
    "pdf-searchable": { id: "pdf-search-input" },
    "docx-replace": { id: "docx-rep-input" },
    "docx-clean": { id: "docx-clean-input" },
    "docx-slim": { id: "docx-slim-input" },
    "docx-repair": { id: "docx-repair-input" },
    "pdf-to-docx": { id: "conv-p2w-input" },
    "pdf-to-images": { id: "conv-p2i-input" },
    "pdf-to-md": { id: "conv-p2m-input" },
    "ofd-to-pdf": { id: "conv-ofd-input" },
    "image-ocr": { id: "conv-img-ocr-inputs", multi: true },
    "batch-rename": { id: "rename-dir" },
  };

  const target = toolInputMap[currentTool];
  if (!target) return;

  // 拖入文件类型与当前工具不匹配时明确拒绝，避免错误数据进入处理链产生误导性报错。
  const toolAllowedExts: Record<string, string[]> = {
    "pdf-merge": ["pdf"],
    "pdf-split": ["pdf"],
    "pdf-compress": ["pdf"],
    "pdf-watermark": ["pdf"],
    "pdf-searchable": ["pdf"],
    "docx-replace": ["docx"],
    "docx-clean": ["docx"],
    "docx-slim": ["docx"],
    "docx-repair": ["docx"],
    "pdf-to-docx": ["pdf"],
    "pdf-to-images": ["pdf"],
    "pdf-to-md": ["pdf"],
    "ofd-to-pdf": ["ofd"],
    "image-ocr": ["png", "jpg", "jpeg", "bmp", "webp"],
  };
  const allowed = toolAllowedExts[currentTool];
  if (allowed && !paths.every((p) => allowed.some((ext) => p.toLowerCase().endsWith(`.${ext}`)))) {
    showToast("err", `当前工具仅支持 ${allowed.map((e) => `.${e}`).join(" / ")} 文件`);
    return;
  }

  if (target.multi) {
    const existing = val(target.id).split(/\r?\n/).filter(Boolean);
    const merged = mergeUniquePaths(existing, paths);
    setVal(target.id, merged.join("\n"));
    autoFillOutputForInput(target.id, merged[0]);
  } else {
    setVal(target.id, paths[0]);
    autoFillOutputForInput(target.id, paths[0]);
  }
}

let cachedExternalEngines: string[] | null = null;
let cachedX2tValid: boolean | null = null;

/** 渲染首页与设置页的文档转换引擎就绪状态卡片。 */
function renderEngineCards(availExternal: string[] | null, x2tValid: boolean | null) {
  cachedExternalEngines = availExternal;
  cachedX2tValid = x2tValid;

  const list = $("engine-list");
  list.innerHTML = "";

  const x2tBadge =
    x2tValid === true ? "已安装 · 完整" : "按需自动下载（约 47.5 MB）";

  const extBadge =
    availExternal === null
      ? "按需检测"
      : availExternal.length > 0
        ? `可用：${availExternal.join("/")}`
        : "按需可选";

  const extDetail =
    availExternal === null
      ? "点击「重新探测」检测本机 Office / WPS / LibreOffice（启动不扫描）。"
      : availExternal.length > 0
        ? "复杂 Word/PDF 互转自动优先调用本机已安装的 Office / WPS / LibreOffice。"
        : "未检测到 WPS/Office/LibreOffice，不影响内置核心使用。";

  const cards = [
    {
      name: "内置 Rust 核心引擎",
      badge: "已内置 · 就绪",
      active: true,
      detail: "PDF 合并/拆分/压缩/水印、Word 替换/脱敏/瘦身/修复、OFD 转 PDF 零依赖运行。",
    },
    {
      name: "ONLYOFFICE x2t 全能引擎",
      badge: x2tBadge,
      active: x2tValid === true,
      detail:
        x2tValid === true
          ? "已缓存至插件目录，离线支持高保真 PDF 转 Word、OFD 转 PDF 与 PDF 转高清图片。"
          : "单一按需下载插件，解锁高保真 PDF 转 Word / OFD / 转图，可在「设置」中自定义路径。",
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
        <span>${escapeHtml(c.name)}</span>
        <span class="update-badge" style="${c.active ? "" : "background:var(--surface-hover);color:var(--text-muted);"}">${escapeHtml(c.badge)}</span>
      </div>
      <div class="engine-detail">${escapeHtml(c.detail)}</div>
    `;
    list.appendChild(item);
  }
}

let isDetectingEngines = false;
let lastDetectAt = 0;

/** 探测本机可用外部转换引擎与 ONLYOFFICE x2t 状态并刷新界面。 */
async function refreshEngines(force = true) {
  const now = Date.now();
  const btn = document.getElementById("btn-refresh-engines") as HTMLButtonElement | null;
  if (isDetectingEngines || (force && now - lastDetectAt < 3000)) {
    return;
  }
  isDetectingEngines = true;
  lastDetectAt = now;

  if (btn) {
    btn.disabled = true;
    btn.textContent = "检测中…";
  }

  try {
    const [external, plugins] = await Promise.all([detectEngines(force), getPluginStatus()]);
    const availExternal = external.filter((e) => e.available).map((e) => e.engine);
    const x2tValid = plugins.some((p) => p.id === "x2t" && p.valid);
    renderEngineCards(availExternal, x2tValid);
    showToast("ok", x2tValid ? "引擎探测完成，内置核心与 ONLYOFFICE x2t 均已就绪" : "引擎探测完成，内置核心已就绪");
  } catch {
    showToast("err", "引擎探测失败，请稍后重试");
  } finally {
    isDetectingEngines = false;
    // 3-second cooldown throttle to prevent rapid repeated clicking
    if (btn) {
      let remain = 3;
      btn.textContent = `已检测 (${remain}s)`;
      const cd = window.setInterval(() => {
        remain -= 1;
        if (remain <= 0) {
          window.clearInterval(cd);
          btn.disabled = false;
          btn.textContent = "重新探测";
        } else {
          btn.textContent = `已检测 (${remain}s)`;
        }
      }, 1000);
    }
  }
}

/** 根据最新检查结果更新侧边栏版本更新角标。 */
function updateSidebarUpdateUI(info: UpdateCheckResult | null) {
  const badge = $("sidebar-update-badge");
  if (info && info.has_update) {
    badge.textContent = `新版 v${info.latest_version}`;
    badge.classList.remove("hidden");
    badge.classList.add("has-new");
  } else {
    badge.textContent = "";
    badge.classList.add("hidden");
    badge.classList.remove("has-new");
  }
}

/** 将 Release 更新说明中的 Markdown 标题、列表与行内代码安全渲染为 HTML。 */
function renderMarkdownNotesHtml(md: string): string {
  const lines = md.split(/\r?\n/);
  let html = "";
  let inList = false;
  const fmt = (t: string) =>
    t
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/\*\*(.+?)\*\*/g, "<strong>$1</strong>")
      .replace(/`([^`]+)`/g, '<span class="rn-code">$1</span>');
  for (const raw of lines) {
    const line = raw.trim();
    if (!line) continue;
    if (line.startsWith("### ") || line.startsWith("## ")) {
      if (inList) { html += "</ul>"; inList = false; }
      html += `<div class="rn-section-title">${fmt(line.replace(/^#{2,3}\s+/, ""))}</div>`;
    } else if (line.startsWith("- ") || line.startsWith("* ")) {
      if (!inList) { html += '<ul class="rn-list">'; inList = true; }
      html += `<li>${fmt(line.slice(2))}</li>`;
    } else {
      if (inList) { html += "</ul>"; inList = false; }
      html += `<p style="margin:4px 0;">${fmt(line)}</p>`;
    }
  }
  if (inList) html += "</ul>";
  return html;
}

/** 更新弹窗内状态提示横幅的显隐与文案。 */
function setUpdateModalBanner(kind: "none" | "ok" | "err", text = "") {
  const banner = document.getElementById("update-modal-status");
  const label = document.getElementById("update-modal-status-text");
  if (!banner || !label) return;
  if (kind === "none") {
    banner.className = "update-status-banner";
    label.textContent = "";
  } else {
    banner.className = `update-status-banner show ${kind}`;
    label.textContent = text;
  }
}

/** 填充新版本号、下载源、包体积与更新日志并打开更新弹窗。 */
function openUpdateModal(info: UpdateCheckResult) {
  const modal = document.getElementById("update-modal");
  if (!modal) return;
  const sizeText = info.asset_size_bytes
    ? `${(info.asset_size_bytes / 1048576).toFixed(2)} MB`
    : "~3.7 MB";
  $("update-modal-title").textContent = `发现新版本 Folio v${info.latest_version}`;
  const verPill = document.getElementById("update-modal-ver-pill");
  if (verPill) verPill.textContent = `v${info.current_version} → v${info.latest_version}`;
  const srcPill = document.getElementById("update-modal-source-pill");
  if (srcPill) srcPill.textContent = info.source_used || "自动优选高速源";
  const sizeEl = document.getElementById("update-modal-size");
  if (sizeEl) sizeEl.textContent = sizeText;
  $("update-modal-notes").innerHTML = renderMarkdownNotesHtml(
    info.release_notes || info.release_name || "包含功能优化与问题修复。"
  );
  setUpdateModalBanner("none");
  modal.classList.add("open");
}

/** 同步设置页「检查更新 / 立即更新」单一操作按钮状态。 */
function syncUpdateActionButton(info: UpdateCheckResult | null) {
  const btn = $("btn-check-update-now") as HTMLButtonElement;
  btn.disabled = false;
  if (info && info.has_update) {
    btn.classList.add("btn-primary");
    btn.dataset.mode = "update";
    btn.textContent = `立即更新 v${info.latest_version}`;
  } else {
    btn.classList.remove("btn-primary");
    btn.dataset.mode = "check";
    btn.textContent = "检查更新";
  }
}

/** 清除更新检查的退避定时器，避免手动检查成功后残留重试把退避序列重置。 */
function clearUpdateRetryTimer() {
  if (updateRetryTimer !== null) {
    window.clearTimeout(updateRetryTimer);
    updateRetryTimer = null;
  }
}

/** 按 15s → 60s → 180s 退避安排下一次静默更新检查，异常时也保持退避链。 */
function scheduleUpdateRetry() {
  if (updateRetryCount >= UPDATE_RETRY_DELAYS_MS.length) return;
  const delay = UPDATE_RETRY_DELAYS_MS[updateRetryCount];
  updateRetryCount += 1;
  clearUpdateRetryTimer();
  updateRetryTimer = window.setTimeout(() => {
    updateRetryTimer = null;
    void runCheckUpdates(true);
  }, delay);
}

/** 检查 GitHub/Gitee 最新版本并在发现新版时弹出更新对话框。 */
async function runCheckUpdates(silent = false) {
  const btn = $("btn-check-update-now") as HTMLButtonElement;
  btn.disabled = true;
  btn.textContent = "检查中…";

  try {
    const res = await checkForUpdates();
    if (!res.ok || !res.data) {
      // 失败时保留已知的更新态（latestUpdateInfo），避免已知有新版却因一次网络失败
      // 丢失「立即更新」入口与侧栏角标；首次检查失败时 latestUpdateInfo 为 null，行为不变。
      updateSidebarUpdateUI(latestUpdateInfo);
      syncUpdateActionButton(latestUpdateInfo);
      if (!silent) {
        showToast("err", res.error ?? "检查更新失败");
      } else {
        scheduleUpdateRetry();
      }
      return;
    }

    clearUpdateRetryTimer();
    updateRetryCount = 0;
    const info = res.data;
    latestUpdateInfo = info;
    $("upd-current").textContent = `v${info.current_version}`;
    $("upd-latest").textContent = `v${info.latest_version}`;
    $("upd-notes").textContent =
      `[来源：${info.source_used || "官方源"}]\n` +
      (info.release_notes || info.release_name || "无更新说明");

    updateSidebarUpdateUI(info);
    syncUpdateActionButton(info);

    if (info.has_update) {
      openUpdateModal(info);
    } else if (!silent) {
      showToast("ok", `当前 v${info.current_version} 已是最新版本`);
    }
  } catch {
    syncUpdateActionButton(latestUpdateInfo);
    if (silent) scheduleUpdateRetry();
  }
}

/** 触发后台拉取更新包并执行静默热替换升级流程。 */
async function runPullUpdate() {
  if (!latestUpdateInfo) return;
  if (!latestUpdateInfo.asset_download_url || !latestUpdateInfo.asset_name) {
    if (latestUpdateInfo.release_url) {
      window.open(latestUpdateInfo.release_url, "_blank");
    }
    return;
  }

  const btn = $("btn-check-update-now") as HTMLButtonElement;
  const modalBtn = document.getElementById("btn-update-modal-install") as HTMLButtonElement | null;
  btn.disabled = true;
  btn.textContent = "正在更新…";
  if (modalBtn) {
    modalBtn.disabled = true;
    modalBtn.textContent = "正在下载并更新…";
  }

  let updateInProgress = false;
  try {
    const res = await pullUpdate(
      latestUpdateInfo.asset_download_url,
      latestUpdateInfo.asset_name,
      true
    );
    if (res.ok && res.data) {
      updateInProgress = true;
      document.getElementById("update-modal")?.classList.remove("open");
      const mb = (res.data.bytes_written / 1048576).toFixed(2);
      showToast(
        "ok",
        res.data.silent_inplace
          ? `更新包已就绪（${mb} MB），软件将自动退出、静默替换并重新打开…`
          : `安装包已下载完成（${mb} MB），正在自动安装…`,
        4500
      );
    } else {
      const errMsg = res.error ?? "拉取更新失败";
      setUpdateModalBanner("err", `${errMsg}，请稍后点击「立即更新」重试。`);
      showToast("err", errMsg);
    }
  } finally {
    // 下载成功后热替换流程已接管，保持按钮禁用，避免重复拉取。
    if (!updateInProgress) {
      syncUpdateActionButton(latestUpdateInfo);
      if (modalBtn) {
        modalBtn.disabled = false;
        modalBtn.textContent = "立即更新";
      }
    }
  }
}

/** 加载并渲染本地历史转换记录列表。 */
async function loadHistoryUI() {
  const list = $("history-list");
  let records: Awaited<ReturnType<typeof getHistory>> = [];
  try {
    records = await getHistory();
  } catch {
    // IPC 异常时降级为空列表，避免未捕获 rejection 中断历史页渲染
  }
  list.innerHTML = "";
  if (records.length === 0) {
    list.innerHTML = `<div class="field-hint" style="padding:20px 0;text-align:center;">暂无转换记录，执行任意 PDF / Word / 转换任务后将自动保存在本地。</div>`;
    return;
  }

  for (const r of records) {
    const item = document.createElement("div");
    item.className = "history-item";

    const meta = document.createElement("div");
    meta.className = "history-meta";

    const head = document.createElement("div");
    head.className = "history-head";

    const titleEl = document.createElement("span");
    titleEl.className = "history-title";
    titleEl.textContent = r.tool_label;
    head.appendChild(titleEl);

    const badgeEl = document.createElement("span");
    badgeEl.className = r.success ? "history-badge-ok" : "history-badge-err";
    badgeEl.textContent = r.success ? "成功" : "失败";
    head.appendChild(badgeEl);

    const timeEl = document.createElement("span");
    timeEl.className = "history-time";
    timeEl.textContent = `${r.timestamp} · ${r.duration_ms} ms`;
    head.appendChild(timeEl);
    meta.appendChild(head);

    const summaryEl = document.createElement("div");
    summaryEl.className = "history-path";
    summaryEl.textContent = r.summary;
    meta.appendChild(summaryEl);

    if (r.output) {
      const outEl = document.createElement("div");
      outEl.className = "history-time";
      outEl.textContent = `输出：${r.output}`;
      meta.appendChild(outEl);
    }
    item.appendChild(meta);

    if (r.output) {
      const openBtn = document.createElement("button");
      openBtn.className = "btn btn-sm";
      openBtn.type = "button";
      openBtn.textContent = "打开位置";
      openBtn.addEventListener("click", () => void openPath(r.output));
      item.appendChild(openBtn);
    }
    list.appendChild(item);
  }
}

const activePluginDownloads = new Map<string, PluginProgressEvent>();
let pluginProgressSubscribed = false;

/** 执行 `formatPluginBtnProgress` 内部处理逻辑（所属模块：`main`）。 */
function formatPluginBtnProgress(ev: PluginProgressEvent): { pct: number; text: string } {
  const pct = Math.max(0, Math.min(100, Math.round(ev.percent)));
  const text =
    ev.phase === "extracting"
      ? `解压校验 ${pct}%`
      : ev.phase === "done"
        ? "完成 100%"
        : ev.phase === "connecting"
          ? `连接中 ${pct}%`
          : `下载中 ${pct}%`;
  return { pct, text };
}

/** 将指定插件的实时下载/解压百分比同步到按钮内嵌进度条。 */
function applyPluginProgressToDOM(ev: PluginProgressEvent) {
  const btn = document.querySelector<HTMLButtonElement>(`button[data-plugin-dl="${ev.id}"]`);
  if (!btn) return;
  const fillEl = btn.querySelector(".btn-prog-fill") as HTMLElement | null;
  const labelEl = btn.querySelector(".btn-prog-label") as HTMLElement | null;
  const { pct, text } = formatPluginBtnProgress(ev);
  btn.disabled = true;
  if (fillEl) fillEl.style.width = `${pct}%`;
  if (labelEl) labelEl.textContent = text;
}

/** 执行 `ensurePluginProgressListener` 内部处理逻辑（所属模块：`main`）。 */
async function ensurePluginProgressListener() {
  if (pluginProgressSubscribed) return;
  pluginProgressSubscribed = true;
  try {
    await subscribePluginProgress((ev: PluginProgressEvent) => {
      if (ev.phase === "done") {
        activePluginDownloads.delete(ev.id);
        applyPluginProgressToDOM(ev);
        const settingsEl = document.getElementById("section-settings");
        if (settingsEl && !settingsEl.classList.contains("hidden")) {
          void renderPluginManager();
        }
        return;
      }
      activePluginDownloads.set(ev.id, ev);
      applyPluginProgressToDOM(ev);
    });
  } catch {
    // 订阅失败时复位标志，让下一次 renderPluginManager 能重新订阅（避免进度条静默失效）
    pluginProgressSubscribed = false;
  }
}

let pluginRenderSeq = 0;

/** 渲染设置页按需插件管理列表（支持多插件并发下载与状态恢复）。 */
async function renderPluginManager() {
  void ensurePluginProgressListener();
  const seq = ++pluginRenderSeq;
  const container = $("plugin-manager-list");
  const plugins = await getPluginStatus();
  if (seq !== pluginRenderSeq) return;
  container.innerHTML = "";

  for (const p of plugins) {
    const row = document.createElement("div");
    row.className = "setting-row";
    const sizeText = p.size_bytes > 0 ? `${(p.size_bytes / 1048576).toFixed(2)} MB` : `约 ${p.approx_size_mb} MB`;
    const statusText = p.valid
      ? `已安装且完整（${sizeText}）`
      : p.installed
        ? "文件不完整，建议重新下载"
        : `未安装（${sizeText}）`;

    const info = document.createElement("div");
    info.className = "setting-info";
    info.innerHTML = `
      <div class="setting-label">${escapeHtml(p.name)} <span class="update-badge" style="margin-left:6px;${p.valid ? "" : "background:var(--surface-hover);color:var(--text-muted);"}">${escapeHtml(statusText)}</span></div>
      <div class="setting-desc">${p.detail ? `${escapeHtml(p.detail)} · ` : ""}${escapeHtml(p.path)}</div>
    `;

    const actions = document.createElement("div");
    actions.style.display = "flex";
    actions.style.gap = "8px";

    const rawPhase = p.progress_phase;
    const safePhase: PluginProgressEvent["phase"] =
      rawPhase === "connecting" || rawPhase === "downloading" || rawPhase === "extracting" || rawPhase === "done"
        ? rawPhase
        : "downloading";
    const liveEv: PluginProgressEvent | undefined = activePluginDownloads.get(p.id) ?? (
      p.downloading
        ? { id: p.id, phase: safePhase, percent: p.progress_percent || 5, downloaded_bytes: 0, total_bytes: 0 }
        : undefined
    );
    if (liveEv) {
      activePluginDownloads.set(p.id, liveEv);
    }

    const dlBtn = document.createElement("button");
    dlBtn.className = "btn btn-primary btn-sm btn-prog";
    dlBtn.type = "button";
    dlBtn.dataset.pluginDl = p.id;
    const initFill = liveEv ? `${Math.max(2, Math.round(liveEv.percent))}%` : "0%";
    const initLabel = liveEv ? formatPluginBtnProgress(liveEv).text : (p.valid ? "重新下载" : "下载插件");
    dlBtn.disabled = Boolean(liveEv);
    dlBtn.innerHTML = `<span class="btn-prog-fill" style="width:${initFill};"></span><span class="btn-prog-label">${escapeHtml(initLabel)}</span>`;

    dlBtn.addEventListener("click", async () => {
      if (activePluginDownloads.has(p.id)) {
        return showToast("info", "插件下载中…", 2000);
      }
      const startEv: PluginProgressEvent = { id: p.id, phase: "connecting", percent: 2, downloaded_bytes: 0, total_bytes: 0 };
      activePluginDownloads.set(p.id, startEv);
      applyPluginProgressToDOM(startEv);
      showToast("info", "插件下载中…", 3500);
      try {
        const res = await installPlugin(p.id);
        activePluginDownloads.delete(p.id);
        if (res.ok) {
          showToast("ok", `${p.name} 下载并校验完成`);
          if (p.id === "x2t") renderEngineCards(cachedExternalEngines, true);
        } else {
          showToast("err", res.error ?? "下载失败");
        }
      } catch {
        activePluginDownloads.delete(p.id);
        showToast("err", "下载异常中断，请重试");
      }
      await renderPluginManager();
    });
    actions.appendChild(dlBtn);

    if (p.installed) {
      const delBtn = document.createElement("button");
      delBtn.className = "btn btn-sm btn-danger-outline";
      delBtn.type = "button";
      delBtn.textContent = "删除";
      delBtn.addEventListener("click", async () => {
        delBtn.disabled = true;
        try {
          const res = await deletePlugin(p.id);
          if (res.ok) {
            showToast("ok", `已删除 ${p.name}，释放本地空间`);
            if (p.id === "x2t") {
              renderEngineCards(cachedExternalEngines, false);
            }
          } else {
            showToast("err", res.error ?? "删除失败");
          }
        } catch {
          showToast("err", "删除插件异常，请重试");
        } finally {
          delBtn.disabled = false;
          await renderPluginManager();
        }
      });
      actions.appendChild(delBtn);
    }

    row.appendChild(info);
    row.appendChild(actions);
    container.appendChild(row);
  }
}

/** 从后端加载用户设置、硬件画像与最近运行日志并回填到设置界面。 */
async function loadSettingsUI() {
  currentSettings = await getSettings();
  setVal("set-theme", currentSettings.theme);
  setVal("set-pp-device", currentSettings.pp_device || "auto");
  setVal("conv-p2w-pp-device", currentSettings.pp_device || "auto");
  void getHardwareProfile()
    .then((hw) => {
      const badge = document.getElementById("hw-profile-badge");
      const desc = document.getElementById("hw-profile-desc");
      if (badge) {
        const gpuBadge = hw.has_nvidia_gpu ? " · DirectML GPU ✓" : " · DirectML / CPU";
        badge.textContent = `硬件画像（${hw.cpu_cores}核 / ${hw.total_ram_gb}GB${gpuBadge}）`;
      }
      if (desc) desc.textContent = hw.reason;
    })
    .catch(() => {});
  setVal("set-close-action", currentSettings.close_action);
  setVal("set-gitee-repo", currentSettings.gitee_repo);
  setVal("set-plugin-dir", currentSettings.plugin_dir || currentAppInfo?.default_plugin_dir || "");
  const activeLogDir = currentSettings.log_dir || currentAppInfo?.default_logs_dir || currentAppInfo?.logs_dir || "<安装目录>\\logs";
  setVal("set-log-dir", activeLogDir);
  const splashEl = document.getElementById("set-enable-splash") as HTMLInputElement | null;
  if (splashEl) splashEl.checked = currentSettings.enable_splash !== false;
  ($("set-cn-mirror") as HTMLInputElement).checked = currentSettings.use_cn_mirror;
  { const _el = document.getElementById("set-auto-update") as HTMLInputElement | null; if (_el) _el.checked = currentSettings.auto_check_updates; }
  $("set-logs-dir").textContent = `当前日志目录：${activeLogDir}`;
  await renderPluginManager();
  try {
    $("log-viewer").textContent = await getRecentLogs(120);
  } catch {
    $("log-viewer").textContent = "暂无日志";
  }
}

/** 同一时刻仅允许一个任务订阅全局进度事件：convert/plugin 事件为全局广播且无任务标识，
 *  跨容器并发任务会互相串台阶段文案，故只有最先开始的任务获得订阅，其余任务保持初始进度。 */
let liveProgressOwnerActive = false;

/** 订阅后端真实 OCR/插件进度事件并驱动进度条，避免假定时器卡死在 88%。 */
async function runWithLiveProgress<T>(
  boxId: string,
  initLabel: string,
  fn: () => Promise<T>
): Promise<T> {
  let curPct = 5;
  let curLabel = initLabel;
  let convStarted = false;
  let finished = false;
  showTaskProgress(boxId, curLabel, curPct);

  const ownsLiveProgress = !liveProgressOwnerActive;
  liveProgressOwnerActive = true;
  let unlistenConv: (() => void) | null = null;
  let unlistenDl: (() => void) | null = null;
  try {
    if (ownsLiveProgress) {
      unlistenConv = await subscribeConvertProgress((ev) => {
        if (finished) return;
        convStarted = true;
        curPct = Math.max(curPct, Math.min(99, ev.percent));
        if (ev.message) curLabel = ev.message;
        showTaskProgress(boxId, curLabel, curPct);
      });
      unlistenDl = await subscribePluginProgress((ev) => {
        if (finished) return;
        // x2t 按需下载/解压发生在「第 1 步」convert-progress 之后，
        // 需放行 x2t 事件，避免进度条在主转换文案上停滞数十秒看似假死。
        if (ev.id === "x2t") {
          if (ev.phase === "done") {
            curPct = Math.max(curPct, 12);
            curLabel = "ONLYOFFICE x2t 引擎已就绪…";
          } else if (ev.phase === "extracting") {
            curPct = Math.max(curPct, Math.min(11, Math.max(3, Math.round(ev.percent * 0.11))));
            curLabel = `正在解压并校验 ONLYOFFICE x2t 引擎 (${ev.percent}%)…`;
          } else {
            curPct = Math.max(curPct, Math.min(11, Math.max(3, Math.round(ev.percent * 0.11))));
            curLabel = `正在按需下载 ONLYOFFICE x2t 引擎 (${ev.percent}%)…`;
          }
          showTaskProgress(boxId, curLabel, curPct);
          return;
        }
        if (convStarted || ev.id !== "native-ocr") return;
        if (ev.phase === "done") {
          curPct = Math.max(curPct, 12);
          curLabel = "原生 ONNX OCR 插件已就绪，正在初始化推理引擎…";
        } else if (ev.phase === "extracting") {
          curPct = Math.max(curPct, Math.min(45, Math.round(ev.percent * 0.45)));
          curLabel = `正在解压并校验原生 ONNX OCR 引擎 (${ev.percent}%)…`;
        } else {
          curPct = Math.max(curPct, Math.min(40, Math.round(ev.percent * 0.4)));
          curLabel = `正在按需下载原生 ONNX OCR 引擎 (${ev.percent}%)…`;
        }
        showTaskProgress(boxId, curLabel, curPct);
      });
    }
    return await fn();
  } finally {
    finished = true;
    // 仅订阅所有者复位标志：非 owner 任务先结束时不能提前释放互斥，
    // 否则 owner 仍在运行的新任务会再次订阅，两个监听同时收全局事件串台。
    if (ownsLiveProgress) liveProgressOwnerActive = false;
    if (unlistenConv) unlistenConv();
    if (unlistenDl) unlistenDl();
  }
}

/** 以统一加载进度条包装常规异步转换任务调用。 */
async function runWithProgress<T>(
  boxId: string,
  runningLabel: string,
  fn: () => Promise<IpcResponse<T>>
): Promise<IpcResponse<T>> {
  showTaskProgress(boxId, runningLabel, 25, "running");
  let pct = 25;
  const iv = window.setInterval(() => {
    pct = Math.min(88, pct + 14);
    showTaskProgress(boxId, runningLabel, pct, "running");
    if (pct >= 88) {
      window.clearInterval(iv);
    }
  }, 180);
  try {
    return await fn();
  } finally {
    window.clearInterval(iv);
  }
}

/** 执行 `runTool` 内部处理逻辑（所属模块：`main`）。 */
async function runTool(action: string) {
  if (action === "pdf-merge") {
    const inputs = val("pdf-merge-inputs").split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
    const output = val("pdf-merge-output");
    if (inputs.length < 2 || !output) {
      return showToast("err", "请先选择至少 2 个 PDF 文件并确认输出路径");
    }
    const res = await runWithProgress("result-pdf", "正在合并 PDF 文档…", () => callIpc<number>("cmd_merge_pdfs", { inputs, output }));
    return showResult("result-pdf", res.ok, res.ok ? (typeof res.data === "number" ? `合并完成 · 共 ${res.data} 页` : "PDF 合并完成") : (res.error ?? "执行失败"), res.data, output);
  }

  if (action === "pdf-split") {
    const input = val("pdf-split-input");
    const ranges_spec = val("pdf-split-ranges");
    const output_dir = val("pdf-split-outdir");
    const prefix = val("pdf-split-prefix") || "part";
    if (!input || !ranges_spec || !output_dir) {
      return showToast("err", "请先选择源 PDF、页码范围与输出文件夹");
    }
    const res = await runWithProgress("result-pdf", "正在按页码范围拆分 PDF…", () =>
      callIpc<string[]>("cmd_split_pdf_ranges", { input, ranges_spec, output_dir, prefix })
    );
    return showResult("result-pdf", res.ok, res.ok ? "拆分完成" : (res.error ?? "执行失败"), res.data);
  }

  if (action === "pdf-compress") {
    const input = val("pdf-compress-input");
    const output = val("pdf-compress-output");
    if (!input || !output) return showToast("err", "请先选择源 PDF 文件");
    const res = await runWithProgress("result-pdf", "正在重压缩 PDF 内容流…", () => callIpc("cmd_compress_pdf", { input, output }));
    return showResult("result-pdf", res.ok, res.ok ? "PDF 压缩完成" : (res.error ?? "执行失败"), res.data, output);
  }

  if (action === "pdf-watermark") {
    const input = val("pdf-wm-input");
    const output = val("pdf-wm-output");
    const text = val("pdf-wm-text");
    const opacity = Number(val("pdf-wm-opacity") || "0.25");
    if (!input || !output || !text) return showToast("err", "请先选择源 PDF 并填写水印文字");
    const res = await runWithProgress("result-pdf", "正在写入防篡改水印…", () => callIpc("cmd_add_watermark", { input, output, text, opacity }));
    return showResult("result-pdf", res.ok, res.ok ? "水印添加完成" : (res.error ?? "执行失败"), res.data, output);
  }

  if (action === "docx-replace") {
    const input = val("docx-rep-input");
    const output = val("docx-rep-output");
    const find = val("docx-rep-find");
    const replace = val("docx-rep-replace");
    if (!input || !output || !find) return showToast("err", "请先选择源 Word 文档并填写查找文本");
    const res = await runWithProgress("result-word", "正在执行 Word 无损替换…", () => callIpc("cmd_replace_docx", { input, output, rules: [[find, replace]], use_regex: false }));
    return showResult("result-word", res.ok, res.ok ? "Word 无损替换完成" : (res.error ?? "执行失败"), res.data, output);
  }

  if (action === "docx-clean") {
    const input = val("docx-clean-input");
    const output = val("docx-clean-output");
    if (!input || !output) return showToast("err", "请先选择源 Word 文档");
    const res = await runWithProgress("result-word", "正在清理敏感元数据与批注…", () => callIpc("cmd_clean_docx", { input, output }));
    return showResult("result-word", res.ok, res.ok ? "Word 脱敏清理完成" : (res.error ?? "执行失败"), res.data, output);
  }

  if (action === "docx-slim") {
    const input = val("docx-slim-input");
    const output = val("docx-slim-output");
    if (!input || !output) return showToast("err", "请先选择源 Word 文档");
    const res = await runWithProgress("result-word", "正在压缩 Word 内嵌图片…", () => callIpc("cmd_slim_docx", { input, output }));
    return showResult("result-word", res.ok, res.ok ? "Word 文档瘦身完成" : (res.error ?? "执行失败"), res.data, output);
  }

  if (action === "docx-repair") {
    const input = val("docx-repair-input");
    const output = val("docx-repair-output");
    if (!input || !output) return showToast("err", "请先选择需要修复的 Word 文档");
    const res = await runWithProgress("result-word", "正在重建修复 Word 归档…", () => callIpc("cmd_repair_docx", { input, output }));
    return showResult("result-word", res.ok, res.ok ? "Word 损坏修复完成" : (res.error ?? "执行失败"), res.data, output);
  }

  if (action === "pdf-to-docx") {
    const input = val("conv-p2w-input");
    const output = val("conv-p2w-output");
    if (!input || !output) return showToast("err", "请先选择源 PDF 文件");
    const selectedEngine = val("conv-p2w-engine") || "auto";
    const use_native_ocr = (document.getElementById("conv-p2w-use-pp") as HTMLInputElement | null)?.checked ?? false;
    if (!use_native_ocr) {
      const engLabel = selectedEngine === "word_com" ? "本机 Microsoft Word" : selectedEngine === "libreoffice" ? "LibreOffice" : "ONLYOFFICE x2t";
      const res = await runWithProgress("result-convert", `正在通过 ${engLabel} 转换为 Word 并执行无损版面修整…`, () =>
        callIpc("cmd_pdf_to_docx", { input, output, engine: selectedEngine, use_native_ocr: false })
      );
      return showResult("result-convert", res.ok, res.ok ? "PDF 转 Word 完成" : (res.error ?? "执行失败"), res.data, output);
    }

    let curPct = 4;
    let curLabel = "正在执行 ONLYOFFICE x2t 高保真主转换（扫描件/乱码自动触发原生 OCR 优化）…";
    let curSysLine = "正在读取本机 CPU / 内存 / GPU 状态…";
    let finished = false;
    let sysInFlight = false;
    let convStarted = false;
    let sysTimer: number | null = null;
    let unlistenConv: (() => void) | null = null;
    let unlistenDl: (() => void) | null = null;
    const ownsLiveProgress = !liveProgressOwnerActive;
    liveProgressOwnerActive = true;

    const renderLiveBox = () => {
      if (finished) return;
      showTaskProgress("result-convert", `${curLabel}（${curSysLine}）`, curPct, "running");
    };
    renderLiveBox();

    const updateSys = async () => {
      if (finished || sysInFlight) return;
      sysInFlight = true;
      try {
        const u = await getSystemUsage();
        if (finished) return;
        const vramStr = u.gpu_vram_used_mb !== null && u.gpu_vram_total_mb !== null
          ? ` · 显存 ${(u.gpu_vram_used_mb / 1024).toFixed(1)}/${(u.gpu_vram_total_mb / 1024).toFixed(1)} GB`
          : "";
        const gpuStr = u.gpu_percent !== null
          ? `GPU ${u.gpu_percent}%${vramStr} (DirectML)`
          : "多核 CPU 原生推理";
        curSysLine = `CPU ${u.cpu_percent}% · 内存 ${u.ram_used_gb}/${u.ram_total_gb} GB · ${gpuStr}`;
        renderLiveBox();
      } catch {
        // Ignore transient telemetry errors
      } finally {
        sysInFlight = false;
      }
    };

    try {
      void updateSys();
      sysTimer = window.setInterval(() => void updateSys(), 1800);
      if (ownsLiveProgress) {
        unlistenConv = await subscribeConvertProgress((ev) => {
          if (finished) return;
          if (!convStarted) {
            convStarted = true;
            curPct = Math.max(4, Math.min(99, ev.percent));
          } else {
            curPct = Math.max(curPct, Math.min(99, ev.percent));
          }
          if (ev.message) curLabel = ev.message;
          renderLiveBox();
        });
        unlistenDl = await subscribePluginProgress((ev) => {
          if (finished) return;
          // x2t 按需下载/解压发生在「第 1 步」convert-progress 之后，
          // 需放行 x2t 事件，避免进度条在主转换文案上停滞数十秒看似假死。
          if (ev.id === "x2t") {
            if (ev.phase === "done") {
              curPct = Math.max(curPct, 12);
              curLabel = "ONLYOFFICE x2t 引擎已就绪，执行高保真主转换…";
            } else if (ev.phase === "extracting") {
              curPct = Math.max(curPct, Math.min(11, Math.max(3, Math.round(ev.percent * 0.11))));
              curLabel = `正在解压并校验 ONLYOFFICE x2t 引擎 (${ev.percent}%)…`;
            } else {
              curPct = Math.max(curPct, Math.min(11, Math.max(3, Math.round(ev.percent * 0.11))));
              curLabel = `正在按需下载 ONLYOFFICE x2t 引擎 (${ev.percent}%)…`;
            }
            renderLiveBox();
            return;
          }
          if (convStarted || ev.id !== "native-ocr") return;
          if (ev.phase === "done") {
            curPct = Math.max(curPct, 8);
            curLabel = "原生 ONNX OCR 插件已就绪，正在初始化推理引擎…";
          } else if (ev.phase === "extracting") {
            curPct = Math.max(curPct, Math.min(45, Math.round(ev.percent * 0.45)));
            curLabel = `正在解压并校验原生 ONNX OCR 引擎 (${ev.percent}%)…`;
          } else {
            curPct = Math.max(curPct, Math.min(40, Math.round(ev.percent * 0.4)));
            curLabel = `正在按需下载原生 ONNX OCR 引擎 (${ev.percent}%)…`;
          }
          renderLiveBox();
        });
      }

      const pp_device = (val("conv-p2w-pp-device") || currentSettings.pp_device || "auto") as "auto" | "gpu" | "cpu";
      const res = await callIpc("cmd_pdf_to_docx", { input, output, engine: selectedEngine, use_native_ocr: true, pp_device });
      finished = true;
      if (sysTimer !== null) {
        window.clearInterval(sysTimer);
        sysTimer = null;
      }
      return showResult("result-convert", res.ok, res.ok ? "PDF 转 Word 完成" : (res.error ?? "执行失败"), res.data, output);
    } catch (err) {
      finished = true;
      return showResult("result-convert", false, `PDF 深度转换调用异常：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      finished = true;
      if (ownsLiveProgress) liveProgressOwnerActive = false;
      if (sysTimer !== null) window.clearInterval(sysTimer);
      if (unlistenConv) unlistenConv();
      if (unlistenDl) unlistenDl();
    }
  }

  if (action === "pdf-to-images") {
    const input = val("conv-p2i-input");
    const output_dir = val("conv-p2i-outdir");
    const dpi = Number(val("conv-p2i-dpi") || "150");
    const format = val("conv-p2i-format") || "png";
    if (!input || !output_dir) {
      return showToast("err", "请先选择源 PDF 文件与输出文件夹");
    }
    const res = await runWithProgress("result-convert", "正在通过 ONLYOFFICE x2t 导出高清图片…", () =>
      callIpc<string[]>("cmd_pdf_to_images", { input, output_dir, dpi, format })
    );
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
    if (!input || !output) return showToast("err", "请先选择源 PDF 文件");
    const use_ocr = (document.getElementById("conv-p2m-use-ocr") as HTMLInputElement | null)?.checked ?? false;
    const tip = use_ocr
      ? "正在通过原生 ONNX 深度 OCR 识别扫描件并导出 Markdown…"
      : "正在提取 Markdown 结构文本…";
    const res = use_ocr
      ? await runWithLiveProgress("result-convert", tip, () => callIpc("cmd_pdf_to_markdown", { input, output, use_ocr }))
      : await runWithProgress("result-convert", tip, () => callIpc("cmd_pdf_to_markdown", { input, output, use_ocr }));
    return showResult("result-convert", res.ok, res.ok ? "Markdown 导出完成" : (res.error ?? "执行失败"), res.data, output);
  }

  if (action === "image-ocr") {
    const inputs = val("conv-img-ocr-inputs").split(/\r?\n/).map((s) => s.trim()).filter(Boolean);
    const format = val("conv-img-ocr-format") || "docx";
    let output = val("conv-img-ocr-output");
    if (inputs.length === 0) return showToast("err", "请先选择至少一张图片");
    if (!output) {
      output = inputs[0].replace(/\.[^.\\/]+$/, "") + `_OCR识别.${format}`;
      setVal("conv-img-ocr-output", output);
    } else if (/\.(docx|md|txt)$/i.test(output) && !output.toLowerCase().endsWith(`.${format}`)) {
      output = output.replace(/\.(docx|md|txt)$/i, `.${format}`);
      setVal("conv-img-ocr-output", output);
    }
    const res = await runWithLiveProgress("result-convert", "正在通过原生 ONNX DirectML 引擎识别图片…", () =>
      callIpc("cmd_ocr_images", { inputs, output, format })
    );
    return showResult("result-convert", res.ok, res.ok ? "图片 OCR 识别完成" : (res.error ?? "执行失败"), res.data, output);
  }

  if (action === "pdf-searchable") {
    const input = val("pdf-search-input");
    const output = val("pdf-search-output");
    if (!input || !output) return showToast("err", "请先选择源扫描件 PDF 文件");
    const res = await runWithLiveProgress("result-pdf", "正在通过原生 ONNX OCR 构建双层可搜索 PDF…", () =>
      callIpc("cmd_pdf_to_searchable_pdf", { input, output })
    );
    return showResult("result-pdf", res.ok, res.ok ? "双层可搜索 PDF 生成完成" : (res.error ?? "执行失败"), res.data, output);
  }

  if (action === "ofd-to-pdf") {
    const input = val("conv-ofd-input");
    const output = val("conv-ofd-output");
    if (!input || !output) return showToast("err", "请先选择源 OFD 文件");
    const res = await runWithProgress("result-convert", "正在解析国标 OFD 并生成 PDF…", () => callIpc("cmd_ofd_to_pdf", { input, output }));
    return showResult("result-convert", res.ok, res.ok ? "OFD 转 PDF 完成" : (res.error ?? "执行失败"), res.data, output);
  }

  if (action === "batch-rename" || action === "batch-rename-exec") {
    const dir = val("rename-dir");
    const prefix = val("rename-prefix");
    const start_index = Number(val("rename-start") || "1");
    if (!dir) return showToast("err", "请先选择需要重命名的目标文件夹");
    const cmd = action === "batch-rename-exec" ? "cmd_execute_batch_rename" : "cmd_preview_batch_rename";
    const label = action === "batch-rename-exec" ? "正在安全执行批量重命名…" : "正在扫描文件夹并生成重命名预览…";
    const res = await runWithProgress("result-convert", label, () =>
      callIpc(cmd, {
        files: [dir],
        prefix,
        start_index,
        index_digits: 3,
      })
    );
    const doneMsg = action === "batch-rename-exec"
      ? "批量重命名执行完成"
      : "重命名计划预览已生成（确认无冲突后点击「确认执行重命名」）";
    return showResult("result-convert", res.ok, res.ok ? doneMsg : (res.error ?? "执行失败"), res.data, dir);
  }
}

/** 执行 `showFirstLaunchSplashOnce` 内部处理逻辑（所属模块：`main`）。 */
function showFirstLaunchSplashOnce() {
  const splash = $("first-launch-splash");
  splash.classList.remove("hidden");
  const dismiss = () => {
    splash.classList.add("fade-out");
    window.setTimeout(() => splash.classList.add("hidden"), 460);
  };
  splash.addEventListener("click", dismiss, { once: true });
  window.setTimeout(dismiss, 1800);
}

document.addEventListener("DOMContentLoaded", async () => {
  initCustomSelects();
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

  // Native file picker bindings
  document.querySelectorAll<HTMLElement>("[data-pick]").forEach((el) => {
    el.addEventListener("click", async () => {
      const targetId = el.dataset.pick || "";
      const ext = el.dataset.ext ? el.dataset.ext.split(",") : [];
      const multi = el.dataset.multi === "true";
      const paths = await pickFiles(multi ? "选择多个文档" : "选择文档", ext, multi);
      if (paths.length === 0) return;
      if (multi) {
        const existing = val(targetId).split(/\r?\n/).filter(Boolean);
        const merged = mergeUniquePaths(existing, paths);
        setVal(targetId, merged.join("\n"));
        autoFillOutputForInput(targetId, merged[0]);
      } else {
        setVal(targetId, paths[0]);
        autoFillOutputForInput(targetId, paths[0]);
        if (targetId === "conv-p2m-input") {
          showToast("info", "已选好 PDF，请点击下方「导出 Markdown」开始转换");
        }
      }
    });
  });

  // Native folder picker bindings
  document.querySelectorAll<HTMLElement>("[data-folder]").forEach((el) => {
    el.addEventListener("click", async () => {
      const targetId = el.dataset.folder || "";
      const folder = await pickFolder("选择文件夹");
      if (!folder) return;
      setVal(targetId, folder);
      if (targetId === "set-plugin-dir") {
        currentSettings = { ...currentSettings, plugin_dir: folder };
        await saveSettings(currentSettings);
        await renderPluginManager();
        showToast("ok", `已更新插件下载目录：${folder}`);
      } else if (targetId === "set-log-dir") {
        currentSettings = { ...currentSettings, log_dir: folder };
        await saveSettings(currentSettings);
        $("set-logs-dir").textContent = `当前日志目录：${folder}`;
        $("log-viewer").textContent = await getRecentLogs(120);
        showToast("ok", `已更新日志存放路径：${folder}`);
      }
    });
  });

  // Reset log directory to default (program install dir)
  const resetLogBtn = document.getElementById("btn-reset-log-dir");
  if (resetLogBtn) {
    resetLogBtn.addEventListener("click", async () => {
      const defLogDir = currentAppInfo?.default_logs_dir || "<安装目录>\\logs";
      setVal("set-log-dir", defLogDir);
      currentSettings = { ...currentSettings, log_dir: "" };
      await saveSettings(currentSettings);
      $("set-logs-dir").textContent = `当前日志目录：${defLogDir}`;
      $("log-viewer").textContent = await getRecentLogs(120);
      showToast("ok", `已恢复默认日志路径：${defLogDir}`);
    });
  }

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

  // Action buttons：按结果容器去重，避免同组任务并发互相覆盖进度与结果
  const runningActions = new Set<string>();
  const actionResultBox: Record<string, string> = {
    "pdf-merge": "result-pdf",
    "pdf-split": "result-pdf",
    "pdf-compress": "result-pdf",
    "pdf-watermark": "result-pdf",
    "pdf-searchable": "result-pdf",
    "docx-replace": "result-word",
    "docx-clean": "result-word",
    "docx-slim": "result-word",
    "docx-repair": "result-word",
    "pdf-to-docx": "result-convert",
    "pdf-to-images": "result-convert",
    "pdf-to-md": "result-convert",
    "image-ocr": "result-convert",
    "ofd-to-pdf": "result-convert",
    "batch-rename": "result-convert",
    "batch-rename-exec": "result-convert",
  };
  document.querySelectorAll<HTMLButtonElement>("[data-run]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const action = btn.dataset.run || "";
      const guardKey = actionResultBox[action] || action;
      if (!action || runningActions.has(guardKey)) return;
      runningActions.add(guardKey);
      btn.disabled = true;
      try {
        await runTool(action);
      } catch (err) {
        showToast("err", `执行异常：${err instanceof Error ? err.message : String(err)}`);
      } finally {
        runningActions.delete(guardKey);
        btn.disabled = false;
      }
    });
  });


  // Reset plugin directory to default
  const resetPluginBtn = document.getElementById("btn-reset-plugin-dir");
  if (resetPluginBtn) {
    resetPluginBtn.addEventListener("click", async () => {
      const defDir = currentAppInfo?.default_plugin_dir || "%LOCALAPPDATA%\\Folio\\plugins";
      setVal("set-plugin-dir", defDir);
      currentSettings = { ...currentSettings, plugin_dir: "" };
      await saveSettings(currentSettings);
      await renderPluginManager();
      showToast("ok", `已恢复默认插件目录：${defDir}`);
    });
  }

  // Live system theme listener when set to "system"
  if (window.matchMedia) {
    window.matchMedia("(prefers-color-scheme: dark)").addEventListener("change", () => {
      if (currentSettings.theme === "system") {
        applyTheme("system");
      }
    });
  }

  // Theme toggle (persists to settings)
  $("btn-toggle-theme").addEventListener("click", async () => {
    const curEffective = resolveEffectiveTheme(currentSettings.theme); const nextTheme = curEffective === "dark" ? "light" : "dark";
    currentSettings = { ...currentSettings, theme: nextTheme };
    applyTheme(nextTheme);
    await saveSettings(currentSettings);
  });

  // Sidebar version pill jumps straight to Settings -> Update Center
  const jumpUpdBtn = document.getElementById("btn-jump-settings-update");
  if (jumpUpdBtn) {
    jumpUpdBtn.addEventListener("click", () => {
      switchSection("settings");
      document.getElementById("settings-update-card")?.scrollIntoView({ behavior: "smooth", block: "start" });
    });
  }
  $("btn-check-update-now").addEventListener("click", () => {
    const btn = $("btn-check-update-now") as HTMLButtonElement;
    if (btn.dataset.mode === "update" && latestUpdateInfo?.has_update) {
      void runPullUpdate();
    } else {
      void runCheckUpdates(false);
    }
  });
  const closeUpdateModal = () => document.getElementById("update-modal")?.classList.remove("open");
  document.getElementById("btn-update-modal-later")?.addEventListener("click", closeUpdateModal);
  document.getElementById("btn-update-modal-close")?.addEventListener("click", closeUpdateModal);
  document.getElementById("update-modal")?.addEventListener("click", (e) => {
    if (e.target === e.currentTarget) closeUpdateModal();
  });
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") closeUpdateModal();
  });
  document.getElementById("btn-update-modal-install")?.addEventListener("click", () => {
    void runPullUpdate();
  });
  $("btn-refresh-engines").addEventListener("click", () => void refreshEngines(true));

  // Post-install Plugin Onboarding Modal
  const onboardingModal = $("onboarding-modal");
  const openOnboardingModal = async () => {
    onboardingModal.classList.add("open");
    const dlBtn = $("btn-onboarding-download") as HTMLButtonElement;
    const finBtn = $("btn-onboarding-finish") as HTMLButtonElement;
    const stepEl = $("onboarding-step-plugin");
    const descEl = $("onboarding-plugin-desc");
    const plugins = await getPluginStatus();
    const x2tValid = plugins.some((p) => p.id === "x2t" && p.valid);
    if (x2tValid) {
      stepEl.classList.remove("active");
      stepEl.classList.add("done");
      descEl.textContent = "ONLYOFFICE x2t 全能转换引擎已安装且校验通过，全部功能均已就绪！";
      dlBtn.classList.add("hidden");
      finBtn.classList.remove("hidden");
    } else {
      stepEl.classList.add("active");
      stepEl.classList.remove("done");
      descEl.textContent = "用于高保真 PDF 转 Word、OFD 转 PDF 与 PDF 转高清图片，下载一次永久离线复用";
      dlBtn.classList.remove("hidden");
      dlBtn.disabled = false;
      dlBtn.textContent = "立即下载插件";
      finBtn.classList.add("hidden");
    }
  };
  const closeOnboarding = async () => {
    onboardingModal.classList.remove("open");
    if (!currentSettings.onboarding_completed) {
      currentSettings = { ...currentSettings, onboarding_completed: true };
      await saveSettings(currentSettings);
    }
  };
  $("btn-onboarding-skip").addEventListener("click", () => void closeOnboarding());
  $("btn-onboarding-finish").addEventListener("click", () => void closeOnboarding());
  $("btn-onboarding-download").addEventListener("click", async () => {
    const dlBtn = $("btn-onboarding-download") as HTMLButtonElement;
    const finBtn = $("btn-onboarding-finish") as HTMLButtonElement;
    const prog = $("onboarding-progress");
    const fill = $("onboarding-progress-fill");
    const pctEl = $("onboarding-progress-pct");
    const labelEl = $("onboarding-progress-label");
    dlBtn.disabled = true;
    dlBtn.textContent = "正在下载…";
    prog.classList.remove("hidden");
    fill.classList.remove("done", "fail");
    fill.style.width = "3%";
    pctEl.textContent = "3%";
    labelEl.textContent = "正在连接并下载 ONLYOFFICE x2t 全能转换引擎（约 47.5 MB）…";
    let unlistenOnb: (() => void) | null = null;
    try {
      unlistenOnb = await subscribePluginProgress((ev: PluginProgressEvent) => {
        if (ev.id !== "x2t") return;
        const pct = Math.max(0, Math.min(100, Math.round(ev.percent)));
        fill.style.width = `${pct}%`;
        pctEl.textContent = `${pct}%`;
        if (ev.phase === "extracting") {
          labelEl.textContent = "正在解压并校验 ONLYOFFICE x2t 动态库…";
        } else if (ev.phase === "downloading" && ev.total_bytes > 0) {
          const mbDone = (ev.downloaded_bytes / 1048576).toFixed(1);
          const mbTot = (ev.total_bytes / 1048576).toFixed(1);
          labelEl.textContent = `正在下载 ONLYOFFICE x2t（${mbDone} / ${mbTot} MB）…`;
        }
      });
      const res = await installPlugin("x2t");
      if (res.ok) {
        fill.style.width = "100%";
        fill.classList.add("done");
        pctEl.textContent = "100%";
        labelEl.textContent = "ONLYOFFICE x2t 全能转换引擎下载并校验完成！";
        $("onboarding-step-plugin").classList.remove("active");
        $("onboarding-step-plugin").classList.add("done");
        $("onboarding-plugin-desc").textContent = "已就绪！高保真 PDF 转 Word、OFD 转 PDF 与 PDF 转高清图片均已永久离线解锁。";
        dlBtn.classList.add("hidden");
        finBtn.classList.remove("hidden");
        renderEngineCards(cachedExternalEngines, true);
        await renderPluginManager();
      } else {
        fill.style.width = "100%";
        fill.classList.add("fail");
        pctEl.textContent = "失败";
        labelEl.textContent = "下载失败，可稍后在设置中重试";
        showResult("onboarding-result", false, res.error ?? "下载失败，请检查网络或在设置中开启国内镜像加速");
        dlBtn.disabled = false;
        dlBtn.textContent = "重试下载";
      }
    } catch (err) {
      fill.style.width = "100%";
      fill.classList.add("fail");
      pctEl.textContent = "失败";
      labelEl.textContent = "下载异常中断，请重试";
      showResult("onboarding-result", false, err instanceof Error ? err.message : String(err));
      dlBtn.disabled = false;
      dlBtn.textContent = "重试下载";
    } finally {
      if (unlistenOnb) unlistenOnb();
    }
  });

  // History actions
  $("btn-refresh-history").addEventListener("click", () => void loadHistoryUI());
  $("btn-clear-history").addEventListener("click", async () => {
    await clearHistory();
    await loadHistoryUI();
  });

  // 切换 PDF 转 Word 面板中原生 OCR 推理设备选择项的显示状态
  const usePpToggle = document.getElementById("conv-p2w-use-pp") as HTMLInputElement | null;
  const ppDevRow = document.getElementById("conv-p2w-device-row");
  if (usePpToggle && ppDevRow) {
    const syncPpRow = () => {
      ppDevRow.classList.toggle("hidden", !usePpToggle.checked);
    };
    usePpToggle.addEventListener("change", syncPpRow);
    syncPpRow();
  }
  const imgOcrFmtEl = document.getElementById("conv-img-ocr-format") as HTMLSelectElement | null;
  if (imgOcrFmtEl) {
    imgOcrFmtEl.addEventListener("change", () => {
      const fmt = imgOcrFmtEl.value || "docx";
      const curOut = val("conv-img-ocr-output");
      if (curOut && /\.(docx|md|txt)$/i.test(curOut)) {
        setVal("conv-img-ocr-output", curOut.replace(/\.(docx|md|txt)$/i, `.${fmt}`));
      }
    });
  }
  const convPpDeviceSel = document.getElementById("conv-p2w-pp-device") as HTMLSelectElement | null;
  if (convPpDeviceSel) {
    convPpDeviceSel.addEventListener("change", () => {
      const dev = (convPpDeviceSel.value === "gpu" ? "gpu" : convPpDeviceSel.value === "cpu" ? "cpu" : "auto") as "auto" | "gpu" | "cpu";
      currentSettings = { ...currentSettings, pp_device: dev };
      setVal("set-pp-device", dev);
      void saveSettings(currentSettings);
    });
  }

  // Settings actions (helper + auto-save on dropdown/toggle changes)
  const persistSettingsFromUI = async (silent = false) => {
    const rawTheme = val("set-theme");
    const theme = (rawTheme === "dark" ? "dark" : rawTheme === "light" ? "light" : "system") as "system" | "light" | "dark";
    const close_action = (val("set-close-action") || "ask") as "ask" | "tray" | "exit";
    const gitee_repo = val("set-gitee-repo");
    const use_cn_mirror = ($("set-cn-mirror") as HTMLInputElement).checked;
    const auto_check_updates = ((document.getElementById("set-auto-update") as HTMLInputElement | null)?.checked ?? true);
    const enable_splash = ((document.getElementById("set-enable-splash") as HTMLInputElement | null)?.checked ?? true);
    const rawPluginDir = val("set-plugin-dir");
    const plugin_dir = rawPluginDir === (currentAppInfo?.default_plugin_dir || "") ? "" : rawPluginDir;
    const rawPpDevice = val("set-pp-device") || "auto";
    const pp_device = (rawPpDevice === "gpu" ? "gpu" : rawPpDevice === "cpu" ? "cpu" : "auto") as "auto" | "gpu" | "cpu";
    const rawLogDir = val("set-log-dir");
    const log_dir = rawLogDir === (currentAppInfo?.default_logs_dir || "") || rawLogDir === "<安装目录>\\logs" ? "" : rawLogDir;

    currentSettings = {
      ...currentSettings,
      theme,
      close_action,
      gitee_repo,
      use_cn_mirror,
      auto_check_updates,
      enable_splash,
      plugin_dir,
      log_dir,
      pp_device,
    };
    setVal("conv-p2w-pp-device", pp_device);
    applyTheme(theme);
    const res = await saveSettings(currentSettings);
    const activeLogDir = log_dir || currentAppInfo?.default_logs_dir || "<安装目录>\\logs";
    $("set-logs-dir").textContent = `当前日志目录：${activeLogDir}`;
    if (!silent || !res.ok) {
      showToast(res.ok ? "ok" : "err", res.ok ? "设置已保存" : (res.error ?? "保存失败"));
    }
  };

  $("btn-save-settings").addEventListener("click", () => void persistSettingsFromUI(false));
  for (const id of ["set-theme", "set-close-action", "set-pp-device", "set-enable-splash", "set-auto-update", "set-cn-mirror", "set-gitee-repo", "set-plugin-dir", "set-log-dir"]) {
    document.getElementById(id)?.addEventListener("change", () => void persistSettingsFromUI(true));
  }

  $("btn-refresh-plugins").addEventListener("click", async () => {
    const [r1, r2] = await Promise.all([verifyPlugin("x2t"), verifyPlugin("native-ocr")]);
    await renderPluginManager();
    const ok1 = r1.data?.valid ?? false;
    const ok2 = r2.data?.valid ?? false;
    showToast(
      ok1 ? "ok" : "info",
      `校验完成：x2t ${ok1 ? "✓" : "未安装"} · 原生 OCR ${ok2 ? "✓（ONNX + 离线模型）" : "未安装"}`
    );
  });

  $("btn-refresh-logs").addEventListener("click", async () => {
    $("log-viewer").textContent = await getRecentLogs(120);
    showToast("ok", "运行日志已刷新");
  });
  $("btn-open-logs-dir").addEventListener("click", () => {
    const dir = currentSettings.log_dir || currentAppInfo?.logs_dir || currentAppInfo?.default_logs_dir;
    if (dir) void openPath(dir);
  });

  // Close confirmation modal
  const closeModal = $("close-modal");
  $("btn-close-cancel").addEventListener("click", () => closeModal.classList.remove("open"));
  $("btn-close-tray").addEventListener("click", async () => {
    const remember = ($("close-remember") as HTMLInputElement).checked;
    closeModal.classList.remove("open");
    await performClose("tray", remember);
  });
  $("btn-close-exit").addEventListener("click", async () => {
    const remember = ($("close-remember") as HTMLInputElement).checked;
    closeModal.classList.remove("open");
    await performClose("exit", remember);
  });

  await subscribeCloseRequested(() => {
    closeModal.classList.add("open");
  });

  // Native Tauri Drag & Drop
  await subscribeNativeDragDrop(
    (paths) => applyDroppedPaths(paths),
    (hovering) => {
      document.querySelectorAll(".dropzone").forEach((z) => z.classList.toggle("drag-over", hovering));
    }
  );

  // Instant UI init (no blocking subprocess or network)
  renderEngineCards(null, null);
  try {
    currentAppInfo = await getAppInfo();
    $("sidebar-version").textContent = `v${currentAppInfo.version}`;
    $("upd-current").textContent = `v${currentAppInfo.version}`;
  } catch {
    // IPC 异常：保留 HTML 静态版本号，不阻断后续主题/splash/onboarding 初始化
  }

  try {
    currentSettings = await getSettings();
  } catch {
    // IPC 异常：沿用顶部默认设置，主题按默认浅色渲染
  }
  applyTheme(currentSettings.theme);

  if (currentSettings.enable_splash !== false) {
    showFirstLaunchSplashOnce();
  }
  if (!currentSettings.onboarding_completed) {
    const delayMs = currentSettings.enable_splash !== false ? 2050 : 250;
    window.setTimeout(() => void openOnboardingModal(), delayMs);
  }

  if (isTauriRuntime()) {
    void getPluginStatus().then((plugins) => {
      const x2tValid = plugins.some((p) => p.id === "x2t" && p.valid);
      renderEngineCards(cachedExternalEngines, x2tValid);
    });
    if (currentSettings.auto_check_updates) {
      window.setTimeout(() => void runCheckUpdates(true), 2500);
    }
  }
});


/** 执行 `initCustomSelects` 内部处理逻辑（所属模块：`main`）。 */
function initCustomSelects() {
  const allWrappers: HTMLElement[] = [];
  const closeAll = (except: HTMLElement | null) => {
    for (const w of allWrappers) {
      if (w !== except) w.classList.remove("open");
    }
  };

  document.querySelectorAll<HTMLSelectElement>("select").forEach((sel) => {
    if (sel.closest(".folio-select")) return;
    const wrapper = document.createElement("div");
    wrapper.className = "folio-select";
    wrapper.style.width = sel.style.width || "100%";
    sel.parentNode?.insertBefore(wrapper, sel);
    wrapper.appendChild(sel);

    const trigger = document.createElement("button");
    trigger.type = "button";
    trigger.className = "folio-select-trigger";
    trigger.innerHTML = `<span class="folio-select-label"></span><svg class="folio-select-chevron" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><polyline points="6 9 12 15 18 9"/></svg>`;
    wrapper.appendChild(trigger);

    const menu = document.createElement("div");
    menu.className = "folio-select-menu";
    menu.setAttribute("role", "listbox");
    wrapper.appendChild(menu);

    const labelEl = trigger.querySelector<HTMLElement>(".folio-select-label")!;
    const syncUI = () => {
      const selectedOpt = sel.options[sel.selectedIndex] || sel.options[0];
      labelEl.textContent = selectedOpt ? selectedOpt.textContent || "" : "";
      menu.querySelectorAll<HTMLButtonElement>(".folio-select-option").forEach((btn) => {
        btn.classList.toggle("selected", btn.dataset.value === sel.value);
      });
    };

    Array.from(sel.options).forEach((opt) => {
      const item = document.createElement("button");
      item.type = "button";
      item.className = "folio-select-option";
      item.dataset.value = opt.value;
      item.innerHTML = `<span>${escapeHtml(opt.textContent || "")}</span><svg class="folio-select-check" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg>`;
      item.addEventListener("click", (e) => {
        e.stopPropagation();
        sel.value = opt.value;
        sel.dispatchEvent(new Event("change", { bubbles: true }));
        if (sel.id === "set-theme") {
          const nextMode = opt.value === "dark" ? "dark" : opt.value === "light" ? "light" : "system"; currentSettings = { ...currentSettings, theme: nextMode }; applyTheme(nextMode);
        }
        syncUI();
        wrapper.classList.remove("open");
      });
      menu.appendChild(item);
    });

    const desc = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value");
    if (desc?.get && desc?.set) {
      Object.defineProperty(sel, "value", {
        get() { return desc.get!.call(this); },
        set(v: string) { desc.set!.call(this, v); syncUI(); },
      });
    }

    trigger.addEventListener("click", (e) => {
      e.stopPropagation();
      const willOpen = !wrapper.classList.contains("open");
      closeAll(wrapper);
      wrapper.classList.toggle("open", willOpen);
    });

    sel.addEventListener("change", syncUI);
    syncUI();
    allWrappers.push(wrapper);
  });

  document.addEventListener("click", () => closeAll(null));
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape") closeAll(null);
  });


  // Initialize custom draggable sliders (live track fill + formatted value pill)
  document.querySelectorAll<HTMLInputElement>(".folio-slider").forEach((slider) => {
    const syncSlider = () => {
      const min = Number(slider.min || "0");
      const max = Number(slider.max || "100");
      const cur = Number(slider.value || "0");
      const pct = max > min ? ((cur - min) / (max - min)) * 100 : 0;
      slider.style.setProperty("--slider-pct", `${pct.toFixed(1)}%`);
      const targetId = slider.dataset.display;
      const fmt = slider.dataset.format;
      if (targetId) {
        const pill = document.getElementById(targetId);
        if (pill) {
          if (fmt === "percent") pill.textContent = `${Math.round(cur * 100)}%`;
          else if (fmt === "dpi") pill.textContent = `${Math.round(cur)} DPI`;
          else if (fmt === "pad3") pill.textContent = String(Math.round(cur)).padStart(3, "0");
          else pill.textContent = String(cur);
        }
      }
    };
    slider.addEventListener("input", syncSlider);
    slider.addEventListener("change", syncSlider);
    syncSlider();
  });

  const replayBtn = document.getElementById("btn-replay-splash");
  if (replayBtn) {
    let replayDismissTimer: number | null = null;
    let replayClickHandler: (() => void) | null = null;
    replayBtn.addEventListener("click", () => {
      const el = document.getElementById("first-launch-splash");
      if (!el) return;
      // 重放前清掉上一轮的自动收起定时器与点击监听，避免旧定时器提前淡出新一轮动画
      if (replayDismissTimer !== null) {
        window.clearTimeout(replayDismissTimer);
        replayDismissTimer = null;
      }
      if (replayClickHandler) {
        el.removeEventListener("click", replayClickHandler);
        replayClickHandler = null;
      }
      el.classList.remove("hidden", "fade-out");
      const card = el.querySelector(".splash-card");
      if (card && card.parentNode) {
        const clone = card.cloneNode(true);
        card.parentNode.replaceChild(clone, card);
      }
      const dismiss = () => {
        if (replayDismissTimer !== null) {
          window.clearTimeout(replayDismissTimer);
          replayDismissTimer = null;
        }
        el.classList.add("fade-out");
        window.setTimeout(() => el.classList.add("hidden"), 560);
      };
      replayClickHandler = dismiss;
      el.addEventListener("click", dismiss, { once: true });
      replayDismissTimer = window.setTimeout(dismiss, 2100);
    });
  }
}
