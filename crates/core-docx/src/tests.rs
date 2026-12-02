use std::fs;
use std::path::{Path, PathBuf};

use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder, Rgb, RgbImage};
use rayon::prelude::*;
use tempfile::TempDir;

use crate::xml_utils::{extract_paragraphs_from_xml, DocxArchive};
use crate::*;

/// Generates a valid PNG image buffer of the given dimensions with deterministic non-trivial patterns.
fn make_test_png(width: u32, height: u32, seed: u8) -> Vec<u8> {
    let mut img = RgbImage::new(width, height);
    let mut state: u64 = (seed as u64).wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    for (x, y, px) in img.enumerate_pixels_mut() {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let noise = (state >> 56) as u8;
        let r = ((x * 255 / width.max(1)) as u8).saturating_add(noise / 6);
        let g = ((y * 255 / height.max(1)) as u8).saturating_add(noise / 6);
        let b = (((x + y) * 127 / (width + height).max(1)) as u8).saturating_add(noise / 6);
        *px = Rgb([r, g, b]);
    }
    let mut buf = Vec::new();
    let encoder = PngEncoder::new(&mut buf);
    encoder
        .write_image(img.as_raw(), width, height, ExtendedColorType::Rgb8)
        .expect("encode test png");
    buf
}

/// Configuration for dynamically constructing a standards-compliant `.docx` fixture in tests.
struct FixtureConfig {
    body_xml: String,
    header_xml: Option<String>,
    include_comments: bool,
    image_png: Option<Vec<u8>>,
    author: String,
}

impl Default for FixtureConfig {
    fn default() -> Self {
        Self {
            body_xml: concat!(
                r#"<w:p><w:r><w:t>项目合同：</w:t></w:r><w:r><w:t>{{cli</w:t></w:r><w:r><w:t>ent_name}}</w:t></w:r></w:p>"#,
                r#"<w:p><w:commentRangeStart w:id="0"/><w:r><w:t>编号 </w:t></w:r><w:r><w:t>CN-</w:t></w:r><w:r><w:t>2026-</w:t></w:r><w:r><w:t>001</w:t></w:r><w:commentRangeEnd w:id="0"/><w:r><w:commentReference w:id="0"/></w:r></w:p>"#,
                r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>甲方</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>{{client_</w:t></w:r><w:r><w:t>name}}</w:t></w:r></w:p></w:tc></w:tr><w:tr><w:tc><w:p><w:r><w:t>金额</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>CN-2026-001 / {{amount}}</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#
            )
            .to_string(),
            header_xml: Some(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:p><w:r><w:t>页眉：CN-</w:t></w:r><w:r><w:t>2026-001 - {{client_name}}</w:t></w:r></w:p></w:hdr>"#
                    .to_string(),
            ),
            include_comments: true,
            image_png: Some(make_test_png(120, 80, 42)),
            author: "Secret Author".to_string(),
        }
    }
}

