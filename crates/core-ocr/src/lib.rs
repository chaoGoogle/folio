//! 纯 Rust 原生 ONNX Runtime（DirectML 全显卡加速 / 多核 CPU）OCR 与版面重建引擎。
//! - 通过 `ort` 的 `load-dynamic` 按需加载插件目录中的 `onnxruntime.dll`，保持主程序极简体积。
//! - 完整实现飞桨 PP-OCRv4 DBNet 文本检测、批处理 CTC 文本识别、XY-Cut 多栏阅读顺序恢复、
//!   非文本插图区域自动裁切嵌回、跨列合并单元格表格重建，以及 Word / Markdown / 纯文本 / 双层可搜索 PDF 四大输出能力。

pub mod layout;
pub use layout::{LayoutRegion, StructuredTable, TableCell};

use image::{imageops::FilterType, DynamicImage, GenericImageView, ImageFormat};
use ort::environment::Environment;
use ort::session::{builder::GraphOptimizationLevel, Session};
use ort::value::Tensor;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Instant;
use thiserror::Error;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

/// 原生 OCR 引擎统一错误类型。
#[derive(Debug, Error)]
pub enum OcrError {
    #[error("I/O 错误: {0}")]
    Io(#[from] std::io::Error),

    #[error("图像处理错误: {0}")]
    Image(#[from] image::ImageError),

    #[error("ONNX Runtime 推理错误: {0}")]
    Ort(String),

    #[error("ZIP 打包错误: {0}")]
    Zip(#[from] zip::result::ZipError),

    #[error("无效输入或缺失模型资产: {0}")]
    InvalidInput(String),
}

/// 原生 OCR 引擎结果别名。
pub type Result<T> = std::result::Result<T, OcrError>;

/// 原生 ONNX OCR 引擎初始化配置。
#[derive(Debug, Clone)]
pub struct OcrEngineConfig {
    /// 动态库 `onnxruntime.dll`（或 Linux/macOS 动态库）路径。
    pub dll_path: PathBuf,
    /// 飞桨 PP-OCRv4 文本检测模型路径（`ch_PP-OCRv4_det_infer.onnx`）。
    pub det_model_path: PathBuf,
    /// 飞桨 PP-OCRv4 文本识别模型路径（`ch_PP-OCRv4_rec_infer.onnx`）。
    pub rec_model_path: PathBuf,
    /// 飞桨字符字典文件路径（`ppocr_keys_v1.txt`）。
    pub dict_path: PathBuf,
    /// 期望计算后端：`auto`（优先 DirectML GPU）、`gpu`（强制 DirectML）或 `cpu`。
    pub device_mode: String,
    /// 可选：YOLOv8-Layout 版面分析模型路径（`yolov8n_layout_general6.onnx`）。
    pub layout_model_path: Option<PathBuf>,
    /// 可选：SLANet_plus 表格结构识别模型路径（`slanet-plus.onnx`）。
    pub table_model_path: Option<PathBuf>,
    /// CPU 回退推理时的线程数上限。
    pub cpu_threads: usize,
}

/// 单条 OCR 识别文本行及其在原始页面中的像素包围盒。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrLine {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
    pub text: String,
    pub score: f32,
}

/// 从扫描页面中检出并裁切出的非文本插图区域（PNG 字节流 + 页面坐标）。
#[derive(Debug, Clone)]
pub struct ExtractedFigure {
    pub x0: u32,
    pub y0: u32,
    pub x1: u32,
    pub y1: u32,
    pub width_px: u32,
    pub height_px: u32,
    pub png_bytes: Vec<u8>,
}

/// 单页完整版面识别结果（包含页面尺寸、按阅读顺序排列的文本行与裁切插图）。
#[derive(Debug, Clone)]
pub struct OcrPageResult {
    pub width: u32,
    pub height: u32,
    pub lines: Vec<OcrLine>,
    pub figures: Vec<ExtractedFigure>,
    pub regions: Vec<LayoutRegion>,
    pub tables: Vec<StructuredTable>,
}

/// 单次整份文档 OCR 转换汇总结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrDocxSummary {
    pub page_count: usize,
    pub line_count: usize,
    pub table_count: usize,
    pub figure_count: usize,
    pub actual_device: String,
    pub fallback_reason: Option<String>,
}

/// 单次 OCR 转 Markdown 汇总结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrMarkdownSummary {
    pub page_count: usize,
    pub line_count: usize,
    pub figure_count: usize,
    pub assets_dir: Option<PathBuf>,
    pub actual_device: String,
    pub fallback_reason: Option<String>,
}

/// 单次 OCR 纯文本提取汇总结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrTextSummary {
    pub page_count: usize,
    pub line_count: usize,
    pub char_count: usize,
    pub text_preview: String,
    pub actual_device: String,
    pub fallback_reason: Option<String>,
}

/// 只缓存成功初始化的 Environment；失败不写入，允许下次调用重试（如 DLL 被占用或插件升级中）。
static ORT_ENV: OnceLock<Environment> = OnceLock::new();
#[cfg(target_os = "windows")]
static DIRECTML_MODULE: OnceLock<usize> = OnceLock::new();

/// 在 Windows 上优先将插件目录随附的新版 `DirectML.dll` (1.15.4) 预加载到当前进程，
/// 避免 `onnxruntime.dll` 命中旧版 `C:\Windows\System32\directml.dll` 触发 `0x887A0004`。
#[cfg(target_os = "windows")]
fn preload_bundled_directml(onnx_dll_path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    extern "system" {
        fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut std::ffi::c_void;
    }
    let Some(parent) = onnx_dll_path.parent() else {
        return;
    };
    let dml_path = parent.join("DirectML.dll");
    if !dml_path.is_file() {
        return;
    }
    let _ = DIRECTML_MODULE.get_or_init(|| {
        let wide: Vec<u16> = dml_path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
        handle as usize
    });
}

/// 确保 ONNX Runtime 动态库仅初始化一次并返回全局 Environment 引用。
fn ensure_ort_env(dll_path: &Path) -> Result<&'static Environment> {
    if !dll_path.is_file() {
        return Err(OcrError::InvalidInput(format!(
            "未找到 ONNX Runtime 动态库: {}",
            dll_path.display()
        )));
    }
    #[cfg(target_os = "windows")]
    preload_bundled_directml(dll_path);
    if let Some(env) = ORT_ENV.get() {
        return Ok(env);
    }
    // 先尝试初始化，成功后再写入 OnceLock：失败不固化，下一次调用可重试。
    let env = ort::init_from(dll_path)
        .map_err(|e| OcrError::Ort(format!("加载 ONNX Runtime 动态库失败: {}", e)))?
        .build()
        .map_err(|e| OcrError::Ort(format!("初始化 ONNX Runtime 环境失败: {}", e)))?;
    Ok(ORT_ENV.get_or_init(|| env))
}

/// 原生 ONNX Runtime OCR 引擎实例，持有检测/识别双会话与字符字典。
pub struct NativeOcrEngine {
    det_session: Session,
    rec_session: Session,
    layout_session: Option<Session>,
    table_session: Option<Session>,
    dict: Vec<String>,
    actual_device: String,
    fallback_reason: Option<String>,
}

impl NativeOcrEngine {
    /// 根据配置加载 ONNX Runtime 动态库、构建 DirectML/CPU 推理会话并加载字典。
    pub fn load(cfg: &OcrEngineConfig) -> Result<Self> {
        let env = ensure_ort_env(&cfg.dll_path)?;
        if !cfg.det_model_path.is_file() {
            return Err(OcrError::InvalidInput(format!(
                "缺少文本检测模型: {}",
                cfg.det_model_path.display()
            )));
        }
        if !cfg.rec_model_path.is_file() {
            return Err(OcrError::InvalidInput(format!(
                "缺少文本识别模型: {}",
                cfg.rec_model_path.display()
            )));
        }
        let dict = load_dictionary(&cfg.dict_path)?;
        let threads = cfg.cpu_threads.clamp(1, 16);
        let req_mode = cfg.device_mode.trim().to_ascii_lowercase();

        let (det_session, rec_session, actual_device, fallback_reason) = if req_mode == "cpu" {
            let det = build_cpu_session(env, &cfg.det_model_path, threads)?;
            let rec = build_cpu_session(env, &cfg.rec_model_path, threads)?;
            (det, rec, "cpu".to_string(), None)
        } else {
            match (
                build_directml_session(env, &cfg.det_model_path, threads),
                build_directml_session(env, &cfg.rec_model_path, threads),
            ) {
                (Ok(det), Ok(rec)) => (det, rec, "directml".to_string(), None),
                (d_res, r_res) => {
                    let err_msg = match (d_res.err(), r_res.err()) {
                        (Some(OcrError::Ort(s)), _) | (_, Some(OcrError::Ort(s))) => s,
                        (Some(e), _) | (_, Some(e)) => e.to_string(),
                        _ => "DirectML GPU 加速初始化不可用".to_string(),
                    };
                    if req_mode == "gpu" {
                        return Err(OcrError::Ort(format!(
                            "强制 GPU (DirectML) 模式初始化失败：{}（可切换为「自动」或「CPU 多线程」）",
                            err_msg
                        )));
                    }
                    let det = build_cpu_session(env, &cfg.det_model_path, threads)?;
                    let rec = build_cpu_session(env, &cfg.rec_model_path, threads)?;
                    (det, rec, "cpu".to_string(), Some(err_msg))
                }
            }
        };

        let load_opt_session = |opt_path: &Option<PathBuf>| -> Option<Session> {
            let p = opt_path.as_deref()?;
            if !p.is_file() {
                return None;
            }
            if actual_device == "directml" {
                build_directml_session(env, p, threads)
                    .or_else(|_| build_cpu_session(env, p, threads))
                    .ok()
            } else {
                build_cpu_session(env, p, threads).ok()
            }
        };
        let layout_session = load_opt_session(&cfg.layout_model_path);
        let table_session = load_opt_session(&cfg.table_model_path);

        Ok(Self {
            det_session,
            rec_session,
            layout_session,
            table_session,
            dict,
            actual_device,
            fallback_reason,
        })
    }

    /// 返回当前实际生效的推理后端标识（`directml` 或 `cpu`）。
    pub fn actual_device(&self) -> &str {
        &self.actual_device
    }

    /// 返回从 GPU 自动回退至 CPU 时的原因说明（无回退时为 `None`）。
    pub fn fallback_reason(&self) -> Option<&str> {
        self.fallback_reason.as_deref()
    }

    /// 对单页图像执行 DBNet 检测 + 批处理识别 + 非文本插图区域提取，返回完整版面结构。
    pub fn recognize_page(&mut self, img: &DynamicImage) -> Result<OcrPageResult> {
        let (w, h) = img.dimensions();
        let boxes = self.detect_text_boxes(img)?;
        let lines = if boxes.is_empty() {
            Vec::new()
        } else {
            self.recognize_cropped_boxes(img, &boxes)?
        };
        let mut regions = Vec::new();
        let mut tables = Vec::new();
        let mut figures = Vec::new();

        if let Some(ref mut lsess) = self.layout_session {
            if let Ok(det_regions) = layout::run_yolov8_layout(lsess, img) {
                regions = det_regions;
            }
        }

        if !regions.is_empty() {
            for r in &regions {
                if matches!(r.label.as_str(), "Figure" | "Equation")
                    && r.x1 > r.x0 + 36
                    && r.y1 > r.y0 + 28
                {
                    let crop = img.crop_imm(r.x0, r.y0, r.x1 - r.x0, r.y1 - r.y0);
                    let mut buf = Cursor::new(Vec::new());
                    if crop.write_to(&mut buf, ImageFormat::Png).is_ok() {
                        figures.push(ExtractedFigure {
                            x0: r.x0,
                            y0: r.y0,
                            x1: r.x1,
                            y1: r.y1,
                            width_px: r.x1 - r.x0,
                            height_px: r.y1 - r.y0,
                            png_bytes: buf.into_inner(),
                        });
                    }
                } else if r.label == "Table" {
                    if let Some(ref mut tsess) = self.table_session {
                        if let Ok(Some(st)) = layout::run_slanet_table(tsess, img, [r.x0, r.y0, r.x1, r.y1], &lines) {
                            tables.push(st);
                        }
                    }
                }
            }
        } else {
            figures = detect_non_text_figures(img, &boxes);
        }

        Ok(OcrPageResult {
            width: w,
            height: h,
            lines,
            figures,
            regions,
            tables,
        })
    }

    /// 对单页图像执行 DBNet 文本检测 + 批处理 CTC 文字识别，返回文本行列表。
    pub fn recognize_image(&mut self, img: &DynamicImage) -> Result<Vec<OcrLine>> {
        Ok(self.recognize_page(img)?.lines)
    }

