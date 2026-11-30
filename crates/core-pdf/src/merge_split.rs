use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use lopdf::{dictionary, Document, Object, ObjectId};
use rayon::prelude::*;

use crate::error::{PdfError, Result};
use crate::utils::resolve_inherited_attr;

/// 1-based inclusive page range `[start, end]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageRange {
    pub start: u32,
    pub end: u32,
}

impl PageRange {
    /// Construct a validated 1-based inclusive page range.
    /// 构造并初始化 `merge_split` 模块实例。
    pub fn new(start: u32, end: u32) -> Result<Self> {
        if start == 0 || end < start {
            return Err(PdfError::InvalidPageRange(format!(
                "invalid range {start}-{end}: pages are 1-based and end must be >= start"
            )));
        }
        Ok(Self { start, end })
    }
}

/// Parse a comma-separated range specification like `"1-3, 5, 7-9"` into `Vec<PageRange>`.
/// 解析 `page ranges`（所属模块：`merge_split`）。
pub fn parse_page_ranges(spec: &str) -> Result<Vec<PageRange>> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(PdfError::EmptyInput("page range specification is empty"));
    }

    let mut ranges = Vec::new();
    for part in trimmed.split(',') {
        let token = part.trim();
        if token.is_empty() {
            return Err(PdfError::InvalidPageRange(format!(
                "empty token in range spec '{spec}'"
            )));
        }
        if let Some((a, b)) = token.split_once('-') {
            let start: u32 = a.trim().parse().map_err(|_| {
                PdfError::InvalidPageRange(format!("invalid start page in '{token}'"))
            })?;
            let end: u32 = b.trim().parse().map_err(|_| {
                PdfError::InvalidPageRange(format!("invalid end page in '{token}'"))
            })?;
            ranges.push(PageRange::new(start, end)?);
        } else {
            let page: u32 = token.parse().map_err(|_| {
                PdfError::InvalidPageRange(format!("invalid page number '{token}'"))
            })?;
            ranges.push(PageRange::new(page, page)?);
        }
    }

    Ok(ranges)
}

/// Supported clockwise rotation angles in degrees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rotation {
    Deg90 = 90,
    Deg180 = 180,
    Deg270 = 270,
}

impl TryFrom<i32> for Rotation {
    type Error = PdfError;

    /// 执行 `try from` 内部处理逻辑（所属模块：`merge_split`）。
    fn try_from(value: i32) -> Result<Self> {
        match value {
            90 => Ok(Rotation::Deg90),
            180 => Ok(Rotation::Deg180),
            270 => Ok(Rotation::Deg270),
            other => Err(PdfError::InvalidRotation(other)),
        }
    }
}

/// Options for editing pages of a PDF (clockwise rotation and/or page deletion).
#[derive(Debug, Clone, Default)]
pub struct PageEditOptions {
    /// Pairs of `(1-based page number, clockwise rotation)` to apply.
    pub rotations: Vec<(u32, Rotation)>,
    /// 1-based page numbers to remove from the document.
    pub delete_pages: Vec<u32>,
}

