---
trigger: always_on
---

# Folio 轻笺 项目现状与开发交付规则（v0.8.5）

本规则适用于 `Folio 轻笺` 项目的全部前后端开发、UI 调整、插件集成、依赖维护、CI 打包与发布流程，必须严格遵守。

---

## 1. 当前项目情况速览（v0.8.5）
- **品牌与定位**：**Folio 轻笺**（`com.folio.desktop`），面向 Windows 64-bit 的纯本地离线 Word（`.docx`）与 PDF 桌面工具箱。
- **技术栈与体量**：Tauri 2.0 + Bun（原生 TypeScript，零框架、零外链）+ Rust 微内核；NSIS 安装包 `Folio_<ver>_x64-setup.exe`（~2.8 MB），客户端热更新包 `folio-update-win-x64.zip`（~3.7 MB）。
- **三层文档转换与质检体系**（已彻底移除 Python / 飞桨 / Pdfium / pdf2docx）：
  1. **主转换引擎 — ONLYOFFICE `x2t`**（按需插件 ~47.5 MB，`folio-x2t-win-x64.zip`）：负责 `PDF → Word`、`OFD → PDF`、`PDF → 高清图片/长图`、`PDF → Markdown`（自动提取图片至 `<文件名>_assets/`）；离线无插件时静默回退本机 Word COM → LibreOffice → 纯 Rust 引擎。
  2. **原生 OCR — `native-ocr`**（按需插件 ~26 MB，`folio-ocr-win-x64.zip`；`crates/core-ocr` 纯 Rust + ONNX Runtime DirectML + PP-OCRv4 / YOLOv8-Layout / SLANet_plus）：开启深度优化时走「x2t 主转换 + 无损版面修整 + 质检 → 仅扫描件/乱码/缺字时触发 OCR」；支持 DirectML GPU / 多核 CPU 自动回退与插件完整性校验。
  3. **转换质量体检**（纯 Rust `<50 ms`，`crates/core-convert/src/quality.rs`）：每次 `PDF → Word` 后自动四维体检（字体乱码、段落与浮空文本框、表格/图片溢出、内容完整度与扫描件检测）并在结果卡输出 0–100 评分。
- **纯 Rust 零依赖内核**：PDF 合并、按页拆分、图片降采样深度压缩、中文防篡改水印（Type0 CIDFont）；Word 无损替换、脱敏清理、图片瘦身、损坏修复；批量重命名预检与执行。
- **本地存储默认路径**（`apps/desktop/src-tauri/src/storage.rs`）：
  - 配置与历史：`%LOCALAPPDATA%\Folio\data\settings.json`、`history.json`（保留最近 200 条）
  - 插件目录：默认 `%LOCALAPPDATA%\Folio\plugins`（设置页可自定义、校验、重下与删除）
  - 运行日志：默认 `<安装目录>\logs\folio-YYYY-MM-DD.log`（设置页可自定义与打开）
- **仓库与镜像**：GitHub 主仓库 `chaoGoogle/folio`，Gitee 国内镜像 `nizhongchao/folio`。

---

## 2. 必须要做的（Must-Dos）

### 2.1 UI 原型与交互体验
- **先出离线静态 HTML 预览**：凡涉及界面布局、样式、按钮、文案或交互调整，必须先更新单文件离线静态 HTML 原型 `preview/folio_preview.html`（当前为未跟踪文件，如需上传云盘评审须直接上传 `.html` 原文件），**经用户确认无问题后，才允许提交代码与触发 CI 打包**。
- **全自绘现代桌面控件**：所有交互控件必须自绘为统一现代圆角桌面风格（胶囊式开合拨动开关、自绘浮层下拉框、6px 细圆角半透明滚动条、自绘范围滑块、统一悬停与按压动效）。
- **首页严格单屏**：默认窗口（`1240×820`）与最小窗口（`960×640`）下均须一屏自适应展示，无上下滚动条、无大片空白；「设置」入口固定在侧边栏左下角。
- **克制提示与并发进度**：顶部悬浮 Toast 全局最多 1 条 + 1.2 秒节流防抖；插件下载经后端 `ACTIVE_DOWNLOADS` 防重与 `folio://plugin-progress` 64 KB 流式推送，按钮内嵌实时百分比进度条，支持双插件并发且切换页面后进度自动恢复。
- **桌面端常驻与引导**：支持系统托盘常驻、关闭窗口行为记忆（每次询问 / 托盘 / 退出）、深浅色及跟随系统主题、安装后首次启动动画开关。

