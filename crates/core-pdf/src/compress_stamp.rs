use std::fs;
use std::path::Path;

use lopdf::{dictionary, Document, Object, ObjectId, Stream};

use crate::error::{PdfError, Result};
use crate::utils::{
    add_opacity_gstate, append_content_stream, register_page_resource, zlib_compress,
};

/// Statistics returned by `compress_pdf`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompressStats {
    pub original_bytes: u64,
    pub compressed_bytes: u64,
    pub pruned_objects: usize,
}

/// Compress PDF by downscaling & recompressing oversized embedded images (JPEG quality 75,
/// max 1600px, preserving masks/transparency), compressing streams with `FlateDecode`,
/// and pruning unreferenced/orphaned objects. Guarantees output is never larger than input.
/// 压缩 `pdf`（所属模块：`compress_stamp`）。
pub fn compress_pdf<P: AsRef<Path>, Q: AsRef<Path>>(
    input: P,
    output: Q,
) -> Result<CompressStats> {
    let input_path = input.as_ref();
    let output_path = output.as_ref();
    let original_bytes = fs::metadata(input_path)?.len();
    let mut doc = Document::load(input_path)?;

    recompress_embedded_images(&mut doc, 1600, 75);

    let pruned = doc.prune_objects();
    doc.compress();
    doc.renumber_objects();

    let mut buf = Vec::new();
    doc.save_to(&mut buf)?;
    let mut compressed_bytes = buf.len() as u64;

    // 严禁写出比原文件更大的压缩结果；先在内存中比对体积再落盘，避免原地压缩时误覆盖源文件
    if compressed_bytes > original_bytes {
        let same_file = fs::canonicalize(input_path)
            .ok()
            .zip(fs::canonicalize(output_path).ok())
            .map(|(a, b)| a == b)
            .unwrap_or_else(|| input_path == output_path);
        if !same_file {
            fs::copy(input_path, output_path)?;
        }
        compressed_bytes = original_bytes;
    } else {
        fs::write(output_path, &buf)?;
    }

    Ok(CompressStats {
        original_bytes,
        compressed_bytes,
        pruned_objects: pruned.len(),
    })
}

