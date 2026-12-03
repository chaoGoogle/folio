//! 纯 Rust ONNX 神经版面分析（YOLOv8-Layout）与表格结构识别（SLANet_plus）模块。
//! - `yolov8n_layout_general6.onnx`：识别扫描件页面中的 Text / Title / Figure / Table / Caption / Equation 区域。
//! - `slanet-plus.onnx`：对检出的 Table 区域预测完整 HTML 结构（支持 `colspan` 与 `rowspan`）及单元格坐标，
//!   与 PP-OCRv4 文字框对齐后直接输出支持 `gridSpan` + `vMerge` 的高保真 Word 表格与 Markdown 表格。

use crate::{join_text_fragments, xml_escape, OcrError, OcrLine, Result};
use image::{imageops::FilterType, DynamicImage, GenericImageView};
use ort::session::Session;
use ort::value::Tensor;

/// YOLOv8-Layout 通用 6 类文档版面标签。
const LAYOUT_LABELS: [&str; 6] = ["Text", "Title", "Figure", "Table", "Caption", "Equation"];

/// 神经版面分析模型检出的单个语义区块。
#[derive(Debug, Clone)]
pub struct LayoutRegion {
    pub label: String,
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
    pub score: f32,
}

/// SLANet_plus 表格结构模型解码出的单个单元格（支持跨列与跨行合并）。
#[derive(Debug, Clone)]
pub struct TableCell {
    pub text: String,
    pub colspan: usize,
    pub rowspan: usize,
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
}

/// 完整的结构化表格（包含页面包围盒与按行组织的合并单元格矩阵）。
#[derive(Debug, Clone)]
pub struct StructuredTable {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
    pub rows: Vec<Vec<TableCell>>,
}

/// 计算两个矩形框的交并比（IoU）。
fn box_iou(a: [f32; 4], b: [f32; 4]) -> f32 {
    let ix0 = a[0].max(b[0]);
    let iy0 = a[1].max(b[1]);
    let ix1 = a[2].min(b[2]);
    let iy1 = a[3].min(b[3]);
    let iw = (ix1 - ix0).max(0.0);
    let ih = (iy1 - iy0).max(0.0);
    let inter = iw * ih;
    if inter <= 0.0 {
        return 0.0;
    }
    let area_a = (a[2] - a[0]).max(0.0) * (a[3] - a[1]).max(0.0);
    let area_b = (b[2] - b[0]).max(0.0) * (b[3] - b[1]).max(0.0);
    inter / (area_a + area_b - inter).max(1e-6)
}

