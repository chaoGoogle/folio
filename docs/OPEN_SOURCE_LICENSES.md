# Folio 轻笺 · 开源组件 License 合规扫描报告

- 扫描范围：Rust 工作区 + 桌面端（共 **511** 个外部 Crate）+ 前端 Bun/npm 依赖（共 **14** 个外部包）
- 强传染性协议（GPL / AGPL / SSPL）检出：**0 个**
- 商用字体合规状态：仓库内 **0 个捆绑字体文件**（`.ttf/.otf/.woff/.woff2`），前端与导出默认仅引用操作系统内置字体名，无字体分发侵权风险。

## 1. Rust 依赖 License 分布

| License 表达式 | 组件数量 | 商用合规评估 |
| :--- | ---: | :--- |
| `MIT OR Apache-2.0` | 231 | 宽松商用许可 |
| `MIT` | 110 | 宽松商用许可 |
| `Apache-2.0 OR MIT` | 41 | 宽松商用许可 |
| `Zlib OR Apache-2.0 OR MIT` | 18 | 宽松商用许可 |
| `Unicode-3.0` | 18 | 宽松商用许可 |
| `MIT/Apache-2.0` | 17 | 宽松商用许可 |
| `Unlicense OR MIT` | 15 | 宽松商用许可 |
| `BSD-3-Clause` | 5 | 宽松商用许可 |
| `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` | 5 | 宽松商用许可 |
| `MIT OR Apache-2.0 OR Zlib` | 5 | 宽松商用许可 |
| `MPL-2.0` | 5 | 文件级弱 Copyleft（未改源码直接商用合规，需保留声明） |
| `Unlicense/MIT` | 4 | 宽松商用许可 |
| `ISC` | 4 | 宽松商用许可 |
| `(MIT OR Apache-2.0) AND Unicode-3.0` | 3 | 宽松商用许可 |
| `Apache-2.0` | 3 | 宽松商用许可 |
| `Apache-2.0/MIT` | 3 | 宽松商用许可 |
| `BSD-3-Clause/MIT` | 2 | 宽松商用许可 |
| `CC0-1.0 OR MIT-0 OR Apache-2.0` | 2 | 宽松商用许可 |
| `MIT OR Zlib OR Apache-2.0` | 2 | 宽松商用许可 |
| `BSD-3-Clause OR Apache-2.0` | 2 | 宽松商用许可 |
| `MIT OR Apache-2.0 OR LGPL-2.1-or-later` | 2 | 多协议可选（选用 MIT / Apache-2.0，商用合规） |
| `Zlib` | 2 | 宽松商用许可 |
| `BSD-3-Clause OR MIT OR Apache-2.0` | 2 | 宽松商用许可 |
| `0BSD OR MIT OR Apache-2.0` | 1 | 宽松商用许可 |
| `(Apache-2.0 OR MIT) AND BSD-3-Clause` | 1 | 宽松商用许可 |
| `Apache-2.0 OR BSL-1.0` | 1 | 宽松商用许可 |
| `BSD-3-Clause AND MIT` | 1 | 宽松商用许可 |
| `Apache-2.0 AND MIT` | 1 | 宽松商用许可 |
| `Apache-2.0 / MIT` | 1 | 宽松商用许可 |
| `Apache-2.0 AND ISC` | 1 | 宽松商用许可 |
| `Apache-2.0 OR ISC OR MIT` | 1 | 宽松商用许可 |
| `Apache-2.0 WITH LLVM-exception` | 1 | 宽松商用许可 |
| `CDLA-Permissive-2.0` | 1 | 宽松商用许可 |

## 2. 前端 JS/Bun 依赖 License 分布

| License 表达式 | 组件数量 | 商用合规评估 |
| :--- | ---: | :--- |
| `MIT` | 10 | 宽松商用许可 |
| `Apache-2.0 OR MIT` | 1 | 宽松商用许可 |
| `Apache-2.0` | 1 | 宽松商用许可 |
| `BSD-3-Clause` | 1 | 宽松商用许可 |
| `ISC` | 1 | 宽松商用许可 |

## 3. 重点关注条款说明
- **MPL-2.0 组件（5 个）**：`cssparser 0.38.0`, `cssparser-macros 0.7.1`, `dtoa-short 0.3.5`, `option-ext 0.2.0`, `selectors 0.41.0`。仅要求保留原始声明，未修改其源码情况下闭源/商用完全合规。
- **多许可含 LGPL 组件（2 个）**：`r-efi 5.3.0` (MIT OR Apache-2.0 OR LGPL-2.1-or-later), `r-efi 6.0.0` (MIT OR Apache-2.0 OR LGPL-2.1-or-later)。遵循 `OR` 规则选用 `MIT` 或 `Apache-2.0` 许可。
- **按需外部插件**：`ONLYOFFICE x2t`（AGPL-3.0 独立二进制进程，按需独立下载运行，不静态链接进 Folio 主程序）；`native-ocr`（ONNX Runtime / DirectML 为 MIT；离线 PP-OCRv4 模型权重源自 PaddleOCR，Apache-2.0）。