    /// 使用 PP-OCRv4 DBNet 检测图像中的文本行包围盒。
    fn detect_text_boxes(&mut self, img: &DynamicImage) -> Result<Vec<[u32; 4]>> {
        let (orig_w, orig_h) = img.dimensions();
        if orig_w < 4 || orig_h < 4 {
            return Ok(Vec::new());
        }

        // 提升检测长边至 1536px + 双三次插值 + OpenCV BGR 通道，显著提升密集小字号中文检出率
        let max_side = 1536.0f32;
        let ratio = if (orig_w.max(orig_h) as f32) > max_side {
            max_side / (orig_w.max(orig_h) as f32)
        } else {
            1.0
        };
        let resize_w = (((orig_w as f32 * ratio) / 32.0).round().max(1.0) as u32) * 32;
        let resize_h = (((orig_h as f32 * ratio) / 32.0).round().max(1.0) as u32) * 32;

        let resized = img.resize_exact(resize_w, resize_h, FilterType::CatmullRom).to_rgb8();
        let hw = (resize_h * resize_w) as usize;
        let mut input_data = vec![0.0f32; 3 * hw];
        const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
        const STD: [f32; 3] = [0.229, 0.224, 0.225];

        for y in 0..resize_h as usize {
            for x in 0..resize_w as usize {
                let px = resized.get_pixel(x as u32, y as u32);
                let idx = y * (resize_w as usize) + x;
                // PaddleOCR DBNet 训练输入为 OpenCV BGR 通道顺序
                input_data[idx] = (px[2] as f32 / 255.0 - MEAN[0]) / STD[0];
                input_data[hw + idx] = (px[1] as f32 / 255.0 - MEAN[1]) / STD[1];
                input_data[2 * hw + idx] = (px[0] as f32 / 255.0 - MEAN[2]) / STD[2];
            }
        }

        let tensor = Tensor::from_array((
            [1usize, 3, resize_h as usize, resize_w as usize],
            input_data,
        ))
        .map_err(|e| OcrError::Ort(e.to_string()))?;

        let outputs = self
            .det_session
            .run(ort::inputs![tensor])
            .map_err(|e| OcrError::Ort(format!("DBNet 检测推理失败: {}", e)))?;

        let (_shape, prob_slice) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| OcrError::Ort(format!("提取 DBNet 输出失败: {}", e)))?;

        let raw_boxes = extract_connected_boxes(prob_slice, resize_w as usize, resize_h as usize, 0.30, 0.50);

        let scale_x = orig_w as f32 / resize_w as f32;
        let scale_y = orig_h as f32 / resize_h as f32;

        let mut mapped = Vec::with_capacity(raw_boxes.len());
        for [bx0, by0, bx1, by1] in raw_boxes {
            let bw = (bx1.saturating_sub(bx0)).max(1) as f32;
            let bh = (by1.saturating_sub(by0)).max(1) as f32;
            // 按 DBNet Vatti 面积/周长反收缩公式 d = area * 1.5 / perimeter 估算扩张量，确保上下界恒满足 min <= max 防 panic
            let unclip_d = ((bw * bh * 1.5) / (2.0 * (bw + bh))).clamp(1.5, (bh * 0.55).max(2.5));
            let pad_x = (unclip_d * 1.15).max(3.0);
            let pad_y = (unclip_d * 0.95).max(2.5);
            let x0 = ((bx0 as f32 - pad_x).max(0.0) * scale_x).floor() as u32;
            let y0 = ((by0 as f32 - pad_y).max(0.0) * scale_y).floor() as u32;
            let x1 = (((bx1 as f32 + pad_x).min(resize_w as f32)) * scale_x).ceil() as u32;
            let y1 = (((by1 as f32 + pad_y).min(resize_h as f32)) * scale_y).ceil() as u32;
            let x1 = x1.min(orig_w);
            let y1 = y1.min(orig_h);
            if x1 > x0 + 3 && y1 > y0 + 3 && bw >= 3.0 {
                mapped.push([x0, y0, x1, y1]);
            }
        }

        // 使用严格全序键（按 12px 垂直行桶 + X 坐标 + 原始 Y 坐标），彻底避免 Rust driftsort 非传递性 panic
        mapped.sort_by_key(|b| (b[1] / 12, b[0], b[1]));
        Ok(mapped)
    }

    /// 将检测到的文本区域按批次（GPU 16 / CPU 8）送入 PP-OCRv4 识别模型并执行 CTC 解码。
    fn recognize_cropped_boxes(
        &mut self,
        img: &DynamicImage,
        boxes: &[[u32; 4]],
    ) -> Result<Vec<OcrLine>> {
        const REC_H: usize = 48;
        let batch_size = if self.actual_device == "directml" { 16 } else { 8 };

        let mut indexed: Vec<(usize, [u32; 4], f32)> = boxes
            .iter()
            .enumerate()
            .map(|(idx, &b)| {
                let w = (b[2].saturating_sub(b[0])).max(1) as f32;
                let h = (b[3].saturating_sub(b[1])).max(1) as f32;
                (idx, b, w / h)
            })
            .collect();
        indexed.sort_by(|a, b| a.2.total_cmp(&b.2));

        let mut results: Vec<Option<OcrLine>> = vec![None; boxes.len()];

        for chunk in indexed.chunks(batch_size) {
            let mut max_w = 320usize;
            let mut resized_crops = Vec::with_capacity(chunk.len());
            for &(_, b, ratio) in chunk {
                let target_w = ((REC_H as f32 * ratio).ceil() as usize).clamp(16, 3200);
                if target_w > max_w {
                    max_w = target_w;
                }
                let crop = img.crop_imm(b[0], b[1], b[2] - b[0], b[3] - b[1]);
                let rgb = crop.resize_exact(target_w as u32, REC_H as u32, FilterType::CatmullRom).to_rgb8();
                resized_crops.push((target_w, rgb));
            }
            max_w = ((max_w + 31) / 32) * 32;

            let bsz = chunk.len();
            let plane = REC_H * max_w;
            let mut batch_buf = vec![0.0f32; bsz * 3 * plane];

            for (bi, (tw, rgb)) in resized_crops.iter().enumerate() {
                let base = bi * 3 * plane;
                for y in 0..REC_H {
                    for x in 0..*tw {
                        let px = rgb.get_pixel(x as u32, y as u32);
                        let off = y * max_w + x;
                        // PaddleOCR PP-OCRv4 识别模型按 OpenCV BGR 顺序训练
                        batch_buf[base + off] = (px[2] as f32 / 255.0 - 0.5) / 0.5;
                        batch_buf[base + plane + off] = (px[1] as f32 / 255.0 - 0.5) / 0.5;
                        batch_buf[base + 2 * plane + off] = (px[0] as f32 / 255.0 - 0.5) / 0.5;
                    }
                }
            }

            let tensor = Tensor::from_array(([bsz, 3usize, REC_H, max_w], batch_buf))
                .map_err(|e| OcrError::Ort(e.to_string()))?;
            let outputs = self
                .rec_session
                .run(ort::inputs![tensor])
                .map_err(|e| OcrError::Ort(format!("PP-OCRv4 文本识别推理失败: {}", e)))?;

            let (shape, logits) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| OcrError::Ort(format!("提取识别结果张量失败: {}", e)))?;
            if shape.len() != 3 {
                return Err(OcrError::Ort(format!("识别输出维度异常: {:?}", shape)));
            }
            let seq_len = shape[1] as usize;
            let num_classes = shape[2] as usize;

            for (bi, &(orig_idx, b, _)) in chunk.iter().enumerate() {
                let sample_offset = bi * seq_len * num_classes;
                let sample = &logits[sample_offset..sample_offset + seq_len * num_classes];
                let (text, score) = ctc_greedy_decode(sample, seq_len, num_classes, &self.dict);
                let trimmed = text.trim().to_string();
                if !trimmed.is_empty() && score >= 0.45 {
                    results[orig_idx] = Some(OcrLine {
                        x0: b[0],
                        y0: b[1],
                        x1: b[2],
                        y1: b[3],
                        text: trimmed,
                        score,
                    });
                }
            }
        }

        Ok(results.into_iter().flatten().collect())
    }

    /// 批量识别多页渲染图像并重建为保留多栏、标题、插图与合并单元格表格的可编辑 `.docx` 文档。
    pub fn ocr_images_to_docx<F>(
        &mut self,
        page_images: &[PathBuf],
        out_docx: &Path,
        mut on_progress: F,
    ) -> Result<OcrDocxSummary>
    where
        F: FnMut(u8, String),
    {
        let pages = self.recognize_pages_batch(page_images, &mut on_progress)?;
        let total_lines: usize = pages.iter().map(|p| p.lines.len()).sum();
        let total_figures: usize = pages.iter().map(|p| p.figures.len()).sum();
        ensure_ocr_content(total_lines, total_figures, "Word")?;

        on_progress(
            94,
            format!(
                "已识别 {} 页（{} 行文字 · {} 幅插图），正在重建 Word 排版与表格…",
                pages.len(),
                total_lines,
                total_figures
            ),
        );
        let table_count = write_ocr_pages_to_docx(&pages, out_docx)?;
        on_progress(98, "原生 OCR 排版重建完成，正在执行质量体检…".to_string());

        Ok(OcrDocxSummary {
            page_count: pages.len(),
            line_count: total_lines,
            table_count,
            figure_count: total_figures,
            actual_device: self.actual_device.clone(),
            fallback_reason: self.fallback_reason.clone(),
        })
    }

    /// 批量识别多页图像并输出结构化 Markdown（自动提取插图至 `<文件名>_assets/` 目录）。
    pub fn ocr_images_to_markdown<F>(
        &mut self,
        page_images: &[PathBuf],
        out_md: &Path,
        mut on_progress: F,
    ) -> Result<OcrMarkdownSummary>
    where
        F: FnMut(u8, String),
    {
        let pages = self.recognize_pages_batch(page_images, &mut on_progress)?;
        let total_lines: usize = pages.iter().map(|p| p.lines.len()).sum();
        let total_figures: usize = pages.iter().map(|p| p.figures.len()).sum();
        ensure_ocr_content(total_lines, total_figures, "Markdown")?;
        on_progress(94, format!("已识别 {} 页共 {} 行，正在生成 Markdown 与插图资源…", pages.len(), total_lines));
        let (figure_count, assets_dir) = write_ocr_pages_to_markdown(&pages, out_md)?;
        on_progress(99, "原生 OCR 导出 Markdown 完成".to_string());

        Ok(OcrMarkdownSummary {
            page_count: pages.len(),
            line_count: total_lines,
            figure_count,
            assets_dir,
            actual_device: self.actual_device.clone(),
            fallback_reason: self.fallback_reason.clone(),
        })
    }

    /// 批量识别多页图像并提取纯文本（写出 `.txt` 并返回正文预览）。
    pub fn ocr_images_to_text<F>(
        &mut self,
        page_images: &[PathBuf],
        out_txt: &Path,
        mut on_progress: F,
    ) -> Result<OcrTextSummary>
    where
        F: FnMut(u8, String),
    {
        let pages = self.recognize_pages_batch(page_images, &mut on_progress)?;
        let total_lines: usize = pages.iter().map(|p| p.lines.len()).sum();
        ensure_ocr_content(total_lines, 0, "纯文本")?;
        let mut full_text = String::new();
        for (idx, page) in pages.iter().enumerate() {
            if idx > 0 {
                full_text.push_str(&format!("\n\n--- 第 {} 页 ---\n\n", idx + 1));
            }
            for col in split_columns_xy_cut(&page.lines, page.width) {
                for raw_row in group_lines_into_rows(&col) {
                    let merged_row = merge_adjacent_row_fragments(&raw_row);
                    let mut line_str = String::new();
                    for seg in &merged_row {
                        line_str = join_text_fragments(&line_str, &seg.text);
                    }
                    full_text.push_str(&line_str);
                    full_text.push('\n');
                }
            }
        }
        if let Some(parent) = out_txt.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        fs::write(out_txt, full_text.as_bytes())?;
        let char_count = full_text.chars().count();
        let preview: String = full_text.chars().take(600).collect();
        on_progress(99, "原生 OCR 纯文本提取完成".to_string());

        Ok(OcrTextSummary {
            page_count: pages.len(),
            line_count: total_lines,
            char_count,
            text_preview: preview,
            actual_device: self.actual_device.clone(),
            fallback_reason: self.fallback_reason.clone(),
        })
    }

    /// 批量识别扫描页面并合成为带隐形可搜索文字层的双层 PDF（保留原图像清晰度 + 支持 Ctrl+F 与复制）。
    pub fn ocr_images_to_searchable_pdf<F>(
        &mut self,
        page_images: &[PathBuf],
        out_pdf: &Path,
        mut on_progress: F,
    ) -> Result<OcrDocxSummary>
    where
        F: FnMut(u8, String),
    {
        if page_images.is_empty() {
            return Err(OcrError::InvalidInput("未提供可识别的页面图像".to_string()));
        }
        let pages = self.recognize_pages_batch(page_images, &mut on_progress)?;
        let total_lines: usize = pages.iter().map(|p| p.lines.len()).sum();
        ensure_ocr_content(total_lines, 0, "可搜索 PDF")?;
        on_progress(93, format!("正在封装 {} 页双层可搜索 PDF（保留高清扫描图层 + 隐形文本层）…", pages.len()));
        write_searchable_pdf(page_images, &pages, out_pdf)?;
        on_progress(99, "双层可搜索 PDF 生成完成".to_string());

        Ok(OcrDocxSummary {
            page_count: pages.len(),
            line_count: total_lines,
            table_count: 0,
            figure_count: 0,
            actual_device: self.actual_device.clone(),
            fallback_reason: self.fallback_reason.clone(),
        })
    }

    /// 内部公共方法：逐页执行原生 OCR 与插图区域检测并实时回调进度。
    fn recognize_pages_batch<F>(&mut self, page_images: &[PathBuf], on_progress: &mut F) -> Result<Vec<OcrPageResult>>
    where
        F: FnMut(u8, String),
    {
        if page_images.is_empty() {
            return Err(OcrError::InvalidInput("未提供可识别的页面图像".to_string()));
        }
        let total_pages = page_images.len();
        let dev_cn = if self.actual_device == "directml" {
            "DirectML 全显卡加速"
        } else {
            "多核 CPU 原生推理"
        };

        let mut all_pages = Vec::with_capacity(total_pages);
        for (idx, img_path) in page_images.iter().enumerate() {
            let t0 = Instant::now();
            let img = image::open(img_path)?;
            let page_res = self.recognize_page(&img)?;
            all_pages.push(page_res);
            let dt = t0.elapsed().as_secs_f32();
            let pct = (45 + ((idx + 1) * 45 / total_pages)).min(90) as u8;
            on_progress(
                pct,
                format!(
                    "原生 OCR 已识别第 {}/{} 页（{} · {:.2}s/页）…",
                    idx + 1,
                    total_pages,
                    dev_cn,
                    dt
                ),
            );
        }
        Ok(all_pages)
    }
}

