use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use image::GenericImageView;
use lopdf::{dictionary, Document, Object, ObjectId, Stream};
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
    /// 返回 `ofd_to_pdf` 结构的默认配置实例。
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
    rgb: (f32, f32, f32),
}

#[derive(Debug, Clone)]
struct OfdImageBlock {
    x_mm: f32,
    y_mm: f32,
    w_mm: f32,
    h_mm: f32,
    resource_id: String,
}

#[derive(Debug, Clone)]
struct OfdPathBlock {
    x_mm: f32,
    y_mm: f32,
    line_width_mm: f32,
    rgb: (f32, f32, f32),
    abbreviated_data: String,
}

#[derive(Debug, Clone)]
struct OfdPageData {
    width_mm: f32,
    height_mm: f32,
    text_blocks: Vec<OfdTextBlock>,
    image_blocks: Vec<OfdImageBlock>,
    path_blocks: Vec<OfdPathBlock>,
}

struct ParsedDocumentMeta {
    default_box: (f32, f32),
    page_locs: Vec<String>,
    template_locs: HashMap<String, String>,
    res_locs: Vec<String>,
}

/// 解析标准 OFD (GB/T 33190) ZIP/XML 包中的 `OFD.xml`、`Document.xml`、模板页 `TemplatePage`、
/// 资源表 `DocumentRes/PublicRes`（图片/印章/二维码）与各页 `Content.xml`（文本、矢量线条与图片），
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

    // 2. 解析 Document.xml 获取页面尺寸、页面列表、模板页与资源表路径
    let doc_xml = read_zip_text(&mut archive, &doc_root_norm)?;
    let meta = parse_document_xml(&doc_xml, options)?;
    if meta.page_locs.is_empty() {
        return Err(ConvertError::OfdError(
            "Document.xml 中未找到任何页面节点 (ofd:Page)".to_string(),
        ));
    }

    // 3. 解析 DocumentRes / PublicRes 中的 MultiMedia 图片资源映射 (ID -> ZIP 路径)
    let mut media_map: HashMap<String, Vec<u8>> = HashMap::new();
    for res_loc in &meta.res_locs {
        let full_res = join_zip_path(&doc_base_dir, res_loc);
        let res_dir = parent_zip_dir(&full_res);
        if let Ok(res_xml) = read_zip_text(&mut archive, &full_res) {
            let (base_loc, entries) = parse_res_multimedia(&res_xml);
            let media_base = if base_loc.is_empty() {
                res_dir
            } else {
                join_zip_path(&res_dir, &base_loc)
            };
            for (id, rel_file) in entries {
                let full_media = join_zip_path(&media_base, &rel_file);
                if let Ok(bytes) = read_zip_bytes(&mut archive, &full_media) {
                    media_map.insert(id, bytes);
                }
            }
        }
    }

    // 4. 逐页解析 Content.xml（并自动合并关联的 TemplatePage 模板底图/表格）
    let mut parsed_pages = Vec::with_capacity(meta.page_locs.len());
    let mut total_blocks = 0usize;

    for loc in meta.page_locs {
        let full_loc = join_zip_path(&doc_base_dir, &loc);
        let page_xml = read_zip_text(&mut archive, &full_loc)?;
        let (page_w, page_h, tpl_ids, mut texts, mut imgs, mut paths) =
            parse_page_content_xml(&page_xml, meta.default_box, options)?;

        // 先绘制关联的 TemplatePage（表格框线、发票底板），再叠加正文内容
        let mut combined_texts = Vec::new();
        let mut combined_imgs = Vec::new();
        let mut combined_paths = Vec::new();
        for tid in tpl_ids {
            if let Some(tpl_loc) = meta.template_locs.get(&tid) {
                let full_tpl = join_zip_path(&doc_base_dir, tpl_loc);
                if let Ok(tpl_xml) = read_zip_text(&mut archive, &full_tpl) {
                    if let Ok((_, _, _, t_txt, t_img, t_path)) =
                        parse_page_content_xml(&tpl_xml, (page_w, page_h), options)
                    {
                        combined_texts.extend(t_txt);
                        combined_imgs.extend(t_img);
                        combined_paths.extend(t_path);
                    }
                }
            }
        }
        combined_texts.append(&mut texts);
        combined_imgs.append(&mut imgs);
        combined_paths.append(&mut paths);

        total_blocks += combined_texts.len();
        parsed_pages.push(OfdPageData {
            width_mm: page_w,
            height_mm: page_h,
            text_blocks: combined_texts,
            image_blocks: combined_imgs,
            path_blocks: combined_paths,
        });
    }

    // 5. 写出标准 PDF 1.4 文档（含 Type0 CIDFont 中文、矢量线条与内嵌图片）
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    write_pdf_from_ofd_pages(output, &parsed_pages, &media_map)?;

    let meta_out = std::fs::metadata(output)?;
    Ok(OfdToPdfResult {
        output_path: output.to_path_buf(),
        page_count: parsed_pages.len(),
        extracted_text_blocks: total_blocks,
        file_size_bytes: meta_out.len(),
    })
}

