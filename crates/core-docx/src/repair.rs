use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;

use flate2::read::DeflateDecoder;
use quick_xml::events::Event;
use quick_xml::Reader;
use regex::Regex;
use serde::{Deserialize, Serialize};
use zip::ZipArchive;

use crate::error::{DocxError, Result};
use crate::xml_utils::{local_name, xml_escape, DocxArchive};

/// Summary report returned by `repair_docx`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepairReport {
    pub salvaged_paragraphs: usize,
    pub salvaged_images: usize,
    pub used_raw_recovery: bool,
    pub warnings: Vec<String>,
}

struct SalvagedImage {
    ext: String,
    bytes: Vec<u8>,
    width: u32,
    height: u32,
}

/// Attempts to salvage readable text and embedded images from a corrupted or truncated `.docx`
/// file (damaged ZIP central directory, truncated XML, etc.) and rebuilds a clean, valid `.docx`.
/// 修复 `docx`（所属模块：`repair`）。
pub fn repair_docx(input: &Path, output: &Path) -> Result<RepairReport> {
    if !input.exists() {
        return Err(DocxError::FileNotFound(input.to_path_buf()));
    }
    let raw_bytes = fs::read(input)?;
    if raw_bytes.is_empty() {
        return Err(DocxError::InvalidDocx(
            "input file is empty and cannot be repaired".to_string(),
        ));
    }

    let mut paragraphs: Vec<String> = Vec::new();
    let mut images: Vec<SalvagedImage> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut used_raw_recovery = false;

    // Strategy 1: Standard ZIP reader (handles valid ZIP with broken/malformed XML)
    match ZipArchive::new(Cursor::new(&raw_bytes)) {
        Ok(mut archive) => {
            for i in 0..archive.len() {
                match archive.by_index(i) {
                    Ok(mut file) => {
                        let name = file.name().map(|n| n.into_owned()).unwrap_or_default();
                        let mut data = Vec::new();
                        if file.read_to_end(&mut data).is_err() {
                            warnings.push(format!("failed to decompress ZIP entry '{name}'"));
                            continue;
                        }
                        if name == "word/document.xml" {
                            let salvaged = salvage_paragraphs_from_xml(&data, &mut warnings);
                            paragraphs.extend(salvaged);
                        } else if name.starts_with("word/media/") {
                            if let Some(img) = try_validate_image(&data, &name) {
                                images.push(img);
                            }
                        }
                    }
                    Err(e) => warnings.push(format!("skipped unreadable ZIP entry #{i}: {e}")),
                }
            }
        }
        Err(zip_err) => {
            // Strategy 2: Raw local-file-header scanning for corrupted/truncated ZIPs
            used_raw_recovery = true;
            warnings.push(format!(
                "ZIP central directory unreadable ({zip_err}); using raw local-header recovery"
            ));
            let recovered_entries = scan_zip_local_headers(&raw_bytes, &mut warnings);
            for (name, data) in recovered_entries {
                if name == "word/document.xml" || name.ends_with("document.xml") {
                    let salvaged = salvage_paragraphs_from_xml(&data, &mut warnings);
                    paragraphs.extend(salvaged);
                } else if name.starts_with("word/media/") {
                    if let Some(img) = try_validate_image(&data, &name) {
                        images.push(img);
                    }
                }
            }
        }
    }

    // Strategy 3: Last-resort raw signature scan if text/images are still empty
    if paragraphs.is_empty() {
        let raw_text = String::from_utf8_lossy(&raw_bytes);
        let fallback = regex_salvage_wt_text(&raw_text);
        if !fallback.is_empty() {
            used_raw_recovery = true;
            warnings.push("recovered text using raw <w:t> byte scan".to_string());
            paragraphs.extend(fallback);
        }
    }
    if images.is_empty() {
        let raw_imgs = scan_raw_image_signatures(&raw_bytes);
        if !raw_imgs.is_empty() {
            used_raw_recovery = true;
            warnings.push(format!(
                "recovered {} image(s) using raw PNG/JPEG signature scan",
                raw_imgs.len()
            ));
            images.extend(raw_imgs);
        }
    }

    if paragraphs.is_empty() && images.is_empty() {
        return Err(DocxError::InvalidDocx(
            "unable to salvage any text or images from corrupted file".to_string(),
        ));
    }

    let rebuilt = build_clean_docx(&paragraphs, &images);
    rebuilt.write_to_path(output)?;

    Ok(RepairReport {
        salvaged_paragraphs: paragraphs.len(),
        salvaged_images: images.len(),
        used_raw_recovery,
        warnings,
    })
}