/// 构建真正启用 DirectML（优先高性能独显，强制 error_on_failure 禁止静默回退 CPU）的 ONNX Runtime 会话。
fn build_directml_session(env: &Environment, model_path: &Path, _threads: usize) -> Result<Session> {
    #[cfg(target_os = "windows")]
    {
        // DirectML 官方硬性要求：必须关闭 memory_pattern 与 parallel_execution，且调用 error_on_failure 避免静默回退 CPU
        let candidates = [
            ort::ep::DirectML::default()
                .with_performance_preference(ort::ep::directml::PerformancePreference::HighPerformance)
                .build()
                .error_on_failure(),
            ort::ep::DirectML::default()
                .with_device_id(0)
                .build()
                .error_on_failure(),
            ort::ep::DirectML::default()
                .with_device_id(1)
                .build()
                .error_on_failure(),
        ];
        let mut last_err = String::from("DirectML 执行提供器不可用");
        for ep in candidates {
            let attempt = (|| -> std::result::Result<Session, String> {
                Session::builder(env)
                    .map_err(|e| e.to_string())?
                    .with_memory_pattern(false)
                    .map_err(|e| e.to_string())?
                    .with_parallel_execution(false)
                    .map_err(|e| e.to_string())?
                    .with_optimization_level(GraphOptimizationLevel::Level2)
                    .map_err(|e| e.to_string())?
                    .with_execution_providers([ep])
                    .map_err(|e| format!("注册 DirectML 执行提供器失败: {}", e))?
                    .commit_from_file(model_path)
                    .map_err(|e| format!("加载 ONNX 模型至 DirectML 失败: {}", e))
            })();
            match attempt {
                Ok(sess) => return Ok(sess),
                Err(e) => last_err = e,
            }
        }
        Err(OcrError::Ort(last_err))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (env, model_path, _threads);
        Err(OcrError::Ort("DirectML 仅在 Windows 平台可用".to_string()))
    }
}

/// 构建多核 CPU 优化的 ONNX Runtime 会话。
fn build_cpu_session(env: &Environment, model_path: &Path, threads: usize) -> Result<Session> {
    Session::builder(env)
        .map_err(|e| OcrError::Ort(e.to_string()))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| OcrError::Ort(e.to_string()))?
        .with_intra_threads(threads)
        .map_err(|e| OcrError::Ort(e.to_string()))?
        .commit_from_file(model_path)
        .map_err(|e| OcrError::Ort(format!("加载 ONNX 模型至 CPU 失败: {}", e)))
}

/// 读取飞桨 `ppocr_keys_v1.txt` 字典并在末尾补充空格字符。
pub fn load_dictionary(path: &Path) -> Result<Vec<String>> {
    if !path.is_file() {
        return Err(OcrError::InvalidInput(format!(
            "缺少 OCR 字符字典文件: {}",
            path.display()
        )));
    }
    let raw = fs::read_to_string(path)?;
    let raw = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
    let mut dict: Vec<String> = raw
        .lines()
        .map(|l| l.trim_end_matches(&['\r', '\n'][..]).to_string())
        .collect();
    dict.push(" ".to_string());
    Ok(dict)
}

