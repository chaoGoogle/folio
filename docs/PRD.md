# Folio 轻笺 产品需求与架构文档（v0.5.0）

## 1. 产品概述

- **产品名称**：**Folio 轻笺**
- **当前版本**：`v0.5.0`
- **目标平台**：Windows x64（NSIS 安装包 `Folio_0.5.0_x64-setup.exe`，应用标识 `com.folio.desktop`，支持数字签名与静默原位覆盖更新）
- **核心定位**：基于 Rust + Tauri 2.0 的本地离线 Word / PDF 文档处理工具，采用**纯 Rust 微内核 + 按需渲染插件**架构，日常文档处理无需安装 Microsoft Office 或 WPS。
- **代码仓库**：`https://github.com/chaoGoogle/folio`（支持设置页配置 Gitee 国内镜像仓库与国内加速源）

---

## 2. 桌面端已上线功能（UI 已接入）

桌面端通过 Tauri 2.0 异步 IPC 调用本地内核，支持原生文件/文件夹选择、保存对话框及窗口拖拽自动填充。

### 2.1 PDF 工具
- **合并 PDF**（`cmd_merge_pdfs`）：按选择顺序无损合并多个 PDF 文件并统计总页数。
- **拆分 PDF**（`cmd_split_pdf_ranges`）：按页码范围表达式（如 `1-3, 4-6`）拆分为多个独立 PDF。
- **压缩体积**（`cmd_compress_pdf`）：重压缩内容流并清理未引用孤立对象以减小 PDF 体积。
- **添加水印**（`cmd_add_watermark`）：为 PDF 页面批量叠加自定义文字与透明度的防篡改水印。

### 2.2 Word 工具（`.docx`）
- **批量无损替换**（`cmd_replace_docx`）：XML 级查找替换，保留原有排版样式。
- **脱敏清理**（`cmd_clean_docx`）：一键清除作者、修订记录、批注等敏感元数据。
- **文档瘦身**（`cmd_slim_docx`）：压缩文档内嵌图片资源以减小 `.docx` 体积。
- **损坏修复**（`cmd_repair_docx`）：修复结构异常或无法正常打开的 `.docx` 归档。

### 2.3 转换与批量
- **PDF 转 Word**（`cmd_pdf_to_docx`）：纯 Rust 提取文本并生成 `.docx` 文档。
- **PDF 转图片**（`cmd_pdf_to_images`）：逐页导出 PNG / JPG / WebP（72–600 DPI）；首次使用时自动下载 Pdfium 渲染插件。
- **PDF 转 Markdown**（`cmd_pdf_to_markdown`）：按页码与章节结构化提取纯文本 Markdown。
- **OFD 转 PDF**（`cmd_ofd_to_pdf`）：纯 Rust 解析国标 OFD 归档并转换为标准 PDF。
- **批量重命名预检**（`cmd_preview_batch_rename`）：按前缀与起始编号预览文件夹重命名映射并检测重名冲突。

### 2.4 转换记录、设置与桌面体验
- **本地转换记录**（`cmd_get_history` / `cmd_clear_history`）：自动持久化保存最近 200 条文档转换记录至 `%LOCALAPPDATA%\Folio\data\history.json`，支持一键定位输出目录。
- **系统设置中心**（`cmd_get_settings` / `cmd_save_settings`）：集中管理深浅色主题、关闭窗口行为（每次询问 / 最小化到托盘常驻后台 / 直接退出）、Gitee 镜像仓库、国内加速开关、启动自动检查更新、Pdfium 依赖完整性校验/下载/删除以及运行日志查看。
- **系统托盘与常驻后台**：支持最小化至系统托盘并一键恢复窗口或退出。
- **安装后首次启动动画**：仅在安装后首次启动时展示品牌入场过渡动画（通过 `settings.json` 的 `first_launch_done` 持久化控制）。
- **本地运行日志**（`cmd_get_recent_logs`）：按日写入 `%LOCALAPPDATA%\Folio\logs\folio-YYYY-MM-DD.log`，记录启动、更新重试、插件操作与转换异常。
- **单屏首页**：工作台首页采用自适应紧凑布局，在默认与最小窗口尺寸下均无上下滚动条。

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
  - 多文档合并（`merge_docx`）、内嵌图片提取/移除（`extract_docx_images` / `remove_docx_images`）、CSV 模板批量填充（`batch_fill_template`）。
