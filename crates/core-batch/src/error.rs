use std::path::PathBuf;
use thiserror::Error;

/// `core-batch` 统一错误类型
#[derive(Debug, Error)]
pub enum BatchError {
    #[error("输入文件不存在: {0}")]
    InputNotFound(PathBuf),

    #[error("输入列表不能为空")]
    EmptyInput,

    #[error("无效参数: {0}")]
    InvalidParameter(String),

    #[error("正则表达式无效: {0}")]
    InvalidRegex(#[from] regex::Error),

    #[error("批量重命名存在 {0} 处冲突，已阻止执行")]
    RenameConflict(usize),

    #[error("图片处理失败 ({path}): {message}")]
    ImageError { path: PathBuf, message: String },

    #[error("打印队列顺序校验失败: {0}")]
    PrintOrderMismatch(String),

    #[error("打印任务派发失败 ({job_id}): {message}")]
    PrintDispatchFailed { job_id: String, message: String },

    #[error("当前平台不支持直接调用 Windows 打印假脱机服务（请使用 dry_run 模式或在 Windows 上执行）")]
    UnsupportedPlatform,

    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
}
