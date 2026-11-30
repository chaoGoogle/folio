# Folio 轻笺 产品需求与架构文档（v0.5.4）

## 1. 产品概述

- **产品名称**：**Folio 轻笺**
- **当前版本**：`v0.5.4`
- **目标平台**：Windows x64（NSIS 安装包 `Folio_0.5.4_x64-setup.exe`，应用标识 `com.folio.desktop`，支持数字签名与静默原位覆盖更新）
- **核心定位**：基于 Rust + Tauri 2.0 的本地离线 Word / PDF 文档处理工具，采用**纯 Rust 微内核 + 按需渲染插件**架构，日常文档处理无需安装 Microsoft Office 或 WPS。
- **代码仓库**：`https://github.com/chaoGoogle/folio`（支持设置页配置国内镜像加速与自定义 Gitee 镜像仓库，留空时后端静默使用内置镜像源，前端界面不硬编码展示具体镜像路径）

---

## 2. 桌面端已上线功能（UI 已接入）

桌面端通过 Tauri 2.0 异步 IPC 调用本地内核，支持原生文件/文件夹选择、保存对话框及窗口拖拽自动填充；文档处理类任务展示实时进度条与人类可读结果卡片（含“打开位置”按钮，禁止展示原始 JSON），首页探测与设置页操作采用**顶部悬浮 Toast 弹窗**轻量反馈。

### 2.1 PDF 工具
- **合并 PDF**（`cmd_merge_pdfs`）：按选择顺序无损合并多个 PDF 文件并统计总页数。
- **拆分 PDF**（`cmd_split_pdf_ranges`）：按页码范围表达式（如 `1-3, 4-6`）拆分为多个独立 PDF。
- **压缩体积**（`cmd_compress_pdf`）：内嵌超大图片自动降采样（最长边 1600px）与 JPEG 75 重压缩（保护透明遮罩）、流重压缩与孤立对象清理，内置防膨胀保护确保输出绝不大于原文件。
- **添加水印**（`cmd_add_watermark`）：支持中英文防篡改倾斜水印与滑块调节透明度（5%–90%）；非 ASCII 中文自动切换 Type0 CIDFont（`STSong-Light` + `/UniGB-UTF16-H` + UTF-16BE Hex 编码），杜绝中文乱码。

### 2.2 Word 工具（`.docx`）
- **批量无损替换**（`cmd_replace_docx`）：XML 级跨 `<w:t>` Run 拼接查找替换，保留原有字体与排版样式。
- **脱敏清理**（`cmd_clean_docx`）：一键清除作者、公司、修订与批注；对 `docProps/core.xml` 中的日期/整数类型节点（`created`、`modified`、`lastPrinted`、`revision`）整节点安全移除，严格兼容 Microsoft Word Schema。
- **文档瘦身**（`cmd_slim_docx`）：压缩文档内嵌高分辨率图片资源并自动同步更新 `.rels` 与 `[Content_Types].xml`。
- **损坏修复**（`cmd_repair_docx`）：从截断 ZIP 或畸形 XML 中抢救正文与图片，自动过滤 XML 1.0 非法控制字符并重建标准 `.docx`。

### 2.3 转换与批量
- **PDF 转 Word**（`cmd_pdf_to_docx`）：4 级高保真自动路由（`pdf2docx` CLI → Windows Microsoft Word 原生 PDF 重排 COM → LibreOffice Writer → Folio 自研纯 Rust 图文样式引擎），离线零依赖时也能保留内嵌图片、字号、粗斜体、颜色、对齐与阅读顺序。
- **PDF 转图片**（`cmd_pdf_to_images`）：逐页导出 PNG / JPG / WebP（滑块选择 72–600 DPI）；首次使用时自动下载并校验 Pdfium 渲染插件。
- **PDF 转 Markdown**（`cmd_pdf_to_markdown`）：按页码与章节结构化提取纯文本 Markdown（支持 UTF-16BE CMap 字体解码）。
- **OFD 转 PDF**（`cmd_ofd_to_pdf`）：纯 Rust 解析国标 OFD 归档（含 `TemplatePage` 发票模板底板、`PathObject` 矢量表格线条、`DocumentRes`/`PublicRes` 印章与二维码图片以及 Type0 CIDFont 中文文本）并转换为标准 PDF。
- **批量重命名**（`cmd_preview_batch_rename` / `cmd_execute_batch_rename`）：自动展开目标文件夹内文件列表并排序，支持预览映射、重名冲突检测与一键安全执行重命名。

