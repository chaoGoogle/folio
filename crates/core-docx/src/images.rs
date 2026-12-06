use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::xml_utils::{remove_relationships, strip_xml_elements, DocxArchive};

/// Metadata about an extracted image from `word/media/*`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedImage {
    pub zip_path: String,
    pub output_path: PathBuf,
    pub size_bytes: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// Summary report returned by `remove_docx_images`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoveImagesReport {
    pub removed_media_files: Vec<String>,
    pub removed_drawing_nodes: usize,
    pub removed_relationships: usize,
}

/// Extracts all images under `word/media/*` from a `.docx` file into `output_dir`.
/// 提取 `docx images`（所属模块：`images`）。
pub fn extract_docx_images(input: &Path, output_dir: &Path) -> Result<Vec<ExtractedImage>> {
    let archive = DocxArchive::read_from_path(input)?;
    fs::create_dir_all(output_dir)?;

    let mut extracted = Vec::new();
    for (name, data) in archive.entries() {
        if !name.starts_with("word/media/") || data.is_empty() {
            continue;
        }
        let raw_filename = Path::new(name)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("image.bin");
        // Sanitize filename to prevent path traversal
        let safe_name: String = raw_filename
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect();

        let out_path = output_dir.join(&safe_name);
        fs::write(&out_path, data)?;

        let (width, height) = image::load_from_memory(data)
            .map(|img| (Some(img.width()), Some(img.height())))
            .unwrap_or((None, None));

        extracted.push(ExtractedImage {
            zip_path: name.clone(),
            output_path: out_path,
            size_bytes: data.len() as u64,
            width,
            height,
        });
    }

    Ok(extracted)
}

/// Removes all embedded images (`word/media/*`), their relationships, and `<w:drawing>` / `<w:pict>`
/// elements from a `.docx` file so the resulting document opens cleanly without broken references.
/// 移除 `docx images`（所属模块：`images`）。
pub fn remove_docx_images(input: &Path, output: &Path) -> Result<RemoveImagesReport> {
    let mut archive = DocxArchive::read_from_path(input)?;

    let media_files: Vec<String> = archive
        .entry_names()
        .into_iter()
        .filter(|name| name.starts_with("word/media/"))
        .collect();

    for media in &media_files {
        archive.remove(media);
    }

    let mut removed_relationships = 0;
    let rels_parts: Vec<String> = archive
        .entry_names()
        .into_iter()
        .filter(|name| name.starts_with("word/_rels/") && name.ends_with(".rels"))
        .collect();

    for rels_part in rels_parts {
        if let Some(rels_xml) = archive.get(&rels_part) {
            let (cleaned, removed_ids) = remove_relationships(rels_xml, |rel_type, target| {
                rel_type.to_ascii_lowercase().ends_with("/image")
                    || target.starts_with("media/")
                    || target.starts_with("../media/")
                    || target.starts_with("/word/media/")
            })?;
            removed_relationships += removed_ids.len();
            archive.set(rels_part, cleaned);
        }
    }

    let mut removed_drawing_nodes = 0;
    let xml_parts: Vec<String> = archive
        .entry_names()
        .into_iter()
        .filter(|name| {
            name == "word/document.xml"
                || ((name.starts_with("word/header") || name.starts_with("word/footer"))
                    && name.ends_with(".xml"))
        })
        .collect();

    for xml_part in xml_parts {
        if let Some(xml_bytes) = archive.get(&xml_part) {
            let (cleaned, count) = strip_xml_elements(xml_bytes, &[b"drawing", b"pict"])?;
            if count > 0 {
                removed_drawing_nodes += count;
                archive.set(xml_part, cleaned);
            }
        }
    }

    archive.write_to_path(output)?;

    Ok(RemoveImagesReport {
        removed_media_files: media_files,
        removed_drawing_nodes,
        removed_relationships,
    })
}
