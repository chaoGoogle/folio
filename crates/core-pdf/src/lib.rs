//! Pure-Rust PDF processing core (`crates/core-pdf`) for `local-doc-toolkit`.
//!
//! Zero external DLL / C runtime dependencies; compiles and passes tests out of the box
//! on Linux and Windows with stable Rust.

pub mod compress_stamp;
pub mod error;
pub mod images;
pub mod merge_split;
pub mod render;
pub mod text_watermark;
mod utils;

pub use compress_stamp::{compress_pdf, stamp_pdf, CompressStats, StampOptions, StampPages};
pub use error::{PdfError, Result};
pub use images::{images_to_pdf, ImagesToPdfOptions, PageSizeMode};
pub use render::{bind_pdfium, pdf_to_images, pdf_to_long_image, LongImageOptions, LongImageReport, PdfRenderOptions, RenderImageFormat};
pub use merge_split::{
    edit_pdf_pages, merge_pdfs, parse_page_ranges, split_pdf_by_ranges, split_pdf_every_n,
    PageEditOptions, PageRange, Rotation,
};
pub use text_watermark::{
    add_page_numbers, add_text_watermark, extract_text, remove_watermark_annotations,
    PageNumberOptions, PageNumberPosition, WatermarkOptions,
};

#[cfg(test)]
mod tests {
    use std::path::Path;

    use image::{ImageBuffer, Rgba};
    use lopdf::{dictionary, Document, Object, Stream};
    use tempfile::tempdir;

    use super::*;

