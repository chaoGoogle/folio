use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::error::{DocxError, Result};
use crate::replace::{replace_in_archive, ReplaceOptions, ReplaceRule, ReplaceScope};
use crate::xml_utils::DocxArchive;

/// Options controlling `batch_fill_template`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchTemplateOptions {
    /// Optional CSV column name whose value is used as the output filename stem.
    /// Falls back to `{filename_prefix}_{row_index}.docx` if unset or empty.
    pub filename_column: Option<String>,
    /// Prefix used when `filename_column` is not provided or empty.
    pub filename_prefix: String,
    /// Placeholder open/close delimiters (defaults to `"{{"` and `"}}"`).
    pub open_delim: String,
    pub close_delim: String,
}

impl Default for BatchTemplateOptions {
    /// 返回 `template` 结构的默认配置实例。
    fn default() -> Self {
        Self {
            filename_column: None,
            filename_prefix: "doc".to_string(),
            open_delim: "{{".to_string(),
            close_delim: "}}".to_string(),
        }
    }
}

/// Summary report returned by `batch_fill_template`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchFillReport {
    pub total_rows: usize,
    pub succeeded: usize,
    pub generated_files: Vec<PathBuf>,
}

/// Batch-generates `.docx` files from a template `.docx` and a CSV data source in parallel
/// using `rayon`. Correctly replaces `{{placeholder}}` tokens even when Word splits them across
/// multiple `<w:t>` XML runs in body paragraphs, tables, or headers/footers.
/// 批量执行 `fill template`（所属模块：`template`）。
pub fn batch_fill_template(
    template_docx: &Path,
    csv_path: &Path,
    output_dir: &Path,
    options: &BatchTemplateOptions,
) -> Result<BatchFillReport> {
    if !csv_path.exists() {
        return Err(DocxError::FileNotFound(csv_path.to_path_buf()));
    }

    let base_archive = DocxArchive::read_from_path(template_docx)?;
    fs::create_dir_all(output_dir)?;

    let mut rdr = csv::Reader::from_path(csv_path)?;
    let headers: Vec<String> = rdr
        .headers()?
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            let cleaned = if idx == 0 {
                s.strip_prefix('\u{FEFF}').unwrap_or(s)
            } else {
                s
            };
            cleaned.trim().to_string()
        })
        .collect();
    if headers.is_empty() {
        return Err(DocxError::InvalidInput(
            "CSV file has no header columns".to_string(),
        ));
    }

    let filename_col_idx = options
        .filename_column
        .as_ref()
        .and_then(|col| headers.iter().position(|h| h == col));

    let mut rows: Vec<(usize, Vec<String>)> = Vec::new();
    for (idx, record) in rdr.records().enumerate() {
        let rec = record?;
        let vals: Vec<String> = rec.iter().map(|s| s.to_string()).collect();
        rows.push((idx + 1, vals));
    }

    if rows.is_empty() {
        return Err(DocxError::InvalidInput(
            "CSV file contains no data rows".to_string(),
        ));
    }

    let total_rows = rows.len();

    // Pre-compute deduplicated output paths sequentially before parallel writes
    let mut used_stems: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let row_plans: Vec<(usize, &Vec<String>, PathBuf)> = rows
        .iter()
        .map(|(row_num, values)| {
            let base_stem = filename_col_idx
                .and_then(|idx| values.get(idx))
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| sanitize_filename(s))
                .unwrap_or_else(|| format!("{}_{:04}", options.filename_prefix, row_num));
            let stem_key = base_stem.to_ascii_lowercase();
            let count = used_stems.entry(stem_key).or_insert(0);
            *count += 1;
            let unique_stem = if *count == 1 {
                base_stem
            } else {
                format!("{base_stem}_{}", *count)
            };
            (*row_num, values, output_dir.join(format!("{unique_stem}.docx")))
        })
        .collect();

    let results: Vec<Result<PathBuf>> = row_plans
        .par_iter()
        .map(|(_row_num, values, out_path)| {
            let mut archive = base_archive.clone();
            let mut rules = Vec::with_capacity(headers.len());

            for (col_idx, header) in headers.iter().enumerate() {
                if header.is_empty() {
                    continue;
                }
                let val = values.get(col_idx).map(|s| s.as_str()).unwrap_or("");
                let token = format!("{}{}{}", options.open_delim, header, options.close_delim);
                rules.push(ReplaceRule::literal(token, val));
            }

            if !rules.is_empty() {
                let replace_opts = ReplaceOptions {
                    rules,
                    scope: ReplaceScope::all(),
                };
                replace_in_archive(&mut archive, &replace_opts)?;
            }

            archive.write_to_path(out_path)?;
            Ok(out_path.clone())
        })
        .collect();

    let mut generated_files = Vec::with_capacity(total_rows);
    for res in results {
        generated_files.push(res?);
    }
    generated_files.sort();

    Ok(BatchFillReport {
        total_rows,
        succeeded: generated_files.len(),
        generated_files,
    })
}

/// 清洗并规范化 `filename`（所属模块：`template`）。
fn sanitize_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    // Windows 文件系统会剥离尾随的点/空格，先 trim 保证报告路径与磁盘文件名一致。
    let trimmed = cleaned.trim_end_matches(|c| c == '.' || c == ' ');
    let base = if trimmed.trim().is_empty() {
        "output".to_string()
    } else {
        trimmed.to_string()
    };
    // CON/PRN/AUX/NUL/COM1-9/LPT1-9 为保留设备名：无论是否带扩展名都命中设备而非磁盘，
    // 追加 "_" 规避（如 "CON" -> "CON_"、"con.docx" -> "con_.docx"）。
    const RESERVED: &[&str] = &[
        "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
        "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
    ];
    let (stem_part, ext_part) = match base.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s.to_ascii_lowercase(), format!(".{e}")),
        _ => (base.to_ascii_lowercase(), String::new()),
    };
    if RESERVED.contains(&stem_part.as_str()) {
        format!("{stem_part}_{ext_part}")
    } else {
        base
    }
}