- **格式转换增强**（`core-convert` / `core-ipc`）：
  - 高保真 PDF 转 Word（`pdf_to_docx_high_fidelity` / `ipc_pdf_to_docx_high_fidelity`）。
  - 外部引擎 Word 转 PDF（`word_to_pdf`）：支持 Word COM / WPS COM / LibreOffice。
- **批处理增强**（`core-batch`）：
  - 批量重命名实际执行（`execute_batch_rename`）。
  - 批量图片处理与长图拼接（`batch_process_images`、`stitch_long_image`）。
  - 有序打印队列编排与执行（`build_ordered_print_plan`、`execute_ordered_print`）。

---

## 4. CLI 子命令列表（`crates/cli`，命令名 `folio-cli`）

| 子命令 | 说明 |
| :--- | :--- |
| `detect-engines` | 探测本机可用的转换引擎（Word COM / WPS COM / LibreOffice） |
| `pdf-merge` | 合并多个 PDF 文件 |
| `pdf-split` | 按页码范围拆分 PDF |
| `pdf-compress` | 压缩优化 PDF 体积 |
| `pdf-watermark` | 为 PDF 添加文字水印 |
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
- `crates/core-pdf`：基于 `lopdf` + `pdfium-render` + `image` 的 PDF 合并、拆分、压缩、水印、页码、渲染及转图引擎。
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
- **Pdfium 插件按需下载**：安装包不再捆绑 `pdfium.dll`。首次调用 `cmd_pdf_to_images` 或 `cmd_install_plugin` 时，由 `plugins.rs` 从 `bblanchon/pdfium-binaries` 流式下载并解压至 `%LOCALAPPDATA%\Folio\plugins\pdfium.dll`，之后永久离线复用。
- **外部排版引擎仅检测不下载**：LibreOffice 安装包约 350 MB，不随应用分发也不自动下载；仅在用户点击「重新探测」时检查本机是否已有 Word / WPS / LibreOffice。

---

## 6. 更新机制（多源回退、低 CPU 重试与静默原位覆盖）

- 彻底弃用易触发未登录 403 限流的 `api.github.com`。
- CI 发布时自动生成静态清单 `latest.json` 并执行 Windows 代码签名（支持 `WINDOWS_CERT_PFX_BASE64` / `WINDOWS_CERT_PASSWORD` 正式证书，未配置时生成 `CN=Folio` 自签名证书及 `Folio-Public.cer`）。
- 客户端按 `Gitee 镜像（若配置） -> 国内加速源（若开启） -> GitHub 官方源` 顺序请求 `latest.json`；启动异步检查失败时采用 `[15s, 60s, 180s]` 低 CPU 退避重试（最多 3 次）。
- 有新版本时侧边栏显示红色徽章与「立即安装」按钮，无新版本时不显示冗余提示；下载完成后通过 NSIS `/S /D=<原安装目录>` 静默覆盖原位置并自动退出主进程。

---

## 7. 构建与发布

- **CI 工作流**：
  - `.github/workflows/ci-check.yml`：非 `main` 分支推送或手动触发时执行 `cargo test --workspace`、前端构建与 `cargo check --release`。
  - `.github/workflows/release-cross-platform.yml`：`main` 分支推送时运行全套测试、构建 Windows x64 NSIS 安装包、生成 `latest.json` 并发布 GitHub Release。
