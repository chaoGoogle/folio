# Folio 轻笺 · 产品需求与技术架构说明（v0.6.8）

## 1. 产品定位与核心原则
Folio 轻笺是一款面向 Windows 64-bit 用户的**纯本地离线 Word（`.docx`）与 PDF 文档工具箱**，基于 **Tauri 2.0 + Bun + Rust** 构建。

核心工程铁律：
1. **极简微内核安装包（~2.8 MB）**：主安装程序严禁打包重型第三方引擎；重型插件在启动后按需下载至用户可自定义路径（默认 `%LOCALAPPDATA%\Folio\plugins`），支持校验、重下与一键删除释放空间。
2. **数据绝对本地离线**：除按需拉取版本更新清单与引擎插件外，所有文档读写、解析、OCR 与转换 100% 在本机完成，不上传任何文档内容。
3. **零原生粗糙控件与克制提示**：全套自定义开关、下拉框、滑块与滚动条；顶部悬浮 Toast 严格保持**全局最多 1 条防堆叠 + 1.2 秒节流防抖**；缺文件校验统一走顶部提示，不渲染红色失败进度条。

---

## 2. 三层文档转换与质量闭环架构

### 第一层：主转换引擎 — ONLYOFFICE `x2t`（按需插件，~47.5 MB）
- 来源：从官方 `ONLYOFFICE/DesktopEditors v10.0.0` 裁剪提取纯 C++ `converter/` 核心与 `default/zh-CN/en-US` 模板，打包为 `folio-x2t-win-x64.zip`。
- 覆盖能力：
  - **PDF → Word (.docx)**：默认极速高保真转换（离线无插件时静默回退至本机 Word COM → LibreOffice → 纯 Rust 图文引擎）。
  - **OFD → PDF**：优先调用原生 `OFDFile.dll`，无插件时回退纯 Rust 解析器。
  - **PDF → 高清图片 / 长图**：通过 `<TaskQueueDataConvert>` XML 一次性渲染多页并自动解包或纵向拼接。
  - **PDF → Markdown (.md)**：走 `PDF → x2t 中间态 DOCX → 纯 Rust OOXML 解析`，保留标题层级、GFM 表格、列表、粗斜体，并自动将内嵌图片提取保存至同目录 `<文件名>_assets/img_001.png`。

### 第二层：专业排版与 OCR 恢复 — 飞桨 PaddleOCR `PP-StructureV3`（按需便携插件）
- **交互入口**：在「格式转换 → PDF 转 Word」面板提供转换前开关 **「开启飞桨 PP-StructureV3 深度排版与 OCR 恢复」**。开启后直接全程走飞桨转换，无需先转完再二次选择。
- **硬件自适应分档（纯 Rust 自动画像）**：
  - 自动检测 CPU 逻辑核数、总物理内存、NVIDIA 独显与显存：
    - **全量模型档（`full`）**：内存 `>= 16 GB` 且（NVIDIA 显存 `>= 8 GB`，或无 NVIDIA 独显但 CPU `>= 8` 核），启用 `PP-DocLayout_plus-L` + `PP-OCRv5_server` + `SLANeXt` 表格 + 公式 + 印章。
    - **轻量模型档（`lite`）**：其他普通办公本自动推荐，启用 `PP-DocLayout-M` + `PP-OCRv5_mobile` + 基础表格识别，省内存且响应快。
  - 设置页展示本机硬件画像，同时允许手动覆盖为「自动分档 / 强制轻量 / 强制全量」。
  - 强制 GPU 模式在 CUDA 不可用或 GPU 初始化/推理失败时明确报错，不静默回退 CPU；自动模式保留 CPU 回退。模型加载及推理静默时每 5 秒更新一次状态，避免长时间无反馈。
- **便携运行时与自动版本校验**：
  - 基于 Python 3.11.9 Windows 嵌入式环境打包 `paddlepaddle` + `paddleocr[doc-parser]` + `pypdfium2` + `python-docx` + `beautifulsoup4`（`folio-ppstructurev3-win-x64.zip`），强制关闭 Windows PIR oneDNN 异常路径（`enable_mkldnn=False`）。
  - 写入 `.folio_pp_ver` 版本标记，自动识别并淘汰旧版缺依赖缓存包。
  - 模型权重按当前档位通过飞桨国内源（`PADDLE_PDX_MODEL_SOURCE=BOS`）按需缓存在 `plugin_dir/pp-structurev3/models/`。