/// Merge multiple PDF files into a single PDF while preserving the input file and page order.
/// Returns the total number of pages in the merged PDF.
/// 合并 `pdfs`（所属模块：`merge_split`）。
pub fn merge_pdfs<P: AsRef<Path> + Sync, Q: AsRef<Path>>(
    inputs: &[P],
    output: Q,
) -> Result<usize> {
    if inputs.is_empty() {
        return Err(PdfError::EmptyInput("merge_pdfs requires at least one input file"));
    }

    // Load input PDFs in parallel while preserving input order.
    let docs: Vec<Document> = inputs
        .par_iter()
        .map(|p| Document::load(p.as_ref()).map_err(PdfError::from))
        .collect::<Result<Vec<_>>>()?;

    let mut max_id = 1u32;
    let mut merged = Document::with_version("1.5");
    let mut all_page_ids: Vec<ObjectId> = Vec::new();
    let mut all_objects: BTreeMap<ObjectId, Object> = BTreeMap::new();

    for mut doc in docs {
        // Materialize inherited attributes onto each page before re-parenting.
        let page_ids: Vec<ObjectId> = doc.get_pages().into_values().collect();
        for &pid in &page_ids {
            for attr in [b"MediaBox".as_slice(), b"CropBox", b"Resources", b"Rotate"] {
                let missing = doc
                    .get_dictionary(pid)
                    .map(|d| !d.has(attr))
                    .unwrap_or(false);
                if missing {
                    if let Some(val) = resolve_inherited_attr(&doc, pid, attr) {
                        if let Ok(dict) = doc.get_object_mut(pid).and_then(|o| o.as_dict_mut()) {
                            dict.set(attr, val);
                        }
                    }
                }
            }
        }

        doc.renumber_objects_with(max_id);
        max_id = doc.max_id + 1;

        let renumbered_pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
        all_page_ids.extend(renumbered_pages);

        // Copy all objects except original Catalog and Pages tree nodes.
        for (obj_id, obj) in doc.objects {
            let skip = match &obj {
                Object::Dictionary(dict) => matches!(
                    dict.get(b"Type").and_then(|t| t.as_name()),
                    Ok(b"Catalog") | Ok(b"Pages")
                ),
                _ => false,
            };
            if !skip {
                all_objects.insert(obj_id, obj);
            }
        }
    }

    if all_page_ids.is_empty() {
        return Err(PdfError::Structure(
            "input PDFs contain zero pages in total".into(),
        ));
    }

    let pages_id: ObjectId = (max_id, 0);
    max_id += 1;
    let catalog_id: ObjectId = (max_id, 0);

    // Re-parent every page to the unified Pages node.
    for &pid in &all_page_ids {
        if let Some(Object::Dictionary(dict)) = all_objects.get_mut(&pid) {
            dict.set("Parent", Object::Reference(pages_id));
        }
    }

    let kids: Vec<Object> = all_page_ids.iter().copied().map(Object::Reference).collect();
    let total_pages = kids.len();

    all_objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => total_pages as i64,
        }),
    );
    all_objects.insert(
        catalog_id,
        Object::Dictionary(dictionary! {
            "Type" => "Catalog",
            "Pages" => Object::Reference(pages_id),
        }),
    );

    merged.objects = all_objects;
    merged.max_id = catalog_id.0;
    merged.trailer.set("Root", Object::Reference(catalog_id));
    merged.renumber_objects();
    merged.save(output)?;

    Ok(total_pages)
}

/// Split a PDF into multiple files according to explicit 1-based inclusive page ranges.
/// Returns the generated output file paths in the same order as `ranges`.
/// 拆分 `pdf by ranges`（所属模块：`merge_split`）。
pub fn split_pdf_by_ranges<P: AsRef<Path>, Q: AsRef<Path>>(
    input: P,
    ranges: &[PageRange],
    output_dir: Q,
    prefix: &str,
) -> Result<Vec<PathBuf>> {
    if ranges.is_empty() {
        return Err(PdfError::EmptyInput(
            "split_pdf_by_ranges requires at least one range",
        ));
    }
    let doc = Document::load(input)?;
    split_document_by_ranges(&doc, ranges, output_dir.as_ref(), prefix)
}

/// Split a PDF into chunks of `n` pages each (the final chunk may have fewer than `n` pages).
/// Returns the generated output file paths in page order.
/// 拆分 `pdf every n`（所属模块：`merge_split`）。
pub fn split_pdf_every_n<P: AsRef<Path>, Q: AsRef<Path>>(
    input: P,
    n: u32,
    output_dir: Q,
    prefix: &str,
) -> Result<Vec<PathBuf>> {
    if n == 0 {
        return Err(PdfError::InvalidParameter(
            "split_pdf_every_n requires n >= 1".into(),
        ));
    }

    let doc = Document::load(input)?;
    let max_pages = doc.get_pages().len() as u32;
    if max_pages == 0 {
        return Err(PdfError::Structure("source PDF has zero pages".into()));
    }

    let mut ranges = Vec::new();
    let mut start = 1u32;
    while start <= max_pages {
        let end = (start.saturating_add(n - 1)).min(max_pages);
        ranges.push(PageRange { start, end });
        start = end.saturating_add(1);
    }

    split_document_by_ranges(&doc, &ranges, output_dir.as_ref(), prefix)
}

