use std::path::Path;

use lopdf::Document;

use crate::error::ConvertError;

/// 按页提取出的 PDF 文本结构
#[derive(Debug, Clone)]
pub struct ExtractedPdfPage {
    pub page_number: u32,
    pub text: String,
}

/// 从 PDF 文件按页提取纯文本。
///
/// 优先结合页面内容流（支持 `Tm`/`Td`/`TD`/`T*` 换行感知及 UTF-16BE `<FEFF...>` 文本解码）
/// 与 `lopdf::Document::extract_text`（支持带 ToUnicode CMap 的嵌入式字体），确保各类文本型 PDF 都能正确按行提取。
pub fn extract_pdf_pages(input: &Path) -> Result<Vec<ExtractedPdfPage>, ConvertError> {
    if !input.is_file() {
        return Err(ConvertError::InputNotFound(input.to_path_buf()));
    }

    let doc = Document::load(input).map_err(|e| ConvertError::PdfError(e.to_string()))?;
    let pages = doc.get_pages();
    let mut page_nums: Vec<u32> = pages.keys().copied().collect();
    page_nums.sort_unstable();

    let mut result = Vec::with_capacity(page_nums.len());
    for page_num in page_nums {
        let stream_text = pages
            .get(&page_num)
            .map(|&page_id| extract_page_content_text(&doc, page_id))
            .unwrap_or_default();

        let text = if !stream_text.trim().is_empty() && !has_tounicode_fonts(&doc, pages[&page_num]) {
            stream_text
        } else {
            let lopdf_text = doc.extract_text(&[page_num]).unwrap_or_default();
            if lopdf_text.trim().is_empty() || lopdf_text.contains('\u{FFFD}') {
                stream_text
            } else {
                lopdf_text
            }
        };

        result.push(ExtractedPdfPage {
            page_number: page_num,
            text: normalize_line_endings(&text),
        });
    }

    Ok(result)
}

/// 判定 PDF 是否主要由缺少可提取文本层的扫描页组成。
pub fn is_likely_scanned_pdf(input: &Path) -> Result<bool, ConvertError> {
    let pages = extract_pdf_pages(input)?;
    Ok(is_likely_scanned_pages(&pages))
}

/// 对已提取的页面文本作扫描件启发式判定，避免为少数空白页误启动 OCR。
pub fn is_likely_scanned_pages(pages: &[ExtractedPdfPage]) -> bool {
    if pages.is_empty() {
        return false;
    }
    let sparse_pages = pages
        .iter()
        .filter(|page| page.text.chars().filter(|ch| !ch.is_whitespace()).count() < 20)
        .count();
    sparse_pages * 5 >= pages.len() * 3
}

/// 检测是否存在 `tounicode fonts`（所属模块：`pdf_text`）。
fn has_tounicode_fonts(doc: &Document, page_id: lopdf::ObjectId) -> bool {
    let fonts = match doc.get_page_fonts(page_id) {
        Ok(f) => f,
        Err(_) => return false,
    };
    fonts.values().any(|font_dict| font_dict.has(b"ToUnicode"))
}

/// 检测 `utf16 fonts`（所属模块：`pdf_text`）。
fn detect_utf16_fonts(doc: &Document, page_id: lopdf::ObjectId) -> std::collections::HashSet<Vec<u8>> {
    let mut set = std::collections::HashSet::new();
    if let Ok(fonts) = doc.get_page_fonts(page_id) {
        for (name, font_dict) in fonts {
            if let Ok(enc) = font_dict.get(b"Encoding").and_then(|o| o.as_name()) {
                let enc_str = String::from_utf8_lossy(enc);
                if enc_str.contains("UTF16") || enc_str.contains("UCS2") {
                    set.insert(name);
                }
            }
        }
    }
    set
}