/// 执行 `salvage paragraphs from xml` 内部处理逻辑（所属模块：`repair`）。
fn salvage_paragraphs_from_xml(xml: &[u8], warnings: &mut Vec<String>) -> Vec<String> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;

    let mut buf = Vec::new();
    let mut paragraphs = Vec::new();
    let mut current_p: Option<String> = None;
    let mut in_t = false;
    let mut hit_error = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => match local_name(e.name().as_ref()) {
                b"p" => {
                    if let Some(prev) = current_p.take() {
                        if !prev.is_empty() {
                            paragraphs.push(prev);
                        }
                    }
                    current_p = Some(String::new());
                }
                b"t" => {
                    if current_p.is_none() {
                        current_p = Some(String::new());
                    }
                    in_t = true;
                }
                _ => {}
            },
            Ok(Event::Text(ref e)) if in_t => {
                if let Some(ref mut p) = current_p {
                    if let Ok(text) = e.xml_content(quick_xml::XmlVersion::Implicit1_0) {
                        p.push_str(&text);
                    } else {
                        p.push_str(&String::from_utf8_lossy(e.as_ref()));
                    }
                }
            }
            Ok(Event::End(ref e)) => match local_name(e.name().as_ref()) {
                b"t" => in_t = false,
                b"p" => {
                    if let Some(p) = current_p.take() {
                        if !p.is_empty() {
                            paragraphs.push(p);
                        }
                    }
                    in_t = false;
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(e) => {
                warnings.push(format!("XML parse error during salvage: {e}"));
                hit_error = true;
                break;
            }
            _ => {}
        }
        buf.clear();
    }

    if let Some(p) = current_p.take() {
        if !p.is_empty() {
            paragraphs.push(p);
        }
    }

    if hit_error && paragraphs.is_empty() {
        let lossy = String::from_utf8_lossy(xml);
        paragraphs.extend(regex_salvage_wt_text(&lossy));
    }

    paragraphs
}

/// 执行 `regex salvage wt text` 内部处理逻辑（所属模块：`repair`）。
fn regex_salvage_wt_text(input: &str) -> Vec<String> {
    let re = Regex::new(r"<w:t(?:\s+[^>]*)?>([^<]+)</w:t>").expect("valid regex");
    re.captures_iter(input)
        .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
        .filter(|s| !s.trim().is_empty())
        .collect()
}

/// Scans raw bytes for ZIP Local File Header signatures (`PK\x03\x04`) and attempts
/// to decompress each entry independently of the Central Directory.
/// 执行 `scan zip local headers` 内部处理逻辑（所属模块：`repair`）。
fn scan_zip_local_headers(raw: &[u8], warnings: &mut Vec<String>) -> Vec<(String, Vec<u8>)> {
    const LFH_SIG: &[u8] = b"PK\x03\x04";
    let mut results = Vec::new();
    let mut pos = 0;

    while pos + 30 <= raw.len() {
        let Some(rel) = raw[pos..].windows(4).position(|w| w == LFH_SIG) else {
            break;
        };
        let header_start = pos + rel;
        if header_start + 30 > raw.len() {
            break;
        }

        let method = u16::from_le_bytes([raw[header_start + 8], raw[header_start + 9]]);
        let comp_size = u32::from_le_bytes([
            raw[header_start + 18],
            raw[header_start + 19],
            raw[header_start + 20],
            raw[header_start + 21],
        ]) as usize;
        let name_len =
            u16::from_le_bytes([raw[header_start + 26], raw[header_start + 27]]) as usize;
        let extra_len =
            u16::from_le_bytes([raw[header_start + 28], raw[header_start + 29]]) as usize;

        let name_start = header_start + 30;
        let data_start = name_start + name_len + extra_len;
        if data_start > raw.len() {
            pos = header_start + 4;
            continue;
        }

        let name = String::from_utf8_lossy(&raw[name_start..name_start + name_len]).into_owned();

        if method == 0 {
            // Stored
            let end = if comp_size > 0 && data_start + comp_size <= raw.len() {
                data_start + comp_size
            } else {
                raw.len()
            };
            results.push((name, raw[data_start..end].to_vec()));
            pos = end.max(header_start + 4);
        } else if method == 8 {
            // Deflate: DeflateDecoder stops at deflate EOF even if comp_size == 0 or truncated
            let mut decoder = DeflateDecoder::new(&raw[data_start..]);
            let mut out = Vec::new();
            match decoder.read_to_end(&mut out) {
                Ok(_) if !out.is_empty() => {
                    results.push((name, out));
                }
                Err(_) if !out.is_empty() => {
                    warnings.push(format!("partially salvaged deflated entry '{name}'"));
                    results.push((name, out));
                }
                _ => {}
            }
            pos = if comp_size > 0 && data_start + comp_size <= raw.len() {
                data_start + comp_size
            } else {
                data_start
            };
        } else {
            pos = header_start + 4;
        }
    }

    results
}

