# Folio 轻笺

基于 Rust + Tauri 2.0 开发的本地离线 Word / PDF 文档处理工具（微内核 + 渲染插件按需下载）。

## 目录结构

- `docs/`：需求说明书与设计文档
- `crates/core-pdf`：PDF 合并、拆分、渲染、水印与文本提取引擎
- `crates/core-docx`：Word (.docx) 无损批量查找替换、资源提取与元数据清理引擎
- `crates/core-convert`：Word / PDF 格式互转适配层（Windows COM / LibreOffice）
- `crates/core-batch`：批量重命名、图片处理与打印队列
- `crates/core-ipc`：统一 IPC 命令层
- `crates/cli`：命令行入口（便于开发测试与批处理脚本调用）
- `apps/desktop`：Folio 轻笺桌面客户端