### 2.2 网络、更新与插件策略
- **国内优先与多源回退**：插件与更新下载前先以 4 秒超时探测 Gitee（`nizhongchao/folio`）连通性，通畅优先走 Gitee / 国内加速源，不通自动回退 GitHub（`chaoGoogle/folio`）；统一读取静态 `latest.json` 检查版本。
- **无感免点击更新**：
  - 客户端内优先下载签名后的 `folio-update-win-x64.zip`，后台等待主进程退出 → 0.5 秒原地原子替换 `folio-desktop.exe` → 自动重启新版（零安装向导、零黑框 CMD）。
  - 手动安装包 `Folio_<ver>_x64-setup.exe` 保持 `SilentInstall silent` + `NSIS_HOOK_POSTINSTALL` 自动启动。
  - 启动后台异步检查更新（低 CPU 退避重试 `15s -> 60s -> 180s`），有新版弹窗展示更新日志；设置页合并为单一「检查更新 / 立即更新」按钮，无新版不显示冗余提示。
- **转换前完整性校验**：执行依赖插件（`x2t` / `native-ocr`）或模型权重的操作前，必须校验文件完整性与版本标记，清理 `.part` 残留，缺失或损坏时自动补全。

### 2.3 性能、平台兼容与安全
- **启动零卡顿**：所有耗时 IPC 一律使用 `async fn` + `tauri::async_runtime::spawn_blocking`；检测本机 Word/WPS COM 必须用 `winreg` 读注册表，检测 LibreOffice 仅查路径存在性。
- **Windows 命令行与 DirectML 加固**：
  - Rust 内嵌含双引号的 PowerShell / 命令行脚本必须使用原始字符串 `r#"..."#` 避免 MSVC 编译转义错误。
  - Windows 下必须先预加载插件目录的 `DirectML.dll` (1.15.4) 再加载 `onnxruntime.dll` (1.24.4)，规避 Win10 `0x887A0004`；DirectML 会话保持 `with_memory_pattern(false)`、`with_parallel_execution(false)` 与 `error_on_failure()`。
- **版本与文档同步**：每次升版须同步更新 `apps/desktop/src-tauri/tauri.conf.json`、`apps/desktop/src-tauri/Cargo.toml`、`apps/desktop/package.json`、`apps/desktop/index.html`、`apps/desktop/src/tauriBridge.ts`、`README.md` 与 `docs/PRD.md`；文档必须严格按代码实际实现编写。
- **测试先行与推送后 CI 必检闭环**：
  - 提交前本地通过 `cargo test --workspace` 与前端构建（`cd apps/desktop && bun ./scripts/build.ts`），使用中文 `git commit`。
  - 每次 `git push origin main` 后**必须主动追踪 GitHub Actions**（`gh run watch` / `gh run view`），直至 `build-matrix`、`build-x2t-plugin`、`build-ocr-plugin`、`publish-release` 全部 `success`；任一失败须立即拉取日志定位修复并重推。
- **CI 签名与固定避坑**：
  - CI 自动执行 `signtool.exe` SHA-256 签名（优先 Secrets 正式证书，否则生成 `CN=Folio` 自签名证书并导出 `Folio-Public.cer`）。
  - `publish-release` 保持 `fetch-depth: 0` 以支持同步推送 Gitee；`actions/download-artifact@v8` 扁平目录用 `find release-artifacts -type f` 收集产物。

---

## 3. 绝对不能做的（Must-Nots / 红线）
- **严禁使用任何浏览器/系统原生 UI 控件**：包括原生 checkbox、原生 `<select>`、原生滚动条、原生数字输入框微调箭头等。
- **严禁前端引入任何外部 CDN 资源**（字体、CSS、JS），确保 100% 本地离线可用。
- **严禁未经用户确认静态 HTML 预览就提交 UI 改动并触发发版**；严禁把静态 HTML 预览打包为 `.zip` 上传评审。
- **严禁顶部提示堆叠或用红色进度条报缺文件**：缺文件校验只能走单条顶部 Toast，禁止渲染红色失败进度条。
- **严禁将重型引擎打包进主安装包**：禁止把 `x2t`、`native-ocr` 运行时/模型或 LibreOffice 打入 NSIS 安装包，也禁止自动下载 LibreOffice（仅按需检测）。
- **严禁启动阶段同步起外部子进程或阻塞网络**：禁止调用 `reg` / `powershell` / `soffice --version` 探测外部引擎。
- **严禁直接调用 `api.github.com` 检查更新**，避免未登录 403 限流。
- **严禁破坏品牌与仓库一致性**：禁止混用或回退旧名（`local-doc-toolkit` / `LocalDocToolkit` / `极简文档工具箱`），禁止新建名为 `local-doc-toolkit` 的 GitHub 仓库（保持旧地址重定向）。
- **严禁将敏感凭据或锁文件提交进 Git**：禁止提交 Gitee Token、证书密码、私钥与 `Cargo.lock`；禁止在 GitHub Actions 步骤 `if:` 中直接引用 `secrets.*`（须通过 `env:` 传入并在 `run:` 内判断）。
- **严禁“推完即不管”**：禁止把未通过或失败的 CI 构建留给用户排查。
- **严禁在谷歌云盘执行 `empty-trash`**：清理云盘旧文件一律移入回收站或 `旧版归档_可删除` 目录。
