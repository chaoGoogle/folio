use std::collections::HashMap;
use std::fs;
use std::io::Cursor;
use std::path::Path;

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::imageops::FilterType;
use image::{DynamicImage, ImageEncoder};
use quick_xml::events::Event;
use quick_xml::{Reader, Writer};
use serde::{Deserialize, Serialize};

use crate::error::{DocxError, Result};
use crate::xml_utils::{ensure_content_type_default, local_name, DocxArchive};

/// Options controlling image compression and document slimming in `slim_docx`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlimOptions {
    /// Maximum width or height in pixels; larger images are scaled down preserving aspect ratio.
    pub max_dimension: u32,
    /// JPEG encoding quality (`1..=100`).
    pub jpeg_quality: u8,
    /// Skip media files smaller than this threshold (bytes).
    pub min_size_bytes: u64,
    /// Convert opaque PNG images (no transparent pixels) to JPEG when smaller.
    pub convert_opaque_png_to_jpeg: bool,
}

impl Default for SlimOptions {
    /// 返回 `slim` 结构的默认配置实例。
    fn default() -> Self {
        Self {
            max_dimension: 1600,
            jpeg_quality: 75,
            min_size_bytes: 10 * 1024,
            convert_opaque_png_to_jpeg: true,
        }
    }
}

/// Summary report returned by `slim_docx`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlimReport {
    pub original_size_bytes: u64,
    pub new_size_bytes: u64,
    pub saved_bytes: u64,
    pub images_processed: usize,
    pub images_compressed: usize,
}

/// Reduces `.docx` file size by resizing and recompressing large images under `word/media/*`.
/// Updates `.rels` targets and `[Content_Types].xml` automatically if a PNG is converted to JPEG.
/// 瘦身压缩 `docx`（所属模块：`slim`）。
pub fn slim_docx(input: &Path, output: &Path, options: &SlimOptions) -> Result<SlimReport> {
    if options.jpeg_quality == 0 || options.jpeg_quality > 100 {
        return Err(DocxError::InvalidInput(
            "jpeg_quality must be within 1..=100".to_string(),
        ));
    }
    if options.max_dimension == 0 {
        return Err(DocxError::InvalidInput(
            "max_dimension must be greater than 0".to_string(),
        ));
    }

    let original_size_bytes = fs::metadata(input)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                DocxError::FileNotFound(input.to_path_buf())
            } else {
                DocxError::Io(e)
            }
        })?
        .len();

    use rayon::prelude::*;

    let mut archive = DocxArchive::read_from_path(input)?;
    let media_keys: Vec<String> = archive
        .entries()
        .iter()
        .filter(|(name, _)| name.starts_with("word/media/"))
        .map(|(name, _)| name.clone())
        .collect();

    struct SlimItem {
        zip_path: String,
        processed: bool,
        compressed: Option<(Vec<u8>, bool)>, // (bytes, convert_to_jpg)
    }

    let slim_results: Result<Vec<SlimItem>> = media_keys
        .par_iter()
        .map(|zip_path| {
            let Some(orig_bytes) = archive.get(zip_path) else {
                return Ok(SlimItem { zip_path: zip_path.clone(), processed: false, compressed: None });
            };
            if (orig_bytes.len() as u64) < options.min_size_bytes {
                return Ok(SlimItem { zip_path: zip_path.clone(), processed: false, compressed: None });
            }
            let ext = Path::new(zip_path)
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let is_jpeg = matches!(ext.as_str(), "jpg" | "jpeg");
            let is_png = ext == "png";
            // 先按后缀过滤，避免对 .gif/.bmp/.webp/.emf 浪费完整的解码与缩放 CPU/内存
            if !is_jpeg && !is_png {
                return Ok(SlimItem {
                    zip_path: zip_path.clone(),
                    processed: false,
                    compressed: None,
                });
            }
            let img = match image::load_from_memory(orig_bytes) {
                Ok(i) => i,
                Err(_) => return Ok(SlimItem { zip_path: zip_path.clone(), processed: false, compressed: None }),
            };

            let resized = if img.width() > options.max_dimension || img.height() > options.max_dimension {
                img.resize(options.max_dimension, options.max_dimension, FilterType::Triangle)
            } else {
                img
            };

            let can_convert_to_jpeg =
                is_png && options.convert_opaque_png_to_jpeg && !has_transparency(&resized);

            let (candidate_bytes, to_jpg) = if is_jpeg {
                (encode_jpeg(&resized, options.jpeg_quality)?, false)
            } else if can_convert_to_jpeg {
                let jpeg_bytes = encode_jpeg(&resized, options.jpeg_quality)?;
                if jpeg_bytes.len() < orig_bytes.len() {
                    (jpeg_bytes, true)
                } else {
                    (encode_png(&resized)?, false)
                }
            } else {
                (encode_png(&resized)?, false)
            };

            let compressed = if candidate_bytes.len() < orig_bytes.len() {
                Some((candidate_bytes, to_jpg))
            } else {
                None
            };
            Ok(SlimItem {
                zip_path: zip_path.clone(),
                processed: true,
                compressed,
            })
        })
        .collect();

    let mut images_processed = 0;
    let mut images_compressed = 0;
    let mut target_renames: HashMap<String, String> = HashMap::new();
    let mut added_jpeg_ext = false;

    for item in slim_results? {
        if item.processed {
            images_processed += 1;
        }
        if let Some((candidate_bytes, to_jpg)) = item.compressed {
            images_compressed += 1;
            if to_jpg {
                let stem = item
                    .zip_path
                    .rsplit_once('.')
                    .map(|(s, _)| s)
                    .unwrap_or(&item.zip_path);
                let mut new_zip_path = format!("{stem}.jpg");
                let mut suffix = 1;
                while new_zip_path != item.zip_path && archive.get(&new_zip_path).is_some() {
                    new_zip_path = format!("{stem}_{suffix}.jpg");
                    suffix += 1;
                }
                archive.remove(&item.zip_path);
                archive.set(new_zip_path.clone(), candidate_bytes);

                let old_rel = item.zip_path.trim_start_matches("word/").to_string();
                let new_rel = new_zip_path.trim_start_matches("word/").to_string();
                target_renames.insert(old_rel, new_rel);
                added_jpeg_ext = true;
            } else {
                archive.set(item.zip_path, candidate_bytes);
            }
        }
    }

    if !target_renames.is_empty() {
        let rels_parts: Vec<String> = archive
            .entry_names()
            .into_iter()
            .filter(|name| name.starts_with("word/_rels/") && name.ends_with(".rels"))
            .collect();

        for rels_part in rels_parts {
            if let Some(rels_xml) = archive.get(&rels_part) {
                let updated = rewrite_rel_targets(rels_xml, &target_renames)?;
                archive.set(rels_part, updated);
            }
        }
    }

    if added_jpeg_ext {
        if let Some(ct_xml) = archive.get("[Content_Types].xml") {
            let updated = ensure_content_type_default(ct_xml, "jpg", "image/jpeg")?;
            archive.set("[Content_Types].xml", updated);
        }
    }

    archive.write_to_path(output)?;
    let new_size_bytes = fs::metadata(output)?.len();
    let saved_bytes = original_size_bytes.saturating_sub(new_size_bytes);

    Ok(SlimReport {
        original_size_bytes,
        new_size_bytes,
        saved_bytes,
        images_processed,
        images_compressed,
    })
}

