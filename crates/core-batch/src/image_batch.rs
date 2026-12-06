use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::codecs::webp::WebPEncoder;
use image::imageops::{overlay, FilterType};
use image::{DynamicImage, GenericImageView, ImageEncoder, Rgba, RgbaImage};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::error::BatchError;

/// 目标图片格式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetImageFormat {
    Png,
    Jpeg,
    Webp,
    KeepOriginal,
}

/// 批量缩放模式
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResizeMode {
    None,
    /// 等比缩放到不超过指定宽高
    FitWithin { max_width: u32, max_height: u32 },
    /// 强制缩放到精确宽高
    Exact { width: u32, height: u32 },
    /// 按百分比等比缩放（例如 50.0 表示 50%）
    ScalePercent(f32),
}

/// 并发批量图片处理选项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchImageOptions {
    pub output_dir: PathBuf,
    pub resize: ResizeMode,
    pub format: TargetImageFormat,
    /// 压缩质量（1..=100，JPEG 直接作为画质参数；PNG 映射为压缩等级；WebP 使用纯 Rust 无损编码）
    pub quality: u8,
    pub overwrite: bool,
}

impl Default for BatchImageOptions {
    /// 返回 `image_batch` 结构的默认配置实例。
    fn default() -> Self {
        Self {
            output_dir: PathBuf::from("output"),
            resize: ResizeMode::None,
            format: TargetImageFormat::KeepOriginal,
            quality: 85,
            overwrite: true,
        }
    }
}

/// 单张图片处理结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageProcessItemResult {
    pub input_path: PathBuf,
    pub output_path: PathBuf,
    pub original_dimensions: (u32, u32),
    pub output_dimensions: (u32, u32),
    pub original_bytes: u64,
    pub output_bytes: u64,
}

/// 单张图片处理失败记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageProcessErrorItem {
    pub input_path: PathBuf,
    pub error: String,
}

/// 批量图片处理汇总报告
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchImageReport {
    pub total: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub items: Vec<ImageProcessItemResult>,
    pub errors: Vec<ImageProcessErrorItem>,
}

/// 基于 `image` + `rayon` 并发执行批量图片改尺寸、格式转换（PNG/JPG/WebP）与压缩质量控制
pub fn batch_process_images(
    inputs: &[PathBuf],
    options: &BatchImageOptions,
) -> Result<BatchImageReport, BatchError> {
    if inputs.is_empty() {
        return Err(BatchError::EmptyInput);
    }
    if !(1..=100).contains(&options.quality) {
        return Err(BatchError::InvalidParameter(
            "quality 必须在 1..=100 范围内".to_string(),
        ));
    }

    std::fs::create_dir_all(&options.output_dir)?;

    // 输入路径去重（Windows 文件系统大小写不敏感）：同一路径重复传入只处理一次，
    // 避免幂等的重复选择被误判为「输出文件名冲突」直接拒绝。
    let mut seen_inputs: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut unique_inputs: Vec<&PathBuf> = Vec::with_capacity(inputs.len());
    for input in inputs {
        let key = {
            let s = input.to_string_lossy();
            if cfg!(windows) {
                s.to_lowercase()
            } else {
                s.into_owned()
            }
        };
        if seen_inputs.insert(key) {
            unique_inputs.push(input);
        }
    }

    // 输出文件名只取 stem：不同目录的同名输入会映射到同一路径。
    // par_iter 并发下 File::create 会互相截断覆盖，必须提前拒绝而非静默损坏。
    // Windows 下大小写不敏感：`Photo.png` 与 `photo.png` 在 NTFS 上是同一文件，同样冲突。
    let mut output_names = std::collections::HashSet::new();
    for input in &unique_inputs {
        let fmt = resolve_output_format(input, options.format);
        let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let mut name = format!("{}.{}", stem, format_extension(fmt));
        if cfg!(windows) {
            name = name.to_lowercase();
        }
        if !output_names.insert(name) {
            return Err(BatchError::InvalidParameter(format!(
                "输出文件名冲突: {}.{}（不同目录的同名/大小写同名输入），请分批执行或使用不同文件名",
                stem,
                format_extension(fmt)
            )));
        }
    }

    let outcomes: Vec<Result<ImageProcessItemResult, ImageProcessErrorItem>> = unique_inputs
        .par_iter()
        .map(|&input| {
            process_single_image(input, options).map_err(|err| ImageProcessErrorItem {
                input_path: input.clone(),
                error: err.to_string(),
            })
        })
        .collect();

    let mut items = Vec::new();
    let mut errors = Vec::new();
    for outcome in outcomes {
        match outcome {
            Ok(item) => items.push(item),
            Err(err) => errors.push(err),
        }
    }

    Ok(BatchImageReport {
        total: unique_inputs.len(),
        succeeded: items.len(),
        failed: errors.len(),
        items,
        errors,
    })
}

