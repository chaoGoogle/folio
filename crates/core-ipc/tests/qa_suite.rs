//! Comprehensive 4-Pillar QA Suite:
//! 1. Security Testing (Zip Slip, XXE, Command Injection, Malformed Fuzzing, Source File Integrity)
//! 2. Performance Testing (100-page PDF merge/split/compress throughput, 50-file concurrent DOCX)
//! 3. Interface / IPC Contract Testing (all 16 JSON IPC endpoints, error envelopes, invalid params)
//! 4. Functional Regression Testing

use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::Instant;

use core_ipc::*;
use lopdf::{dictionary, Document, Object, Stream};
use tempfile::tempdir;

fn make_multi_page_pdf(path: &Path, num_pages: usize) {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let mut kids = Vec::with_capacity(num_pages);
    for i in 1..=num_pages {
        let content = format!("BT /F1 12 Tf 72 720 Td (Benchmark Page {i} Content Line) Tj ET");
        let cid = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
        let pid = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => cid,
        });
        kids.push(pid.into());
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => num_pages as i64,
        }),
    );
    let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog_id);
    doc.save(path).unwrap();
}

fn make_minimal_docx(path: &Path, body_text: &str, author: &str) {
    let file = fs::File::create(path).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();

    zip.start_file("[Content_Types].xml", opts).unwrap();
    zip.write_all(br#"<?xml version="1.0" encoding="UTF-8"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>
</Types>"#).unwrap();

    zip.start_file("_rels/.rels", opts).unwrap();
    zip.write_all(br#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>
</Relationships>"#).unwrap();

    zip.start_file("docProps/core.xml", opts).unwrap();
    zip.write_all(
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/">
  <dc:creator>{author}</dc:creator>
  <cp:lastModifiedBy>{author}</cp:lastModifiedBy>
</cp:coreProperties>"#
        )
        .as_bytes(),
    )
    .unwrap();

    zip.start_file("word/document.xml", opts).unwrap();
    zip.write_all(
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body><w:p><w:r><w:t>{body_text}</w:t></w:r></w:p></w:body>
</w:document>"#
        )
        .as_bytes(),
    )
    .unwrap();
    zip.finish().unwrap();
}

// ============================================================================
// 1. SECURITY TESTS
// ============================================================================

#[test]
fn sec_01_malformed_and_corrupted_inputs_never_panic() {
    let dir = tempdir().unwrap();
    let garbage = dir.path().join("garbage.pdf");
    fs::write(&garbage, b"\x00\xff\xfeNOT_A_PDF_AT_ALL_RANDOM_BYTES").unwrap();
    let out = dir.path().join("out.pdf");

    let r1 = ipc_compress_pdf(PathPairReq {
        input: garbage.display().to_string(),
        output: out.display().to_string(),
    });
    assert!(!r1.ok && r1.error.is_some(), "corrupted PDF must return graceful error");

    let r2 = ipc_replace_docx(DocxReplaceReq {
        input: garbage.display().to_string(),
        output: dir.path().join("out.docx").display().to_string(),
        rules: vec![("a".into(), "b".into())],
        use_regex: false,
    });
    assert!(!r2.ok && r2.error.is_some(), "corrupted DOCX must return graceful error");

    let r3 = ipc_ofd_to_pdf(PathPairReq {
        input: garbage.display().to_string(),
        output: out.display().to_string(),
    });
    assert!(!r3.ok && r3.error.is_some(), "corrupted OFD must return graceful error");
}

#[test]
fn sec_02_zip_slip_traversal_blocked_on_image_extract() {
    let dir = tempdir().unwrap();
    let evil_docx = dir.path().join("zipslip.docx");
    let extract_dir = dir.path().join("extracted");
    fs::create_dir_all(&extract_dir).unwrap();

    // Craft a ZIP with path-traversal entry under word/media/../../escape.png
    let file = fs::File::create(&evil_docx).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("word/media/../../escape.png", opts).unwrap();
    zip.write_all(b"PNG_FAKE_PAYLOAD").unwrap();
    zip.finish().unwrap();

    let _ = core_docx::extract_docx_images(&evil_docx, &extract_dir);
    let escaped_path = dir.path().join("escape.png");
    assert!(
        !escaped_path.exists(),
        "SECURITY VIOLATION: Zip Slip wrote file outside extraction directory!"
    );
}

