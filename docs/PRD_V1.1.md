# 本地文档处理工具（Word 与 PDF）需求与架构设计方案（V1.1）

- **文档状态**：方案与原型定稿阶段（原型确认后进入正式编码）
- **目标平台**：Windows 10 / Windows 11（x64）
- **选定架构**：方案 1 — Tauri 2.0 + Bun 前端 + Rust 核心引擎
- **文档规范**：内部开发文档统一使用 Markdown（`.md`），对外交付统一导出为 Word（`.docx`）

## 1. 项目定位

纯本地、完全离线、轻量高性能的 Windows 桌面文档处理工具，解决在线转换隐私泄露、商业软件限流收费与大批量处理卡顿问题。

## 2. 功能模块规划

### 2.1 PDF 处理模块
- **V1.0**：合并、拆分与页面编辑（旋转/删除/提取）、PDF 与图片互转、批量水印（实时预览）、加解密、文本/图片提取
- **V2.0**：体积压缩、本地离线 OCR

### 2.2 Word（`.docx`）处理模块
- **V1.0**：无损批量查找替换（正文/表格/页眉页脚，支持 Diff 预览）、资源提取（文本/表格/原图）、元数据与批注清理
- **V2.0**：Excel/CSV 模板批量生成合同/证书、多文档合并

### 2.3 格式互转模块
- **V1.0**：Word（`.docx`/`.doc`）→ PDF（优先通过 `windows-rs` 调用本机 Microsoft Word / WPS COM 接口，无 Office 时回退支持 LibreOffice Headless）；PDF → Markdown/纯文本
- **V2.0**：PDF → Word（评估专用引擎）

## 3. 技术栈选型（已锁定）

- **桌面容器**：Tauri 2.0（复用 Windows 原生 WebView2）
- **前端工程**：Bun（包管理、脚本运行、类型检查与构建）+ TypeScript + Tailwind CSS
- **Rust 核心引擎**：
  - `lopdf`：PDF 结构级合并、拆分、页面编辑
  - `pdfium-render`：PDF 高保真渲染、缩略图、转图片与文本提取
  - `zip` + `quick-xml` + `docx-rs`：`.docx` 无损批量替换与生成
  - `windows-rs`：Windows COM 接口调用本机 Word/WPS 转 PDF
  - `rayon`：多核并行批处理

## 4. 交互原型与目录规范

- **三栏桌面布局**：左侧功能导航 + 中间主工作区（拖放/缩略图网格/实时预览）+ 右侧参数面板 + 底部可展开任务队列
- **原型文件**：`docs/ui_prototype.html`
- **Cargo Workspace**：`crates/core-pdf`、`crates/core-docx`、`crates/core-convert`、`crates/cli`、`apps/desktop`（待原型定稿后创建）
