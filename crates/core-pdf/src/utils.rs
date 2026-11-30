use std::io::Write;

use flate2::{write::ZlibEncoder, Compression};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};

use crate::error::{PdfError, Result};

/// Standard A4 width in PDF points (210 mm at 72 DPI).
pub const A4_WIDTH_PT: f32 = 595.28;
/// Standard A4 height in PDF points (297 mm at 72 DPI).
pub const A4_HEIGHT_PT: f32 = 841.89;

/// Compress bytes using pure-Rust zlib (`FlateDecode`).
/// 执行 `zlib compress` 内部处理逻辑（所属模块：`utils`）。
pub(crate) fn zlib_compress(data: &[u8]) -> Result<Vec<u8>> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(data)?;
    Ok(encoder.finish()?)
}

/// Escape text for a PDF literal string `(...)`.
/// 转义处理 `pdf string`（所属模块：`utils`）。
pub(crate) fn escape_pdf_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            c if c.is_ascii() => out.push(c),
            // Fallback for non-ASCII characters when using standard Type1 Helvetica:
            // keep printable ASCII or replace with '?' to keep the PDF stream valid.
            _ => out.push('?'),
        }
    }
    out
}

/// Resolve a page's MediaBox `(width, height)` in points, walking up `/Parent` if inherited.
/// 获取 `page size`（所属模块：`utils`）。
pub(crate) fn get_page_size(doc: &Document, page_id: ObjectId) -> (f32, f32) {
    let mut current = Some(page_id);
    let mut depth = 0;

    while let Some(obj_id) = current {
        if depth > 16 {
            break;
        }
        depth += 1;

        if let Ok(dict) = doc.get_dictionary(obj_id) {
            if let Ok(media_box) = dict.get(b"MediaBox") {
                if let Some((w, h)) = parse_rect_size(doc, media_box) {
                    return (w, h);
                }
            }
            current = dict.get(b"Parent").ok().and_then(|p| p.as_reference().ok());
        } else {
            break;
        }
    }

    (A4_WIDTH_PT, A4_HEIGHT_PT)
}

/// 解析 `rect size`（所属模块：`utils`）。
fn parse_rect_size(doc: &Document, obj: &Object) -> Option<(f32, f32)> {
    let arr = match obj {
        Object::Array(a) => a,
        Object::Reference(id) => doc.get_object(*id).ok()?.as_array().ok()?,
        _ => return None,
    };
    if arr.len() < 4 {
        return None;
    }
    let x0 = obj_to_f32(&arr[0])?;
    let y0 = obj_to_f32(&arr[1])?;
    let x1 = obj_to_f32(&arr[2])?;
    let y1 = obj_to_f32(&arr[3])?;
    Some(((x1 - x0).abs(), (y1 - y0).abs()))
}

/// 执行 `obj to f32` 内部处理逻辑（所属模块：`utils`）。
fn obj_to_f32(obj: &Object) -> Option<f32> {
    match obj {
        Object::Real(v) => Some(*v),
        Object::Integer(v) => Some(*v as f32),
        _ => None,
    }
}

/// Add a standard Type1 Helvetica font object to the document and return its `ObjectId`.
/// 添加 `helvetica font`（所属模块：`utils`）。
pub(crate) fn add_helvetica_font(doc: &mut Document) -> ObjectId {
    doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    })
}

/// Add an `ExtGState` object with the specified fill & stroke opacity (`ca` / `CA`).
/// 添加 `opacity gstate`（所属模块：`utils`）。
pub(crate) fn add_opacity_gstate(doc: &mut Document, opacity: f32) -> ObjectId {
    doc.add_object(dictionary! {
        "Type" => "ExtGState",
        "ca" => opacity,
        "CA" => opacity,
    })
}

