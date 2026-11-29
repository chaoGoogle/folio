use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use quick_xml::escape::escape;
use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::error::ConvertError;
use crate::pdf_text::extract_pdf_pages;

/// PDF 转 DOCX 选项
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfToDocxOptions {
    /// 可选文档标题（写入首段 Heading1）
    pub title: Option<String>,
    /// 是否在不同 PDF 页面之间插入 Word 分页符
    pub insert_page_breaks: bool,
    /// 默认字体名称
    pub font_name: String,
    /// 字号（OOXML 半磅单位，例如 22 = 11pt）
    pub font_size_half_pts: u32,
}

impl Default for PdfToDocxOptions {
    fn default() -> Self {
        Self {
            title: None,
            insert_page_breaks: true,
            font_name: "Calibri".to_string(),
            font_size_half_pts: 22,
        }
    }
}

/// PDF 转 DOCX 结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfToDocxResult {
    pub output_path: PathBuf,
    pub page_count: usize,
    pub paragraph_count: usize,
    pub file_size_bytes: u64,
}

/// 将文本型 PDF 内容提取并生成标准可打开的 OOXML `.docx` 文件
pub fn pdf_to_docx(
    input: &Path,
    output: &Path,
    options: &PdfToDocxOptions,
) -> Result<PdfToDocxResult, ConvertError> {
    let pages = extract_pdf_pages(input)?;

    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let mut body_xml = String::new();
    let mut paragraph_count = 0usize;

    if let Some(title) = &options.title {
        if !title.trim().is_empty() {
            body_xml.push_str(&render_paragraph(
                title.trim(),
                Some("Heading1"),
                &options.font_name,
                options.font_size_half_pts + 10,
            ));
            paragraph_count += 1;
        }
    }

    for (idx, page) in pages.iter().enumerate() {
        if idx > 0 && options.insert_page_breaks {
            body_xml.push_str(r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#);
        }

        let lines: Vec<&str> = page
            .text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();

        if lines.is_empty() {
            body_xml.push_str(&render_paragraph(
                "",
                None,
                &options.font_name,
                options.font_size_half_pts,
            ));
            paragraph_count += 1;
        } else {
            for line in lines {
                body_xml.push_str(&render_paragraph(
                    line,
                    None,
                    &options.font_name,
                    options.font_size_half_pts,
                ));
                paragraph_count += 1;
            }
        }
    }

    let document_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    {body_xml}
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="708" w:footer="708" w:gutter="0"/>
    </w:sectPr>
  </w:body>
</w:document>"#
    );

    let file = File::create(output)?;
    let mut zip = ZipWriter::new(file);
    let zip_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("[Content_Types].xml", zip_opts)?;
    zip.write_all(CONTENT_TYPES_XML.as_bytes())?;

    zip.start_file("_rels/.rels", zip_opts)?;
    zip.write_all(ROOT_RELS_XML.as_bytes())?;

    zip.start_file("word/_rels/document.xml.rels", zip_opts)?;
    zip.write_all(DOC_RELS_XML.as_bytes())?;

    zip.start_file("word/styles.xml", zip_opts)?;
    zip.write_all(styles_xml(&options.font_name, options.font_size_half_pts).as_bytes())?;

    zip.start_file("word/document.xml", zip_opts)?;
    zip.write_all(document_xml.as_bytes())?;

    zip.finish()?;

    let meta = std::fs::metadata(output)?;
    Ok(PdfToDocxResult {
        output_path: output.to_path_buf(),
        page_count: pages.len(),
        paragraph_count,
        file_size_bytes: meta.len(),
    })
}

fn sanitize_xml_1_0(text: &str) -> String {
    text.chars()
        .filter(|&c| {
            matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
        })
        .collect()
}