/// 运行 `yolov8n_layout_general6.onnx` 对整页扫描图执行版面区域检测，返回按置信度与 NMS 过滤后的语义区块。
pub fn run_yolov8_layout(session: &mut Session, img: &DynamicImage) -> Result<Vec<LayoutRegion>> {
    let (orig_w, orig_h) = img.dimensions();
    if orig_w == 0 || orig_h == 0 {
        return Ok(Vec::new());
    }
    let in_w = 640usize;
    let in_h = 640usize;
    // 采用 YOLOv8 标准等比 letterbox 缩放 + 114 灰边填充，避免纵横比拉伸导致版面框漂移
    let scale = (in_w as f32 / orig_w as f32).min(in_h as f32 / orig_h as f32);
    let new_w = ((orig_w as f32 * scale).round() as u32).clamp(1, in_w as u32);
    let new_h = ((orig_h as f32 * scale).round() as u32).clamp(1, in_h as u32);
    let pad_x = (in_w - new_w as usize) / 2;
    let pad_y = (in_h - new_h as usize) / 2;
    let resized = img.resize_exact(new_w, new_h, FilterType::Triangle).to_rgb8();

    let pad_val = 114.0f32 / 255.0;
    let mut data = vec![pad_val; 3 * in_h * in_w];
    let hw = in_h * in_w;
    for y in 0..new_h as usize {
        for x in 0..new_w as usize {
            let p = resized.get_pixel(x as u32, y as u32);
            let idx = (y + pad_y) * in_w + (x + pad_x);
            data[idx] = p[0] as f32 / 255.0;
            data[hw + idx] = p[1] as f32 / 255.0;
            data[2 * hw + idx] = p[2] as f32 / 255.0;
        }
    }

    let tensor = Tensor::from_array(([1usize, 3, in_h, in_w], data))
        .map_err(|e| OcrError::Ort(format!("构建版面分析输入张量失败: {}", e)))?;
    let outputs = session
        .run(ort::inputs![tensor])
        .map_err(|e| OcrError::Ort(format!("版面分析模型推理失败: {}", e)))?;
    let (shape, raw) = outputs[0]
        .try_extract_tensor::<f32>()
        .map_err(|e| OcrError::Ort(format!("读取版面分析输出张量失败: {}", e)))?;
    let dims: Vec<usize> = shape.iter().map(|&d| d as usize).collect();
    if dims.len() < 3 {
        return Ok(Vec::new());
    }

    // 兼容 [1, 4+C, N]（YOLOv8 标准）与 [1, N, 4+C] 两种输出布局
    let (channels, num_boxes, transposed) = if dims[1] <= 32 && dims[2] > dims[1] {
        (dims[1], dims[2], false)
    } else {
        (dims[2], dims[1], true)
    };
    if channels <= 4 {
        return Ok(Vec::new());
    }
    let num_classes = channels - 4;
    let inv_scale = 1.0 / scale.max(1e-6);
    let conf_thresh = 0.38f32;

    let mut candidates: Vec<(usize, f32, [f32; 4])> = Vec::new();
    for i in 0..num_boxes {
        let get = |c: usize| -> f32 {
            if !transposed {
                raw[c * num_boxes + i]
            } else {
                raw[i * channels + c]
            }
        };
        let mut best_cls = 0usize;
        let mut best_score = 0.0f32;
        for c in 0..num_classes {
            let sc = get(4 + c);
            if sc > best_score {
                best_score = sc;
                best_cls = c;
            }
        }
        if best_score < conf_thresh {
            continue;
        }
        let cx = (get(0) - pad_x as f32) * inv_scale;
        let cy = (get(1) - pad_y as f32) * inv_scale;
        let bw = get(2) * inv_scale;
        let bh = get(3) * inv_scale;
        let x0 = (cx - bw * 0.5).clamp(0.0, orig_w as f32);
        let y0 = (cy - bh * 0.5).clamp(0.0, orig_h as f32);
        let x1 = (cx + bw * 0.5).clamp(0.0, orig_w as f32);
        let y1 = (cy + bh * 0.5).clamp(0.0, orig_h as f32);
        if x1 > x0 + 8.0 && y1 > y0 + 8.0 {
            candidates.push((best_cls, best_score, [x0, y0, x1, y1]));
        }
    }

    candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut kept: Vec<(usize, f32, [f32; 4])> = Vec::new();
    for cand in candidates {
        // 同类 NMS（0.45）+ 跨类结构区 NMS（Figure/Table/Equation 高度重叠 > 0.65 时抑制低分框，避免双重渲染）
        let is_struct = |cls: usize| matches!(cls, 2 | 3 | 5);
        let suppressed = kept.iter().any(|k| {
            let iou = box_iou(k.2, cand.2);
            (k.0 == cand.0 && iou > 0.45)
                || (is_struct(k.0) && is_struct(cand.0) && iou > 0.65)
        });
        if !suppressed {
            kept.push(cand);
        }
    }

    let mut regions: Vec<LayoutRegion> = kept
        .into_iter()
        .map(|(cls, score, b)| LayoutRegion {
            label: LAYOUT_LABELS.get(cls).copied().unwrap_or("Text").to_string(),
            x0: b[0].round() as u32,
            y0: b[1].round() as u32,
            x1: b[2].round() as u32,
            y1: b[3].round() as u32,
            score,
        })
        .collect();
    regions.sort_by_key(|r| (r.y0, r.x0));
    Ok(regions)
}

