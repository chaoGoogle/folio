use std::path::Path;

use lopdf::content::Content;
use lopdf::{Document, Object, ObjectId};

use crate::error::{PdfError, Result};
use crate::utils::{
    add_cjk_song_font, add_helvetica_font, add_opacity_gstate, append_content_stream,
    encode_pdf_utf16be_hex, escape_pdf_string,
    get_page_size, register_page_resource, zlib_compress,
};

/// Extract text from a PDF document.
/// Pass `pages = None` to extract from all pages, or `Some(&[1, 3])` for specific 1-based pages.
/// 提取 `text`（所属模块：`text_watermark`）。
pub fn extract_text<P: AsRef<Path>>(input: P, pages: Option<&[u32]>) -> Result<String> {
    let doc = Document::load(input)?;
    let max_pages = doc.get_pages().len() as u32;
    if max_pages == 0 {
        return Err(PdfError::Structure("source PDF has zero pages".into()));
    }

    let target_pages: Vec<u32> = match pages {
        None => (1..=max_pages).collect(),
        Some(list) => {
            if list.is_empty() {
                return Err(PdfError::EmptyInput("requested page list is empty"));
            }
            for &p in list {
                if p == 0 || p > max_pages {
                    return Err(PdfError::InvalidPageNumber { page: p, max_pages });
                }
            }
            list.to_vec()
        }
    };

    let text = doc.extract_text(&target_pages)?;
    Ok(text)
}

/// Options for applying a diagonal/centered text watermark across all PDF pages.
#[derive(Debug, Clone)]
pub struct WatermarkOptions {
    pub text: String,
    pub font_size: f32,
    /// Opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Counter-clockwise rotation angle in degrees (e.g. `45.0`).
    pub angle_deg: f32,
    /// RGB color components each in `[0.0, 1.0]`.
    pub color_rgb: (f32, f32, f32),
}

impl WatermarkOptions {
    /// 构造并初始化 `text_watermark` 模块实例。
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            font_size: 42.0,
            opacity: 0.25,
            angle_deg: 45.0,
            color_rgb: (0.5, 0.5, 0.5),
        }
    }
}

/// Overlay a semi-transparent text watermark on every page of a PDF.
/// The watermark is wrapped in `/Artifact << /Subtype /Watermark >> BDC ... EMC`
/// marked content so it conforms to PDF/UA standards and can be cleanly stripped later.
/// Returns the number of watermarked pages.
/// 添加 `text watermark`（所属模块：`text_watermark`）。
pub fn add_text_watermark<P: AsRef<Path>, Q: AsRef<Path>>(
    input: P,
    output: Q,
    options: &WatermarkOptions,
) -> Result<usize> {
    if options.text.trim().is_empty() {
        return Err(PdfError::InvalidParameter(
            "watermark text cannot be empty".into(),
        ));
    }
    if options.font_size <= 0.0 {
        return Err(PdfError::InvalidParameter(
            "watermark font_size must be > 0".into(),
        ));
    }
    if !(0.0..=1.0).contains(&options.opacity) {
        return Err(PdfError::InvalidParameter(
            "watermark opacity must be within 0.0..=1.0".into(),
        ));
    }

    let mut doc = Document::load(input)?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    if pages.is_empty() {
        return Err(PdfError::Structure("source PDF has zero pages".into()));
    }

    let is_ascii = options.text.is_ascii();
    let font_id = if is_ascii {
        add_helvetica_font(&mut doc)
    } else {
        add_cjk_song_font(&mut doc)
    };
    let gstate_id = add_opacity_gstate(&mut doc, options.opacity);
    let text_operand = if is_ascii {
        format!("({})", escape_pdf_string(&options.text))
    } else {
        encode_pdf_utf16be_hex(&options.text)
    };

    let rad = options.angle_deg.to_radians();
    let cos_a = rad.cos();
    let sin_a = rad.sin();
    let (r, g, b) = options.color_rgb;
    let approx_w: f32 = options
        .text
        .chars()
        .map(|c| if c.is_ascii() { 0.52 } else { 1.0 })
        .sum::<f32>()
        * options.font_size;
    let approx_half_w = approx_w / 2.0;

    let wm_font_name = format!("F_WM_{}", font_id.0);
    let wm_gs_name = format!("GS_WM_{}", gstate_id.0);

    for &page_id in &pages {
        let (pw, ph) = get_page_size(&doc, page_id);
        let cx = pw / 2.0 - approx_half_w * cos_a;
        let cy = ph / 2.0 - approx_half_w * sin_a;

        register_page_resource(&mut doc, page_id, b"Font", wm_font_name.as_bytes(), font_id)?;
        register_page_resource(&mut doc, page_id, b"ExtGState", wm_gs_name.as_bytes(), gstate_id)?;

        let ops = format!(
            "/Artifact << /Subtype /Watermark >> BDC\n\
             q\n\
             /{gs} gs\n\
             {r:.3} {g:.3} {b:.3} rg\n\
             BT\n\
             /{fnt} {fs:.2} Tf\n\
             {cos:.5} {sin:.5} {nsin:.5} {cos:.5} {cx:.2} {cy:.2} Tm\n\
             {text} Tj\n\
             ET\n\
             Q\n\
             EMC\n",
            gs = wm_gs_name,
            fnt = wm_font_name,
            r = r,
            g = g,
            b = b,
            fs = options.font_size,
            cos = cos_a,
            sin = sin_a,
            nsin = -sin_a,
            cx = cx,
            cy = cy,
            text = text_operand,
        );

        append_content_stream(&mut doc, page_id, ops.into_bytes())?;
    }

    doc.save(output)?;
    Ok(pages.len())
}

