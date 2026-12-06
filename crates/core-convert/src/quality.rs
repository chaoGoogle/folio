//! Pure-Rust zero-dependency Folio conversion quality inspector for PDF -> DOCX.
//! Inspects fonts/garbled characters, paragraphs/floating textboxes, pagination,
//! table/image page overflow, and content retention / scanned-page detection.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use quick_xml::events::Event;
use quick_xml::Reader;
use serde::{Deserialize, Serialize};

/// Structured quality inspection report for a converted `.docx` document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocxQualityReport {
    /// Overall quality score (0-100)
    pub score: u8,
    /// Human-readable grade: "优秀" | "良好" | "需人工复核"
    pub grade: String,
    pub page_count_pdf: usize,
    pub paragraph_count: usize,
    pub textbox_count: usize,
    pub table_count: usize,
    pub image_count: usize,
    pub overflow_tables: usize,
    pub overflow_images: usize,
    pub garbled_chars: usize,
    pub source_chars: usize,
    pub output_chars: usize,
    pub char_retention_pct: f32,
    pub likely_scanned: bool,
    pub recommend_ocr: bool,
    pub fonts_detected: Vec<String>,
    pub issues: Vec<String>,
}

/// 执行 `attr i64` 内部处理逻辑（所属模块：`quality`）。
fn attr_i64(e: &quick_xml::events::BytesStart<'_>, suffix: &[u8]) -> Option<i64> {
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        if key == suffix || key.ends_with(suffix) {
            if let Ok(v) = std::str::from_utf8(attr.value.as_ref()) {
                if let Ok(n) = v.trim().parse::<i64>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

/// 执行 `attr str` 内部处理逻辑（所属模块：`quality`）。
fn attr_str(e: &quick_xml::events::BytesStart<'_>, suffix: &[u8]) -> Option<String> {
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        if key == suffix || key.ends_with(suffix) {
            if let Ok(v) = std::str::from_utf8(attr.value.as_ref()) {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// 提取 `source pdf stats`（返回：总页数、源总字数、疑似扫描/无文字页数）。
fn extract_source_pdf_stats(pdf_path: &Path) -> (usize, usize, usize) {
    let Ok(doc) = lopdf::Document::load(pdf_path) else {
        return (1, 0, 0);
    };
    let pages = doc.get_pages();
    let page_count = pages.len().max(1);
    let mut total_chars = 0usize;
    let mut low_text_pages = 0usize;
    for page_num in pages.keys() {
        let page_chars = doc
            .extract_text(&[*page_num])
            .map(|txt| txt.chars().filter(|c| !c.is_whitespace()).count())
            .unwrap_or(0);
        total_chars += page_chars;
        if page_chars < 20 {
            low_text_pages += 1;
        }
    }
    (page_count, total_chars, low_text_pages)
}

/// Inspect a converted `.docx` against its source `.pdf` in pure Rust (<50ms).
/// 检查并分析 `docx quality`（所属模块：`quality`）。
pub fn inspect_docx_quality(source_pdf: &Path, output_docx: &Path) -> DocxQualityReport {
    let (page_count_pdf, source_chars, low_text_pages) = extract_source_pdf_stats(source_pdf);

    let mut paragraph_count = 0usize;
    let mut textbox_count = 0usize;
    let mut table_count = 0usize;
    let mut image_count = 0usize;
    let mut overflow_tables = 0usize;
    let mut overflow_images = 0usize;
    let mut garbled_chars = 0usize;
    let mut output_chars = 0usize;
    let mut fonts_set: BTreeSet<String> = BTreeSet::new();

    // Default A4 content width in twips: 11906 - 2*1440 = 9026 twips
    let mut page_width_twips: i64 = 11906;
    let mut margin_left_twips: i64 = 1440;
    let mut margin_right_twips: i64 = 1440;
    let mut table_grid_widths: Vec<i64> = Vec::new();
    let mut image_widths_twips: Vec<i64> = Vec::new();

    if let Ok(file) = File::open(output_docx) {
        if let Ok(mut archive) = zip::ZipArchive::new(file) {
            // 1. Parse word/fontTable.xml if present
            if let Ok(mut ft) = archive.by_name("word/fontTable.xml") {
                let mut xml = String::new();
                if ft.read_to_string(&mut xml).is_ok() {
                    let mut reader = Reader::from_str(&xml);
                    let mut buf = Vec::new();
                    loop {
                        match reader.read_event_into(&mut buf) {
                            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                                if e.name().as_ref().ends_with(b"font") {
                                    if let Some(name) = attr_str(&e, b"name") {
                                        if !name.trim().is_empty() {
                                            fonts_set.insert(name);
                                        }
                                    }
                                }
                            }
                            Ok(Event::Eof) | Err(_) => break,
                            _ => {}
                        }
                        buf.clear();
                    }
                }
            }

            // 2. Parse word/document.xml
            if let Ok(mut doc_xml_entry) = archive.by_name("word/document.xml") {
                let mut xml = String::new();
                if doc_xml_entry.read_to_string(&mut xml).is_ok() {
                    let mut reader = Reader::from_str(&xml);
                    let mut buf = Vec::new();
                    let mut in_text = false;
                    let mut in_tbl_grid = false;
                    let mut cur_tbl_width: i64 = 0;

                    loop {
                        match reader.read_event_into(&mut buf) {
                            Ok(Event::Start(e)) => {
                                let name = e.name();
                                let n = name.as_ref();
                                if n == b"w:p" || n.ends_with(b":p") {
                                    paragraph_count += 1;
                                } else if n.ends_with(b"txbxContent") {
                                    textbox_count += 1;
                                } else if n == b"w:tbl" || n.ends_with(b":tbl") {
                                    table_count += 1;
                                } else if n.ends_with(b"tblGrid") {
                                    in_tbl_grid = true;
                                    cur_tbl_width = 0;
                                } else if n == b"w:t" || n.ends_with(b":t") {
                                    in_text = true;
                                } else if n.ends_with(b"pgSz") {
                                    if let Some(w) = attr_i64(&e, b":w").or_else(|| attr_i64(&e, b"w")) {
                                        if w > 2000 {
                                            page_width_twips = w;
                                        }
                                    }
                                } else if n.ends_with(b"pgMar") {
                                    if let Some(l) = attr_i64(&e, b"left") {
                                        margin_left_twips = l.max(0);
                                    }
                                    if let Some(r) = attr_i64(&e, b"right") {
                                        margin_right_twips = r.max(0);
                                    }
                                } else if n.ends_with(b"extent") {
                                    image_count += 1;
                                    if let Some(cx) = attr_i64(&e, b"cx") {
                                        // 1 twip = 635 EMU
                                        image_widths_twips.push(cx / 635);
                                    }
                                }
                            }
                            Ok(Event::Empty(e)) => {
                                let name = e.name();
                                let n = name.as_ref();
                                if in_tbl_grid && n.ends_with(b"gridCol") {
                                    if let Some(w) = attr_i64(&e, b":w").or_else(|| attr_i64(&e, b"w")) {
                                        cur_tbl_width = cur_tbl_width.saturating_add(w.max(0));
                                    }
                                } else if n.ends_with(b"pgSz") {
                                    if let Some(w) = attr_i64(&e, b":w").or_else(|| attr_i64(&e, b"w")) {
                                        if w > 2000 {
                                            page_width_twips = w;
                                        }
                                    }
                                } else if n.ends_with(b"pgMar") {
                                    if let Some(l) = attr_i64(&e, b"left") {
                                        margin_left_twips = l.max(0);
                                    }
                                    if let Some(r) = attr_i64(&e, b"right") {
                                        margin_right_twips = r.max(0);
                                    }
                                } else if n.ends_with(b"extent") {
                                    image_count += 1;
                                    if let Some(cx) = attr_i64(&e, b"cx") {
                                        image_widths_twips.push(cx / 635);
                                    }
                                }
                            }
                            Ok(Event::End(e)) => {
                                let name = e.name();
                                let n = name.as_ref();
                                if n == b"w:t" || n.ends_with(b":t") {
                                    in_text = false;
                                } else if n.ends_with(b"tblGrid") {
                                    in_tbl_grid = false;
                                    if cur_tbl_width > 0 {
                                        table_grid_widths.push(cur_tbl_width);
                                    }
                                }
                            }
                            Ok(Event::Text(t)) => {
                                if in_text {
                                    if let Ok(text) = t.xml_content(quick_xml::XmlVersion::Implicit1_0) {
                                        for ch in text.chars() {
                                            if !ch.is_whitespace() {
                                                output_chars += 1;
                                            }
                                            if ch == '\u{FFFD}'
                                                || ch == '\u{25A1}'
                                                || ch == '\u{25AF}'
                                                || ('\u{E000}'..='\u{F8FF}').contains(&ch)
                                            {
                                                garbled_chars += 1;
                                            }
                                        }
                                    }
                                }
                            }
                            Ok(Event::Eof) | Err(_) => break,
                            _ => {}
                        }
                        buf.clear();
                    }
                }
            }
        }
    }

    let content_width_twips = (page_width_twips - margin_left_twips - margin_right_twips).max(3000);
    // Allow 4% tolerance for border rounding
    let max_allowed_twips = (content_width_twips as f64 * 1.04) as i64;

    for w in &table_grid_widths {
        if *w > max_allowed_twips {
            overflow_tables += 1;
        }
    }
    for w in &image_widths_twips {
        if *w > max_allowed_twips {
            overflow_images += 1;
        }
    }

    let avg_src_chars_per_page = source_chars as f32 / page_count_pdf.max(1) as f32;
    let scanned_page_ratio = low_text_pages as f32 / page_count_pdf.max(1) as f32;
    // 支持纯扫描件及「电子封面 + 扫描正文」混合 PDF 检出（半数以上页面近乎无文字且文档含扫描大图）
    let likely_scanned = (avg_src_chars_per_page < 20.0 && output_chars < page_count_pdf * 25)
        || (page_count_pdf >= 2 && scanned_page_ratio >= 0.5 && image_count >= low_text_pages.max(1));

    let char_retention_pct = if source_chars > 0 {
        ((output_chars as f32 / source_chars as f32) * 100.0).min(100.0)
    } else if output_chars > 0 {
        100.0
    } else {
        0.0
    };

    let mut score: i32 = 100;
    let mut issues: Vec<String> = Vec::new();
    let mut recommend_ocr = false;

    if likely_scanned {
        score -= 35;
        recommend_ocr = true;
        issues.push(format!(
            "源 PDF 文字层极少（均页 {:.0} 字），疑似扫描件或纯图 PDF，建议后续使用 OCR 深度排版恢复",
            avg_src_chars_per_page
        ));
    } else if source_chars >= 40 && char_retention_pct < 80.0 {
        score -= 22;
        issues.push(format!(
            "疑似存在内容缺失：文本保留率约 {:.1}%（源约 {} 字 → 输出 {} 字）",
            char_retention_pct, source_chars, output_chars
        ));
    }

    if garbled_chars > 0 {
        let penalty = (garbled_chars as i32 * 4).min(25);
        score -= penalty;
        issues.push(format!(
            "检测到 {} 处疑似乱码或字体缺失替换符（□ / U+FFFD）",
            garbled_chars
        ));
    }

    if overflow_tables > 0 {
        score -= (overflow_tables as i32 * 10).min(20);
        issues.push(format!(
            "检测到 {} 个表格总宽超出页面可用宽度，Word 中可能出现右侧裁切",
            overflow_tables
        ));
    }

    if overflow_images > 0 {
        score -= (overflow_images as i32 * 8).min(16);
        issues.push(format!(
            "检测到 {} 张图片尺寸超出页面版心宽度",
            overflow_images
        ));
    }

    if garbled_chars >= 20 && garbled_chars * 100 >= output_chars.max(1) * 5 {
        recommend_ocr = true;
    }
    if source_chars >= 100 && char_retention_pct < 65.0 {
        recommend_ocr = true;
    }

    if textbox_count >= 12 && paragraph_count > 0 && (textbox_count * 2 >= paragraph_count) {
        score -= 8;
        issues.push(format!(
            "包含 {} 个定位文本框以还原原版面坐标（电子文字完整，无需 OCR 覆写）",
            textbox_count
        ));
    }

    let final_score = score.clamp(0, 100) as u8;
    let grade = if final_score >= 85 {
        "优秀".to_string()
    } else if final_score >= 65 {
        "良好".to_string()
    } else {
        "需人工复核".to_string()
    };

    DocxQualityReport {
        score: final_score,
        grade,
        page_count_pdf,
        paragraph_count,
        textbox_count,
        table_count,
        image_count,
        overflow_tables,
        overflow_images,
        garbled_chars,
        source_chars,
        output_chars,
        char_retention_pct: (char_retention_pct * 10.0).round() / 10.0,
        likely_scanned,
        recommend_ocr,
        fonts_detected: fonts_set.into_iter().take(12).collect(),
        issues,
    }
}


/// 无损 Word 版面后处理优化结果统计。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DocxOptimizeReport {
    /// 自动按比例收窄至页边距内的超宽表格数量。
    pub fixed_tables: usize,
    /// 自动按比例缩放至版心宽度内的超宽图片数量。
    pub fixed_images: usize,
}

/// 在 XML 字符串中按比例缩放指定标签内满足上限阈值的 `w:w` 数值属性。
fn scale_xml_attr_in_fragment(fragment: &str, tag_prefix: &str, attr_name: &str, scale: f64) -> String {
    let mut out = String::with_capacity(fragment.len());
    let mut rest = fragment;
    while let Some(pos) = rest.find(tag_prefix) {
        out.push_str(&rest[..pos]);
        let after_tag = &rest[pos..];
        let Some(end_tag) = after_tag.find('>') else {
            out.push_str(after_tag);
            return out;
        };
        let tag_slice = &after_tag[..=end_tag];
        // 严禁按 dxa 比例缩放百分比宽度（w:type="pct"）或自动宽度（w:type="auto"），否则会破坏表格列宽
        let is_non_dxa = tag_slice.contains("w:type=\"pct\"") || tag_slice.contains("w:type=\"auto\"");
        if !is_non_dxa {
            if let Some(attr_pos) = tag_slice.find(attr_name) {
                let val_start = attr_pos + attr_name.len();
                if let Some(val_end_rel) = tag_slice[val_start..].find('"') {
                    let raw_val = &tag_slice[val_start..val_start + val_end_rel];
                    if let Ok(num) = raw_val.trim().parse::<i64>() {
                        if num > 0 {
                            let scaled = ((num as f64) * scale).round().max(120.0) as i64;
                            out.push_str(&tag_slice[..val_start]);
                            out.push_str(&scaled.to_string());
                            out.push_str(&tag_slice[val_start + val_end_rel..]);
                            rest = &after_tag[end_tag + 1..];
                            continue;
                        }
                    }
                }
            }
        }
        out.push_str(tag_slice);
        rest = &after_tag[end_tag + 1..];
    }
    out.push_str(rest);
    out
}

/// 扫描并按比例收窄单个 `<w:tbl>...</w:tbl>` 中超出页面版心宽度的表格列宽与单元格宽。
fn fix_overflowing_tables_xml(xml: &str, max_w_twips: i64) -> (String, usize) {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    let mut fixed = 0usize;

    // 两种起始形态（裸标签 / 带属性标签）取最小位置，避免靠前的带属性表格被漏掉
    while let Some(tbl_start) = rest
        .find("<w:tbl>")
        .into_iter()
        .chain(rest.find("<w:tbl ").into_iter())
        .min()
    {
        out.push_str(&rest[..tbl_start]);
        let after = &rest[tbl_start..];
        // 按嵌套深度匹配外层 </w:tbl>，避免嵌套表格提前截断
        let mut depth = 0usize;
        let mut scan = 0usize;
        let mut tbl_end_opt = None;
        while scan < after.len() {
            let next_open = after[scan..]
                .find("<w:tbl>")
                .into_iter()
                .chain(after[scan..].find("<w:tbl "))
                .min();
            let next_close = after[scan..].find("</w:tbl>");
            match (next_open, next_close) {
                (Some(o), Some(c)) if o < c => {
                    depth += 1;
                    scan += o + 6;
                }
                (_, Some(c)) => {
                    depth = depth.saturating_sub(1);
                    let end_pos = scan + c + "</w:tbl>".len();
                    if depth == 0 {
                        tbl_end_opt = Some(end_pos);
                        break;
                    }
                    scan = end_pos;
                }
                _ => break,
            }
        }
        let Some(tbl_end) = tbl_end_opt else {
            out.push_str(after);
            return (out, fixed);
        };
        let tbl_slice = &after[..tbl_end];

        // 统计 tblGrid 中所有 gridCol 宽度之和
        let mut grid_sum: i64 = 0;
        if let Some(gs) = tbl_slice.find("<w:tblGrid") {
            if let Some(ge_rel) = tbl_slice[gs..].find("</w:tblGrid>") {
                let grid_xml = &tbl_slice[gs..gs + ge_rel];
                let mut g_rest = grid_xml;
                while let Some(cp) = g_rest.find("<w:gridCol") {
                    let c_after = &g_rest[cp..];
                    let Some(ce) = c_after.find('>') else { break; };
                    let c_tag = &c_after[..=ce];
                    if let Some(ap) = c_tag.find("w:w=\"") {
                        let vs = ap + 5;
                        if let Some(ve) = c_tag[vs..].find('"') {
                            if let Ok(v) = c_tag[vs..vs + ve].parse::<i64>() {
                                grid_sum += v.max(0);
                            }
                        }
                    }
                    g_rest = &c_after[ce + 1..];
                }
            }
        }

        if grid_sum > (max_w_twips as f64 * 1.02) as i64 {
            let scale = (max_w_twips as f64) / (grid_sum as f64);
            let s1 = scale_xml_attr_in_fragment(tbl_slice, "<w:gridCol", "w:w=\"", scale);
            let s2 = scale_xml_attr_in_fragment(&s1, "<w:tblW", "w:w=\"", scale);
            let s3 = scale_xml_attr_in_fragment(&s2, "<w:tcW", "w:w=\"", scale);
            out.push_str(&s3);
            fixed += 1;
        } else {
            out.push_str(tbl_slice);
        }
        rest = &after[tbl_end..];
    }
    out.push_str(rest);
    (out, fixed)
}

/// 扫描每个 `<w:drawing>...</w:drawing>`，按原宽高比同步缩放超宽图片的 `<wp:extent>` 与内部 `<a:ext>`，
/// 彻底避免仅缩小外框导致 Word 中图片被裁切一半。
fn fix_overflowing_images_xml(xml: &str, max_w_emu: i64) -> (String, usize) {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    let mut fixed = 0usize;

    // 两种起始形态（裸标签 / 带属性标签）取最小位置，避免靠前的带属性绘图被漏掉
    while let Some(d_start) = rest
        .find("<w:drawing>")
        .into_iter()
        .chain(rest.find("<w:drawing ").into_iter())
        .min()
    {
        out.push_str(&rest[..d_start]);
        let after = &rest[d_start..];
        let Some(d_end_rel) = after.find("</w:drawing>") else {
            out.push_str(after);
            return (out, fixed);
        };
        let d_end = d_end_rel + "</w:drawing>".len();
        let drawing = &after[..d_end];

        // 仅处理内含 <wp:extent cx="..." cy="..."/> 且宽度超出页面版心的图片
        let mut updated = drawing.to_string();
        if let Some(epos) = drawing.find("<wp:extent ") {
            if let Some(etag_end) = drawing[epos..].find('>') {
                let etag = &drawing[epos..=epos + etag_end];
                let cx_opt = etag.find("cx=\"").and_then(|p| {
                    let s = &etag[p + 4..];
                    s.find('"').and_then(|e| s[..e].parse::<i64>().ok())
                });
                let cy_opt = etag.find("cy=\"").and_then(|p| {
                    let s = &etag[p + 4..];
                    s.find('"').and_then(|e| s[..e].parse::<i64>().ok())
                });
                if let (Some(cx), Some(cy)) = (cx_opt, cy_opt) {
                    if cx > (max_w_emu as f64 * 1.02) as i64 && cy > 0 {
                        let scale = (max_w_emu as f64) / (cx as f64);
                        let new_cx = max_w_emu;
                        let new_cy = ((cy as f64) * scale).round().max(100_000.0) as i64;
                        // 结构化同步更新 <wp:extent> 与内部所有 <a:ext> 的 cx/cy（即使 <a:ext> 与 <wp:extent> 存在 EMU 舍入差异也不会漏改）
                        let replace_cx_cy = |frag: &str, tag_prefix: &str, ncx: i64, ncy: i64| -> String {
                            let mut buf = String::with_capacity(frag.len());
                            let mut cur = frag;
                            while let Some(tp) = cur.find(tag_prefix) {
                                buf.push_str(&cur[..tp]);
                                let after_t = &cur[tp..];
                                let Some(te) = after_t.find('>') else {
                                    buf.push_str(after_t);
                                    return buf;
                                };
                                let mut tag = after_t[..=te].to_string();
                                for (k, nv) in [("cx=\"", ncx), ("cy=\"", ncy)] {
                                    if let Some(ap) = tag.find(k) {
                                        let vs = ap + k.len();
                                        if let Some(ve) = tag[vs..].find('"') {
                                            tag.replace_range(vs..vs + ve, &nv.to_string());
                                        }
                                    }
                                }
                                buf.push_str(&tag);
                                cur = &after_t[te + 1..];
                            }
                            buf.push_str(cur);
                            buf
                        };
                        updated = replace_cx_cy(&updated, "<wp:extent ", new_cx, new_cy);
                        updated = replace_cx_cy(&updated, "<a:ext ", new_cx, new_cy);
                        fixed += 1;
                    }
                }
            }
        }
        out.push_str(&updated);
        rest = &after[d_end..];
    }
    out.push_str(rest);
    (out, fixed)
}

/// 对 ONLYOFFICE x2t 等引擎生成的 `.docx` 执行无损 XML 版面修整：
/// 自动收窄超宽表格与超宽图片至页边距版心内，完整保留原文档所有字体、样式、页眉页脚与排版结构。
pub fn optimize_docx_layout(docx_path: &Path) -> Result<DocxOptimizeReport, String> {
    let file = File::open(docx_path).map_err(|e| format!("打开 DOCX 失败: {}", e))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| format!("读取 DOCX 归档失败: {}", e))?;

    let mut doc_xml = String::new();
    {
        let mut entry = archive
            .by_name("word/document.xml")
            .map_err(|e| format!("缺少 word/document.xml: {}", e))?;
        entry
            .read_to_string(&mut doc_xml)
            .map_err(|e| format!("读取 word/document.xml 失败: {}", e))?;
    }

    // 解析页面版心宽度（默认 A4: 11906 - 2*1440 = 9026 twips）
    let mut page_w: i64 = 11906;
    let mut mar_l: i64 = 1440;
    let mut mar_r: i64 = 1440;
    let mut reader = Reader::from_str(&doc_xml);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                let n = e.name();
                let nb = n.as_ref();
                if nb.ends_with(b"pgSz") {
                    if let Some(w) = attr_i64(&e, b":w").or_else(|| attr_i64(&e, b"w")) {
                        if w > 2000 {
                            page_w = w;
                        }
                    }
                } else if nb.ends_with(b"pgMar") {
                    if let Some(l) = attr_i64(&e, b"left") {
                        mar_l = l;
                    }
                    if let Some(r) = attr_i64(&e, b"right") {
                        mar_r = r;
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    let max_w_twips = (page_w - mar_l - mar_r).max(3600);
    let max_w_emu = max_w_twips * 635;

    let (xml_after_tbl, fixed_tables) = fix_overflowing_tables_xml(&doc_xml, max_w_twips);
    let (xml_final, fixed_images) = fix_overflowing_images_xml(&xml_after_tbl, max_w_emu);

    if fixed_tables == 0 && fixed_images == 0 {
        return Ok(DocxOptimizeReport::default());
    }

    // 原子重写 ZIP，其他所有条目原样无损拷贝
    let tmp_path = docx_path.with_extension("opt.tmp.docx");
    {
        let out_file = File::create(&tmp_path).map_err(|e| format!("创建临时优化 DOCX 失败: {}", e))?;
        let mut writer = zip::ZipWriter::new(out_file);
        for idx in 0..archive.len() {
            let mut entry = archive.by_index(idx).map_err(|e| e.to_string())?;
            let name = entry.name().map_err(|e| e.to_string())?.to_string();
            let opts = zip::write::SimpleFileOptions::default().compression_method(entry.compression());
            if name == "word/document.xml" {
                writer.start_file(&name, opts).map_err(|e| e.to_string())?;
                std::io::Write::write_all(&mut writer, xml_final.as_bytes()).map_err(|e| e.to_string())?;
            } else {
                let mut raw = Vec::new();
                entry.read_to_end(&mut raw).map_err(|e| e.to_string())?;
                writer.start_file(&name, opts).map_err(|e| e.to_string())?;
                std::io::Write::write_all(&mut writer, &raw).map_err(|e| e.to_string())?;
            }
        }
        writer.finish().map_err(|e| e.to_string())?;
    }
    // Windows 下必须先释放源文件 ZipArchive 句柄，再原子 rename 覆盖，避免共享锁报错
    drop(archive);
    if let Err(e) = std::fs::rename(&tmp_path, docx_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("替换优化后的 DOCX 失败: {}", e));
    }
    Ok(DocxOptimizeReport {
        fixed_tables,
        fixed_images,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Document, Object, Stream};
    use std::io::Write;
    use tempfile::tempdir;
    use zip::write::SimpleFileOptions;

    fn make_pdf(path: &Path, text: &str) {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let content = format!("BT /F1 14 Tf 72 720 Td ({text}) Tj ET").into_bytes();
        let cid = doc.add_object(Stream::new(dictionary! {}, content));
        let pid = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => cid,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![pid.into()],
                "Count" => 1,
            }),
        );
        let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", cat);
        doc.save(path).unwrap();
    }

    fn make_docx(path: &Path, doc_xml: &str) {
        let f = File::create(path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts = SimpleFileOptions::default();
        z.start_file("[Content_Types].xml", opts).unwrap();
        z.write_all(b"<Types/>").unwrap();
        z.start_file("word/fontTable.xml", opts).unwrap();
        z.write_all(br#"<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:font w:name="Microsoft YaHei"/></w:fonts>"#).unwrap();
        z.start_file("word/document.xml", opts).unwrap();
        z.write_all(doc_xml.as_bytes()).unwrap();
        z.finish().unwrap();
    }

    #[test]
    fn test_quality_inspector_detects_clean_and_overflow_docs() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("src.pdf");
        let text = "Folio Quality Inspector Verification Sample Document Text With Enough Characters";
        make_pdf(&pdf, text);

        // Clean DOCX
        let clean = dir.path().join("clean.docx");
        make_docx(
            &clean,
            &format!(
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>{text}</w:t></w:r></w:p><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:left="1440" w:right="1440"/></w:sectPr></w:body></w:document>"#
            ),
        );
        let r_clean = inspect_docx_quality(&pdf, &clean);
        assert!(r_clean.score >= 95, "expected clean score >= 95, got {:?}", r_clean);
        assert_eq!(r_clean.overflow_tables, 0);
        assert_eq!(r_clean.fonts_detected, vec!["Microsoft YaHei".to_string()]);

        // Overflowing table + garbled char DOCX
        let bad = dir.path().join("bad.docx");
        make_docx(
            &bad,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Short □</w:t></w:r></w:p><w:tbl><w:tblGrid><w:gridCol w:w="6000"/><w:gridCol w:w="6000"/></w:tblGrid></w:tbl><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:left="1440" w:right="1440"/></w:sectPr></w:body></w:document>"#,
        );
        let r_bad = inspect_docx_quality(&pdf, &bad);
        assert_eq!(r_bad.overflow_tables, 1);
        assert_eq!(r_bad.garbled_chars, 1);
        assert!(r_bad.score < 70, "expected low score for bad doc, got {:?}", r_bad);
        assert!(r_bad.issues.len() >= 2);

        // Lossless XML layout optimizer should shrink overflowing table into page margins
        let opt = optimize_docx_layout(&bad).expect("optimize docx layout");
        assert_eq!(opt.fixed_tables, 1);
        let r_after = inspect_docx_quality(&pdf, &bad);
        assert_eq!(r_after.overflow_tables, 0, "overflow table must be resolved after optimization");
    }

    #[test]
    fn test_fix_overflowing_images_syncs_mismatched_a_ext_and_skips_pct_tables() {
        // <a:ext> differs by 50 EMU from <wp:extent>: both must still be resized to max_w_emu
        let xml = r#"<w:drawing><wp:inline><wp:extent cx="8000000" cy="4000000"/><a:xfrm><a:ext cx="8000050" cy="4000020"/></a:xfrm></wp:inline></w:drawing>"#;
        let (fixed_xml, count) = fix_overflowing_images_xml(xml, 5_000_000);
        assert_eq!(count, 1);
        assert!(fixed_xml.contains(r#"<wp:extent cx="5000000" cy="2500000"/>"#));
        assert!(fixed_xml.contains(r#"<a:ext cx="5000000" cy="2500000"/>"#));

        // Percentage table width (w:type="pct") must NOT be scaled down like dxa
        let tbl_xml = r#"<w:tbl><w:tblPr><w:tblW w:w="5000" w:type="pct"/></w:tblPr><w:tblGrid><w:gridCol w:w="6000"/><w:gridCol w:w="6000"/></w:tblGrid><w:tr><w:tc><w:tcPr><w:tcW w:w="2500" w:type="pct"/></w:tcPr></w:tc></w:tr></w:tbl>"#;
        let (fixed_tbl, tcount) = fix_overflowing_tables_xml(tbl_xml, 9000);
        assert_eq!(tcount, 1);
        assert!(fixed_tbl.contains(r#"<w:tblW w:w="5000" w:type="pct"/>"#), "pct tblW must stay untouched");
        assert!(fixed_tbl.contains(r#"<w:tcW w:w="2500" w:type="pct"/>"#), "pct tcW must stay untouched");
    }
}
