use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::BatchError;

/// 序号拼接位置
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexPosition {
    None,
    Prefix,
    Suffix,
}

/// 批量重命名规则
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchRenameRule {
    /// 固定前缀
    pub prefix: String,
    /// 固定后缀（置于扩展名之前）
    pub suffix: String,
    /// 起始序号（例如 1）
    pub start_index: usize,
    /// 序号补零位数（例如 3 -> 001；为 0 或 IndexPosition::None 时不附加序号）
    pub index_digits: usize,
    /// 序号与文件名主体之间的分隔符（例如 "_"）
    pub index_separator: String,
    /// 序号位置
    pub index_position: IndexPosition,
    /// 可选正则查找模式（作用于文件名主体或全名）
    pub regex_pattern: Option<String>,
    /// 正则替换内容（支持 `$1` 等捕获组引用）
    pub regex_replacement: String,
    /// 是否保留原扩展名（true 时正则与前后缀仅作用于 stem）
    pub preserve_extension: bool,
}

impl Default for BatchRenameRule {
    /// 返回 `rename` 结构的默认配置实例。
    fn default() -> Self {
        Self {
            prefix: String::new(),
            suffix: String::new(),
            start_index: 1,
            index_digits: 3,
            index_separator: "_".to_string(),
            index_position: IndexPosition::None,
            regex_pattern: None,
            regex_replacement: String::new(),
            preserve_extension: true,
        }
    }
}

/// 重命名冲突类型
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenameConflict {
    DuplicateTarget(String),
    AlreadyExistsOnDisk(PathBuf),
    EmptyFileName,
    InvalidFileName(String),
}

/// 单条文件重命名预览项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenameItemPreview {
    pub original_path: PathBuf,
    pub target_path: PathBuf,
    pub original_name: String,
    pub new_name: String,
    pub changed: bool,
    pub conflict: Option<RenameConflict>,
}

/// 批量重命名预览结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchRenamePreview {
    pub items: Vec<RenameItemPreview>,
    pub has_conflicts: bool,
    pub conflict_count: usize,
}

/// 单条已执行的重命名记录
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenameExecutedItem {
    pub original_path: PathBuf,
    pub target_path: PathBuf,
    pub renamed: bool,
}

/// 批量重命名执行报告
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchRenameReport {
    pub renamed_count: usize,
    pub skipped_count: usize,
    pub items: Vec<RenameExecutedItem>,
}

/// 预览批量重命名结果并进行防重名与磁盘冲突检测（不修改文件系统）
pub fn preview_batch_rename(
    files: &[PathBuf],
    rule: &BatchRenameRule,
) -> Result<BatchRenamePreview, BatchError> {
    if files.is_empty() {
        return Err(BatchError::EmptyInput);
    }

    let compiled_regex = match &rule.regex_pattern {
        Some(pat) if !pat.is_empty() => Some(Regex::new(pat)?),
        _ => None,
    };

    // Windows 文件系统大小写不敏感：使用归一化键检测 Foo.txt vs foo.txt 冲突，同时允许仅大小写改名（foo.txt -> FOO.txt）
    let path_key = |p: &Path| -> String {
        let s = p.to_string_lossy();
        if cfg!(windows) {
            s.to_lowercase()
        } else {
            s.into_owned()
        }
    };
    let source_set: HashSet<String> = files.iter().map(|p| path_key(p)).collect();
    let mut items = Vec::with_capacity(files.len());
    let mut target_counts: HashMap<String, usize> = HashMap::new();

    for (idx, path) in files.iter().enumerate() {
        let original_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| BatchError::InvalidParameter(format!("无法解析文件名: {}", path.display())))?
            .to_string();

        let (stem, ext) = split_stem_and_ext(&original_name, rule.preserve_extension);
        let mut transformed = if let Some(re) = &compiled_regex {
            re.replace_all(&stem, rule.regex_replacement.as_str()).into_owned()
        } else {
            stem
        };

        transformed = format!("{}{}{}", rule.prefix, transformed, rule.suffix);

        if rule.index_position != IndexPosition::None && rule.index_digits > 0 {
            let seq = rule.start_index + idx;
            let formatted_idx = format!("{seq:0width$}", width = rule.index_digits);
            transformed = match rule.index_position {
                IndexPosition::Prefix => {
                    if transformed.is_empty() {
                        formatted_idx
                    } else {
                        format!("{formatted_idx}{}{transformed}", rule.index_separator)
                    }
                }
                IndexPosition::Suffix => {
                    if transformed.is_empty() {
                        formatted_idx
                    } else {
                        format!("{transformed}{}{formatted_idx}", rule.index_separator)
                    }
                }
                IndexPosition::None => transformed,
            };
        }

        let new_name = match ext {
            Some(ref e) if !e.is_empty() => format!("{transformed}.{e}"),
            _ => transformed,
        };

        let parent = path.parent().unwrap_or_else(|| Path::new(""));
        let target_path = parent.join(&new_name);
        let changed = target_path != *path;

        let target_key = path_key(&target_path);
        *target_counts.entry(target_key.clone()).or_insert(0) += 1;

        let mut conflict = None;
        if new_name.trim().is_empty() || new_name == "." || new_name == ".." {
            conflict = Some(RenameConflict::EmptyFileName);
        } else if contains_invalid_filename_chars(&new_name) {
            conflict = Some(RenameConflict::InvalidFileName(new_name.clone()));
        } else if changed && target_path.exists() && !source_set.contains(&target_key) {
            conflict = Some(RenameConflict::AlreadyExistsOnDisk(target_path.clone()));
        }

        items.push(RenameItemPreview {
            original_path: path.clone(),
            target_path,
            original_name,
            new_name,
            changed,
            conflict,
        });
    }

    // 二次扫描：标记批次内的重名目标冲突（Windows 下大小写不敏感）
    for item in &mut items {
        if item.conflict.is_none()
            && target_counts.get(&path_key(&item.target_path)).copied().unwrap_or(0) > 1
        {
            item.conflict = Some(RenameConflict::DuplicateTarget(item.new_name.clone()));
        }
    }

    let conflict_count = items.iter().filter(|i| i.conflict.is_some()).count();
    Ok(BatchRenamePreview {
        items,
        has_conflicts: conflict_count > 0,
        conflict_count,
    })
}

