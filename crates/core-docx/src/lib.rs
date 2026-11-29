//! `core-docx` — Pure-Rust DOCX processing engine for `local-doc-toolkit`.
//!
//! Provides lossless XML-level find-and-replace, metadata & comment scrubbing,
//! image extraction/removal, image-based document slimming, multi-document merging,
//! structured text diffing, corrupted DOCX recovery, and parallel CSV template generation.

pub mod diff;
pub mod error;
pub mod images;
pub mod merge;
pub mod metadata;
pub mod repair;
pub mod replace;
pub mod slim;
pub mod template;
pub mod xml_utils;

#[cfg(test)]
mod tests;

pub use diff::{diff_docx, DiffOp, DocxDiffReport};
pub use error::{DocxError, Result};
pub use images::{extract_docx_images, remove_docx_images, ExtractedImage, RemoveImagesReport};
pub use merge::{merge_docx, MergeOptions, MergeReport};
pub use metadata::{clean_docx_metadata, CleanMetadataOptions, CleanMetadataReport};
pub use repair::{repair_docx, RepairReport};
pub use replace::{replace_in_docx, ReplaceOptions, ReplaceReport, ReplaceRule, ReplaceScope};
pub use slim::{slim_docx, SlimOptions, SlimReport};
pub use template::{batch_fill_template, BatchFillReport, BatchTemplateOptions};