/// 提取 `page content text`（所属模块：`pdf_text`）。
fn extract_page_content_text(doc: &Document, page_id: lopdf::ObjectId) -> String {
    let content_bytes = doc.get_page_content(page_id);
    let content = match lopdf::content::Content::decode(&content_bytes) {
        Ok(c) => c,
        Err(_) => return String::new(),
    };
    let utf16_fonts = detect_utf16_fonts(doc, page_id);
    let mut active_font_is_utf16 = false;

    let mut lines = Vec::new();
    let mut current_line = String::new();
    let mut last_y: Option<f32> = None;

    let flush_line = |lines: &mut Vec<String>, current_line: &mut String| {
        if !current_line.trim().is_empty() {
            lines.push(current_line.trim().to_string());
            current_line.clear();
        }
    };

    for op in content.operations {
        match op.operator.as_str() {
            "Tm" => {
                // `a b c d e f Tm` 中第 6 个操作数 f 为当前文本基线 y 坐标
                if let Some(y) = op.operands.get(5).and_then(object_to_f32) {
                    if let Some(prev) = last_y {
                        if (y - prev).abs() > 0.5 {
                            flush_line(&mut lines, &mut current_line);
                        }
                    }
                    last_y = Some(y);
                }
            }
            "Td" | "TD" => {
                if let Some(dy) = op.operands.get(1).and_then(object_to_f32) {
                    if dy.abs() > 0.5 {
                        flush_line(&mut lines, &mut current_line);
                    }
                }
            }
            "T*" | "ET" => {
                flush_line(&mut lines, &mut current_line);
                if op.operator == "ET" {
                    last_y = None;
                }
            }
            "Tf" => {
                if let Some(lopdf::Object::Name(font_name)) = op.operands.first() {
                    active_font_is_utf16 = utf16_fonts.contains(font_name);
                }
            }
            "Tj" => {
                if let Some(lopdf::Object::String(bytes, _)) = op.operands.first() {
                    current_line.push_str(&decode_pdf_string_bytes(bytes, active_font_is_utf16));
                }
            }
            "TJ" => {
                if let Some(lopdf::Object::Array(items)) = op.operands.first() {
                    for item in items {
                        if let lopdf::Object::String(bytes, _) = item {
                            current_line.push_str(&decode_pdf_string_bytes(bytes, active_font_is_utf16));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    flush_line(&mut lines, &mut current_line);

    lines.join("\n")
}

/// 执行 `object to f32` 内部处理逻辑（所属模块：`pdf_text`）。
fn object_to_f32(obj: &lopdf::Object) -> Option<f32> {
    match obj {
        lopdf::Object::Real(v) => Some(*v),
        lopdf::Object::Integer(v) => Some(*v as f32),
        _ => None,
    }
}

/// 解码 `pdf string bytes`（所属模块：`pdf_text`）。
fn decode_pdf_string_bytes(bytes: &[u8], is_utf16_cmap: bool) -> String {
    // 处理 UTF-16BE BOM (FE FF)
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    if is_utf16_cmap && bytes.len() >= 2 && bytes.len() % 2 == 0 {
        let u16s: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// 规范化处理 `line endings`（所属模块：`pdf_text`）。
fn normalize_line_endings(raw: &str) -> String {
    raw.replace("\r\n", "\n").replace('\r', "\n")
}

/// 供本 crate 单元测试复用的最小标准 PDF 构造器（纯 `lopdf`）
#[cfg(test)]
pub(crate) fn create_sample_pdf(path: &Path, pages_lines: &[Vec<&str>]) {
    use lopdf::{dictionary, Object, Stream};

    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => font_id,
        },
    });

    let mut kids = Vec::new();
    for lines in pages_lines {
        let mut ops = String::from("BT\n/F1 12 Tf\n");
        let mut y = 760.0_f32;
        for line in lines {
            let escaped = line
                .replace('\\', r"\\")
                .replace('(', r"\(")
                .replace(')', r"\)");
            ops.push_str(&format!("1 0 0 1 50 {y:.1} Tm ({escaped}) Tj\n"));
            y -= 20.0;
        }
        ops.push_str("ET\n");

        let content_id = doc.add_object(Stream::new(dictionary! {}, ops.into_bytes()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => resources_id,
            "Contents" => content_id,
        });
        kids.push(Object::Reference(page_id));
    }

    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => pages_lines.len() as i64,
        }),
    );

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.compress();
    doc.save(path).expect("failed to save sample pdf");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(page_number: u32, text: &str) -> ExtractedPdfPage {
        ExtractedPdfPage {
            page_number,
            text: text.to_string(),
        }
    }

    #[test]
    fn scanned_detection_requires_sparse_text_on_most_pages() {
        assert!(is_likely_scanned_pages(&[
            page(1, ""),
            page(2, "short title"),
            page(3, ""),
        ]));
        assert!(!is_likely_scanned_pages(&[
            page(1, ""),
            page(2, "This page contains enough selectable text to avoid OCR."),
            page(3, "This page also has enough selectable text to remain digital."),
        ]));
        assert!(!is_likely_scanned_pages(&[]));
    }
}