### 2.4 转换记录、设置与桌面体验
- **本地转换记录**（`cmd_get_history` / `cmd_clear_history`）：自动持久化保存最近 200 条文档转换记录至 `%LOCALAPPDATA%\Folio\data\history.json`，支持一键定位输出目录。
- **安装后引导 UI（Onboarding）**：首次安装启动后自动弹出引导卡片，说明纯 Rust 离线核心已就绪，并引导用户一键下载 Pdfium 高清渲染插件（支持跳过与进度展示；通过 `onboarding_completed` 持久化，且可随时在「设置 → 按需渲染依赖管理 → 安装引导」重开）。
- **系统设置中心**（`cmd_get_settings` / `cmd_save_settings`）：
  - **常规与常驻后台**：支持**跟随系统 / 浅色 / 深色**三态主题切换（实时监听系统配色变化）、关闭窗口行为（每次询问 / 最小化到托盘常驻后台 / 直接退出）、**开启启动动画**开关（`enable_splash`）及「预览」按钮。
  - **版本更新与网络加速**：检查更新入口已统一整合进设置页（左侧栏仅保留紧凑版本徽标，发现新版本时亮标并点击直达设置页）；集中管理版本号对比、更新日志、重新检查、一键静默覆盖安装、自动检查开关与国内镜像加速。
  - **按需渲染依赖管理**：统一收纳**插件下载目录**（支持自定义目录与「默认」一键恢复）、Pdfium 插件下载/校验/删除与「安装引导」入口。
  - **运行日志与异常诊断**（`cmd_get_recent_logs`）：支持自定义**日志存放路径**（`log_dir`），**默认存放在当前程序安装目录的 `logs` 文件夹**（若安装目录受系统权限限制无法写入，自动安全回退至 `%LOCALAPPDATA%\Folio\logs`），按日写入 `folio-YYYY-MM-DD.log`。
- **单屏首页与引擎探测节流**：工作台首页采用自适应紧凑布局；「重新探测」按钮内置 3 秒冷却节流防连点，探测完成后以顶部悬浮 Toast 提示结果（不展示进度条）。

---

## 3. 内核已实现、UI 暂未接入的能力

以下能力已在对应 Rust crate 与/或 `core-ipc` 中实现并通过单元测试，当前桌面端界面尚未暴露入口：

- **PDF 高级能力**（`core-pdf` / `core-ipc`）：
  - 页面编辑（`edit_pdf_pages` / `cmd_edit_pdf_pages`）：旋转、删页、重排。
  - 去水印（`remove_watermark_annotations` / `cmd_remove_watermark`）：移除水印批注对象。
  - PDF 拼长图（`pdf_to_long_image` / `ipc_pdf_to_long_image`）：将多页拼接为单张长图。
  - 电子签章/图章（`stamp_pdf`）、按每 N 页拆分（`split_pdf_every_n`）、添加页码（`add_page_numbers`）、图片转 PDF（`images_to_pdf`）。
- **Word 高级能力**（`core-docx` / `core-ipc`）：
  - 文档结构化文本对比（`diff_docx` / `cmd_diff_docx`）。
  - 多文档合并（`merge_docx`，已加固仅在正文顶层 `<w:sectPr>` 前插入）、内嵌图片提取/移除（`extract_docx_images` / `remove_docx_images`）、CSV 模板批量填充（`batch_fill_template`）。
- **格式转换增强**（`core-convert` / `core-ipc`）：
  - 高保真 PDF 转 Word（`pdf_to_docx_high_fidelity` / `ipc_pdf_to_docx_high_fidelity`，已适配 Windows LibreOffice 路径探测与 `file:///` URI 规范）。
  - 外部引擎 Word 转 PDF（`word_to_pdf`）：支持 Word COM / WPS COM / LibreOffice。
- **批处理增强**（`core-batch`）：
  - 批量重命名实际执行（`execute_batch_rename`）。
  - 批量图片处理与长图拼接（`batch_process_images`、`stitch_long_image`）。
  - 有序打印队列编排与执行（`build_ordered_print_plan`、`execute_ordered_print`）。

---

## 4. CLI 子命令列表（`crates/cli`，命令名 `doc-cli`）

