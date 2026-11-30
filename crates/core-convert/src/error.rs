use std::path::PathBuf;
use thiserror::Error;

/// `core-convert` 统一错误类型
#[derive(Debug, Error)]
pub enum ConvertError {
    #[error("输入文件不存在: {0}")]
    InputNotFound(PathBuf),

    #[error("不支持的输入文件格式: {0}")]
    UnsupportedFormat(String),

    #[error("未检测到可用的转换引擎（需要 Microsoft Word / WPS Office / LibreOffice）")]
    NoAvailableEngine,

    #[error("外部转换命令执行失败 ({engine}): {message}")]
    EngineExecutionFailed { engine: String, message: String },

    #[error("PDF 解析或生成失败: {0}")]
    PdfError(String),

    #[error("OFD 解析失败: {0}")]
    OfdError(String),

    #[error("DOCX 打包或生成失败: {0}")]
    DocxError(String),

    #[error("ZIP 归档读写失败: {0}")]
    ZipError(#[from] zip::result::ZipError),

    #[error("XML 解析失败: {0}")]
    XmlError(#[from] quick_xml::Error),

    #[error("XML 编码解析错误: {0}")]
    XmlEncoding(#[from] quick_xml::encoding::EncodingError),

    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
}