/// Remove simple watermark/stamp annotations (`/Subtype /Watermark`, `/Subtype /Stamp`,
/// or annotations whose `/NM`, `/Subj`, or `/Contents` mentions `"watermark"`)
/// as well as `/Artifact << /Subtype /Watermark >> BDC ... EMC` marked-content blocks.
/// Returns the total number of removed annotation/watermark items.
/// 移除 `watermark annotations`（所属模块：`text_watermark`）。
pub fn remove_watermark_annotations<P: AsRef<Path>, Q: AsRef<Path>>(
    input: P,
    output: Q,
) -> Result<usize> {
    let mut doc = Document::load(input)?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    if pages.is_empty() {
        return Err(PdfError::Structure("source PDF has zero pages".into()));
    }

    let mut removed_count = 0usize;

    for &page_id in &pages {
        // 1. Clean watermark / stamp annotations from /Annots.
        removed_count += strip_watermark_annots_on_page(&mut doc, page_id)?;

        // 2. Clean /Artifact << /Subtype /Watermark >> BDC ... EMC blocks from /Contents.
        removed_count += strip_watermark_marked_content(&mut doc, page_id)?;
    }

    if removed_count > 0 {
        doc.prune_objects();
        doc.renumber_objects();
    }

    doc.save(output)?;
    Ok(removed_count)
}

/// 判断是否 `watermark annotation`（所属模块：`text_watermark`）。
fn is_watermark_annotation(doc: &Document, obj: &Object) -> bool {
    let dict = match obj {
        Object::Dictionary(d) => d,
        Object::Reference(id) => match doc.get_dictionary(*id) {
            Ok(d) => d,
            Err(_) => return false,
        },
        _ => return false,
    };

    if let Ok(subtype) = dict.get(b"Subtype").and_then(|s| s.as_name()) {
        if subtype == b"Watermark" || subtype == b"Stamp" {
            return true;
        }
    }

    for key in [b"NM".as_slice(), b"Subj", b"Contents"] {
        if let Ok(Object::String(bytes, _)) = dict.get(key) {
            let text = String::from_utf8_lossy(bytes).to_ascii_lowercase();
            if text.contains("watermark") {
                return true;
            }
        }
    }

    false
}

