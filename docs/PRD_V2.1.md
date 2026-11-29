# Folio 轻笺 需求与架构文档 V2.1（v0.4.0）

## 1. 品牌与产品定位

- **产品名称**：**Folio 轻笺**（原 LocalDocToolkit / 极简文档工具箱）
- **应用标识**：`com.folio.desktop`
- **安装包命名**：`Folio_<version>_x64-setup.exe`（仅打包 NSIS 安装程序）

## 2. 方案 C：微内核 + 按需插件架构

- **纯 Rust 微内核**：安装包内只保留纯 Rust 核心（PDF 合并/拆分/压缩/水印、Word 替换/脱敏/瘦身/修复、PDF 转 Markdown/Word、OFD 转 PDF、批量重命名），**不再随安装包捆绑 `pdfium.dll`**。
- **Pdfium 渲染插件按需拉取**：用户首次使用「PDF 转图片」功能时，若本地不存在，自动从公开 Release 源流式下载并解压 `pdfium.dll` 至 `%LOCALAPPDATA%\Folio\plugins\pdfium.dll`，之后永久离线复用。
- **外部排版引擎（仅检测、不自动下载）**：LibreOffice 安装包约 350 MB，不纳入自动下载；仅当用户在工作台点击「重新探测」时，通过注册表与路径检查本机是否已安装 Word / WPS / LibreOffice，且**不启动任何外部子进程**。

## 3. 零限流更新机制（`latest.json`）

- 彻底弃用易触发未登录 60 次/小时 403 限流的 `api.github.com`。
- CI 发版时自动生成静态清单 `latest.json`（含 `version`、`tag`、`name`、`notes`、`published_at`、`release_url` 及各资产的 `name`、`url`、`size`、`sha256`），随 Release 一并上传。
- 客户端直接请求 `https://github.com/<repo>/releases/latest/download/latest.json`（8 秒超时），走 GitHub 静态 CDN，无 API 限流。

## 4. 启动零卡顿与异步约束

- **启动零阻塞**：前端启动阶段不调用外部引擎探测，先即时渲染静态引擎状态卡片；更新检查延迟 2.5 秒在后台异步执行。
- **纯异步命令**：所有耗时 IPC 命令（更新检查、安装包拉取、引擎探测、插件下载、文档处理）全部使用 `async fn` + `tauri::async_runtime::spawn_blocking` 在后台线程池执行，不阻塞 UI 主线程。
- **无子进程探测**：Windows COM 探测改用 `winreg` 直接读取 `HKEY_CLASSES_ROOT`，LibreOffice 探测仅检查可执行文件是否存在，不再拉起 `reg` 或 `soffice --version`。

## 5. 体积优化配置

在 `apps/desktop/src-tauri/Cargo.toml` 启用 Release 瘦身配置：

- `opt-level = "z"`
- `lto = true`
- `codegen-units = 1`
- `panic = "abort"`
- `strip = true`