### 第三层：Folio 转换质量体检（纯 Rust 零依赖，<50 ms）
- 每次 `PDF → Word` 完成后自动对输出 `.docx` 与源 `.pdf` 执行四维体检：
  1. **字体与乱码**：扫描 `word/fontTable.xml` 与 `word/document.xml` 中的 `□` / `U+FFFD` 替换符。
  2. **段落与浮空文本框**：统计段落数与 `<w:txbxContent>` 浮空文本框占比。
  3. **表格与图片页面溢出**：对比 `<w:tblGrid>` 列宽总和、`<wp:extent>` 图片宽与页面版心宽度（`pgSz - pgMar`）。
  4. **内容完整度与扫描件检测**：对比源 PDF 与输出 DOCX 文本量，识别低文字密度扫描件。
- 在转换结果卡片直接呈现 **0–100 质量评分、等级徽章、核心指标与问题明细**。

---

## 3. 无感更新与交互体验规范
1. **单按钮检查更新与启动日志弹窗**：
   - 设置页「版本更新与网络加速」合并为**唯一按钮**：默认「检查更新」，发现新版本原地切换为蓝色「立即更新 vX.Y.Z」，无多余按钮和「重新检查更新」文案。
   - 启动自动检测到新版本时，直接弹出 `#update-modal` 展示完整更新日志，提供「暂不更新 / 立即更新」。
2. **双路径零点击静默安装与自动重启**：
   - **客户端内更新**：优先下载签名后的 `folio-update-win-x64.zip`（~3.7 MB），由隐藏后台进程等待退出 → 0.5 秒原地原子替换 `folio-desktop.exe` → 自动重启新版 Folio，零 NSIS 向导、零黑框 CMD。
   - **手动双击安装包**：`Folio_<ver>_x64-setup.exe` 内置 `SilentInstall silent` 与 `NSIS_HOOK_POSTINSTALL` 自动启动钩子，双击直接静默完成安装并打开软件。
3. **插件下载按钮内嵌实时进度条（支持多插件并发与切页状态保留）**：后端 `ACTIVE_DOWNLOADS` 维护活跃下载表并防同插件重复点击，前端全局单监听同步进度；双插件并发下载互不覆盖，切换页面再返回设置时进度条自动恢复。
   - 后端 64 KB 分块流式推送 `folio://plugin-progress` 事件，按钮内部直接呈现进度填充与实时百分比（`下载中 XX%` / `解压校验 XX%`），顶部仅展示单条「插件下载中…」提示。

---

## 4. 质量保障与 Windows 真机自动化门禁（GitHub Actions）
每次推送 `main` 必须同时通过三项 Windows x64 真机门禁方可发布 Release：
1. `build-matrix`：46+ 项 Rust 核心单测 + Bun 前端构建 + Tauri 2.0 签名打包（输出 NSIS 安装包 + `folio-update-win-x64.zip`）。
2. `build-x2t-plugin`：Windows 真机实测 `x2t.exe` 执行 `PDF → DOCX`、`OFD → PDF`、`2 页 PDF → PNG`。
3. `build-ppstructure-plugin`：Windows 真机运行 `scripts/test_ppstructure_e2e.py`，使用真实扫描件表格 PDF 验证 `PP-StructureV3` 端到端识别与 `.docx` 生成。

### 推送后 CI 自动巡检与修复规范（开发铁律）
- **禁止“推完即不管”**：每次 `git push origin main` 后，开发者/AI 代理**必须主动追踪 GitHub Actions 构建流水线**（`gh run watch` / `gh run view`），直至 `build-matrix`、`build-x2t-plugin`、`build-ppstructure-plugin` 与 `publish-release` **全部任务状态为 `success`**，严禁把失败日志或排查工作留给用户。
- **失败即闭环修复**：只要任一 CI 任务出现编译错误、编码异常、单测或端到端冒烟失败，必须立即拉取失败日志定位根因、在本地修复并补齐验证后重新推送，直到整条 Release 流水线全绿发布。