/// 去除 `watermark annots on page`（所属模块：`text_watermark`）。
fn strip_watermark_annots_on_page(doc: &mut Document, page_id: ObjectId) -> Result<usize> {
    let annots_entry = {
        let page_dict = doc.get_dictionary(page_id)?;
        page_dict.get(b"Annots").ok().cloned()
    };

    let Some(entry) = annots_entry else {
        return Ok(0);
    };

    match entry {
        Object::Array(arr) => {
            let orig_len = arr.len();
            let kept: Vec<Object> = arr
                .into_iter()
                .filter(|item| !is_watermark_annotation(doc, item))
                .collect();
            let removed = orig_len - kept.len();
            if removed > 0 {
                let page_dict = doc.get_object_mut(page_id)?.as_dict_mut()?;
                if kept.is_empty() {
                    page_dict.remove(b"Annots");
                } else {
                    page_dict.set("Annots", Object::Array(kept));
                }
            }
            Ok(removed)
        }
        Object::Reference(arr_id) => {
            let arr = match doc.get_object(arr_id) {
                Ok(Object::Array(a)) => a.clone(),
                _ => return Ok(0),
            };
            let orig_len = arr.len();
            let kept: Vec<Object> = arr
                .into_iter()
                .filter(|item| !is_watermark_annotation(doc, item))
                .collect();
            let removed = orig_len - kept.len();
            if removed > 0 {
                if kept.is_empty() {
                    let page_dict = doc.get_object_mut(page_id)?.as_dict_mut()?;
                    page_dict.remove(b"Annots");
                } else {
                    let target = doc.get_object_mut(arr_id)?.as_array_mut()?;
                    *target = kept;
                }
            }
            Ok(removed)
        }
        _ => Ok(0),
    }
}

/// 去除 `watermark marked content`（所属模块：`text_watermark`）。
fn strip_watermark_marked_content(doc: &mut Document, page_id: ObjectId) -> Result<usize> {
    let stream_ids = collect_page_content_stream_ids(doc, page_id);
    let mut removed_blocks = 0usize;

    for sid in stream_ids {
        let raw_bytes = match doc.get_object(sid).and_then(|o| o.as_stream()) {
            Ok(stream) => stream
                .decompressed_content()
                .unwrap_or_else(|_| stream.content.clone()),
            Err(_) => continue,
        };

        let Ok(content) = Content::decode(&raw_bytes) else {
            continue;
        };

        let mut new_ops = Vec::with_capacity(content.operations.len());
        let mut skipping_depth: usize = 0;
        let mut modified = false;

        for op in content.operations {
            if skipping_depth > 0 {
                match op.operator.as_str() {
                    "BDC" | "BMC" => skipping_depth += 1,
                    "EMC" => skipping_depth -= 1,
                    _ => {}
                }
                continue;
            }

            if op.operator == "BDC" && is_watermark_bdc(&op.operands) {
                skipping_depth = 1;
                removed_blocks += 1;
                modified = true;
                continue;
            }

            new_ops.push(op);
        }

        if modified {
            let encoded = Content {
                operations: new_ops,
            }
            .encode()?;
            let compressed = zlib_compress(&encoded)?;
            if let Ok(stream) = doc.get_object_mut(sid).and_then(|o| o.as_stream_mut()) {
                stream.dict.set("Filter", "FlateDecode");
                stream.dict.remove(b"DecodeParms");
                stream.set_content(compressed);
            }
        }
    }

    Ok(removed_blocks)
}

/// 判断是否 `watermark bdc`（所属模块：`text_watermark`）。
fn is_watermark_bdc(operands: &[Object]) -> bool {
    if operands.len() < 2 {
        return false;
    }
    let is_artifact = matches!(&operands[0], Object::Name(n) if n == b"Artifact");
    if !is_artifact {
        return false;
    }
    if let Object::Dictionary(dict) = &operands[1] {
        if let Ok(subtype) = dict.get(b"Subtype").and_then(|s| s.as_name()) {
            return subtype == b"Watermark";
        }
    }
    false
}

/// 收集 `page content stream ids`（所属模块：`text_watermark`）。
fn collect_page_content_stream_ids(doc: &Document, page_id: ObjectId) -> Vec<ObjectId> {
    let mut ids = Vec::new();
    let Ok(page_dict) = doc.get_dictionary(page_id) else {
        return ids;
    };
    match page_dict.get(b"Contents") {
        Ok(Object::Reference(r)) => match doc.get_object(*r) {
            Ok(Object::Array(arr)) => {
                for item in arr {
                    if let Ok(id) = item.as_reference() {
                        ids.push(id);
                    }
                }
            }
            _ => ids.push(*r),
        },
        Ok(Object::Array(arr)) => {
            for item in arr {
                if let Ok(id) = item.as_reference() {
                    ids.push(id);
                }
            }
        }
        _ => {}
    }
    ids
}

/// Placement position for page numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageNumberPosition {
    BottomLeft,
    BottomCenter,
    BottomRight,
    TopLeft,
    TopCenter,
    TopRight,
}