/// 对 DBNet 概率热力图执行阈值二值化与 4-邻域连通域扫描，提取候选文本框。
pub fn extract_connected_boxes(
    prob: &[f32],
    w: usize,
    h: usize,
    thresh: f32,
    box_thresh: f32,
) -> Vec<[u32; 4]> {
    if prob.len() < w * h || w == 0 || h == 0 {
        return Vec::new();
    }
    let mut visited = vec![false; w * h];
    let mut queue = VecDeque::new();
    let mut boxes = Vec::new();

    for y in 0..h {
        for x in 0..w {
            let start = y * w + x;
            if visited[start] || prob[start] < thresh {
                continue;
            }
            visited[start] = true;
            queue.push_back((x, y));

            let mut min_x = x;
            let mut max_x = x;
            let mut min_y = y;
            let mut max_y = y;
            let mut sum_prob = 0.0f32;
            let mut count = 0usize;

            while let Some((cx, cy)) = queue.pop_front() {
                let p = prob[cy * w + cx];
                sum_prob += p;
                count += 1;
                if cx < min_x { min_x = cx; }
                if cx > max_x { max_x = cx; }
                if cy < min_y { min_y = cy; }
                if cy > max_y { max_y = cy; }

                let neighbors = [
                    (cx.wrapping_sub(1), cy),
                    (cx + 1, cy),
                    (cx, cy.wrapping_sub(1)),
                    (cx, cy + 1),
                ];
                for (nx, ny) in neighbors {
                    if nx < w && ny < h {
                        let ni = ny * w + nx;
                        if !visited[ni] && prob[ni] >= thresh {
                            visited[ni] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }

            let bw = max_x - min_x + 1;
            let bh = max_y - min_y + 1;
            if count >= 6 && bw >= 3 && bh >= 3 && (sum_prob / count as f32) >= box_thresh {
                boxes.push([min_x as u32, min_y as u32, (max_x + 1) as u32, (max_y + 1) as u32]);
            }
        }
    }
    boxes
}

/// 在剔除已识别文本框后的页面低分辨率网格上检测非文本大图/插图区域，并裁切编码为 PNG。
pub fn detect_non_text_figures(img: &DynamicImage, text_boxes: &[[u32; 4]]) -> Vec<ExtractedFigure> {
    let (orig_w, orig_h) = img.dimensions();
    if orig_w < 120 || orig_h < 120 {
        return Vec::new();
    }
    let gw = 160u32;
    let gh = ((orig_h as f32 * gw as f32 / orig_w as f32).round() as u32).clamp(40, 320);
    let small = img.resize_exact(gw, gh, FilterType::Triangle).to_rgb8();

    // 自适应估算页面纸张背景亮度（85% 分位数），避免略带灰度的扫描纸张整页被误判为插图
    let mut lumas: Vec<u8> = Vec::with_capacity((gw * gh) as usize);
    for y in 0..gh {
        for x in 0..gw {
            let p = small.get_pixel(x, y);
            let luma = ((p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000) as u8;
            lumas.push(luma);
        }
    }
    lumas.sort_unstable();
    let bg_luma = lumas.get(lumas.len() * 85 / 100).copied().unwrap_or(250).max(180);
    let dark_thresh = bg_luma.saturating_sub(28);

    let mut mask = vec![false; (gw * gh) as usize];
    for y in 0..gh {
        for x in 0..gw {
            let p = small.get_pixel(x, y);
            let luma = ((p[0] as u32 * 299 + p[1] as u32 * 587 + p[2] as u32 * 114) / 1000) as u8;
            let sat = p[0].max(p[1]).max(p[2]).saturating_sub(p[0].min(p[1]).min(p[2]));
            let is_fg = luma < dark_thresh || sat >= 28;
            mask[(y * gw + x) as usize] = is_fg;
        }
    }

    // 将已知文本框区域从前景掩码中挖除
    let sx = gw as f32 / orig_w as f32;
    let sy = gh as f32 / orig_h as f32;
    for &[x0, y0, x1, y1] in text_boxes {
        let gx0 = ((x0 as f32 * sx).floor() as i32 - 2).max(0) as u32;
        let gy0 = ((y0 as f32 * sy).floor() as i32 - 2).max(0) as u32;
        let gx1 = ((x1 as f32 * sx).ceil() as u32 + 2).min(gw);
        let gy1 = ((y1 as f32 * sy).ceil() as u32 + 2).min(gh);
        for y in gy0..gy1 {
            for x in gx0..gx1 {
                mask[(y * gw + x) as usize] = false;
            }
        }
    }

    let mut visited = vec![false; (gw * gh) as usize];
    let mut queue = VecDeque::new();
    let mut figures = Vec::new();

    for y in 0..gh as usize {
        for x in 0..gw as usize {
            let idx = y * gw as usize + x;
            if visited[idx] || !mask[idx] {
                continue;
            }
            visited[idx] = true;
            queue.push_back((x, y));
            let (mut min_x, mut max_x, mut min_y, mut max_y) = (x, x, y, y);
            let mut fg_cnt = 0usize;

            while let Some((cx, cy)) = queue.pop_front() {
                fg_cnt += 1;
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);
                for (nx, ny) in [
                    (cx.wrapping_sub(1), cy),
                    (cx + 1, cy),
                    (cx, cy.wrapping_sub(1)),
                    (cx, cy + 1),
                ] {
                    if nx < gw as usize && ny < gh as usize {
                        let ni = ny * gw as usize + nx;
                        if !visited[ni] && mask[ni] {
                            visited[ni] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }

            let bw = max_x - min_x + 1;
            let bh = max_y - min_y + 1;
            let area = bw * bh;
            let fill_ratio = fg_cnt as f32 / area.max(1) as f32;
            // 仅保留面积显著、且具有真实视觉对比度（非纯灰底/细边框）的真实插图/图表区域
            let mut luma_sum = 0.0f64;
            let mut luma_sq = 0.0f64;
            let mut sample_n = 0usize;
            for sy_i in min_y..=max_y {
                for sx_i in min_x..=max_x {
                    let p = small.get_pixel(sx_i as u32, sy_i as u32);
                    let lv = p[0] as f64 * 0.299 + p[1] as f64 * 0.587 + p[2] as f64 * 0.114;
                    luma_sum += lv;
                    luma_sq += lv * lv;
                    sample_n += 1;
                }
            }
            let mean_l = luma_sum / sample_n.max(1) as f64;
            let std_l = (luma_sq / sample_n.max(1) as f64 - mean_l * mean_l).max(0.0).sqrt();
            if bw >= 24 && bh >= 18 && fill_ratio >= 0.20 && std_l >= 14.0 && area < ((gw * gh) as usize * 80 / 100) {
                let ox0 = ((min_x as f32 / sx).floor() as u32).min(orig_w.saturating_sub(1));
                let oy0 = ((min_y as f32 / sy).floor() as u32).min(orig_h.saturating_sub(1));
                let ox1 = (((max_x + 1) as f32 / sx).ceil() as u32).min(orig_w);
                let oy1 = (((max_y + 1) as f32 / sy).ceil() as u32).min(orig_h);
                if ox1 > ox0 + 40 && oy1 > oy0 + 40 {
                    let crop = img.crop_imm(ox0, oy0, ox1 - ox0, oy1 - oy0);
                    let mut buf = Cursor::new(Vec::new());
                    if crop.write_to(&mut buf, ImageFormat::Png).is_ok() {
                        figures.push(ExtractedFigure {
                            x0: ox0,
                            y0: oy0,
                            x1: ox1,
                            y1: oy1,
                            width_px: ox1 - ox0,
                            height_px: oy1 - oy0,
                            png_bytes: buf.into_inner(),
                        });
                    }
                }
            }
        }
    }

    figures.sort_by_key(|f| (f.y0, f.x0));
    figures.truncate(6);
    figures
}

/// 基于 XY-Cut 垂直投影空隙检测双栏/多栏排版，按从左栏到右栏的自然阅读顺序切分文本行。
pub fn split_columns_xy_cut(lines: &[OcrLine], page_width: u32) -> Vec<Vec<OcrLine>> {
    if lines.len() < 6 || page_width < 200 {
        return vec![lines.to_vec()];
    }
    // 仅统计宽度小于页面 48% 的短行，避免跨栏大标题干扰分栏判断
    let narrow: Vec<&OcrLine> = lines
        .iter()
        .filter(|l| (l.x1.saturating_sub(l.x0)) as f32 <= page_width as f32 * 0.48)
        .collect();
    // 要求窄行数量足够且占页面总行数至少 55%，避免单栏正文里夹带两列表格时被误判为双栏排版
    if narrow.len() < 6 || narrow.len() * 100 < lines.len() * 55 {
        return vec![lines.to_vec()];
    }

    let mid_start = (page_width as f32 * 0.42) as u32;
    let mid_end = (page_width as f32 * 0.58) as u32;
    let mut best_gutter: Option<u32> = None;

    for x in mid_start..=mid_end {
        let crossing = narrow.iter().filter(|l| l.x0 < x && l.x1 > x).count();
        if crossing == 0 {
            let left_cnt = narrow.iter().filter(|l| l.x1 <= x).count();
            let right_cnt = narrow.iter().filter(|l| l.x0 >= x).count();
            if left_cnt >= 3 && right_cnt >= 3 {
                best_gutter = Some(x);
                break;
            }
        }
    }

    let Some(split_x) = best_gutter else {
        return vec![lines.to_vec()];
    };

    let mut full_lines: Vec<&OcrLine> = lines
        .iter()
        .filter(|line| (line.x1.saturating_sub(line.x0)) as f32 > page_width as f32 * 0.55)
        .collect();
    full_lines.sort_by_key(|line| ((line.y0 + line.y1) / 2, line.x0));
    let mut out = Vec::new();
    let mut previous_cutoff: Option<u32> = None;
    for full_line in &full_lines {
        let full_line_center = (full_line.y0 + full_line.y1) / 2;
        let band: Vec<&OcrLine> = lines
            .iter()
            .filter(|line| (line.x1.saturating_sub(line.x0)) as f32 <= page_width as f32 * 0.55)
            .filter(|line| {
                let center_y = (line.y0 + line.y1) / 2;
                previous_cutoff.map_or(true, |prev| center_y >= prev)
                    && center_y < full_line_center
            })
            .collect();
        append_xy_cut_column_groups(&mut out, band, split_x);
        out.push(vec![(*full_line).clone()]);
        previous_cutoff = Some(full_line_center);
    }

    let band: Vec<&OcrLine> = lines
        .iter()
        .filter(|line| (line.x1.saturating_sub(line.x0)) as f32 <= page_width as f32 * 0.55)
        .filter(|line| {
            previous_cutoff.map_or(true, |prev| (line.y0 + line.y1) / 2 >= prev)
        })
        .collect();
    append_xy_cut_column_groups(&mut out, band, split_x);
    out
}

fn append_xy_cut_column_groups(out: &mut Vec<Vec<OcrLine>>, band: Vec<&OcrLine>, split_x: u32) {
    let (mut left_col, mut right_col): (Vec<_>, Vec<_>) = band
        .into_iter()
        .partition(|line| line.x0.saturating_add(line.x1) / 2 < split_x);
    left_col.sort_by_key(|line| ((line.y0 + line.y1) / 2, line.x0));
    right_col.sort_by_key(|line| ((line.y0 + line.y1) / 2, line.x0));
    if !left_col.is_empty() {
        out.push(left_col.into_iter().cloned().collect());
    }
    if !right_col.is_empty() {
        out.push(right_col.into_iter().cloned().collect());
    }
}

/// 对 PP-OCRv4 识别输出张量执行 CTC 贪心解码，返回识别文本与平均置信度。
pub fn ctc_greedy_decode(
    logits: &[f32],
    seq_len: usize,
    num_classes: usize,
    dict: &[String],
) -> (String, f32) {
    let mut text = String::new();
    let mut score_sum = 0.0f32;
    let mut char_count = 0usize;
    let mut last_idx = 0usize;

    for t in 0..seq_len {
        let row = &logits[t * num_classes..(t + 1) * num_classes];
        let mut best_i = 0usize;
        let mut best_v = f32::NEG_INFINITY;
        for (i, &v) in row.iter().enumerate() {
            if v > best_v {
                best_v = v;
                best_i = i;
            }
        }
        if best_i != 0 && best_i != last_idx {
            if let Some(ch) = dict.get(best_i - 1) {
                text.push_str(ch);
                score_sum += best_v.clamp(0.0, 1.0);
                char_count += 1;
            }
        }
        last_idx = best_i;
    }

    let avg = if char_count > 0 {
        score_sum / char_count as f32
    } else {
        0.0
    };
    (text, avg)
}

/// 对文本进行 XML 特殊字符转义，保证生成的 OOXML 合法安全。
pub(crate) fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c < '\u{20}' && c != '\t' && c != '\n' && c != '\r' => {}
            c => out.push(c),
        }
    }
    out
}

/// 将同一栏中垂直中心接近的 OCR 框聚类为水平视觉行。
fn group_lines_into_rows(lines: &[OcrLine]) -> Vec<Vec<&OcrLine>> {
    let mut sorted: Vec<&OcrLine> = lines.iter().collect();
    sorted.sort_by_key(|l| ((l.y0 + l.y1) / 2, l.x0));

    let mut rows: Vec<Vec<&OcrLine>> = Vec::new();
    for line in sorted {
        let cy = (line.y0 + line.y1) as f32 / 2.0;
        let h = (line.y1.saturating_sub(line.y0)).max(12) as f32;
        if let Some(last_row) = rows.last_mut() {
            let ref_line = last_row[0];
            let ref_cy = (ref_line.y0 + ref_line.y1) as f32 / 2.0;
            let ref_h = (ref_line.y1.saturating_sub(ref_line.y0)).max(12) as f32;
            if (cy - ref_cy).abs() <= (h.max(ref_h) * 0.55) {
                last_row.push(line);
                continue;
            }
        }
        rows.push(vec![line]);
    }
    for row in &mut rows {
        row.sort_by_key(|l| l.x0);
    }
    rows
}

/// 生成 Word 嵌入图片的 DrawingML XML 片段。
fn build_docx_image_paragraph(rel_id: &str, doc_pr_id: usize, width_emu: u64, height_emu: u64) -> String {
    format!(
        "<w:p><w:pPr><w:jc w:val=\"center\"/><w:spacing w:before=\"100\" w:after=\"100\"/></w:pPr>\
         <w:r><w:drawing><wp:inline distT=\"0\" distB=\"0\" distL=\"0\" distR=\"0\">\
         <wp:extent cx=\"{w}\" cy=\"{h}\"/>\
         <wp:docPr id=\"{id}\" name=\"Figure_{id}\"/>\
         <a:graphic xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\">\
         <a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/picture\">\
         <pic:pic xmlns:pic=\"http://schemas.openxmlformats.org/drawingml/2006/picture\">\
         <pic:nvPicPr><pic:cNvPr id=\"{id}\" name=\"img_{id}.png\"/><pic:cNvPicPr/></pic:nvPicPr>\
         <pic:blipFill><a:blip r:embed=\"{rid}\"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>\
         <pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{w}\" cy=\"{h}\"/></a:xfrm>\
         <a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></pic:spPr>\
         </pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>",
        w = width_emu,
        h = height_emu,
        id = doc_pr_id,
        rid = rel_id,
    )
}

/// 按中英文排版习惯智能拼接相邻 OCR 文本片段（中文字符间不插入多余空格，英文单词间补空格）。
pub(crate) fn join_text_fragments(left: &str, right: &str) -> String {
    let l = left.trim_end();
    let r = right.trim_start();
    if l.is_empty() {
        return r.to_string();
    }
    if r.is_empty() {
        return l.to_string();
    }
    let last_c = l.chars().last().unwrap_or(' ');
    let first_c = r.chars().next().unwrap_or(' ');
    let need_space = last_c.is_ascii_alphanumeric() && first_c.is_ascii_alphanumeric();
    if need_space {
        format!("{} {}", l, r)
    } else {
        format!("{}{}", l, r)
    }
}

/// 将同一视觉行内水平间距较小的相邻碎框合并为连续文本块，仅保留存在明显列间距的独立单元格。
fn merge_adjacent_row_fragments(row: &[&OcrLine]) -> Vec<OcrLine> {
    if row.is_empty() {
        return Vec::new();
    }
    let avg_h = row
        .iter()
        .map(|l| l.y1.saturating_sub(l.y0).max(12) as f32)
        .sum::<f32>()
        / row.len() as f32;
    let merge_gap = (avg_h * 1.55).max(18.0) as u32;

    let mut merged: Vec<OcrLine> = Vec::with_capacity(row.len());
    for line in row {
        if let Some(prev) = merged.last_mut() {
            let gap = line.x0.saturating_sub(prev.x1);
            if gap <= merge_gap {
                prev.x0 = prev.x0.min(line.x0);
                prev.y0 = prev.y0.min(line.y0);
                prev.x1 = prev.x1.max(line.x1);
                prev.y1 = prev.y1.max(line.y1);
                prev.text = join_text_fragments(&prev.text, &line.text);
                prev.score = (prev.score + line.score) * 0.5;
                continue;
            }
        }
        merged.push((*line).clone());
    }
    merged
}

/// 判断文本行是否以常见列表/条款序号开头（用于决定是否强制另起新段）。
fn starts_with_list_marker(text: &str) -> bool {
    let t = text.trim_start();
    if t.starts_with('•')
        || t.starts_with('·')
        || t.starts_with("- ")
        || t.starts_with("* ")
        || t.starts_with('（')
        || t.starts_with('(')
        || t.starts_with('第')
    {
        return true;
    }
    let mut chars = t.chars();
    if let Some(first) = chars.next() {
        if first.is_ascii_digit() {
            for ch in chars.take(3) {
                if matches!(ch, '.' | '、' | ')' | '）') {
                    return true;
                }
                if !ch.is_ascii_digit() {
                    break;
                }
            }
        }
        if "一二三四五六七八九十".contains(first) {
            if let Some(sec) = t.chars().nth(1) {
                if matches!(sec, '、' | '.' | '．') {
                    return true;
                }
            }
        }
    }
    false
}

/// 判断连续多列行块是否满足真实表格的垂直紧密度与列对齐特征，避免普通分散文本被误判为表格。
fn is_aligned_table_block(rows: &[Vec<OcrLine>], page_width: u32, median_h: f32) -> bool {
    if rows.len() < 2 {
        return false;
    }
    let max_row_gap = (median_h * 2.6).max(36.0) as u32;
    for pair in rows.windows(2) {
        let prev_y1 = pair[0].iter().map(|c| c.y1).max().unwrap_or(0);
        let cur_y0 = pair[1].iter().map(|c| c.y0).min().unwrap_or(0);
        if cur_y0.saturating_sub(prev_y1) > max_row_gap {
            return false;
        }
    }
    if rows.len() >= 3 {
        return true;
    }
    let align_tol = ((page_width as f32 * 0.16).max(40.0)) as u32;
    let mut aligned_cols = 0usize;
    let first = &rows[0];
    let second = &rows[1];
    for c1 in first {
        if second.iter().any(|c2| c1.x0.abs_diff(c2.x0) <= align_tol) {
            aligned_cols += 1;
        }
    }
    aligned_cols >= 2
}

/// 将多页 OCR 版面结果（含多栏排序、同行碎框合并、智能中文段落回流、对齐/缩进与真实表格重建）写出为标准 `.docx` 文档。
pub fn write_ocr_pages_to_docx(pages: &[OcrPageResult], out_docx: &Path) -> Result<usize> {
    if let Some(parent) = out_docx.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let mut body_xml = String::with_capacity(16384);
    let mut table_count = 0usize;
    let mut media_files: Vec<(String, String, &[u8])> = Vec::new(); // (rId, filename, png_bytes slice)

    for (page_idx, page) in pages.iter().enumerate() {
        if page_idx > 0 {
            body_xml.push_str("<w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>");
        }

        let mut heights: Vec<u32> = page.lines.iter().map(|l| l.y1.saturating_sub(l.y0).max(1)).collect();
        heights.sort_unstable();
        let median_h = heights.get(heights.len() / 2).copied().unwrap_or(24) as f32;

        // 过滤掉已由 SLANet_plus 结构化表格吸收的文本框（与 layout::run_slanet_table 的 ±8px 判定保持严格一致）
        let non_table_lines: Vec<OcrLine> = page
            .lines
            .iter()
            .filter(|l| {
                let cx = (l.x0 + l.x1) / 2;
                let cy = (l.y0 + l.y1) / 2;
                !page.tables.iter().any(|t| {
                    cx >= t.x0.saturating_sub(8)
                        && cx <= t.x1 + 8
                        && cy >= t.y0.saturating_sub(8)
                        && cy <= t.y1 + 8
                })
            })
            .cloned()
            .collect();
        let columns = split_columns_xy_cut(&non_table_lines, page.width);
        let mut fig_emitted = vec![false; page.figures.len()];
        let mut tbl_emitted = vec![false; page.tables.len()];
        // 根据页面渲染宽度估算实际 DPI（220 DPI A4 约 1819px；小图回退 96 DPI），避免 220 DPI 插图在 Word 中被放大 2.29 倍
        let emu_per_px = if page.width.max(page.height) >= 1400 {
            914_400.0f64 / 220.0
        } else {
            9525.0f64
        };

        for col_lines in columns {
            let raw_rows = group_lines_into_rows(&col_lines);
            let rows: Vec<Vec<OcrLine>> = raw_rows
                .iter()
                .map(|r| merge_adjacent_row_fragments(r))
                .filter(|r| !r.is_empty())
                .collect();
            if rows.is_empty() {
                continue;
            }

            // 估算当前栏的基准左右页边距，用于判断居中、右对齐、首行缩进与行尾是否折行
            let mut left_xs: Vec<u32> = rows.iter().map(|r| r[0].x0).collect();
            let mut right_xs: Vec<u32> = rows.iter().map(|r| r.last().map(|l| l.x1).unwrap_or(0)).collect();
            left_xs.sort_unstable();
            right_xs.sort_unstable();
            let col_left_x = left_xs.get(left_xs.len() / 5).copied().unwrap_or(0);
            let col_right_x = right_xs.get((right_xs.len() * 4) / 5).copied().unwrap_or(page.width);

            let mut i = 0usize;
            while i < rows.len() {
                let cur_y = rows[i][0].y0;
                // 若当前位置上方有未输出且与当前栏水平重叠（或跨栏）的神经识别结构化表格（SLANet_plus），先按视觉顺序嵌入 Word
                for (ti, st) in page.tables.iter().enumerate() {
                    let x_overlap = st.x1 >= col_left_x && st.x0 <= col_right_x;
                    if !tbl_emitted[ti] && st.y0 <= cur_y && x_overlap {
                        tbl_emitted[ti] = true;
                        table_count += 1;
                        body_xml.push_str(&layout::render_structured_table_docx(st));
                    }
                }

                // 若当前位置上方有未输出且与当前栏水平重叠的插图，先按视觉顺序嵌入 Word
                for (fi, fig) in page.figures.iter().enumerate() {
                    let x_overlap = fig.x1 >= col_left_x && fig.x0 <= col_right_x;
                    if !fig_emitted[fi] && fig.y0 <= cur_y && x_overlap {
                        fig_emitted[fi] = true;
                        let img_idx = media_files.len() + 1;
                        let rid = format!("rIdImg{}", img_idx);
                        let fname = format!("img_{}.png", img_idx);
                        let max_w_emu = 5_100_000.0f64;
                        let max_h_emu = 6_400_000.0f64;
                        let raw_w = fig.width_px.max(1) as f64 * emu_per_px;
                        let raw_h = fig.height_px.max(1) as f64 * emu_per_px;
                        let scale = (max_w_emu / raw_w).min(max_h_emu / raw_h).min(1.0);
                        let w_emu = (raw_w * scale).round().max(400_000.0) as u64;
                        let h_emu = (raw_h * scale).round().max(300_000.0) as u64;
                        body_xml.push_str(&build_docx_image_paragraph(&rid, img_idx, w_emu, h_emu));
                        media_files.push((rid, fname, fig.png_bytes.as_slice()));
                    }
                }

                // 仅在连续多行包含真正列间距且满足列对齐/紧密度时构建 Word 表格
                if rows[i].len() >= 2 && i + 1 < rows.len() && rows[i + 1].len() >= 2 {
                    let start = i;
                    let mut end = i;
                    while end < rows.len() && rows[end].len() >= 2 {
                        end += 1;
                    }
                    let tbl_rows = &rows[start..end];
                    if is_aligned_table_block(tbl_rows, page.width, median_h) {
                        i = end;
                        let max_cols = tbl_rows.iter().map(|r| r.len()).max().unwrap_or(2);
                        table_count += 1;
                        let col_w = (9000 / max_cols.max(1)).max(800);
                        body_xml.push_str(
                            "<w:tbl><w:tblPr><w:tblW w:w=\"9000\" w:type=\"dxa\"/><w:tblLayout w:type=\"fixed\"/><w:tblBorders>\
                             <w:top w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
                             <w:left w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
                             <w:bottom w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
                             <w:right w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
                             <w:insideH w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
                             <w:insideV w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
                             </w:tblBorders><w:tblCellMar><w:top w:w=\"60\" w:type=\"dxa\"/><w:left w:w=\"100\" w:type=\"dxa\"/><w:bottom w:w=\"60\" w:type=\"dxa\"/><w:right w:w=\"100\" w:type=\"dxa\"/></w:tblCellMar></w:tblPr><w:tblGrid>",
                        );
                        for _ in 0..max_cols {
                            body_xml.push_str(&format!("<w:gridCol w:w=\"{}\"/>", col_w));
                        }
                        body_xml.push_str("</w:tblGrid>");
                        for (r_idx, r) in tbl_rows.iter().enumerate() {
                            body_xml.push_str("<w:tr>");
                            let r_len = r.len();
                            let is_header = r_idx == 0;
                            for (c_idx, cell) in r.iter().enumerate() {
                                let span = if c_idx + 1 == r_len && r_len < max_cols {
                                    max_cols - c_idx
                                } else {
                                    1
                                };
                                let span_xml = if span > 1 {
                                    format!("<w:gridSpan w:val=\"{}\"/>", span)
                                } else {
                                    String::new()
                                };
                                let shd_xml = if is_header {
                                    "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"F1F5F9\"/>"
                                } else {
                                    ""
                                };
                                let rpr_xml = if is_header {
                                    "<w:rPr><w:b/></w:rPr>"
                                } else {
                                    ""
                                };
                                body_xml.push_str(&format!(
                                    "<w:tc><w:tcPr><w:tcW w:w=\"{}\" w:type=\"dxa\"/>{}{}</w:tcPr><w:p><w:r>{}<w:t xml:space=\"preserve\">{}</w:t></w:r></w:p></w:tc>",
                                    col_w * span,
                                    span_xml,
                                    shd_xml,
                                    rpr_xml,
                                    xml_escape(&cell.text)
                                ));
                            }
                            body_xml.push_str("</w:tr>");
                        }
                        body_xml.push_str("</w:tbl><w:p><w:pPr><w:spacing w:after=\"60\"/></w:pPr></w:p>");
                        continue;
                    }
                }

                // 单行或非表格行：合并为完整视觉行文本并识别标题、居中/右对齐、首行缩进与连续正文回流
                let row = &rows[i];
                let mut row_text = String::new();
                for seg in row {
                    row_text = join_text_fragments(&row_text, &seg.text);
                }
                let row_x0 = row[0].x0;
                let row_x1 = row.last().map(|l| l.x1).unwrap_or(row_x0);
                let row_w = row_x1.saturating_sub(row_x0);
                let row_cx = (row_x0 + row_x1) / 2;
                let avg_h = row.iter().map(|l| l.y1.saturating_sub(l.y0) as f32).sum::<f32>() / row.len().max(1) as f32;

                let is_centered = row_w as f32 <= page.width as f32 * 0.72
                    && row_cx.abs_diff(page.width / 2) <= (page.width as f32 * 0.08) as u32
                    && row_x0 > col_left_x + (median_h * 1.6) as u32;
                let is_right = !is_centered
                    && row_w as f32 <= page.width as f32 * 0.50
                    && row_x0 > page.width / 2
                    && row_x1.abs_diff(col_right_x) <= (median_h * 2.5) as u32;
                let row_cy = (row[0].y0 + row[0].y1) / 2;
                let in_title_region = page.regions.iter().any(|r| {
                    r.label == "Title" && row_cx >= r.x0 && row_cx <= r.x1 && row_cy >= r.y0 && row_cy <= r.y1
                });
                let is_heading = row.len() == 1
                    && (in_title_region || avg_h >= median_h * 1.25)
                    && row_text.chars().count() <= 50;

                if is_heading {
                    let sz = if avg_h >= median_h * 1.55 { 32 } else { 26 };
                    let jc = if is_centered { "<w:jc w:val=\"center\"/>" } else { "" };
                    body_xml.push_str(&format!(
                        "<w:p><w:pPr>{}<w:spacing w:before=\"180\" w:after=\"90\"/></w:pPr><w:r><w:rPr><w:b/><w:sz w:val=\"{}\"/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                        jc,
                        sz,
                        xml_escape(&row_text)
                    ));
                    i += 1;
                    continue;
                }

                if is_centered || is_right {
                    let jc = if is_centered { "center" } else { "right" };
                    body_xml.push_str(&format!(
                        "<w:p><w:pPr><w:jc w:val=\"{}\"/><w:spacing w:after=\"100\"/></w:pPr><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                        jc,
                        xml_escape(&row_text)
                    ));
                    i += 1;
                    continue;
                }

                // 普通正文：向后吞并属于同一自然段的连续折行，避免每行硬断成碎段
                let first_indented = row_x0 >= col_left_x + (median_h * 1.25) as u32 && !starts_with_list_marker(&row_text);
                let mut para_text = row_text;
                let mut prev_y1 = row.iter().map(|l| l.y1).max().unwrap_or(0);
                let mut prev_x1 = row_x1;
                i += 1;

                while i < rows.len() {
                    let next_row = &rows[i];
                    // 遇到潜在表格、插图、大行距、标题、居中/右对齐、首行缩进或列表项时结束当前自然段
                    if next_row.len() >= 2 && i + 1 < rows.len() && rows[i + 1].len() >= 2 {
                        break;
                    }
                    let next_y0 = next_row.iter().map(|l| l.y0).min().unwrap_or(prev_y1);
                    if page.figures.iter().enumerate().any(|(fi, f)| !fig_emitted[fi] && f.y0 <= next_y0) {
                        break;
                    }
                    let v_gap = next_y0.saturating_sub(prev_y1);
                    if v_gap > (median_h * 1.15).max(16.0) as u32 {
                        break;
                    }
                    let mut next_text = String::new();
                    for seg in next_row {
                        next_text = join_text_fragments(&next_text, &seg.text);
                    }
                    let next_x0 = next_row[0].x0;
                    let next_x1 = next_row.last().map(|l| l.x1).unwrap_or(next_x0);
                    let next_w = next_x1.saturating_sub(next_x0);
                    let next_cx = (next_x0 + next_x1) / 2;
                    let next_h = next_row.iter().map(|l| l.y1.saturating_sub(l.y0) as f32).sum::<f32>() / next_row.len().max(1) as f32;
                    let next_heading = next_row.len() == 1 && next_h >= median_h * 1.25 && next_text.chars().count() <= 45;
                    let next_centered = next_w as f32 <= page.width as f32 * 0.72
                        && next_cx.abs_diff(page.width / 2) <= (page.width as f32 * 0.08) as u32
                        && next_x0 > col_left_x + (median_h * 1.6) as u32;
                    let next_indented = next_x0 >= col_left_x + (median_h * 1.25) as u32;
                    let prev_ended_short = prev_x1 + ((median_h * 3.5) as u32) < col_right_x
                        && para_text.chars().last().map_or(false, |c| matches!(c, '。' | '！' | '？' | '：' | '；' | '.' | '!' | '?'));

                    if next_heading || next_centered || next_indented || prev_ended_short || starts_with_list_marker(&next_text) {
                        break;
                    }

                    para_text = join_text_fragments(&para_text, &next_text);
                    prev_y1 = next_row.iter().map(|l| l.y1).max().unwrap_or(prev_y1);
                    prev_x1 = next_x1;
                    i += 1;
                }

                let ind_xml = if first_indented {
                    "<w:ind w:firstLine=\"420\"/>"
                } else {
                    ""
                };
                body_xml.push_str(&format!(
                    "<w:p><w:pPr><w:jc w:val=\"both\"/>{}<w:spacing w:after=\"110\" w:line=\"276\" w:lineRule=\"auto\"/></w:pPr><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                    ind_xml,
                    xml_escape(&para_text)
                ));
            }
        }

        // 输出页面底部尚未嵌入的剩余神经结构化表格
        for (ti, st) in page.tables.iter().enumerate() {
            if !tbl_emitted[ti] {
                table_count += 1;
                body_xml.push_str(&layout::render_structured_table_docx(st));
            }
        }

        // 输出页面底部尚未嵌入的剩余插图
        for (fi, fig) in page.figures.iter().enumerate() {
            if !fig_emitted[fi] {
                let img_idx = media_files.len() + 1;
                let rid = format!("rIdImg{}", img_idx);
                let fname = format!("img_{}.png", img_idx);
                let max_w_emu = 5_100_000.0f64;
                let max_h_emu = 6_400_000.0f64;
                let raw_w = fig.width_px.max(1) as f64 * emu_per_px;
                let raw_h = fig.height_px.max(1) as f64 * emu_per_px;
                let scale = (max_w_emu / raw_w).min(max_h_emu / raw_h).min(1.0);
                let w_emu = (raw_w * scale).round().max(400_000.0) as u64;
                let h_emu = (raw_h * scale).round().max(300_000.0) as u64;
                body_xml.push_str(&build_docx_image_paragraph(&rid, img_idx, w_emu, h_emu));
                media_files.push((rid, fname, fig.png_bytes.as_slice()));
            }
        }
    }

    let document_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" \
         xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" \
         xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\">\
         <w:body>{}<w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/><w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\"/></w:sectPr></w:body></w:document>",
        body_xml
    );

    let mut rels_xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
         <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>",
    );
    for (rid, fname, _) in &media_files {
        rels_xml.push_str(&format!(
            "<Relationship Id=\"{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/image\" Target=\"media/{}\"/>",
            rid, fname
        ));
    }
    rels_xml.push_str("</Relationships>");

    let file = File::create(out_docx)?;
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("[Content_Types].xml", opts)?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="png" ContentType="image/png"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
</Types>"#,
    )?;

    zip.start_file("_rels/.rels", opts)?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#,
    )?;

    zip.start_file("word/_rels/document.xml.rels", opts)?;
    zip.write_all(rels_xml.as_bytes())?;

    zip.start_file("word/styles.xml", opts)?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Microsoft YaHei" w:eastAsia="Microsoft YaHei" w:hAnsi="Microsoft YaHei"/><w:sz w:val="21"/></w:rPr></w:rPrDefault></w:docDefaults>
