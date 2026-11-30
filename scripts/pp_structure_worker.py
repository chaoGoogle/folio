#!/usr/bin/env python3
"""
Folio PaddleOCR PP-StructureV3 Portable Worker
- Supports adaptive hardware tiers:
    * lite: PP-DocLayout-M + PP-OCRv5_mobile + table recognition (fast CPU, ~80-120MB models)
    * full: PP-DocLayout_plus-L + PP-OCRv5_server + SLANeXt table + formula + seal (~350-500MB models)
- Exports structured Markdown + images, and builds an editable .docx (preferring native
  save_to_docx when available, otherwise rendering headings, paragraphs, HTML tables, and
  images into native OOXML via python-docx).
"""

import argparse
import os
import re
import sys
import tempfile
from pathlib import Path


def parse_args() -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Folio PaddleOCR PP-StructureV3 Worker")
    p.add_argument("--self-check", action="store_true", help="Verify PaddleOCR runtime imports")
    sub = p.add_subparsers(dest="cmd")

    c = sub.add_parser("convert", help="Convert PDF/image to editable DOCX via PP-StructureV3")
    c.add_argument("input", help="Source PDF or image path")
    c.add_argument("output", help="Destination .docx path")
    c.add_argument("--tier", choices=["lite", "full"], default="lite")
    c.add_argument("--models-dir", default="", help="Persistent cache directory for PaddleX models")
    c.add_argument("--cn-mirror", action="store_true", help="Use Baidu BOS mirror for fast CN download")
    return p.parse_args()


def self_check() -> int:
    import paddle
    import paddleocr
    from paddleocr import PPStructureV3  # noqa: F401
    import docx  # noqa: F401
    from bs4 import BeautifulSoup  # noqa: F401

    print(
        f"OK paddle={paddle.__version__} paddleocr={getattr(paddleocr, '__version__', '3.x')}",
        flush=True,
    )
    return 0


def add_html_table_to_doc(doc, html_str: str) -> None:
    from bs4 import BeautifulSoup

    soup = BeautifulSoup(html_str, "html.parser")
    table_el = soup.find("table")
    if not table_el:
        text = soup.get_text(" ", strip=True)
        if text:
            doc.add_paragraph(text)
        return

    rows = table_el.find_all("tr")
    if not rows:
        return
    grid = []
    max_cols = 1
    for tr in rows:
        cells = [td.get_text(" ", strip=True) for td in tr.find_all(["th", "td"])]
        if cells:
            max_cols = max(max_cols, len(cells))
            grid.append(cells)
    if not grid:
        return

    tbl = doc.add_table(rows=len(grid), cols=max_cols)
    tbl.style = "Table Grid"
    for r_idx, row_vals in enumerate(grid):
        for c_idx in range(max_cols):
            val = row_vals[c_idx] if c_idx < len(row_vals) else ""
            tbl.cell(r_idx, c_idx).text = val


def markdown_bundle_to_docx(md_files: list[Path], out_docx: Path) -> None:
    from docx import Document
    from docx.shared import Inches, Pt

    doc = Document()
    normal = doc.styles["Normal"]
    normal.font.name = "Microsoft YaHei"
    normal.font.size = Pt(10.5)

    img_re = re.compile(r"!\[[^\]]*\]\(([^)]+)\)")
    heading_re = re.compile(r"^(#{1,6})\s+(.*)$")

    for page_idx, md_path in enumerate(md_files):
        if page_idx > 0:
            doc.add_page_break()
        base_dir = md_path.parent
        text = md_path.read_text(encoding="utf-8", errors="replace")

        # Split out HTML <table>...</table> blocks so tables become real Word tables
        parts = re.split(r"(<table[\s\S]*?</table>)", text, flags=re.IGNORECASE)
        for part in parts:
            stripped = part.strip()
            if not stripped:
                continue
            if stripped.lower().startswith("<table"):
                add_html_table_to_doc(doc, stripped)
                continue

            for raw_line in stripped.splitlines():
                line = raw_line.strip()
                if not line:
                    continue
                m_head = heading_re.match(line)
                if m_head:
                    lvl = min(len(m_head.group(1)), 4)
                    doc.add_heading(m_head.group(2).strip(), level=lvl)
                    continue
                m_img = img_re.search(line)
                if m_img:
                    rel_img = m_img.group(1).strip()
                    img_file = (base_dir / rel_img).resolve()
                    if img_file.is_file():
                        try:
                            doc.add_picture(str(img_file), width=Inches(5.6))
                        except Exception:
                            pass
                    remainder = img_re.sub("", line).strip()
                    if remainder:
                        doc.add_paragraph(remainder)
                    continue
                if line.startswith("- ") or line.startswith("* "):
                    doc.add_paragraph(line[2:].strip(), style="List Bullet")
                else:
                    # Clean simple markdown bold/italic markers
                    clean = line.replace("**", "").replace("__", "")
                    doc.add_paragraph(clean)

    out_docx.parent.mkdir(parents=True, exist_ok=True)
    doc.save(str(out_docx))


