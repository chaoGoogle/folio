use thiserror::Error;

/// Unified error type for all `core-pdf` operations.
#[derive(Debug, Error)]
pub enum PdfError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("PDF engine error: {0}")]
    Lopdf(#[from] lopdf::Error),

    #[error("Image decoding/processing error: {0}")]
    Image(#[from] image::ImageError),

    #[error("Empty input: {0}")]
    EmptyInput(&'static str),

    #[error("Invalid page number {page}: document has {max_pages} page(s)")]
    InvalidPageNumber { page: u32, max_pages: u32 },

    #[error("Invalid page range: {0}")]
    InvalidPageRange(String),

    #[error("Invalid rotation angle {0}: expected 90, 180, or 270")]
    InvalidRotation(i32),

    #[error("Invalid parameter: {0}")]
    InvalidParameter(String),

    #[error("Malformed PDF structure: {0}")]
    Structure(String),
}

/// Convenience result alias for `core-pdf`.
pub type Result<T> = std::result::Result<T, PdfError>;