/// 构建 SLANet_plus 官方表格 HTML 结构词表（含 `sos` 与 `eos` 特殊标记）。
fn slanet_plus_vocab() -> Vec<String> {
    let mut vocab = Vec::with_capacity(52);
    vocab.push("sos".to_string());
    for tok in ["<thead>", "</thead>", "<tbody>", "</tbody>", "<tr>", "</tr>", "<td", ">", "</td>"] {
        vocab.push(tok.to_string());
    }
    for n in 2..=20 {
        vocab.push(format!(" colspan=\"{}\"", n));
    }
    for n in 2..=20 {
        vocab.push(format!(" rowspan=\"{}\"", n));
    }
    vocab.push("<td></td>".to_string());
    vocab.push("eos".to_string());
    vocab
}

/// 解析 SLANet_plus 输出的结构 token 序列与单元格坐标，生成行/列与跨行跨列矩阵。
pub fn decode_slanet_tokens(
    tokens: &[&str],
    cell_boxes: &[[u32; 4]],
) -> Vec<Vec<TableCell>> {
    let mut rows: Vec<Vec<TableCell>> = Vec::new();
    let mut cur_row: Vec<TableCell> = Vec::new();
    let mut in_open_td = false;
    let mut cur_colspan = 1usize;
    let mut cur_rowspan = 1usize;
    let mut cur_box = [0u32; 4];

    for (idx, &tok) in tokens.iter().enumerate() {
        let bx = cell_boxes.get(idx).copied().unwrap_or([0, 0, 0, 0]);
        match tok {
            "<tr>" => {
                if !cur_row.is_empty() {
                    rows.push(std::mem::take(&mut cur_row));
                }
            }
            "</tr>" => {
                if in_open_td {
                    cur_row.push(TableCell {
                        text: String::new(),
                        colspan: cur_colspan,
                        rowspan: cur_rowspan,
                        x0: cur_box[0],
                        y0: cur_box[1],
                        x1: cur_box[2],
                        y1: cur_box[3],
                    });
                    in_open_td = false;
                }
                if !cur_row.is_empty() {
                    rows.push(std::mem::take(&mut cur_row));
                }
            }
            "<td></td>" | "<td>" => {
                cur_row.push(TableCell {
                    text: String::new(),
                    colspan: 1,
                    rowspan: 1,
                    x0: bx[0],
                    y0: bx[1],
                    x1: bx[2],
                    y1: bx[3],
                });
            }
            "<td" => {
                in_open_td = true;
                cur_colspan = 1;
                cur_rowspan = 1;
                cur_box = bx;
            }
            ">" => {
                if in_open_td {
                    cur_row.push(TableCell {
                        text: String::new(),
                        colspan: cur_colspan,
                        rowspan: cur_rowspan,
                        x0: cur_box[0],
                        y0: cur_box[1],
                        x1: cur_box[2],
                        y1: cur_box[3],
                    });
                    in_open_td = false;
                }
            }
            other => {
                if in_open_td {
                    if let Some(rest) = other.trim().strip_prefix("colspan=\"") {
                        if let Some(num) = rest.strip_suffix('"') {
                            cur_colspan = num.parse::<usize>().unwrap_or(1).clamp(1, 20);
                        }
                    } else if let Some(rest) = other.trim().strip_prefix("rowspan=\"") {
                        if let Some(num) = rest.strip_suffix('"') {
                            cur_rowspan = num.parse::<usize>().unwrap_or(1).clamp(1, 20);
                        }
                    }
                }
            }
        }
    }
    if !cur_row.is_empty() {
        rows.push(cur_row);
    }
    rows
}