/// Register a named resource entry inside a page's `/Resources/<category>` dictionary.
/// Handles both inline and indirect `/Resources` and `<category>` dictionaries safely.
/// 执行 `register page resource` 内部处理逻辑（所属模块：`utils`）。
pub(crate) fn register_page_resource(
    doc: &mut Document,
    page_id: ObjectId,
    category: &[u8],
    name: &[u8],
    target_id: ObjectId,
) -> Result<()> {
    // Check if /Resources is an indirect reference or inline dictionary.
    let resources_ref = {
        let page_dict = doc.get_dictionary(page_id)?;
        match page_dict.get(b"Resources") {
            Ok(Object::Reference(r)) => Some(*r),
            _ => None,
        }
    };

    if let Some(res_id) = resources_ref {
        insert_into_resource_dict_obj(doc, res_id, category, name, target_id)?;
    } else {
        // Check if inline category is an indirect reference first.
        let cat_ref = {
            let page_dict = doc.get_dictionary(page_id)?;
            page_dict
                .get(b"Resources")
                .ok()
                .and_then(|r| r.as_dict().ok())
                .and_then(|d| d.get(category).ok())
                .and_then(|c| c.as_reference().ok())
        };

        if let Some(cid) = cat_ref {
            let cat_dict = doc.get_object_mut(cid)?.as_dict_mut()?;
            cat_dict.set(name, Object::Reference(target_id));
        } else {
            let page_dict = doc.get_object_mut(page_id)?.as_dict_mut()?;
            if !page_dict.has(b"Resources") {
                page_dict.set("Resources", Object::Dictionary(Dictionary::new()));
            }
            let res_dict = page_dict.get_mut(b"Resources")?.as_dict_mut()?;
            if !res_dict.has(category) {
                res_dict.set(category, Object::Dictionary(Dictionary::new()));
            }
            let cat_dict = res_dict.get_mut(category)?.as_dict_mut()?;
            cat_dict.set(name, Object::Reference(target_id));
        }
    }

    Ok(())
}

/// 执行 `insert into resource dict obj` 内部处理逻辑（所属模块：`utils`）。
fn insert_into_resource_dict_obj(
    doc: &mut Document,
    res_id: ObjectId,
    category: &[u8],
    name: &[u8],
    target_id: ObjectId,
) -> Result<()> {
    let cat_ref = {
        let res_dict = doc.get_dictionary(res_id)?;
        res_dict.get(category).ok().and_then(|c| c.as_reference().ok())
    };

    if let Some(cid) = cat_ref {
        let cat_dict = doc.get_object_mut(cid)?.as_dict_mut()?;
        cat_dict.set(name, Object::Reference(target_id));
    } else {
        let res_dict = doc.get_object_mut(res_id)?.as_dict_mut()?;
        if !res_dict.has(category) {
            res_dict.set(category, Object::Dictionary(Dictionary::new()));
        }
        let cat_dict = res_dict.get_mut(category)?.as_dict_mut()?;
        cat_dict.set(name, Object::Reference(target_id));
    }
    Ok(())
}