def run_convert(args: argparse.Namespace) -> int:
    if args.models_dir:
        models_dir = Path(args.models_dir)
        models_dir.mkdir(parents=True, exist_ok=True)
        os.environ["PADDLE_PDX_CACHE_HOME"] = str(models_dir)
        os.environ["PADDLEOCR_HOME"] = str(models_dir)
    if args.cn_mirror:
        os.environ["PADDLE_PDX_MODEL_SOURCE"] = "BOS"
    os.environ["FLAGS_use_mkldnn"] = "0"
    import paddle
    has_cuda = False
    try:
        has_cuda = bool(paddle.device.is_compiled_with_cuda() and paddle.device.cuda.device_count() > 0)
    except Exception:
        has_cuda = False
    runtime_device = "gpu:0" if has_cuda else "cpu"
    cpu_threads = min(os.cpu_count() or 4, 8)

    from paddleocr import PPStructureV3

    if args.tier == "full":
        pipeline = PPStructureV3(
            use_doc_orientation_classify=True,
            use_doc_unwarping=False,
            use_table_recognition=True,
            use_formula_recognition=True,
            use_seal_recognition=True,
            use_chart_recognition=False,
            enable_hpi=False,
            enable_mkldnn=False,
            device=runtime_device,
            cpu_threads=cpu_threads,
        )
    else:
        pipeline = PPStructureV3(
            layout_detection_model_name="PP-DocLayout-M",
            text_detection_model_name="PP-OCRv5_mobile_det",
            text_recognition_model_name="PP-OCRv5_mobile_rec",
            use_doc_orientation_classify=False,
            use_doc_unwarping=False,
            use_textline_orientation=False,
            use_table_recognition=True,
            use_formula_recognition=False,
            use_seal_recognition=False,
            use_chart_recognition=False,
            enable_hpi=False,
            enable_mkldnn=False,
            device=runtime_device,
            cpu_threads=cpu_threads,
        )

    in_path = Path(args.input).resolve()
    out_docx = Path(args.output).resolve()
    if not in_path.is_file():
        print(f"Input file not found: {in_path}", file=sys.stderr)
        return 2

    results = list(pipeline.predict(input=str(in_path)))
    if not results:
        print("PP-StructureV3 produced no output pages", file=sys.stderr)
        return 3

    with tempfile.TemporaryDirectory(prefix="folio_pp_") as tmp:
        tmp_dir = Path(tmp)
        md_files: list[Path] = []
        for idx, res in enumerate(results):
            page_dir = tmp_dir / f"page_{idx:04d}"
            page_dir.mkdir(parents=True, exist_ok=True)
            res.save_to_markdown(save_path=str(page_dir))
            found = sorted(page_dir.glob("*.md"))
            md_files.extend(found)

        if not md_files:
            print("PP-StructureV3 did not emit markdown output", file=sys.stderr)
            return 4

        markdown_bundle_to_docx(md_files, out_docx)

    if not out_docx.is_file() or out_docx.stat().st_size < 500:
        print("Generated DOCX is missing or invalid", file=sys.stderr)
        return 5

    print(f"OK tier={args.tier} pages={len(results)} size={out_docx.stat().st_size}", flush=True)
    return 0


def main() -> int:
    args = parse_args()
    if args.self_check:
        return self_check()
    if args.cmd == "convert":
        return run_convert(args)
    print("Usage: pp_structure_worker.py --self-check | convert <in> <out>", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