fn build_fixture_docx(path: &Path, cfg: &FixtureConfig) {
    let mut archive = DocxArchive::new();

    let mut ct_overrides = String::from(
        r#"<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>"#,
    );
    ct_overrides.push_str(
        r#"<Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>"#,
    );
    ct_overrides.push_str(
        r#"<Override PartName="/docProps/app.xml" ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/>"#,
    );

    let mut doc_rels = String::new();
    let mut body = cfg.body_xml.clone();

    if cfg.header_xml.is_some() {
        ct_overrides.push_str(
            r#"<Override PartName="/word/header1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/>"#,
        );
        doc_rels.push_str(
            r#"<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>"#,
        );
    }

    if let Some(ref png) = cfg.image_png {
        archive.set("word/media/image1.png", png.clone());
        doc_rels.push_str(
            r#"<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.png"/>"#,
        );
        body.push_str(
            r#"<w:p><w:r><w:drawing><wp:inline xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"><wp:extent cx="914400" cy="609600"/><wp:docPr id="1" name="Picture 1"/><a:graphic xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:nvPicPr><pic:cNvPr id="1" name="image1.png"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="rId2"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="609600"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
        );
    }

    if cfg.include_comments {
        ct_overrides.push_str(
            r#"<Override PartName="/word/comments.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.comments+xml"/>"#,
        );
        doc_rels.push_str(
            r#"<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="comments.xml"/>"#,
        );
        archive.set(
            "word/comments.xml",
            br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:comment w:id="0" w:author="Reviewer"><w:p><w:r><w:t>Internal review note</w:t></w:r></w:p></w:comment></w:comments>"#.to_vec(),
        );
    }

    let ct_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/>{ct_overrides}</Types>"#
    );
    archive.set("[Content_Types].xml", ct_xml.into_bytes());

    archive.set(
        "_rels/.rels",
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/></Relationships>"#.to_vec(),
    );

    archive.set(
        "word/_rels/document.xml.rels",
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{doc_rels}</Relationships>"#
        )
        .into_bytes(),
    );

    let sect_pr = if cfg.header_xml.is_some() {
        r#"<w:sectPr><w:headerReference w:type="default" r:id="rId1"/></w:sectPr>"#
    } else {
        r#"<w:sectPr/>"#
    };

    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>{body}{sect_pr}</w:body></w:document>"#
    );
    archive.set("word/document.xml", doc_xml.into_bytes());

    if let Some(ref hdr) = cfg.header_xml {
        archive.set("word/header1.xml", hdr.as_bytes().to_vec());
    }

    let core_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/"><dc:title>Confidential Plan</dc:title><dc:creator>{}</dc:creator><cp:lastModifiedBy>Internal Editor</cp:lastModifiedBy><cp:revision>7</cp:revision></cp:coreProperties>"#,
        cfg.author
    );
    archive.set("docProps/core.xml", core_xml.into_bytes());

    archive.set(
        "docProps/app.xml",
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Company>Secret Corp</Company><Manager>Boss</Manager></Properties>"#.to_vec(),
    );

    archive.write_to_path(path).expect("write fixture docx");
}

#[test]
fn test_replace_split_runs_regex_and_scopes() {
    let dir = TempDir::new().unwrap();
    let input = dir.path().join("source.docx");
    build_fixture_docx(&input, &FixtureConfig::default());

    // 1) Body-only literal replacement across split <w:t> runs
    let out_body = dir.path().join("body_only.docx");
    let report = replace_in_docx(
        &input,
        &out_body,
        &ReplaceOptions {
            rules: vec![ReplaceRule::literal("CN-2026-001", "SH-2026-999")],
            scope: ReplaceScope::body_only(),
        },
    )
    .unwrap();
    assert_eq!(report.total_replacements, 1);

    let arch = DocxArchive::read_from_path(&out_body).unwrap();
    let doc_paras = extract_paragraphs_from_xml(arch.get("word/document.xml").unwrap()).unwrap();
    assert!(doc_paras.iter().any(|p| p.contains("SH-2026-999")));
    // Table cell must remain untouched
    assert!(doc_paras.iter().any(|p| p.contains("CN-2026-001 / {{amount}}")));
    // Header must remain untouched
    let hdr_paras = extract_paragraphs_from_xml(arch.get("word/header1.xml").unwrap()).unwrap();
    assert!(hdr_paras[0].contains("CN-2026-001"));

    // 2) Tables-only scope
    let out_tables = dir.path().join("tables_only.docx");
    let report_tbl = replace_in_docx(
        &input,
        &out_tables,
        &ReplaceOptions {
            rules: vec![ReplaceRule::literal("CN-2026-001", "TBL-888")],
            scope: ReplaceScope::tables_only(),
        },
    )
    .unwrap();
    assert_eq!(report_tbl.total_replacements, 1);
    let arch_tbl = DocxArchive::read_from_path(&out_tables).unwrap();
    let tbl_paras =
        extract_paragraphs_from_xml(arch_tbl.get("word/document.xml").unwrap()).unwrap();
    assert!(tbl_paras.iter().any(|p| p.contains("TBL-888 / {{amount}}")));
    assert!(tbl_paras.iter().any(|p| p.contains("编号 CN-2026-001")));

    // 3) Regex with capture groups across all scopes (body + table + header)
    let out_regex = dir.path().join("regex_all.docx");
    let report_re = replace_in_docx(
        &input,
        &out_regex,
        &ReplaceOptions {
            rules: vec![ReplaceRule::regex(r"CN-(\d{4})-(\d{3})", "DOC-$1#$2")],
            scope: ReplaceScope::all(),
        },
    )
    .unwrap();
    assert_eq!(report_re.total_replacements, 3);
    let arch_re = DocxArchive::read_from_path(&out_regex).unwrap();
    let re_doc_paras =
        extract_paragraphs_from_xml(arch_re.get("word/document.xml").unwrap()).unwrap();
    assert!(re_doc_paras.iter().any(|p| p.contains("DOC-2026#001")));
    let re_hdr_paras =
        extract_paragraphs_from_xml(arch_re.get("word/header1.xml").unwrap()).unwrap();
    assert!(re_hdr_paras[0].contains("DOC-2026#001"));
}