/// 执行 `process single image` 内部处理逻辑（所属模块：`image_batch`）。
fn process_single_image(
    input: &Path,
    options: &BatchImageOptions,
) -> Result<ImageProcessItemResult, BatchError> {
    if !input.is_file() {
        return Err(BatchError::InputNotFound(input.to_path_buf()));
    }

    let original_bytes = std::fs::metadata(input)?.len();
    let img = image::open(input).map_err(|e| BatchError::ImageError {
        path: input.to_path_buf(),
        message: e.to_string(),
    })?;
    let original_dimensions = img.dimensions();

    let resized = apply_resize(&img, options.resize)?;
    let output_dimensions = resized.dimensions();

    let resolved_format = resolve_output_format(input, options.format);
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| BatchError::InvalidParameter(format!("无法解析文件名: {}", input.display())))?;
    let ext = format_extension(resolved_format);
    let output_path = options.output_dir.join(format!("{stem}.{ext}"));

    if output_path.exists() && !options.overwrite {
        return Err(BatchError::ImageError {
            path: output_path,
            message: "目标文件已存在且 overwrite=false".to_string(),
        });
    }

    save_image_with_quality(&resized, &output_path, resolved_format, options.quality)?;
    let output_bytes = std::fs::metadata(&output_path)?.len();

    Ok(ImageProcessItemResult {
        input_path: input.to_path_buf(),
        output_path,
        original_dimensions,
        output_dimensions,
        original_bytes,
        output_bytes,
    })
}

/// 应用 `resize`（所属模块：`image_batch`）。
fn apply_resize(img: &DynamicImage, mode: ResizeMode) -> Result<DynamicImage, BatchError> {
    match mode {
        ResizeMode::None => Ok(img.clone()),
        ResizeMode::FitWithin {
            max_width,
            max_height,
        } => {
            if max_width == 0 || max_height == 0 {
                return Err(BatchError::InvalidParameter("目标宽高必须大于 0".to_string()));
            }
            let (w, h) = img.dimensions();
            if w <= max_width && h <= max_height {
                Ok(img.clone())
            } else {
                Ok(img.resize(max_width, max_height, FilterType::Lanczos3))
            }
        }
        ResizeMode::Exact { width, height } => {
            if width == 0 || height == 0 {
                return Err(BatchError::InvalidParameter("目标宽高必须大于 0".to_string()));
            }
            Ok(img.resize_exact(width, height, FilterType::Lanczos3))
        }
        ResizeMode::ScalePercent(pct) => {
            if !pct.is_finite() || pct <= 0.0 {
                return Err(BatchError::InvalidParameter("缩放比例必须大于 0".to_string()));
            }
            let (w, h) = img.dimensions();
            let new_w = ((w as f32) * (pct / 100.0)).round().max(1.0) as u32;
            let new_h = ((h as f32) * (pct / 100.0)).round().max(1.0) as u32;
            Ok(img.resize_exact(new_w, new_h, FilterType::Lanczos3))
        }
    }
}

