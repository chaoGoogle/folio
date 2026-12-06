use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

use image::codecs::png::PngEncoder;
use image::{ColorType, ImageEncoder};
use lopdf::{Document, Object, ObjectId, Stream};
use quick_xml::escape::escape;
use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::error::ConvertError;

/// PDF 转 DOCX 选项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfToDocxOptions {
    /// 可选文档标题（写入首段 Heading1）
    pub title: Option<String>,
    /// 是否在不同 PDF 页面之间插入 Word 分页符
    pub insert_page_breaks: bool,
    /// 默认字体名称（当 PDF 字体无法识别时回退）
    pub font_name: String,
    /// 默认字号（OOXML 半磅单位，例如 22 = 11pt）
    pub font_size_half_pts: u32,
}

impl Default for PdfToDocxOptions {
    /// 返回 `pdf_to_docx` 结构的默认配置实例。
    fn default() -> Self {
        Self {
            title: None,
            insert_page_breaks: true,
            font_name: "Microsoft YaHei".to_string(),
            font_size_half_pts: 22,
        }
    }
}

/// PDF 转 DOCX 结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfToDocxResult {
    pub output_path: PathBuf,
    pub page_count: usize,
    pub paragraph_count: usize,
    #[serde(default)]
    pub images_extracted: usize,
    pub file_size_bytes: u64,
    #[serde(default)]
    pub engine_used: String,
    #[serde(default)]
    pub quality: Option<crate::quality::DocxQualityReport>,
}

#[derive(Debug, Clone)]
struct FontMeta {
    family: String,
    bold: bool,
    italic: bool,
    is_utf16: bool,
    to_unicode: HashMap<u32, String>,
    code_byte_len: usize,
}

#[derive(Debug, Clone)]
struct StyledSpan {
    x: f32,
    y: f32,
    width_est: f32,
    text: String,
    font_family: String,
    font_size_pt: f32,
    bold: bool,
    italic: bool,
    color_hex: Option<String>,
}

