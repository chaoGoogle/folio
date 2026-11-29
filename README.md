# Folio 轻笺

基于 Rust + Tauri 2.0 开发的 Windows 本地离线 Word / PDF 文档处理工具（微内核 + 渲染插件按需下载，安装包约 2.6 MB）。

- **下载最新版**：[GitHub Releases](https://github.com/chaoGoogle/folio/releases/latest)
- **产品与架构文档**：[docs/PRD.md](./docs/PRD.md)

## 核心功能

- **PDF 工具**：保序合并、按页码范围拆分、流压缩优化、自定义文字水印（桌面端已上线）；页面编辑、去水印、拼长图、图片转 PDF（内核已实现）。
- **Word 工具（`.docx`）**：XML 级无损批量查找替换、元数据/批注脱敏清理、图片瘦身、损坏修复（桌面端已上线）；文档对比、合并、模板填充（内核已实现）。
- **转换与批量**：PDF 转 Word、PDF 转图片（Pdfium 插件首次使用自动下载）、PDF 转 Markdown、OFD 转 PDF、批量重命名预检。

## 目录结构

- `apps/desktop`：Folio 轻笺 Tauri 2.0 桌面客户端（`src/` 前端 + `src-tauri/` Rust 后端）
- `crates/core-pdf`：PDF 合并、拆分、压缩、水印、渲染与转图引擎
- `crates/core-docx`：Word (`.docx`) 无损替换、脱敏、瘦身、修复、合并与对比引擎
- `crates/core-convert`：PDF→DOCX/MD、OFD→PDF 与外部引擎适配层
- `crates/core-batch`：批量重命名、图片批处理与打印队列
- `crates/core-ipc`：统一 JSON IPC 命令层
- `crates/cli`：`folio-cli` 命令行入口
- `docs/PRD.md`：完整产品需求与架构文档

## 开发与构建

```bash
# 运行 Rust 工作区测试
cargo test --workspace

# 构建桌面端前端
cd apps/desktop && bun install && bun ./scripts/build.ts

# 构建桌面端发布包
cd apps/desktop && bunx @tauri-apps/cli build
```