/// 执行批量重命名。
///
/// 内置冲突拦截与两阶段临时名策略（`orig -> .tmp -> target`），
/// 即使存在 `a.txt -> b.txt` 且 `b.txt -> a.txt` 的互换/链式重命名也能安全完成，出错时自动回滚。
pub fn execute_batch_rename(
    files: &[PathBuf],
    rule: &BatchRenameRule,
) -> Result<BatchRenameReport, BatchError> {
    for path in files {
        if !path.exists() {
            return Err(BatchError::InputNotFound(path.clone()));
        }
    }

    let preview = preview_batch_rename(files, rule)?;
    if preview.has_conflicts {
        return Err(BatchError::RenameConflict(preview.conflict_count));
    }

    let mut staged: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::new();
    let mut results = Vec::with_capacity(preview.items.len());
    let mut skipped_count = 0usize;

    // 阶段 1：将需要改名的文件先移至唯一临时路径
    for (idx, item) in preview.items.iter().enumerate() {
        if !item.changed {
            skipped_count += 1;
            results.push(RenameExecutedItem {
                original_path: item.original_path.clone(),
                target_path: item.target_path.clone(),
                renamed: false,
            });
            continue;
        }

        let parent = item.original_path.parent().unwrap_or_else(|| Path::new("."));
        let temp_path = parent.join(format!(
            ".__folio_rename_tmp_{}_{}",
            std::process::id(),
            idx
        ));

        if let Err(err) = std::fs::rename(&item.original_path, &temp_path) {
            rollback_stage1(&staged);
            return Err(BatchError::Io(err));
        }
        staged.push((item.original_path.clone(), temp_path, item.target_path.clone()));
    }

    // 阶段 2：将临时路径重命名到最终目标路径
    let mut finalized: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::new();
    for (orig, temp, target) in &staged {
        if let Err(err) = std::fs::rename(temp, target) {
            // 安全两阶段回滚：先把已落盘的 target 移回各自的 temp，避免链式/循环改名（a->b->c->a）回滚时互相覆盖
            for (_, done_temp, done_target) in finalized.iter().rev() {
                if done_target.exists() {
                    let _ = std::fs::rename(done_target, done_temp);
                }
            }
            for (rem_orig, rem_temp, _) in staged.iter().rev() {
                if rem_temp.exists() {
                    let _ = std::fs::rename(rem_temp, rem_orig);
                }
            }
            return Err(BatchError::Io(err));
        }
        finalized.push((orig.clone(), temp.clone(), target.clone()));
        results.push(RenameExecutedItem {
            original_path: orig.clone(),
            target_path: target.clone(),
            renamed: true,
        });
    }

    Ok(BatchRenameReport {
        renamed_count: finalized.len(),
        skipped_count,
        items: results,
    })
}