/// 读取 `zip text`（所属模块：`ofd_to_pdf`）。
fn read_zip_text(archive: &mut ZipArchive<File>, entry_path: &str) -> Result<String, ConvertError> {
    let normalized = normalize_zip_path(entry_path);
    let mut entry = archive.by_name(&normalized).map_err(|_| {
        ConvertError::OfdError(format!("OFD 压缩包中缺少文件: {normalized}"))
    })?;
    let mut content = String::new();
    entry.read_to_string(&mut content)?;
    Ok(content)
}

/// 读取 `zip bytes`（所属模块：`ofd_to_pdf`）。
fn read_zip_bytes(archive: &mut ZipArchive<File>, entry_path: &str) -> Result<Vec<u8>, ConvertError> {
    let normalized = normalize_zip_path(entry_path);
    let mut entry = archive.by_name(&normalized).map_err(|_| {
        ConvertError::OfdError(format!("OFD 压缩包中缺少资源文件: {normalized}"))
    })?;
    let mut buf = Vec::new();
    entry.read_to_end(&mut buf)?;
    Ok(buf)
}

/// 规范化处理 `zip path`（所属模块：`ofd_to_pdf`）。
fn normalize_zip_path(path: &str) -> String {
    path.trim()
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_string()
}

/// 执行 `parent zip dir` 内部处理逻辑（所属模块：`ofd_to_pdf`）。
fn parent_zip_dir(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, _)) => dir.to_string(),
        None => String::new(),
    }
}

/// 执行 `join zip path` 内部处理逻辑（所属模块：`ofd_to_pdf`）。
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

/// 执行 `local name matches` 内部处理逻辑（所属模块：`ofd_to_pdf`）。
fn local_name_matches(name: &[u8], expected: &[u8]) -> bool {
    let local = match name.iter().rposition(|&b| b == b':') {
        Some(pos) => &name[pos + 1..],
        None => name,
    };
    local.eq_ignore_ascii_case(expected)
}

/// 解析 `doc root`（所属模块：`ofd_to_pdf`）。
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
                let text = e.xml_content(quick_xml::XmlVersion::Implicit1_0)?.trim().to_string();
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

/// 解析 `physical box`（所属模块：`ofd_to_pdf`）。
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

