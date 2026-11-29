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

/// Compress PDF object streams using `FlateDecode`, remove zero-length streams,
/// and prune unreferenced/orphaned objects.
pub fn compress_pdf<P: AsRef<Path>, Q: AsRef<Path>>(
    input: P,
    output: Q,
) -> Result<CompressStats> {
    let original_bytes = fs::metadata(input.as_ref())?.len();
    let mut doc = Document::load(input)?;

    let pruned = doc.prune_objects();
    doc.delete_zero_length_streams();
    doc.compress();
    doc.renumber_objects();

    doc.save(output.as_ref())?;
    let compressed_bytes = fs::metadata(output.as_ref())?.len();

    Ok(CompressStats {
        original_bytes,
        compressed_bytes,
        pruned_objects: pruned.len(),
    })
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

    for &page_id in &target_page_ids {
        register_page_resource(&mut doc, page_id, b"XObject", b"Im_STAMP", image_id)?;
        register_page_resource(&mut doc, page_id, b"ExtGState", b"GS_STAMP", gstate_id)?;

        let ops = format!(
            "q\n\
             /GS_STAMP gs\n\
             {w:.4} 0 0 {h:.4} {x:.4} {y:.4} cm\n\
             /Im_STAMP Do\n\
             Q\n",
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
