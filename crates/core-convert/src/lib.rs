pub mod engine;
pub mod error;
pub mod ofd_to_pdf;
pub mod pdf_text;
pub mod pdf_to_docx;
pub mod pdf_to_md;
pub mod quality;

pub use pdf_text::{is_likely_scanned_pages, is_likely_scanned_pdf, ExtractedPdfPage};
pub use engine::{
    build_windows_com_powershell_script, detect_available_engines, word_to_pdf, ConvertEngine,
    EngineInfo, WordToPdfOptions, WordToPdfResult,
};
pub use error::ConvertError;
pub use ofd_to_pdf::{ofd_to_pdf, OfdToPdfOptions, OfdToPdfResult};
pub use pdf_to_docx::{pdf_to_docx, PdfToDocxOptions, PdfToDocxResult};
pub use pdf_to_md::{
    pdf_to_markdown, pdf_to_markdown_file, PdfToMarkdownOptions, PdfToMarkdownResult,
};
pub use quality::{inspect_docx_quality, DocxQualityReport};

pub mod high_fidelity;
pub use high_fidelity::{
    docx_to_markdown, is_valid_docx_archive, pdf_to_docx_high_fidelity,
    pdf_to_docx_high_fidelity_with_cli, pdf_to_docx_with_engine, x2t_ofd_to_pdf,
    x2t_pdf_to_images, x2t_pdf_to_markdown, HighFidelityDocxResult, PdfToDocxEngine,
};
