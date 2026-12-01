# Folio 轻笺

> 纯本地离线 Windows 64-bit Word（`.docx`）与 PDF 桌面工具箱 · **Tauri 2.0 + Bun + Rust 微内核架构**

## 核心架构与特性（v0.8.3）

- **极简微内核安装包（~2.8 MB）**：主程序安装包绝不捆绑重型外部引擎，0ms 异步秒开；所有重型转换引擎均在启动后按需下载至可自定义的插件目录（默认 `%LOCALAPPDATA%\Folio\plugins`），支持按钮内嵌实时字节进度条。
- **三层文档转换与质检体系**：
  1. **主转换引擎 — ONLYOFFICE `x2t`（按需插件，~47.5 MB）**：原生 C++ 转换核心，支持高保真 `PDF → Word (.docx)`、国标 `OFD → PDF`、`PDF → 高清图片/长图`，以及 `PDF → Markdown`（自动保留标题、GFM 表格、列表，并将内嵌图片提取保存至同目录 `<文件名>_assets/`）。
  2. **专业排版与 OCR 恢复 — 飞桨 PaddleOCR `PP-StructureV3`（按需便携插件）**：在 `PDF → Word` 开始前提供「开启飞桨深度排版恢复」开关，开启后直接全程走飞桨进行扫描件 OCR、复杂表格与多栏版面重建；内置纯 Rust 硬件画像，按本机 CPU 核数 / 内存 / NVIDIA 独显自动分档（**轻量模型档** / **全量模型档**），并带版本校验标记自动淘汰旧包。
  3. **Folio 转换质量体检（纯 Rust 零依赖，<50 ms）**：每次 `PDF → Word` 完成后自动检测字体与乱码、段落与浮空文本框占比、表格/图片超宽页面溢出及文本保留率，在结果卡片直接输出质量评分与问题明细。
- **纯 Rust 零依赖文档处理**：PDF 合并、按页码拆分、图片降采样深度压缩、防篡改中文水印（Type0 CIDFont）、Word 无损替换、脱敏清理、图片瘦身、损坏修复、批量重命名预检与执行，全部纯本地离线运行。
- **无感免点击自动更新**：
  - 客户端内更新走 **`folio-update-win-x64.zip` 0.5 秒原地热替换**（自动退出 → 原子替换 → 自动重启，零安装向导、零黑框 CMD）。
  - 手动双击 `Folio_<ver>_x64-setup.exe` 也已启用 `SilentInstall silent` + 安装后自动启动。
  - 启动检测新版本自动弹窗展示更新日志，设置页合并为单一「检查更新 / 立即更新」按钮。
- **零原生丑控件 UI**：全套自定义下拉框、滑动开关、范围滑块、单条防堆叠节流顶部 Toast（1.2 秒防抖），支持浅色 / 深色 / 跟随系统主题、系统托盘最小化、自定义插件与日志路径。

## 目录结构

```text
local-doc-toolkit/
├── apps/desktop/              # Tauri 2.0 + Bun 前端与桌面端 Rust 壳层
│   ├── index.html             # 主界面（PDF / Word / 格式转换 / 历史 / 设置）
│   ├── src/                   # TypeScript 交互逻辑、Tauri 桥接与现代样式
│   └── src-tauri/             # 插件管理、硬件画像、热替换更新与 IPC 命令
├── crates/
│   ├── core-pdf/              # 纯 Rust PDF 合并、拆分、压缩、中文水印
│   ├── core-docx/             # 纯 Rust DOCX 无损替换、脱敏、瘦身、修复
│   ├── core-convert/          # x2t 适配、纯 Rust 转换、Markdown 提图与质量体检
│   ├── core-batch/            # 批量重命名预检与安全执行
│   ├── core-ipc/              # 统一 IPC 请求/响应契约与自动化测试套件
│   └── cli/                   # 命令行工具
├── scripts/
│   ├── pp_structure_worker.py # 飞桨 PP-StructureV3 轻量/全量双档位转换脚本
│   └── test_ppstructure_e2e.py# Windows CI 飞桨真实扫描件表格 PDF 端到端测试
└── .github/workflows/         # Windows x64 全自动测试、双插件打包与签名发布
```

## 本地开发与 CI 构建规范

```bash
# 运行 Rust 全工作区单元测试（零跳过）
cargo test --workspace

# 构建桌面端前端
cd apps/desktop && bun install && bun ./scripts/build.ts
```

> **CI 推送后必检规范**：每次推送 `main` 后，必须主动跟踪 GitHub Actions（`gh run watch` / `gh run view`）直至 `build-matrix`、`build-x2t-plugin`、`build-ppstructure-plugin` 与 `publish-release` 全部变绿成功；若任一任务失败，必须第一时间读取失败日志并修复重推，严禁将未通过的构建交给用户排查。