#[test]
fn test_clean_docx_metadata_and_comments() {
    let dir = TempDir::new().unwrap();
    let input = dir.path().join("meta_in.docx");
    let output = dir.path().join("meta_out.docx");
    build_fixture_docx(&input, &FixtureConfig::default());

    let report = clean_docx_metadata(&input, &output, &CleanMetadataOptions::default()).unwrap();
    assert!(report.scrubbed_core_fields >= 3);
    assert!(report.scrubbed_app_fields >= 2);
    assert_eq!(report.removed_comment_files, vec!["word/comments.xml"]);
    assert_eq!(report.removed_comment_markers, 3);

    let arch = DocxArchive::read_from_path(&output).unwrap();
    let core_str = String::from_utf8_lossy(arch.get("docProps/core.xml").unwrap());
    assert!(!core_str.contains("Secret Author"));
    assert!(!core_str.contains("Internal Editor"));
    assert!(!core_str.contains("Confidential Plan"));

    let app_str = String::from_utf8_lossy(arch.get("docProps/app.xml").unwrap());
    assert!(!app_str.contains("Secret Corp"));
    assert!(arch.get("word/comments.xml").is_none());

    let doc_str = String::from_utf8_lossy(arch.get("word/document.xml").unwrap());
    assert!(!doc_str.contains("commentRangeStart"));
    assert!(!doc_str.contains("commentReference"));
}

#[test]
fn test_extract_and_remove_docx_images() {
    let dir = TempDir::new().unwrap();
    let input = dir.path().join("img_in.docx");
    let extract_dir = dir.path().join("extracted");
    let stripped = dir.path().join("img_removed.docx");
    build_fixture_docx(&input, &FixtureConfig::default());

    let extracted = extract_docx_images(&input, &extract_dir).unwrap();
    assert_eq!(extracted.len(), 1);
    assert_eq!(extracted[0].width, Some(120));
    assert_eq!(extracted[0].height, Some(80));
    assert!(extracted[0].output_path.exists());

    let rem_report = remove_docx_images(&input, &stripped).unwrap();
    assert_eq!(rem_report.removed_media_files.len(), 1);
    assert_eq!(rem_report.removed_drawing_nodes, 1);
    assert_eq!(rem_report.removed_relationships, 1);

    let arch = DocxArchive::read_from_path(&stripped).unwrap();
    assert!(arch
        .entry_names()
        .iter()
        .all(|n| !n.starts_with("word/media/")));
    let doc_str = String::from_utf8_lossy(arch.get("word/document.xml").unwrap());
    assert!(!doc_str.contains("<w:drawing"));
    let paras = extract_paragraphs_from_xml(arch.get("word/document.xml").unwrap()).unwrap();
    assert!(paras.iter().any(|p| p.contains("项目合同")));
}

