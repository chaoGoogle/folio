use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "folio-cli", version, about = "Folio 轻笺 · 本地离线 Word/PDF 命令行引擎")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// 探测本机可用的格式转换引擎 (Word COM / WPS COM / LibreOffice)
    DetectEngines,
    /// 合并多个 PDF 文件
    PdfMerge {
        #[arg(short, long, required = true)]
        inputs: Vec<PathBuf>,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// 按页码范围拆分 PDF（例如 "1-3, 5"）
    PdfSplit {
        #[arg(short, long)]
        input: PathBuf,
        #[arg(short, long)]
        ranges: String,
        #[arg(short, long)]
        out_dir: PathBuf,
        #[arg(long, default_value = "split")]
        prefix: String,
    },
    /// 压缩优化 PDF 体积
    PdfCompress {
        #[arg(short, long)]
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// 为 PDF 批量添加文字水印
    PdfWatermark {
        #[arg(short, long)]
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(short, long)]
        text: String,
    },
    /// Word (.docx) 无损查找替换
    DocxReplace {
        #[arg(short, long)]
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        #[arg(long)]
        find: String,
        #[arg(long)]
        replace: String,
    },
    /// Word (.docx) 清理作者元数据与批注
    DocxClean {
        #[arg(short, long)]
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// 对比两份 Word (.docx) 文档差异
    DocxDiff {
        #[arg(long)]
        left: PathBuf,
        #[arg(long)]
        right: PathBuf,
    },
    /// PDF 转为 Markdown
    PdfToMd {
        #[arg(short, long)]
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// PDF 转为 Word (.docx)
    PdfToDocx {
        #[arg(short, long)]
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// OFD 转为 PDF
    OfdToPdf {
        #[arg(short, long)]
        input: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// 批量重命名预览
    BatchRenamePreview {
        #[arg(short, long, required = true)]
        files: Vec<PathBuf>,
        #[arg(long, default_value = "")]
        prefix: String,
        #[arg(long, default_value_t = 1)]
        start: usize,
        #[arg(long, default_value_t = 3)]
        pad: usize,
    },
}

/// 解析并分发执行 CLI 子命令。
fn run(cli: Cli) -> Result<String, String> {
    match cli.command {
        Commands::DetectEngines => {
            let engines = core_convert::detect_available_engines();
            serde_json::to_string_pretty(&engines).map_err(|e| e.to_string())
        }
        Commands::PdfMerge { inputs, output } => {
            let pages = core_pdf::merge_pdfs(&inputs, &output).map_err(|e| e.to_string())?;
            Ok(format!("已合并 {} 个 PDF，共 {} 页 -> {}", inputs.len(), pages, output.display()))
        }
        Commands::PdfSplit { input, ranges, out_dir, prefix } => {
            let parsed = core_pdf::parse_page_ranges(&ranges).map_err(|e| e.to_string())?;
            let files = core_pdf::split_pdf_by_ranges(&input, &parsed, &out_dir, &prefix)
                .map_err(|e| e.to_string())?;
            Ok(format!("已拆分输出 {} 个 PDF 文件至 {}", files.len(), out_dir.display()))
        }
        Commands::PdfCompress { input, output } => {
            let stats = core_pdf::compress_pdf(&input, &output).map_err(|e| e.to_string())?;
            Ok(format!(
                "压缩完成：{} B -> {} B（清理冗余对象 {} 个）",
                stats.original_bytes, stats.compressed_bytes, stats.pruned_objects
            ))
        }
        Commands::PdfWatermark { input, output, text } => {
            let opts = core_pdf::WatermarkOptions::new(text);
            let pages = core_pdf::add_text_watermark(&input, &output, &opts)
                .map_err(|e| e.to_string())?;
            Ok(format!("已为 {} 页添加水印 -> {}", pages, output.display()))
        }
        Commands::DocxReplace { input, output, find, replace } => {
            let opts = core_docx::ReplaceOptions {
                rules: vec![core_docx::ReplaceRule::literal(find, replace)],
                scope: core_docx::ReplaceScope::default(),
            };
            let report = core_docx::replace_in_docx(&input, &output, &opts)
                .map_err(|e| e.to_string())?;
            Ok(format!(
                "替换完成：共替换 {} 处 -> {}",
                report.total_replacements,
                output.display()
            ))
        }
        Commands::DocxClean { input, output } => {
            let report = core_docx::clean_docx_metadata(
                &input,
                &output,
                &core_docx::CleanMetadataOptions::default(),
            )
            .map_err(|e| e.to_string())?;
            Ok(format!(
                "脱敏完成：清理核心/应用属性 {} 处，移除批注文件={}、批注标记={} -> {}",
                report.scrubbed_core_fields + report.scrubbed_app_fields,
                report.removed_comment_files.len(),
                report.removed_comment_markers,
                output.display()
            ))
        }
        Commands::DocxDiff { left, right } => {
            let report = core_docx::diff_docx(&left, &right).map_err(|e| e.to_string())?;
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())
        }
        Commands::PdfToMd { input, output } => {
            let res = core_convert::pdf_to_markdown_file(
                &input,
                &output,
                &core_convert::PdfToMarkdownOptions::default(),
            )
            .map_err(|e| e.to_string())?;
            Ok(format!("已导出 Markdown（{} 页）-> {}", res.total_pages, output.display()))
        }
        Commands::PdfToDocx { input, output } => {
            let res = core_convert::pdf_to_docx(
                &input,
                &output,
                &core_convert::PdfToDocxOptions::default(),
            )
            .map_err(|e| e.to_string())?;
            Ok(format!("已导出 Word（{} 页）-> {}", res.page_count, output.display()))
        }
        Commands::OfdToPdf { input, output } => {
            let res = core_convert::ofd_to_pdf(
                &input,
                &output,
                &core_convert::OfdToPdfOptions::default(),
            )
            .map_err(|e| e.to_string())?;
            Ok(format!("OFD 转 PDF 完成（{} 页）-> {}", res.page_count, output.display()))
        }
        Commands::BatchRenamePreview { files, prefix, start, pad } => {
            let rule = core_batch::BatchRenameRule {
                prefix,
                start_index: start,
                index_digits: pad,
                index_position: if pad > 0 {
                    core_batch::IndexPosition::Suffix
                } else {
                    core_batch::IndexPosition::None
                },
                ..Default::default()
            };
            let preview = core_batch::preview_batch_rename(&files, &rule)
                .map_err(|e| e.to_string())?;
            serde_json::to_string_pretty(&preview).map_err(|e| e.to_string())
        }
    }
}

/// Folio CLI 命令行工具主入口。
fn main() {
    let cli = Cli::parse();
    match run(cli) {
        Ok(msg) => println!("{msg}"),
        Err(err) => {
            eprintln!("错误：{err}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{dictionary, Document, Object, Stream};
    use tempfile::tempdir;

    fn make_pdf(path: &std::path::Path, text: &str) {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
        });
        let content = format!("BT /F1 12 Tf 72 720 Td ({text}) Tj ET");
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font_id } },
            "Contents" => content_id,
        });
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => vec![page_id.into()],
                "Count" => 1,
            }),
        );
        let catalog_id = doc.add_object(dictionary! {
            "Type" => "Catalog",
            "Pages" => pages_id,
        });
        doc.trailer.set("Root", catalog_id);
        doc.save(path).unwrap();
    }

    #[test]
    fn test_cli_end_to_end_pdf_merge_and_convert() {
        let dir = tempdir().unwrap();
        let p1 = dir.path().join("a.pdf");
        let p2 = dir.path().join("b.pdf");
        let merged = dir.path().join("merged.pdf");
        let md_out = dir.path().join("out.md");
        make_pdf(&p1, "Hello Page One");
        make_pdf(&p2, "Hello Page Two");

        let msg = run(Cli {
            command: Commands::PdfMerge {
                inputs: vec![p1, p2],
                output: merged.clone(),
            },
        })
        .unwrap();
        assert!(msg.contains("共 2 页"));

        let md_msg = run(Cli {
            command: Commands::PdfToMd {
                input: merged,
                output: md_out.clone(),
            },
        })
        .unwrap();
        assert!(md_msg.contains("2 页"));
        let md = std::fs::read_to_string(md_out).unwrap();
        assert!(md.contains("Hello Page One") && md.contains("Hello Page Two"));

        let eng = run(Cli { command: Commands::DetectEngines }).unwrap();
        assert!(serde_json::from_str::<serde_json::Value>(&eng).unwrap().is_array());
    }
}
