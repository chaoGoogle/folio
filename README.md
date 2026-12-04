# Folio 轻笺

> 纯本地离线 Windows 64-bit Word（`.docx`）与 PDF 桌面工具箱 · **Tauri 2.0 + Bun 原生 TypeScript 无框架 + Rust 微内核**（`com.folio.desktop`，当前版本 v0.8.5）

## 核心架构与特性（v0.8.5）

- **极简微内核安装包（~2.8 MB）**：主安装程序绝不捆绑重型外部引擎，0 ms 异步秒开；所有引擎均为启动后按需下载至可自定义的插件目录（默认 `%LOCALAPPDATA%\Folio\plugins`），支持校验、重下与一键删除释放空间，按钮内嵌实时字节进度条。
- **三层文档转换与质检体系**（已彻底移除 Python / 飞桨 / Pdfium / pdf2docx）：
  1. **主引擎 `x2t`**（按需插件 `folio-x2t-win-x64.zip`，~47.5 MB，ONLYOFFICE v10.0.0 C++ 转换核心）：负责 `PDF → Word / Markdown / 图片`、`OFD → PDF`。其中 `PDF → Markdown` 走「x2t 中间态 DOCX → 纯 Rust OOXML 解析」，保留标题层级、GFM 表格与列表，内嵌图片提取至同目录 `<文件名>_assets/`。无插件时静默回退本机 Word COM → LibreOffice → 纯 Rust。
  2. **原生 OCR `native-ocr`**（按需插件 `folio-ocr-win-x64.zip`，~26 MB；`crates/core-ocr` 纯 Rust + ONNX Runtime DirectML + PP-OCRv4 / YOLOv8-Layout / SLANet_plus）：`PDF → Word` 开启深度优化（界面开关「扫描件 / 乱码自动启用高精度 OCR」）后走「x2t 主转换 + 无损版面修整 + 质检 → 仅扫描件/乱码/缺字时触发原生 OCR」；未开启时仅走主引擎极速转换。`PDF → Markdown` 另有「开启原生 ONNX 深度 OCR」开关用于纯扫描件 PDF。
  3. **纯 Rust 质检**（`crates/core-convert/src/quality.rs`，`<50 ms`）：每次 `PDF → Word` 后自动检查字体与乱码、段落与浮空文本框占比、表格/图片页面溢出、文本保留率，输出 0–100 质量评分与问题明细。
- **纯 Rust 零依赖文档处理**：PDF 合并、按页码拆分、图片降采样深度压缩、防篡改中文水印（Type0 CIDFont）、Word 无损替换、脱敏清理、图片瘦身、损坏修复、批量重命名预检与执行，全部纯本地离线运行。
- **无感免点击自动更新**：
  - 更新与插件下载 4 秒探测 Gitee（`nizhongchao/folio`）优先，不通回退 GitHub（`chaoGoogle/folio`），统一读静态 `latest.json`（禁用 `api.github.com`）。
  - 客户端内更新走 `folio-update-win-x64.zip` 原子热替换（自动退出 → 替换 → 重启，零安装向导、零黑框 CMD）。
  - 手动双击 `Folio_<ver>_x64-setup.exe` 通过 `apps/desktop/src-tauri/windows/hooks.nsh` 启用 `SilentInstall silent` + 安装后自启。
  - 启动检测到新版本自动弹窗展示更新日志；设置页合并为单一「检查更新 / 立即更新」按钮。
- **零原生丑控件 UI**：全套自定义下拉框、滑动开关、范围滑块与滚动条；顶部 Toast 全局最多 1 条（1.2 s 节流）；支持浅色 / 深色 / 跟随系统主题、系统托盘最小化、自定义插件与日志路径。

## 目录结构

```text
local-doc-toolkit/
├── apps/desktop/                     # Tauri 2.0 前端与桌面端 Rust 壳层（独立 Cargo workspace）
│   ├── index.html                    # 主界面（PDF / Word / 格式转换 / 历史 / 设置）
│   ├── src/                          # main.ts、styles.css、tauriBridge.ts
│   ├── scripts/build.ts              # Bun 打包脚本，产物输出至 dist/
│   ├── dist/                         # 前端构建产物
│   └── src-tauri/                    # lib.rs（IPC 命令）、plugins.rs、storage.rs、tauri.conf.json
├── crates/                           # 根 Cargo workspace 成员
│   ├── core-pdf/                     # 纯 Rust PDF 合并、拆分、压缩、中文水印
│   ├── core-docx/                    # 纯 Rust DOCX 无损替换、脱敏、瘦身、修复
│   ├── core-convert/                 # x2t 适配、OFD 解析、Markdown 提图、质量体检
│   ├── core-ocr/                     # 纯 Rust ONNX Runtime DirectML 原生 OCR 与版面重建
│   ├── core-batch/                   # 批量重命名预检与安全执行、图片批处理、打印队列
│   ├── core-ipc/                     # 统一 IPC 请求/响应契约与自动化测试套件
│   └── cli/                          # 命令行工具
├── preview/folio_preview.html        # 离线静态 UI 预览（界面改动前先更新待确认）
├── docs/                             # PRD、安全审计、开源许可
├── .agents/rules/folio-dev-rules.md  # 延伸交付规则
└── .github/workflows/                # ci-check.yml、release-cross-platform.yml
```