/// 解析确定 `output format`（所属模块：`image_batch`）。
fn resolve_output_format(input: &Path, target: TargetImageFormat) -> TargetImageFormat {
    if target != TargetImageFormat::KeepOriginal {
        return target;
    }
    let ext = input
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" => TargetImageFormat::Jpeg,
        "webp" => TargetImageFormat::Webp,
        _ => TargetImageFormat::Png,
    }
}

/// 格式化 `extension`（所属模块：`image_batch`）。
fn format_extension(fmt: TargetImageFormat) -> &'static str {
    match fmt {
        TargetImageFormat::Png | TargetImageFormat::KeepOriginal => "png",
        TargetImageFormat::Jpeg => "jpg",
        TargetImageFormat::Webp => "webp",
    }
}

/// 保存 `image with quality`（所属模块：`image_batch`）。
fn save_image_with_quality(
    img: &DynamicImage,
    output_path: &Path,
    format: TargetImageFormat,
    quality: u8,
) -> Result<(), BatchError> {
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let file = File::create(output_path)?;
    let writer = BufWriter::new(file);

    match format {
        TargetImageFormat::Jpeg => {
            // 透明通道先与白底合成再编码 JPEG，避免透明 PNG 转 JPG 时透明区域变全黑
            let rgb = if img.color().has_alpha() {
                let rgba = img.to_rgba8();
                let (w, h) = rgba.dimensions();
                let mut out = image::RgbImage::new(w, h);
                for (x, y, px) in rgba.enumerate_pixels() {
                    let a = px[3] as f32 / 255.0;
                    let r = (px[0] as f32 * a + 255.0 * (1.0 - a)).round() as u8;
                    let g = (px[1] as f32 * a + 255.0 * (1.0 - a)).round() as u8;
                    let b = (px[2] as f32 * a + 255.0 * (1.0 - a)).round() as u8;
                    out.put_pixel(x, y, image::Rgb([r, g, b]));
                }
                out
            } else {
                img.to_rgb8()
            };
            let mut encoder = JpegEncoder::new_with_quality(writer, quality);
            encoder
                .encode(
                    rgb.as_raw(),
                    rgb.width(),
                    rgb.height(),
                    image::ExtendedColorType::Rgb8,
                )
                .map_err(|e| BatchError::ImageError {
                    path: output_path.to_path_buf(),
                    message: e.to_string(),
                })?;
        }
        TargetImageFormat::Png | TargetImageFormat::KeepOriginal => {
            let rgba = img.to_rgba8();
            let compression = if quality <= 35 {
                CompressionType::Best
            } else if quality >= 85 {
                CompressionType::Fast
            } else {
                CompressionType::Default
            };
            let encoder = PngEncoder::new_with_quality(writer, compression, PngFilterType::Adaptive);
            encoder
                .write_image(
                    rgba.as_raw(),
                    rgba.width(),
                    rgba.height(),
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|e| BatchError::ImageError {
                    path: output_path.to_path_buf(),
                    message: e.to_string(),
                })?;
        }
        TargetImageFormat::Webp => {
            let rgba = img.to_rgba8();
            let encoder = WebPEncoder::new_lossless(writer);
            encoder
                .encode(
                    rgba.as_raw(),
                    rgba.width(),
                    rgba.height(),
                    image::ExtendedColorType::Rgba8,
                )
                .map_err(|e| BatchError::ImageError {
                    path: output_path.to_path_buf(),
                    message: e.to_string(),
                })?;
        }
    }

    Ok(())
}

/// 垂直拼接水平对齐方式
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HorizontalAlign {
    Left,
    Center,
    Right,
}

/// 长图垂直拼接选项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StitchOptions {
    /// 相邻图片之间的垂直间距（像素）
    pub spacing_px: u32,
    /// 画布背景色 RGBA（默认纯白）
    pub background_rgba: [u8; 4],
    /// 不同宽度图片的水平对齐方式
    pub align: HorizontalAlign,
    /// 可选统一宽度（像素）；若设置则所有图片按比例缩放到该宽度后再拼接
    pub normalize_width: Option<u32>,
    /// 输出格式
    pub format: TargetImageFormat,
    /// 压缩质量（1..=100）
    pub quality: u8,
}