#[derive(Debug, Clone)]
struct ExtractedImage {
    x: f32,
    y_bottom: f32,
    y_top: f32,
    width_pt: f32,
    height_pt: f32,
    ext: &'static str,
    bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
struct LineSeg {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

#[derive(Debug, Clone)]
struct DetectedTable {
    x_cols: Vec<f32>, // ascending X boundaries (cols + 1)
    y_rows: Vec<f32>, // descending Y boundaries (rows + 1)
    cells: Vec<Vec<Vec<StyledSpan>>>, // [row][col] -> spans
}

#[derive(Debug, Clone)]
enum PageElement {
    Line {
        y: f32,
        x_min: f32,
        x_max: f32,
        max_font_pt: f32,
        spans: Vec<StyledSpan>,
    },
    Image(ExtractedImage),
    Table(DetectedTable),
}

impl PageElement {
    /// 执行 `sort y` 内部处理逻辑（所属模块：`pdf_to_docx`）。
    fn sort_y(&self) -> f32 {
        match self {
            PageElement::Line { y, .. } => *y,
            PageElement::Image(img) => img.y_top,
            PageElement::Table(t) => t.y_rows.first().copied().unwrap_or(0.0),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Matrix {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    e: f32,
    f: f32,
}

impl Matrix {
    /// 执行 `identity` 内部处理逻辑（所属模块：`pdf_to_docx`）。
    fn identity() -> Self {
        Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            e: 0.0,
            f: 0.0,
        }
    }

    /// 执行 `multiply` 内部处理逻辑（所属模块：`pdf_to_docx`）。
    fn multiply(&self, other: &Matrix) -> Matrix {
        Matrix {
            a: other.a * self.a + other.b * self.c,
            b: other.a * self.b + other.b * self.d,
            c: other.c * self.a + other.d * self.c,
            d: other.c * self.b + other.d * self.d,
            e: other.e * self.a + other.f * self.c + self.e,
            f: other.e * self.b + other.f * self.d + self.f,
        }
    }

    /// 执行 `transform point` 内部处理逻辑（所属模块：`pdf_to_docx`）。
    fn transform_point(&self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    /// 执行 `scale x` 内部处理逻辑（所属模块：`pdf_to_docx`）。
    fn scale_x(&self) -> f32 {
        let sx = (self.a * self.a + self.b * self.b).sqrt();
        if sx > 0.001 { sx } else { 1.0 }
    }

    /// 执行 `scale y` 内部处理逻辑（所属模块：`pdf_to_docx`）。
    fn scale_y(&self) -> f32 {
        let sy = (self.c * self.c + self.d * self.d).sqrt();
        if sy > 0.001 {
            sy
        } else {
            let sx = (self.a * self.a + self.b * self.b).sqrt();
            if sx > 0.001 { sx } else { 1.0 }
        }
    }
}

#[derive(Debug, Clone)]
struct GraphicsState {
    ctm: Matrix,
    font_name: Vec<u8>,
    font_size: f32,
    fill_rgb: (u8, u8, u8),
}

impl Default for GraphicsState {
    /// 返回 `pdf_to_docx` 结构的默认配置实例。
    fn default() -> Self {
        Self {
            ctm: Matrix::identity(),
            font_name: Vec::new(),
            font_size: 11.0,
            fill_rgb: (0, 0, 0),
        }
    }
}

/// 纯 Rust 自研布局感知 PDF 转 DOCX 引擎：
/// - 提取真实页面尺寸（MediaBox）
/// - 保留文字字号、粗体/斜体、字体颜色、对齐方式与段间距
/// - 提取并内嵌 PDF 中的图片（JPEG/PNG/FlateDecode/SMask），按真实纵向阅读顺序还原
pub fn pdf_to_docx(
    input: &Path,
    output: &Path,
    options: &PdfToDocxOptions,
) -> Result<PdfToDocxResult, ConvertError> {
    if !input.is_file() {
        return Err(ConvertError::InputNotFound(input.to_path_buf()));
    }

    let doc = Document::load(input).map_err(|e| ConvertError::PdfError(e.to_string()))?;
    let pages_map = doc.get_pages();
    let mut page_nums: Vec<u32> = pages_map.keys().copied().collect();
    page_nums.sort_unstable();

    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let mut page_width_pt = 595.28_f32;
    let mut page_height_pt = 841.89_f32;
    if let Some(&first_pid) = page_nums.first().and_then(|n| pages_map.get(n)) {
        let (w, h) = get_page_media_box(&doc, first_pid);
        page_width_pt = w;
        page_height_pt = h;
    }

    let mut all_pages_elements: Vec<(f32, f32, Vec<PageElement>)> = Vec::with_capacity(page_nums.len());
    let mut font_sizes_sample: Vec<f32> = Vec::new();

    for &page_num in &page_nums {
        let page_id = pages_map[&page_num];
        let (pw, ph) = get_page_media_box(&doc, page_id);
        let fonts = collect_page_fonts(&doc, page_id);
        let xobjects = collect_page_xobjects(&doc, page_id);

        let mut spans: Vec<StyledSpan> = Vec::new();
        let mut images: Vec<ExtractedImage> = Vec::new();
        let mut segments: Vec<LineSeg> = Vec::new();
        let content_bytes = doc.get_page_content(page_id);
        let mut visited_forms = HashSet::new();

        parse_content_stream(
            &doc,
            &content_bytes,
            &fonts,
            &xobjects,
            &options.font_name,
            &mut GraphicsState::default(),
            &mut spans,
            &mut images,
            &mut segments,
            &mut visited_forms,
            0,
        );

        // If custom stream decoding produced no usable text (e.g. exotic font encoding), fallback to lopdf extract_text
        let has_readable_text = spans.iter().any(|s| !s.text.trim().is_empty() && !s.text.contains('\u{FFFD}'));
        if !has_readable_text {
            if let Ok(fallback_text) = doc.extract_text(&[page_num]) {
                let fallback_lines: Vec<&str> = fallback_text
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect();
                if !fallback_lines.is_empty() {
                    spans.clear();
                    let mut y = ph - 72.0;
                    for line in fallback_lines {
                        spans.push(StyledSpan {
                            x: 72.0,
                            y,
                            width_est: estimate_text_width(line, 11.0),
                            text: line.to_string(),
                            font_family: options.font_name.clone(),
                            font_size_pt: 11.0,
                            bold: false,
                            italic: false,
                            color_hex: None,
                        });
                        y -= 16.0;
                    }
                }
            }
        }

        // Detect bordered tables from vector grid segments and assign table spans into cells
        let (tables, remaining_spans) = detect_tables_from_grid(&segments, spans);
        let mut elements = group_spans_into_lines(remaining_spans);
        for el in &elements {
            if let PageElement::Line { max_font_pt, .. } = el {
                font_sizes_sample.push(*max_font_pt);
            }
        }
        for tbl in tables {
            elements.push(PageElement::Table(tbl));
        }
        for img in images {
            elements.push(PageElement::Image(img));
        }

        // Sort top-to-bottom (higher PDF y = closer to top of page)
        elements.sort_by(|a, b| {
            b.sort_y()
                .partial_cmp(&a.sort_y())
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        all_pages_elements.push((pw, ph, elements));
    }

    // Compute median body font size to infer headings automatically
    let median_font_pt = compute_median(&mut font_sizes_sample).unwrap_or(11.0);

    let mut body_xml = String::new();
    let mut paragraph_count = 0usize;
    let mut media_files: Vec<(String, &'static str, Vec<u8>)> = Vec::new();
    let mut rels_entries: Vec<(String, String)> = Vec::new();
    let mut used_image_exts: HashSet<&'static str> = HashSet::new();
    let mut next_rid = 2usize; // rId1 is styles.xml
    let mut next_docpr_id = 1usize;

    if let Some(title) = &options.title {
        if !title.trim().is_empty() {
            body_xml.push_str(&render_simple_paragraph(
                title.trim(),
                Some("Heading1"),
                &options.font_name,
                options.font_size_half_pts + 10,
            ));
            paragraph_count += 1;
        }
    }

    let page_margin_pt = 56.7_f32; // matches w:pgMar 1134 twips (20mm)
    let printable_width_pt = (page_width_pt - page_margin_pt * 2.0).max(240.0);

    for (idx, (pw, ph, elements)) in all_pages_elements.iter().enumerate() {
        if idx > 0 && options.insert_page_breaks {
            body_xml.push_str(r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#);
        }

        if elements.is_empty() {
            body_xml.push_str(&render_simple_paragraph(
                "",
                None,
                &options.font_name,
                options.font_size_half_pts,
            ));
            paragraph_count += 1;
            continue;
        }

        // Collect text line bounding boxes on this page to detect floating/side-by-side images accurately
        let line_boxes: Vec<(f32, f32, f32, f32)> = elements
            .iter()
            .filter_map(|el| match el {
                PageElement::Line {
                    y,
                    x_min,
                    x_max,
                    max_font_pt,
                    ..
                } => Some((*x_min, *x_max, *y - max_font_pt * 0.25, *y + *max_font_pt)),
                _ => None,
            })
            .collect();

        // Separate floating/overlapping images (anchored at exact page coordinates) from flow elements
        let mut floating_anchor_runs = String::new();
        let mut flow_elements: Vec<&PageElement> = Vec::with_capacity(elements.len());

        for elem in elements {
            if let PageElement::Image(img) = elem {
                let mut v_overlap_count = 0usize;
                let mut h_overlap_with_text = false;
                for &(lx0, lx1, ly0, ly1) in &line_boxes {
                    let v_overlap = img.y_top > ly0 + 2.0 && img.y_bottom < ly1 - 2.0;
                    if v_overlap {
                        v_overlap_count += 1;
                        let h_overlap = (img.x + img.width_pt) > lx0 + 4.0 && img.x < lx1 - 4.0;
                        if h_overlap {
                            h_overlap_with_text = true;
                        }
                    }
                }
                let is_large_bg = img.width_pt >= pw * 0.75 && img.height_pt >= ph * 0.65;
                if v_overlap_count > 0 || is_large_bg {
                    let img_idx = media_files.len() + 1;
                    let filename = format!("image{img_idx}.{}", img.ext);
                    let rid = format!("rId{next_rid}");
                    next_rid += 1;
                    let docpr_id = next_docpr_id;
                    next_docpr_id += 1;

                    used_image_exts.insert(img.ext);
                    rels_entries.push((rid.clone(), format!("media/{filename}")));
                    media_files.push((filename.clone(), img.ext, img.bytes.clone()));

                    let cx_emu = (img.width_pt.max(8.0) as f64 * 12700.0).round() as u64;
                    let cy_emu = (img.height_pt.max(8.0) as f64 * 12700.0).round() as u64;
                    let pos_x_emu = (img.x.max(0.0) as f64 * 12700.0).round() as i64;
                    let pos_y_emu = ((ph - img.y_top).max(0.0) as f64 * 12700.0).round() as i64;
                    let behind_doc = if h_overlap_with_text || is_large_bg { "1" } else { "0" };
                    let wrap_xml = if h_overlap_with_text || is_large_bg {
                        "<wp:wrapNone/>"
                    } else {
                        r#"<wp:wrapSquare wrapText="bothSides"/>"#
                    };

                    floating_anchor_runs.push_str(&format!(
                        r#"<w:r><w:drawing><wp:anchor distT="0" distB="0" distL="114300" distR="114300" simplePos="0" relativeHeight="{rel_h}" behindDoc="{behind_doc}" locked="0" layoutInCell="1" allowOverlap="1" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"><wp:simplePos x="0" y="0"/><wp:positionH relativeFrom="page"><wp:posOffset>{pos_x_emu}</wp:posOffset></wp:positionH><wp:positionV relativeFrom="page"><wp:posOffset>{pos_y_emu}</wp:posOffset></wp:positionV><wp:extent cx="{cx_emu}" cy="{cy_emu}"/><wp:effectExtent l="0" t="0" r="0" b="0"/>{wrap_xml}<wp:docPr id="{docpr_id}" name="Picture {docpr_id}"/><wp:cNvGraphicFramePr/><a:graphic xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:nvPicPr><pic:cNvPr id="{docpr_id}" name="{filename}"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="{rid}"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx_emu}" cy="{cy_emu}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:anchor></w:drawing></w:r>"#,
                        rel_h = 251658240 + docpr_id * 10
                    ));
                    continue;
                }
            }
            flow_elements.push(elem);
        }

        // Attach floating page-anchored images onto the first paragraph of this page (zero extra vertical space)
        let mut pending_anchors = Some(floating_anchor_runs);
        let mut prev_y: Option<f32> = None;

        for elem in flow_elements {
            match elem {
                PageElement::Line {
                    y,
                    x_min,
                    x_max,
                    max_font_pt,
                    spans,
                } => {
                    let space_before_twips = if let Some(py) = prev_y {
                        let gap = (py - *y - *max_font_pt * 1.15).max(0.0);
                        ((gap * 20.0) as u32).min(480)
                    } else {
                        0
                    };
                    prev_y = Some(*y);

                    let align = infer_alignment(*x_min, *x_max, *pw);
                    let indent_left_twips = if align == "left" {
                        let extra_pt = (*x_min - page_margin_pt).max(0.0);
                        if extra_pt > 6.0 {
                            ((extra_pt * 20.0).round() as u32).min(4800)
                        } else {
                            0
                        }
                    } else {
                        0
                    };

                    let heading_style = if *max_font_pt >= median_font_pt * 1.45 && *max_font_pt >= 15.0 {
                        Some("Heading1")
                    } else if *max_font_pt >= median_font_pt * 1.22 && *max_font_pt >= 13.0 {
                        Some("Heading2")
                    } else {
                        None
                    };

                    let anchor_prefix = pending_anchors.take().unwrap_or_default();
                    body_xml.push_str(&render_styled_paragraph(
                        spans,
                        heading_style,
                        align,
                        space_before_twips,
                        indent_left_twips,
                        &anchor_prefix,
                    ));
                    paragraph_count += 1;
                }
                PageElement::Image(img) => {
                    let img_idx = media_files.len() + 1;
                    let filename = format!("image{img_idx}.{}", img.ext);
                    let rid = format!("rId{next_rid}");
                    next_rid += 1;
                    let docpr_id = next_docpr_id;
                    next_docpr_id += 1;

                    used_image_exts.insert(img.ext);
                    rels_entries.push((rid.clone(), format!("media/{filename}")));
                    media_files.push((filename.clone(), img.ext, img.bytes.clone()));

                    // Use exact CTM dimensions; only scale down if wider/taller than printable area
                    let mut draw_w = img.width_pt.max(12.0);
                    let mut draw_h = img.height_pt.max(12.0);
                    if draw_w > printable_width_pt {
                        let ratio = printable_width_pt / draw_w;
                        draw_w = printable_width_pt;
                        draw_h *= ratio;
                    }
                    let max_h = (ph - page_margin_pt * 2.0).max(200.0);
                    if draw_h > max_h {
                        let ratio = max_h / draw_h;
                        draw_h = max_h;
                        draw_w *= ratio;
                    }

                    let space_before_twips = if let Some(py) = prev_y {
                        let gap = (py - img.y_top).max(0.0);
                        ((gap * 20.0).round() as u32).min(480)
                    } else {
                        40
                    };

                    let cx_emu = (draw_w as f64 * 12700.0).round() as u64;
                    let cy_emu = (draw_h as f64 * 12700.0).round() as u64;
                    let align = infer_alignment(img.x, img.x + draw_w, *pw);
                    let mut p_pr = String::new();
                    match align {
                        "center" => p_pr.push_str(r#"<w:jc w:val="center"/>"#),
                        "right" => p_pr.push_str(r#"<w:jc w:val="right"/>"#),
                        _ => {
                            let extra_pt = (img.x - page_margin_pt).max(0.0);
                            if extra_pt > 6.0 {
                                let ind = ((extra_pt * 20.0).round() as u32).min(4800);
                                p_pr.push_str(&format!(r#"<w:ind w:left="{ind}"/>"#));
                            }
                        }
                    }
                    p_pr.push_str(&format!(
                        r#"<w:spacing w:before="{space_before_twips}" w:after="80"/>"#
                    ));

                    let anchor_prefix = pending_anchors.take().unwrap_or_default();
                    body_xml.push_str(&format!(
                        r#"<w:p><w:pPr>{p_pr}</w:pPr>{anchor_prefix}<w:r><w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"><wp:extent cx="{cx_emu}" cy="{cy_emu}"/><wp:docPr id="{docpr_id}" name="Picture {docpr_id}"/><a:graphic xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:nvPicPr><pic:cNvPr id="{docpr_id}" name="{filename}"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="{rid}"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx_emu}" cy="{cy_emu}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#
                    ));
                    prev_y = Some(img.y_bottom);
                    paragraph_count += 1;
                }
                PageElement::Table(tbl) => {
                    let anchor_prefix = pending_anchors.take().unwrap_or_default();
                    if !anchor_prefix.is_empty() {
                        body_xml.push_str(&format!(r#"<w:p>{anchor_prefix}</w:p>"#));
                    }
                    body_xml.push_str(&render_ooxml_table(tbl, printable_width_pt));
                    if let Some(&y_bot) = tbl.y_rows.last() {
                        prev_y = Some(y_bot);
                    }
                    paragraph_count += tbl.cells.len();
                }
            }
        }

        // If a page had ONLY floating images and no flow elements, emit one empty anchor host paragraph
        if let Some(leftover) = pending_anchors {
            if !leftover.is_empty() {
                body_xml.push_str(&format!(r#"<w:p>{leftover}</w:p>"#));
                paragraph_count += 1;
            }
        }
    }

    let pg_w_twips = (page_width_pt * 20.0).round() as u32;
    let pg_h_twips = (page_height_pt * 20.0).round() as u32;
    let orient_attr = if pg_w_twips > pg_h_twips {
        r#" w:orient="landscape""#
    } else {
        ""
    };

    let document_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
  <w:body>
    {body_xml}
    <w:sectPr>
      <w:pgSz w:w="{pg_w_twips}" w:h="{pg_h_twips}"{orient_attr}/>
      <w:pgMar w:top="1134" w:right="1134" w:bottom="1134" w:left="1134" w:header="708" w:footer="708" w:gutter="0"/>
    </w:sectPr>
  </w:body>
</w:document>"#
    );

    let mut ct_media = String::new();
    for ext in &used_image_exts {
        let mime = match *ext {
            "jpg" | "jpeg" => "image/jpeg",
            _ => "image/png",
        };
        ct_media.push_str(&format!(
            r#"  <Default Extension="{ext}" ContentType="{mime}"/>"#
        ));
        ct_media.push('\n');
    }
    let content_types_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
{ct_media}  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
</Types>"#
    );

    let mut doc_rels_extra = String::new();
    for (rid, target) in &rels_entries {
        doc_rels_extra.push_str(&format!(
            r#"  <Relationship Id="{rid}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="{target}"/>"#
        ));
        doc_rels_extra.push('\n');
    }
    let doc_rels_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
{doc_rels_extra}</Relationships>"#
    );

    let file = File::create(output)?;
    let mut zip = ZipWriter::new(file);
    let zip_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("[Content_Types].xml", zip_opts)?;
    zip.write_all(content_types_xml.as_bytes())?;

    zip.start_file("_rels/.rels", zip_opts)?;
    zip.write_all(ROOT_RELS_XML.as_bytes())?;

    zip.start_file("word/_rels/document.xml.rels", zip_opts)?;
    zip.write_all(doc_rels_xml.as_bytes())?;

    zip.start_file("word/styles.xml", zip_opts)?;
    zip.write_all(styles_xml(&options.font_name, options.font_size_half_pts).as_bytes())?;

    zip.start_file("word/document.xml", zip_opts)?;
    zip.write_all(document_xml.as_bytes())?;

    for (filename, _ext, bytes) in &media_files {
        zip.start_file(format!("word/media/{filename}"), zip_opts)?;
        zip.write_all(bytes)?;
    }

    zip.finish()?;

    let meta = std::fs::metadata(output)?;
    Ok(PdfToDocxResult {
        output_path: output.to_path_buf(),
        page_count: page_nums.len(),
        paragraph_count,
        images_extracted: media_files.len(),
        file_size_bytes: meta.len(),
        engine_used: "Folio 内置排版引擎（纯 Rust 保留图文样式）".to_string(),
        quality: None,
    })
}

/// 获取 `page media box`（所属模块：`pdf_to_docx`）。
fn get_page_media_box(doc: &Document, page_id: ObjectId) -> (f32, f32) {
    let mut cur = Some(page_id);
    while let Some(id) = cur {
        if let Ok(dict) = doc.get_dictionary(id) {
            if let Ok(mb) = dict.get(b"MediaBox").and_then(|o| doc.dereference(o)).map(|(_, o)| o) {
                if let Ok(arr) = mb.as_array() {
                    if arr.len() >= 4 {
                        let x0 = obj_f32(&arr[0]).unwrap_or(0.0);
                        let y0 = obj_f32(&arr[1]).unwrap_or(0.0);
                        let x1 = obj_f32(&arr[2]).unwrap_or(595.28);
                        let y1 = obj_f32(&arr[3]).unwrap_or(841.89);
                        let w = (x1 - x0).abs();
                        let h = (y1 - y0).abs();
                        if w > 50.0 && h > 50.0 {
                            return (w, h);
                        }
                    }
                }
            }
            cur = dict.get(b"Parent").and_then(|o| o.as_reference()).ok();
        } else {
            break;
        }
    }
    (595.28, 841.89)
}

/// 收集 `page fonts`（所属模块：`pdf_to_docx`）。
fn collect_page_fonts(doc: &Document, page_id: ObjectId) -> HashMap<Vec<u8>, FontMeta> {
    let mut out = HashMap::new();
    let Ok(fonts) = doc.get_page_fonts(page_id) else {
        return out;
    };
    for (name, font_dict) in fonts {
        let meta = parse_font_meta(doc, font_dict);
        out.insert(name, meta);
    }
    out
}

/// 解析 `font meta`（所属模块：`pdf_to_docx`）。
fn parse_font_meta(doc: &Document, font_dict: &lopdf::Dictionary) -> FontMeta {
    let base_font_raw = font_dict
        .get(b"BaseFont")
        .and_then(|o| o.as_name())
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_else(|_| "Microsoft YaHei".to_string());

    // Strip subset prefix like "ABCDEF+SimHei"
    let clean_name = base_font_raw
        .split_once('+')
        .map(|(_, rest)| rest)
        .unwrap_or(&base_font_raw);

    let lower = clean_name.to_ascii_lowercase();
    let mut bold = lower.contains("bold")
        || lower.contains("heavy")
        || lower.contains("black")
        || lower.contains("demi")
        || lower.contains("semibold")
        || lower.contains("simhei")
        || lower.contains("heiti");
    let mut italic = lower.contains("italic") || lower.contains("oblique");

    // Inspect FontDescriptor (or descendant CIDFont's FontDescriptor) for flags/weight
    let desc_dict = font_dict
        .get(b"FontDescriptor")
        .and_then(|o| doc.dereference(o))
        .ok()
        .and_then(|(_, o)| o.as_dict().ok())
        .or_else(|| {
            font_dict
                .get(b"DescendantFonts")
                .and_then(|o| doc.dereference(o))
                .ok()
                .and_then(|(_, o)| o.as_array().ok())
                .and_then(|arr| arr.first())
                .and_then(|o| doc.dereference(o).ok())
                .and_then(|(_, o)| o.as_dict().ok())
                .and_then(|cid| cid.get(b"FontDescriptor").ok())
                .and_then(|o| doc.dereference(o).ok())
                .and_then(|(_, o)| o.as_dict().ok())
        });

    if let Some(desc) = desc_dict {
        if let Ok(flags) = desc.get(b"Flags").and_then(|o| o.as_i64()) {
            if (flags & (1 << 6)) != 0 {
                italic = true;
            }
            if (flags & (1 << 18)) != 0 {
                bold = true;
            }
        }
        if let Ok(weight) = desc.get(b"FontWeight").and_then(|o| o.as_i64()) {
            if weight >= 600 {
                bold = true;
            }
        }
    }

    let is_utf16 = font_dict
        .get(b"Encoding")
        .and_then(|o| o.as_name())
        .map(|enc| {
            let s = String::from_utf8_lossy(enc);
            s.contains("UTF16") || s.contains("UCS2")
        })
        .unwrap_or(false);

    let mut to_unicode = HashMap::new();
    let mut code_byte_len = if is_utf16 { 2 } else { 1 };
    if let Ok(tu_obj) = font_dict.get(b"ToUnicode") {
        if let Ok((_, Object::Stream(stream))) = doc.dereference(tu_obj) {
            let mut s_clone = stream.clone();
            let _ = s_clone.decompress();
            let (map, blen) = parse_tounicode_cmap(&s_clone.content);
            if !map.is_empty() {
                to_unicode = map;
                code_byte_len = blen;
            }
        }
    }

    let family = map_pdf_font_family(clean_name);

    FontMeta {
        family,
        bold,
        italic,
        is_utf16,
        to_unicode,
        code_byte_len,
    }
}

/// 映射 `pdf font family`（所属模块：`pdf_to_docx`）。
fn map_pdf_font_family(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("yahei") {
        "Microsoft YaHei".to_string()
    } else if lower.contains("simsun") || lower.contains("song") || lower.contains("stsong") {
        "SimSun".to_string()
    } else if lower.contains("simhei") || lower.contains("heiti") {
        "SimHei".to_string()
    } else if lower.contains("kaiti") || lower.contains("simkai") {
        "KaiTi".to_string()
    } else if lower.contains("fangsong") {
        "FangSong".to_string()
    } else if lower.contains("noto") && lower.contains("cjk") {
        "Microsoft YaHei".to_string()
    } else if lower.contains("times") {
        "Times New Roman".to_string()
    } else if lower.contains("arial") || lower.contains("helvetica") || lower.contains("liberation") {
        "Arial".to_string()
    } else if lower.contains("courier") || lower.contains("mono") || lower.contains("consolas") {
        "Consolas".to_string()
    } else {
        // Strip style suffixes like -Bold, ,Italic
        let base = raw
            .split(&['-', ','][..])
            .next()
            .unwrap_or(raw)
            .trim();
        if base.is_empty() {
            "Microsoft YaHei".to_string()
        } else {
            base.to_string()
        }
    }
}

/// 解析 `tounicode cmap`（所属模块：`pdf_to_docx`）。
fn parse_tounicode_cmap(data: &[u8]) -> (HashMap<u32, String>, usize) {
    let text = String::from_utf8_lossy(data);
    let mut map = HashMap::new();
    let mut code_byte_len = 1usize;

    // Extract hex tokens like <0041>
    let lines: Vec<&str> = text.lines().collect();
    let mut mode = 0u8; // 1 = bfchar, 2 = bfrange

    for line in lines {
        let trimmed = line.trim();
        if trimmed.contains("beginbfchar") {
            mode = 1;
            continue;
        } else if trimmed.contains("endbfchar") {
            mode = 0;
            continue;
        } else if trimmed.contains("beginbfrange") {
            mode = 2;
            continue;
        } else if trimmed.contains("endbfrange") {
            mode = 0;
            continue;
        }

        if mode == 1 {
            let toks = extract_hex_tokens(trimmed);
            if toks.len() >= 2 {
                if toks[0].len() >= 4 {
                    code_byte_len = 2;
                }
                if let Ok(code) = u32::from_str_radix(&toks[0], 16) {
                    let unicode = decode_utf16be_hex(&toks[1]);
                    if !unicode.is_empty() {
                        map.insert(code, unicode);
                    }
                }
            }
        } else if mode == 2 {
            let toks = extract_hex_tokens(trimmed);
            if toks.len() >= 3 {
                if toks[0].len() >= 4 {
                    code_byte_len = 2;
                }
                if let (Ok(start), Ok(end)) = (
                    u32::from_str_radix(&toks[0], 16),
                    u32::from_str_radix(&toks[1], 16),
                ) {
                    if end >= start && (end - start) <= 4096 {
                        if trimmed.contains('[') {
                            // Array mapping: <start> <end> [<u1> <u2> ...]
                            for (i, dst_hex) in toks[2..].iter().enumerate() {
                                let code = start + i as u32;
                                if code > end {
                                    break;
                                }
                                let u = decode_utf16be_hex(dst_hex);
                                if !u.is_empty() {
                                    map.insert(code, u);
                                }
                            }
                        } else if let Ok(base_u) = u32::from_str_radix(&toks[2], 16) {
                            for offset in 0..=(end - start) {
                                if let Some(ch) = char::from_u32(base_u + offset) {
                                    map.insert(start + offset, ch.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    (map, code_byte_len)
}

/// 提取 `hex tokens`（所属模块：`pdf_to_docx`）。
fn extract_hex_tokens(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(start) = rest.find('<') {
        let after = &rest[start + 1..];
        if let Some(end) = after.find('>') {
            let token = after[..end].trim();
            if !token.is_empty() && token.chars().all(|c| c.is_ascii_hexdigit()) {
                out.push(token.to_string());
            }
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    out
}

/// 解码 `utf16be hex`（所属模块：`pdf_to_docx`）。
fn decode_utf16be_hex(hex: &str) -> String {
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    let chars: Vec<char> = hex.chars().collect();
    let mut i = 0;
    while i + 1 < chars.len() {
        if let Ok(b) = u8::from_str_radix(&format!("{}{}", chars[i], chars[i + 1]), 16) {
            bytes.push(b);
        }
        i += 2;
    }
    if bytes.len() >= 2 && bytes.len() % 2 == 0 {
        let u16s: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if bytes.len() == 1 {
        (bytes[0] as char).to_string()
    } else {
        String::new()
    }
}

/// 收集 `page xobjects`（所属模块：`pdf_to_docx`）。
fn collect_page_xobjects(doc: &Document, page_id: ObjectId) -> HashMap<Vec<u8>, ObjectId> {
    let mut map = HashMap::new();
    let Ok((res_opt, res_ids)) = doc.get_page_resources(page_id) else {
        return map;
    };
    if let Some(res) = res_opt {
        collect_xobjects_from_resources(doc, res, &mut map);
    }
    for rid in res_ids {
        if let Ok(res_dict) = doc.get_dictionary(rid) {
            collect_xobjects_from_resources(doc, res_dict, &mut map);
        }
    }
    map
}

/// 收集 `xobjects from resources`（所属模块：`pdf_to_docx`）。
fn collect_xobjects_from_resources(
    doc: &Document,
    res: &lopdf::Dictionary,
    map: &mut HashMap<Vec<u8>, ObjectId>,
) {
    if let Ok(xobj) = res.get(b"XObject") {
        if let Ok((_, Object::Dictionary(dict))) = doc.dereference(xobj) {
            for (name, val) in dict.iter() {
                if let Ok(id) = val.as_reference() {
                    map.insert(name.clone(), id);
                }
            }
        }
    }
}

/// 解析 `content stream`（所属模块：`pdf_to_docx`）。
#[allow(clippy::too_many_arguments)]
fn parse_content_stream(
    doc: &Document,
    content_bytes: &[u8],
    fonts: &HashMap<Vec<u8>, FontMeta>,
    xobjects: &HashMap<Vec<u8>, ObjectId>,
    default_font: &str,
    state: &mut GraphicsState,
    spans: &mut Vec<StyledSpan>,
    images: &mut Vec<ExtractedImage>,
    segments: &mut Vec<LineSeg>,
    visited_forms: &mut HashSet<ObjectId>,
    depth: usize,
) {
    if depth > 6 {
        return;
    }
    let Ok(content) = lopdf::content::Content::decode(content_bytes) else {
        return;
    };

    let mut stack: Vec<GraphicsState> = Vec::new();
    let mut tm = Matrix::identity();
    let mut tlm = Matrix::identity();
    let mut leading: f32 = 0.0;
    let mut path_cur: Option<(f32, f32)> = None;
    let mut path_start: Option<(f32, f32)> = None;
    let mut pending_path: Vec<LineSeg> = Vec::new();

    for op in content.operations {
        match op.operator.as_str() {
            "q" => stack.push(state.clone()),
            "Q" => {
                if let Some(prev) = stack.pop() {
                    *state = prev;
                }
            }
            "cm" => {
                if op.operands.len() >= 6 {
                    let m = Matrix {
                        a: obj_f32(&op.operands[0]).unwrap_or(1.0),
                        b: obj_f32(&op.operands[1]).unwrap_or(0.0),
                        c: obj_f32(&op.operands[2]).unwrap_or(0.0),
                        d: obj_f32(&op.operands[3]).unwrap_or(1.0),
                        e: obj_f32(&op.operands[4]).unwrap_or(0.0),
                        f: obj_f32(&op.operands[5]).unwrap_or(0.0),
                    };
                    state.ctm = state.ctm.multiply(&m);
                }
            }
            "rg" => {
                if op.operands.len() >= 3 {
                    let r = (obj_f32(&op.operands[0]).unwrap_or(0.0).clamp(0.0, 1.0) * 255.0).round() as u8;
                    let g = (obj_f32(&op.operands[1]).unwrap_or(0.0).clamp(0.0, 1.0) * 255.0).round() as u8;
                    let b = (obj_f32(&op.operands[2]).unwrap_or(0.0).clamp(0.0, 1.0) * 255.0).round() as u8;
                    state.fill_rgb = (r, g, b);
                }
            }
            "g" => {
                if let Some(gray) = op.operands.first().and_then(obj_f32) {
                    let v = (gray.clamp(0.0, 1.0) * 255.0).round() as u8;
                    state.fill_rgb = (v, v, v);
                }
            }
            "k" => {
                if op.operands.len() >= 4 {
                    let c = obj_f32(&op.operands[0]).unwrap_or(0.0).clamp(0.0, 1.0);
                    let m = obj_f32(&op.operands[1]).unwrap_or(0.0).clamp(0.0, 1.0);
                    let y = obj_f32(&op.operands[2]).unwrap_or(0.0).clamp(0.0, 1.0);
                    let k = obj_f32(&op.operands[3]).unwrap_or(0.0).clamp(0.0, 1.0);
                    let r = ((1.0 - c) * (1.0 - k) * 255.0).round() as u8;
                    let g = ((1.0 - m) * (1.0 - k) * 255.0).round() as u8;
                    let b = ((1.0 - y) * (1.0 - k) * 255.0).round() as u8;
                    state.fill_rgb = (r, g, b);
                }
            }
            "m" => {
                if op.operands.len() >= 2 {
                    let x = obj_f32(&op.operands[0]).unwrap_or(0.0);
                    let y = obj_f32(&op.operands[1]).unwrap_or(0.0);
                    let pt = state.ctm.transform_point(x, y);
                    path_cur = Some(pt);
                    path_start = Some(pt);
                }
            }
            "l" => {
                if op.operands.len() >= 2 {
                    let x = obj_f32(&op.operands[0]).unwrap_or(0.0);
                    let y = obj_f32(&op.operands[1]).unwrap_or(0.0);
                    let pt = state.ctm.transform_point(x, y);
                    if let Some(prev) = path_cur {
                        pending_path.push(LineSeg { x0: prev.0, y0: prev.1, x1: pt.0, y1: pt.1 });
                    }
                    path_cur = Some(pt);
                }
            }
            "h" => {
                if let (Some(prev), Some(st)) = (path_cur, path_start) {
                    pending_path.push(LineSeg { x0: prev.0, y0: prev.1, x1: st.0, y1: st.1 });
                    path_cur = Some(st);
                }
            }
            "re" => {
                if op.operands.len() >= 4 {
                    let x = obj_f32(&op.operands[0]).unwrap_or(0.0);
                    let y = obj_f32(&op.operands[1]).unwrap_or(0.0);
                    let w = obj_f32(&op.operands[2]).unwrap_or(0.0);
                    let h = obj_f32(&op.operands[3]).unwrap_or(0.0);
                    let p0 = state.ctm.transform_point(x, y);
                    let p1 = state.ctm.transform_point(x + w, y);
                    let p2 = state.ctm.transform_point(x + w, y + h);
                    let p3 = state.ctm.transform_point(x, y + h);
                    let rw = (p1.0 - p0.0).abs();
                    let rh = (p3.1 - p0.1).abs();
                    if rh <= 3.5 && rw >= 12.0 {
                        // Thin horizontal bar (common in Word/LibreOffice table borders)
                        let ym = (p0.1 + p3.1) * 0.5;
                        pending_path.push(LineSeg { x0: p0.0.min(p1.0), y0: ym, x1: p0.0.max(p1.0), y1: ym });
                    } else if rw <= 3.5 && rh >= 8.0 {
                        // Thin vertical bar
                        let xm = (p0.0 + p1.0) * 0.5;
                        pending_path.push(LineSeg { x0: xm, y0: p0.1.min(p3.1), x1: xm, y1: p0.1.max(p3.1) });
                    } else if rw >= 12.0 && rh >= 8.0 {
                        // Cell / box rectangle: emit all 4 borders
                        pending_path.push(LineSeg { x0: p0.0, y0: p0.1, x1: p1.0, y1: p1.1 });
                        pending_path.push(LineSeg { x0: p3.0, y0: p3.1, x1: p2.0, y1: p2.1 });
                        pending_path.push(LineSeg { x0: p0.0, y0: p0.1, x1: p3.0, y1: p3.1 });
                        pending_path.push(LineSeg { x0: p1.0, y0: p1.1, x1: p2.0, y1: p2.1 });
                    }
                }
            }
            "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" => {
                // 仅在路径被实际描边或填充时提交为表格候选线段，避免把不可见的裁剪框 (W n) 误判为表格边框
                segments.append(&mut pending_path);
                path_cur = None;
                path_start = None;
            }
            "n" => {
                // 不可见裁剪路径结束，直接丢弃暂存线段
                pending_path.clear();
                path_cur = None;
                path_start = None;
            }
            "BT" => {
                tm = Matrix::identity();
                tlm = Matrix::identity();
            }
            "Tf" => {
                if let Some(Object::Name(fname)) = op.operands.first() {
                    state.font_name = fname.clone();
                }
                if let Some(sz) = op.operands.get(1).and_then(obj_f32) {
                    state.font_size = sz.abs().max(1.0);
                }
            }
            "TL" => {
                if let Some(tl) = op.operands.first().and_then(obj_f32) {
                    leading = tl;
                }
            }
            "Tm" => {
                if op.operands.len() >= 6 {
                    let m = Matrix {
                        a: obj_f32(&op.operands[0]).unwrap_or(1.0),
                        b: obj_f32(&op.operands[1]).unwrap_or(0.0),
                        c: obj_f32(&op.operands[2]).unwrap_or(0.0),
                        d: obj_f32(&op.operands[3]).unwrap_or(1.0),
                        e: obj_f32(&op.operands[4]).unwrap_or(0.0),
                        f: obj_f32(&op.operands[5]).unwrap_or(0.0),
                    };
                    tm = m;
                    tlm = m;
                }
            }
            "Td" | "TD" => {
                let tx = op.operands.first().and_then(obj_f32).unwrap_or(0.0);
                let ty = op.operands.get(1).and_then(obj_f32).unwrap_or(0.0);
                if op.operator == "TD" {
                    leading = -ty;
                }
                let trans = Matrix {
                    a: 1.0,
                    b: 0.0,
                    c: 0.0,
                    d: 1.0,
                    e: tx,
                    f: ty,
                };
                tlm = tlm.multiply(&trans);
                tm = tlm;
            }
            "T*" => {
                let trans = Matrix {
                    a: 1.0,
                    b: 0.0,
                    c: 0.0,
                    d: 1.0,
                    e: 0.0,
                    f: -leading,
                };
                tlm = tlm.multiply(&trans);
                tm = tlm;
            }
            "Tj" | "'" | "\"" => {
                if op.operator == "'" || op.operator == "\"" {
                    let trans = Matrix {
                        a: 1.0,
                        b: 0.0,
                        c: 0.0,
                        d: 1.0,
                        e: 0.0,
                        f: -leading,
                    };
                    tlm = tlm.multiply(&trans);
                    tm = tlm;
                }
                // `'` 与 `"` 均为 3 操作数（aw、ac、string），文本恒在索引 2；
                // 若 `'` 误取 operands.first()（数值 aw），整行文字会被静默丢弃。
                let str_op = if op.operator == "\"" || op.operator == "'" {
                    op.operands.get(2)
                } else {
                    op.operands.first()
                };
                if let Some(Object::String(bytes, _)) = str_op {
                    emit_text_span(bytes, fonts, default_font, state, &mut tm, spans);
                }
            }
            "TJ" => {
                if let Some(Object::Array(items)) = op.operands.first() {
                    let mut combined = String::new();
                    let font_meta = fonts.get(&state.font_name);
                    let eff_matrix = state.ctm.multiply(&tm);
                    let (x, y) = eff_matrix.transform_point(0.0, 0.0);
                    let eff_size = (state.font_size * eff_matrix.scale_y()).clamp(6.0, 72.0);

                    for item in items {
                        match item {
                            Object::String(bytes, _) => {
                                combined.push_str(&decode_bytes_with_font(bytes, font_meta));
                            }
                            Object::Integer(kerning) if *kerning < -180 => {
                                combined.push(' ');
                            }
                            Object::Real(kerning) if *kerning < -180.0 => {
                                combined.push(' ');
                            }
                            _ => {}
                        }
                    }
                    if !combined.is_empty() {
                        let w = estimate_text_width(&combined, eff_size);
                        spans.push(StyledSpan {
                            x,
                            y,
                            width_est: w,
                            text: combined,
                            font_family: font_meta
                                .map(|f| f.family.clone())
                                .unwrap_or_else(|| default_font.to_string()),
                            font_size_pt: eff_size,
                            bold: font_meta.map(|f| f.bold).unwrap_or(false),
                            italic: font_meta.map(|f| f.italic).unwrap_or(false),
                            color_hex: rgb_to_optional_hex(state.fill_rgb),
                        });
                        tm.e += w / state.ctm.scale_x().max(0.01);
                    }
                }
            }
            "Do" => {
                if let Some(Object::Name(xname)) = op.operands.first() {
                    if let Some(&xobj_id) = xobjects.get(xname) {
                        if let Ok(Object::Stream(stream)) = doc.get_object(xobj_id) {
                            let subtype = stream
                                .dict
                                .get(b"Subtype")
                                .and_then(|o| o.as_name())
                                .ok();
                            match subtype {
                                Some(b"Image") => {
                                    if let Some(img) = extract_image_xobject(doc, stream, &state.ctm) {
                                        images.push(img);
                                    }
                                }
                                Some(b"Form") => {
                                    if visited_forms.insert(xobj_id) {
                                        let mut form_stream = stream.clone();
                                        let _ = form_stream.decompress();
                                        let mut sub_fonts = fonts.clone();
                                        let mut sub_xobjs = xobjects.clone();
                                        if let Ok(res_obj) = form_stream.dict.get(b"Resources") {
                                            if let Ok((_, Object::Dictionary(res_dict))) =
                                                doc.dereference(res_obj)
                                            {
                                                if let Ok(f_obj) = res_dict.get(b"Font") {
                                                    if let Ok((_, Object::Dictionary(fd))) =
                                                        doc.dereference(f_obj)
                                                    {
                                                        for (fn_name, fv) in fd.iter() {
                                                            if let Ok((_, Object::Dictionary(fdict))) =
                                                                doc.dereference(fv)
                                                            {
                                                                sub_fonts.insert(
                                                                    fn_name.clone(),
                                                                    parse_font_meta(doc, fdict),
                                                                );
                                                            }
                                                        }
                                                    }
                                                }
                                                collect_xobjects_from_resources(
                                                    doc,
                                                    res_dict,
                                                    &mut sub_xobjs,
                                                );
                                            }
                                        }
                                        let mut sub_state = state.clone();
                                        if let Ok(mat_obj) = form_stream.dict.get(b"Matrix") {
                                            if let Ok(arr) = mat_obj.as_array() {
                                                if arr.len() >= 6 {
                                                    let fm = Matrix {
                                                        a: obj_f32(&arr[0]).unwrap_or(1.0),
                                                        b: obj_f32(&arr[1]).unwrap_or(0.0),
                                                        c: obj_f32(&arr[2]).unwrap_or(0.0),
                                                        d: obj_f32(&arr[3]).unwrap_or(1.0),
                                                        e: obj_f32(&arr[4]).unwrap_or(0.0),
                                                        f: obj_f32(&arr[5]).unwrap_or(0.0),
                                                    };
                                                    sub_state.ctm = sub_state.ctm.multiply(&fm);
                                                }
                                            }
                                        }
                                        parse_content_stream(
                                            doc,
                                            &form_stream.content,
                                            &sub_fonts,
                                            &sub_xobjs,
                                            default_font,
                                            &mut sub_state,
                                            spans,
                                            images,
                                            segments,
                                            visited_forms,
                                            depth + 1,
                                        );
                                        visited_forms.remove(&xobj_id);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// 推送 `text span`（所属模块：`pdf_to_docx`）。
fn emit_text_span(
    bytes: &[u8],
    fonts: &HashMap<Vec<u8>, FontMeta>,
    default_font: &str,
    state: &GraphicsState,
    tm: &mut Matrix,
    spans: &mut Vec<StyledSpan>,
) {
    let font_meta = fonts.get(&state.font_name);
    let text = decode_bytes_with_font(bytes, font_meta);
    if text.is_empty() {
        return;
    }
    let eff_matrix = state.ctm.multiply(tm);
    let (x, y) = eff_matrix.transform_point(0.0, 0.0);
    let eff_size = (state.font_size * eff_matrix.scale_y()).clamp(6.0, 72.0);
    let w = estimate_text_width(&text, eff_size);
    spans.push(StyledSpan {
        x,
        y,
        width_est: w,
        text,
        font_family: font_meta
            .map(|f| f.family.clone())
            .unwrap_or_else(|| default_font.to_string()),
        font_size_pt: eff_size,
        bold: font_meta.map(|f| f.bold).unwrap_or(false),
        italic: font_meta.map(|f| f.italic).unwrap_or(false),
        color_hex: rgb_to_optional_hex(state.fill_rgb),
    });
    tm.e += w / state.ctm.scale_x().max(0.01);
}

/// 解码 `bytes with font`（所属模块：`pdf_to_docx`）。
fn decode_bytes_with_font(bytes: &[u8], font_meta: Option<&FontMeta>) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }

    if let Some(meta) = font_meta {
        if !meta.to_unicode.is_empty() {
            let mut out = String::new();
            let step = meta.code_byte_len;
            if step == 2 && bytes.len() >= 2 {
                let mut i = 0;
                while i + 1 < bytes.len() {
                    let code = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as u32;
                    if let Some(s) = meta.to_unicode.get(&code) {
                        out.push_str(s);
                    } else if let Some(s1) = meta.to_unicode.get(&(bytes[i] as u32)) {
                        out.push_str(s1);
                        i += 1;
                        continue;
                    }
                    i += 2;
                }
                if !out.is_empty() {
                    return out;
                }
            } else {
                for &b in bytes {
                    if let Some(s) = meta.to_unicode.get(&(b as u32)) {
                        out.push_str(s);
                    } else if (0x20..=0x7E).contains(&b) {
                        out.push(b as char);
                    }
                }
                if !out.is_empty() {
                    return out;
                }
            }
        }
        if meta.is_utf16 && bytes.len() >= 2 && bytes.len() % 2 == 0 {
            let u16s: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            return String::from_utf16_lossy(&u16s);
        }
    }

    String::from_utf8_lossy(bytes).into_owned()
}

/// 提取 `image xobject`（所属模块：`pdf_to_docx`）。
fn extract_image_xobject(
    doc: &Document,
    stream: &Stream,
    ctm: &Matrix,
) -> Option<ExtractedImage> {
    let px_w = stream.dict.get(b"Width").and_then(|o| o.as_i64()).ok()? as u32;
    let px_h = stream.dict.get(b"Height").and_then(|o| o.as_i64()).ok()? as u32;
    if px_w == 0 || px_h == 0 || px_w > 12000 || px_h > 12000 {
        return None;
    }

    // Transform all 4 corners of the unit image square [0,1]x[0,1] through CTM
    // so Y-flipped coordinate systems (Chrome/Word/Skia) and rotations yield exact page coordinates.
    let corners = [
        ctm.transform_point(0.0, 0.0),
        ctm.transform_point(1.0, 0.0),
        ctm.transform_point(0.0, 1.0),
        ctm.transform_point(1.0, 1.0),
    ];
    let x_min = corners.iter().map(|p| p.0).fold(f32::INFINITY, f32::min);
    let x_max = corners.iter().map(|p| p.0).fold(f32::NEG_INFINITY, f32::max);
    let y_bottom = corners.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
    let y_top = corners.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max);
    let raw_w = (x_max - x_min).abs();
    let raw_h = (y_top - y_bottom).abs();
    // Only fall back to pixel size (at 72 DPI) if CTM is degenerate (< 2pt)
    let draw_w = if raw_w >= 2.0 { raw_w } else { px_w as f32 };
    let draw_h = if raw_h >= 2.0 { raw_h } else { px_h as f32 };
    let x0 = x_min;

    let filter = get_primary_filter(doc, &stream.dict);

    // 1. Direct JPEG (DCTDecode)
    if filter.as_deref() == Some("DCTDecode") {
        if stream.content.len() > 2 && stream.content[0] == 0xFF && stream.content[1] == 0xD8 {
            return Some(ExtractedImage {
                x: x0,
                y_bottom,
                y_top,
                width_pt: draw_w,
                height_pt: draw_h,
                ext: "jpg",
                bytes: stream.content.clone(),
            });
        }
    }

    // 2. Decompress raw pixel data (FlateDecode or uncompressed) and encode to PNG
    let mut s_clone = stream.clone();
    if filter.as_deref() == Some("FlateDecode") {
        if s_clone.decompress().is_err() {
            return None;
        }
    } else if filter.is_some() {
        return None;
    }

    let bpc = stream
        .dict
        .get(b"BitsPerComponent")
        .and_then(|o| o.as_i64())
        .unwrap_or(8);
    if bpc != 8 {
        return None;
    }

    let cs = get_color_space_name(doc, &stream.dict);
    let raw = &s_clone.content;
    let pixel_count = (px_w as usize) * (px_h as usize);

    // Optional SMask alpha channel
    let smask_alpha: Option<Vec<u8>> = stream
        .dict
        .get(b"SMask")
        .and_then(|o| doc.dereference(o))
        .ok()
        .and_then(|(_, o)| o.as_stream().ok())
        .and_then(|sm| {
            let mut sm_c = sm.clone();
            let _ = sm_c.decompress();
            if sm_c.content.len() >= pixel_count {
                Some(sm_c.content[..pixel_count].to_vec())
            } else {
                None
            }
        });

    let mut png_buf = Vec::new();
    let encoder = PngEncoder::new(Cursor::new(&mut png_buf));

    match cs.as_deref() {
        Some("DeviceRGB") if raw.len() >= pixel_count * 3 => {
            if let Some(alpha) = smask_alpha {
                let mut rgba = Vec::with_capacity(pixel_count * 4);
                for i in 0..pixel_count {
                    rgba.push(raw[i * 3]);
                    rgba.push(raw[i * 3 + 1]);
                    rgba.push(raw[i * 3 + 2]);
                    rgba.push(alpha[i]);
                }
                encoder
                    .write_image(&rgba, px_w, px_h, ColorType::Rgba8.into())
                    .ok()?;
            } else {
                encoder
                    .write_image(&raw[..pixel_count * 3], px_w, px_h, ColorType::Rgb8.into())
                    .ok()?;
            }
        }
        Some("DeviceGray") if raw.len() >= pixel_count => {
            encoder
                .write_image(&raw[..pixel_count], px_w, px_h, ColorType::L8.into())
                .ok()?;
        }
        Some("DeviceCMYK") if raw.len() >= pixel_count * 4 => {
            let mut rgb = Vec::with_capacity(pixel_count * 3);
            for i in 0..pixel_count {
                let c = raw[i * 4] as f32 / 255.0;
                let m = raw[i * 4 + 1] as f32 / 255.0;
                let y = raw[i * 4 + 2] as f32 / 255.0;
                let k = raw[i * 4 + 3] as f32 / 255.0;
                rgb.push(((1.0 - c) * (1.0 - k) * 255.0).round() as u8);
                rgb.push(((1.0 - m) * (1.0 - k) * 255.0).round() as u8);
                rgb.push(((1.0 - y) * (1.0 - k) * 255.0).round() as u8);
            }
            encoder
                .write_image(&rgb, px_w, px_h, ColorType::Rgb8.into())
                .ok()?;
        }
        _ => return None,
    }

    Some(ExtractedImage {
        x: x0,
        y_bottom,
        y_top,
        width_pt: draw_w,
        height_pt: draw_h,
        ext: "png",
        bytes: png_buf,
    })
}

/// 获取 `primary filter`（所属模块：`pdf_to_docx`）。
fn get_primary_filter(doc: &Document, dict: &lopdf::Dictionary) -> Option<String> {
    let obj = dict.get(b"Filter").ok()?;
    let (_, resolved) = doc.dereference(obj).ok()?;
    match resolved {
        Object::Name(n) => Some(String::from_utf8_lossy(n).into_owned()),
        Object::Array(arr) => arr
            .first()
            .and_then(|o| o.as_name().ok())
            .map(|n| String::from_utf8_lossy(n).into_owned()),
        _ => None,
    }
}

/// 获取 `color space name`（所属模块：`pdf_to_docx`）。
fn get_color_space_name(doc: &Document, dict: &lopdf::Dictionary) -> Option<String> {
    let obj = dict.get(b"ColorSpace").ok()?;
    let (_, resolved) = doc.dereference(obj).ok()?;
    match resolved {
        Object::Name(n) => Some(String::from_utf8_lossy(n).into_owned()),
        Object::Array(arr) => {
            let first = arr.first()?.as_name().ok()?;
            let name = String::from_utf8_lossy(first);
            if name == "ICCBased" {
                if let Some(icc_obj) = arr.get(1) {
                    if let Ok((_, Object::Stream(icc))) = doc.dereference(icc_obj) {
                        if let Ok(n) = icc.dict.get(b"N").and_then(|o| o.as_i64()) {
                            return match n {
                                1 => Some("DeviceGray".to_string()),
                                3 => Some("DeviceRGB".to_string()),
                                4 => Some("DeviceCMYK".to_string()),
                                _ => None,
                            };
                        }
                    }
                }
            }
            Some(name.into_owned())
        }
        _ => None,
    }
}


/// 执行 `cluster coords` 内部处理逻辑（所属模块：`pdf_to_docx`）。
fn cluster_coords(mut vals: Vec<f32>, tol: f32) -> Vec<f32> {
    if vals.is_empty() {
        return Vec::new();
    }
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut clusters: Vec<(f32, usize)> = Vec::new();
    for v in vals {
        if let Some(last) = clusters.last_mut() {
            if (v - last.0).abs() <= tol {
                let n = last.1 as f32;
                last.0 = (last.0 * n + v) / (n + 1.0);
                last.1 += 1;
                continue;
            }
        }
        clusters.push((v, 1));
    }
    clusters.into_iter().map(|(c, _)| c).collect()
}

/// 检测 `tables from grid`（所属模块：`pdf_to_docx`）。
fn detect_tables_from_grid(
    segments: &[LineSeg],
    spans: Vec<StyledSpan>,
) -> (Vec<DetectedTable>, Vec<StyledSpan>) {
    let mut h_lines: Vec<(f32, f32, f32)> = Vec::new(); // (y, x_min, x_max)
    let mut v_lines: Vec<(f32, f32, f32)> = Vec::new(); // (x, y_min, y_max)

    for seg in segments {
        let dx = (seg.x1 - seg.x0).abs();
        let dy = (seg.y1 - seg.y0).abs();
        if dy <= 2.5 && dx >= 15.0 {
            h_lines.push(((seg.y0 + seg.y1) * 0.5, seg.x0.min(seg.x1), seg.x0.max(seg.x1)));
        } else if dx <= 2.5 && dy >= 8.0 {
            v_lines.push(((seg.x0 + seg.x1) * 0.5, seg.y0.min(seg.y1), seg.y0.max(seg.y1)));
        }
    }

    if h_lines.len() < 3 || v_lines.len() < 3 {
        return (Vec::new(), spans);
    }

    // Group intersecting h/v segments into connected table bounding boxes
    let n = h_lines.len() + v_lines.len();
    let mut parent: Vec<usize> = (0..n).collect();
    /// 执行 `find` 内部处理逻辑（所属模块：`pdf_to_docx`）。
    fn find(p: &mut [usize], mut x: usize) -> usize {
        while p[x] != x {
            p[x] = p[p[x]];
            x = p[x];
        }
        x
    }
    /// 执行 `union` 内部处理逻辑（所属模块：`pdf_to_docx`）。
    fn union(p: &mut [usize], a: usize, b: usize) {
        let ra = find(p, a);
        let rb = find(p, b);
        if ra != rb {
            p[ra] = rb;
        }
    }

    let tol = 4.5_f32;
    for (hi, &(hy, hx0, hx1)) in h_lines.iter().enumerate() {
        for (vi, &(vx, vy0, vy1)) in v_lines.iter().enumerate() {
            if vx >= hx0 - tol && vx <= hx1 + tol && hy >= vy0 - tol && hy <= vy1 + tol {
                union(&mut parent, hi, h_lines.len() + vi);
            }
        }
    }

    let mut groups: HashMap<usize, (Vec<f32>, Vec<f32>)> = HashMap::new();
    for (hi, &(hy, _, _)) in h_lines.iter().enumerate() {
        let root = find(&mut parent, hi);
        groups.entry(root).or_default().1.push(hy);
    }
    for (vi, &(vx, _, _)) in v_lines.iter().enumerate() {
        let root = find(&mut parent, h_lines.len() + vi);
        groups.entry(root).or_default().0.push(vx);
    }

    let mut tables: Vec<DetectedTable> = Vec::new();
    for (_, (xs_raw, ys_raw)) in groups {
        let x_cols = cluster_coords(xs_raw, 4.0);
        let mut y_rows = cluster_coords(ys_raw, 4.0);
        y_rows.reverse(); // descending Y (top to bottom)
        if x_cols.len() >= 3 && y_rows.len() >= 3 {
            let nrows = y_rows.len() - 1;
            let ncols = x_cols.len() - 1;
            if nrows <= 80 && ncols <= 20 {
                tables.push(DetectedTable {
                    x_cols,
                    y_rows,
                    cells: vec![vec![Vec::new(); ncols]; nrows],
                });
            }
        }
    }

    if tables.is_empty() {
        return (Vec::new(), spans);
    }

    let mut remaining = Vec::with_capacity(spans.len());
    for sp in spans {
        let cx = sp.x + sp.width_est * 0.25;
        let cy = sp.y + sp.font_size_pt * 0.3;
        let mut placed = false;
        for tbl in &mut tables {
            let x0 = tbl.x_cols[0] - 3.0;
            let x1 = *tbl.x_cols.last().unwrap() + 3.0;
            let y_top = tbl.y_rows[0] + 3.0;
            let y_bot = *tbl.y_rows.last().unwrap() - 3.0;
            if cx >= x0 && cx <= x1 && cy <= y_top && cy >= y_bot {
                let mut col_idx = tbl.x_cols.len() - 2;
                for c in 0..(tbl.x_cols.len() - 1) {
                    if cx < tbl.x_cols[c + 1] + 2.0 {
                        col_idx = c;
                        break;
                    }
                }
                let mut row_idx = tbl.y_rows.len() - 2;
                for r in 0..(tbl.y_rows.len() - 1) {
                    if cy > tbl.y_rows[r + 1] - 2.0 {
                        row_idx = r;
                        break;
                    }
                }
                tbl.cells[row_idx][col_idx].push(sp.clone());
                placed = true;
                break;
            }
        }
        if !placed {
            remaining.push(sp);
        }
    }

    // Drop empty decorative grids that captured zero text
    tables.retain(|t| t.cells.iter().any(|r| r.iter().any(|c| !c.is_empty())));
    (tables, remaining)
}

/// 渲染 `ooxml table`（所属模块：`pdf_to_docx`）。
fn render_ooxml_table(tbl: &DetectedTable, max_width_pt: f32) -> String {
    let raw_total_w = (*tbl.x_cols.last().unwrap() - tbl.x_cols[0]).max(40.0);
    let scale = if raw_total_w > max_width_pt {
        max_width_pt / raw_total_w
    } else {
        1.0
    };
    let col_twips: Vec<u32> = tbl
        .x_cols
        .windows(2)
        .map(|w| (((w[1] - w[0]).max(18.0) * scale * 20.0).round() as u32).max(360))
        .collect();
    let total_twips: u32 = col_twips.iter().sum();

    let mut grid_xml = String::new();
    for &cw in &col_twips {
        grid_xml.push_str(&format!(r#"<w:gridCol w:w="{cw}"/>"#));
    }

    let mut rows_xml = String::new();
    for row in &tbl.cells {
        let mut cells_xml = String::new();
        for (ci, cell_spans) in row.iter().enumerate() {
            let cw = col_twips.get(ci).copied().unwrap_or(1440);
            let cell_lines = group_spans_into_lines(cell_spans.clone());
            let mut cell_body = String::new();
            for el in cell_lines {
                if let PageElement::Line { spans, .. } = el {
                    cell_body.push_str(&render_styled_paragraph(&spans, None, "left", 0, 0, ""));
                }
            }
            if cell_body.is_empty() {
                cell_body.push_str("<w:p/>");
            }
            cells_xml.push_str(&format!(
                r#"<w:tc><w:tcPr><w:tcW w:w="{cw}" w:type="dxa"/><w:tcMar><w:top w:w="60" w:type="dxa"/><w:left w:w="100" w:type="dxa"/><w:bottom w:w="60" w:type="dxa"/><w:right w:w="100" w:type="dxa"/></w:tcMar></w:tcPr>{cell_body}</w:tc>"#
            ));
        }
        rows_xml.push_str(&format!("<w:tr>{cells_xml}</w:tr>"));
    }

    format!(
        r#"<w:tbl><w:tblPr><w:tblW w:w="{total_twips}" w:type="dxa"/><w:tblBorders><w:top w:val="single" w:sz="4" w:space="0" w:color="BFBFBF"/><w:left w:val="single" w:sz="4" w:space="0" w:color="BFBFBF"/><w:bottom w:val="single" w:sz="4" w:space="0" w:color="BFBFBF"/><w:right w:val="single" w:sz="4" w:space="0" w:color="BFBFBF"/><w:insideH w:val="single" w:sz="4" w:space="0" w:color="BFBFBF"/><w:insideV w:val="single" w:sz="4" w:space="0" w:color="BFBFBF"/></w:tblBorders></w:tblPr><w:tblGrid>{grid_xml}</w:tblGrid>{rows_xml}</w:tbl>"#
    )
}

/// 执行 `group spans into lines` 内部处理逻辑（所属模块：`pdf_to_docx`）。
fn group_spans_into_lines(mut spans: Vec<StyledSpan>) -> Vec<PageElement> {
    spans.retain(|s| !s.text.is_empty());
    if spans.is_empty() {
        return Vec::new();
    }

    // Sort top-to-bottom (y desc), then left-to-right (x asc)
    spans.sort_by(|a, b| {
        b.y.partial_cmp(&a.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });

    let mut lines: Vec<Vec<StyledSpan>> = Vec::new();
    for span in spans {
        let tol = (span.font_size_pt * 0.38).max(2.5);
        if let Some(last_line) = lines.last_mut() {
            if let Some(first) = last_line.first() {
                if (first.y - span.y).abs() <= tol {
                    last_line.push(span);
                    continue;
                }
            }
        }
        lines.push(vec![span]);
    }

    let mut out = Vec::with_capacity(lines.len());
    for mut line in lines {
        line.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
        let combined_non_empty = line.iter().any(|s| !s.text.trim().is_empty());
        if !combined_non_empty {
            continue;
        }
        let y = line[0].y;
        let x_min = line.first().map(|s| s.x).unwrap_or(0.0);
        let x_max = line
            .iter()
            .map(|s| s.x + s.width_est)
            .fold(x_min, f32::max);
        let max_font_pt = line
            .iter()
            .map(|s| s.font_size_pt)
            .fold(10.0_f32, f32::max);

        // Merge adjacent spans with identical styles and insert space if there is a visible horizontal gap
        let mut merged: Vec<StyledSpan> = Vec::new();
        for sp in line {
            if let Some(prev) = merged.last_mut() {
                let gap = sp.x - (prev.x + prev.width_est);
                let needs_space = gap > prev.font_size_pt * 0.28
                    && !prev.text.ends_with(' ')
                    && !sp.text.starts_with(' ');
                let same_style = prev.font_family == sp.font_family
                    && (prev.font_size_pt - sp.font_size_pt).abs() < 0.6
                    && prev.bold == sp.bold
                    && prev.italic == sp.italic
                    && prev.color_hex == sp.color_hex;
                if same_style {
                    if needs_space {
                        prev.text.push(' ');
                    }
                    prev.text.push_str(&sp.text);
                    prev.width_est = (sp.x + sp.width_est - prev.x).max(prev.width_est);
                    continue;
                } else if needs_space {
                    prev.text.push(' ');
                }
            }
            merged.push(sp);
        }

        out.push(PageElement::Line {
            y,
            x_min,
            x_max,
            max_font_pt,
            spans: merged,
        });
    }
    out
}

/// 执行 `infer alignment` 内部处理逻辑（所属模块：`pdf_to_docx`）。
fn infer_alignment(x_min: f32, x_max: f32, page_width: f32) -> &'static str {
    if page_width <= 100.0 {
        return "left";
    }
    let left_margin = x_min.max(0.0);
    let right_margin = (page_width - x_max).max(0.0);
    let line_width = (x_max - x_min).max(1.0);
    if line_width < page_width * 0.72 {
        if (left_margin - right_margin).abs() < 28.0 && left_margin > 95.0 {
            return "center";
        }
        if left_margin > page_width * 0.45 && right_margin < 110.0 {
            return "right";
        }
    }
    "left"
}

/// 估算 `text width`（所属模块：`pdf_to_docx`）。
fn estimate_text_width(text: &str, font_size_pt: f32) -> f32 {
    text.chars()
        .map(|c| {
            if c.is_ascii() {
                font_size_pt * 0.52
            } else {
                font_size_pt * 1.0
            }
        })
        .sum()
}

/// 计算 `median`（所属模块：`pdf_to_docx`）。
fn compute_median(vals: &mut [f32]) -> Option<f32> {
    if vals.is_empty() {
        return None;
    }
    vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some(vals[vals.len() / 2])
}

/// 执行 `rgb to optional hex` 内部处理逻辑（所属模块：`pdf_to_docx`）。
fn rgb_to_optional_hex((r, g, b): (u8, u8, u8)) -> Option<String> {
    if r == 0 && g == 0 && b == 0 {
        None
    } else {
        Some(format!("{r:02X}{g:02X}{b:02X}"))
    }
}

/// 执行 `obj f32` 内部处理逻辑（所属模块：`pdf_to_docx`）。
fn obj_f32(obj: &Object) -> Option<f32> {
    match obj {
        Object::Real(v) => Some(*v),
        Object::Integer(v) => Some(*v as f32),
        _ => None,
    }
}

/// 清洗并规范化 `xml 1 0`（所属模块：`pdf_to_docx`）。
fn sanitize_xml_1_0(text: &str) -> String {
    text.chars()
        .filter(|&c| {
            matches!(
                c,
                '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}'
            )
        })
        .collect()
}

/// 渲染 `styled paragraph`（所属模块：`pdf_to_docx`）。
fn render_styled_paragraph(
    spans: &[StyledSpan],
    style: Option<&str>,
    align: &str,
    space_before_twips: u32,
    indent_left_twips: u32,
    anchor_prefix: &str,
) -> String {
    let mut p_pr = String::new();
    if let Some(s) = style {
        p_pr.push_str(&format!(r#"<w:pStyle w:val="{}"/>"#, escape(s)));
    }
    if align == "center" || align == "right" {
        p_pr.push_str(&format!(r#"<w:jc w:val="{align}"/>"#));
    } else if indent_left_twips > 0 {
        p_pr.push_str(&format!(r#"<w:ind w:left="{indent_left_twips}"/>"#));
    }
    if space_before_twips > 20 {
        p_pr.push_str(&format!(
            r#"<w:spacing w:before="{space_before_twips}" w:after="60"/>"#
        ));
    } else {
        p_pr.push_str(r#"<w:spacing w:after="60"/>"#);
    }

    let mut runs = String::new();
    for sp in spans {
        let clean = sanitize_xml_1_0(&sp.text);
        if clean.is_empty() {
            continue;
        }
        let escaped_text = escape(&clean);
        let escaped_font = escape(&sp.font_family);
        let half_pts = (sp.font_size_pt * 2.0).round().clamp(12.0, 144.0) as u32;

        let mut r_pr = format!(
            r#"<w:rFonts w:ascii="{escaped_font}" w:hAnsi="{escaped_font}" w:eastAsia="{escaped_font}"/><w:sz w:val="{half_pts}"/><w:szCs w:val="{half_pts}"/>"#
        );
        if sp.bold {
            r_pr.push_str("<w:b/><w:bCs/>");
        }
        if sp.italic {
            r_pr.push_str("<w:i/><w:iCs/>");
        }
        if let Some(hex) = &sp.color_hex {
            r_pr.push_str(&format!(r#"<w:color w:val="{hex}"/>"#));
        }

        runs.push_str(&format!(
            r#"<w:r><w:rPr>{r_pr}</w:rPr><w:t xml:space="preserve">{escaped_text}</w:t></w:r>"#
        ));
    }

    format!(r#"<w:p><w:pPr>{p_pr}</w:pPr>{anchor_prefix}{runs}</w:p>"#)
}

/// 渲染 `simple paragraph`（所属模块：`pdf_to_docx`）。
fn render_simple_paragraph(
    text: &str,
    style: Option<&str>,
    font_name: &str,
    size_half_pts: u32,
) -> String {
    let clean_text = sanitize_xml_1_0(text);
    let escaped_text = escape(&clean_text);
    let escaped_font = escape(font_name);
    let p_pr = match style {
        Some(s) => format!(r#"<w:pPr><w:pStyle w:val="{}"/></w:pPr>"#, escape(s)),
        None => String::new(),
    };
    format!(
        r#"<w:p>{p_pr}<w:r><w:rPr><w:rFonts w:ascii="{escaped_font}" w:hAnsi="{escaped_font}" w:eastAsia="{escaped_font}"/><w:sz w:val="{size_half_pts}"/><w:szCs w:val="{size_half_pts}"/></w:rPr><w:t xml:space="preserve">{escaped_text}</w:t></w:r></w:p>"#
    )
}

/// 执行 `styles xml` 内部处理逻辑（所属模块：`pdf_to_docx`）。
fn styles_xml(font_name: &str, size_half_pts: u32) -> String {
    let font = escape(font_name);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:name w:val="Normal"/>
    <w:rPr>
      <w:rFonts w:ascii="{font}" w:hAnsi="{font}" w:eastAsia="{font}"/>
      <w:sz w:val="{size_half_pts}"/>
      <w:szCs w:val="{size_half_pts}"/>
    </w:rPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="Heading1">
    <w:name w:val="heading 1"/>
    <w:basedOn w:val="Normal"/>
    <w:rPr>
      <w:b/>
      <w:sz w:val="32"/>
      <w:szCs w:val="32"/>
    </w:rPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="Heading2">
    <w:name w:val="heading 2"/>
    <w:basedOn w:val="Normal"/>
    <w:rPr>
      <w:b/>
      <w:sz w:val="26"/>
      <w:szCs w:val="26"/>
    </w:rPr>
  </w:style>
</w:styles>"#
    )
}

const ROOT_RELS_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

#[cfg(test)]
mod tests {
    use std::io::Read;
    use lopdf::{dictionary, Document, Object, Stream};
    use zip::ZipArchive;

    use super::*;
    use crate::engine::{detect_available_engines, word_to_pdf, ConvertEngine, WordToPdfOptions};
    use crate::pdf_text::create_sample_pdf;

    #[test]
    fn test_pdf_to_docx_generates_valid_ooxml_package() {
        let dir = tempfile::tempdir().unwrap();
        let pdf_path = dir.path().join("source.pdf");
        let docx_path = dir.path().join("converted.docx");

        create_sample_pdf(
            &pdf_path,
            &[
                vec!["Hello & Welcome <World>", "Second line on page 1"],
                vec!["Page 2 content"],
            ],
        );

        let opts = PdfToDocxOptions {
            title: Some("Sample Report".to_string()),
            ..Default::default()
        };
        let res = pdf_to_docx(&pdf_path, &docx_path, &opts).unwrap();
        assert_eq!(res.page_count, 2);
        assert!(res.paragraph_count >= 4);
        assert!(res.file_size_bytes > 0);

        let file = File::open(&docx_path).unwrap();
        let mut archive = ZipArchive::new(file).unwrap();
        for required in [
            "[Content_Types].xml",
            "_rels/.rels",
            "word/_rels/document.xml.rels",
            "word/styles.xml",
            "word/document.xml",
        ] {
            assert!(
                archive.by_name(required).is_ok(),
                "missing required OOXML part: {required}"
            );
        }

        let mut doc_xml = String::new();
        archive
            .by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut doc_xml)
            .unwrap();
        assert!(doc_xml.contains("Sample Report"));
        assert!(doc_xml.contains("Hello &amp; Welcome &lt;World&gt;"));
        assert!(doc_xml.contains("Page 2 content"));
        assert!(doc_xml.contains(r#"w:br w:type="page""#));

        let has_lo = detect_available_engines()
            .iter()
            .any(|e| e.engine == ConvertEngine::LibreOffice && e.available);
        if has_lo {
            let out_dir = dir.path().join("pdf_out");
            let pdf_res = word_to_pdf(&docx_path, &out_dir, &WordToPdfOptions::default()).unwrap();
            assert_eq!(pdf_res.engine_used, ConvertEngine::LibreOffice);
            assert!(pdf_res.file_size_bytes > 100);
            let loaded = lopdf::Document::load(&pdf_res.output_path).unwrap();
            assert!(loaded.get_pages().len() >= 2);
        }
    }

    #[test]
    fn test_pdf_to_docx_preserves_images_styles_and_colors() {
        let dir = tempfile::tempdir().unwrap();
        let pdf_path = dir.path().join("styled_with_img.pdf");
        let docx_path = dir.path().join("styled_with_img.docx");

        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_bold = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica-Bold",
        });
        let font_reg = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        // 4x4 RGB uncompressed image
        let mut rgb = Vec::with_capacity(4 * 4 * 3);
        for _ in 0..16 {
            rgb.extend_from_slice(&[37, 99, 235]);
        }
        let img_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 4,
                "Height" => 4,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            rgb,
        ));

        let content = b"BT /F1 20 Tf 0.145 0.388 0.921 rg 1 0 0 1 180 760 Tm (Styled Title) Tj ET\n\
                        q 160 0 0 100 72 600 cm /Im1 Do Q\n\
                        BT /F2 11 Tf 0 0 0 rg 1 0 0 1 72 560 Tm (Body paragraph below image) Tj ET"
            .to_vec();
        let cid = doc.add_object(Stream::new(dictionary! {}, content));
        let pid = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => font_bold, "F2" => font_reg },
                "XObject" => dictionary! { "Im1" => img_id },
            },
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
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        doc.save(&pdf_path).unwrap();

        let res = pdf_to_docx(&pdf_path, &docx_path, &PdfToDocxOptions::default()).unwrap();
        assert_eq!(res.images_extracted, 1);

        let file = File::open(&docx_path).unwrap();
        let mut archive = ZipArchive::new(file).unwrap();
        assert!(archive.by_name("word/media/image1.png").is_ok());

        let mut doc_xml = String::new();
        archive
            .by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut doc_xml)
            .unwrap();
        assert!(doc_xml.contains("<w:b/>"), "missing bold style");
        assert!(doc_xml.contains("w:val=\"40\""), "missing 20pt (40 half-pt) size");
        assert!(doc_xml.contains("w:color w:val=\"2563EB\""), "missing RGB color");
        assert!(doc_xml.contains("<w:drawing>"), "missing embedded image drawing");
        // Verify reading order: Styled Title -> image drawing -> Body paragraph
        let pos_title = doc_xml.find("Styled Title").unwrap();
        let pos_img = doc_xml.find("<w:drawing>").unwrap();
        let pos_body = doc_xml.find("Body paragraph below image").unwrap();
        assert!(pos_title < pos_img && pos_img < pos_body, "elements out of reading order");
    }

    #[test]
    fn test_pdf_to_docx_anchors_side_by_side_image_at_exact_coordinates() {
        let dir = tempfile::tempdir().unwrap();
        let pdf_path = dir.path().join("side_by_side.pdf");
        let docx_path = dir.path().join("side_by_side.docx");

        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        // 400x400 high-DPI image drawn at 80pt x 80pt on the right side (x=440, y=700..780)
        // overlapping vertically with text on the left (x=72, y=740)
        let rgb = vec![37u8, 99, 235].repeat(400 * 400);
        let img_id = doc.add_object(Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 400,
                "Height" => 400,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
            },
            rgb,
        ));

        let content = b"BT /F1 12 Tf 1 0 0 1 72 740 Tm (Left column resume text) Tj ET
                        q 80 0 0 80 440 700 cm /Im1 Do Q"
            .to_vec();
        let cid = doc.add_object(Stream::new(dictionary! {}, content));
        let pid = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => font },
                "XObject" => dictionary! { "Im1" => img_id },
            },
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
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        doc.save(&pdf_path).unwrap();

        let res = pdf_to_docx(&pdf_path, &docx_path, &PdfToDocxOptions::default()).unwrap();
        assert_eq!(res.images_extracted, 1);

        let file = File::open(&docx_path).unwrap();
        let mut archive = ZipArchive::new(file).unwrap();
        let mut doc_xml = String::new();
        archive.by_name("word/document.xml").unwrap().read_to_string(&mut doc_xml).unwrap();
        // Side-by-side image MUST use <wp:anchor> with exact 80pt = 1016000 EMU extent (not inflated 200pt!)
        assert!(doc_xml.contains("<wp:anchor"), "side-by-side image should use <wp:anchor>");
        assert!(doc_xml.contains(r#"cx="1016000" cy="1016000""#), "image extent should be exact 80pt (1016000 EMU)");
        assert!(doc_xml.contains("<wp:wrapSquare"), "side-by-side image should wrap text cleanly");
    }
}
