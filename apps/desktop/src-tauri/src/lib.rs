use core_ipc::*;

#[tauri::command]
fn detect_engines() -> IpcResponse<Vec<core_convert::EngineInfo>> {
    ipc_detect_engines()
}

#[tauri::command]
fn cmd_merge_pdfs(req: PdfMergeReq) -> IpcResponse<usize> {
    ipc_merge_pdfs(req)
}

#[tauri::command]
fn cmd_split_pdf_ranges(req: PdfSplitRangesReq) -> IpcResponse<Vec<String>> {
    ipc_split_pdf_ranges(req)
}

#[tauri::command]
fn cmd_edit_pdf_pages(req: PdfEditReq) -> IpcResponse<usize> {
    ipc_edit_pdf_pages(req)
}

#[tauri::command]
fn cmd_add_watermark(req: PdfWatermarkReq) -> IpcResponse<usize> {
    ipc_add_watermark(req)
}

#[tauri::command]
fn cmd_remove_watermark(req: PathPairReq) -> IpcResponse<usize> {
    ipc_remove_watermark(req)
}

#[tauri::command]
fn cmd_compress_pdf(req: PathPairReq) -> IpcResponse<CompressPdfData> {
    ipc_compress_pdf(req)
}

#[tauri::command]
fn cmd_replace_docx(req: DocxReplaceReq) -> IpcResponse<core_docx::ReplaceReport> {
    ipc_replace_docx(req)
}

#[tauri::command]
fn cmd_clean_docx(req: PathPairReq) -> IpcResponse<core_docx::CleanMetadataReport> {
    ipc_clean_docx(req)
}

#[tauri::command]
fn cmd_slim_docx(req: PathPairReq) -> IpcResponse<core_docx::SlimReport> {
    ipc_slim_docx(req)
}

#[tauri::command]
fn cmd_diff_docx(req: DocxDiffReq) -> IpcResponse<core_docx::DocxDiffReport> {
    ipc_diff_docx(req)
}

#[tauri::command]
fn cmd_repair_docx(req: PathPairReq) -> IpcResponse<core_docx::RepairReport> {
    ipc_repair_docx(req)
}

#[tauri::command]
fn cmd_pdf_to_markdown(req: PathPairReq) -> IpcResponse<core_convert::PdfToMarkdownResult> {
    ipc_pdf_to_markdown(req)
}

#[tauri::command]
fn cmd_pdf_to_docx(req: PathPairReq) -> IpcResponse<core_convert::PdfToDocxResult> {
    ipc_pdf_to_docx(req)
}

#[tauri::command]
fn cmd_ofd_to_pdf(req: PathPairReq) -> IpcResponse<core_convert::OfdToPdfResult> {
    ipc_ofd_to_pdf(req)
}

#[tauri::command]
fn cmd_preview_batch_rename(req: BatchRenameReq) -> IpcResponse<core_batch::BatchRenamePreview> {
    ipc_preview_batch_rename(req)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            detect_engines,
            cmd_merge_pdfs,
            cmd_split_pdf_ranges,
            cmd_edit_pdf_pages,
            cmd_add_watermark,
            cmd_remove_watermark,
            cmd_compress_pdf,
            cmd_replace_docx,
            cmd_clean_docx,
            cmd_slim_docx,
            cmd_diff_docx,
            cmd_repair_docx,
            cmd_pdf_to_markdown,
            cmd_pdf_to_docx,
            cmd_ofd_to_pdf,
            cmd_preview_batch_rename
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
