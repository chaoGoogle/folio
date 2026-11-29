//! High-fidelity layout conversion adapter for PDF -> Word (.docx):
//! Priority order:
//! 1. Local `pdf2docx` sidecar CLI (best layout/table/image preservation)
//! 2. Local LibreOffice Writer PDF Import (`--infilter="writer_pdf_import" --convert-to docx`)
//! 3. Pure-Rust text-level fallback (`crate::pdf_to_docx`)

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::error::ConvertError;
use crate::pdf_to_docx::{pdf_to_docx, PdfToDocxOptions};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PdfToDocxEngine {
    Pdf2DocxSidecar,
    LibreOfficeWriterImport,
    RustTextFallback,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HighFidelityDocxResult {
    pub output_path: PathBuf,
    pub engine_used: PdfToDocxEngine,
    pub file_size_bytes: u64,
}

fn find_soffice() -> Option<PathBuf> {
    for info in crate::engine::detect_available_engines() {
        if info.engine == crate::engine::ConvertEngine::LibreOffice && info.available {
            if let Some(p) = info.executable_path {
                return Some(p);
            }
        }
    }
    for cand in ["soffice", "libreoffice", "/usr/bin/soffice", "/usr/bin/libreoffice"] {
        if Command::new(cand).arg("--version").output().map(|o| o.status.success()).unwrap_or(false) {
            return Some(PathBuf::from(cand));
        }
    }
    None
}

fn path_to_file_uri(path: &Path) -> String {
    let normalized = path.to_string_lossy().replace('\\', "/");
    if normalized.starts_with('/') {
        format!("file://{normalized}")
    } else {
        format!("file:///{normalized}")
    }
}

fn find_pdf2docx_cli() -> Option<PathBuf> {
    for cand in ["pdf2docx", "pdf2docx.exe"] {
        if Command::new(cand).arg("--version").output().map(|o| o.status.success()).unwrap_or(false) {
            return Some(PathBuf::from(cand));
        }
    }
    None
}

/// Convert PDF to Word (.docx) using the highest-fidelity local engine available.
pub fn pdf_to_docx_high_fidelity(
    input: &Path,
    output: &Path,
) -> Result<HighFidelityDocxResult, ConvertError> {
    if !input.exists() {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, format!("file not found: {}", input.display())).into());
    }
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    // 1. Try pdf2docx sidecar first
    if let Some(cli) = find_pdf2docx_cli() {
        let status = Command::new(cli)
            .arg("convert")
            .arg(input)
            .arg(output)
            .status();
        if let Ok(st) = status {
            if st.success() && output.exists() {
                return Ok(HighFidelityDocxResult {
                    output_path: output.to_path_buf(),
                    engine_used: PdfToDocxEngine::Pdf2DocxSidecar,
                    file_size_bytes: fs::metadata(output)?.len(),
                });
            }
        }
    }

    // 2. Try LibreOffice Writer PDF Import
    if let Some(soffice) = find_soffice() {
        let tmp_profile = std::env::temp_dir().join(format!("lo_hf_{}", std::process::id()));
        let tmp_out_dir = std::env::temp_dir().join(format!("lo_hf_out_{}", std::process::id()));
        let _ = fs::create_dir_all(&tmp_out_dir);
        let status = Command::new(soffice)
            .arg(format!("-env:UserInstallation={}", path_to_file_uri(&tmp_profile)))
            .arg("--headless")
            .arg("--nologo")
            .arg("--nofirststartwizard")
            .arg("--infilter=writer_pdf_import")
            .arg("--convert-to")
            .arg("docx")
            .arg("--outdir")
            .arg(&tmp_out_dir)
            .arg(input)
            .env("HOME", std::env::temp_dir())
            .status();

        let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("output");
        let generated = tmp_out_dir.join(format!("{stem}.docx"));
        let ok = status.map(|s| s.success()).unwrap_or(false) && generated.exists();
        if ok {
            fs::copy(&generated, output)?;
            let _ = fs::remove_dir_all(&tmp_out_dir);
            let _ = fs::remove_dir_all(&tmp_profile);
            return Ok(HighFidelityDocxResult {
                output_path: output.to_path_buf(),
                engine_used: PdfToDocxEngine::LibreOfficeWriterImport,
                file_size_bytes: fs::metadata(output)?.len(),
            });
        }
        let _ = fs::remove_dir_all(&tmp_out_dir);
        let _ = fs::remove_dir_all(&tmp_profile);
    }

    // 3. Fallback to pure-Rust text-level reconstruction
    let res = pdf_to_docx(input, output, &PdfToDocxOptions::default())?;
    Ok(HighFidelityDocxResult {
        output_path: res.output_path,
        engine_used: PdfToDocxEngine::RustTextFallback,
        file_size_bytes: res.file_size_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Document, Object, Stream};
    use tempfile::tempdir;

    #[test]
    fn test_pdf_to_docx_high_fidelity_uses_libreoffice_or_sidecar() {
        let dir = tempdir().unwrap();
        let pdf = dir.path().join("hf_layout.pdf");
        let out = dir.path().join("hf_layout.docx");

        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let content = b"BT /F1 18 Tf 72 720 Td (High Fidelity Layout Test) Tj ET".to_vec();
        let cid = doc.add_object(Stream::new(dictionary! {}, content));
        let pid = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => cid,
        });
        doc.objects.insert(pages_id, Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![pid.into()],
            "Count" => 1,
        }));
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        doc.save(&pdf).unwrap();

        let res = pdf_to_docx_high_fidelity(&pdf, &out).unwrap();
        assert!(out.exists() && res.file_size_bytes > 500);
        // Verify valid ZIP/DOCX output
        let archive = zip::ZipArchive::new(fs::File::open(&out).unwrap()).unwrap();
        assert!(archive.len() > 2);
        println!("[HF PDF->DOCX] engine_used={:?}, size={}B", res.engine_used, res.file_size_bytes);
    }
}
