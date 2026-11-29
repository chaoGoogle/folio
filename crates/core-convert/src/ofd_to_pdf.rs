use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use lopdf::{dictionary, Document, Object, Stream};
use quick_xml::events::Event;
use quick_xml::Reader;
use serde::{Deserialize, Serialize};
use zip::ZipArchive;

use crate::error::ConvertError;

const MM_TO_PT: f32 = 72.0 / 25.4;

/// OFD 转 PDF 选项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OfdToPdfOptions {
    /// 当 OFD 未指定 PhysicalBox 时的默认页面宽度（毫米，默认 A4 210mm）
    pub default_page_width_mm: f32,
    /// 当 OFD 未指定 PhysicalBox 时的默认页面高度（毫米，默认 A4 297mm）
    pub default_page_height_mm: f32,
    /// 当 TextObject 未指定 Size 时的默认字号（pt）
    pub default_font_size_pt: f32,
}

impl Default for OfdToPdfOptions {
    fn default() -> Self {
        Self {
            default_page_width_mm: 210.0,
            default_page_height_mm: 297.0,
            default_font_size_pt: 11.0,
        }
    }
}

/// OFD 转 PDF 结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OfdToPdfResult {
    pub output_path: PathBuf,
    pub page_count: usize,
    pub extracted_text_blocks: usize,
    pub file_size_bytes: u64,
}

#[derive(Debug, Clone)]
struct OfdTextBlock {
    x_mm: f32,
    y_mm: f32,
    font_size_pt: f32,
    text: String,
}

#[derive(Debug, Clone)]
struct OfdPageData {
    width_mm: f32,
    height_mm: f32,
    text_blocks: Vec<OfdTextBlock>,
}

/// 解析标准 OFD (GB/T 33190) ZIP/XML 包中的 `OFD.xml`、`Document.xml` 与各页 `Content.xml`，
/// 并导出为标准 PDF 1.4 文件。
pub fn ofd_to_pdf(
    input: &Path,
    output: &Path,
    options: &OfdToPdfOptions,
) -> Result<OfdToPdfResult, ConvertError> {
    if !input.is_file() {
        return Err(ConvertError::InputNotFound(input.to_path_buf()));
    }

    let file = File::open(input)?;
    let mut archive = ZipArchive::new(file)?;

    // 1. 解析 OFD.xml 获取 DocRoot 路径
    let ofd_xml = read_zip_text(&mut archive, "OFD.xml")?;
    let doc_root = parse_doc_root(&ofd_xml)?;
    let doc_root_norm = normalize_zip_path(&doc_root);
    let doc_base_dir = parent_zip_dir(&doc_root_norm);

    // 2. 解析 Document.xml 获取默认页面尺寸与各页 BaseLoc
    let doc_xml = read_zip_text(&mut archive, &doc_root_norm)?;
    let (default_box, page_locs) = parse_document_xml(&doc_xml, options)?;
    if page_locs.is_empty() {
        return Err(ConvertError::OfdError(
            "Document.xml 中未找到任何页面节点 (ofd:Page)".to_string(),
        ));
    }

    // 3. 逐页解析 Content.xml 中的文本块与坐标
    let mut parsed_pages = Vec::with_capacity(page_locs.len());
    let mut total_blocks = 0usize;

    for loc in page_locs {
        let full_loc = join_zip_path(&doc_base_dir, &loc);
        let page_xml = read_zip_text(&mut archive, &full_loc)?;
        let (page_w, page_h, blocks) = parse_page_content_xml(&page_xml, default_box, options)?;
        total_blocks += blocks.len();
        parsed_pages.push(OfdPageData {
            width_mm: page_w,
            height_mm: page_h,
            text_blocks: blocks,
        });
    }

    // 4. 使用 lopdf 写出标准 PDF 1.4 文档
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    write_pdf_from_ofd_pages(output, &parsed_pages)?;

    let meta = std::fs::metadata(output)?;
    Ok(OfdToPdfResult {
        output_path: output.to_path_buf(),
        page_count: parsed_pages.len(),
        extracted_text_blocks: total_blocks,
        file_size_bytes: meta.len(),
    })
}