/// 执行 `try validate image` 内部处理逻辑（所属模块：`repair`）。
fn try_validate_image(data: &[u8], name: &str) -> Option<SalvagedImage> {
    let img = image::load_from_memory(data).ok()?;
    let ext = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("png")
        .to_ascii_lowercase();
    // 扩展名来自待修复文档的 ZIP 条目名，会被直接拼进 OOXML 属性。
    // 限制为纯字母数字，避免 `Extension="..."` / `Target="..."` 属性注入。
    if ext.is_empty() || !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some(SalvagedImage {
        ext,
        bytes: data.to_vec(),
        width: img.width(),
        height: img.height(),
    })
}

/// 执行 `scan raw image signatures` 内部处理逻辑（所属模块：`repair`）。
fn scan_raw_image_signatures(raw: &[u8]) -> Vec<SalvagedImage> {
    let mut found = Vec::new();
    const PNG_SIG: &[u8] = b"\x89PNG\r\n\x1a\n";
    const PNG_IEND: &[u8] = b"IEND";

    let mut pos = 0;
    while pos + PNG_SIG.len() < raw.len() {
        if let Some(rel) = raw[pos..].windows(PNG_SIG.len()).position(|w| w == PNG_SIG) {
            let start = pos + rel;
            if let Some(iend_rel) = raw[start..].windows(PNG_IEND.len()).position(|w| w == PNG_IEND) {
                let end = (start + iend_rel + 8).min(raw.len());
                if let Some(img) = try_validate_image(&raw[start..end], "salvaged.png") {
                    found.push(img);
                    pos = end;
                    continue;
                }
            }
            pos = start + PNG_SIG.len();
        } else {
            break;
        }
    }
    found
}

/// Builds a fresh, standards-compliant `.docx` archive containing salvaged paragraphs and images.
/// 构建 `clean docx`（所属模块：`repair`）。
fn build_clean_docx(paragraphs: &[String], images: &[SalvagedImage]) -> DocxArchive {
    let mut archive = DocxArchive::new();

    let mut ct_defaults = String::from(
        r#"<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>"#,
    );
    ct_defaults.push_str(r#"<Default Extension="xml" ContentType="application/xml"/>"#);
    let mut seen_exts = std::collections::HashSet::new();
    for img in images {
        if seen_exts.insert(img.ext.clone()) {
            let mime = match img.ext.as_str() {
                "jpg" | "jpeg" => "image/jpeg",
                "gif" => "image/gif",
                "bmp" => "image/bmp",
                "webp" => "image/webp",
                _ => "image/png",
            };
            ct_defaults.push_str(&format!(
                r#"<Default Extension="{}" ContentType="{}"/>"#,
                img.ext, mime
            ));
        }
    }

    let content_types = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">{ct_defaults}<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#
    );
    archive.set("[Content_Types].xml", content_types.into_bytes());

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#;
    archive.set("_rels/.rels", root_rels.as_bytes().to_vec());

    let mut doc_rels_inner = String::new();
    let mut body_xml = String::new();

    for para in paragraphs {
        let escaped = xml_escape(para);
        body_xml.push_str(&format!(
            r#"<w:p><w:r><w:t xml:space="preserve">{escaped}</w:t></w:r></w:p>"#
        ));
    }

    for (idx, img) in images.iter().enumerate() {
        let num = idx + 1;
        let rid = format!("rId{num}");
        let media_name = format!("media/salvaged_{num}.{}", img.ext);
        archive.set(format!("word/{media_name}"), img.bytes.clone());
        doc_rels_inner.push_str(&format!(
            r#"<Relationship Id="{rid}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="{media_name}"/>"#
        ));

        let max_dim = 600.0f64;
        let w = (img.width.max(1)) as f64;
        let h = (img.height.max(1)) as f64;
        let scale = (max_dim / w).min(max_dim / h).min(1.0);
        let cx = ((w * scale).round() as u64).max(1) * 9525;
        let cy = ((h * scale).round() as u64).max(1) * 9525;
        body_xml.push_str(&format!(
            r#"<w:p><w:r><w:drawing><wp:inline xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"><wp:extent cx="{cx}" cy="{cy}"/><wp:docPr id="{num}" name="Salvaged {num}"/><a:graphic xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:nvPicPr><pic:cNvPr id="{num}" name="salvaged_{num}.{ext}"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="{rid}"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>"#,
            ext = img.ext
        ));
    }

    let doc_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{doc_rels_inner}</Relationships>"#
    );
    archive.set("word/_rels/document.xml.rels", doc_rels.into_bytes());

    let document_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><w:body>{body_xml}<w:sectPr/></w:body></w:document>"#
    );
    archive.set("word/document.xml", document_xml.into_bytes());

    archive
}