</w:styles>"#,
    )?;

    zip.start_file("word/document.xml", opts)?;
    zip.write_all(document_xml.as_bytes())?;

    let stored_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (_, fname, bytes) in media_files {
        zip.start_file(format!("word/media/{}", fname), stored_opts)?;
        zip.write_all(bytes)?;
    }

    zip.finish()?;
    Ok(table_count)
}

/// 将多页 OCR 版面结果导出为结构化 Markdown，并将裁切插图保存至同目录 `<文件名>_assets/`。
pub fn write_ocr_pages_to_markdown(pages: &[OcrPageResult], out_md: &Path) -> Result<(usize, Option<PathBuf>)> {
    if let Some(parent) = out_md.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let stem = out_md.file_stem().and_then(|s| s.to_str()).unwrap_or("document");
    let assets_folder_name = format!("{}_assets", stem);
    let assets_dir = out_md
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(&assets_folder_name);

    let mut md = String::with_capacity(8192);
    let mut fig_count = 0usize;

    for (page_idx, page) in pages.iter().enumerate() {
        if page_idx > 0 {
            md.push_str(&format!("\n---\n\n<!-- Page {} -->\n\n", page_idx + 1));
        }
        let mut heights: Vec<u32> = page.lines.iter().map(|l| l.y1.saturating_sub(l.y0).max(1)).collect();
        heights.sort_unstable();
        let median_h = heights.get(heights.len() / 2).copied().unwrap_or(24) as f32;
        let non_table_lines: Vec<OcrLine> = page
            .lines
            .iter()
            .filter(|l| {
                let cx = (l.x0 + l.x1) / 2;
                let cy = (l.y0 + l.y1) / 2;
                !page.tables.iter().any(|t| {
                    cx >= t.x0.saturating_sub(8)
                        && cx <= t.x1 + 8
                        && cy >= t.y0.saturating_sub(8)
                        && cy <= t.y1 + 8
                })
            })
            .cloned()
            .collect();
        let mut md_tbl_emitted = vec![false; page.tables.len()];
        let mut md_fig_emitted = vec![false; page.figures.len()];

        for col in split_columns_xy_cut(&non_table_lines, page.width) {
            let raw_rows = group_lines_into_rows(&col);
            let rows: Vec<Vec<OcrLine>> = raw_rows
                .iter()
                .map(|r| merge_adjacent_row_fragments(r))
                .filter(|r| !r.is_empty())
                .collect();
            let mut i = 0usize;
            while i < rows.len() {
                let cur_y = rows[i][0].y0;
                for (ti, st) in page.tables.iter().enumerate() {
                    if !md_tbl_emitted[ti] && st.y0 <= cur_y {
                        md_tbl_emitted[ti] = true;
                        md.push_str(&layout::render_structured_table_markdown(st));
                    }
                }
                for (fi, fig) in page.figures.iter().enumerate() {
                    if !md_fig_emitted[fi] && fig.y0 <= cur_y {
                        md_fig_emitted[fi] = true;
                        fig_count += 1;
                        let _ = fs::create_dir_all(&assets_dir);
                        let fname = format!("img_{:03}.png", fig_count);
                        let fpath = assets_dir.join(&fname);
                        if fs::write(&fpath, &fig.png_bytes).is_ok() {
                            md.push_str(&format!("![插图 {}]({}/{})\n\n", fig_count, assets_folder_name, fname));
                        }
                    }
                }
                if rows[i].len() >= 2 && i + 1 < rows.len() && rows[i + 1].len() >= 2 {
                    let start = i;
                    let mut end = i;
                    while end < rows.len() && rows[end].len() >= 2 {
                        end += 1;
                    }
                    let tbl = &rows[start..end];
                    if is_aligned_table_block(tbl, page.width, median_h) {
                        i = end;
                        let cols = tbl.iter().map(|r| r.len()).max().unwrap_or(2);
                        for (ri, r) in tbl.iter().enumerate() {
                            md.push('|');
                            for ci in 0..cols {
                                let cell = r.get(ci).map(|l| l.text.replace('|', "\\|")).unwrap_or_default();
                                md.push_str(&format!(" {} |", cell));
                            }
                            md.push('\n');
                            if ri == 0 {
                                md.push('|');
                                for _ in 0..cols {
                                    md.push_str(" --- |");
                                }
                                md.push('\n');
                            }
                        }
                        md.push('\n');
                        continue;
                    }
                }

                let row = &rows[i];
                let mut text = String::new();
                for seg in row {
                    text = join_text_fragments(&text, &seg.text);
                }
                let avg_h = row.iter().map(|l| l.y1.saturating_sub(l.y0) as f32).sum::<f32>() / row.len().max(1) as f32;
                if row.len() == 1 && avg_h >= median_h * 1.25 && text.chars().count() <= 45 {
                    md.push_str(&format!("## {}\n\n", text));
                } else {
                    md.push_str(&format!("{}\n\n", text));
                }
                i += 1;
            }
        }

        for (ti, st) in page.tables.iter().enumerate() {
            if !md_tbl_emitted[ti] {
                md_tbl_emitted[ti] = true;
                md.push_str(&layout::render_structured_table_markdown(st));
            }
        }
        for (fi, fig) in page.figures.iter().enumerate() {
            if !md_fig_emitted[fi] {
                md_fig_emitted[fi] = true;
                fig_count += 1;
                let _ = fs::create_dir_all(&assets_dir);
                let fname = format!("img_{:03}.png", fig_count);
                let fpath = assets_dir.join(&fname);
                if fs::write(&fpath, &fig.png_bytes).is_ok() {
                    md.push_str(&format!("![插图 {}]({}/{})\n\n", fig_count, assets_folder_name, fname));
                }
            }
        }
    }

    fs::write(out_md, md.as_bytes())?;
    Ok((fig_count, if fig_count > 0 { Some(assets_dir) } else { None }))
}