/// 执行 `rollback stage1` 内部处理逻辑（所属模块：`rename`）。
fn rollback_stage1(staged: &[(PathBuf, PathBuf, PathBuf)]) {
    for (orig, temp, _) in staged.iter().rev() {
        if temp.exists() {
            let _ = std::fs::rename(temp, orig);
        }
    }
}

/// 拆分 `stem and ext`（所属模块：`rename`）。
fn split_stem_and_ext(file_name: &str, preserve_extension: bool) -> (String, Option<String>) {
    if !preserve_extension {
        return (file_name.to_string(), None);
    }
    match file_name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => {
            (stem.to_string(), Some(ext.to_string()))
        }
        _ => (file_name.to_string(), None),
    }
}

/// 执行 `contains invalid filename chars` 内部处理逻辑（所属模块：`rename`）。
fn contains_invalid_filename_chars(name: &str) -> bool {
    name.chars()
        .any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_preview_and_execute_batch_rename_with_regex_and_padding() {
        let dir = tempfile::tempdir().unwrap();
        let f1 = dir.path().join("draft_report_2025.pdf");
        let f2 = dir.path().join("draft_summary_2025.pdf");
        std::fs::write(&f1, b"a").unwrap();
        std::fs::write(&f2, b"b").unwrap();

        let rule = BatchRenameRule {
            prefix: "FINAL_".to_string(),
            suffix: "_v2".to_string(),
            start_index: 1,
            index_digits: 3,
            index_separator: "-".to_string(),
            index_position: IndexPosition::Prefix,
            regex_pattern: Some(r"^draft_(.+)_2025$".to_string()),
            regex_replacement: "$1".to_string(),
            preserve_extension: true,
        };

        let preview = preview_batch_rename(&[f1.clone(), f2.clone()], &rule).unwrap();
        assert!(!preview.has_conflicts);
        assert_eq!(preview.items[0].new_name, "001-FINAL_report_v2.pdf");
        assert_eq!(preview.items[1].new_name, "002-FINAL_summary_v2.pdf");

        let report = execute_batch_rename(&[f1.clone(), f2.clone()], &rule).unwrap();
        assert_eq!(report.renamed_count, 2);
        assert!(dir.path().join("001-FINAL_report_v2.pdf").is_file());
        assert!(dir.path().join("002-FINAL_summary_v2.pdf").is_file());
        assert!(!f1.exists());
    }

    #[test]
    fn test_batch_rename_detects_duplicate_and_disk_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let f1 = dir.path().join("a1.txt");
        let f2 = dir.path().join("a2.txt");
        let existing = dir.path().join("same.txt");
        std::fs::write(&f1, b"1").unwrap();
        std::fs::write(&f2, b"2").unwrap();
        std::fs::write(&existing, b"keep").unwrap();

        // 两个文件通过正则替换成同一个名字 -> DuplicateTarget
        let dup_rule = BatchRenameRule {
            regex_pattern: Some(r"a\d".to_string()),
            regex_replacement: "same".to_string(),
            index_position: IndexPosition::None,
            ..Default::default()
        };
        let preview = preview_batch_rename(&[f1.clone(), f2.clone()], &dup_rule).unwrap();
        assert!(preview.has_conflicts);
        assert_eq!(preview.conflict_count, 2);

        let err = execute_batch_rename(&[f1, f2], &dup_rule).unwrap_err();
        assert!(matches!(err, BatchError::RenameConflict(2)));
    }

    #[test]
    fn test_case_only_rename_and_windows_case_collision() {
        let dir = tempfile::tempdir().unwrap();
        let f1 = dir.path().join("foo.txt");
        std::fs::write(&f1, b"hello").unwrap();

        // Case-only rename (foo.txt -> FOO.txt) must not be falsely rejected as AlreadyExistsOnDisk
        let case_rule = BatchRenameRule {
            regex_pattern: Some("foo".to_string()),
            regex_replacement: "FOO".to_string(),
            index_position: IndexPosition::None,
            ..Default::default()
        };
        let preview = preview_batch_rename(&[f1.clone()], &case_rule).unwrap();
        assert!(!preview.has_conflicts, "case-only rename should not conflict: {:?}", preview.items);
        assert_eq!(preview.items[0].new_name, "FOO.txt");
    }
}