/// 检测是否存在 `transparency`（所属模块：`slim`）。
fn has_transparency(img: &DynamicImage) -> bool {
    if !img.color().has_alpha() {
        return false;
    }
    img.to_rgba8().pixels().any(|px| px[3] < 255)
}

/// 编码 `jpeg`（所属模块：`slim`）。
fn encode_jpeg(img: &DynamicImage, quality: u8) -> Result<Vec<u8>> {
    let rgb = img.to_rgb8();
    let mut buf = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut buf, quality);
    encoder.encode_image(&rgb)?;
    Ok(buf)
}

/// 编码 `png`（所属模块：`slim`）。
fn encode_png(img: &DynamicImage) -> Result<Vec<u8>> {
    let rgba = img.to_rgba8();
    let mut buf = Vec::new();
    let encoder = PngEncoder::new_with_quality(
        &mut buf,
        CompressionType::Best,
        PngFilterType::Adaptive,
    );
    encoder.write_image(
        rgba.as_raw(),
        rgba.width(),
        rgba.height(),
        image::ExtendedColorType::Rgba8,
    )?;
    Ok(buf)
}

/// 执行 `rewrite rel targets` 内部处理逻辑（所属模块：`slim`）。
fn rewrite_rel_targets(
    rels_xml: &[u8],
    renames: &HashMap<String, String>,
) -> Result<Vec<u8>> {
    let mut reader = Reader::from_reader(rels_xml);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Cursor::new(Vec::with_capacity(rels_xml.len())));
    let mut buf = Vec::new();

    loop {
        let ev = reader.read_event_into(&mut buf)?.into_owned();
        match ev {
            Event::Eof => break,
            Event::Empty(e) if local_name(e.name().as_ref()) == b"Relationship" => {
                let mut rebuilt = e.to_owned();
                rebuilt.clear_attributes();
                for attr in e.attributes().flatten() {
                    if attr.key.as_ref() == b"Target" {
                        let val = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)?.into_owned();
                        let (prefix, normalized) = if let Some(rest) = val.strip_prefix("/word/") {
                            ("/word/", rest)
                        } else if let Some(rest) = val.strip_prefix("../") {
                            ("../", rest)
                        } else if let Some(rest) = val.strip_prefix("./") {
                            ("./", rest)
                        } else {
                            ("", val.as_str())
                        };
                        if let Some(new_target) = renames.get(normalized) {
                            rebuilt.push_attribute(("Target", format!("{prefix}{new_target}").as_str()));
                        } else {
                            rebuilt.push_attribute(("Target", val.as_str()));
                        }
                    } else {
                        rebuilt.push_attribute(attr);
                    }
                }
                writer.write_event(Event::Empty(rebuilt))?;
            }
            Event::Start(e) if local_name(e.name().as_ref()) == b"Relationship" => {
                let mut rebuilt = e.to_owned();
                rebuilt.clear_attributes();
                for attr in e.attributes().flatten() {
                    if attr.key.as_ref() == b"Target" {
                        let val = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)?.into_owned();
                        let (prefix, normalized) = if let Some(rest) = val.strip_prefix("/word/") {
                            ("/word/", rest)
                        } else if let Some(rest) = val.strip_prefix("../") {
                            ("../", rest)
                        } else if let Some(rest) = val.strip_prefix("./") {
                            ("./", rest)
                        } else {
                            ("", val.as_str())
                        };
                        if let Some(new_target) = renames.get(normalized) {
                            rebuilt.push_attribute(("Target", format!("{prefix}{new_target}").as_str()));
                        } else {
                            rebuilt.push_attribute(("Target", val.as_str()));
                        }
                    } else {
                        rebuilt.push_attribute(attr);
                    }
                }
                writer.write_event(Event::Start(rebuilt))?;
            }
            other => writer.write_event(other)?,
        }
        buf.clear();
    }

    Ok(writer.into_inner().into_inner())
}
