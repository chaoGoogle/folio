use std::path::Path;

use lopdf::{dictionary, Document, Object, ObjectId, Stream};
use rayon::prelude::*;

use crate::error::{PdfError, Result};
use crate::utils::{zlib_compress, A4_HEIGHT_PT, A4_WIDTH_PT};

/// Page sizing mode when converting images to PDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageSizeMode {
    /// Fit each image proportionally onto a portrait A4 page (595.28 x 841.89 pt) with margins.
    A4,
    /// Match each PDF page's dimensions directly to the image's pixel size at 72 DPI (1 px = 1 pt).
    Original,
}

/// Configuration options for `images_to_pdf`.
#[derive(Debug, Clone)]
pub struct ImagesToPdfOptions {
    pub page_size: PageSizeMode,
    /// Margin in PDF points used when `page_size == PageSizeMode::A4`.
    pub margin_pt: f32,
}

impl Default for ImagesToPdfOptions {
    /// 返回 `images` 结构的默认配置实例。
    fn default() -> Self {
        Self {
            page_size: PageSizeMode::A4,
            margin_pt: 20.0,
        }
    }
}

struct PreparedImage {
    width: u32,
    height: u32,
    compressed_rgb: Vec<u8>,
}

/// Decode an image (PNG/JPG), composite any alpha channel over a white background,
/// and return zlib-compressed RGB24 bytes ready for a PDF Image XObject.
/// 执行 `prepare image` 内部处理逻辑（所属模块：`images`）。
fn prepare_image(path: &Path) -> Result<PreparedImage> {
    let dyn_img = image::open(path)?;
    let rgba = dyn_img.to_rgba8();
    let (width, height) = rgba.dimensions();

    let mut rgb = Vec::with_capacity((width as usize) * (height as usize) * 3);
    for px in rgba.pixels() {
        let [r, g, b, a] = px.0;
        if a == 255 {
            rgb.push(r);
            rgb.push(g);
            rgb.push(b);
        } else {
            let alpha = a as u16;
            let inv = 255 - alpha;
            rgb.push(((r as u16 * alpha + 255 * inv) / 255) as u8);
            rgb.push(((g as u16 * alpha + 255 * inv) / 255) as u8);
            rgb.push(((b as u16 * alpha + 255 * inv) / 255) as u8);
        }
    }

    let compressed_rgb = zlib_compress(&rgb)?;
    Ok(PreparedImage {
        width,
        height,
        compressed_rgb,
    })
}

/// Convert a batch of PNG/JPEG images into a multi-page PDF document.
/// Decodes and compresses images in parallel via `rayon` while preserving input order.
/// Returns the number of pages written.
/// 执行 `images to pdf` 内部处理逻辑（所属模块：`images`）。
pub fn images_to_pdf<P: AsRef<Path> + Sync, Q: AsRef<Path>>(
    image_paths: &[P],
    output: Q,
    options: &ImagesToPdfOptions,
) -> Result<usize> {
    if image_paths.is_empty() {
        return Err(PdfError::EmptyInput(
            "images_to_pdf requires at least one image",
        ));
    }
    // margin_pt 仅在 A4 模式参与版面计算；Original 模式页面即图片尺寸，不应误拒。
    if options.page_size == PageSizeMode::A4
        && (options.margin_pt < 0.0 || options.margin_pt * 2.0 >= A4_WIDTH_PT)
    {
        return Err(PdfError::InvalidParameter(
            "margin_pt must be non-negative and fit within page bounds".into(),
        ));
    }

    // Parallel decode + FlateDecode compression, preserving input slice order.
    let prepared: Vec<PreparedImage> = image_paths
        .par_iter()
        .map(|p| prepare_image(p.as_ref()))
        .collect::<Result<Vec<_>>>()?;

    let mut doc = Document::with_version("1.5");
    let pages_id: ObjectId = doc.new_object_id();
    let mut page_ids: Vec<Object> = Vec::with_capacity(prepared.len());

    for img in prepared {
        let img_w = img.width as f32;
        let img_h = img.height as f32;

        let (page_w, page_h, draw_x, draw_y, draw_w, draw_h) = match options.page_size {
            PageSizeMode::Original => (img_w, img_h, 0.0, 0.0, img_w, img_h),
            PageSizeMode::A4 => {
                let avail_w = A4_WIDTH_PT - 2.0 * options.margin_pt;
                let avail_h = A4_HEIGHT_PT - 2.0 * options.margin_pt;
                let scale = (avail_w / img_w).min(avail_h / img_h);
                let dw = img_w * scale;
                let dh = img_h * scale;
                let dx = (A4_WIDTH_PT - dw) / 2.0;
                let dy = (A4_HEIGHT_PT - dh) / 2.0;
                (A4_WIDTH_PT, A4_HEIGHT_PT, dx, dy, dw, dh)
            }
        };

        let image_stream = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => img.width as i64,
                "Height" => img.height as i64,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => "FlateDecode",
            },
            img.compressed_rgb,
        );
        let image_id = doc.add_object(image_stream);

        let content_ops = format!(
            "q {:.4} 0 0 {:.4} {:.4} {:.4} cm /Im1 Do Q\n",
            draw_w, draw_h, draw_x, draw_y
        );
        let compressed_content = zlib_compress(content_ops.as_bytes())?;
        let content_id = doc.add_object(Stream::new(
            dictionary! {
                "Filter" => "FlateDecode",
            },
            compressed_content,
        ));

        let resources = dictionary! {
            "XObject" => dictionary! {
                "Im1" => Object::Reference(image_id),
            },
        };

        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => Object::Reference(pages_id),
            "MediaBox" => vec![0.0.into(), 0.0.into(), page_w.into(), page_h.into()],
            "Resources" => resources,
            "Contents" => Object::Reference(content_id),
        });
        page_ids.push(Object::Reference(page_id));
    }

    let count = page_ids.len();
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids,
            "Count" => count as i64,
        }),
    );

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => Object::Reference(pages_id),
    });
    doc.trailer.set("Root", Object::Reference(catalog_id));
    doc.save(output)?;

    Ok(count)
}
