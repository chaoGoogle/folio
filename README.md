# local-doc-toolkit

基于 Rust 开发的 Windows 本地离线 Word / PDF 文档处理工具。

## 目录结构

- `docs/`：需求说明书与设计文档
- `crates/core-pdf`：PDF 合并、拆分、渲染、水印与文本提取引擎
- `crates/core-docx`：Word (.docx) 无损批量查找替换、资源提取与元数据清理引擎
- `crates/core-convert`：Word / PDF 格式互转适配层（Windows COM / LibreOffice）
- `crates/cli`：命令行入口（便于开发测试与批处理脚本调用）
