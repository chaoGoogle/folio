use std::path::PathBuf;

#[tauri::command]
fn detect_engines() -> Vec<core_convert::EngineInfo> {
    core_convert::detect_available_engines()
}

#[tauri::command]
fn cmd_merge_pdfs(inputs: Vec<String>, output: String) -> Result<usize, String> {
    let paths: Vec<PathBuf> = inputs.into_iter().map(PathBuf::from).collect();
    core_pdf::merge_pdfs(&paths, PathBuf::from(output)).map_err(|e| e.to_string())
}

#[tauri::command]
fn cmd_compress_pdf(input: String, output: String) -> Result<String, String> {
    let stats = core_pdf::compress_pdf(PathBuf::from(input), PathBuf::from(output))
        .map_err(|e| e.to_string())?;
    Ok(format!("{} -> {} bytes", stats.original_bytes, stats.compressed_bytes))
}

#[tauri::command]
fn cmd_replace_docx(
    input: String,
    output: String,
    find: String,
    replace: String,
) -> Result<usize, String> {
    let opts = core_docx::ReplaceOptions {
        rules: vec![core_docx::ReplaceRule::literal(find, replace)],
        scope: core_docx::ReplaceScope::default(),
    };
    let report = core_docx::replace_in_docx(PathBuf::from(input), PathBuf::from(output), &opts)
        .map_err(|e| e.to_string())?;
    Ok(report.total_replacements)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            detect_engines,
            cmd_merge_pdfs,
            cmd_compress_pdf,
            cmd_replace_docx
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
