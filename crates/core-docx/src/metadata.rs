use std::io::Cursor;
use std::path::Path;

use quick_xml::events::{BytesText, Event};
use quick_xml::{Reader, Writer};
use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::xml_utils::{
    local_name, remove_content_type_overrides, remove_relationships, strip_xml_elements,
    DocxArchive,
};

/// Options for cleaning metadata and comments from a `.docx` file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanMetadataOptions {
    /// Scrub author, modifier, title, subject, keywords, dates, and revision in `docProps/core.xml`.
    pub clean_core_props: bool,
    /// Scrub company, manager, and template fields in `docProps/app.xml`.
    pub clean_app_props: bool,
    /// Remove `word/comments*.xml`, related `.rels` / `[Content_Types].xml` entries, and comment markers in `word/document.xml`.
    pub remove_comments: bool,
}

impl Default for CleanMetadataOptions {
    /// 返回 `metadata` 结构的默认配置实例。
    fn default() -> Self {
        Self {
            clean_core_props: true,
            clean_app_props: true,
            remove_comments: true,
        }
    }
}

/// Summary report returned by `clean_docx_metadata`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanMetadataReport {
    pub scrubbed_core_fields: usize,
    pub scrubbed_app_fields: usize,
    pub removed_comment_files: Vec<String>,
    pub removed_comment_markers: usize,
}

const CORE_TEXT_FIELDS: &[&[u8]] = &[
    b"creator",
    b"lastModifiedBy",
    b"title",
    b"subject",
    b"description",
    b"keywords",
    b"category",
];

/// Typed W3CDTF date / integer elements in `docProps/core.xml` that MUST be removed as whole
/// elements (never left empty, which causes Microsoft Word to report corrupt `core.xml`).
const CORE_TYPED_ELEMENTS_TO_STRIP: &[&[u8]] = &[
    b"lastPrinted",
    b"revision",
    b"created",
    b"modified",
];

const APP_SENSITIVE_FIELDS: &[&[u8]] = &[b"Company", b"Manager", b"Template"];

/// Cleans sensitive author/document metadata (`docProps/core.xml`, `docProps/app.xml`)
/// and strips comments (`word/comments*.xml` and document comment markers).
/// 清理 `docx metadata`（所属模块：`metadata`）。
pub fn clean_docx_metadata(
    input: &Path,
    output: &Path,
    options: &CleanMetadataOptions,
) -> Result<CleanMetadataReport> {
    let mut archive = DocxArchive::read_from_path(input)?;
    let mut scrubbed_core_fields = 0;
    let mut scrubbed_app_fields = 0;
    let mut removed_comment_files = Vec::new();
    let mut removed_comment_markers = 0;

    if options.clean_core_props {
        if let Some(core_xml) = archive.get("docProps/core.xml") {
            let (text_cleaned, text_count) = clear_xml_element_texts(core_xml, CORE_TEXT_FIELDS)?;
            let (fully_cleaned, stripped_count) =
                strip_xml_elements(&text_cleaned, CORE_TYPED_ELEMENTS_TO_STRIP)?;
            scrubbed_core_fields = text_count + stripped_count;
            archive.set("docProps/core.xml", fully_cleaned);
        }
    }

    if options.clean_app_props {
        if let Some(app_xml) = archive.get("docProps/app.xml") {
            let (cleaned, count) = clear_xml_element_texts(app_xml, APP_SENSITIVE_FIELDS)?;
            scrubbed_app_fields = count;
            archive.set("docProps/app.xml", cleaned);
        }
    }

    if options.remove_comments {
        let comment_parts: Vec<String> = archive
            .entry_names()
            .into_iter()
            .filter(|name| {
                name.starts_with("word/comments") && name.ends_with(".xml")
            })
            .collect();

        for part in comment_parts {
            if archive.remove(&part) {
                removed_comment_files.push(part);
            }
        }

        // Remove comment relationships from word/_rels/document.xml.rels
        if let Some(rels_xml) = archive.get("word/_rels/document.xml.rels") {
            let (cleaned_rels, _) = remove_relationships(rels_xml, |rel_type, target| {
                rel_type.to_ascii_lowercase().contains("comments")
                    || target.to_ascii_lowercase().contains("comments")
            })?;
            archive.set("word/_rels/document.xml.rels", cleaned_rels);
        }

        // Remove comment overrides from [Content_Types].xml
        if let Some(ct_xml) = archive.get("[Content_Types].xml") {
            let cleaned_ct = remove_content_type_overrides(ct_xml, |part_name| {
                part_name.to_ascii_lowercase().contains("/word/comments")
            })?;
            archive.set("[Content_Types].xml", cleaned_ct);
        }

        // Strip comment markers in word/document.xml
        if let Some(doc_xml) = archive.get("word/document.xml") {
            let (cleaned_doc, count) = strip_xml_elements(
                doc_xml,
                &[b"commentRangeStart", b"commentRangeEnd", b"commentReference"],
            )?;
            removed_comment_markers = count;
            archive.set("word/document.xml", cleaned_doc);
        }
    }

    archive.write_to_path(output)?;

    Ok(CleanMetadataReport {
        scrubbed_core_fields,
        scrubbed_app_fields,
        removed_comment_files,
        removed_comment_markers,
    })
}

/// 清空 `xml element texts`（所属模块：`metadata`）。
fn clear_xml_element_texts(xml: &[u8], target_fields: &[&[u8]]) -> Result<(Vec<u8>, usize)> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Cursor::new(Vec::with_capacity(xml.len())));
    let mut buf = Vec::new();
    let mut in_target = false;
    let mut scrubbed_count = 0;

    loop {
        let ev = reader.read_event_into(&mut buf)?.into_owned();
        match &ev {
            Event::Eof => break,
            Event::Start(e) => {
                if target_fields.contains(&local_name(e.name().as_ref())) {
                    in_target = true;
                }
                writer.write_event(ev)?;
            }
            Event::Text(e) if in_target => {
                if !e.is_empty() {
                    scrubbed_count += 1;
                }
                writer.write_event(Event::Text(BytesText::new("")))?;
            }
            Event::GeneralRef(_) if in_target => {
                scrubbed_count += 1;
            }
            Event::End(e) => {
                if target_fields.contains(&local_name(e.name().as_ref())) {
                    in_target = false;
                }
                writer.write_event(ev)?;
            }
            _ => writer.write_event(ev)?,
        }
        buf.clear();
    }

    Ok((writer.into_inner().into_inner(), scrubbed_count))
}