fn read_zip_text(archive: &mut ZipArchive<File>, entry_path: &str) -> Result<String, ConvertError> {
    let normalized = normalize_zip_path(entry_path);
    let mut entry = archive.by_name(&normalized).map_err(|_| {
        ConvertError::OfdError(format!("OFD 压缩包中缺少文件: {normalized}"))
    })?;
    let mut content = String::new();
    entry.read_to_string(&mut content)?;
    Ok(content)
}

fn normalize_zip_path(path: &str) -> String {
    path.trim()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_string()
}

fn parent_zip_dir(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, _)) => dir.to_string(),
        None => String::new(),
    }
}

fn join_zip_path(base: &str, rel: &str) -> String {
    let trimmed = rel.trim().replace('\\', "/");
    if let Some(abs) = trimmed.strip_prefix('/') {
        return abs.to_string();
    }
    if base.is_empty() {
        trimmed
    } else {
        format!("{base}/{trimmed}")
    }
}

fn local_name_matches(name: &[u8], expected: &[u8]) -> bool {
    let local = match name.iter().rposition(|&b| b == b':') {
        Some(pos) => &name[pos + 1..],
        None => name,
    };
    local.eq_ignore_ascii_case(expected)
}

fn parse_doc_root(ofd_xml: &str) -> Result<String, ConvertError> {
    let mut reader = Reader::from_str(ofd_xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut in_doc_root = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                if local_name_matches(e.name().as_ref(), b"DocRoot") {
                    in_doc_root = true;
                }
            }
            Ok(Event::Text(e)) if in_doc_root => {
                let text = e.unescape()?.trim().to_string();
                if !text.is_empty() {
                    return Ok(text);
                }
            }
            Ok(Event::End(e)) => {
                if local_name_matches(e.name().as_ref(), b"DocRoot") {
                    in_doc_root = false;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(ConvertError::XmlError(e)),
            _ => {}
        }
        buf.clear();
    }

    Err(ConvertError::OfdError(
        "OFD.xml 中未找到 ofd:DocRoot 节点".to_string(),
    ))
}

fn parse_physical_box(text: &str) -> Option<(f32, f32)> {
    let nums: Vec<f32> = text
        .split_whitespace()
        .filter_map(|s| s.parse::<f32>().ok())
        .collect();
    if nums.len() >= 4 && nums[2] > 0.0 && nums[3] > 0.0 {
        Some((nums[2], nums[3]))
    } else {
        None
    }
}

fn parse_document_xml(
    doc_xml: &str,
    options: &OfdToPdfOptions,
) -> Result<((f32, f32), Vec<String>), ConvertError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut in_physical_box = false;
    let mut default_box = (options.default_page_width_mm, options.default_page_height_mm);
    let mut page_locs = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                if local_name_matches(e.name().as_ref(), b"PhysicalBox") {
                    in_physical_box = true;
                } else if local_name_matches(e.name().as_ref(), b"Page") {
                    extract_page_base_loc(&e, &mut page_locs);
                }
            }
            Ok(Event::Empty(e)) => {
                if local_name_matches(e.name().as_ref(), b"Page") {
                    extract_page_base_loc(&e, &mut page_locs);
                }
            }
            Ok(Event::Text(e)) if in_physical_box => {
                let text = e.unescape()?;
                if let Some(dims) = parse_physical_box(&text) {
                    default_box = dims;
                }
            }
            Ok(Event::End(e)) => {
                if local_name_matches(e.name().as_ref(), b"PhysicalBox") {
                    in_physical_box = false;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(ConvertError::XmlError(e)),
            _ => {}
        }
        buf.clear();
    }

    Ok((default_box, page_locs))
}