#[test]
fn test_slim_docx_recompresses_large_png() {
    let dir = TempDir::new().unwrap();
    let input = dir.path().join("heavy.docx");
    let output = dir.path().join("slimmed.docx");

    // Large noisy 1200x900 opaque PNG (~1-2 MB) to verify real size reduction
    let cfg = FixtureConfig {
        image_png: Some(make_test_png(1200, 900, 77)),
        ..Default::default()
    };
    build_fixture_docx(&input, &cfg);

    let report = slim_docx(
        &input,
        &output,
        &SlimOptions {
            max_dimension: 600,
            jpeg_quality: 70,
            min_size_bytes: 1024,
            convert_opaque_png_to_jpeg: true,
        },
    )
    .unwrap();

    assert_eq!(report.images_processed, 1);
    assert_eq!(report.images_compressed, 1);
    assert!(
        report.new_size_bytes < report.original_size_bytes,
        "expected slimmed size ({}) < original size ({})",
        report.new_size_bytes,
        report.original_size_bytes
    );

    // Verify output docx is valid and media image decodes cleanly at resized dimensions
    let arch = DocxArchive::read_from_path(&output).unwrap();
    let media_entry = arch
        .entries()
        .iter()
        .find(|(k, _)| k.starts_with("word/media/"))
        .expect("media entry must exist");
    assert!(media_entry.0.ends_with(".jpg"));
    let decoded = image::load_from_memory(&media_entry.1).unwrap();
    assert!(decoded.width() <= 600 && decoded.height() <= 600);

    let rels_str = String::from_utf8_lossy(arch.get("word/_rels/document.xml.rels").unwrap());
    assert!(rels_str.contains("media/image1.jpg"));
}

#[test]
fn test_merge_docx_with_remapped_images() {
    let dir = TempDir::new().unwrap();
    let doc1 = dir.path().join("doc1.docx");
    let doc2 = dir.path().join("doc2.docx");
    let merged = dir.path().join("merged.docx");

    let cfg1 = FixtureConfig {
        body_xml: r#"<w:p><w:r><w:t>第一章：概述</w:t></w:r></w:p>"#.to_string(),
        image_png: Some(make_test_png(64, 64, 1)),
        ..Default::default()
    };
    let cfg2 = FixtureConfig {
        body_xml: r#"<w:p><w:r><w:t>第二章：实施方案</w:t></w:r></w:p>"#.to_string(),
        image_png: Some(make_test_png(80, 60, 2)),
        ..Default::default()
    };
    build_fixture_docx(&doc1, &cfg1);
    build_fixture_docx(&doc2, &cfg2);

    let report = merge_docx(&[doc1, doc2], &merged, &MergeOptions::default()).unwrap();
    assert_eq!(report.merged_documents, 2);
    assert_eq!(report.remapped_media_files, 1);

    let arch = DocxArchive::read_from_path(&merged).unwrap();
    let paras = extract_paragraphs_from_xml(arch.get("word/document.xml").unwrap()).unwrap();
    assert!(paras.iter().any(|p| p.contains("第一章：概述")));
    assert!(paras.iter().any(|p| p.contains("第二章：实施方案")));

    let media_count = arch
        .entry_names()
        .iter()
        .filter(|n| n.starts_with("word/media/"))
        .count();
    assert_eq!(media_count, 2);
}

#[test]
fn test_diff_docx_paragraphs_and_tables() {
    let dir = TempDir::new().unwrap();
    let doc_a = dir.path().join("a.docx");
    let doc_b = dir.path().join("b.docx");

    let cfg_a = FixtureConfig {
        body_xml: concat!(
            r#"<w:p><w:r><w:t>公共标题</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>旧条款：付款周期 30 天</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>报价</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>10000</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#
        )
        .to_string(),
        image_png: None,
        ..Default::default()
    };
    let cfg_b = FixtureConfig {
        body_xml: concat!(
            r#"<w:p><w:r><w:t>公共标题</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>新条款：付款周期 15 天</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:tc><w:p><w:r><w:t>报价</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>12000</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#
        )
        .to_string(),
        image_png: None,
        ..Default::default()
    };
    build_fixture_docx(&doc_a, &cfg_a);
    build_fixture_docx(&doc_b, &cfg_b);

    let diff = diff_docx(&doc_a, &doc_b).unwrap();
    assert!(!diff.is_identical());
    assert_eq!(diff.unchanged, 1);
    assert_eq!(diff.removed, 2);
    assert_eq!(diff.added, 2);
    let unified = diff.to_unified_string();
    assert!(unified.contains("  公共标题"));
    assert!(unified.contains("- 旧条款：付款周期 30 天"));
    assert!(unified.contains("+ 新条款：付款周期 15 天"));
    assert!(unified.contains("- [Table] 报价 | 10000"));
    assert!(unified.contains("+ [Table] 报价 | 12000"));
}

