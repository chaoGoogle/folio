use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{DocxError, Result};
use crate::xml_utils::{extract_structured_lines_from_xml, DocxArchive};

/// Single diff operation between two `.docx` documents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffOp {
    Equal(String),
    Delete(String),
    Insert(String),
}

/// Structured diff report produced by `diff_docx`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocxDiffReport {
    pub items: Vec<DiffOp>,
    pub added: usize,
    pub removed: usize,
    pub unchanged: usize,
}

impl DocxDiffReport {
    /// Formats the diff into a readable unified-style string (` `, `-`, `+` prefixes).
    /// 执行 `to unified string` 内部处理逻辑（所属模块：`diff`）。
    pub fn to_unified_string(&self) -> String {
        let mut out = String::new();
        for item in &self.items {
            match item {
                DiffOp::Equal(line) => {
                    out.push_str("  ");
                    out.push_str(line);
                    out.push('\n');
                }
                DiffOp::Delete(line) => {
                    out.push_str("- ");
                    out.push_str(line);
                    out.push('\n');
                }
                DiffOp::Insert(line) => {
                    out.push_str("+ ");
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
        out
    }

    /// 判断是否 `identical`（所属模块：`diff`）。
    pub fn is_identical(&self) -> bool {
        self.added == 0 && self.removed == 0
    }
}

/// Compares the extracted structured text (paragraphs and table rows) of two `.docx` files
/// using a pure-Rust Longest Common Subsequence (LCS) algorithm.
/// 比对差异 `docx`（所属模块：`diff`）。
pub fn diff_docx(doc_a: &Path, doc_b: &Path) -> Result<DocxDiffReport> {
    let archive_a = DocxArchive::read_from_path(doc_a)?;
    let archive_b = DocxArchive::read_from_path(doc_b)?;

    let xml_a = archive_a
        .get("word/document.xml")
        .ok_or_else(|| DocxError::InvalidDocx("doc_a missing word/document.xml".to_string()))?;
    let xml_b = archive_b
        .get("word/document.xml")
        .ok_or_else(|| DocxError::InvalidDocx("doc_b missing word/document.xml".to_string()))?;

    let lines_a = extract_structured_lines_from_xml(xml_a)?;
    let lines_b = extract_structured_lines_from_xml(xml_b)?;

    Ok(compute_lcs_diff(&lines_a, &lines_b))
}

/// 计算 `lcs diff`（所属模块：`diff`）。
fn compute_lcs_diff(a: &[String], b: &[String]) -> DocxDiffReport {
    let n = a.len();
    let m = b.len();
    let mut dp = vec![vec![0usize; m + 1]; n + 1];

    for i in (0..n).rev() {
        for j in (0..m).rev() {
            if a[i] == b[j] {
                dp[i][j] = dp[i + 1][j + 1] + 1;
            } else {
                dp[i][j] = dp[i + 1][j].max(dp[i][j + 1]);
            }
        }
    }

    let mut items = Vec::with_capacity(n + m);
    let mut added = 0;
    let mut removed = 0;
    let mut unchanged = 0;

    let mut i = 0;
    let mut j = 0;
    while i < n && j < m {
        if a[i] == b[j] {
            items.push(DiffOp::Equal(a[i].clone()));
            unchanged += 1;
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            items.push(DiffOp::Delete(a[i].clone()));
            removed += 1;
            i += 1;
        } else {
            items.push(DiffOp::Insert(b[j].clone()));
            added += 1;
            j += 1;
        }
    }

    while i < n {
        items.push(DiffOp::Delete(a[i].clone()));
        removed += 1;
        i += 1;
    }

    while j < m {
        items.push(DiffOp::Insert(b[j].clone()));
        added += 1;
        j += 1;
    }

    DocxDiffReport {
        items,
        added,
        removed,
        unchanged,
    }
}