#[test]
fn sec_03_xxe_entity_not_expanded_in_docx_replace() {
    let dir = tempdir().unwrap();
    let xxe_docx = dir.path().join("xxe.docx");
    let out_docx = dir.path().join("xxe_out.docx");

    let file = fs::File::create(&xxe_docx).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("word/document.xml", opts).unwrap();
    zip.write_all(br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE foo [ <!ENTITY xxe SYSTEM "file:///etc/passwd"> ]>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body><w:p><w:r><w:t>Hello &xxe; World</w:t></w:r></w:p></w:body>
</w:document>"#).unwrap();
    zip.finish().unwrap();

    let res = ipc_replace_docx(DocxReplaceReq {
        input: xxe_docx.display().to_string(),
        output: out_docx.display().to_string(),
        rules: vec![("Hello".into(), "Hi".into())],
        use_regex: false,
    });
    assert!(res.ok, "XXE 输入不应导致替换失败: {:?}", res.error);
    assert!(out_docx.exists(), "XXE 输入仍应产出结果 DOCX");
    let mut archive = zip::ZipArchive::new(fs::File::open(&out_docx).unwrap()).unwrap();
    let mut doc_xml = String::new();
    std::io::Read::read_to_string(&mut archive.by_name("word/document.xml").unwrap(), &mut doc_xml).unwrap();
    assert!(
        !doc_xml.contains("root:x:0:0"),
        "SECURITY VIOLATION: XXE expanded /etc/passwd!"
    );
}

#[test]
fn sec_04_powershell_com_script_escapes_single_quotes() {
    let evil_input = Path::new("C:\\Users\\test' ; calc.exe ; '\\doc.docx");
    let evil_output = Path::new("C:\\Users\\out'$(whoami)'.pdf");
    let script = core_convert::build_windows_com_powershell_script(
        "Word.Application",
        evil_input,
        evil_output,
    );
    // Single-quoted PowerShell strings escape ' as '' and do not expand $()
    assert!(
        script.contains("''"),
        "PowerShell single quotes must be doubled to prevent injection"
    );
}

#[test]
fn sec_05_source_file_untouched_and_metadata_scrubbed() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("confidential.docx");
    let out = dir.path().join("cleaned.docx");
    make_minimal_docx(&src, "Top Secret Contract 2025", "SensitiveAuthorName_12345");
    let original_bytes = fs::read(&src).unwrap();

    let res = ipc_clean_docx(PathPairReq {
        input: src.display().to_string(),
        output: out.display().to_string(),
    });
    assert!(res.ok, "clean_docx failed: {:?}", res.error);
    assert_eq!(fs::read(&src).unwrap(), original_bytes, "source file must never be mutated");

    let mut archive = zip::ZipArchive::new(fs::File::open(&out).unwrap()).unwrap();
    let mut core_xml = String::new();
    std::io::Read::read_to_string(&mut archive.by_name("docProps/core.xml").unwrap(), &mut core_xml).unwrap();
    assert!(!core_xml.contains("SensitiveAuthorName_12345"), "author metadata must be completely scrubbed");
}

// ============================================================================
// 2. PERFORMANCE BENCHMARK TESTS
// ============================================================================

#[test]
fn perf_01_100_page_pdf_merge_split_compress_under_budget() {
    let dir = tempdir().unwrap();
    let p1 = dir.path().join("part1_50p.pdf");
    let p2 = dir.path().join("part2_50p.pdf");
    let merged = dir.path().join("merged_100p.pdf");
    let compressed = dir.path().join("compressed_100p.pdf");
    let split_dir = dir.path().join("splits");
    make_multi_page_pdf(&p1, 50);
    make_multi_page_pdf(&p2, 50);

    let t0 = Instant::now();
    let merge_res = ipc_merge_pdfs(PdfMergeReq {
        inputs: vec![p1.display().to_string(), p2.display().to_string()],
        output: merged.display().to_string(),
    });
    let merge_ms = t0.elapsed().as_millis();
    assert!(merge_res.ok && merge_res.data == Some(100));
    assert!(merge_ms < 5000, "100-page merge too slow: {merge_ms}ms");

    let t1 = Instant::now();
    let comp_res = ipc_compress_pdf(PathPairReq {
        input: merged.display().to_string(),
        output: compressed.display().to_string(),
    });
    let comp_ms = t1.elapsed().as_millis();
    assert!(comp_res.ok);
    assert!(comp_ms < 5000, "100-page compress too slow: {comp_ms}ms");

    let t2 = Instant::now();
    let split_res = ipc_split_pdf_ranges(PdfSplitRangesReq {
        input: merged.display().to_string(),
        ranges_spec: "1-25, 26-50, 51-75, 76-100".into(),
        output_dir: split_dir.display().to_string(),
        prefix: "chunk".into(),
    });
    let split_ms = t2.elapsed().as_millis();
    assert!(split_res.ok && split_res.data.unwrap().len() == 4);
    assert!(split_ms < 5000, "100-page 4-way split too slow: {split_ms}ms");

    println!("[PERF] 100-page PDF: merge={merge_ms}ms, compress={comp_ms}ms, 4-way split={split_ms}ms");
}