#[test]
fn test_repair_docx_truncated_zip_and_malformed_xml() {
    let dir = TempDir::new().unwrap();

    // Case 1: Truncated ZIP (central directory destroyed)
    let good = dir.path().join("good.docx");
    build_fixture_docx(&good, &FixtureConfig::default());
    let mut raw = fs::read(&good).unwrap();
    let truncate_len = raw.len().saturating_sub(256);
    raw.truncate(truncate_len);
    let broken_zip = dir.path().join("broken_zip.docx");
    fs::write(&broken_zip, &raw).unwrap();

    // Confirm standard reader rejects it
    assert!(DocxArchive::read_from_path(&broken_zip).is_err());

    let repaired_zip = dir.path().join("repaired_zip.docx");
    let report = repair_docx(&broken_zip, &repaired_zip).unwrap();
    assert!(report.used_raw_recovery);
    assert!(report.salvaged_paragraphs >= 1);
    assert!(report.salvaged_images >= 1);

    let arch = DocxArchive::read_from_path(&repaired_zip).unwrap();
    let paras = extract_paragraphs_from_xml(arch.get("word/document.xml").unwrap()).unwrap();
    assert!(paras.iter().any(|p| p.contains("项目合同")));

    // Case 2: Valid ZIP with malformed/truncated XML inside word/document.xml
    let broken_xml_path = dir.path().join("broken_xml.docx");
    let mut broken_arch = DocxArchive::read_from_path(&good).unwrap();
    broken_arch.set(
        "word/document.xml",
        r#"<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>抢救出的关键文本</w:t></w:r></w:p><w:p><w:r><w:t>未闭合段落"#.as_bytes().to_vec(),
    );
    broken_arch.write_to_path(&broken_xml_path).unwrap();

    let repaired_xml = dir.path().join("repaired_xml.docx");
    let report2 = repair_docx(&broken_xml_path, &repaired_xml).unwrap();
    assert!(report2.salvaged_paragraphs >= 1);
    let arch2 = DocxArchive::read_from_path(&repaired_xml).unwrap();
    let paras2 = extract_paragraphs_from_xml(arch2.get("word/document.xml").unwrap()).unwrap();
    assert!(paras2.iter().any(|p| p.contains("抢救出的关键文本")));
}

