use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};

use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, Writer};
use serde::{Deserialize, Serialize};

use crate::error::{DocxError, Result};
use crate::xml_utils::{ensure_content_type_default, local_name, DocxArchive};

/// Options controlling `merge_docx`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeOptions {
    /// Insert a page break between merged documents.
    pub insert_page_break: bool,
}

impl Default for MergeOptions {
    /// 返回 `merge` 结构的默认配置实例。
    fn default() -> Self {
        Self {
            insert_page_break: true,
        }
    }
}

/// Summary report returned by `merge_docx`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeReport {
    pub merged_documents: usize,
    pub remapped_media_files: usize,
}

const PAGE_BREAK_XML: &[u8] =
    br#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#;

/// Merges multiple `.docx` files into a single valid `.docx` file.
/// Uses the first input as the base template, appends subsequent `<w:body>` contents
/// (excluding trailing `<w:sectPr>`), and remaps embedded media filenames and `rId` references.
/// 合并 `docx`（所属模块：`merge`）。
pub fn merge_docx(
    inputs: &[PathBuf],
    output: &Path,
    options: &MergeOptions,
) -> Result<MergeReport> {
    if inputs.is_empty() {
        return Err(DocxError::InvalidInput(
            "at least one input docx is required for merge".to_string(),
        ));
    }

    let mut base = DocxArchive::read_from_path(&inputs[0])?;
    if inputs.len() == 1 {
        base.write_to_path(output)?;
        return Ok(MergeReport {
            merged_documents: 1,
            remapped_media_files: 0,
        });
    }

    let mut next_rid = find_max_rid(base.get("word/_rels/document.xml.rels").unwrap_or_default()) + 1;
    let mut appended_fragments: Vec<Vec<u8>> = Vec::new();
    let mut new_rels: Vec<(String, String, String)> = Vec::new();
    let mut new_extensions: HashSet<String> = HashSet::new();
    let mut remapped_media_files = 0;

    for (doc_idx, path) in inputs.iter().enumerate().skip(1) {
        let other = DocxArchive::read_from_path(path)?;
        let other_rels = parse_relationships(
            other.get("word/_rels/document.xml.rels").unwrap_or_default(),
        )?;

        let mut rid_remap: HashMap<String, String> = HashMap::new();
        for (old_rid, (rel_type, target)) in other_rels {
            if !rel_type.to_ascii_lowercase().ends_with("/image") {
                continue;
            }
            let normalized_target = target
                .trim_start_matches('/')
                .trim_start_matches("./")
                .trim_start_matches("../");
            let src_zip_path = if normalized_target.starts_with("word/") {
                normalized_target.to_string()
            } else {
                format!("word/{normalized_target}")
            };
            if let Some(media_bytes) = other.get(&src_zip_path) {
                let basename = Path::new(&src_zip_path)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("image.bin");
                let new_rel_target = format!("media/merged_{doc_idx}_{basename}");
                let new_zip_path = format!("word/{new_rel_target}");
                let new_rid = format!("rId{next_rid}");
                next_rid += 1;

                base.set(new_zip_path, media_bytes.to_vec());
                if let Some(ext) = Path::new(basename).extension().and_then(|s| s.to_str()) {
                    new_extensions.insert(ext.to_ascii_lowercase());
                }

                rid_remap.insert(old_rid, new_rid.clone());
                new_rels.push((new_rid, rel_type, new_rel_target));
                remapped_media_files += 1;
            }
        }

        let other_doc_xml = other
            .get("word/document.xml")
            .ok_or_else(|| DocxError::InvalidDocx("missing word/document.xml".to_string()))?;

        let body_inner = extract_body_inner_xml(other_doc_xml, &rid_remap)?;
        if options.insert_page_break {
            appended_fragments.push(PAGE_BREAK_XML.to_vec());
        }
        appended_fragments.push(body_inner);
    }

    // Splice all appended fragments into base's word/document.xml before final <w:sectPr> or </w:body>
    let base_doc_xml = base
        .get("word/document.xml")
        .ok_or_else(|| DocxError::InvalidDocx("missing base word/document.xml".to_string()))?
        .to_vec();
    let merged_doc_xml = inject_fragments_into_body(&base_doc_xml, &appended_fragments)?;
    base.set("word/document.xml", merged_doc_xml);

    // Append newly allocated image relationships
    if !new_rels.is_empty() {
        let base_rels = base
            .get("word/_rels/document.xml.rels")
            .map(|b| b.to_vec())
            .unwrap_or_else(|| {
                br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"></Relationships>"#.to_vec()
            });
        let updated_rels = append_relationships(&base_rels, &new_rels)?;
        base.set("word/_rels/document.xml.rels", updated_rels);
    }

    // Ensure content types exist for any newly added image extensions
    if let Some(mut ct_xml) = base.get("[Content_Types].xml").map(|b| b.to_vec()) {
        for ext in new_extensions {
            let mime = match ext.as_str() {
                "png" => "image/png",
                "jpg" | "jpeg" => "image/jpeg",
                "gif" => "image/gif",
                "bmp" => "image/bmp",
                "webp" => "image/webp",
                _ => continue,
            };
            ct_xml = ensure_content_type_default(&ct_xml, &ext, mime)?;
        }
        base.set("[Content_Types].xml", ct_xml);
    }

    base.write_to_path(output)?;

    Ok(MergeReport {
        merged_documents: inputs.len(),
        remapped_media_files,
    })
}