| 子命令 | 说明 |
| :--- | :--- |
| `detect-engines` | 探测本机可用的转换引擎（Word COM / WPS COM / LibreOffice） |
| `pdf-merge` | 合并多个 PDF 文件 |
| `pdf-split` | 按页码范围拆分 PDF |
| `pdf-compress` | 压缩优化 PDF 体积 |
| `pdf-watermark` | 为 PDF 添加中英文文字水印 |
| `docx-replace` | `.docx` 无损批量查找替换 |
| `docx-clean` | `.docx` 脱敏清理元数据与批注 |
| `docx-diff` | 对比两个 `.docx` 文档的文本差异 |
| `pdf-to-md` | PDF 转 Markdown |
| `pdf-to-docx` | PDF 转 `.docx` |
| `ofd-to-pdf` | OFD 转 PDF |
| `batch-rename-preview` | 预览文件夹批量重命名计划 |

---

## 5. 系统架构

### 5.1 Workspace 与模块职责
- `crates/core-pdf`：基于 `lopdf` + `pdfium-render` + `image` 的 PDF 合并、拆分、压缩、中英文水印、页码、渲染及转图引擎。
- `crates/core-docx`：基于 `zip` + `quick-xml` + `image` 的 `.docx` 查找替换、脱敏、瘦身、修复、合并、对比与模板填充引擎。
- `crates/core-convert`：基于 `lopdf` + `quick-xml` + `winreg` 的 PDF→DOCX/MD、OFD→PDF 及外部引擎（Word COM / WPS COM / LibreOffice）适配层。
- `crates/core-batch`：批量重命名、并行图片处理/长图拼接与打印队列。
- `crates/core-ipc`：统一 JSON 可序列化请求/响应层（`IpcResponse<T>`），供桌面端与集成测试复用。
- `crates/cli`：基于 `clap` 的命令行工具入口。
- `apps/desktop`：Tauri 2.0 桌面客户端（原生 TypeScript 前端 + Rust 后端）。

### 5.2 启动零卡顿与异步约束
- **启动无阻塞**：前端启动时直接渲染静态引擎卡片，不触发外部引擎扫描；更新检查延迟 2.5 秒异步执行。
- **全异步 IPC**：`apps/desktop/src-tauri/src/lib.rs` 中所有非对话框命令均为 `async fn`，通过 `tauri::async_runtime::spawn_blocking` 调度到后台线程池执行，避免阻塞 UI 主线程。
- **无子进程探测**：`core-convert` 使用 `winreg` 直接查询 `HKEY_CLASSES_ROOT` 检测 Word/WPS COM，使用路径检查检测 LibreOffice，不启动 `reg` 或 `soffice --version` 子进程。`detect_engines` 结果缓存在 `ENGINE_CACHE` 中，仅在手动点击「重新探测」时强制刷新。

### 5.3 微内核 + 按需插件与外部引擎策略
- **Pdfium 插件按需下载**：安装包不再捆绑 `pdfium.dll`。首次调用 `cmd_pdf_to_images`、点击安装引导或 `cmd_install_plugin` 时，由 `plugins.rs` 从 `bblanchon/pdfium-binaries` 流式下载并解压至配置的插件目录（默认 `%LOCALAPPDATA%\Folio\plugins\pdfium.dll`），之后永久离线复用。
- **外部排版引擎仅检测不下载**：LibreOffice 安装包约 350 MB，不随应用分发也不自动下载；仅在用户点击「重新探测」时检查本机是否已有 Word / WPS / LibreOffice。

---

## 6. 更新机制（多源回退、低 CPU 重试与静默原位覆盖）

- 彻底弃用易触发未登录 403 限流的 `api.github.com`。
- CI 发布时自动生成静态清单 `latest.json` 并执行 Windows 代码签名（支持 `WINDOWS_CERT_PFX_BASE64` / `WINDOWS_CERT_PASSWORD` 正式证书，未配置时生成 `CN=Folio` 自签名证书及 `Folio-Public.cer`），同时自动同步至 Gitee Releases。
- 客户端按 `Gitee 镜像（配置或内置兜底） -> 国内加速源（若开启） -> GitHub 官方源` 顺序请求 `latest.json`；启动异步检查失败时采用 `[15s, 60s, 180s]` 低 CPU 退避重试（最多 3 次）。
- 有新版本时左侧栏版本徽标亮起提示，点击直达设置页「版本更新与网络加速」卡片；下载完成后通过 NSIS `/S /D=<原安装目录>` 静默覆盖原位置并自动退出主进程。