fn extract_page_base_loc(e: &quick_xml::events::BytesStart<'_>, page_locs: &mut Vec<String>) {
    for attr in e.attributes().flatten() {
        if local_name_matches(attr.key.as_ref(), b"BaseLoc") {
            if let Ok(val) = attr.unescape_value() {
                let loc = val.trim().to_string();
                if !loc.is_empty() {
                    page_locs.push(loc);
                }
            }
        }
    }
}

fn parse_page_content_xml(
    page_xml: &str,
    default_box: (f32, f32),
    options: &OfdToPdfOptions,
) -> Result<(f32, f32, Vec<OfdTextBlock>), ConvertError> {
    let mut reader = Reader::from_str(page_xml);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();

    let (mut page_w, mut page_h) = default_box;
    let mut in_physical_box = false;
    let mut in_text_code = false;

    let mut cur_obj_x = 15.0_f32;
    let mut cur_obj_y = 20.0_f32;
    let mut cur_font_size_pt = options.default_font_size_pt;
    let mut cur_code_x = 0.0_f32;
    let mut cur_code_y = 0.0_f32;
    let mut cur_text = String::new();

    let mut blocks = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = e.name();
                if local_name_matches(name.as_ref(), b"PhysicalBox") {
                    in_physical_box = true;
                } else if local_name_matches(name.as_ref(), b"TextObject") {
                    cur_obj_x = 15.0;
                    cur_obj_y = 20.0;
                    cur_font_size_pt = options.default_font_size_pt;
                    for attr in e.attributes().flatten() {
                        if local_name_matches(attr.key.as_ref(), b"Boundary") {
                            if let Ok(val) = attr.unescape_value() {
                                let nums: Vec<f32> = val
                                    .split_whitespace()
                                    .filter_map(|s| s.parse::<f32>().ok())
                                    .collect();
                                if nums.len() >= 2 {
                                    cur_obj_x = nums[0];
                                    cur_obj_y = nums[1];
                                }
                            }
                        } else if local_name_matches(attr.key.as_ref(), b"Size") {
                            if let Ok(val) = attr.unescape_value() {
                                if let Ok(mm_size) = val.trim().parse::<f32>() {
                                    // OFD Size 单位为 mm，转换为 PDF pt
                                    cur_font_size_pt = (mm_size * MM_TO_PT).clamp(6.0, 72.0);
                                }
                            }
                        }
                    }
                } else if local_name_matches(name.as_ref(), b"TextCode") {
                    in_text_code = true;
                    cur_code_x = 0.0;
                    cur_code_y = 0.0;
                    cur_text.clear();
                    for attr in e.attributes().flatten() {
                        if local_name_matches(attr.key.as_ref(), b"X") {
                            if let Ok(val) = attr.unescape_value() {
                                cur_code_x = val.trim().parse::<f32>().unwrap_or(0.0);
                            }
                        } else if local_name_matches(attr.key.as_ref(), b"Y") {
                            if let Ok(val) = attr.unescape_value() {
                                cur_code_y = val.trim().parse::<f32>().unwrap_or(0.0);
                            }
                        }
                    }
                }
            }
            Ok(Event::Text(e)) => {
                if in_physical_box {
                    if let Ok(text) = e.unescape() {
                        if let Some((w, h)) = parse_physical_box(&text) {
                            page_w = w;
                            page_h = h;
                        }
                    }
                } else if in_text_code {
                    if let Ok(text) = e.unescape() {
                        cur_text.push_str(&text);
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = e.name();
                if local_name_matches(name.as_ref(), b"PhysicalBox") {
                    in_physical_box = false;
                } else if local_name_matches(name.as_ref(), b"TextCode") {
                    in_text_code = false;
                    let trimmed = cur_text.trim();
                    if !trimmed.is_empty() {
                        blocks.push(OfdTextBlock {
                            x_mm: cur_obj_x + cur_code_x,
                            y_mm: cur_obj_y + cur_code_y,
                            font_size_pt: cur_font_size_pt,
                            text: trimmed.to_string(),
                        });
                    }
                    cur_text.clear();
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(ConvertError::XmlError(e)),
            _ => {}
        }
        buf.clear();
    }

    Ok((page_w, page_h, blocks))
}

fn write_pdf_from_ofd_pages(output: &Path, pages: &[OfdPageData]) -> Result<(), ConvertError> {
    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let font_ascii_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let cid_desc_id = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => "STSong-Light",
        "Flags" => 4,
        "FontBBox" => vec![(-250).into(), (-250).into(), 1200.into(), 1000.into()],
        "ItalicAngle" => 0,
        "Ascent" => 880,
        "Descent" => -120,
        "CapHeight" => 800,
        "StemV" => 80,
    });
    let cid_font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType0",
        "BaseFont" => "STSong-Light",
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("GB1"),
            "Supplement" => 4,
        },
        "FontDescriptor" => Object::Reference(cid_desc_id),
        "DW" => 1000,
    });
    let font_cjk_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => "STSong-Light",
        "Encoding" => "UniGB-UTF16-H",
        "DescendantFonts" => vec![Object::Reference(cid_font_id)],
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => font_ascii_id,
            "F2" => font_cjk_id,
        },
    });

    let mut kids = Vec::with_capacity(pages.len());
    for page in pages {
        let width_pt = page.width_mm * MM_TO_PT;
        let height_pt = page.height_mm * MM_TO_PT;

        let mut content = String::new();
        for block in &page.text_blocks {
            let x_pt = (block.x_mm * MM_TO_PT).clamp(0.0, width_pt);
            // OFD 原点在左上角，PDF 原点在左下角
            let y_pt = (height_pt - block.y_mm * MM_TO_PT).clamp(12.0, height_pt - 12.0);
            let (font_ref, encoded) = if block.text.is_ascii() {
                ("/F1", encode_pdf_literal_or_hex(&block.text))
            } else {
                ("/F2", encode_pdf_utf16be_hex(&block.text))
            };
            content.push_str(&format!(
                "BT\n{} {:.2} Tf\n1 0 0 1 {:.2} {:.2} Tm\n{} Tj\nET\n",
                font_ref, block.font_size_pt, x_pt, y_pt, encoded
            ));
        }

        let content_id = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), width_pt.into(), height_pt.into()],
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
            "Count" => pages.len() as i64,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    doc.compress();
    doc.save(output)
        .map_err(|e| ConvertError::PdfError(e.to_string()))?;
    Ok(())
}