/// 拆分 `document by ranges`（所属模块：`merge_split`）。
fn split_document_by_ranges(
    source: &Document,
    ranges: &[PageRange],
    output_dir: &Path,
    prefix: &str,
) -> Result<Vec<PathBuf>> {
    let max_pages = source.get_pages().len() as u32;
    if max_pages == 0 {
        return Err(PdfError::Structure("source PDF has zero pages".into()));
    }

    for r in ranges {
        if r.start == 0 || r.end < r.start {
            return Err(PdfError::InvalidPageRange(format!("{}-{}", r.start, r.end)));
        }
        if r.end > max_pages {
            return Err(PdfError::InvalidPageNumber {
                page: r.end,
                max_pages,
            });
        }
    }

    fs::create_dir_all(output_dir)?;

    let out_paths: Vec<PathBuf> = ranges
        .par_iter()
        .enumerate()
        .map(|(idx, range)| -> Result<PathBuf> {
            let mut sub_doc = source.clone();
            let pages_to_delete: Vec<u32> = (1..=max_pages)
                .filter(|&p| p < range.start || p > range.end)
                .collect();

            if !pages_to_delete.is_empty() {
                sub_doc.delete_pages(&pages_to_delete);
                sub_doc.prune_objects();
                sub_doc.renumber_objects();
            }

            let file_name = format!(
                "{}_{:03}_p{}-{}.pdf",
                prefix,
                idx + 1,
                range.start,
                range.end
            );
            let out_path = output_dir.join(file_name);
            sub_doc.save(&out_path)?;
            Ok(out_path)
        })
        .collect::<Result<Vec<_>>>()?;

    Ok(out_paths)
}

/// Rotate selected pages (90/180/270 degrees clockwise) and/or delete selected pages.
/// Returns the remaining page count of the edited PDF.
/// 执行 `edit pdf pages` 内部处理逻辑（所属模块：`merge_split`）。
pub fn edit_pdf_pages<P: AsRef<Path>, Q: AsRef<Path>>(
    input: P,
    output: Q,
    options: &PageEditOptions,
) -> Result<usize> {
    let mut doc = Document::load(input)?;
    let pages = doc.get_pages();
    let max_pages = pages.len() as u32;
    if max_pages == 0 {
        return Err(PdfError::Structure("source PDF has zero pages".into()));
    }

    // Validate all referenced page numbers upfront.
    for &(page_num, _) in &options.rotations {
        if page_num == 0 || page_num > max_pages {
            return Err(PdfError::InvalidPageNumber {
                page: page_num,
                max_pages,
            });
        }
    }

    let mut unique_deletes = BTreeSet::new();
    for &page_num in &options.delete_pages {
        if page_num == 0 || page_num > max_pages {
            return Err(PdfError::InvalidPageNumber {
                page: page_num,
                max_pages,
            });
        }
        unique_deletes.insert(page_num);
    }

    if unique_deletes.len() >= max_pages as usize {
        return Err(PdfError::InvalidParameter(
            "cannot delete all pages from a PDF".into(),
        ));
    }

    // Apply rotations before deletion so 1-based indices match the original document.
    for &(page_num, rotation) in &options.rotations {
        let page_id = pages[&page_num];
        let existing_rot = resolve_inherited_attr(&doc, page_id, b"Rotate")
            .and_then(|o| o.as_i64().ok())
            .unwrap_or(0);
        let new_rot = (existing_rot + rotation as i64).rem_euclid(360);
        let page_dict = doc.get_object_mut(page_id)?.as_dict_mut()?;
        page_dict.set("Rotate", Object::Integer(new_rot));
    }

    if !unique_deletes.is_empty() {
        let to_delete: Vec<u32> = unique_deletes.into_iter().collect();
        doc.delete_pages(&to_delete);
        doc.prune_objects();
        doc.renumber_objects();
    }

    let remaining = doc.get_pages().len();
    doc.save(output)?;
    Ok(remaining)
}
