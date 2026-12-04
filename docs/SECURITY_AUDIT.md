# Folio 轻笺 · 安全漏洞扫描与代码重构审计报告

- 依赖漏洞库：OSV.dev 实时批量扫描（覆盖 Rust + npm 共 **525** 个开源包）
- 修复后真实安全漏洞（CVE / DoS / RCE）检出：**0 个**（仅剩 1 条上游间接依赖 `chrono 0.4.45` 的 `RUSTSEC-2026-0543` unmaintained 提示，非安全漏洞；本项目直接依赖已替换为 `jiff 0.2`）

## 1. 依赖漏洞扫描与修复记录

| 组件 | 修复前版本 | 检出公告 | 处理措施 | 修复后状态 |
| :--- | :--- | :--- | :--- | :--- |
| `quick-xml` | `0.37.5` | `RUSTSEC-2026-0194`, `RUSTSEC-2026-0195`（XML 属性去重二次方 DoS / `NsReader` 内存耗尽） | 升级至 `0.41.0` 并适配 `normalized_value` / `xml_content` API | **已修复（0 漏洞）** |
| `chrono` | `0.4.45` | `RUSTSEC-2026-0543`（unmaintained 维护提示，无安全漏洞） | 本项目直接依赖已替换为 `jiff 0.2`（仅 `lopdf` 上游间接引用） | **直接依赖已清除** |

## 2. 源码静态安全审计与加固
- **后端路由审计**：核查 `apps/desktop/src-tauri/src/lib.rs` 全部 36 个 `#[tauri::command]` 接口，确认全部与前端功能一一对应，**无废弃或未授权测试路由**。
- **`cmd_open_path` 路径与扩展名加固**：拦截 URL 协议（`://`）、UNC / 绝对路径（`\\` / `//` / `/`）、不存在路径，以及 27 种高危可执行/脚本扩展名（`.exe/.bat/.cmd/.ps1/.vbs/.vbe/.js/.jse/.msi/.msp/.scr/.com/.pif/.lnk/.reg/.hta/.dll/.sh/.url/.cpl/.msc/.wsf/.wsh/.jar/.chm/.scf/.iso`），防止误触发任意程序执行。
- **前端 DOM XSS 加固**：在 `apps/desktop/src/main.ts` 引入 `escapeHtml()`，对所有 `innerHTML` 模板中的动态文本（错误文案、质量体检问题、文件名、历史摘要、插件名称/详情、下拉框选项）执行严格 HTML 实体转义。
- **更新源白名单**：`cmd_pull_update` 强制校验受信任 GitHub/Gitee Release 域名，防止恶意重定向。
- **既有安全回归测试**：`crates/core-ipc/tests/qa_suite.rs` 持续覆盖 Zip Slip 路径穿越拦截、XXE 实体注入拦截、PowerShell 单引号注入转义与畸形输入防 Panic。

## 3. 前端清理、字体合规与中文注释复核
- **前端无用代码清理**：删除 `apps/desktop/src/styles.css` 中 10 个已废弃未引用的 CSS 类定义，减小样式体积。
- **商用字体合规核查**：仓库内无任何第三方字体文件分发；UI 与导出默认采用系统自带字体名，避免商业字体侵权风险。
- **函数中文注释覆盖率**：非测试函数全仓补齐中文文档注释并完成自动化覆盖校验（Rust `383/383`、TypeScript `62/62`，遗漏数 `0`）。
