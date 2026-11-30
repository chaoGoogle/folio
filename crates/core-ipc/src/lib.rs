//! `core-ipc` — Unified JSON-serializable command layer shared by Tauri 2.0 `src-tauri`,
//! CLI, and integration tests.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IpcResponse<T> {
    pub ok: bool,
    pub data: Option<T>,
    pub error: Option<String>,
}

impl<T> IpcResponse<T> {
    pub fn success(data: T) -> Self {
        Self { ok: true, data: Some(data), error: None }
    }
    pub fn fail(err: impl ToString) -> Self {
        Self { ok: false, data: None, error: Some(err.to_string()) }
    }
}

pub fn ipc_detect_engines() -> IpcResponse<Vec<core_convert::EngineInfo>> {
    IpcResponse::success(core_convert::detect_available_engines())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfMergeReq {
    pub inputs: Vec<String>,
    pub output: String,
}

pub fn ipc_merge_pdfs(req: PdfMergeReq) -> IpcResponse<usize> {
    let paths: Vec<PathBuf> = req.inputs.into_iter().map(PathBuf::from).collect();
    match core_pdf::merge_pdfs(&paths, PathBuf::from(req.output)) {
        Ok(pages) => IpcResponse::success(pages),
        Err(e) => IpcResponse::fail(e),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfSplitRangesReq {
    pub input: String,
    pub ranges_spec: String,
    pub output_dir: String,
    pub prefix: String,
}

pub fn ipc_split_pdf_ranges(req: PdfSplitRangesReq) -> IpcResponse<Vec<String>> {
    let ranges = match core_pdf::parse_page_ranges(&req.ranges_spec) {
        Ok(r) => r,
        Err(e) => return IpcResponse::fail(e),
    };
    match core_pdf::split_pdf_by_ranges(
        PathBuf::from(req.input),
        &ranges,
        PathBuf::from(req.output_dir),
        &req.prefix,
    ) {
        Ok(paths) => IpcResponse::success(paths.into_iter().map(|p| p.display().to_string()).collect()),
        Err(e) => IpcResponse::fail(e),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfEditReq {
    pub input: String,
    pub output: String,
    pub rotations: Vec<(u32, i32)>,
    pub delete_pages: Vec<u32>,
}

pub fn ipc_edit_pdf_pages(req: PdfEditReq) -> IpcResponse<usize> {
    let mut rots = Vec::with_capacity(req.rotations.len());
    for (page, deg) in req.rotations {
        match core_pdf::Rotation::try_from(deg) {
            Ok(r) => rots.push((page, r)),
            Err(e) => return IpcResponse::fail(e),
        }
    }
    let opts = core_pdf::PageEditOptions {
        rotations: rots,
        delete_pages: req.delete_pages,
    };
    match core_pdf::edit_pdf_pages(PathBuf::from(req.input), PathBuf::from(req.output), &opts) {
        Ok(rem) => IpcResponse::success(rem),
        Err(e) => IpcResponse::fail(e),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfWatermarkReq {
    pub input: String,
    pub output: String,
    pub text: String,
    pub opacity: Option<f32>,
    pub angle_deg: Option<f32>,
    pub font_size: Option<f32>,
}

pub fn ipc_add_watermark(req: PdfWatermarkReq) -> IpcResponse<usize> {
    let mut opts = core_pdf::WatermarkOptions::new(req.text);
    if let Some(o) = req.opacity { opts.opacity = o; }
    if let Some(a) = req.angle_deg { opts.angle_deg = a; }
    if let Some(s) = req.font_size { opts.font_size = s; }
    match core_pdf::add_text_watermark(PathBuf::from(req.input), PathBuf::from(req.output), &opts) {
        Ok(pages) => IpcResponse::success(pages),
        Err(e) => IpcResponse::fail(e),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PathPairReq {
    pub input: String,
    pub output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompressPdfData {
    pub original_bytes: u64,
    pub compressed_bytes: u64,
    pub pruned_objects: usize,
}

pub fn ipc_compress_pdf(req: PathPairReq) -> IpcResponse<CompressPdfData> {
    match core_pdf::compress_pdf(PathBuf::from(req.input), PathBuf::from(req.output)) {
        Ok(s) => IpcResponse::success(CompressPdfData {
            original_bytes: s.original_bytes,
            compressed_bytes: s.compressed_bytes,
            pruned_objects: s.pruned_objects,
        }),
        Err(e) => IpcResponse::fail(e),
    }
}

pub fn ipc_remove_watermark(req: PathPairReq) -> IpcResponse<usize> {
    match core_pdf::remove_watermark_annotations(PathBuf::from(req.input), PathBuf::from(req.output)) {
        Ok(n) => IpcResponse::success(n),
        Err(e) => IpcResponse::fail(e),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocxReplaceReq {
    pub input: String,
    pub output: String,
    pub rules: Vec<(String, String)>,
    pub use_regex: bool,
}

pub fn ipc_replace_docx(req: DocxReplaceReq) -> IpcResponse<core_docx::ReplaceReport> {
    let rules = req
        .rules
        .into_iter()
        .map(|(f, r)| {
            if req.use_regex {
                core_docx::ReplaceRule::regex(f, r)
            } else {
                core_docx::ReplaceRule::literal(f, r)
            }
        })
        .collect();
    let opts = core_docx::ReplaceOptions {
        rules,
        scope: core_docx::ReplaceScope::default(),
    };
    match core_docx::replace_in_docx(&PathBuf::from(req.input), &PathBuf::from(req.output), &opts) {
        Ok(rep) => IpcResponse::success(rep),
        Err(e) => IpcResponse::fail(e),
    }
}

pub fn ipc_clean_docx(req: PathPairReq) -> IpcResponse<core_docx::CleanMetadataReport> {
    match core_docx::clean_docx_metadata(
        &PathBuf::from(req.input),
        &PathBuf::from(req.output),
        &core_docx::CleanMetadataOptions::default(),
    ) {
        Ok(rep) => IpcResponse::success(rep),
        Err(e) => IpcResponse::fail(e),
    }
}

pub fn ipc_slim_docx(req: PathPairReq) -> IpcResponse<core_docx::SlimReport> {
    match core_docx::slim_docx(
        &PathBuf::from(req.input),
        &PathBuf::from(req.output),
        &core_docx::SlimOptions::default(),
    ) {
        Ok(rep) => IpcResponse::success(rep),
        Err(e) => IpcResponse::fail(e),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocxDiffReq {
    pub left: String,
    pub right: String,
}

pub fn ipc_diff_docx(req: DocxDiffReq) -> IpcResponse<core_docx::DocxDiffReport> {
    match core_docx::diff_docx(&PathBuf::from(req.left), &PathBuf::from(req.right)) {
        Ok(rep) => IpcResponse::success(rep),
        Err(e) => IpcResponse::fail(e),
    }
}

pub fn ipc_repair_docx(req: PathPairReq) -> IpcResponse<core_docx::RepairReport> {
    match core_docx::repair_docx(&PathBuf::from(req.input), &PathBuf::from(req.output)) {
        Ok(rep) => IpcResponse::success(rep),
        Err(e) => IpcResponse::fail(e),
    }
}

pub fn ipc_pdf_to_markdown(req: PathPairReq) -> IpcResponse<core_convert::PdfToMarkdownResult> {
    match core_convert::pdf_to_markdown_file(
        &PathBuf::from(req.input),
        &PathBuf::from(req.output),
        &core_convert::PdfToMarkdownOptions::default(),
    ) {
        Ok(res) => IpcResponse::success(res),
        Err(e) => IpcResponse::fail(e),
    }
}

pub fn ipc_pdf_to_docx(req: PathPairReq) -> IpcResponse<core_convert::PdfToDocxResult> {
    match core_convert::pdf_to_docx_high_fidelity(
        &PathBuf::from(&req.input),
        &PathBuf::from(&req.output),
    ) {
        Ok(hf) => {
            let quality = core_convert::inspect_docx_quality(&PathBuf::from(&req.input), &hf.output_path);
            let para_count = quality.paragraph_count;
            IpcResponse::success(core_convert::PdfToDocxResult {
                output_path: hf.output_path,
                page_count: hf.page_count,
                paragraph_count: para_count,
                images_extracted: hf.images_extracted,
                file_size_bytes: hf.file_size_bytes,
                engine_used: hf.engine_used.display_label().to_string(),
                quality: Some(quality),
            })
        }
        Err(e) => IpcResponse::fail(e),
    }
}

pub fn ipc_ofd_to_pdf(req: PathPairReq) -> IpcResponse<core_convert::OfdToPdfResult> {
    match core_convert::ofd_to_pdf(
        &PathBuf::from(req.input),
        &PathBuf::from(req.output),
        &core_convert::OfdToPdfOptions::default(),
    ) {
        Ok(res) => IpcResponse::success(res),
        Err(e) => IpcResponse::fail(e),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchRenameReq {
    pub files: Vec<String>,
    pub prefix: String,
    pub start_index: usize,
    pub index_digits: usize,
}

fn expand_batch_paths(files: Vec<String>) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for raw in files {
        let p = PathBuf::from(raw);
        if p.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&p) {
                let mut dir_files: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|child| child.is_file())
                    .collect();
                dir_files.sort();
                paths.extend(dir_files);
            }
        } else {
            paths.push(p);
        }
    }
    paths
}

pub fn ipc_preview_batch_rename(req: BatchRenameReq) -> IpcResponse<core_batch::BatchRenamePreview> {
    let paths = expand_batch_paths(req.files);
    let rule = core_batch::BatchRenameRule {
        prefix: req.prefix,
        start_index: req.start_index,
        index_digits: req.index_digits,
        ..Default::default()
    };
    match core_batch::preview_batch_rename(&paths, &rule) {
        Ok(p) => IpcResponse::success(p),
        Err(e) => IpcResponse::fail(e),
    }
}

pub fn ipc_execute_batch_rename(req: BatchRenameReq) -> IpcResponse<core_batch::BatchRenameReport> {
    let paths = expand_batch_paths(req.files);
    let rule = core_batch::BatchRenameRule {
        prefix: req.prefix,
        start_index: req.start_index,
        index_digits: req.index_digits,
        ..Default::default()
    };
    match core_batch::execute_batch_rename(&paths, &rule) {
        Ok(rep) => IpcResponse::success(rep),
        Err(e) => IpcResponse::fail(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Document, Object, Stream};
    use tempfile::tempdir;

    fn make_pdf(path: &std::path::Path, text: &str) {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let content = format!("BT /F1 12 Tf 72 720 Td ({text}) Tj ET");
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        doc.save(path).unwrap();
    }

    #[test]
    fn test_ipc_json_roundtrip_and_pdf_pipeline() {
        let dir = tempdir().unwrap();
        let p1 = dir.path().join("p1.pdf");
        let p2 = dir.path().join("p2.pdf");
        let merged = dir.path().join("merged.pdf");
        let wm = dir.path().join("wm.pdf");
        let comp = dir.path().join("comp.pdf");
        let docx = dir.path().join("out.docx");
        make_pdf(&p1, "IPC Test Page 1");
        make_pdf(&p2, "IPC Test Page 2");

        let eng_json = serde_json::to_string(&ipc_detect_engines()).unwrap();
        assert!(eng_json.contains("\"ok\":true"));

        let merge_res = ipc_merge_pdfs(PdfMergeReq {
            inputs: vec![p1.display().to_string(), p2.display().to_string()],
            output: merged.display().to_string(),
        });
        assert!(merge_res.ok && merge_res.data == Some(2));

        let wm_res = ipc_add_watermark(PdfWatermarkReq {
            input: merged.display().to_string(),
            output: wm.display().to_string(),
            text: "INTERNAL".into(),
            opacity: Some(0.25),
            angle_deg: Some(35.0),
            font_size: Some(24.0),
        });
        assert!(wm_res.ok && wm_res.data == Some(2));

        let comp_res = ipc_compress_pdf(PathPairReq {
            input: wm.display().to_string(),
            output: comp.display().to_string(),
        });
        assert!(comp_res.ok && comp_res.data.unwrap().compressed_bytes > 0);

        let docx_res = ipc_pdf_to_docx(PathPairReq {
            input: comp.display().to_string(),
            output: docx.display().to_string(),
        });
        assert!(docx_res.ok && docx_res.data.unwrap().page_count == 2);

        let ren_res = ipc_preview_batch_rename(BatchRenameReq {
            files: vec![p1.display().to_string(), p2.display().to_string()],
            prefix: "归档_".into(),
            start_index: 1,
            index_digits: 3,
        });
        assert!(ren_res.ok && ren_res.data.unwrap().items.len() == 2);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfToImagesReq {
    pub input: String,
    pub output_dir: String,
    pub dpi: u32,
    pub format: String,
    #[serde(default)]
    pub pdfium_lib_path: Option<String>,
}

pub fn ipc_pdf_to_images(req: PdfToImagesReq) -> IpcResponse<Vec<String>> {
    let fmt = match req.format.to_lowercase().as_str() {
        "jpg" | "jpeg" => core_pdf::RenderImageFormat::Jpeg,
        "webp" => core_pdf::RenderImageFormat::Webp,
        _ => core_pdf::RenderImageFormat::Png,
    };
    let opts = core_pdf::PdfRenderOptions {
        dpi: req.dpi.clamp(72, 600),
        format: fmt,
        pdfium_lib_path: req.pdfium_lib_path.map(PathBuf::from),
        ..Default::default()
    };
    match core_pdf::pdf_to_images(PathBuf::from(req.input), PathBuf::from(req.output_dir), &opts) {
        Ok(paths) => IpcResponse::success(paths.into_iter().map(|p| p.display().to_string()).collect()),
        Err(e) => IpcResponse::fail(e),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfLongImageReq {
    pub input: String,
    pub output: String,
    pub dpi: u32,
    pub page_gap_px: u32,
    #[serde(default)]
    pub pdfium_lib_path: Option<String>,
}

pub fn ipc_pdf_to_long_image(req: PdfLongImageReq) -> IpcResponse<core_pdf::LongImageReport> {
    let opts = core_pdf::LongImageOptions {
        dpi: req.dpi.clamp(72, 600),
        page_gap_px: req.page_gap_px,
        pdfium_lib_path: req.pdfium_lib_path.map(PathBuf::from),
        ..Default::default()
    };
    match core_pdf::pdf_to_long_image(PathBuf::from(req.input), PathBuf::from(req.output), &opts) {
        Ok(rep) => IpcResponse::success(rep),
        Err(e) => IpcResponse::fail(e),
    }
}

pub fn ipc_pdf_to_docx_high_fidelity(req: PathPairReq) -> IpcResponse<core_convert::HighFidelityDocxResult> {
    match core_convert::pdf_to_docx_high_fidelity(&PathBuf::from(req.input), &PathBuf::from(req.output)) {
        Ok(rep) => IpcResponse::success(rep),
        Err(e) => IpcResponse::fail(e),
    }
}