/// 使用不带 BOM 的 UTF-16BE Hex 字符串（配合 `/Encoding /UniGB-UTF16-H` 的 Type0 CIDFont 渲染中文）
fn encode_pdf_utf16be_hex(text: &str) -> String {
    let mut hex = String::with_capacity(text.len() * 4 + 2);
    hex.push('<');
    for unit in text.encode_utf16() {
        hex.push_str(&format!("{unit:04X}"));
    }
    hex.push('>');
    hex
}

/// ASCII 文本使用 PDF 字面量字符串 `(...)`，包含非 ASCII 字符（如中文）时使用 UTF-16BE Hex 字符串 `<FEFF...>`
fn encode_pdf_literal_or_hex(text: &str) -> String {
    if text.is_ascii() {
        let escaped = text
            .replace('\\', r"\\")
            .replace('(', r"\(")
            .replace(')', r"\)");
        format!("({escaped})")
    } else {
        let mut hex = String::from("<FEFF");
        for unit in text.encode_utf16() {
            hex.push_str(&format!("{unit:04X}"));
        }
        hex.push('>');
        hex
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use super::*;
    use crate::pdf_text::extract_pdf_pages;

    fn create_minimal_ofd(path: &Path) {
        let file = File::create(path).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        let ofd_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ofd:OFD xmlns:ofd="http://www.ofdspec.org/2016" DocType="OFD" Version="1.1">
  <ofd:DocBody>
    <ofd:DocInfo>
      <ofd:DocID>test-doc-001</ofd:DocID>
      <ofd:Title>Minimal OFD Invoice</ofd:Title>
    </ofd:DocInfo>
    <ofd:DocRoot>Doc_0/Document.xml</ofd:DocRoot>
  </ofd:DocBody>
</ofd:OFD>"#;

        let document_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ofd:Document xmlns:ofd="http://www.ofdspec.org/2016">
  <ofd:CommonData>
    <ofd:PageArea>
      <ofd:PhysicalBox>0 0 210 297</ofd:PhysicalBox>
    </ofd:PageArea>
  </ofd:CommonData>
  <ofd:Pages>
    <ofd:Page ID="1" BaseLoc="Pages/Page_0/Content.xml"/>
    <ofd:Page ID="2" BaseLoc="Pages/Page_1/Content.xml"/>
  </ofd:Pages>
</ofd:Document>"#;

        let page0_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ofd:Page xmlns:ofd="http://www.ofdspec.org/2016">
  <ofd:Content>
    <ofd:Layer ID="10">
      <ofd:TextObject ID="11" Boundary="20 25 160 12" Font="1" Size="4.5">
        <ofd:TextCode X="0" Y="4">OFD Receipt #2026-001</ofd:TextCode>
      </ofd:TextObject>
      <ofd:TextObject ID="12" Boundary="20 45 160 10" Font="1" Size="3.8">
        <ofd:TextCode X="0" Y="3">电子发票测试内容</ofd:TextCode>
      </ofd:TextObject>
    </ofd:Layer>
  </ofd:Content>
</ofd:Page>"#;

        let page1_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ofd:Page xmlns:ofd="http://www.ofdspec.org/2016">
  <ofd:Content>
    <ofd:Layer ID="20">
      <ofd:TextObject ID="21" Boundary="20 25 160 12" Font="1" Size="4.0">
        <ofd:TextCode X="0" Y="4">Page Two Summary</ofd:TextCode>
      </ofd:TextObject>
    </ofd:Layer>
  </ofd:Content>
</ofd:Page>"#;

        zip.start_file("OFD.xml", opts).unwrap();
        zip.write_all(ofd_xml.as_bytes()).unwrap();

        zip.start_file("Doc_0/Document.xml", opts).unwrap();
        zip.write_all(document_xml.as_bytes()).unwrap();

        zip.start_file("Doc_0/Pages/Page_0/Content.xml", opts).unwrap();
        zip.write_all(page0_xml.as_bytes()).unwrap();

        zip.start_file("Doc_0/Pages/Page_1/Content.xml", opts).unwrap();
        zip.write_all(page1_xml.as_bytes()).unwrap();

        zip.finish().unwrap();
    }

    #[test]
    fn test_ofd_to_pdf_from_real_minimal_ofd_archive() {
        let dir = tempfile::tempdir().unwrap();
        let ofd_path = dir.path().join("minimal.ofd");
        let pdf_path = dir.path().join("minimal.pdf");
        create_minimal_ofd(&ofd_path);

        let res = ofd_to_pdf(&ofd_path, &pdf_path, &OfdToPdfOptions::default()).unwrap();
        assert_eq!(res.page_count, 2);
        assert_eq!(res.extracted_text_blocks, 3);
        assert!(res.file_size_bytes > 100);

        // 验证 PDF 文件头合法
        let raw = std::fs::read(&pdf_path).unwrap();
        assert!(raw.starts_with(b"%PDF-"));

        // 验证输出 PDF 可被 lopdf 正常解析且文本完整保留
        let doc = Document::load(&pdf_path).unwrap();
        assert_eq!(doc.get_pages().len(), 2);

        let pages = extract_pdf_pages(&pdf_path).unwrap();
        assert!(pages[0].text.contains("OFD Receipt #2026-001"));
        assert!(pages[0].text.contains("电子发票测试内容"));
        assert!(pages[1].text.contains("Page Two Summary"));
    }
}
