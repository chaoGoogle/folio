# AGENTS.md — Folio 轻笺

面向 Windows x64 的纯本地离线 Word (`.docx`) / PDF 桌面工具箱（Tauri 2.0 + Bun 原生 TypeScript 无框架 + Rust 微内核，`com.folio.desktop`）。

## 工作区边界与架构

- **双 Cargo Workspace（易踩坑）**：根目录 `Cargo.toml` 仅包含 `crates/{core-pdf, core-docx, core-convert, core-ocr, core-batch, core-ipc, cli}`，并显式 `exclude = ["apps/desktop/src-tauri"]`；桌面端壳层在 `apps/desktop/src-tauri/Cargo.toml` 独立声明 `[workspace]`。只跑根目录 `cargo test --workspace` **不会**编译或检查桌面端代码。
- **入口**：前端为 `apps/desktop/src/main.ts`（经 `apps/desktop/scripts/build.ts` 打包到 `apps/desktop/dist/`）与 `apps/desktop/src/tauriBridge.ts`；桌面端 Rust IPC 命令与插件/存储模块在 `apps/desktop/src-tauri/src/{lib.rs,plugins.rs,storage.rs}`。
- **三层文档转换体系**（已彻底移除 Python / 飞桨 / Pdfium / pdf2docx）：
  1. **主引擎 `x2t`**（按需插件 `folio-x2t-win-x64.zip`，ONLYOFFICE v10.0.0 C++ 转换核心）：负责 `PDF → Word/Markdown/图片` 与 `OFD → PDF`；无插件时静默回退本机 Word COM → LibreOffice → 纯 Rust。
  2. **原生 OCR `native-ocr`**（按需插件 `folio-ocr-win-x64.zip`，`crates/core-ocr` 纯 Rust + ONNX Runtime DirectML + PP-OCRv4 / YOLOv8-Layout / SLANet_plus）：`PDF → Word` 开启深度优化时走「先 x2t 主转换 + 无损版面修整 + 质检 → 仅扫描件/乱码/缺字时触发 `native-ocr`」。
  3. **纯 Rust 质检**（`crates/core-convert/src/quality.rs`，`<50 ms`）。

## 开发与验证命令

提交前按此顺序本地验证（与 `.github/workflows/ci-check.yml` 一致）：

```powershell
# 1. Rust 核心工作区单测
cargo test --workspace

# 2. 桌面端前端构建（产物输出至 apps/desktop/dist/）
cd apps/desktop; bun install; bun ./scripts/build.ts

# 3. 桌面端 Rust 编译检查（根 workspace 不覆盖，必须单独跑）
cargo check --release --manifest-path apps/desktop/src-tauri/Cargo.toml
```

- **单 crate / 单测**：`cargo test -p core-ipc --test qa_suite`、`cargo test -p core-ocr`。
- **前端类型检查**：在 `apps/desktop` 下运行 `bunx tsc --noEmit`（`tsconfig.json` 为 `strict: true, noEmit: true`）。
- **按需真实引擎 E2E 测试**（未设环境变量时自动跳过）：
  - `x2t`：`FOLIO_X2T_BIN=<x2t.exe路径> cargo test -p core-convert`
  - `native-ocr`：`FOLIO_OCR_TEST_DIR=<插件目录> FOLIO_OCR_TEST_IMG=<测试图.png> cargo test -p core-ocr -- test_native_ocr_e2e_when_env_provided --nocapture`
- **打包 Windows 安装包**（在 `apps/desktop` 下）：`bunx @tauri-apps/cli@2.12.6 build --target x86_64-pc-windows-msvc`（CI 锁定 `2.12.6` 以规避 `nsis_tauri_utils` 哈希校验失败）。

## 关键实现约定与避坑

- **DirectML / ONNX (`crates/core-ocr`)**：`ort` 锁定 `=2.0.0-rc.15`（`load-dynamic` + `directml` + `api-24`）。Windows 下必须先预加载插件目录自带的 `DirectML.dll` (1.15.4) 再加载 `onnxruntime.dll` (1.24.4)（规避 Win10 `0x887A0004`）；DirectML 会话必须保持 `with_memory_pattern(false)`、`with_parallel_execution(false)` 与 `error_on_failure()`（防止静默回退 CPU）。
- **本地存储路径（`apps/desktop/src-tauri/src/storage.rs`）**：
  - 配置与历史：`%LOCALAPPDATA%\Folio\data\{settings.json,history.json}`（历史保留 200 条）
  - 插件目录：默认 `%LOCALAPPDATA%\Folio\plugins\{x2t,native-ocr}`
  - 日志目录：默认 `<安装目录>\logs\folio-YYYY-MM-DD.log`，安装目录只读时自动回退 `%LOCALAPPDATA%\Folio\logs`
- **启动与网络**：耗时 IPC 走 `async fn` + `spawn_blocking`，禁止启动时同步拉起外部进程探测（Word/WPS COM 走 `winreg` 读注册表，LibreOffice 仅查路径）。更新与插件下载 4 秒探测 Gitee（`nizhongchao/folio`）优先、不通回退 GitHub（`chaoGoogle/folio`），统一读静态 `latest.json`（禁用 `api.github.com`）。客户端内走 `folio-update-win-x64.zip` 原子热替换；NSIS 安装包通过 `apps/desktop/src-tauri/windows/hooks.nsh` 启用 `SilentInstall silent` 与安装后自启。
- **版本同步**：`apps/desktop/src-tauri/tauri.conf.json` 是 CI Release 版本的唯一真源；升版须同步 `apps/desktop/src-tauri/Cargo.toml`、`apps/desktop/package.json`、`apps/desktop/index.html`、`apps/desktop/src/tauriBridge.ts`、`README.md` 与 `docs/PRD.md`。

## 红线与发布闭环

- **UI 红线**：涉及界面改动前先更新离线静态预览 `preview/folio_preview.html` 待确认后再提交；严禁浏览器/系统原生控件（checkbox / `<select>` / 原生滚动条等）及任何外部 CDN 资源；首页在 `1240×820` 与 `960×640` 下保持单屏无滚动；顶部 Toast 全局最多 1 条（1.2s 节流），缺文件不渲染红色进度条。
- **主包与安全**：严禁把 `x2t`、`native-ocr` 或 LibreOffice 打入主安装包；仓库不捆绑字体文件；前端 `innerHTML` 动态文本必须经 `escapeHtml()`；`cmd_open_path` 保持协议与可执行扩展名拦截；严禁提交 `Cargo.lock`（已 `.gitignore`）或任何凭据。
- **CI 必检闭环**：非 `main` 分支跑 `.github/workflows/ci-check.yml`；推送 `main` 触发 `.github/workflows/release-cross-platform.yml` 自动签名发版并同步 Gitee（>95 MB 附件走 `gh-proxy.com`）。每次 `git push origin main` 后必须用 `gh run watch` / `gh run view` 跟踪 `build-matrix`、`build-x2t-plugin`、`build-ocr-plugin`、`publish-release` 全部 `success`，失败立即修复重推。Workflow 步骤的 `if:` 中禁止直接引用 `secrets.*`（通过 `env:` 传入在 `run:` 中判断）。
- **延伸规则**：更多交付细节见 `.agents/rules/folio-dev-rules.md`（若其中残留旧版飞桨/Python 描述，以本文件及当前代码/CI 为准）。
