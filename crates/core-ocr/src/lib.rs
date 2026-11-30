//! 纯 Rust ONNX Runtime OCR 与轻量版面重建引擎（DirectML / 多核 CPU）。
//! - 通过 `ort` 的 `load-dynamic` 按需加载插件目录中的 `onnxruntime.dll`，保持主程序极简体积。
//! - 完整实现飞桨 PP-OCRv4 DBNet 文本检测、批处理 CTC 文本识别、空间多列/表格聚类与原生 OOXML `.docx` 生成。

use image::{imageops::FilterType, DynamicImage, GenericImageView};
use ort::environment::Environment;
use ort::session::{builder::GraphOptimizationLevel, Session};
use ort::value::Tensor;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::Write;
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

/// 单次整份文档 OCR 转换汇总结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrDocxSummary {
    pub page_count: usize,
    pub line_count: usize,
    pub table_count: usize,
    pub actual_device: String,
    pub fallback_reason: Option<String>,
}

/// 单次图像 OCR 输出为 Markdown 的汇总结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrMarkdownSummary {
    pub page_count: usize,
    pub line_count: usize,
    pub char_count: usize,
    pub markdown: String,
    pub actual_device: String,
    pub fallback_reason: Option<String>,
}

static ORT_ENV: OnceLock<std::result::Result<Environment, String>> = OnceLock::new();

/// 确保 ONNX Runtime 动态库仅初始化一次并返回全局 Environment 引用。
fn ensure_ort_env(dll_path: &Path) -> Result<&'static Environment> {
    if !dll_path.is_file() {
        return Err(OcrError::InvalidInput(format!(
            "未找到 ONNX Runtime 动态库: {}",
            dll_path.display()
        )));
    }
    let res = ORT_ENV.get_or_init(|| {
        ort::init_from(dll_path)
            .map_err(|e| format!("加载 ONNX Runtime 动态库失败: {}", e))?
            .build()
            .map_err(|e| format!("初始化 ONNX Runtime 环境失败: {}", e))
    });
    res.as_ref().map_err(|e| OcrError::Ort(e.clone()))
}

/// 原生 ONNX Runtime OCR 引擎实例，持有检测/识别双会话与字符字典。
pub struct NativeOcrEngine {
    det_session: Session,
    rec_session: Session,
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