    /// Dynamically create a real multi-page PDF with distinct text on each page.
    /// Optionally attaches a `/Subtype /Watermark` annotation to page 1 and an unreferenced
    /// orphaned object so watermark removal and compression can be tested end-to-end.
    fn create_sample_pdf(
        path: &Path,
        page_texts: &[&str],
        with_watermark_annot: bool,
        with_orphan_garbage: bool,
    ) {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });

        let mut kids = Vec::with_capacity(page_texts.len());
        for (idx, text) in page_texts.iter().enumerate() {
            // Deliberately keep content streams uncompressed so compress_pdf has work to do.
            let content_str = format!(
                "BT\n/F1 14 Tf\n72 720 Td\n({text}) Tj\nET\n",
                text = text
            );
            let content_id = doc.add_object(Stream::new(dictionary! {}, content_str.into_bytes()));

            let mut page_dict = dictionary! {
                "Type" => "Page",
                "Parent" => Object::Reference(pages_id),
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                "Resources" => dictionary! {
                    "Font" => dictionary! {
                        "F1" => Object::Reference(font_id),
                    },
                },
                "Contents" => Object::Reference(content_id),
            };

            if with_watermark_annot && idx == 0 {
                let wm_annot = doc.add_object(dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Watermark",
                    "Rect" => vec![100.into(), 300.into(), 400.into(), 400.into()],
                    "Contents" => Object::string_literal("DRAFT WATERMARK"),
                });
                let normal_annot = doc.add_object(dictionary! {
                    "Type" => "Annot",
                    "Subtype" => "Text",
                    "Rect" => vec![50.into(), 700.into(), 80.into(), 730.into()],
                    "Contents" => Object::string_literal("Regular reviewer note"),
                });
                page_dict.set(
                    "Annots",
                    Object::Array(vec![
                        Object::Reference(wm_annot),
                        Object::Reference(normal_annot),
                    ]),
                );
            }

            let page_id = doc.add_object(page_dict);
            kids.push(Object::Reference(page_id));
        }

        if with_orphan_garbage {
            // Unreferenced large stream that should be pruned by compress_pdf.
            let garbage = vec![b'A'; 16_384];
            let _orphan_id = doc.add_object(Stream::new(dictionary! {}, garbage));
        }

        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => page_texts.len() as i64,
            }),
        );

        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => Object::Reference(pages_id),
        });
        doc.trailer.set("Root", Object::Reference(catalog_id));
        doc.save(path).expect("failed to save sample PDF");
    }

    /// Dynamically create a real PNG image (with transparent border & colored stamp center).
    fn create_sample_png(path: &Path, width: u32, height: u32, color: [u8; 4]) {
        let mut img: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::new(width, height);
        for (x, y, pixel) in img.enumerate_pixels_mut() {
            if x < 4 || y < 4 || x >= width - 4 || y >= height - 4 {
                *pixel = Rgba([0, 0, 0, 0]);
            } else {
                *pixel = Rgba(color);
            }
        }
        img.save(path).expect("failed to save sample PNG");
    }

    #[test]
    fn test_merge_pdfs_preserves_page_order() {
        let dir = tempdir().unwrap();
        let pdf1 = dir.path().join("a.pdf");
        let pdf2 = dir.path().join("b.pdf");
        let merged = dir.path().join("merged.pdf");

        create_sample_pdf(&pdf1, &["Doc1-Page1", "Doc1-Page2"], false, false);
        create_sample_pdf(&pdf2, &["Doc2-Page1", "Doc2-Page2", "Doc2-Page3"], false, false);

        let total = merge_pdfs(&[&pdf1, &pdf2], &merged).unwrap();
        assert_eq!(total, 5);

        let reloaded = Document::load(&merged).unwrap();
        assert_eq!(reloaded.get_pages().len(), 5);

        let p1 = reloaded.extract_text(&[1]).unwrap();
        let p3 = reloaded.extract_text(&[3]).unwrap();
        let p5 = reloaded.extract_text(&[5]).unwrap();
        assert!(p1.contains("Doc1-Page1"));
        assert!(p3.contains("Doc2-Page1"));
        assert!(p5.contains("Doc2-Page3"));
    }

    #[test]
    fn test_split_pdf_by_ranges_and_every_n() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("five_pages.pdf");
        create_sample_pdf(
            &src,
            &["PageOne", "PageTwo", "PageThree", "PageFour", "PageFive"],
            false,
            false,
        );

        // split_pdf_by_ranges
        let range_out = dir.path().join("ranges");
        let ranges = parse_page_ranges("1-2, 4-5").unwrap();
        let files = split_pdf_by_ranges(&src, &ranges, &range_out, "part").unwrap();
        assert_eq!(files.len(), 2);

        let d1 = Document::load(&files[0]).unwrap();
        let d2 = Document::load(&files[1]).unwrap();
        assert_eq!(d1.get_pages().len(), 2);
        assert_eq!(d2.get_pages().len(), 2);
        assert!(d1.extract_text(&[1]).unwrap().contains("PageOne"));
        assert!(d2.extract_text(&[2]).unwrap().contains("PageFive"));

        // split_pdf_every_n
        let chunk_out = dir.path().join("chunks");
        let chunks = split_pdf_every_n(&src, 2, &chunk_out, "chunk").unwrap();
        assert_eq!(chunks.len(), 3);
        assert_eq!(Document::load(&chunks[0]).unwrap().get_pages().len(), 2);
        assert_eq!(Document::load(&chunks[1]).unwrap().get_pages().len(), 2);
        assert_eq!(Document::load(&chunks[2]).unwrap().get_pages().len(), 1);
    }

    #[test]
    fn test_edit_pdf_pages_rotate_and_delete() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("edit_src.pdf");
        let out = dir.path().join("edit_out.pdf");
        create_sample_pdf(&src, &["P1", "P2", "P3", "P4"], false, false);

        let opts = PageEditOptions {
            rotations: vec![
                (1, Rotation::Deg90),
                (3, Rotation::Deg180),
                (4, Rotation::Deg270),
            ],
            delete_pages: vec![2],
        };
        let remaining = edit_pdf_pages(&src, &out, &opts).unwrap();
        assert_eq!(remaining, 3);

        let reloaded = Document::load(&out).unwrap();
        let pages = reloaded.get_pages();
        assert_eq!(pages.len(), 3);

        let rot1 = reloaded
            .get_dictionary(pages[&1])
            .unwrap()
            .get(b"Rotate")
            .unwrap()
            .as_i64()
            .unwrap();
        let rot2 = reloaded
            .get_dictionary(pages[&2])
            .unwrap()
            .get(b"Rotate")
            .unwrap()
            .as_i64()
            .unwrap();
        let rot3 = reloaded
            .get_dictionary(pages[&3])
            .unwrap()
            .get(b"Rotate")
            .unwrap()
            .as_i64()
            .unwrap();

        assert_eq!(rot1, 90);
        assert_eq!(rot2, 180); // original page 3 shifted to page 2
        assert_eq!(rot3, 270); // original page 4 shifted to page 3
        assert!(reloaded.extract_text(&[2]).unwrap().contains("P3"));
    }

    #[test]
    fn test_images_to_pdf_a4_and_original() {
        let dir = tempdir().unwrap();
        let img1 = dir.path().join("img1.png");
        let img2 = dir.path().join("img2.png");
        create_sample_png(&img1, 200, 100, [220, 40, 40, 255]);
        create_sample_png(&img2, 120, 180, [40, 120, 220, 200]);

        // A4 mode
        let out_a4 = dir.path().join("imgs_a4.pdf");
        let count_a4 = images_to_pdf(&[&img1, &img2], &out_a4, &ImagesToPdfOptions::default()).unwrap();
        assert_eq!(count_a4, 2);
        let doc_a4 = Document::load(&out_a4).unwrap();
        assert_eq!(doc_a4.get_pages().len(), 2);

        // Original size mode
        let out_orig = dir.path().join("imgs_orig.pdf");
        let orig_opts = ImagesToPdfOptions {
            page_size: PageSizeMode::Original,
            margin_pt: 0.0,
        };
        let count_orig = images_to_pdf(&[&img1, &img2], &out_orig, &orig_opts).unwrap();
        assert_eq!(count_orig, 2);
        let doc_orig = Document::load(&out_orig).unwrap();
        let pages = doc_orig.get_pages();
        let mb1 = doc_orig
            .get_dictionary(pages[&1])
            .unwrap()
            .get(b"MediaBox")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(mb1[2].as_float().unwrap(), 200.0);
        assert_eq!(mb1[3].as_float().unwrap(), 100.0);
    }

    #[test]
    fn test_extract_text_watermark_remove_and_page_numbers() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("text_src.pdf");
        let wm_pdf = dir.path().join("watermarked.pdf");
        let cleaned_pdf = dir.path().join("cleaned.pdf");
        let numbered_pdf = dir.path().join("numbered.pdf");

        create_sample_pdf(&src, &["Hello Rust", "Second Page"], true, false);

        // Extract text
        let all_text = extract_text(&src, None).unwrap();
        assert!(all_text.contains("Hello Rust"));
        assert!(all_text.contains("Second Page"));

        let page2_only = extract_text(&src, Some(&[2])).unwrap();
        assert!(!page2_only.contains("Hello Rust"));
        assert!(page2_only.contains("Second Page"));

        // Add text watermark
        let wm_pages = add_text_watermark(&src, &wm_pdf, &WatermarkOptions::new("CONFIDENTIAL")).unwrap();
        assert_eq!(wm_pages, 2);
        let wm_text = extract_text(&wm_pdf, None).unwrap();
        assert!(wm_text.contains("CONFIDENTIAL"));

        // Remove watermark annotations + marked watermark blocks
        let removed = remove_watermark_annotations(&wm_pdf, &cleaned_pdf).unwrap();
        // 1 watermark annotation on page 1 + 2 marked watermark blocks = 3
        assert_eq!(removed, 3);
        let cleaned_doc = Document::load(&cleaned_pdf).unwrap();
        assert_eq!(cleaned_doc.get_pages().len(), 2);
        let cleaned_text = extract_text(&cleaned_pdf, None).unwrap();
        assert!(cleaned_text.contains("Hello Rust"));
        assert!(!cleaned_text.contains("CONFIDENTIAL"));

        // Ensure the regular Text annotation on page 1 was preserved
        let p1_id = cleaned_doc.get_pages()[&1];
        let annots = cleaned_doc
            .get_dictionary(p1_id)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(annots.len(), 1);

        // Add page numbers
        let pn_pages = add_page_numbers(&cleaned_pdf, &numbered_pdf, &PageNumberOptions::default()).unwrap();
        assert_eq!(pn_pages, 2);
        let numbered_text = extract_text(&numbered_pdf, None).unwrap();
        assert!(numbered_text.contains("1 / 2"));
        assert!(numbered_text.contains("2 / 2"));
    }

    #[test]
    fn test_compress_pdf_and_stamp_pdf() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("bloated.pdf");
        let compressed = dir.path().join("compressed.pdf");
        let stamp_img = dir.path().join("seal.png");
        let stamped = dir.path().join("stamped.pdf");

        create_sample_pdf(&src, &["Contract Page 1", "Contract Page 2"], false, true);
        create_sample_png(&stamp_img, 64, 64, [200, 20, 20, 180]);

        let stats = compress_pdf(&src, &compressed).unwrap();
        assert!(stats.pruned_objects >= 1);
        assert!(stats.compressed_bytes < stats.original_bytes);
        let reloaded_comp = Document::load(&compressed).unwrap();
        assert_eq!(reloaded_comp.get_pages().len(), 2);

        let stamp_opts = StampOptions {
            pages: StampPages::Specific(vec![2]),
            x_pt: 400.0,
            y_pt: 80.0,
            width_pt: 90.0,
            height_pt: None,
            opacity: 0.9,
        };
        let stamped_count = stamp_pdf(&compressed, &stamp_img, &stamped, &stamp_opts).unwrap();
        assert_eq!(stamped_count, 1);

        let reloaded_stamped = Document::load(&stamped).unwrap();
        assert_eq!(reloaded_stamped.get_pages().len(), 2);
        let p2_id = reloaded_stamped.get_pages()[&2];
        let xobjs = reloaded_stamped
            .get_dictionary(p2_id)
            .unwrap()
            .get(b"Resources")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"XObject")
            .unwrap()
            .as_dict()
            .unwrap();
        assert!(xobjs.has(b"Im_STAMP"));
    }

    #[test]
    fn test_edge_cases_and_invalid_inputs() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("edge.pdf");
        let out = dir.path().join("out.pdf");
        let img = dir.path().join("seal.png");
        create_sample_pdf(&src, &["OnlyPage1", "OnlyPage2"], false, false);
        create_sample_png(&img, 32, 32, [10, 20, 30, 255]);

        // Empty merge list
        let empty_paths: Vec<&Path> = vec![];
        assert!(matches!(
            merge_pdfs(&empty_paths, &out),
            Err(PdfError::EmptyInput(_))
        ));

        // Empty image list
        assert!(matches!(
            images_to_pdf(&empty_paths, &out, &ImagesToPdfOptions::default()),
            Err(PdfError::EmptyInput(_))
        ));

        // Empty split ranges
        assert!(matches!(
            split_pdf_by_ranges(&src, &[], dir.path(), "x"),
            Err(PdfError::EmptyInput(_))
        ));

        // Out-of-bounds page range
        let oob_range = PageRange::new(1, 5).unwrap();
        assert!(matches!(
            split_pdf_by_ranges(&src, &[oob_range], dir.path(), "x"),
            Err(PdfError::InvalidPageNumber {
                page: 5,
                max_pages: 2
            })
        ));

        // split_pdf_every_n with n == 0
        assert!(matches!(
            split_pdf_every_n(&src, 0, dir.path(), "x"),
            Err(PdfError::InvalidParameter(_))
        ));

        // Invalid rotation angle
        assert!(matches!(
            Rotation::try_from(45),
            Err(PdfError::InvalidRotation(45))
        ));

        // Out-of-bounds edit page number
        let bad_edit = PageEditOptions {
            rotations: vec![(9, Rotation::Deg90)],
            delete_pages: vec![],
        };
        assert!(matches!(
            edit_pdf_pages(&src, &out, &bad_edit),
            Err(PdfError::InvalidPageNumber {
                page: 9,
                max_pages: 2
            })
        ));

        // Deleting all pages
        let del_all = PageEditOptions {
            rotations: vec![],
            delete_pages: vec![1, 2],
        };
        assert!(matches!(
            edit_pdf_pages(&src, &out, &del_all),
            Err(PdfError::InvalidParameter(_))
        ));

        // Out-of-bounds extract_text page
        assert!(matches!(
            extract_text(&src, Some(&[3])),
            Err(PdfError::InvalidPageNumber {
                page: 3,
                max_pages: 2
            })
        ));

        // Out-of-bounds stamp page
        let bad_stamp = StampOptions {
            pages: StampPages::Specific(vec![4]),
            ..StampOptions::default()
        };
        assert!(matches!(
            stamp_pdf(&src, &img, &out, &bad_stamp),
            Err(PdfError::InvalidPageNumber {
                page: 4,
                max_pages: 2
            })
        ));

        // Empty watermark text
        assert!(matches!(
            add_text_watermark(&src, &out, &WatermarkOptions::new("   ")),
            Err(PdfError::InvalidParameter(_))
        ));
    }
}