/// Append raw PDF content operations as a new stream onto a page's `/Contents`.
/// 追加 `content stream`（所属模块：`utils`）。
pub(crate) fn append_content_stream(
    doc: &mut Document,
    page_id: ObjectId,
    stream_bytes: Vec<u8>,
) -> Result<ObjectId> {
    let compressed = zlib_compress(&stream_bytes)?;
    let new_stream = Stream::new(
        dictionary! {
            "Filter" => "FlateDecode",
        },
        compressed,
    );
    let new_stream_id = doc.add_object(new_stream);

    // Inspect existing /Contents
    let existing = {
        let page_dict = doc.get_dictionary(page_id)?;
        page_dict.get(b"Contents").ok().cloned()
    };

    match existing {
        None => {
            let page_dict = doc.get_object_mut(page_id)?.as_dict_mut()?;
            page_dict.set("Contents", Object::Reference(new_stream_id));
        }
        Some(Object::Reference(existing_id)) => {
            let q_id = doc.add_object(Stream::new(dictionary! {}, b"q\n".to_vec()));
            let big_q_id = doc.add_object(Stream::new(dictionary! {}, b"\nQ\n".to_vec()));
            let existing_items: Vec<Object> = match doc.get_object(existing_id) {
                Ok(Object::Array(arr)) => arr.clone(),
                _ => vec![Object::Reference(existing_id)],
            };
            let mut combined = Vec::with_capacity(existing_items.len() + 3);
            combined.push(Object::Reference(q_id));
            combined.extend(existing_items);
            combined.push(Object::Reference(big_q_id));
            combined.push(Object::Reference(new_stream_id));
            let page_dict = doc.get_object_mut(page_id)?.as_dict_mut()?;
            page_dict.set("Contents", Object::Array(combined));
        }
        Some(Object::Array(arr)) => {
            let q_id = doc.add_object(Stream::new(dictionary! {}, b"q\n".to_vec()));
            let big_q_id = doc.add_object(Stream::new(dictionary! {}, b"\nQ\n".to_vec()));
            let mut combined = Vec::with_capacity(arr.len() + 3);
            combined.push(Object::Reference(q_id));
            combined.extend(arr);
            combined.push(Object::Reference(big_q_id));
            combined.push(Object::Reference(new_stream_id));
            let page_dict = doc.get_object_mut(page_id)?.as_dict_mut()?;
            page_dict.set("Contents", Object::Array(combined));
        }
        Some(_) => {
            return Err(PdfError::Structure(
                "Unsupported /Contents object type on page".into(),
            ));
        }
    }

    Ok(new_stream_id)
}

/// Resolve an inherited dictionary attribute (e.g., `MediaBox`, `Resources`, `Rotate`)
/// from a page or its ancestor `/Pages` nodes.
/// 解析确定 `inherited attr`（所属模块：`utils`）。
pub(crate) fn resolve_inherited_attr(
    doc: &Document,
    page_id: ObjectId,
    key: &[u8],
) -> Option<Object> {
    let mut current = Some(page_id);
    let mut depth = 0;

    while let Some(id) = current {
        if depth > 16 {
            break;
        }
        depth += 1;

        let dict = doc.get_dictionary(id).ok()?;
        if let Ok(val) = dict.get(key) {
            return Some(val.clone());
        }
        current = dict.get(b"Parent").ok().and_then(|p| p.as_reference().ok());
    }
    None
}

/// Encode a Unicode string as a PDF UTF-16BE hex string (`<4EC54F9B...>`) for `/UniGB-UTF16-H` CMap.
/// 编码 `pdf utf16be hex`（所属模块：`utils`）。
pub(crate) fn encode_pdf_utf16be_hex(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 4 + 2);
    out.push('<');
    for unit in text.encode_utf16() {
        use std::fmt::Write;
        let _ = write!(&mut out, "{:04X}", unit);
    }
    out.push('>');
    out
}

/// Add a standard PDF Type0 CIDFont (`STSong-Light` with `/UniGB-UTF16-H` CMap)
/// so Simplified Chinese & Unicode watermarks render cleanly across Windows/macOS/Linux PDF viewers
/// without bundling multi-megabyte TTF files.
/// 添加 `cjk song font`（所属模块：`utils`）。
pub(crate) fn add_cjk_song_font(doc: &mut Document) -> ObjectId {
    let font_desc_id = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => "STSong-Light",
        "Flags" => 4,
        "FontBBox" => vec![(-250).into(), (-250).into(), 1000.into(), 900.into()],
        "ItalicAngle" => 0,
        "Ascent" => 880,
        "Descent" => -120,
        "CapHeight" => 700,
        "StemV" => 80,
    });
    let cid_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType0",
        "BaseFont" => "STSong-Light",
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("GB1"),
            "Supplement" => 2,
        },
        "FontDescriptor" => font_desc_id,
        "DW" => 1000,
    });
    doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "STSong-Light",
        "Encoding" => "UniGB-UTF16-H",
        "DescendantFonts" => vec![cid_font_id.into()],
    })
}