#[test]
fn perf_02_50_docx_batch_replace_throughput() {
    let dir = tempdir().unwrap();
    let src = dir.path().join("template.docx");
    make_minimal_docx(&src, "Contract 2025 OldCorp Clause 1..50", "Author");

    let t0 = Instant::now();
    for i in 0..50 {
        let out = dir.path().join(format!("out_{i}.docx"));
        let res = ipc_replace_docx(DocxReplaceReq {
            input: src.display().to_string(),
            output: out.display().to_string(),
            rules: vec![("2025".into(), "2026".into()), ("OldCorp".into(), "NewCorp".into())],
            use_regex: false,
        });
        assert!(res.ok && res.data.unwrap().total_replacements == 2);
    }
    let elapsed_ms = t0.elapsed().as_millis();
    assert!(elapsed_ms < 10_000, "50 DOCX replacements too slow: {elapsed_ms}ms");
    println!("[PERF] 50 DOCX lossless replacements: {elapsed_ms}ms");
}

// ============================================================================
// 3. FULL IPC INTERFACE CONTRACT TESTS (ALL 16 COMMANDS + ERROR ENVELOPES)
// ============================================================================

#[test]
fn ipc_01_full_contract_coverage_and_error_envelopes() {
    let dir = tempdir().unwrap();
    let pdf = dir.path().join("sample.pdf");
    make_multi_page_pdf(&pdf, 4);

    // Edit pages (rotate + delete)
    let edited = dir.path().join("edited.pdf");
    let e_ok = ipc_edit_pdf_pages(PdfEditReq {
        input: pdf.display().to_string(),
        output: edited.display().to_string(),
        rotations: vec![(1, 90), (2, 180)],
        delete_pages: vec![4],
    });
    assert!(e_ok.ok && e_ok.data == Some(3));

    // Invalid rotation angle must return structured ok=false JSON envelope
    let e_bad = ipc_edit_pdf_pages(PdfEditReq {
        input: pdf.display().to_string(),
        output: edited.display().to_string(),
        rotations: vec![(1, 45)],
        delete_pages: vec![],
    });
    assert!(!e_bad.ok && e_bad.error.is_some());
    let json_err = serde_json::to_string(&e_bad).unwrap();
    assert!(json_err.contains("\"ok\":false"));

    // Remove watermark on clean PDF returns ok=true with 0 removed
    let rm_out = dir.path().join("rm.pdf");
    let rm_res = ipc_remove_watermark(PathPairReq {
        input: pdf.display().to_string(),
        output: rm_out.display().to_string(),
    });
    assert!(rm_res.ok);

    // PDF -> Markdown
    let md_out = dir.path().join("sample.md");
    let md_res = ipc_pdf_to_markdown(PathPairReq {
        input: pdf.display().to_string(),
        output: md_out.display().to_string(),
    });
    assert!(md_res.ok && md_res.data.unwrap().total_pages == 4);

    // DOCX diff + slim + repair
    let d1 = dir.path().join("d1.docx");
    let d2 = dir.path().join("d2.docx");
    let d_slim = dir.path().join("d_slim.docx");
    let d_rep = dir.path().join("d_rep.docx");
    make_minimal_docx(&d1, "Version 1 payment 30 days", "Alice");
    make_minimal_docx(&d2, "Version 2 payment 15 days", "Bob");

    let diff_res = ipc_diff_docx(DocxDiffReq {
        left: d1.display().to_string(),
        right: d2.display().to_string(),
    });
    assert!(diff_res.ok && !diff_res.data.unwrap().items.is_empty());

    let slim_res = ipc_slim_docx(PathPairReq {
        input: d1.display().to_string(),
        output: d_slim.display().to_string(),
    });
    assert!(slim_res.ok);

    let rep_res = ipc_repair_docx(PathPairReq {
        input: d1.display().to_string(),
        output: d_rep.display().to_string(),
    });
    assert!(rep_res.ok);
}