fn ensure_ocr_content(line_count: usize, figure_count: usize, format: &str) -> Result<()> {
    if line_count == 0 && figure_count == 0 {
        return Err(OcrError::InvalidInput(format!(
            "未识别到可写入{}的文本或插图，请检查图像内容与清晰度",
            format
        )));
    }
    Ok(())
}

fn build_unicode_cmap(char_to_cid: &BTreeMap<char, u16>) -> String {
    let mut cmap = String::from(
        "/CIDInit /ProcSet findresource begin\n\
         12 dict begin\n\
         begincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /FolioOCR-UCS def\n\
         /CMapType 2 def\n\
         1 begincodespacerange\n\
         <0001> <FFFF>\n\
         endcodespacerange\n",
    );
    let mappings: Vec<_> = char_to_cid.iter().collect();
    for chunk in mappings.chunks(100) {
        cmap.push_str(&format!("{} beginbfchar\n", chunk.len()));
        for (ch, cid) in chunk {
            let mut utf16 = [0u16; 2];
            let unicode: String = (**ch)
                .encode_utf16(&mut utf16)
                .iter()
                .map(|unit| format!("{:04X}", unit))
                .collect();
            cmap.push_str(&format!("<{:04X}> <{}>\n", cid, unicode));
        }
        cmap.push_str("endbfchar\n");
    }
    cmap.push_str(
        "endcmap\n\
         CMapName currentdict /CMap defineresource pop\n\
         end\n\
         end\n",
    );
    cmap
}

/// 将扫描图像与对应 OCR 文本层封装为标准双层可搜索 PDF（图像保真 + 隐形文本可选中复制）。
pub fn write_searchable_pdf(page_images: &[PathBuf], pages: &[OcrPageResult], out_pdf: &Path) -> Result<()> {
    write_searchable_pdf_with_dpi(page_images, pages, out_pdf, 0.0)
}