/// 运行 `slanet-plus.onnx` 对单个表格区域执行结构识别，并将该区域内的 PP-OCRv4 文本行精准填入对应单元格。
pub fn run_slanet_table(
    session: &mut Session,
    img: &DynamicImage,
    table_box: [u32; 4],
    page_lines: &[OcrLine],
) -> Result<Option<StructuredTable>> {
    let (orig_w, orig_h) = img.dimensions();
    let tx0 = table_box[0].min(orig_w.saturating_sub(1));
    let ty0 = table_box[1].min(orig_h.saturating_sub(1));
    let tx1 = table_box[2].min(orig_w);
    let ty1 = table_box[3].min(orig_h);
    if tx1 <= tx0 + 24 || ty1 <= ty0 + 24 {
        return Ok(None);
    }

    let crop = img.crop_imm(tx0, ty0, tx1 - tx0, ty1 - ty0);
    let (cw, ch) = crop.dimensions();
    let max_len = 488usize;
    let ratio = max_len as f32 / cw.max(ch).max(1) as f32;
    let rw = ((cw as f32 * ratio).round() as u32).clamp(1, max_len as u32);
    let rh = ((ch as f32 * ratio).round() as u32).clamp(1, max_len as u32);
    let resized = crop.resize_exact(rw, rh, FilterType::Triangle).to_rgb8();

    let mean = [0.485f32, 0.456, 0.406];
    let std_v = [0.229f32, 0.224, 0.225];
    let hw = max_len * max_len;
    // PaddleOCR PaddingTableImage 先用 0（黑边）补齐至 488x488，再按 BGR 通道顺序做 ImageNet 归一化
    let mut data = vec![0.0f32; 3 * hw];
    for c in 0..3 {
        let pad_norm = (0.0 - mean[c]) / std_v[c];
        data[c * hw..(c + 1) * hw].fill(pad_norm);
    }
    for y in 0..rh as usize {
        for x in 0..rw as usize {
            let p = resized.get_pixel(x as u32, y as u32);
            let idx = y * max_len + x;
            data[idx] = (p[2] as f32 / 255.0 - mean[0]) / std_v[0];
            data[hw + idx] = (p[1] as f32 / 255.0 - mean[1]) / std_v[1];
            data[2 * hw + idx] = (p[0] as f32 / 255.0 - mean[2]) / std_v[2];
        }
    }

    let tensor = Tensor::from_array(([1usize, 3, max_len, max_len], data))
        .map_err(|e| OcrError::Ort(format!("构建表格结构输入张量失败: {}", e)))?;
    let outputs = session
        .run(ort::inputs![tensor])
        .map_err(|e| OcrError::Ort(format!("表格结构模型推理失败: {}", e)))?;
    if outputs.len() < 2 {
        return Ok(None);
    }

    // 自动区分 bbox_preds（尾维 4 或 8）与 structure_probs（尾维 >= 30）
    let (s0, d0) = outputs[0]
        .try_extract_tensor::<f32>()
        .map_err(|e| OcrError::Ort(format!("读取表格输出 0 失败: {}", e)))?;
    let (s1, d1) = outputs[1]
        .try_extract_tensor::<f32>()
        .map_err(|e| OcrError::Ort(format!("读取表格输出 1 失败: {}", e)))?;
    let dims0: Vec<usize> = s0.iter().map(|&d| d as usize).collect();
    let dims1: Vec<usize> = s1.iter().map(|&d| d as usize).collect();
    if dims0.len() < 3 || dims1.len() < 3 {
        return Ok(None);
    }

    let (bbox_dims, bbox_data, prob_dims, prob_data) = if dims0[2] <= 8 && dims1[2] >= 20 {
        (dims0, d0, dims1, d1)
    } else if dims1[2] <= 8 && dims0[2] >= 20 {
        (dims1, d1, dims0, d0)
    } else {
        return Ok(None);
    };

    let seq_len = prob_dims[1].min(bbox_dims[1]);
    let vocab_size = prob_dims[2];
    let bbox_dim = bbox_dims[2];
    let vocab = slanet_plus_vocab();
    let eos_idx = vocab.len().saturating_sub(1);
    let pad_scale = max_len as f32 / ratio;

    let mut decoded_tokens: Vec<&str> = Vec::with_capacity(seq_len);
    let mut decoded_boxes: Vec<[u32; 4]> = Vec::with_capacity(seq_len);

    for t in 0..seq_len {
        let row_probs = &prob_data[t * vocab_size..(t + 1) * vocab_size];
        let mut best_id = 0usize;
        let mut best_p = f32::NEG_INFINITY;
        for (k, &v) in row_probs.iter().enumerate() {
            if v > best_p {
                best_p = v;
                best_id = k;
            }
        }
        if best_id >= vocab.len() {
            break;
        }
        if t > 0 && best_id == eos_idx {
            break;
        }
        if best_id == 0 {
            continue;
        }
        let tok = vocab[best_id].as_str();
        let b_slice = &bbox_data[t * bbox_dim..(t + 1) * bbox_dim];
        let (x0, y0, x1, y1) = if bbox_dim >= 8 {
            let xs = [b_slice[0], b_slice[2], b_slice[4], b_slice[6]];
            let ys = [b_slice[1], b_slice[3], b_slice[5], b_slice[7]];
            let min_x = xs.into_iter().fold(f32::INFINITY, f32::min);
            let max_x = xs.into_iter().fold(f32::NEG_INFINITY, f32::max);
            let min_y = ys.into_iter().fold(f32::INFINITY, f32::min);
            let max_y = ys.into_iter().fold(f32::NEG_INFINITY, f32::max);
            (min_x, min_y, max_x, max_y)
        } else {
            (b_slice[0], b_slice[1], b_slice[2], b_slice[3])
        };
        let px0 = tx0 + ((x0 * pad_scale).clamp(0.0, cw as f32) as u32);
        let py0 = ty0 + ((y0 * pad_scale).clamp(0.0, ch as f32) as u32);
        let px1 = tx0 + ((x1 * pad_scale).clamp(0.0, cw as f32) as u32);
        let py1 = ty0 + ((y1 * pad_scale).clamp(0.0, ch as f32) as u32);

        decoded_tokens.push(tok);
        decoded_boxes.push([px0, py0, px1.max(px0 + 1), py1.max(py0 + 1)]);
    }

    let mut rows = decode_slanet_tokens(&decoded_tokens, &decoded_boxes);
    if rows.is_empty() {
        return Ok(None);
    }

    // 收集落在表格区域内的 OCR 文本行并按最大重叠/最近中心分配至对应单元格
    let mut inside_lines: Vec<&OcrLine> = page_lines
        .iter()
        .filter(|l| {
            let cx = (l.x0 + l.x1) / 2;
            let cy = (l.y0 + l.y1) / 2;
            cx >= tx0.saturating_sub(8)
                && cx <= tx1 + 8
                && cy >= ty0.saturating_sub(8)
                && cy <= ty1 + 8
        })
        .collect();
    inside_lines.sort_by_key(|l| ((l.y0 + l.y1) / 2, l.x0));

    let mut flat_coords: Vec<(usize, usize, [f32; 4])> = Vec::new();
    for (ri, r) in rows.iter().enumerate() {
        for (ci, c) in r.iter().enumerate() {
            flat_coords.push((ri, ci, [c.x0 as f32, c.y0 as f32, c.x1 as f32, c.y1 as f32]));
        }
    }
    if flat_coords.is_empty() {
        return Ok(None);
    }

    for line in inside_lines {
        let lb = [line.x0 as f32, line.y0 as f32, line.x1 as f32, line.y1 as f32];
        let lcx = (lb[0] + lb[2]) * 0.5;
        let lcy = (lb[1] + lb[3]) * 0.5;
        let line_area = ((lb[2] - lb[0]).max(1.0) * (lb[3] - lb[1]).max(1.0)).max(1.0);
        // 优先使用 IoA（交集占文本行自身面积之比）与中心落点匹配，避免窄文本在大合并单元格中被邻格误抢
        let mut best_target: Option<(usize, usize)> = None;
        let mut best_score = 0.0f32;
        let mut best_cell_area = f32::INFINITY;
        for &(ri, ci, cb) in &flat_coords {
            let ix0 = lb[0].max(cb[0]);
            let iy0 = lb[1].max(cb[1]);
            let ix1 = lb[2].min(cb[2]);
            let iy1 = lb[3].min(cb[3]);
            let inter = (ix1 - ix0).max(0.0) * (iy1 - iy0).max(0.0);
            let ioa = inter / line_area;
            let center_inside = lcx >= cb[0] && lcx <= cb[2] && lcy >= cb[1] && lcy <= cb[3];
            let score = ioa + if center_inside { 0.5 } else { 0.0 };
            let cell_area = ((cb[2] - cb[0]).max(1.0) * (cb[3] - cb[1]).max(1.0)).max(1.0);
            if score > 0.05
                && (score > best_score + 1e-4
                    || ((score - best_score).abs() <= 1e-4 && cell_area < best_cell_area))
            {
                best_score = score;
                best_cell_area = cell_area;
                best_target = Some((ri, ci));
            }
        }
        if best_target.is_none() {
            let mut best_dist = f32::INFINITY;
            for &(ri, ci, cb) in &flat_coords {
                let ccx = (cb[0] + cb[2]) * 0.5;
                let ccy = (cb[1] + cb[3]) * 0.5;
                let dist = (lcx - ccx).hypot(lcy - ccy);
                if dist < best_dist {
                    best_dist = dist;
                    best_target = Some((ri, ci));
                }
            }
        }
        if let Some((ri, ci)) = best_target {
            let cell = &mut rows[ri][ci];
            cell.text = join_text_fragments(&cell.text, &line.text);
        }
    }

    Ok(Some(StructuredTable {
        x0: tx0,
        y0: ty0,
        x1: tx1,
        y1: ty1,
        rows,
    }))
}

