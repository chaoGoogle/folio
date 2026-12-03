use std::path::Path;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::ConvertError;
use crate::pdf_text::extract_pdf_pages;

/// PDF 转 Markdown 选项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfToMarkdownOptions {
    /// 是否在每页顶部生成页面分隔标题（例如 `## Page 1`）
    pub include_page_headers: bool,
    /// 是否启发式识别章节标题（如 `Chapter 1`、`第1章`、`1.1 ...`）
    pub detect_headings: bool,
    /// 可选页码范围（1-based 闭区间，如 `Some((1, 5))`）
    pub page_range: Option<(u32, u32)>,
}

impl Default for PdfToMarkdownOptions {
    /// 返回 `pdf_to_md` 结构的默认配置实例。
    fn default() -> Self {
        Self {
            include_page_headers: true,
            detect_headings: true,
            page_range: None,
        }
    }
}

/// PDF 转 Markdown 结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfToMarkdownResult {
    pub markdown: String,
    pub total_pages: usize,
    pub extracted_pages: usize,
    pub char_count: usize,
}

/// 提取 PDF 文本并整理为结构化 Markdown 章节格式
pub fn pdf_to_markdown(
    input: &Path,
    options: &PdfToMarkdownOptions,
) -> Result<PdfToMarkdownResult, ConvertError> {
    let pages = extract_pdf_pages(input)?;
    let total_pages = pages.len();

    let chapter_re = Regex::new(r"^(第[一二三四五六七八九十百千0-9]+[章节部分]|Chapter\s+\d+|CHAPTER\s+\d+)")
        .expect("valid regex");
    let section_re = Regex::new(r"^(\d+\.\d+(\.\d+)?)\s+\S+").expect("valid regex");

    let mut sections = Vec::new();
    let mut extracted_pages = 0usize;

    for page in pages {
        if let Some((start, end)) = options.page_range {
            if page.page_number < start || page.page_number > end {
                continue;
            }
        }
        extracted_pages += 1;

        let mut page_buf = String::new();
        if options.include_page_headers {
            page_buf.push_str(&format!("## Page {}\n\n", page.page_number));
        }

        let mut paragraph_lines: Vec<String> = Vec::new();
        let flush_paragraph = |buf: &mut String, lines: &mut Vec<String>| {
            if !lines.is_empty() {
                let mut merged = String::new();
                for seg in lines.iter() {
                    if merged.is_empty() {
                        merged.push_str(seg);
                    } else {
                        let prev_ch = merged.chars().last();
                        let prev_needs_space = prev_ch
                            .map(|c| c.is_ascii_alphanumeric() || matches!(c, ',' | '.' | ';' | ':' | ')' | '?' | '!'))
                            .unwrap_or(false);
                        let next_ascii = seg.chars().next().map(|c| c.is_ascii_alphanumeric()).unwrap_or(false);
                        if prev_needs_space && next_ascii {
                            merged.push(' ');
                        }
                        merged.push_str(seg);
                    }
                }
                buf.push_str(&merged);
                buf.push_str("\n\n");
                lines.clear();
            }
        };

        for raw_line in page.text.lines() {
            let line = raw_line.trim();
            if line.is_empty() {
                flush_paragraph(&mut page_buf, &mut paragraph_lines);
                continue;
            }

            if options.detect_headings && chapter_re.is_match(line) {
                flush_paragraph(&mut page_buf, &mut paragraph_lines);
                page_buf.push_str(&format!("# {line}\n\n"));
            } else if options.detect_headings && section_re.is_match(line) {
                flush_paragraph(&mut page_buf, &mut paragraph_lines);
                page_buf.push_str(&format!("### {line}\n\n"));
            } else if line.starts_with("- ") || line.starts_with("* ") || line.starts_with("• ") {
                flush_paragraph(&mut page_buf, &mut paragraph_lines);
                let normalized = line.trim_start_matches("• ").trim_start_matches("- ").trim_start_matches("* ");
                page_buf.push_str(&format!("- {normalized}\n"));
            } else {
                if page_buf.ends_with('\n') && !page_buf.ends_with("\n\n") {
                    page_buf.push('\n');
                }
                paragraph_lines.push(line.to_string());
            }
        }
        flush_paragraph(&mut page_buf, &mut paragraph_lines);

        sections.push(page_buf.trim_end().to_string());
    }

    let markdown = if sections.is_empty() {
        String::new()
    } else {
        format!("{}\n", sections.join("\n\n---\n\n"))
    };
    let char_count = markdown.chars().count();

    Ok(PdfToMarkdownResult {
        markdown,
        total_pages,
        extracted_pages,
        char_count,
    })
}

/// 提取 PDF 文本并写入目标 `.md` 文件
pub fn pdf_to_markdown_file(
    input: &Path,
    output: &Path,
    options: &PdfToMarkdownOptions,
) -> Result<PdfToMarkdownResult, ConvertError> {
    let result = pdf_to_markdown(input, options)?;
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(output, &result.markdown)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_text::create_sample_pdf;

    #[test]
    fn test_pdf_to_markdown_formats_chapters_and_pages() {
        let dir = tempfile::tempdir().unwrap();
        let pdf_path = dir.path().join("manual.pdf");
        create_sample_pdf(
            &pdf_path,
            &[
                vec![
                    "Chapter 1 Overview",
                    "1.1 Architecture",
                    "Folio runs fully offline.",
                    "- Fast Rust backend",
                ],
                vec!["Chapter 2 Usage", "Run cargo test to verify all crates."],
            ],
        );

        let res = pdf_to_markdown(&pdf_path, &PdfToMarkdownOptions::default()).unwrap();
        assert_eq!(res.total_pages, 2);
        assert_eq!(res.extracted_pages, 2);
        assert!(res.markdown.contains("## Page 1"));
        assert!(res.markdown.contains("# Chapter 1 Overview"));
        assert!(res.markdown.contains("### 1.1 Architecture"));
        assert!(res.markdown.contains("- Fast Rust backend"));
        assert!(res.markdown.contains("## Page 2"));
        assert!(res.markdown.contains("# Chapter 2 Usage"));
    }

    #[test]
    fn test_pdf_to_markdown_respects_page_range() {
        let dir = tempfile::tempdir().unwrap();
        let pdf_path = dir.path().join("two_pages.pdf");
        create_sample_pdf(&pdf_path, &[vec!["First Page"], vec!["Second Page"]]);

        let opts = PdfToMarkdownOptions {
            page_range: Some((2, 2)),
            ..Default::default()
        };
        let res = pdf_to_markdown(&pdf_path, &opts).unwrap();
        assert_eq!(res.total_pages, 2);
        assert_eq!(res.extracted_pages, 1);
        assert!(!res.markdown.contains("First Page"));
        assert!(res.markdown.contains("Second Page"));
    }
}