/// 查找 `max rid`（所属模块：`merge`）。
fn find_max_rid(rels_xml: &[u8]) -> usize {
    let mut max_id = 0usize;
    if rels_xml.is_empty() {
        return max_id;
    }
    let mut reader = Reader::from_reader(rels_xml);
    let mut buf = Vec::new();
    while let Ok(ev) = reader.read_event_into(&mut buf) {
        match ev {
            Event::Eof => break,
            Event::Empty(ref e) | Event::Start(ref e)
                if local_name(e.name().as_ref()) == b"Relationship" =>
            {
                for attr in e.attributes().flatten() {
                    if attr.key.as_ref() == b"Id" {
                        if let Ok(val) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                            if let Some(num_str) = val.strip_prefix("rId") {
                                if let Ok(n) = num_str.parse::<usize>() {
                                    max_id = max_id.max(n);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        buf.clear();
    }
    max_id
}

/// 解析 `relationships`（所属模块：`merge`）。
fn parse_relationships(rels_xml: &[u8]) -> Result<HashMap<String, (String, String)>> {
    let mut map = HashMap::new();
    if rels_xml.is_empty() {
        return Ok(map);
    }
    let mut reader = Reader::from_reader(rels_xml);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf)? {
            Event::Eof => break,
            Event::Empty(ref e) | Event::Start(ref e)
                if local_name(e.name().as_ref()) == b"Relationship" =>
            {
                let mut id = String::new();
                let mut rel_type = String::new();
                let mut target = String::new();
                for attr in e.attributes().flatten() {
                    match attr.key.as_ref() {
                        b"Id" => id = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)?.into_owned(),
                        b"Type" => rel_type = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)?.into_owned(),
                        b"Target" => target = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)?.into_owned(),
                        _ => {}
                    }
                }
                if !id.is_empty() {
                    map.insert(id, (rel_type, target));
                }
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(map)
}

/// 提取 `body inner xml`（所属模块：`merge`）。
fn extract_body_inner_xml(
    doc_xml: &[u8],
    rid_remap: &HashMap<String, String>,
) -> Result<Vec<u8>> {
    let mut reader = Reader::from_reader(doc_xml);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Cursor::new(Vec::new()));
    let mut buf = Vec::new();

    let mut in_body = false;
    let mut body_child_depth: usize = 0;
    let mut skip_sectpr_depth: usize = 0;

    loop {
        let ev = reader.read_event_into(&mut buf)?.into_owned();
        match ev {
            Event::Eof => break,
            Event::Start(e) => {
                let lname = local_name(e.name().as_ref()).to_vec();
                if !in_body {
                    if lname == b"body" {
                        in_body = true;
                        body_child_depth = 0;
                    }
                    continue;
                }
                if skip_sectpr_depth > 0 {
                    skip_sectpr_depth += 1;
                    continue;
                }
                if body_child_depth == 0 && lname == b"sectPr" {
                    skip_sectpr_depth = 1;
                    continue;
                }
                body_child_depth += 1;
                let remapped = remap_event_rids(e, rid_remap)?;
                writer.write_event(Event::Start(remapped))?;
            }
            Event::Empty(e) => {
                if !in_body || skip_sectpr_depth > 0 {
                    continue;
                }
                let qname = e.name();
                let lname = local_name(qname.as_ref());
                if body_child_depth == 0 && lname == b"sectPr" {
                    continue;
                }
                let remapped = remap_event_rids(e, rid_remap)?;
                writer.write_event(Event::Empty(remapped))?;
            }
            Event::End(e) => {
                if !in_body {
                    continue;
                }
                if skip_sectpr_depth > 0 {
                    skip_sectpr_depth -= 1;
                    continue;
                }
                let qname = e.name();
                let lname = local_name(qname.as_ref());
                if body_child_depth == 0 && lname == b"body" {
                    in_body = false;
                    continue;
                }
                body_child_depth = body_child_depth.saturating_sub(1);
                writer.write_event(Event::End(e))?;
            }
            other => {
                if in_body && skip_sectpr_depth == 0 {
                    writer.write_event(other)?;
                }
            }
        }
        buf.clear();
    }

    Ok(writer.into_inner().into_inner())
}

/// 执行 `remap event rids` 内部处理逻辑（所属模块：`merge`）。
fn remap_event_rids(
    e: BytesStart<'static>,
    rid_remap: &HashMap<String, String>,
) -> Result<BytesStart<'static>> {
    if rid_remap.is_empty() {
        return Ok(e);
    }
    let mut rebuilt = e.to_owned();
    rebuilt.clear_attributes();
    for attr in e.attributes().flatten() {
        if matches!(attr.key.as_ref(), b"r:embed" | b"r:id" | b"r:link") {
            let val = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)?.into_owned();
            if let Some(new_id) = rid_remap.get(&val) {
                rebuilt.push_attribute((attr.key.as_ref(), new_id.as_bytes()));
            } else {
                rebuilt.push_attribute(attr);
            }
        } else {
            rebuilt.push_attribute(attr);
        }
    }
    Ok(rebuilt)
}

/// 执行 `inject fragments into body` 内部处理逻辑（所属模块：`merge`）。
fn inject_fragments_into_body(doc_xml: &[u8], fragments: &[Vec<u8>]) -> Result<Vec<u8>> {
    let mut doc_str = String::from_utf8(doc_xml.to_vec())?;
    let combined: String = fragments
        .iter()
        .map(|f| String::from_utf8_lossy(f))
        .collect::<Vec<_>>()
        .join("");

    // Insert right before the final <w:sectPr inside </w:body>, or before </w:body> if none exists.
    let body_end = match doc_str.rfind("</w:body>") {
        Some(pos) => pos,
        // 自闭合 <w:body/>（空 body）：展开为成对标签并注入 fragments，避免直接报错。
        None => match doc_str.rfind("<w:body/>") {
            Some(sc) => {
                let tag_end = sc + "<w:body/>".len();
                let mut out = String::with_capacity(doc_str.len() + combined.len() + 24);
                out.push_str(&doc_str[..sc]);
                out.push_str("<w:body>");
                out.push_str(&combined);
                out.push_str("</w:body>");
                out.push_str(&doc_str[tag_end..]);
                return Ok(out.into_bytes());
            }
            None => {
                return Err(DocxError::InvalidDocx("missing </w:body> closing tag".to_string()));
            }
        },
    };

    let before_body_end = doc_str[..body_end].trim_end();
    let insert_pos = if before_body_end.ends_with("</w:sectPr>") || before_body_end.ends_with("/>") {
        match before_body_end.rfind("<w:sectPr") {
            Some(sect_pos) => {
                // Ensure this <w:sectPr is NOT nested inside </w:pPr>
                let tail = &before_body_end[sect_pos..];
                if tail.ends_with("</w:sectPr>") || (tail.ends_with("/>") && !tail.contains("</")) {
                    sect_pos
                } else {
                    body_end
                }
            }
            None => body_end,
        }
    } else {
        body_end
    };

    doc_str.insert_str(insert_pos, &combined);
    Ok(doc_str.into_bytes())
}

/// 追加 `relationships`（所属模块：`merge`）。
fn append_relationships(
    rels_xml: &[u8],
    new_rels: &[(String, String, String)],
) -> Result<Vec<u8>> {
    let mut xml_str = String::from_utf8(rels_xml.to_vec())?;

    let mut addition = String::new();
    for (id, rel_type, target) in new_rels {
        addition.push_str(&format!(
            r#"<Relationship Id="{id}" Type="{rel_type}" Target="{target}"/>"#
        ));
    }

    let close_pos = match xml_str.rfind("</Relationships>") {
        Some(pos) => pos,
        // 自闭合 <Relationships .../>（无子关系）：把 "/>" 替换为 ">" + 新关系 + 闭合标签。
        None => match xml_str.rfind("<Relationships") {
            Some(open) => {
                let Some(rel) = xml_str[open..].find("/>") else {
                    return Err(DocxError::InvalidDocx(
                        "missing </Relationships> tag".to_string(),
                    ));
                };
                let slash_at = open + rel;
                xml_str.replace_range(
                    slash_at..slash_at + 2,
                    &format!(">{addition}</Relationships>"),
                );
                return Ok(xml_str.into_bytes());
            }
            None => {
                return Err(DocxError::InvalidDocx("missing </Relationships> tag".to_string()));
            }
        },
    };

    xml_str.insert_str(close_pos, &addition);
    Ok(xml_str.into_bytes())
}