/// 模拟 `rowspan` 跨行占位后精确计算表格真实列数，避免后续行尾部单元格被截断丢弃。
pub fn compute_total_cols(rows: &[Vec<TableCell>]) -> usize {
    let mut active_vmerge: Vec<usize> = Vec::new();
    let mut max_cols = 1usize;
    for row in rows {
        let mut col_cursor = 0usize;
        for cell in row {
            while col_cursor < active_vmerge.len() && active_vmerge[col_cursor] > 0 {
                active_vmerge[col_cursor] -= 1;
                col_cursor += 1;
            }
            let span = cell.colspan.max(1);
            let rspan = cell.rowspan.max(1);
            let needed = col_cursor + span;
            if active_vmerge.len() < needed {
                active_vmerge.resize(needed, 0);
            }
            if rspan > 1 {
                for offset in 0..span {
                    active_vmerge[col_cursor + offset] = rspan - 1;
                }
            }
            col_cursor += span;
        }
        while col_cursor < active_vmerge.len() {
            if active_vmerge[col_cursor] > 0 {
                active_vmerge[col_cursor] -= 1;
            }
            col_cursor += 1;
        }
        max_cols = max_cols.max(active_vmerge.len()).max(col_cursor);
    }
    max_cols.max(1)
}

/// 将 `StructuredTable` 渲染为同时支持跨列（`gridSpan`）与跨行（`vMerge`）的标准 Word OOXML `<w:tbl>`。
pub fn render_structured_table_docx(table: &StructuredTable) -> String {
    let total_cols = compute_total_cols(&table.rows);
    let col_w = (9000 / total_cols).max(360);
    let mut xml = String::with_capacity(2048);
    xml.push_str(
        "<w:tbl><w:tblPr><w:tblW w:w=\"9000\" w:type=\"dxa\"/><w:tblLayout w:type=\"fixed\"/><w:tblBorders>\
         <w:top w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
         <w:left w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
         <w:bottom w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
         <w:right w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
         <w:insideH w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
         <w:insideV w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
         </w:tblBorders><w:tblCellMar><w:top w:w=\"60\" w:type=\"dxa\"/><w:left w:w=\"100\" w:type=\"dxa\"/><w:bottom w:w=\"60\" w:type=\"dxa\"/><w:right w:w=\"100\" w:type=\"dxa\"/></w:tblCellMar></w:tblPr><w:tblGrid>",
    );
    for _ in 0..total_cols {
        xml.push_str(&format!("<w:gridCol w:w=\"{}\"/>", col_w));
    }
    xml.push_str("</w:tblGrid>");

    // 跟踪每列剩余跨行数（用于自动输出 `<w:vMerge/>` 续接单元格）
    let mut active_vmerge = vec![0usize; total_cols];

    for (r_idx, row) in table.rows.iter().enumerate() {
        xml.push_str("<w:tr>");
        let mut col_cursor = 0usize;
        let is_header = r_idx == 0;

        for cell in row {
            while col_cursor < total_cols && active_vmerge[col_cursor] > 0 {
                xml.push_str(&format!(
                    "<w:tc><w:tcPr><w:tcW w:w=\"{}\" w:type=\"dxa\"/><w:vMerge/></w:tcPr><w:p/></w:tc>",
                    col_w
                ));
                active_vmerge[col_cursor] -= 1;
                col_cursor += 1;
            }
            if col_cursor >= total_cols {
                break;
            }
            let span = cell.colspan.max(1).min(total_cols - col_cursor);
            let rspan = cell.rowspan.max(1);
            if rspan > 1 {
                for offset in 0..span {
                    if col_cursor + offset < total_cols {
                        active_vmerge[col_cursor + offset] = rspan - 1;
                    }
                }
            }
            let span_xml = if span > 1 {
                format!("<w:gridSpan w:val=\"{}\"/>", span)
            } else {
                String::new()
            };
            let vmerge_xml = if rspan > 1 {
                "<w:vMerge w:val=\"restart\"/>"
            } else {
                ""
            };
            let shd_xml = if is_header {
                "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"F1F5F9\"/>"
            } else {
                ""
            };
            let rpr_xml = if is_header { "<w:rPr><w:b/></w:rPr>" } else { "" };
            xml.push_str(&format!(
                "<w:tc><w:tcPr><w:tcW w:w=\"{}\" w:type=\"dxa\"/>{}{}{}</w:tcPr><w:p><w:r>{}<w:t xml:space=\"preserve\">{}</w:t></w:r></w:p></w:tc>",
                col_w * span,
                span_xml,
                vmerge_xml,
                shd_xml,
                rpr_xml,
                xml_escape(&cell.text)
            ));
            col_cursor += span;
        }
        while col_cursor < total_cols {
            if active_vmerge[col_cursor] > 0 {
                xml.push_str(&format!(
                    "<w:tc><w:tcPr><w:tcW w:w=\"{}\" w:type=\"dxa\"/><w:vMerge/></w:tcPr><w:p/></w:tc>",
                    col_w
                ));
                active_vmerge[col_cursor] -= 1;
            } else {
                xml.push_str(&format!(
                    "<w:tc><w:tcPr><w:tcW w:w=\"{}\" w:type=\"dxa\"/></w:tcPr><w:p/></w:tc>",
                    col_w
                ));
            }
            col_cursor += 1;
        }
        xml.push_str("</w:tr>");
    }

    xml.push_str("</w:tbl><w:p><w:pPr><w:spacing w:after=\"60\"/></w:pPr></w:p>");
    xml
}