/// 解析 `document xml`（所属模块：`ofd_to_pdf`）。
fn parse_document_xml(
    doc_xml: &str,
    options: &OfdToPdfOptions,
) -> Result<ParsedDocumentMeta, ConvertError> {
    let mut reader = Reader::from_str(doc_xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut in_physical_box = false;
    let mut in_res_node = false;
    let mut default_box = (options.default_page_width_mm, options.default_page_height_mm);
    let mut page_locs = Vec::new();
    let mut template_locs = HashMap::new();
    let mut res_locs = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = e.name();
                if local_name_matches(name.as_ref(), b"PhysicalBox") {
                    in_physical_box = true;
                } else if local_name_matches(name.as_ref(), b"DocumentRes")
                    || local_name_matches(name.as_ref(), b"PublicRes")
                {
                    in_res_node = true;
                } else if local_name_matches(name.as_ref(), b"Page") {
                    extract_page_base_loc(&e, &mut page_locs);
                } else if local_name_matches(name.as_ref(), b"TemplatePage") {
                    extract_template_page(&e, &mut template_locs);
                }
            }
            Ok(Event::Empty(e)) => {
                let name = e.name();
                if local_name_matches(name.as_ref(), b"Page") {
                    extract_page_base_loc(&e, &mut page_locs);
                } else if local_name_matches(name.as_ref(), b"TemplatePage") {
                    extract_template_page(&e, &mut template_locs);
                }
            }
            Ok(Event::Text(e)) => {
                if in_physical_box {
                    let text = e.xml_content(quick_xml::XmlVersion::Implicit1_0)?;
                    if let Some(dims) = parse_physical_box(&text) {
                        default_box = dims;
                    }
                } else if in_res_node {
                    let text = e.xml_content(quick_xml::XmlVersion::Implicit1_0)?.trim().to_string();
                    if !text.is_empty() {
                        res_locs.push(text);
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = e.name();
                if local_name_matches(name.as_ref(), b"PhysicalBox") {
                    in_physical_box = false;
                } else if local_name_matches(name.as_ref(), b"DocumentRes")
                    || local_name_matches(name.as_ref(), b"PublicRes")
                {
                    in_res_node = false;
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(ConvertError::XmlError(e)),
            _ => {}
        }
        buf.clear();
    }

    Ok(ParsedDocumentMeta {
        default_box,
        page_locs,
        template_locs,
        res_locs,
    })
}

/// 解析 `res multimedia`（所属模块：`ofd_to_pdf`）。
fn parse_res_multimedia(res_xml: &str) -> (String, Vec<(String, String)>) {
    let mut reader = Reader::from_str(res_xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut base_loc = String::new();
    let mut entries = Vec::new();
    let mut cur_id: Option<String> = None;
    let mut in_media_file = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = e.name();
                if local_name_matches(name.as_ref(), b"Res") {
                    for attr in e.attributes().flatten() {
                        if local_name_matches(attr.key.as_ref(), b"BaseLoc") {
                            if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                                base_loc = v.trim().to_string();
                            }
                        }
                    }
                } else if local_name_matches(name.as_ref(), b"MultiMedia") {
                    cur_id = None;
                    for attr in e.attributes().flatten() {
                        if local_name_matches(attr.key.as_ref(), b"ID") {
                            if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                                cur_id = Some(v.trim().to_string());
                            }
                        }
                    }
                } else if local_name_matches(name.as_ref(), b"MediaFile") {
                    in_media_file = true;
                }
            }
            Ok(Event::Text(e)) if in_media_file => {
                if let (Some(id), Ok(file)) = (cur_id.as_ref(), e.xml_content(quick_xml::XmlVersion::Implicit1_0)) {
                    let f = file.trim().to_string();
                    if !f.is_empty() {
                        entries.push((id.clone(), f));
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = e.name();
                if local_name_matches(name.as_ref(), b"MediaFile") {
                    in_media_file = false;
                } else if local_name_matches(name.as_ref(), b"MultiMedia") {
                    cur_id = None;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    (base_loc, entries)
}

/// 提取 `page base loc`（所属模块：`ofd_to_pdf`）。
fn extract_page_base_loc(e: &quick_xml::events::BytesStart<'_>, page_locs: &mut Vec<String>) {
    for attr in e.attributes().flatten() {
        if local_name_matches(attr.key.as_ref(), b"BaseLoc") {
            if let Ok(val) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                let loc = val.trim().to_string();
                if !loc.is_empty() {
                    page_locs.push(loc);
                }
            }
        }
    }
}

/// 提取 `template page`（所属模块：`ofd_to_pdf`）。
fn extract_template_page(
    e: &quick_xml::events::BytesStart<'_>,
    templates: &mut HashMap<String, String>,
) {
    let mut id = String::new();
    let mut loc = String::new();
    for attr in e.attributes().flatten() {
        if local_name_matches(attr.key.as_ref(), b"ID") {
            if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                id = v.trim().to_string();
            }
        } else if local_name_matches(attr.key.as_ref(), b"BaseLoc") {
            if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                loc = v.trim().to_string();
            }
        }
    }
    if !id.is_empty() && !loc.is_empty() {
        templates.insert(id, loc);
    }
}

/// 解析 `rgb attr`（所属模块：`ofd_to_pdf`）。
fn parse_rgb_attr(val: &str) -> Option<(f32, f32, f32)> {
    let nums: Vec<f32> = val
        .split_whitespace()
        .filter_map(|s| s.parse::<f32>().ok())
        .collect();
    if nums.len() >= 3 {
        Some((
            (nums[0] / 255.0).clamp(0.0, 1.0),
            (nums[1] / 255.0).clamp(0.0, 1.0),
            (nums[2] / 255.0).clamp(0.0, 1.0),
        ))
    } else {
        None
    }
}

/// 解析 `page content xml`（所属模块：`ofd_to_pdf`）。
#[allow(clippy::type_complexity)]
fn parse_page_content_xml(
    page_xml: &str,
    default_box: (f32, f32),
    options: &OfdToPdfOptions,
) -> Result<
    (
        f32,
        f32,
        Vec<String>,
        Vec<OfdTextBlock>,
        Vec<OfdImageBlock>,
        Vec<OfdPathBlock>,
    ),
    ConvertError,
> {
    let mut reader = Reader::from_str(page_xml);
    reader.config_mut().trim_text(false);
    let mut buf = Vec::new();

    let (mut page_w, mut page_h) = default_box;
    let mut template_ids = Vec::new();
    let mut in_physical_box = false;
    let mut in_text_code = false;
    let mut in_path_obj = false;
    let mut in_abbr_data = false;

    let mut cur_obj_x = 15.0_f32;
    let mut cur_obj_y = 20.0_f32;
    let mut cur_font_size_pt = options.default_font_size_pt;
    let mut cur_text_rgb = (0.0_f32, 0.0_f32, 0.0_f32);
    let mut cur_code_x = 0.0_f32;
    let mut cur_code_y = 0.0_f32;
    let mut cur_text = String::new();

    let mut cur_path_x = 0.0_f32;
    let mut cur_path_y = 0.0_f32;
    let mut cur_path_lw = 0.35_f32;
    let mut cur_path_rgb = (0.0_f32, 0.0_f32, 0.0_f32);
    let mut cur_abbr = String::new();

    let mut text_blocks = Vec::new();
    let mut image_blocks = Vec::new();
    let mut path_blocks = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Empty(e)) => {
                let name = e.name();
                if local_name_matches(name.as_ref(), b"Template") {
                    for attr in e.attributes().flatten() {
                        if local_name_matches(attr.key.as_ref(), b"TemplateID") {
                            if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                                template_ids.push(v.trim().to_string());
                            }
                        }
                    }
                } else if local_name_matches(name.as_ref(), b"ImageObject") {
                    if let Some(img) = parse_image_object_attrs(&e) {
                        image_blocks.push(img);
                    }
                } else if local_name_matches(name.as_ref(), b"FillColor") && !in_path_obj {
                    for attr in e.attributes().flatten() {
                        if local_name_matches(attr.key.as_ref(), b"Value") {
                            if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                                if let Some(rgb) = parse_rgb_attr(&v) {
                                    cur_text_rgb = rgb;
                                }
                            }
                        }
                    }
                } else if local_name_matches(name.as_ref(), b"StrokeColor") && in_path_obj {
                    for attr in e.attributes().flatten() {
                        if local_name_matches(attr.key.as_ref(), b"Value") {
                            if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                                if let Some(rgb) = parse_rgb_attr(&v) {
                                    cur_path_rgb = rgb;
                                }
                            }
                        }
                    }
                }
            }
            Ok(Event::Start(e)) => {
                let name = e.name();
                if local_name_matches(name.as_ref(), b"PhysicalBox") {
                    in_physical_box = true;
                } else if local_name_matches(name.as_ref(), b"Template") {
                    for attr in e.attributes().flatten() {
                        if local_name_matches(attr.key.as_ref(), b"TemplateID") {
                            if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                                template_ids.push(v.trim().to_string());
                            }
                        }
                    }
                } else if local_name_matches(name.as_ref(), b"ImageObject") {
                    if let Some(img) = parse_image_object_attrs(&e) {
                        image_blocks.push(img);
                    }
                } else if local_name_matches(name.as_ref(), b"PathObject") {
                    in_path_obj = true;
                    cur_path_x = 0.0;
                    cur_path_y = 0.0;
                    cur_path_lw = 0.35;
                    cur_path_rgb = (0.0, 0.0, 0.0);
                    cur_abbr.clear();
                    for attr in e.attributes().flatten() {
                        if local_name_matches(attr.key.as_ref(), b"Boundary") {
                            if let Ok(val) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                                let nums: Vec<f32> = val
                                    .split_whitespace()
                                    .filter_map(|s| s.parse::<f32>().ok())
                                    .collect();
                                if nums.len() >= 2 {
                                    cur_path_x = nums[0];
                                    cur_path_y = nums[1];
                                }
                            }
                        } else if local_name_matches(attr.key.as_ref(), b"LineWidth") {
                            if let Ok(val) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                                if let Ok(lw) = val.trim().parse::<f32>() {
                                    cur_path_lw = lw.clamp(0.1, 4.0);
                                }
                            }
                        }
                    }
                } else if local_name_matches(name.as_ref(), b"AbbreviatedData") && in_path_obj {
                    in_abbr_data = true;
                    cur_abbr.clear();
                } else if local_name_matches(name.as_ref(), b"TextObject") {
                    cur_obj_x = 15.0;
                    cur_obj_y = 20.0;
                    cur_font_size_pt = options.default_font_size_pt;
                    cur_text_rgb = (0.0, 0.0, 0.0);
                    for attr in e.attributes().flatten() {
                        if local_name_matches(attr.key.as_ref(), b"Boundary") {
                            if let Ok(val) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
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
                            if let Ok(val) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                                if let Ok(mm_size) = val.trim().parse::<f32>() {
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
                            if let Ok(val) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                                cur_code_x = val.trim().parse::<f32>().unwrap_or(0.0);
                            }
                        } else if local_name_matches(attr.key.as_ref(), b"Y") {
                            if let Ok(val) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                                cur_code_y = val.trim().parse::<f32>().unwrap_or(0.0);
                            }
                        }
                    }
                }
            }
            Ok(Event::Text(e)) => {
                if in_physical_box {
                    if let Ok(text) = e.xml_content(quick_xml::XmlVersion::Implicit1_0) {
                        if let Some((w, h)) = parse_physical_box(&text) {
                            page_w = w;
                            page_h = h;
                        }
                    }
                } else if in_text_code {
                    if let Ok(text) = e.xml_content(quick_xml::XmlVersion::Implicit1_0) {
                        cur_text.push_str(&text);
                    }
                } else if in_abbr_data {
                    if let Ok(text) = e.xml_content(quick_xml::XmlVersion::Implicit1_0) {
                        cur_abbr.push_str(&text);
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = e.name();
                if local_name_matches(name.as_ref(), b"PhysicalBox") {
                    in_physical_box = false;
                } else if local_name_matches(name.as_ref(), b"AbbreviatedData") {
                    in_abbr_data = false;
                } else if local_name_matches(name.as_ref(), b"PathObject") {
                    in_path_obj = false;
                    let trimmed = cur_abbr.trim();
                    if !trimmed.is_empty() {
                        path_blocks.push(OfdPathBlock {
                            x_mm: cur_path_x,
                            y_mm: cur_path_y,
                            line_width_mm: cur_path_lw,
                            rgb: cur_path_rgb,
                            abbreviated_data: trimmed.to_string(),
                        });
                    }
                    cur_abbr.clear();
                } else if local_name_matches(name.as_ref(), b"TextCode") {
                    in_text_code = false;
                    let trimmed = cur_text.trim();
                    if !trimmed.is_empty() {
                        text_blocks.push(OfdTextBlock {
                            x_mm: cur_obj_x + cur_code_x,
                            y_mm: cur_obj_y + cur_code_y,
                            font_size_pt: cur_font_size_pt,
                            text: trimmed.to_string(),
                            rgb: cur_text_rgb,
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

    Ok((
        page_w,
        page_h,
        template_ids,
        text_blocks,
        image_blocks,
        path_blocks,
    ))
}

/// 解析 `image object attrs`（所属模块：`ofd_to_pdf`）。
fn parse_image_object_attrs(e: &quick_xml::events::BytesStart<'_>) -> Option<OfdImageBlock> {
    let mut res_id = String::new();
    let mut boundary: Option<(f32, f32, f32, f32)> = None;
    for attr in e.attributes().flatten() {
        if local_name_matches(attr.key.as_ref(), b"ResourceID") {
            if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                res_id = v.trim().to_string();
            }
        } else if local_name_matches(attr.key.as_ref(), b"Boundary") {
            if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                let nums: Vec<f32> = v
                    .split_whitespace()
                    .filter_map(|s| s.parse::<f32>().ok())
                    .collect();
                if nums.len() >= 4 && nums[2] > 0.0 && nums[3] > 0.0 {
                    boundary = Some((nums[0], nums[1], nums[2], nums[3]));
                }
            }
        }
    }
    let (x_mm, y_mm, w_mm, h_mm) = boundary?;
    if res_id.is_empty() {
        return None;
    }
    Some(OfdImageBlock {
        x_mm,
        y_mm,
        w_mm,
        h_mm,
        resource_id: res_id,
    })
}

/// 渲染 `ofd path ops`（所属模块：`ofd_to_pdf`）。
fn render_ofd_path_ops(path: &OfdPathBlock, page_h_pt: f32) -> String {
    let tokens: Vec<&str> = path.abbreviated_data.split_whitespace().collect();
    let mut ops = String::new();
    let mut i = 0;
    let mut has_draw = false;
    let ox = path.x_mm;
    let oy = path.y_mm;

    let to_pdf = |mx: f32, my: f32| -> (f32, f32) {
        ((ox + mx) * MM_TO_PT, page_h_pt - (oy + my) * MM_TO_PT)
    };

    while i < tokens.len() {
        match tokens[i] {
            "M" | "S" if i + 2 < tokens.len() => {
                if let (Ok(x), Ok(y)) = (tokens[i + 1].parse::<f32>(), tokens[i + 2].parse::<f32>()) {
                    let (px, py) = to_pdf(x, y);
                    ops.push_str(&format!("{px:.2} {py:.2} m\n"));
                    has_draw = true;
                }
                i += 3;
            }
            "L" if i + 2 < tokens.len() => {
                if let (Ok(x), Ok(y)) = (tokens[i + 1].parse::<f32>(), tokens[i + 2].parse::<f32>()) {
                    let (px, py) = to_pdf(x, y);
                    ops.push_str(&format!("{px:.2} {py:.2} l\n"));
                    has_draw = true;
                }
                i += 3;
            }
            "B" if i + 6 < tokens.len() => {
                if let (Ok(x1), Ok(y1), Ok(x2), Ok(y2), Ok(x3), Ok(y3)) = (
                    tokens[i + 1].parse::<f32>(),
                    tokens[i + 2].parse::<f32>(),
                    tokens[i + 3].parse::<f32>(),
                    tokens[i + 4].parse::<f32>(),
                    tokens[i + 5].parse::<f32>(),
                    tokens[i + 6].parse::<f32>(),
                ) {
                    let (p1x, p1y) = to_pdf(x1, y1);
                    let (p2x, p2y) = to_pdf(x2, y2);
                    let (p3x, p3y) = to_pdf(x3, y3);
                    ops.push_str(&format!(
                        "{p1x:.2} {p1y:.2} {p2x:.2} {p2y:.2} {p3x:.2} {p3y:.2} c\n"
                    ));
                    has_draw = true;
                }
                i += 7;
            }
            "C" => {
                ops.push_str("h\n");
                i += 1;
            }
            _ => i += 1,
        }
    }

    if !has_draw {
        return String::new();
    }
    let lw_pt = (path.line_width_mm * MM_TO_PT).max(0.4);
    let (r, g, b) = path.rgb;
    format!("q\n{r:.3} {g:.3} {b:.3} RG\n{lw_pt:.2} w\n{ops}S\nQ\n")
}

/// 添加 `ofd image to pdf`（所属模块：`ofd_to_pdf`）。
fn add_ofd_image_to_pdf(doc: &mut Document, raw_bytes: &[u8]) -> Option<ObjectId> {
    let img = image::load_from_memory(raw_bytes).ok()?;
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let rgba = img.to_rgba8();
    let mut rgb = Vec::with_capacity((w as usize) * (h as usize) * 3);
    for px in rgba.pixels() {
        let [r, g, b, a] = px.0;
        let alpha = a as u16;
        let inv = 255 - alpha;
        rgb.push(((r as u16 * alpha + 255 * inv) / 255) as u8);
        rgb.push(((g as u16 * alpha + 255 * inv) / 255) as u8);
        rgb.push(((b as u16 * alpha + 255 * inv) / 255) as u8);
    }
    let stream = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => w as i64,
            "Height" => h as i64,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        rgb,
    );
    Some(doc.add_object(stream))
}

/// 写入 `pdf from ofd pages`（所属模块：`ofd_to_pdf`）。
fn write_pdf_from_ofd_pages(
    output: &Path,
    pages: &[OfdPageData],
    media_map: &HashMap<String, Vec<u8>>,
) -> Result<(), ConvertError> {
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

    // Register decoded OFD MultiMedia images as PDF Image XObjects
    let mut xobj_dict = lopdf::Dictionary::new();
    let mut res_id_to_im_name: HashMap<String, String> = HashMap::new();
    for (idx, (res_id, bytes)) in media_map.iter().enumerate() {
        if let Some(obj_id) = add_ofd_image_to_pdf(&mut doc, bytes) {
            let im_name = format!("Im{}", idx + 1);
            xobj_dict.set(im_name.as_bytes(), Object::Reference(obj_id));
            res_id_to_im_name.insert(res_id.clone(), im_name);
        }
    }

    let mut res_dict = dictionary! {
        "Font" => dictionary! {
            "F1" => font_ascii_id,
            "F2" => font_cjk_id,
        },
    };
    if !xobj_dict.is_empty() {
        res_dict.set("XObject", Object::Dictionary(xobj_dict));
    }
    let resources_id = doc.add_object(res_dict);

    let mut kids = Vec::with_capacity(pages.len());
    for page in pages {
        let width_pt = page.width_mm * MM_TO_PT;
        let height_pt = page.height_mm * MM_TO_PT;

        let mut content = String::new();

        // 1. 矢量表格线条与边框（PathObject）
        for pblock in &page.path_blocks {
            content.push_str(&render_ofd_path_ops(pblock, height_pt));
        }

        // 2. 内嵌图片/二维码/电子印章（ImageObject）
        for iblock in &page.image_blocks {
            if let Some(im_name) = res_id_to_im_name.get(&iblock.resource_id) {
                let x_pt = iblock.x_mm * MM_TO_PT;
                let w_pt = iblock.w_mm * MM_TO_PT;
                let h_pt = iblock.h_mm * MM_TO_PT;
                let y_pt = height_pt - (iblock.y_mm + iblock.h_mm) * MM_TO_PT;
                content.push_str(&format!(
                    "q\n{w_pt:.2} 0 0 {h_pt:.2} {x_pt:.2} {y_pt:.2} cm\n/{im_name} Do\nQ\n"
                ));
            }
        }

        // 3. 文本块（TextObject，支持中文 Type0 CIDFont 与 RGB 颜色）
        for block in &page.text_blocks {
            let x_pt = (block.x_mm * MM_TO_PT).clamp(0.0, width_pt);
            let y_pt = (height_pt - block.y_mm * MM_TO_PT).clamp(12.0, height_pt - 12.0);
            let (font_ref, encoded) = if block.text.is_ascii() {
                ("/F1", encode_pdf_literal_or_hex(&block.text))
            } else {
                ("/F2", encode_pdf_utf16be_hex(&block.text))
            };
            let (r, g, b) = block.rgb;
            content.push_str(&format!(
                "BT\n{r:.3} {g:.3} {b:.3} rg\n{} {:.2} Tf\n1 0 0 1 {:.2} {:.2} Tm\n{} Tj\nET\n",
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
    use std::io::{Cursor, Write};
    use image::codecs::png::PngEncoder;
    use image::{ColorType, ImageEncoder};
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
    <ofd:DocumentRes>DocumentRes.xml</ofd:DocumentRes>
    <ofd:TemplatePage ID="100" BaseLoc="Tpls/Tpl_0/Content.xml"/>
  </ofd:CommonData>
  <ofd:Pages>
    <ofd:Page ID="1" BaseLoc="Pages/Page_0/Content.xml"/>
    <ofd:Page ID="2" BaseLoc="Pages/Page_1/Content.xml"/>
  </ofd:Pages>
</ofd:Document>"#;

        let doc_res_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ofd:Res xmlns:ofd="http://www.ofdspec.org/2016" BaseLoc="Res">
  <ofd:MultiMedias>
    <ofd:MultiMedia ID="50" Type="Image" Format="PNG">
      <ofd:MediaFile>seal.png</ofd:MediaFile>
    </ofd:MultiMedia>
  </ofd:MultiMedias>
</ofd:Res>"#;

        let tpl0_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ofd:Page xmlns:ofd="http://www.ofdspec.org/2016">
  <ofd:Content>
    <ofd:Layer ID="1">
      <ofd:PathObject ID="2" Boundary="10 10 190 80" LineWidth="0.4">
        <ofd:StrokeColor Value="180 40 40"/>
        <ofd:AbbreviatedData>M 0 0 L 190 0 L 190 80 L 0 80 C</ofd:AbbreviatedData>
      </ofd:PathObject>
    </ofd:Layer>
  </ofd:Content>
</ofd:Page>"#;

        let page0_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ofd:Page xmlns:ofd="http://www.ofdspec.org/2016">
  <ofd:Template TemplateID="100" ZOrder="Background"/>
  <ofd:Content>
    <ofd:Layer ID="10">
      <ofd:ImageObject ID="15" Boundary="150 15 24 24" ResourceID="50"/>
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

        // 4x4 red seal PNG
        let mut png_bytes = Vec::new();
        let rgb = vec![220u8, 38, 38].repeat(16);
        PngEncoder::new(Cursor::new(&mut png_bytes))
            .write_image(&rgb, 4, 4, ColorType::Rgb8.into())
            .unwrap();

        zip.start_file("OFD.xml", opts).unwrap();
        zip.write_all(ofd_xml.as_bytes()).unwrap();
        zip.start_file("Doc_0/Document.xml", opts).unwrap();
        zip.write_all(document_xml.as_bytes()).unwrap();
        zip.start_file("Doc_0/DocumentRes.xml", opts).unwrap();
        zip.write_all(doc_res_xml.as_bytes()).unwrap();
        zip.start_file("Doc_0/Res/seal.png", opts).unwrap();
        zip.write_all(&png_bytes).unwrap();
        zip.start_file("Doc_0/Tpls/Tpl_0/Content.xml", opts).unwrap();
        zip.write_all(tpl0_xml.as_bytes()).unwrap();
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

        let raw = std::fs::read(&pdf_path).unwrap();
        assert!(raw.starts_with(b"%PDF-"));

        let doc = Document::load(&pdf_path).unwrap();
        assert_eq!(doc.get_pages().len(), 2);

        // Verify Image XObject and PathObject vector strokes are present in page 1
        let p1_id = doc.get_pages()[&1];
        let p1_content = String::from_utf8_lossy(&doc.get_page_content(p1_id)).into_owned();
        assert!(p1_content.contains("/Im1 Do"), "missing embedded OFD ImageObject");
        assert!(p1_content.contains(" S\n") || p1_content.contains("\nS\n"), "missing OFD PathObject stroke");

        let pages = extract_pdf_pages(&pdf_path).unwrap();
        assert!(pages[0].text.contains("OFD Receipt #2026-001"));
        assert!(pages[0].text.contains("电子发票测试内容"));
        assert!(pages[1].text.contains("Page Two Summary"));
    }
}