/// 执行 `recompress embedded images` 内部处理逻辑（所属模块：`compress_stamp`）。
fn recompress_embedded_images(doc: &mut Document, max_dim: u32, jpeg_quality: u8) -> usize {
    use image::codecs::jpeg::JpegEncoder;
    use image::imageops::FilterType;
    use image::{DynamicImage, GrayImage, RgbImage};
    use rayon::prelude::*;

    enum ImgCandidateKind {
        Jpeg(Vec<u8>),
        RawRgb { w: u32, h: u32, raw: Vec<u8> },
        RawGray { w: u32, h: u32, raw: Vec<u8> },
    }
    struct ImgCandidate {
        id: ObjectId,
        orig_len: usize,
        kind: ImgCandidateKind,
    }

    let obj_ids: Vec<ObjectId> = doc.objects.keys().copied().collect();
    let mut candidates: Vec<ImgCandidate> = Vec::new();

    for id in obj_ids {
        let Some(Object::Stream(stream)) = doc.objects.get(&id) else {
            continue;
        };
        let is_image = stream
            .dict
            .get(b"Subtype")
            .and_then(|o| o.as_name())
            .map(|n| n == b"Image")
            .unwrap_or(false);
        if !is_image {
            continue;
        }
        // Skip image masks or images with alpha SMask/Mask to preserve transparency perfectly
        if stream.dict.has(b"SMask") || stream.dict.has(b"Mask") {
            continue;
        }
        if stream
            .dict
            .get(b"ImageMask")
            .and_then(|o| o.as_bool())
            .unwrap_or(false)
        {
            continue;
        }

        let Ok(w) = stream.dict.get(b"Width").and_then(|o| o.as_i64()) else {
            continue;
        };
        let Ok(h) = stream.dict.get(b"Height").and_then(|o| o.as_i64()) else {
            continue;
        };
        if w < 64 || h < 64 || w > 12000 || h > 12000 {
            continue;
        }
        let orig_len = stream.content.len();
        if orig_len < 8 * 1024 {
            continue;
        }

        let filter = stream
            .dict
            .get(b"Filter")
            .and_then(|o| o.as_name())
            .ok()
            .map(|n| n.to_vec());

        match filter.as_deref() {
            Some(b"DCTDecode") => {
                // 白名单仅放行 DeviceRGB / DeviceGray，跳过 CMYK / ICCBased / Separation / DeviceN 避免转 RGB 反色偏色
                let cs = stream
                    .dict
                    .get(b"ColorSpace")
                    .ok()
                    .and_then(|o| doc.dereference(o).map(|(_, d)| d).ok().or(Some(o)))
                    .and_then(|o| o.as_name().ok());
                if !matches!(cs, Some(b"DeviceRGB") | Some(b"DeviceGray")) {
                    continue;
                }
                candidates.push(ImgCandidate {
                    id,
                    orig_len,
                    kind: ImgCandidateKind::Jpeg(stream.content.clone()),
                });
            }
            Some(b"FlateDecode") | None => {
                // 跳过带 /DecodeParms（如 PNG Predictor 10-15）的流，防止解压缓冲含行过滤字节被直接截断损坏图像
                if stream.dict.get(b"DecodeParms").is_ok() {
                    continue;
                }
                let bpc = stream
                    .dict
                    .get(b"BitsPerComponent")
                    .and_then(|o| o.as_i64())
                    .unwrap_or(8);
                if bpc != 8 {
                    continue;
                }
                let cs = stream.dict.get(b"ColorSpace").and_then(|o| o.as_name()).ok();
                if !matches!(cs, Some(b"DeviceRGB") | Some(b"DeviceGray")) {
                    continue;
                }
                let mut cloned = stream.clone();
                if filter.is_some() && cloned.decompress().is_err() {
                    continue;
                }
                let px = (w as usize) * (h as usize);
                match cs {
                    Some(b"DeviceRGB") if cloned.content.len() >= px * 3 => {
                        cloned.content.truncate(px * 3);
                        candidates.push(ImgCandidate {
                            id,
                            orig_len,
                            kind: ImgCandidateKind::RawRgb {
                                w: w as u32,
                                h: h as u32,
                                raw: cloned.content,
                            },
                        });
                    }
                    Some(b"DeviceGray") if cloned.content.len() >= px => {
                        cloned.content.truncate(px);
                        candidates.push(ImgCandidate {
                            id,
                            orig_len,
                            kind: ImgCandidateKind::RawGray {
                                w: w as u32,
                                h: h as u32,
                                raw: cloned.content,
                            },
                        });
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    // Parallelize decode + resize + JPEG encode across all CPU cores with Rayon
    let encoded_results: Vec<(ObjectId, u32, u32, Vec<u8>)> = candidates
        .into_par_iter()
        .filter_map(|cand| {
            let dyn_img: DynamicImage = match cand.kind {
                ImgCandidateKind::Jpeg(bytes) => image::load_from_memory(&bytes).ok()?,
                ImgCandidateKind::RawRgb { w, h, raw } => {
                    DynamicImage::ImageRgb8(RgbImage::from_raw(w, h, raw)?)
                }
                ImgCandidateKind::RawGray { w, h, raw } => {
                    DynamicImage::ImageLuma8(GrayImage::from_raw(w, h, raw)?)
                }
            };
            let resized = if dyn_img.width() > max_dim || dyn_img.height() > max_dim {
                dyn_img.resize(max_dim, max_dim, FilterType::Triangle)
            } else {
                dyn_img
            };
            let new_w = resized.width();
            let new_h = resized.height();
            let rgb = resized.to_rgb8();

            let mut jpeg_buf = Vec::new();
            let mut enc = JpegEncoder::new_with_quality(&mut jpeg_buf, jpeg_quality);
            enc.encode_image(&rgb).ok()?;

            if jpeg_buf.len() + 4096 < cand.orig_len || jpeg_buf.len() * 10 < cand.orig_len * 9 {
                Some((cand.id, new_w, new_h, jpeg_buf))
            } else {
                None
            }
        })
        .collect();

    let mut recompressed = 0usize;
    for (id, new_w, new_h, jpeg_buf) in encoded_results {
        if let Some(Object::Stream(mut_stream)) = doc.objects.get_mut(&id) {
            mut_stream.dict.set("Width", new_w as i64);
            mut_stream.dict.set("Height", new_h as i64);
            mut_stream.dict.set("ColorSpace", "DeviceRGB");
            mut_stream.dict.set("BitsPerComponent", 8);
            mut_stream.dict.set("Filter", "DCTDecode");
            mut_stream.dict.remove(b"DecodeParms");
            mut_stream.dict.remove(b"Decode");
            mut_stream.dict.set("Length", jpeg_buf.len() as i64);
            mut_stream.content = jpeg_buf;
            recompressed += 1;
        }
    }
    recompressed
}

/// Which pages should receive an overlaid image stamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StampPages {
    /// Apply the stamp to every page in the PDF.
    All,
    /// Apply the stamp only to the specified 1-based page numbers.
    Specific(Vec<u32>),
}

/// Placement and appearance options for `stamp_pdf`.
#[derive(Debug, Clone)]
pub struct StampOptions {
    pub pages: StampPages,
    /// Horizontal offset from the bottom-left corner of the page in PDF points.
    pub x_pt: f32,
    /// Vertical offset from the bottom-left corner of the page in PDF points.
    pub y_pt: f32,
    /// Rendered width of the stamp in PDF points.
    pub width_pt: f32,
    /// Rendered height of the stamp in PDF points; if `None`, preserves the image aspect ratio.
    pub height_pt: Option<f32>,
    /// Opacity in `[0.0, 1.0]`.
    pub opacity: f32,
}

impl Default for StampOptions {
    /// 返回 `compress_stamp` 结构的默认配置实例。
    fn default() -> Self {
        Self {
            pages: StampPages::All,
            x_pt: 420.0,
            y_pt: 60.0,
            width_pt: 120.0,
            height_pt: None,
            opacity: 1.0,
        }
    }
}

/// Overlay a PNG/JPEG stamp or seal image onto one or more pages of a PDF.
/// Preserves PNG alpha transparency via a PDF `/SMask` soft-mask stream.
/// Returns the number of stamped pages.
/// 执行 `stamp pdf` 内部处理逻辑（所属模块：`compress_stamp`）。
pub fn stamp_pdf<P: AsRef<Path>, I: AsRef<Path>, Q: AsRef<Path>>(
    input_pdf: P,
    stamp_image: I,
    output: Q,
    options: &StampOptions,
) -> Result<usize> {
    if options.width_pt <= 0.0 {
        return Err(PdfError::InvalidParameter(
            "stamp width_pt must be > 0".into(),
        ));
    }
    if let Some(h) = options.height_pt {
        if h <= 0.0 {
            return Err(PdfError::InvalidParameter(
                "stamp height_pt must be > 0".into(),
            ));
        }
    }
    if !(0.0..=1.0).contains(&options.opacity) {
        return Err(PdfError::InvalidParameter(
            "stamp opacity must be within 0.0..=1.0".into(),
        ));
    }

    let mut doc = Document::load(input_pdf)?;
    let pages_map = doc.get_pages();
    let max_pages = pages_map.len() as u32;
    if max_pages == 0 {
        return Err(PdfError::Structure("source PDF has zero pages".into()));
    }

    let target_page_ids: Vec<ObjectId> = match &options.pages {
        StampPages::All => pages_map.values().copied().collect(),
        StampPages::Specific(nums) => {
            if nums.is_empty() {
                return Err(PdfError::EmptyInput(
                    "StampPages::Specific cannot be empty",
                ));
            }
            let mut ids = Vec::with_capacity(nums.len());
            for &p in nums {
                if p == 0 || p > max_pages {
                    return Err(PdfError::InvalidPageNumber { page: p, max_pages });
                }
                ids.push(pages_map[&p]);
            }
            ids
        }
    };

    // Decode stamp image and separate RGB + optional alpha soft mask.
    let dyn_img = image::open(stamp_image)?;
    let rgba = dyn_img.to_rgba8();
    let (img_w, img_h) = rgba.dimensions();
    if img_w == 0 || img_h == 0 {
        return Err(PdfError::InvalidParameter(
            "stamp image has zero dimensions".into(),
        ));
    }

    let pixel_count = (img_w as usize) * (img_h as usize);
    let mut rgb_bytes = Vec::with_capacity(pixel_count * 3);
    let mut alpha_bytes = Vec::with_capacity(pixel_count);
    let mut has_transparency = false;

    for px in rgba.pixels() {
        let [r, g, b, a] = px.0;
        rgb_bytes.push(r);
        rgb_bytes.push(g);
        rgb_bytes.push(b);
        alpha_bytes.push(a);
        if a < 255 {
            has_transparency = true;
        }
    }

    let smask_id = if has_transparency {
        let compressed_alpha = zlib_compress(&alpha_bytes)?;
        let smask_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => img_w as i64,
                "Height" => img_h as i64,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
                "Filter" => "FlateDecode",
            },
            compressed_alpha,
        );
        Some(doc.add_object(smask_stream))
    } else {
        None
    };

    let compressed_rgb = zlib_compress(&rgb_bytes)?;
    let mut img_dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => img_w as i64,
        "Height" => img_h as i64,
        "ColorSpace" => "DeviceRGB",
        "BitsPerComponent" => 8,
        "Filter" => "FlateDecode",
    };
    if let Some(sid) = smask_id {
        img_dict.set("SMask", Object::Reference(sid));
    }
    let image_id = doc.add_object(Stream::new(img_dict, compressed_rgb));
    let gstate_id = add_opacity_gstate(&mut doc, options.opacity);

    let draw_w = options.width_pt;
    let draw_h = options
        .height_pt
        .unwrap_or_else(|| draw_w * (img_h as f32 / img_w as f32));

    let stamp_img_name = format!("Im_STAMP_{}", image_id.0);
    let stamp_gs_name = format!("GS_STAMP_{}", gstate_id.0);

    for &page_id in &target_page_ids {
        register_page_resource(&mut doc, page_id, b"XObject", stamp_img_name.as_bytes(), image_id)?;
        register_page_resource(&mut doc, page_id, b"ExtGState", stamp_gs_name.as_bytes(), gstate_id)?;

        let ops = format!(
            "q\n\
             /{gs} gs\n\
             {w:.4} 0 0 {h:.4} {x:.4} {y:.4} cm\n\
             /{im} Do\n\
             Q\n",
            gs = stamp_gs_name,
            im = stamp_img_name,
            w = draw_w,
            h = draw_h,
            x = options.x_pt,
            y = options.y_pt,
        );
        append_content_stream(&mut doc, page_id, ops.into_bytes())?;
    }

    doc.save(output)?;
    Ok(target_page_ids.len())
}