---

## 7. 开发规范与构建发布

- **CI 工作流**：
  - `.github/workflows/ci-check.yml`：非 `main` 分支推送或手动触发时执行 `cargo test --workspace`、前端构建与 `cargo check --release`。
  - `.github/workflows/release-cross-platform.yml`：`main` 分支推送时运行全套测试、构建 Windows x64 NSIS 安装包、生成 `latest.json`、发布 GitHub Release 并同步 Gitee Release。
- **体积优化 Profile**（`apps/desktop/src-tauri/Cargo.toml`）：`opt-level = "z"`、`lto = true`、`codegen-units = 1`、`panic = "abort"`、`strip = true`。
- **开发与交付硬性规范**：
  - **零原生 UI 控件红线**：项目**绝对禁止使用任何浏览器/系统原生 UI 控件**（包括原生勾选框 checkbox、原生下拉框 `<select>`、原生滚动条 scrollbar、原生数字微调框 `<input type="number">` 等），所有交互控件必须全部自绘为统一的现代圆角桌面样式（胶囊式拨动开关、自定义浮层下拉菜单、6px 细圆角半透明滚动条、自定义可拖拽滑块与数值胶囊）。
  - **反馈交互分层**：文档处理类耗时任务使用动态进度条 + 人类可读结果卡（禁止裸 JSON）；首页探测与设置页保存/重置/校验操作不显示进度条，统一使用顶部悬浮 Toast 弹窗反馈。
  - **推送前原始 HTML 交付**：每次 UI 变更在推送 GitHub 前，必须先导出最新单文件离线静态 `.html` 原型并**直接以 `.html` 原始文件上传至 Google Drive**（禁止打包为 `.zip`），待确认后再推送构建。
  - **云盘整洁规范**：云盘中被替换的旧版文件、文档与旧截图统一移入 `旧版归档_可删除` 文件夹。
  - **提交与文档规范**：内部开发文档使用 Markdown（`.md`），每项改动通过测试后再提交中文 `git commit`。
- **锁文件策略**：根目录 `Cargo.lock` 与桌面端 lock 文件不纳入 Git 追踪，使 CI 自动解析最新兼容依赖版本。

---

## 8. 依赖版本清单

| 类别 | 依赖名称 | 版本 | 说明 |
| :--- | :--- | :--- | :--- |
| Rust (桌面端) | `tauri` / `tauri-build` | `2.13` / `2.8` | 桌面框架与构建工具 |
| Rust (桌面端) | `ureq` | `3.5` | HTTP 客户端（`Agent::config_builder()`） |
| Rust (桌面端) | `rfd` | `0.18` | 原生文件/文件夹/保存对话框 |
| Rust (桌面端) | `flate2` / `tar` | `1.1` / `0.4` | Pdfium 插件流式解压 |
| Rust (桌面端) | `serde` / `serde_json` | `1.0` / `1.0` | JSON 序列化 |
| Rust (核心) | `lopdf` | `0.47` | PDF 对象解析与编辑 |
| Rust (核心) | `pdfium-render` | `0.9` | Pdfium 动态库绑定与渲染 |
| Rust (核心) | `quick-xml` | `0.37`（锁定） | XML 流式解析与安全重写 |
| Rust (核心) | `winreg` | `0.56` | Windows COM 注册表检测 |
| Rust (核心) | `clap` | `4.6` | CLI 参数解析 |
| Rust (核心) | `rayon` / `regex` / `tempfile` / `csv` / `thiserror` / `image` / `zip` | `1.12`/`1.13`/`3.27`/`1.4`/`2.0`/`0.25`/`9.9` | 核心基础依赖 |
| 前端 (npm) | `@tauri-apps/api` | `^2.13.0` | Tauri 前端桥接库 |

---

## 9. 后续规划

1. 确定新版应用图标并生成全套 Windows `.ico` / `.png` / 托盘图标。
2. 接入 PDF 页面旋转/删除/重排（`cmd_edit_pdf_pages`）、去水印（`cmd_remove_watermark`）与拼长图（`ipc_pdf_to_long_image`）。
3. 接入 Word 文档对比（`cmd_diff_docx`）、多文档合并与模板批量填充。
4. 接入高保真 PDF 转 Word（`ipc_pdf_to_docx_high_fidelity`）及图片批量处理/长图拼接与有序打印队列。
