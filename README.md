# Folio 轻笺

基于 Rust + Tauri 2.0 开发的 Windows 本地离线 Word / PDF 文档处理工具（纯 Rust 微内核 + 渲染插件按需下载，安装包约 2.8 MB，无需安装 Office / WPS）。

- **下载最新版**：[GitHub Releases](https://github.com/chaoGoogle/folio/releases/latest)
- **产品与架构文档**：[docs/PRD.md](./docs/PRD.md)

## 核心功能（v0.5.4）

- **PDF 工具**：保序合并、按页码范围拆分、流压缩优化、自定义中英文防篡改水印（Type0 CIDFont 中文无乱码）；内核另已实现页面旋转/删页、去水印、拼长图、图片转 PDF。
- **Word 工具（`.docx`）**：XML 级跨 Run 无损批量查找替换、作者/日期/批注脱敏清理（严格兼容 Word Schema）、内嵌图片瘦身、损坏归档修复；内核另已实现文档对比、多文档合并、CSV 模板填充。
- **转换与批量**：PDF 转 Word、PDF 转高清图片（Pdfium 渲染插件按需下载与安装后引导）、PDF 转 Markdown、OFD 电子发票转 PDF（支持中文 CIDFont 渲染）、文件夹批量重命名预检。
- **桌面体验与设置**：
  - 零原生 UI 控件设计（自绘胶囊开关、浮层下拉菜单、滑块、细圆角滚动条与顶部悬浮 Toast 弹窗反馈）。
  - 主题支持**跟随系统 / 浅色 / 深色**，提供**启动动画开关**与系统托盘常驻后台。
  - **版本更新中心已整合进设置页**，支持国内加速源拉取静态 `latest.json` 并执行 NSIS `/S` 静默原位覆盖安装。
  - 支持自定义**插件下载目录**与**日志存放路径**（日志默认保存在当前程序安装目录的 `logs` 文件夹）。

## 目录结构

- `apps/desktop`：Folio 轻笺 Tauri 2.0 桌面客户端（`src/` TypeScript 前端 + `src-tauri/` Rust 后端）
- `crates/core-pdf`：PDF 合并、拆分、压缩、中英文水印、渲染与转图引擎
- `crates/core-docx`：Word (`.docx`) 无损替换、脱敏、瘦身、修复、合并与对比引擎
- `crates/core-convert`：PDF→DOCX/MD、OFD→PDF 与外部引擎适配层
- `crates/core-batch`：批量重命名、图片批处理与打印队列
- `crates/core-ipc`：统一 JSON IPC 命令层
- `crates/cli`：`doc-cli` 命令行入口
- `docs/PRD.md`：完整产品需求、开发规范与架构文档

## 开发与构建

```bash
# 运行 Rust 工作区测试
cargo test --workspace

# 构建桌面端前端
cd apps/desktop && bun install && bun ./scripts/build.ts

# 构建桌面端发布包
cd apps/desktop && bunx @tauri-apps/cli build
```