/// Configuration options for `add_page_numbers`.
#[derive(Debug, Clone)]
pub struct PageNumberOptions {
    pub position: PageNumberPosition,
    pub font_size: f32,
    pub margin_pt: f32,
    /// Template supporting `{page}` and `{total}` placeholders (e.g. `"{page} / {total}"`).
    pub format: String,
    /// Starting number for the first page (default `1`).
    pub start_number: u32,
}

impl Default for PageNumberOptions {
    /// 返回 `text_watermark` 结构的默认配置实例。
    fn default() -> Self {
        Self {
            position: PageNumberPosition::BottomCenter,
            font_size: 10.0,
            margin_pt: 24.0,
            format: "{page} / {total}".to_string(),
            start_number: 1,
        }
    }
}

/// Stamp sequential page numbers onto every page of a PDF.
/// Returns the number of numbered pages.
/// 添加 `page numbers`（所属模块：`text_watermark`）。
pub fn add_page_numbers<P: AsRef<Path>, Q: AsRef<Path>>(
    input: P,
    output: Q,
    options: &PageNumberOptions,
) -> Result<usize> {
    if options.font_size <= 0.0 {
        return Err(PdfError::InvalidParameter(
            "page number font_size must be > 0".into(),
        ));
    }
    if options.margin_pt < 0.0 {
        return Err(PdfError::InvalidParameter(
            "page number margin_pt must be >= 0".into(),
        ));
    }

    let mut doc = Document::load(input)?;
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    if pages.is_empty() {
        return Err(PdfError::Structure("source PDF has zero pages".into()));
    }

    // 起始页码过大时加法会溢出（debug panic / release 回绕成错误页码）。
    if options.start_number > u32::MAX - pages.len() as u32 {
        return Err(PdfError::InvalidParameter(
            "page number start_number too large for page count".into(),
        ));
    }

    let total = pages.len();
    let is_ascii = options.format.is_ascii();
    let font_id = if is_ascii {
        add_helvetica_font(&mut doc)
    } else {
        add_cjk_song_font(&mut doc)
    };
    let pn_font_name = format!("F_PN_{}", font_id.0);

    for (idx, &page_id) in pages.iter().enumerate() {
        let (pw, ph) = get_page_size(&doc, page_id);
        let page_num = options.start_number + idx as u32;
        let label = options
            .format
            .replace("{page}", &page_num.to_string())
            .replace("{total}", &total.to_string());
        let text_operand = if is_ascii {
            format!("({})", escape_pdf_string(&label))
        } else {
            encode_pdf_utf16be_hex(&label)
        };
        let approx_w: f32 = label
            .chars()
            .map(|c| if c.is_ascii() { 0.52 } else { 1.0 })
            .sum::<f32>()
            * options.font_size;

        let (x, y) = match options.position {
            PageNumberPosition::BottomLeft => (options.margin_pt, options.margin_pt),
            PageNumberPosition::BottomCenter => ((pw - approx_w) / 2.0, options.margin_pt),
            PageNumberPosition::BottomRight => {
                (pw - options.margin_pt - approx_w, options.margin_pt)
            }
            PageNumberPosition::TopLeft => {
                (options.margin_pt, ph - options.margin_pt - options.font_size)
            }
            PageNumberPosition::TopCenter => {
                ((pw - approx_w) / 2.0, ph - options.margin_pt - options.font_size)
            }
            PageNumberPosition::TopRight => (
                pw - options.margin_pt - approx_w,
                ph - options.margin_pt - options.font_size,
            ),
        };

        register_page_resource(&mut doc, page_id, b"Font", pn_font_name.as_bytes(), font_id)?;

        let ops = format!(
            "q\n\
             0.2 0.2 0.2 rg\n\
             BT\n\
             /{fnt} {fs:.2} Tf\n\
             1 0 0 1 {x:.2} {y:.2} Tm\n\
             {text} Tj\n\
             ET\n\
             Q\n",
            fnt = pn_font_name,
            fs = options.font_size,
            x = x.max(0.0),
            y = y.max(0.0),
            text = text_operand,
        );

        append_content_stream(&mut doc, page_id, ops.into_bytes())?;
    }

    doc.save(output)?;
    Ok(total)
}