> **双 Cargo workspace 易踩坑**：根 `Cargo.toml` 显式 `exclude = ["apps/desktop/src-tauri"]`，桌面端壳层在 `apps/desktop/src-tauri/Cargo.toml` 独立声明 `[workspace]`。只跑根目录 `cargo test --workspace` **不会**编译或检查桌面端代码。

## 本地开发与验证命令

提交前按此顺序本地验证（与 `.github/workflows/ci-check.yml` 一致）：

```powershell
# 1. Rust 核心工作区单测
cargo test --workspace

# 2. 桌面端前端构建（产物输出至 apps/desktop/dist/）
cd apps/desktop; bun install; bun ./scripts/build.ts

# 3. 桌面端 Rust 编译检查（根 workspace 不覆盖，必须单独跑）
cargo check --release --manifest-path apps/desktop/src-tauri/Cargo.toml
```

```powershell
# 单 crate / 单测
cargo test -p core-ipc --test qa_suite
cargo test -p core-ocr

# 前端类型检查（在 apps/desktop 下，tsconfig.json 为 strict + noEmit）
bunx tsc --noEmit

# 按需真实引擎 E2E 测试（未设环境变量时自动跳过）
$env:FOLIO_X2T_BIN = "<x2t.exe 路径>"; cargo test -p core-convert
$env:FOLIO_OCR_TEST_DIR = "<插件目录>"; $env:FOLIO_OCR_TEST_IMG = "<测试图.png>"
cargo test -p core-ocr -- test_native_ocr_e2e_when_env_provided --nocapture

# 打包 Windows 安装包（在 apps/desktop 下；CI 锁定 2.12.6 规避 nsis_tauri_utils 哈希校验失败）
bunx @tauri-apps/cli@2.12.6 build --target x86_64-pc-windows-msvc
```

## 关键实现约定

- **DirectML / ONNX**（`crates/core-ocr`）：`ort` 锁定 `=2.0.0-rc.15`（`load-dynamic` + `directml` + `api-24`）。Windows 下必须先预加载插件目录自带的 `DirectML.dll` (1.15.4) 再加载 `onnxruntime.dll` (1.24.4)，规避 Win10 `0x887A0004`；DirectML 会话必须保持 `with_memory_pattern(false)`、`with_parallel_execution(false)` 与 `error_on_failure()`，杜绝静默回退 CPU。
- **本地存储路径**（`apps/desktop/src-tauri/src/storage.rs`）：
  - 配置与历史：`%LOCALAPPDATA%\Folio\data\{settings.json,history.json}`（历史保留 200 条）
  - 插件目录：默认 `%LOCALAPPDATA%\Folio\plugins\{x2t,native-ocr}`
  - 日志目录：默认 `<安装目录>\logs\folio-YYYY-MM-DD.log`，安装目录只读时回退 `%LOCALAPPDATA%\Folio\logs`
- **启动与网络**：耗时 IPC 走 `async fn` + `spawn_blocking`，禁止启动时同步拉起外部进程探测（Word/WPS COM 读注册表，LibreOffice 仅查路径）。
- **版本同步**：`apps/desktop/src-tauri/tauri.conf.json` 是 CI Release 版本的唯一真源；升版须同步 `apps/desktop/src-tauri/Cargo.toml`、`apps/desktop/package.json`、`apps/desktop/index.html`、`apps/desktop/src/tauriBridge.ts`、本文件与 `docs/PRD.md`。

## 红线与发布闭环

- **UI 红线**：涉及界面改动前先更新 `preview/folio_preview.html` 待确认后再提交；严禁浏览器/系统原生控件（checkbox、`<select>`、原生滚动条等）及任何外部 CDN 资源；首页在 `1240×820` 与 `960×640` 下保持单屏无滚动；顶部 Toast 全局最多 1 条（1.2 s 节流），缺文件不渲染红色进度条。
- **主包与安全**：严禁把 `x2t`、`native-ocr` 或 LibreOffice 打入主安装包；仓库不捆绑字体文件；前端 `innerHTML` 动态文本必须经 `escapeHtml()`；`cmd_open_path` 保持协议与可执行扩展名拦截；严禁提交 `Cargo.lock`（已 `.gitignore`）或任何凭据。
- **CI 必检闭环**：非 `main` 分支跑 `.github/workflows/ci-check.yml`；推送 `main` 触发 `.github/workflows/release-cross-platform.yml` 自动签名发版并同步 Gitee（>95 MB 附件走 `gh-proxy.com`）。每次 `git push origin main` 后必须用 `gh run watch` / `gh run view` 跟踪 `build-matrix`、`build-x2t-plugin`、`build-ocr-plugin`、`publish-release` 全部 `success`，失败立即修复重推。Workflow 步骤的 `if:` 中禁止直接引用 `secrets.*`（通过 `env:` 传入在 `run:` 中判断）。
- **延伸规则**：更多交付细节见 `.agents/rules/folio-dev-rules.md`（若其中残留旧版飞桨/Python 描述，以 `AGENTS.md` 及当前代码/CI 为准）。