/// 将扫描图像与对应 OCR 文本层封装为标准双层可搜索 PDF（支持指定渲染 DPI；`dpi <= 0.0` 时自动按像素尺寸推断 220/150 DPI）。
pub fn write_searchable_pdf_with_dpi(
    page_images: &[PathBuf],
    pages: &[OcrPageResult],
    out_pdf: &Path,
    dpi: f32,
) -> Result<()> {
    if let Some(parent) = out_pdf.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let mut pdf = Vec::<u8>::with_capacity(65536);
    let mut offsets: Vec<usize> = vec![0]; // 1-based object index

    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    // Helper closure to emit a PDF object
    let push_obj = |buf: &mut Vec<u8>, offs: &mut Vec<usize>, body: &[u8]| -> usize {
        let id = offs.len();
        offs.push(buf.len());
        buf.extend_from_slice(format!("{} 0 obj\n", id).as_bytes());
        buf.extend_from_slice(body);
        buf.extend_from_slice(b"\nendobj\n");
        id
    };

    // Reserve obj 1 = Catalog, obj 2 = Pages.
    let catalog_id = 1usize;
    let pages_id = 2usize;
    offsets.push(0); // placeholder 1
    offsets.push(0); // placeholder 2

    let mut char_to_cid = BTreeMap::new();
    for ch in pages
        .iter()
        .flat_map(|page| page.lines.iter())
        .flat_map(|line| line.text.chars())
    {
        if !char_to_cid.contains_key(&ch) {
            let cid = u16::try_from(char_to_cid.len() + 1).map_err(|_| {
                OcrError::InvalidInput(
                    "OCR 文本包含的不同字符过多，无法编码为 PDF 文本层".to_string(),
                )
            })?;
            char_to_cid.insert(ch, cid);
        }
    }

    let descriptor_id = push_obj(
        &mut pdf,
        &mut offsets,
        b"<< /Type /FontDescriptor /FontName /FolioOCR /Flags 4 /FontBBox [0 -250 1000 1000] /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 700 /StemV 80 >>",
    );
    let descendant_id = push_obj(
        &mut pdf,
        &mut offsets,
        format!(
            "<< /Type /Font /Subtype /CIDFontType2 /BaseFont /FolioOCR /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor {} 0 R /DW 1000 /CIDToGIDMap /Identity >>",
            descriptor_id
        )
        .as_bytes(),
    );
    let cmap = build_unicode_cmap(&char_to_cid);
    let cmap_id = push_obj(
        &mut pdf,
        &mut offsets,
        format!("<< /Length {} >>\nstream\n{}endstream", cmap.len(), cmap).as_bytes(),
    );
    let font_id = push_obj(
        &mut pdf,
        &mut offsets,
        format!(
            "<< /Type /Font /Subtype /Type0 /BaseFont /FolioOCR /Encoding /Identity-H /DescendantFonts [{} 0 R] /ToUnicode {} 0 R >>",
            descendant_id, cmap_id
        )
        .as_bytes(),
    );

    let mut page_ids = Vec::with_capacity(page_images.len());
    for (img_path, ocr_page) in page_images.iter().zip(pages.iter()) {
        let dyn_img = image::open(img_path)?;
        let rgb = dyn_img.to_rgb8();
        let (pw, ph) = rgb.dimensions();
        let mut jpeg_bytes = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(rgb).write_to(&mut jpeg_bytes, ImageFormat::Jpeg)?;
        let jpg = jpeg_bytes.into_inner();

        let mut img_obj = Vec::with_capacity(jpg.len() + 128);
        img_obj.extend_from_slice(
            format!(
                "<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
                pw, ph, jpg.len()
            )
            .as_bytes(),
        );
        img_obj.extend_from_slice(&jpg);
        img_obj.extend_from_slice(b"\nendstream");
        let img_id = push_obj(&mut pdf, &mut offsets, &img_obj);

        // 根据显式 DPI 或像素尺寸自动推断真实渲染 DPI（220 DPI A4 约 1819×2572），避免页面放大 1.47 倍
        let page_dpi = if dpi > 10.0 {
            dpi
        } else if pw.max(ph) >= 1600 {
            220.0
        } else {
            150.0
        };
        let pt_w = (pw as f32) * 72.0 / page_dpi;
        let pt_h = (ph as f32) * 72.0 / page_dpi;
        let mut content = format!("q\n{:.2} 0 0 {:.2} 0 0 cm\n/Im0 Do\nQ\n", pt_w, pt_h);

        // Invisible searchable text overlay (Tr = 3) with horizontal scaling (Tz) to align Ctrl+F & selection boxes
        content.push_str("BT\n3 Tr\n");
        for line in &ocr_page.lines {
            let x_pt = (line.x0 as f32) * 72.0 / page_dpi;
            let y_pt = pt_h - ((line.y1 as f32) * 72.0 / page_dpi);
            let box_w_pt = ((line.x1.saturating_sub(line.x0)) as f32) * 72.0 / page_dpi;
            let fs_pt =
                (((line.y1.saturating_sub(line.y0)) as f32) * 72.0 / page_dpi).clamp(6.0, 48.0);
            let char_cnt = line.text.chars().count().max(1) as f32;
            // CIDFont 使用 /DW 1000（每字符占 1.0 * fs_pt），通过 Tz 水平缩放使隐形文本严格贴合真实文本框宽度
            let tz = if box_w_pt > 1.0 {
                (100.0 * box_w_pt / (char_cnt * fs_pt)).clamp(25.0, 250.0)
            } else {
                100.0
            };
            let hex: String = line
                .text
                .chars()
                .map(|ch| format!("{:04X}", char_to_cid[&ch]))
                .collect();
            content.push_str(&format!(
                "/F1 {:.1} Tf\n{:.1} Tz\n1 0 0 1 {:.2} {:.2} Tm\n<{}> Tj\n",
                fs_pt,
                tz,
                x_pt.max(0.0),
                y_pt.max(0.0),
                hex
            ));
        }
        content.push_str("ET\n");

        let stream_bytes = content.as_bytes();
        let mut cont_obj = Vec::with_capacity(stream_bytes.len() + 64);
        cont_obj.extend_from_slice(format!("<< /Length {} >>\nstream\n", stream_bytes.len()).as_bytes());
        cont_obj.extend_from_slice(stream_bytes);
        cont_obj.extend_from_slice(b"\nendstream");
        let cont_id = push_obj(&mut pdf, &mut offsets, &cont_obj);

        let page_body = format!(
            "<< /Type /Page /Parent {} 0 R /MediaBox [0 0 {:.2} {:.2}] /Resources << /XObject << /Im0 {} 0 R >> /Font << /F1 {} 0 R >> >> /Contents {} 0 R >>",
            pages_id, pt_w, pt_h, img_id, font_id, cont_id
        );
        let page_id = push_obj(&mut pdf, &mut offsets, page_body.as_bytes());
        page_ids.push(page_id);
    }

    // Write Pages (obj 2) and Catalog (obj 1) at end, recording exact offsets
    let kids: String = page_ids.iter().map(|id| format!("{} 0 R", id)).collect::<Vec<_>>().join(" ");
    offsets[pages_id] = pdf.len();
    pdf.extend_from_slice(
        format!(
            "{} 0 obj\n<< /Type /Pages /Kids [{}] /Count {} >>\nendobj\n",
            pages_id,
            kids,
            page_ids.len()
        )
        .as_bytes(),
    );

    offsets[catalog_id] = pdf.len();
    pdf.extend_from_slice(
        format!(
            "{} 0 obj\n<< /Type /Catalog /Pages {} 0 R >>\nendobj\n",
            catalog_id, pages_id
        )
        .as_bytes(),
    );

    let xref_pos = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
    for off in offsets.iter().skip(1) {
        pdf.extend_from_slice(format!("{:010} 00000 n \n", off).as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root {} 0 R >>\nstartxref\n{}\n%%EOF\n",
            offsets.len(),
            catalog_id,
            xref_pos
        )
        .as_bytes(),
    );

    fs::write(out_pdf, pdf)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn test_empty_text_exports_are_rejected_but_figure_exports_are_allowed() {
        assert!(ensure_ocr_content(0, 0, "纯文本").is_err());
        assert!(ensure_ocr_content(0, 0, "Word").is_err());
        assert!(ensure_ocr_content(0, 0, "可搜索 PDF").is_err());
        assert!(ensure_ocr_content(2, 0, "纯文本").is_ok());
        assert!(ensure_ocr_content(0, 1, "Markdown").is_ok());
    }

    #[test]
    fn test_connected_boxes_and_ctc_decode() {
        let mut prob = vec![0.0f32; 64 * 32];
        for y in 6..16 {
            for x in 10..42 {
                prob[y * 64 + x] = 0.85;
            }
        }
        let boxes = extract_connected_boxes(&prob, 64, 32, 0.3, 0.5);
        assert_eq!(boxes.len(), 1);
        assert_eq!(boxes[0], [10, 6, 42, 16]);

        let dict = vec!["轻".to_string(), "笺".to_string(), "F".to_string()];
        let logits = vec![
            0.05, 0.90, 0.02, 0.03,
            0.05, 0.88, 0.04, 0.03,
            0.92, 0.02, 0.03, 0.03,
            0.03, 0.02, 0.91, 0.04,
        ];
        let (text, score) = ctc_greedy_decode(&logits, 4, 4, &dict);
        assert_eq!(text, "轻笺");
        assert!(score > 0.85);
    }

    #[test]
    fn test_xy_cut_multi_column_and_docx_markdown_export() {
        let lines = vec![
            OcrLine { x0: 60, y0: 40, x1: 760, y1: 86, text: "Folio 原生多栏与表格报告".into(), score: 0.98 },
            OcrLine { x0: 60, y0: 120, x1: 350, y1: 146, text: "左栏第一行内容".into(), score: 0.97 },
            OcrLine { x0: 60, y0: 160, x1: 350, y1: 186, text: "左栏第二行内容".into(), score: 0.97 },
            OcrLine { x0: 60, y0: 200, x1: 350, y1: 226, text: "左栏第三行内容".into(), score: 0.97 },
            OcrLine { x0: 480, y0: 120, x1: 760, y1: 146, text: "右栏第一行内容".into(), score: 0.97 },
            OcrLine { x0: 480, y0: 160, x1: 760, y1: 186, text: "右栏第二行内容".into(), score: 0.97 },
            OcrLine { x0: 480, y0: 200, x1: 760, y1: 226, text: "右栏第三行内容".into(), score: 0.97 },
        ];
        let cols = split_columns_xy_cut(&lines, 820);
        assert_eq!(cols.len(), 3, "expected title + left column + right column");

        let mut interleaved_lines = vec![
            OcrLine { x0: 60, y0: 20, x1: 760, y1: 60, text: "页面标题".into(), score: 0.99 },
            OcrLine { x0: 60, y0: 100, x1: 350, y1: 126, text: "左上1".into(), score: 0.97 },
            OcrLine { x0: 60, y0: 140, x1: 350, y1: 166, text: "左上2".into(), score: 0.97 },
            OcrLine { x0: 60, y0: 180, x1: 350, y1: 206, text: "左上3".into(), score: 0.97 },
            OcrLine { x0: 480, y0: 100, x1: 760, y1: 126, text: "右上1".into(), score: 0.97 },
            OcrLine { x0: 480, y0: 140, x1: 760, y1: 166, text: "右上2".into(), score: 0.97 },
            OcrLine { x0: 480, y0: 180, x1: 760, y1: 206, text: "右上3".into(), score: 0.97 },
            OcrLine { x0: 60, y0: 230, x1: 760, y1: 270, text: "跨栏正文".into(), score: 0.99 },
            OcrLine { x0: 60, y0: 300, x1: 350, y1: 326, text: "左下1".into(), score: 0.97 },
            OcrLine { x0: 60, y0: 340, x1: 350, y1: 366, text: "左下2".into(), score: 0.97 },
            OcrLine { x0: 60, y0: 380, x1: 350, y1: 406, text: "左下3".into(), score: 0.97 },
            OcrLine { x0: 480, y0: 300, x1: 760, y1: 326, text: "右下1".into(), score: 0.97 },
            OcrLine { x0: 480, y0: 340, x1: 760, y1: 366, text: "右下2".into(), score: 0.97 },
            OcrLine { x0: 480, y0: 380, x1: 760, y1: 406, text: "右下3".into(), score: 0.97 },
            OcrLine { x0: 60, y0: 430, x1: 760, y1: 470, text: "页尾通栏".into(), score: 0.99 },
        ];
        interleaved_lines.reverse();
        let groups = split_columns_xy_cut(&interleaved_lines, 820);
        let reading_order: Vec<_> = groups
            .iter()
            .flat_map(|group| group.iter().map(|line| line.text.as_str()))
            .collect();
        assert_eq!(
            reading_order,
            [
                "页面标题", "左上1", "左上2", "左上3", "右上1", "右上2", "右上3", "跨栏正文",
                "左下1", "左下2", "左下3", "右下1", "右下2", "右下3", "页尾通栏"
            ]
        );

        let table_page = OcrPageResult {
            width: 820,
            height: 1100,
            lines: vec![
                OcrLine { x0: 80, y0: 40, x1: 420, y1: 84, text: "汇总表".into(), score: 0.98 },
                OcrLine { x0: 80, y0: 120, x1: 240, y1: 146, text: "引擎".into(), score: 0.99 },
                OcrLine { x0: 360, y0: 122, x1: 520, y1: 146, text: "状态".into(), score: 0.99 },
                OcrLine { x0: 600, y0: 122, x1: 740, y1: 146, text: "说明".into(), score: 0.99 },
                OcrLine { x0: 80, y0: 170, x1: 240, y1: 196, text: "ONNX DirectML".into(), score: 0.98 },
                OcrLine { x0: 360, y0: 171, x1: 740, y1: 195, text: "合并两列状态说明".into(), score: 0.99 },
            ],
            figures: Vec::new(),
            regions: Vec::new(),
            tables: Vec::new(),
        };
        let tmp_docx = std::env::temp_dir().join("folio_core_ocr_v2_test.docx");
        let tables = write_ocr_pages_to_docx(&[table_page.clone()], &tmp_docx).expect("write docx");
        assert_eq!(tables, 1);

        let mut z = zip::ZipArchive::new(File::open(&tmp_docx).unwrap()).unwrap();
        let mut xml = String::new();
        z.by_name("word/document.xml").unwrap().read_to_string(&mut xml).unwrap();
        assert!(xml.contains("gridSpan"));
        let _ = fs::remove_file(&tmp_docx);

        let tmp_md = std::env::temp_dir().join("folio_core_ocr_v2_test.md");
        let _ = write_ocr_pages_to_markdown(&[table_page], &tmp_md).expect("write md");
        let md_txt = fs::read_to_string(&tmp_md).unwrap();
        assert!(md_txt.contains("| 引擎 | 状态 | 说明 |"));
        let _ = fs::remove_file(&tmp_md);
    }

    #[test]
    fn test_searchable_pdf_maps_chinese_text_and_rgb_encodes_gray_scans() {
        let temp_stem = format!("folio_searchable_pdf_test_{}", std::process::id());
        let temp_dir = std::env::temp_dir();
        let image_path = temp_dir.join(format!("{}.png", temp_stem));
        let pdf_path = temp_dir.join(format!("{}.pdf", temp_stem));
        let gray = DynamicImage::ImageLuma8(image::GrayImage::from_pixel(32, 32, image::Luma([127])));
        gray.save_with_format(&image_path, ImageFormat::Png).unwrap();

        let page = OcrPageResult {
            width: 32,
            height: 32,
            lines: vec![OcrLine {
                x0: 1,
                y0: 1,
                x1: 20,
                y1: 10,
                text: "中文".into(),
                score: 0.99,
            }],
            figures: Vec::new(),
            regions: Vec::new(),
            tables: Vec::new(),
        };
        write_searchable_pdf(&[image_path.clone()], &[page], &pdf_path).expect("write searchable PDF");
        let pdf = fs::read(&pdf_path).unwrap();
        let pdf_text = String::from_utf8_lossy(&pdf);
        assert!(pdf_text.contains("/Subtype /Type0"));
        assert!(pdf_text.contains("/Encoding /Identity-H"));
        assert!(pdf_text.contains("/ToUnicode"));
        assert!(pdf_text.contains("<0001> <4E2D>"));
        assert!(pdf_text.contains("<0002> <6587>"));
        assert!(pdf_text.contains("<00010002> Tj"));
        assert!(!pdf_text.contains("<FEFF"));

        let image_dict_start = pdf_text.find("/Subtype /Image").unwrap();
        let image_dict = &pdf_text[image_dict_start..];
        let length_start = image_dict.find("/Length ").unwrap() + "/Length ".len();
        let length_end = image_dict[length_start..].find(" >>").unwrap() + length_start;
        let jpeg_length: usize = image_dict[length_start..length_end].parse().unwrap();
        let stream_start = image_dict.find("stream\n").unwrap() + "stream\n".len() + image_dict_start;
        let jpeg = &pdf[stream_start..stream_start + jpeg_length];
        assert_eq!(jpeg_component_count(jpeg), Some(3), "gray scans must be encoded as RGB JPEG");

        let _ = fs::remove_file(image_path);
        let _ = fs::remove_file(pdf_path);
    }

    fn jpeg_component_count(jpeg: &[u8]) -> Option<u8> {
        let mut offset = 2;
        while offset + 4 < jpeg.len() {
            if jpeg[offset] != 0xff {
                offset += 1;
                continue;
            }
            while offset < jpeg.len() && jpeg[offset] == 0xff {
                offset += 1;
            }
            let marker = *jpeg.get(offset)?;
            offset += 1;
            if marker == 0xd8 || marker == 0xd9 || marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
                continue;
            }
            let segment_length = u16::from_be_bytes([*jpeg.get(offset)?, *jpeg.get(offset + 1)?]) as usize;
            if (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
                return jpeg.get(offset + 7).copied();
            }
            offset += segment_length;
        }
        None
    }

    #[test]
    fn test_native_ocr_e2e_when_env_provided() {
        let Ok(ocr_dir) = std::env::var("FOLIO_OCR_TEST_DIR") else {
            return;
        };
        let Ok(img_path) = std::env::var("FOLIO_OCR_TEST_IMG") else {
            return;
        };
        let base = PathBuf::from(ocr_dir);
        let cfg = OcrEngineConfig {
            dll_path: base.join("onnxruntime.dll"),
            det_model_path: base.join("ch_PP-OCRv4_det_infer.onnx"),
            rec_model_path: if base.join("ch_PP-OCRv4_rec_server_infer.onnx").is_file() { base.join("ch_PP-OCRv4_rec_server_infer.onnx") } else { base.join("ch_PP-OCRv4_rec_infer.onnx") },
            dict_path: base.join("ppocr_keys_v1.txt"),
            device_mode: "auto".to_string(),
            layout_model_path: Some(base.join("yolov8n_layout_general6.onnx")),
            table_model_path: Some(base.join("slanet-plus.onnx")),
            cpu_threads: 4,
        };
        let mut engine = NativeOcrEngine::load(&cfg).expect("load native ONNX OCR engine");
        let out_docx = std::env::temp_dir().join("folio_native_ocr_e2e.docx");
        let out_md = std::env::temp_dir().join("folio_native_ocr_e2e.md");
        let out_pdf = std::env::temp_dir().join("folio_native_ocr_searchable.pdf");
        let summary = engine
            .ocr_images_to_docx(&[PathBuf::from(&img_path)], &out_docx, |_, _| {})
            .expect("run native OCR docx e2e");
        assert_eq!(summary.page_count, 1);
        assert!(summary.line_count >= 2, "expected >= 2 OCR lines, got {}", summary.line_count);
        assert!(out_docx.is_file());

        let md_sum = engine
            .ocr_images_to_markdown(&[PathBuf::from(&img_path)], &out_md, |_, _| {})
            .expect("run native OCR md e2e");
        assert!(md_sum.line_count >= 2);

        let pdf_sum = engine
            .ocr_images_to_searchable_pdf(&[PathBuf::from(&img_path)], &out_pdf, |_, _| {})
            .expect("run native OCR searchable pdf e2e");
        assert_eq!(pdf_sum.page_count, 1);
        assert!(out_pdf.is_file() && fs::metadata(&out_pdf).unwrap().len() > 1000);

        let _ = fs::remove_file(&out_docx);
        let _ = fs::remove_file(&out_md);
        let _ = fs::remove_file(&out_pdf);
    }

    #[test]
    fn test_layout_reflow_no_false_tables_and_gray_paper_filter() {
        // 1. 同一视觉行内水平间距较小的中文碎框应合并为正文，不误判为表格，且连续折行应回流为同一自然段且无多余空格
        let prose_page = OcrPageResult {
            width: 820,
            height: 1100,
            lines: vec![
                OcrLine { x0: 120, y0: 100, x1: 420, y1: 124, text: "这是第一段中文正文的前半句".into(), score: 0.99 },
                OcrLine { x0: 428, y0: 100, x1: 740, y1: 124, text: "紧接着同一行的后半句内容".into(), score: 0.99 },
                OcrLine { x0: 80, y0: 134, x1: 410, y1: 158, text: "折行后继续叙述同一段内容".into(), score: 0.99 },
                OcrLine { x0: 418, y0: 134, x1: 735, y1: 158, text: "并且在这里正常结束。".into(), score: 0.99 },
            ],
            figures: Vec::new(),
            regions: Vec::new(),
            tables: Vec::new(),
        };
        let tmp_docx = std::env::temp_dir().join("folio_layout_reflow_test.docx");
        let tables = write_ocr_pages_to_docx(&[prose_page], &tmp_docx).expect("write reflow docx");
        assert_eq!(tables, 0, "closely spaced prose fragments must not become a Word table");
        let mut z = zip::ZipArchive::new(File::open(&tmp_docx).unwrap()).unwrap();
        let mut xml = String::new();
        z.by_name("word/document.xml").unwrap().read_to_string(&mut xml).unwrap();
        assert!(
            xml.contains("这是第一段中文正文的前半句紧接着同一行的后半句内容折行后继续叙述同一段内容并且在这里正常结束。"),
            "wrapped Chinese prose should reflow without spurious spaces, got: {}",
            xml
        );
        assert!(xml.contains("w:firstLine=\"420\""), "indented first line should preserve first-line indent");
        let _ = fs::remove_file(&tmp_docx);

        // 2. 略带灰度的扫描纸张背景（RGB 230,230,226）不应被误裁切为假插图
        let gray_paper = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(400, 500, image::Rgb([230, 230, 226])));
        let figs = detect_non_text_figures(&gray_paper, &[]);
        assert!(figs.is_empty(), "uniform gray scan paper must produce 0 fake figures");

        // 3. 验证 SLANet_plus 表格结构解码支持 colspan + rowspan 并正确渲染 Word gridSpan + vMerge
        let toks = [
            "<tr>", "<td", " rowspan=\"2\"", ">", "</td>", "<td", " colspan=\"2\"", ">", "</td>", "</tr>",
            "<tr>", "<td></td>", "<td></td>", "</tr>",
        ];
        let boxes = vec![[0, 0, 100, 40]; toks.len()];
        let mut rows = layout::decode_slanet_tokens(&toks, &boxes);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][0].rowspan, 2);
        assert_eq!(rows[0][1].colspan, 2);
        rows[0][0].text = "类别".into();
        rows[0][1].text = "指标汇总".into();
        rows[1][0].text = "Q1".into();
        rows[1][1].text = "Q2".into();
        let st = StructuredTable { x0: 0, y0: 0, x1: 400, y1: 120, rows };
        let tbl_xml = layout::render_structured_table_docx(&st);
        assert!(tbl_xml.contains("w:gridSpan w:val=\"2\""));
        assert!(tbl_xml.contains("w:vMerge w:val=\"restart\""));
        assert!(tbl_xml.contains("<w:vMerge/>"));
    }

    #[test]
    fn test_slanet_rowspan_total_cols_no_trailing_cell_drop() {
        // Row 0 has rowspan=2 in col 0 + 1 col = 2 cells; Row 1 has 2 cells (cols 1 & 2) -> total_cols must be 3!
        let rows = vec![
            vec![
                layout::TableCell { text: "组别".into(), colspan: 1, rowspan: 2, x0: 0, y0: 0, x1: 100, y1: 80 },
                layout::TableCell { text: "一月".into(), colspan: 1, rowspan: 1, x0: 100, y0: 0, x1: 200, y1: 40 },
            ],
            vec![
                layout::TableCell { text: "二月".into(), colspan: 1, rowspan: 1, x0: 100, y0: 40, x1: 200, y1: 80 },
                layout::TableCell { text: "三月".into(), colspan: 1, rowspan: 1, x0: 200, y0: 40, x1: 300, y1: 80 },
            ],
        ];
        assert_eq!(layout::compute_total_cols(&rows), 3);
        let st = StructuredTable { x0: 0, y0: 0, x1: 300, y1: 80, rows };
        let docx_xml = layout::render_structured_table_docx(&st);
        assert!(docx_xml.contains("三月"), "trailing cell must not be dropped in DOCX");
        let md = layout::render_structured_table_markdown(&st);
        assert!(md.contains("三月"), "trailing cell must not be dropped in Markdown");
    }

    #[test]
    fn test_xy_cut_never_drops_lines_overlapping_full_line_y_band() {
        // 6+ narrow lines across left/right columns + a full-width line whose [y0, y1] overlaps a narrow line's center_y
        let lines = vec![
            OcrLine { x0: 40, y0: 50, x1: 300, y1: 70, text: "L1".into(), score: 0.99 },
            OcrLine { x0: 500, y0: 50, x1: 760, y1: 70, text: "R1".into(), score: 0.99 },
            OcrLine { x0: 40, y0: 100, x1: 760, y1: 140, text: "FULL".into(), score: 0.99 },
            // center_y = 120 falls inside FULL [100, 140]!
            OcrLine { x0: 40, y0: 110, x1: 300, y1: 130, text: "OVERLAP".into(), score: 0.99 },
            OcrLine { x0: 40, y0: 160, x1: 300, y1: 180, text: "L2".into(), score: 0.99 },
            OcrLine { x0: 500, y0: 160, x1: 760, y1: 180, text: "R2".into(), score: 0.99 },
            OcrLine { x0: 40, y0: 200, x1: 300, y1: 220, text: "L3".into(), score: 0.99 },
            OcrLine { x0: 500, y0: 200, x1: 760, y1: 220, text: "R3".into(), score: 0.99 },
        ];
        let groups = split_columns_xy_cut(&lines, 820);
        let flattened: Vec<String> = groups.into_iter().flatten().map(|l| l.text).collect();
        assert_eq!(flattened.len(), lines.len(), "XY-Cut must not silently drop any line: {:?}", flattened);
        assert!(flattened.contains(&"OVERLAP".to_string()));
    }

    #[test]
    fn test_searchable_pdf_220dpi_mediabox_and_tz() {
        let dir = std::env::temp_dir().join("folio_test_searchable_220dpi");
        let _ = fs::create_dir_all(&dir);
        let img_path = dir.join("page1.png");
        let pdf_path = dir.join("out.pdf");
        let img = image::RgbImage::from_pixel(1819, 2572, image::Rgb([255, 255, 255]));
        img.save(&img_path).unwrap();
        let page = OcrPageResult {
            width: 1819,
            height: 2572,
            lines: vec![OcrLine { x0: 100, y0: 100, x1: 400, y1: 140, text: "Invoice 2026".into(), score: 0.98 }],
            figures: vec![],
            regions: vec![],
            tables: vec![],
        };
        write_searchable_pdf_with_dpi(&[img_path.clone()], &[page], &pdf_path, 220.0).unwrap();
        let raw = fs::read(&pdf_path).unwrap();
        let text = String::from_utf8_lossy(&raw);
        assert!(text.contains("/MediaBox [0 0 595."), "220 DPI A4 must map to ~595pt width, not 150 DPI 873pt");
        assert!(text.contains(" Tz\n"), "searchable PDF must emit Tz horizontal scaling");
        let _ = fs::remove_dir_all(&dir);
    }
}
