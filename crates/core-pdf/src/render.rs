//! High-fidelity PDF rendering (PDF -> PNG/JPG/WebP, stitched long image, page thumbnails)
//! powered by Google Chromium's Pdfium engine via `pdfium-render`.

use std::fs;
use std::path::{Path, PathBuf};

use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use pdfium_render::prelude::*;
use serde::{Deserialize, Serialize};

use crate::error::{PdfError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RenderImageFormat {
    Png,
    Jpeg,
    Webp,
}

impl RenderImageFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
        }
    }

    fn to_image_format(self) -> ImageFormat {
        match self {
            Self::Png => ImageFormat::Png,
            Self::Jpeg => ImageFormat::Jpeg,
            Self::Webp => ImageFormat::WebP,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfRenderOptions {
    pub dpi: u32,
    pub format: RenderImageFormat,
    pub prefix: String,
    /// Optional 1-based page numbers; None means all pages.
    pub pages: Option<Vec<u32>>,
    /// Optional explicit path to `pdfium.dll` / `libpdfium.so`.
    pub pdfium_lib_path: Option<PathBuf>,
}

impl Default for PdfRenderOptions {
    fn default() -> Self {
        Self {
            dpi: 150,
            format: RenderImageFormat::Png,
            prefix: "page".to_string(),
            pages: None,
            pdfium_lib_path: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LongImageOptions {
    pub dpi: u32,
    pub format: RenderImageFormat,
    /// Vertical gap in pixels between consecutive pages.
    pub page_gap_px: u32,
    /// Optional explicit path to `pdfium.dll` / `libpdfium.so`.
    pub pdfium_lib_path: Option<PathBuf>,
}

impl Default for LongImageOptions {
    fn default() -> Self {
        Self {
            dpi: 150,
            format: RenderImageFormat::Png,
            page_gap_px: 12,
            pdfium_lib_path: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LongImageReport {
    pub output_path: PathBuf,
    pub page_count: usize,
    pub width_px: u32,
    pub height_px: u32,
    pub file_size_bytes: u64,
}

/// Bind to Pdfium dynamically from explicit path, env var, app resources, or system library.
pub fn bind_pdfium(explicit_path: Option<&Path>) -> Result<Pdfium> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = explicit_path {
        candidates.push(p.to_path_buf());
    }
    if let Ok(env_p) = std::env::var("PDFIUM_LIB_PATH") {
        if !env_p.trim().is_empty() {
            candidates.push(PathBuf::from(env_p));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join(Pdfium::pdfium_platform_library_name()));
            candidates.push(dir.join("resources").join(Pdfium::pdfium_platform_library_name()));
        }
    }
    // Common Linux dev/system fallback
    candidates.push(PathBuf::from(
        "/opt/spark/local/lib/python3.11/dist-packages/pypdfium2_raw/libpdfium.so",
    ));

    for cand in &candidates {
        if cand.exists() {
            match Pdfium::bind_to_library(cand) {
                Ok(bindings) => return Ok(Pdfium::new(bindings)),
                Err(PdfiumError::PdfiumLibraryBindingsAlreadyInitialized) => {
                    return Ok(Pdfium::default());
                }
                Err(_) => {}
            }
        }
    }

    match Pdfium::bind_to_system_library() {
        Ok(bindings) => Ok(Pdfium::new(bindings)),
        Err(PdfiumError::PdfiumLibraryBindingsAlreadyInitialized) => Ok(Pdfium::default()),
        Err(e) => Err(PdfError::Structure(format!(
            "Failed to load Pdfium library (set PDFIUM_LIB_PATH or bundle pdfium.dll): {e}"
        ))),
    }
}

fn render_page_to_dynamic_image(page: &PdfPage, dpi: u32) -> Result<DynamicImage> {
    let scale = (dpi.clamp(36, 600) as f32) / 72.0;
    let target_w = ((page.width().value * scale).round() as i32).max(1);
    let config = PdfRenderConfig::new()
        .set_target_width(target_w)
        .render_form_data(true)
        .render_annotations(true);
    let bitmap = page
        .render_with_config(&config)
        .map_err(|e| PdfError::Structure(format!("Pdfium render failed: {e}")))?;
    bitmap
        .as_image()
        .map_err(|e| PdfError::Structure(format!("Pdfium image error: {e}")))
}

/// Render PDF pages to high-fidelity PNG / JPG / WebP images via Pdfium.
pub fn pdf_to_images<P: AsRef<Path>, Q: AsRef<Path>>(
    input: P,
    output_dir: Q,
    options: &PdfRenderOptions,
) -> Result<Vec<PathBuf>> {
    if options.dpi == 0 {
        return Err(PdfError::InvalidParameter("dpi must be >= 1".into()));
    }
    let pdfium = bind_pdfium(options.pdfium_lib_path.as_deref())?;
    let doc = pdfium
        .load_pdf_from_file(input.as_ref(), None)
        .map_err(|e| PdfError::Structure(format!("Pdfium failed to open PDF: {e}")))?;

    let total = doc.pages().len() as u32;
    if total == 0 {
        return Err(PdfError::Structure("PDF has zero pages".into()));
    }

    let selected: Vec<u32> = match &options.pages {
        Some(list) if !list.is_empty() => {
            for &p in list {
                if p == 0 || p > total {
                    return Err(PdfError::InvalidPageNumber { page: p, max_pages: total });
                }
            }
            list.clone()
        }
        _ => (1..=total).collect(),
    };

    fs::create_dir_all(output_dir.as_ref())?;
    let mut outputs = Vec::with_capacity(selected.len());

    for page_num in selected {
        let page = doc
            .pages()
            .get((page_num - 1) as PdfPageIndex)
            .map_err(|e| PdfError::Structure(format!("Pdfium page access error: {e}")))?;
        let img = render_page_to_dynamic_image(&page, options.dpi)?;
        let out_file = output_dir.as_ref().join(format!(
            "{}_{:03}.{}",
            options.prefix,
            page_num,
            options.format.extension()
        ));
        if options.format == RenderImageFormat::Jpeg {
            img.to_rgb8().save_with_format(&out_file, ImageFormat::Jpeg)?;
        } else {
            img.save_with_format(&out_file, options.format.to_image_format())?;
        }
        outputs.push(out_file);
    }

    Ok(outputs)
}

/// Render all pages of a PDF and stitch them vertically into one high-resolution long image.
pub fn pdf_to_long_image<P: AsRef<Path>, Q: AsRef<Path>>(
    input: P,
    output_path: Q,
    options: &LongImageOptions,
) -> Result<LongImageReport> {
    let pdfium = bind_pdfium(options.pdfium_lib_path.as_deref())?;
    let doc = pdfium
        .load_pdf_from_file(input.as_ref(), None)
        .map_err(|e| PdfError::Structure(format!("Pdfium failed to open PDF: {e}")))?;

    let total = doc.pages().len() as usize;
    if total == 0 {
        return Err(PdfError::Structure("PDF has zero pages".into()));
    }

    let mut rendered: Vec<RgbaImage> = Vec::with_capacity(total);
    let mut max_w = 0u32;
    let mut total_h = 0u32;

    for idx in 0..total {
        let page = doc
            .pages()
            .get(idx as PdfPageIndex)
            .map_err(|e| PdfError::Structure(format!("Pdfium page error: {e}")))?;
        let rgba = render_page_to_dynamic_image(&page, options.dpi)?.to_rgba8();
        max_w = max_w.max(rgba.width());
        total_h = total_h.saturating_add(rgba.height());
        if idx + 1 < total {
            total_h = total_h.saturating_add(options.page_gap_px);
        }
        rendered.push(rgba);
    }

    let mut canvas = RgbaImage::from_pixel(max_w, total_h, Rgba([245, 247, 250, 255]));
    let mut y_cursor = 0u32;
    for page_img in &rendered {
        let x_off = (max_w.saturating_sub(page_img.width())) / 2;
        image::imageops::overlay(&mut canvas, page_img, x_off as i64, y_cursor as i64);
        y_cursor = y_cursor.saturating_add(page_img.height() + options.page_gap_px);
    }

    let out = output_path.as_ref();
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    if options.format == RenderImageFormat::Jpeg {
        DynamicImage::ImageRgba8(canvas)
            .to_rgb8()
            .save_with_format(out, ImageFormat::Jpeg)?;
    } else {
        DynamicImage::ImageRgba8(canvas).save_with_format(out, options.format.to_image_format())?;
    }

    let file_size_bytes = fs::metadata(out)?.len();
    Ok(LongImageReport {
        output_path: out.to_path_buf(),
        page_count: total,
        width_px: max_w,
        height_px: total_h,
        file_size_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Document, Object, Stream};
    use tempfile::tempdir;

    fn make_two_page_pdf(path: &Path) {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let mut kids = Vec::new();
        for i in 1..=2 {
            let content = format!("BT /F1 24 Tf 72 720 Td (High Fidelity Pdfium Page {i}) Tj ET");
            let cid = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
            let pid = doc.add_object(dictionary! {
                "Type" => "Page",
                "Parent" => pages_id,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
                "Contents" => cid,
            });
            kids.push(pid.into());
        }
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => 2,
            }),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        doc.save(path).unwrap();
    }

    #[test]
    fn test_pdfium_high_fidelity_pdf_to_images_and_long_image() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("hf_sample.pdf");
        let out_imgs = dir.path().join("imgs");
        let long_out = dir.path().join("long.png");
        make_two_page_pdf(&pdf);

        let files = pdf_to_images(&pdf, &out_imgs, &PdfRenderOptions { dpi: 120, ..Default::default() }).unwrap();
        assert_eq!(files.len(), 2);
        let img1 = image::open(&files[0]).unwrap();
        assert!(img1.width() > 900 && img1.height() > 1300);

        let long_rep = pdf_to_long_image(&pdf, &long_out, &LongImageOptions { dpi: 120, page_gap_px: 20, ..Default::default() }).unwrap();
        assert_eq!(long_rep.page_count, 2);
        assert!(long_rep.height_px > img1.height() * 2);
        assert!(long_rep.file_size_bytes > 5000);
    }
}