impl Default for StitchOptions {
    /// 返回 `image_batch` 结构的默认配置实例。
    fn default() -> Self {
        Self {
            spacing_px: 0,
            background_rgba: [255, 255, 255, 255],
            align: HorizontalAlign::Center,
            normalize_width: None,
            format: TargetImageFormat::Png,
            quality: 90,
        }
    }
}

/// 长图拼接输出结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StitchResult {
    pub output_path: PathBuf,
    pub image_count: usize,
    pub width: u32,
    pub height: u32,
    pub file_size_bytes: u64,
}

/// 将多张图片按顺序垂直拼接为一张高清长图，支持自定义间距、对齐与背景色
pub fn stitch_long_image(
    inputs: &[PathBuf],
    output: &Path,
    options: &StitchOptions,
) -> Result<StitchResult, BatchError> {
    if inputs.is_empty() {
        return Err(BatchError::EmptyInput);
    }
    if !(1..=100).contains(&options.quality) {
        return Err(BatchError::InvalidParameter(
            "quality 必须在 1..=100 范围内".to_string(),
        ));
    }
    if let Some(w) = options.normalize_width {
        if w == 0 {
            return Err(BatchError::InvalidParameter(
                "normalize_width 必须大于 0".to_string(),
            ));
        }
    }

    let mut loaded: Vec<RgbaImage> = Vec::with_capacity(inputs.len());
    for path in inputs {
        if !path.is_file() {
            return Err(BatchError::InputNotFound(path.clone()));
        }
        let img = image::open(path).map_err(|e| BatchError::ImageError {
            path: path.clone(),
            message: e.to_string(),
        })?;
        let processed = if let Some(target_w) = options.normalize_width {
            let (w, h) = img.dimensions();
            if w != target_w {
                let target_h = ((h as f64) * (target_w as f64) / (w as f64))
                    .round()
                    .max(1.0) as u32;
                img.resize_exact(target_w, target_h, FilterType::Lanczos3)
                    .to_rgba8()
            } else {
                img.to_rgba8()
            }
        } else {
            img.to_rgba8()
        };
        loaded.push(processed);
    }

    let canvas_width = loaded.iter().map(|i| i.width()).max().unwrap_or(1);
    let total_img_height: u32 = loaded
        .iter()
        .try_fold(0u32, |acc, img| acc.checked_add(img.height()))
        .ok_or_else(|| BatchError::InvalidParameter("拼接后长图高度溢出 u32".to_string()))?;
    let total_spacing = options
        .spacing_px
        .checked_mul(loaded.len().saturating_sub(1) as u32)
        .ok_or_else(|| BatchError::InvalidParameter("间距总高度溢出 u32".to_string()))?;
    let canvas_height = total_img_height
        .checked_add(total_spacing)
        .ok_or_else(|| BatchError::InvalidParameter("画布总高度溢出 u32".to_string()))?;

    let mut canvas =
        RgbaImage::from_pixel(canvas_width, canvas_height, Rgba(options.background_rgba));

    let mut cursor_y: i64 = 0;
    for img in &loaded {
        let x: i64 = match options.align {
            HorizontalAlign::Left => 0,
            HorizontalAlign::Center => ((canvas_width - img.width()) / 2) as i64,
            HorizontalAlign::Right => (canvas_width - img.width()) as i64,
        };
        overlay(&mut canvas, img, x, cursor_y);
        cursor_y += (img.height() + options.spacing_px) as i64;
    }

    let dyn_img = DynamicImage::ImageRgba8(canvas);
    let out_fmt = resolve_output_format(output, options.format);
    save_image_with_quality(&dyn_img, output, out_fmt, options.quality)?;

    let file_size_bytes = std::fs::metadata(output)?.len();
    Ok(StitchResult {
        output_path: output.to_path_buf(),
        image_count: loaded.len(),
        width: canvas_width,
        height: canvas_height,
        file_size_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_solid_png(path: &Path, width: u32, height: u32, rgba: [u8; 4]) {
        let img = RgbaImage::from_pixel(width, height, Rgba(rgba));
        img.save(path).unwrap();
    }

    #[test]
    fn test_batch_process_images_parallel_resize_and_convert() {
        let dir = tempfile::tempdir().unwrap();
        let img1 = dir.path().join("photo1.png");
        let img2 = dir.path().join("photo2.png");
        write_solid_png(&img1, 200, 100, [255, 0, 0, 255]);
        write_solid_png(&img2, 100, 200, [0, 128, 255, 255]);

        // 1. 并发转 JPEG + 等比缩放 + 质量控制
        let jpg_dir = dir.path().join("out_jpg");
        let jpg_opts = BatchImageOptions {
            output_dir: jpg_dir.clone(),
            resize: ResizeMode::FitWithin {
                max_width: 100,
                max_height: 100,
            },
            format: TargetImageFormat::Jpeg,
            quality: 75,
            overwrite: true,
        };
        let jpg_report = batch_process_images(&[img1.clone(), img2.clone()], &jpg_opts).unwrap();
        assert_eq!(jpg_report.total, 2);
        assert_eq!(jpg_report.succeeded, 2);
        assert_eq!(jpg_report.failed, 0);
        for item in &jpg_report.items {
            assert_eq!(item.output_path.extension().unwrap(), "jpg");
            assert!(item.output_dimensions.0 <= 100);
            assert!(item.output_dimensions.1 <= 100);
            assert!(item.output_bytes > 0);
        }

        // 2. 并发转 WebP
        let webp_dir = dir.path().join("out_webp");
        let webp_opts = BatchImageOptions {
            output_dir: webp_dir,
            resize: ResizeMode::ScalePercent(50.0),
            format: TargetImageFormat::Webp,
            quality: 90,
            overwrite: true,
        };
        let webp_report = batch_process_images(&[img1, img2], &webp_opts).unwrap();
        assert_eq!(webp_report.succeeded, 2);
        for item in &webp_report.items {
            assert_eq!(item.output_path.extension().unwrap(), "webp");
            let loaded = image::open(&item.output_path).unwrap();
            assert_eq!(loaded.dimensions(), item.output_dimensions);
        }
    }

    #[test]
    fn test_stitch_long_image_vertical_with_spacing() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().join("p1.png");
        let mid = dir.path().join("p2.png");
        let bot = dir.path().join("p3.png");
        write_solid_png(&top, 120, 40, [255, 0, 0, 255]);
        write_solid_png(&mid, 80, 50, [0, 255, 0, 255]);
        write_solid_png(&bot, 100, 30, [0, 0, 255, 255]);

        let out = dir.path().join("long.png");
        let opts = StitchOptions {
            spacing_px: 10,
            background_rgba: [240, 240, 240, 255],
            align: HorizontalAlign::Center,
            normalize_width: None,
            format: TargetImageFormat::Png,
            quality: 90,
        };
        let res = stitch_long_image(&[top, mid, bot], &out, &opts).unwrap();
        assert_eq!(res.image_count, 3);
        assert_eq!(res.width, 120);
        // 40 + 50 + 30 + 10 * 2 = 140
        assert_eq!(res.height, 140);

        let stitched = image::open(&out).unwrap().to_rgba8();
        // 第一张图内部像素应为红色
        assert_eq!(stitched.get_pixel(60, 10).0, [255, 0, 0, 255]);
        // 第一与第二张图间距区域 (y=45) 应为背景浅灰
        assert_eq!(stitched.get_pixel(60, 45).0, [240, 240, 240, 255]);
        // 第二张图居中区域 (y=60) 应为绿色
        assert_eq!(stitched.get_pixel(60, 60).0, [0, 255, 0, 255]);
        // 第三张图区域 (y=120) 应为蓝色
        assert_eq!(stitched.get_pixel(60, 120).0, [0, 0, 255, 255]);
    }
}