- **体积优化 Profile**（`apps/desktop/src-tauri/Cargo.toml`）：`opt-level = "z"`、`lto = true`、`codegen-units = 1`、`panic = "abort"`、`strip = true`。
- **开发与交付规范**：
  - 每次 UI 变更在推送 GitHub 前，必须先导出最新单文件离线静态 `.html` 原型并**直接以 `.html` 原始文件上传至 Google Drive**（禁止打包为 `.zip`），待确认后再推送构建。
  - 云盘中被替换的旧版文件与旧截图统一移入 `旧版归档_可删除` 文件夹。
  - **零原生 UI 控件红线**：项目**绝对禁止使用任何浏览器/系统原生 UI 控件**（包括原生勾选框 checkbox、原生下拉框 `<select>`、原生滚动条 scrollbar、原生数字微调箭头等），所有交互控件必须全部自绘为统一的现代圆角桌面样式（胶囊式开合拨动开关、自定义浮层下拉菜单、6px 细圆角半透明悬浮滚动条）。
  - 内部开发文档使用 Markdown（`.md`），对外交付文档导出为 Word（`.docx`）；每项改动通过测试后再提交中文 `git commit`。
- **锁文件策略**：根目录 `Cargo.lock` 已从 Git 追踪移除并加入 `.gitignore`，使每次 CI 构建自动解析最新兼容依赖版本（取舍：牺牲绝对可复现构建以保持依赖始终最新；桌面端 `src-tauri` 同样不追踪 lock 文件）。

---

## 8. 依赖版本清单

| 类别 | 依赖名称 | 升级前 | 升级后 | 说明 |
| :--- | :--- | :--- | :--- | :--- |
| Rust (桌面端) | `tauri` / `tauri-build` | `2` / `2` | `2.13` / `2.8` | 桌面框架与构建工具 |
| Rust (桌面端) | `ureq` | `2.12` | `3.5` | 跨大版本升级，改用 `Agent::config_builder()` 与 `into_body()` |
| Rust (桌面端) | `rfd` | `0.15` | `0.18` | 原生文件/文件夹/保存对话框 |
| Rust (桌面端) | `flate2` / `tar` | `1` / `0.4` | `1.1` / `0.4` | Pdfium 插件流式解压 |
| Rust (桌面端) | `serde` / `serde_json` | `1` / `1` | `1.0` / `1.0` | JSON 序列化 |
| Rust (核心) | `lopdf` | `0.42` | `0.47` | PDF 对象解析与编辑（`get_page_content` 适配） |
| Rust (核心) | `pdfium-render` | `0.8` | `0.9` | Pdfium 动态库绑定与渲染 |
| Rust (核心) | `quick-xml` | `0.37` | `0.37`（锁定） | `0.42` 破坏性变更 `QName`/`unescape` API，保留 `0.37` 稳定版 |
| Rust (核心) | `winreg` | `0.55` | `0.56` | Windows COM 注册表检测 |
| Rust (核心) | `clap` | `4.5` | `4.6` | CLI 参数解析 |
| Rust (核心) | `rayon` / `regex` / `tempfile` / `csv` / `thiserror` / `image` / `zip` | `1`/`1`/`3`/`1`/`2`/`0.25`/`9.9` | `1.12`/`1.13`/`3.27`/`1.4`/`2.0`/`0.25`/`9.9` | 核心基础依赖 |
| 前端 (npm) | `@tauri-apps/api` | `^2.1.0` | `^2.13.0` | Tauri 前端桥接库 |
| GitHub Actions | `actions/checkout` | `v4` | `v7` | 消除 Node 20 弃用警告 |
| GitHub Actions | `actions/upload-artifact` | `v4` | `v7` | 构件上传 |
| GitHub Actions | `actions/download-artifact` | `v4` | `v8` | 构件下载 |
| GitHub Actions | `oven-sh/setup-bun` | `v2` | `v2` | Bun 运行时 |
| GitHub Actions | `Swatinem/rust-cache` | — | `v2` | Rust 编译缓存 |

---

## 9. 后续规划（将已实现内核能力接入桌面端 UI）

1. 接入 PDF 页面旋转/删除/重排（`cmd_edit_pdf_pages`）、去水印（`cmd_remove_watermark`）与拼长图（`ipc_pdf_to_long_image`）。
2. 接入 Word 文档对比（`cmd_diff_docx`）、多文档合并与模板批量填充。
3. 接入高保真 PDF 转 Word（`ipc_pdf_to_docx_high_fidelity`）及图片批量处理/长图拼接与有序打印队列。