        Ok(Self {
            det_session,
            rec_session,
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

    /// 对单页图像执行 DBNet 文本检测 + 批处理 CTC 文字识别，返回按阅读顺序排列的文本行。
    pub fn recognize_image(&mut self, img: &DynamicImage) -> Result<Vec<OcrLine>> {
        let boxes = self.detect_text_boxes(img)?;
        if boxes.is_empty() {
            return Ok(Vec::new());
        }
        self.recognize_cropped_boxes(img, &boxes)
    }

    /// 使用 PP-OCRv4 DBNet 检测图像中的文本行包围盒。
    fn detect_text_boxes(&mut self, img: &DynamicImage) -> Result<Vec<[u32; 4]>> {
        let (orig_w, orig_h) = img.dimensions();
        if orig_w < 4 || orig_h < 4 {
            return Ok(Vec::new());
        }

        let max_side = 960.0f32;
        let ratio = if (orig_w.max(orig_h) as f32) > max_side {
            max_side / (orig_w.max(orig_h) as f32)
        } else {
            1.0
        };
        let resize_w = (((orig_w as f32 * ratio) / 32.0).round().max(1.0) as u32) * 32;
        let resize_h = (((orig_h as f32 * ratio) / 32.0).round().max(1.0) as u32) * 32;

        let resized = img.resize_exact(resize_w, resize_h, FilterType::Triangle).to_rgb8();
        let hw = (resize_h * resize_w) as usize;
        let mut input_data = vec![0.0f32; 3 * hw];
        const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
        const STD: [f32; 3] = [0.229, 0.224, 0.225];

        for y in 0..resize_h as usize {
            for x in 0..resize_w as usize {
                let px = resized.get_pixel(x as u32, y as u32);
                let idx = y * (resize_w as usize) + x;
                input_data[idx] = (px[0] as f32 / 255.0 - MEAN[0]) / STD[0];
                input_data[hw + idx] = (px[1] as f32 / 255.0 - MEAN[1]) / STD[1];
                input_data[2 * hw + idx] = (px[2] as f32 / 255.0 - MEAN[2]) / STD[2];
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
            // DBNet unclip 近似外扩，避免切掉字符边缘
            let pad_x = (bh * 0.45).max(3.0);
            let pad_y = (bh * 0.32).max(2.0);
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

        // 按从上到下（同行容差 12px）、从左到右排序
        mapped.sort_by(|a, b| {
            let dy = (a[1] as i64) - (b[1] as i64);
            if dy.abs() <= 12 {
                a[0].cmp(&b[0])
            } else {
                a[1].cmp(&b[1])
            }
        });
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

        // 按宽高比排序，减少同一批次内的右侧填充浪费
        let mut indexed: Vec<(usize, [u32; 4], f32)> = boxes
            .iter()
            .enumerate()
            .map(|(idx, &b)| {
                let w = (b[2].saturating_sub(b[0])).max(1) as f32;
                let h = (b[3].saturating_sub(b[1])).max(1) as f32;
                (idx, b, w / h)
            })
            .collect();
        indexed.sort_by(|a, b| a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal));

        let mut results: Vec<Option<OcrLine>> = vec![None; boxes.len()];

        for chunk in indexed.chunks(batch_size) {
            let mut max_w = 320usize;
            let mut resized_crops = Vec::with_capacity(chunk.len());
            for &(_, b, ratio) in chunk {
                let target_w = ((REC_H as f32 * ratio).ceil() as usize).clamp(16, 1280);
                if target_w > max_w {
                    max_w = target_w;
                }
                let crop = img.crop_imm(b[0], b[1], b[2] - b[0], b[3] - b[1]);
                let rgb = crop.resize_exact(target_w as u32, REC_H as u32, FilterType::Triangle).to_rgb8();
                resized_crops.push((target_w, rgb));
            }
            // 对齐至 32 倍数，减少 DirectML 动态 shape 重编译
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
                        batch_buf[base + off] = (px[0] as f32 / 255.0 - 0.5) / 0.5;
                        batch_buf[base + plane + off] = (px[1] as f32 / 255.0 - 0.5) / 0.5;
                        batch_buf[base + 2 * plane + off] = (px[2] as f32 / 255.0 - 0.5) / 0.5;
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

    fn recognize_pages<F>(
        &mut self,
        page_images: &[PathBuf],
        mut on_progress: F,
    ) -> Result<(Vec<Vec<OcrLine>>, usize)>
    where
        F: FnMut(u8, String),
    {
        if page_images.is_empty() {
            return Err(OcrError::InvalidInput("未提供可识别的页面图像".to_string()));
        }
        let total_pages = page_images.len();
        let dev_cn = if self.actual_device == "directml" {
            "DirectML GPU 加速"
        } else {
            "多核 CPU 原生推理"
        };

        let mut all_pages: Vec<Vec<OcrLine>> = Vec::with_capacity(total_pages);
        let mut total_lines = 0usize;

        for (idx, img_path) in page_images.iter().enumerate() {
            let t0 = Instant::now();
            let img = image::open(img_path)?;
            let lines = self.recognize_image(&img)?;
            total_lines += lines.len();
            all_pages.push(lines);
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

        Ok((all_pages, total_lines))
    }

    /// 批量识别多页渲染图像并重建为可编辑 `.docx` 文档。
    pub fn ocr_images_to_docx<F>(
        &mut self,
        page_images: &[PathBuf],
        out_docx: &Path,
        mut on_progress: F,
    ) -> Result<OcrDocxSummary>
    where
        F: FnMut(u8, String),
    {
        let (all_pages, total_lines) = self.recognize_pages(page_images, &mut on_progress)?;
        let total_pages = page_images.len();
        if total_lines == 0 {
            return Err(OcrError::InvalidInput(
                "未识别到可写入 Word 的文本，请检查图像内容与清晰度".to_string(),
            ));
        }
        on_progress(94, format!("已识别 {} 页共 {} 行，正在重建 Word 段落与表格…", total_pages, total_lines));
        let table_count = write_ocr_pages_to_docx(&all_pages, out_docx)?;
        on_progress(98, "原生 OCR 排版重建完成，正在执行质量体检…".to_string());

        Ok(OcrDocxSummary {
            page_count: total_pages,
            line_count: total_lines,
            table_count,
            actual_device: self.actual_device.clone(),
            fallback_reason: self.fallback_reason.clone(),
        })
    }

    /// 批量识别图像并输出按页面和阅读顺序整理的 Markdown 文档。
    pub fn ocr_images_to_markdown<F>(
        &mut self,
        page_images: &[PathBuf],
        out_markdown: &Path,
        mut on_progress: F,
    ) -> Result<OcrMarkdownSummary>
    where
        F: FnMut(u8, String),
    {
        let (all_pages, line_count) = self.recognize_pages(page_images, &mut on_progress)?;
        let markdown = format_ocr_pages_as_markdown(&all_pages)?;
        if let Some(parent) = out_markdown.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        fs::write(out_markdown, &markdown)?;
        let page_count = page_images.len();
        let char_count = markdown.chars().count();
        on_progress(94, format!("已识别 {} 页共 {} 行，正在写入 Markdown…", page_count, line_count));
        on_progress(98, "原生 OCR Markdown 文档已写入".to_string());
        Ok(OcrMarkdownSummary {
            page_count,
            line_count,
            char_count,
            markdown,
            actual_device: self.actual_device.clone(),
            fallback_reason: self.fallback_reason.clone(),
        })
    }
}

/// 构建优先启用 DirectML 的 ONNX Runtime 会话。
fn build_directml_session(env: &Environment, model_path: &Path, threads: usize) -> Result<Session> {
    #[cfg(target_os = "windows")]
    {
        let ep = ort::ep::DirectML::default().build();
        Session::builder(env)
            .map_err(|e| OcrError::Ort(e.to_string()))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| OcrError::Ort(e.to_string()))?
            .with_intra_threads(threads)
            .map_err(|e| OcrError::Ort(e.to_string()))?
            .with_execution_providers([ep])
            .map_err(|e| OcrError::Ort(format!("注册 DirectML 执行提供器失败: {}", e)))?
            .commit_from_file(model_path)
            .map_err(|e| OcrError::Ort(format!("加载 ONNX 模型至 DirectML 失败: {}", e)))
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (env, model_path, threads);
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
            if count >= 12 && bw >= 4 && bh >= 3 && (sum_prob / count as f32) >= box_thresh {
                boxes.push([min_x as u32, min_y as u32, (max_x + 1) as u32, (max_y + 1) as u32]);
            }
        }
    }
    boxes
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
fn xml_escape(s: &str) -> String {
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

/// 将同一页面中垂直中心接近的 OCR 框聚类为水平视觉行。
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

/// 将 OCR 页面按纵向阅读顺序和视觉行整理为 Markdown 文本。
pub fn format_ocr_pages_as_markdown(pages: &[Vec<OcrLine>]) -> Result<String> {
    if pages.is_empty() || pages.iter().all(Vec::is_empty) {
        return Err(OcrError::InvalidInput(
            "未识别到可写入 Markdown 的文本，请检查图像内容与清晰度".to_string(),
        ));
    }

    let mut markdown = String::new();
    for (page_idx, lines) in pages.iter().enumerate() {
        if page_idx > 0 {
            markdown.push_str("\n---\n\n");
        }
        markdown.push_str(&format!("## Page {}\n\n", page_idx + 1));
        if lines.is_empty() {
            markdown.push_str("*此页未识别到文本。*\n");
            continue;
        }

        let mut heights: Vec<u32> = lines.iter().map(|line| line.y1.saturating_sub(line.y0).max(1)).collect();
        heights.sort_unstable();
        let median_height = heights[heights.len() / 2] as f32;
        for row in group_lines_into_rows(lines) {
            let text = row.iter().map(|line| line.text.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" | ");
            if text.is_empty() {
                continue;
            }
            let average_height = row
                .iter()
                .map(|line| line.y1.saturating_sub(line.y0) as f32)
                .sum::<f32>()
                / row.len().max(1) as f32;
            if row.len() == 1 && average_height >= median_height * 1.28 && text.chars().count() <= 60 {
                markdown.push_str("### ");
                markdown.push_str(&text);
            } else {
                markdown.push_str(&text);
            }
            markdown.push_str("  \n");
        }
        markdown.push('\n');
    }
    Ok(markdown)
}

/// 将多页 OCR 识别结果按空间排版与表格结构聚类，写出标准可编辑 `.docx` 归档，并返回检出的表格数。
pub fn write_ocr_pages_to_docx(pages: &[Vec<OcrLine>], out_docx: &Path) -> Result<usize> {
    if let Some(parent) = out_docx.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let mut body_xml = String::with_capacity(8192);
    let mut table_count = 0usize;

    for (page_idx, lines) in pages.iter().enumerate() {
        if page_idx > 0 {
            body_xml.push_str("<w:p><w:r><w:br w:type=\"page\"/></w:r></w:p>");
        }
        let rows = group_lines_into_rows(lines);
        // 估算页面常规正文字高（中位数），用于区分标题与正文
        let mut heights: Vec<u32> = lines.iter().map(|l| l.y1.saturating_sub(l.y0).max(1)).collect();
        heights.sort_unstable();
        let median_h = heights.get(heights.len() / 2).copied().unwrap_or(24) as f32;

        let mut i = 0usize;
        while i < rows.len() {
            // 连续 2 行及以上且每行包含 >= 2 个明显分列单元格时，自动重建为 Word 表格
            if rows[i].len() >= 2 && i + 1 < rows.len() && rows[i + 1].len() >= 2 {
                let start = i;
                while i < rows.len() && rows[i].len() >= 2 {
                    i += 1;
                }
                let tbl_rows = &rows[start..i];
                let cols = tbl_rows.iter().map(|r| r.len()).max().unwrap_or(2);
                table_count += 1;
                body_xml.push_str(
                    "<w:tbl><w:tblPr><w:tblW w:w=\"9000\" w:type=\"dxa\"/><w:tblBorders>\
                     <w:top w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
                     <w:left w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
                     <w:bottom w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
                     <w:right w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
                     <w:insideH w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
                     <w:insideV w:val=\"single\" w:sz=\"4\" w:space=\"0\" w:color=\"CBD5E1\"/>\
                     </w:tblBorders></w:tblPr>",
                );
                let col_w = (9000 / cols.max(1)).max(800);
                for r in tbl_rows {
                    body_xml.push_str("<w:tr>");
                    for c in 0..cols {
                        let cell_txt = r.get(c).map(|l| l.text.as_str()).unwrap_or("");
                        body_xml.push_str(&format!(
                            "<w:tc><w:tcPr><w:tcW w:w=\"{}\" w:type=\"dxa\"/></w:tcPr><w:p><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p></w:tc>",
                            col_w,
                            xml_escape(cell_txt)
                        ));
                    }
                    body_xml.push_str("</w:tr>");
                }
                body_xml.push_str("</w:tbl>");
                continue;
            }

            let row = &rows[i];
            let merged_text = row
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let avg_h = row.iter().map(|l| l.y1.saturating_sub(l.y0) as f32).sum::<f32>() / row.len().max(1) as f32;
            let is_heading = row.len() == 1 && avg_h >= median_h * 1.28 && merged_text.chars().count() <= 45;

            if is_heading {
                body_xml.push_str(&format!(
                    "<w:p><w:pPr><w:spacing w:before=\"160\" w:after=\"80\"/></w:pPr><w:r><w:rPr><w:b/><w:sz w:val=\"30\"/></w:rPr><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                    xml_escape(&merged_text)
                ));
            } else {
                body_xml.push_str(&format!(
                    "<w:p><w:pPr><w:spacing w:after=\"100\"/></w:pPr><w:r><w:t xml:space=\"preserve\">{}</w:t></w:r></w:p>",
                    xml_escape(&merged_text)
                ));
            }
            i += 1;
        }
    }

    let document_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
         <w:body>{}<w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/><w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\"/></w:sectPr></w:body></w:document>",
        body_xml
    );

    let file = File::create(out_docx)?;
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("[Content_Types].xml", opts)?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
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
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
</Relationships>"#,
    )?;

    zip.start_file("word/styles.xml", opts)?;
    zip.write_all(
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Microsoft YaHei" w:eastAsia="Microsoft YaHei" w:hAnsi="Microsoft YaHei"/><w:sz w:val="21"/></w:rPr></w:rPrDefault></w:docDefaults>
</w:styles>"#,
    )?;

    zip.start_file("word/document.xml", opts)?;
    zip.write_all(document_xml.as_bytes())?;
    zip.finish()?;

    Ok(table_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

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
        // 4 classes: 0=blank, 1="轻", 2="笺", 3="F"
        let logits = vec![
            0.05, 0.90, 0.02, 0.03,
            0.05, 0.88, 0.04, 0.03, // duplicate -> collapsed
            0.92, 0.02, 0.03, 0.03, // blank
            0.03, 0.02, 0.91, 0.04,
        ];
        let (text, score) = ctc_greedy_decode(&logits, 4, 4, &dict);
        assert_eq!(text, "轻笺");
        assert!(score > 0.85);
    }

    #[test]
    fn markdown_export_preserves_page_boundaries_and_visual_rows() {
        let pages = vec![
            vec![
                OcrLine { x0: 20, y0: 20, x1: 260, y1: 58, text: "扫描件标题".into(), score: 0.99 },
                OcrLine { x0: 20, y0: 90, x1: 160, y1: 112, text: "字段".into(), score: 0.98 },
                OcrLine { x0: 280, y0: 90, x1: 400, y1: 112, text: "内容".into(), score: 0.98 },
            ],
            vec![OcrLine { x0: 20, y0: 24, x1: 240, y1: 46, text: "第二页文字".into(), score: 0.97 }],
        ];
        let markdown = format_ocr_pages_as_markdown(&pages).expect("format Markdown");
        assert!(markdown.contains("## Page 1"));
        assert!(markdown.contains("### 扫描件标题"));
        assert!(markdown.contains("字段 | 内容"));
        assert!(markdown.contains("---\n\n## Page 2"));
        assert!(markdown.contains("第二页文字"));
    }

    #[test]
    fn markdown_export_rejects_documents_without_recognized_text() {
        assert!(format_ocr_pages_as_markdown(&[Vec::new()]).is_err());
    }

    #[test]
    fn test_layout_clustering_and_docx_table_generation() {
        let lines = vec![
            OcrLine { x0: 80, y0: 40, x1: 420, y1: 84, text: "Folio 原生 OCR 报告".into(), score: 0.98 },
            OcrLine { x0: 80, y0: 120, x1: 600, y1: 146, text: "本测试验证标题与表格重建。".into(), score: 0.97 },
            OcrLine { x0: 80, y0: 200, x1: 240, y1: 226, text: "引擎".into(), score: 0.99 },
            OcrLine { x0: 360, y0: 202, x1: 520, y1: 226, text: "状态".into(), score: 0.99 },
            OcrLine { x0: 80, y0: 250, x1: 240, y1: 276, text: "ONNX DirectML".into(), score: 0.98 },
            OcrLine { x0: 360, y0: 251, x1: 520, y1: 275, text: "PASS".into(), score: 0.99 },
        ];
        let tmp = std::env::temp_dir().join("folio_core_ocr_unit_test.docx");
        let tables = write_ocr_pages_to_docx(&[lines], &tmp).expect("write docx");
        assert_eq!(tables, 1);

        let mut z = zip::ZipArchive::new(File::open(&tmp).unwrap()).unwrap();
        let mut xml = String::new();
        z.by_name("word/document.xml").unwrap().read_to_string(&mut xml).unwrap();
        assert!(xml.contains("Folio 原生 OCR 报告"));
        assert!(xml.contains("<w:tbl>"));
        assert!(xml.contains("ONNX DirectML"));
        let _ = fs::remove_file(&tmp);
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
            rec_model_path: base.join("ch_PP-OCRv4_rec_infer.onnx"),
            dict_path: base.join("ppocr_keys_v1.txt"),
            device_mode: "auto".to_string(),
            cpu_threads: 4,
        };
        let mut engine = NativeOcrEngine::load(&cfg).expect("load native ONNX OCR engine");
        let out_docx = std::env::temp_dir().join("folio_native_ocr_e2e.docx");
        let summary = engine
            .ocr_images_to_docx(&[PathBuf::from(img_path)], &out_docx, |_, _| {})
            .expect("run native OCR e2e");
        assert_eq!(summary.page_count, 1);
        assert!(summary.line_count >= 2, "expected >= 2 OCR lines, got {}", summary.line_count);
        assert!(out_docx.is_file());
        let _ = fs::remove_file(&out_docx);
    }
}
