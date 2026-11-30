use std::path::Path;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::{DocxError, Result};
use crate::xml_utils::{rewrite_paragraphs_in_xml, DocxArchive};

/// Target scope for find-and-replace inside a `.docx` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplaceScope {
    /// Body paragraphs outside of tables.
    pub body: bool,
    /// Paragraphs inside `<w:tbl>` tables.
    pub tables: bool,
    /// Paragraphs inside `word/header*.xml` and `word/footer*.xml`.
    pub headers_footers: bool,
}

impl ReplaceScope {
    /// 执行 `all` 内部处理逻辑（所属模块：`replace`）。
    pub fn all() -> Self {
        Self {
            body: true,
            tables: true,
            headers_footers: true,
        }
    }

    /// 执行 `body only` 内部处理逻辑（所属模块：`replace`）。
    pub fn body_only() -> Self {
        Self {
            body: true,
            tables: false,
            headers_footers: false,
        }
    }

    /// 执行 `tables only` 内部处理逻辑（所属模块：`replace`）。
    pub fn tables_only() -> Self {
        Self {
            body: false,
            tables: true,
            headers_footers: false,
        }
    }

    /// 执行 `headers footers only` 内部处理逻辑（所属模块：`replace`）。
    pub fn headers_footers_only() -> Self {
        Self {
            body: false,
            tables: false,
            headers_footers: true,
        }
    }
}

impl Default for ReplaceScope {
    /// 返回 `replace` 结构的默认配置实例。
    fn default() -> Self {
        Self::all()
    }
}

/// A single find-and-replace rule.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplaceRule {
    pub pattern: String,
    pub replacement: String,
    pub use_regex: bool,
    pub case_sensitive: bool,
}

impl ReplaceRule {
    /// 执行 `literal` 内部处理逻辑（所属模块：`replace`）。
    pub fn literal(pattern: impl Into<String>, replacement: impl Into<String>) -> Self {
        Self {
            pattern: pattern.into(),
            replacement: replacement.into(),
            use_regex: false,
            case_sensitive: true,
        }
    }

    /// 执行 `regex` 内部处理逻辑（所属模块：`replace`）。
    pub fn regex(pattern: impl Into<String>, replacement: impl Into<String>) -> Self {
        Self {
            pattern: pattern.into(),
            replacement: replacement.into(),
            use_regex: true,
            case_sensitive: true,
        }
    }
}

/// Options controlling `replace_in_docx`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplaceOptions {
    pub rules: Vec<ReplaceRule>,
    pub scope: ReplaceScope,
}

/// Summary report returned by `replace_in_docx`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplaceReport {
    pub total_replacements: usize,
    pub modified_parts: Vec<String>,
}

struct CompiledRule {
    regex: Regex,
    replacement: String,
    expand_captures: bool,
}

/// 执行 `compile rules` 内部处理逻辑（所属模块：`replace`）。
fn compile_rules(rules: &[ReplaceRule]) -> Result<Vec<CompiledRule>> {
    if rules.is_empty() {
        return Err(DocxError::InvalidInput(
            "replace rules cannot be empty".to_string(),
        ));
    }
    let mut compiled = Vec::with_capacity(rules.len());
    for rule in rules {
        if rule.pattern.is_empty() {
            return Err(DocxError::InvalidInput(
                "replace pattern cannot be empty".to_string(),
            ));
        }
        let raw_pat = if rule.use_regex {
            rule.pattern.clone()
        } else {
            regex::escape(&rule.pattern)
        };
        let final_pat = if rule.case_sensitive {
            raw_pat
        } else {
            format!("(?i){raw_pat}")
        };
        let regex = Regex::new(&final_pat)?;
        compiled.push(CompiledRule {
            regex,
            replacement: rule.replacement.clone(),
            expand_captures: rule.use_regex,
        });
    }
    Ok(compiled)
}

/// Performs lossless batch find-and-replace on a `.docx` file, supporting literal and regex rules,
/// selectable scopes (body / tables / headers & footers), and text split across multiple `<w:t>` runs.
/// 替换 `in docx`（所属模块：`replace`）。
pub fn replace_in_docx(
    input: &Path,
    output: &Path,
    options: &ReplaceOptions,
) -> Result<ReplaceReport> {
    let mut archive = DocxArchive::read_from_path(input)?;
    let report = replace_in_archive(&mut archive, options)?;
    archive.write_to_path(output)?;
    Ok(report)
}

/// In-memory archive variant used by `replace_in_docx` and `batch_fill_template`.
/// 替换 `in archive`（所属模块：`replace`）。
pub(crate) fn replace_in_archive(
    archive: &mut DocxArchive,
    options: &ReplaceOptions,
) -> Result<ReplaceReport> {
    let compiled = compile_rules(&options.rules)?;
    let entry_names = archive.entry_names();

    let mut total_replacements = 0;
    let mut modified_parts = Vec::new();

    for name in entry_names {
        let is_document = name == "word/document.xml";
        let is_header_or_footer = (name.starts_with("word/header") || name.starts_with("word/footer"))
            && name.ends_with(".xml");

        let (proc_body, proc_tables) = if is_document {
            if !options.scope.body && !options.scope.tables {
                continue;
            }
            (options.scope.body, options.scope.tables)
        } else if is_header_or_footer {
            if !options.scope.headers_footers {
                continue;
            }
            (true, true)
        } else {
            continue;
        };

        let mut current_xml = match archive.get(&name) {
            Some(bytes) => bytes.to_vec(),
            None => continue,
        };

        let mut part_replacements = 0;
        for rule in &compiled {
            let (updated_xml, count) =
                rewrite_paragraphs_in_xml(&current_xml, proc_body, proc_tables, |para_text| {
                    let mut spans = Vec::new();
                    if rule.expand_captures {
                        for caps in rule.regex.captures_iter(para_text) {
                            if let Some(m) = caps.get(0) {
                                let mut expanded = String::new();
                                caps.expand(&rule.replacement, &mut expanded);
                                spans.push((m.start(), m.end(), expanded));
                            }
                        }
                    } else {
                        for m in rule.regex.find_iter(para_text) {
                            spans.push((m.start(), m.end(), rule.replacement.clone()));
                        }
                    }
                    spans
                })?;
            if count > 0 {
                current_xml = updated_xml;
                part_replacements += count;
            }
        }

        if part_replacements > 0 {
            archive.set(name.clone(), current_xml);
            modified_parts.push(name);
            total_replacements += part_replacements;
        }
    }

    Ok(ReplaceReport {
        total_replacements,
        modified_parts,
    })
}