fn render_paragraph(text: &str, style: Option<&str>, font_name: &str, size_half_pts: u32) -> String {
    let clean_text = sanitize_xml_1_0(text);
    let escaped_text = escape(&clean_text);
    let escaped_font = escape(font_name);
    let p_pr = match style {
        Some(s) => format!(r#"<w:pPr><w:pStyle w:val="{}"/></w:pPr>"#, escape(s)),
        None => String::new(),
    };
    format!(
        r#"<w:p>{p_pr}<w:r><w:rPr><w:rFonts w:ascii="{escaped_font}" w:hAnsi="{escaped_font}" w:eastAsia="{escaped_font}"/><w:sz w:val="{size_half_pts}"/><w:szCs w:val="{size_half_pts}"/></w:rPr><w:t xml:space="preserve">{escaped_text}</w:t></w:r></w:p>"#
    )
}

fn styles_xml(font_name: &str, size_half_pts: u32) -> String {
    let font = escape(font_name);
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:name w:val="Normal"/>
    <w:rPr>
      <w:rFonts w:ascii="{font}" w:hAnsi="{font}" w:eastAsia="{font}"/>
      <w:sz w:val="{size_half_pts}"/>
      <w:szCs w:val="{size_half_pts}"/>
    </w:rPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="Heading1">
    <w:name w:val="heading 1"/>
    <w:basedOn w:val="Normal"/>
    <w:rPr>
      <w:b/>
      <w:sz w:val="32"/>
      <w:szCs w:val="32"/>
    </w:rPr>
  </w:style>
</w:styles>"#
    )
}

const CONTENT_TYPES_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
</Types>"#;

const ROOT_RELS_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

const DOC_RELS_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
</Relationships>"#;

#[cfg(test)]
mod tests {
    use std::io::Read;
    use zip::ZipArchive;

    use super::*;
    use crate::engine::{detect_available_engines, word_to_pdf, ConvertEngine, WordToPdfOptions};
    use crate::pdf_text::create_sample_pdf;

    #[test]
    fn test_pdf_to_docx_generates_valid_ooxml_package() {
        let dir = tempfile::tempdir().unwrap();
        let pdf_path = dir.path().join("source.pdf");
        let docx_path = dir.path().join("converted.docx");

        create_sample_pdf(
            &pdf_path,
            &[
                vec!["Hello & Welcome <World>", "Second line on page 1"],
                vec!["Page 2 content"],
            ],
        );

        let opts = PdfToDocxOptions {
            title: Some("Sample Report".to_string()),
            ..Default::default()
        };
        let res = pdf_to_docx(&pdf_path, &docx_path, &opts).unwrap();
        assert_eq!(res.page_count, 2);
        assert!(res.paragraph_count >= 4);
        assert!(res.file_size_bytes > 0);

        // 验证生成的 .docx 为标准 ZIP 且包含所有 OOXML 必要部件
        let file = File::open(&docx_path).unwrap();
        let mut archive = ZipArchive::new(file).unwrap();
        for required in [
            "[Content_Types].xml",
            "_rels/.rels",
            "word/_rels/document.xml.rels",
            "word/styles.xml",
            "word/document.xml",
        ] {
            assert!(
                archive.by_name(required).is_ok(),
                "missing required OOXML part: {required}"
            );
        }

        let mut doc_xml = String::new();
        archive
            .by_name("word/document.xml")
            .unwrap()
            .read_to_string(&mut doc_xml)
            .unwrap();
        assert!(doc_xml.contains("Sample Report"));
        assert!(doc_xml.contains("Hello &amp; Welcome &lt;World&gt;"));
        assert!(doc_xml.contains("Page 2 content"));
        assert!(doc_xml.contains(r#"w:br w:type="page""#));

        // 若本机存在 LibreOffice，顺带端到端验证 word_to_pdf 能将生成的 .docx 重新导出为合法 PDF
        let has_lo = detect_available_engines()
            .iter()
            .any(|e| e.engine == ConvertEngine::LibreOffice && e.available);
        if has_lo {
            let out_dir = dir.path().join("pdf_out");
            let pdf_res = word_to_pdf(&docx_path, &out_dir, &WordToPdfOptions::default()).unwrap();
            assert_eq!(pdf_res.engine_used, ConvertEngine::LibreOffice);
            assert!(pdf_res.file_size_bytes > 100);
            let loaded = lopdf::Document::load(&pdf_res.output_path).unwrap();
            assert!(loaded.get_pages().len() >= 2);
        }
    }
}