#[test]
fn test_batch_fill_template_from_csv() {
    let dir = TempDir::new().unwrap();
    let template = dir.path().join("template.docx");
    build_fixture_docx(&template, &FixtureConfig::default());

    let csv_path = dir.path().join("clients.csv");
    fs::write(
        &csv_path,
        "client_name,amount\n星辰科技,50000元\n云帆数据,88000元\n极光软件,120000元\n",
    )
    .unwrap();

    let out_dir = dir.path().join("batch_out");
    let report = batch_fill_template(
        &template,
        &csv_path,
        &out_dir,
        &BatchTemplateOptions {
            filename_column: Some("client_name".to_string()),
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(report.total_rows, 3);
    assert_eq!(report.succeeded, 3);
    assert_eq!(report.generated_files.len(), 3);

    let sample = out_dir.join("星辰科技.docx");
    assert!(sample.exists());
    let arch = DocxArchive::read_from_path(&sample).unwrap();
    let doc_paras = extract_paragraphs_from_xml(arch.get("word/document.xml").unwrap()).unwrap();
    assert!(doc_paras.iter().any(|p| p.contains("项目合同：星辰科技")));
    assert!(doc_paras.iter().any(|p| p.contains("50000元")));
    assert!(doc_paras.iter().all(|p| !p.contains("{{")));
    let hdr_paras = extract_paragraphs_from_xml(arch.get("word/header1.xml").unwrap()).unwrap();
    assert!(hdr_paras[0].contains("星辰科技"));
}

#[test]
fn test_error_handling_for_invalid_inputs() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("does_not_exist.docx");
    let out = dir.path().join("out.docx");

    // Missing file
    assert!(matches!(
        replace_in_docx(
            &missing,
            &out,
            &ReplaceOptions {
                rules: vec![ReplaceRule::literal("a", "b")],
                scope: ReplaceScope::all(),
            }
        ),
        Err(DocxError::FileNotFound(_))
    ));

    // Invalid regex
    let valid = dir.path().join("valid.docx");
    build_fixture_docx(&valid, &FixtureConfig::default());
    assert!(matches!(
        replace_in_docx(
            &valid,
            &out,
            &ReplaceOptions {
                rules: vec![ReplaceRule::regex("[unclosed", "x")],
                scope: ReplaceScope::all(),
            }
        ),
        Err(DocxError::Regex(_))
    ));

    // Empty rules
    assert!(matches!(
        replace_in_docx(
            &valid,
            &out,
            &ReplaceOptions {
                rules: vec![],
                scope: ReplaceScope::all(),
            }
        ),
        Err(DocxError::InvalidInput(_))
    ));

    // Empty merge list
    assert!(matches!(
        merge_docx(&[], &out, &MergeOptions::default()),
        Err(DocxError::InvalidInput(_))
    ));

    // Invalid slim quality
    assert!(matches!(
        slim_docx(
            &valid,
            &out,
            &SlimOptions {
                jpeg_quality: 0,
                ..Default::default()
            }
        ),
        Err(DocxError::InvalidInput(_))
    ));

    // Unrecoverable random garbage file
    let garbage = dir.path().join("garbage.docx");
    fs::write(&garbage, b"not a zip or xml file at all 12345").unwrap();
    assert!(matches!(
        repair_docx(&garbage, &out),
        Err(DocxError::InvalidDocx(_))
    ));
}

#[test]
fn test_concurrent_batch_stability() {
    let dir = TempDir::new().unwrap();
    let template = dir.path().join("tpl.docx");
    build_fixture_docx(&template, &FixtureConfig::default());

    // 1) 40-row parallel CSV batch fill via Rayon
    let mut csv_content = String::from("id,client_name,amount\n");
    for i in 1..=40 {
        csv_content.push_str(&format!("DOC_{i:03},客户_{i},{}.00元\n", i * 1000));
    }
    let csv_path = dir.path().join("stress.csv");
    fs::write(&csv_path, csv_content).unwrap();

    let batch_dir = dir.path().join("batch_stress");
    let report = batch_fill_template(
        &template,
        &csv_path,
        &batch_dir,
        &BatchTemplateOptions {
            filename_column: Some("id".to_string()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(report.succeeded, 40);

    // 2) Parallel validation + concurrent metadata clean on all 40 generated files
    let clean_dir = dir.path().join("clean_stress");
    fs::create_dir_all(&clean_dir).unwrap();

    let results: Vec<Result<PathBuf>> = report
        .generated_files
        .par_iter()
        .map(|src| {
            let fname = src.file_name().unwrap();
            let dst = clean_dir.join(fname);
            clean_docx_metadata(src, &dst, &CleanMetadataOptions::default())?;
            let arch = DocxArchive::read_from_path(&dst)?;
            let paras = extract_paragraphs_from_xml(arch.get("word/document.xml").unwrap())?;
            assert!(paras.iter().all(|p| !p.contains("{{")));
            Ok(dst)
        })
        .collect();

    assert_eq!(results.len(), 40);
    for r in results {
        assert!(r.is_ok());
    }
}

#[test]
fn test_replace_preserves_xml_entities_general_ref() {
    // Regression test for quick-xml 0.41 Event::GeneralRef splitting <w:t>A &amp; B</w:t>
    let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Alpha &amp; Beta &lt;2026&gt;</w:t></w:r></w:p>
  </w:body>
</w:document>"#;
    let (rewritten, count) = crate::xml_utils::rewrite_paragraphs_in_xml(xml, true, true, |text| {
        text.find("Alpha")
            .map(|pos| vec![(pos, pos + "Alpha".len(), "Omega".to_string())])
            .unwrap_or_default()
    })
    .unwrap();
    assert_eq!(count, 1);
    let paras = extract_paragraphs_from_xml(&rewritten).unwrap();
    assert_eq!(paras, vec!["Omega & Beta <2026>".to_string()]);
}