/// 将 `StructuredTable` 渲染为标准 Markdown 表格（同步跟踪 `rowspan` 占位列，防止后续行左移错位）。
pub fn render_structured_table_markdown(table: &StructuredTable) -> String {
    let total_cols = compute_total_cols(&table.rows);
    let mut md = String::new();
    let mut active_vmerge = vec![0usize; total_cols];

    for (ri, row) in table.rows.iter().enumerate() {
        md.push('|');
        let mut col_cursor = 0usize;
        for cell in row {
            while col_cursor < total_cols && active_vmerge[col_cursor] > 0 {
                md.push_str(" |");
                active_vmerge[col_cursor] -= 1;
                col_cursor += 1;
            }
            if col_cursor >= total_cols {
                break;
            }
            let span = cell.colspan.max(1).min(total_cols - col_cursor);
            let rspan = cell.rowspan.max(1);
            if rspan > 1 {
                for offset in 0..span {
                    if col_cursor + offset < total_cols {
                        active_vmerge[col_cursor + offset] = rspan - 1;
                    }
                }
            }
            let txt = cell.text.replace('|', "\\|");
            md.push_str(&format!(" {} |", txt));
            col_cursor += 1;
            for _ in 1..span {
                if col_cursor < total_cols {
                    md.push_str(" |");
                    col_cursor += 1;
                }
            }
        }
        while col_cursor < total_cols {
            if active_vmerge[col_cursor] > 0 {
                active_vmerge[col_cursor] -= 1;
            }
            md.push_str(" |");
            col_cursor += 1;
        }
        md.push('\n');
        if ri == 0 {
            md.push('|');
            for _ in 0..total_cols {
                md.push_str(" --- |");
            }
            md.push('\n');
        }
    }
    md.push('\n');
    md
}
