fn main() {
    println!(
        "local-doc-toolkit ready (pdf: {}, docx: {}, convert: {})",
        core_pdf::status(),
        core_docx::status(),
        core_convert::status()
    );
}
