#!/usr/bin/env python3
"""Standalone MuPDF + pdf2docx (MIT) multi-tool engine bundled as folio-pdf2docx.exe.

Subcommands:
  --version                                  Print engine version
  convert   <in.pdf> <out.docx>              High-fidelity PDF -> Word (.docx)
  compress  <in.pdf> <out.pdf>               Deep MuPDF PDF compression (subset fonts + image recompress + GC)
  to-md     <in.pdf> <out.md>                Structured PDF -> Markdown (headings + tables + CJK text)
  to-images <in.pdf> <out_dir> [dpi] [fmt]   High-DPI PDF -> PNG/JPG/WebP page images
"""
import multiprocessing
import shutil
import sys
import traceback
from pathlib import Path


def _force_utf8_stdio() -> None:
    for stream in (sys.stdout, sys.stderr):
        try:
            if hasattr(stream, "reconfigure"):
                stream.reconfigure(encoding="utf-8", errors="replace")
        except Exception:
            pass


def cmd_convert(src: Path, dst: Path) -> int:
    dst.parent.mkdir(parents=True, exist_ok=True)
    from pdf2docx import Converter

    cv = Converter(str(src))
    try:
        cv.convert(str(dst), start=0, end=None, multi_processing=False)
    finally:
        cv.close()

    if not dst.is_file() or dst.stat().st_size < 500:
        print("Conversion produced empty or missing DOCX", file=sys.stderr)
        return 1
    return 0


def cmd_compress(src: Path, dst: Path) -> int:
    import fitz

    dst.parent.mkdir(parents=True, exist_ok=True)
    doc = fitz.open(str(src))
    try:
        try:
            doc.subset_fonts()
        except Exception:
            pass

        # Downscale & JPEG-recompress large opaque images (>1600px or >80KB) safely
        seen_xrefs = set()
        for page in doc:
            for info in page.get_images(full=True):
                xref = info[0]
                smask = info[1]
                if xref in seen_xrefs or smask != 0:
                    continue
                seen_xrefs.add(xref)
                try:
                    base = doc.extract_image(xref)
                    if not base:
                        continue
                    w, h = base.get("width", 0), base.get("height", 0)
                    raw_bytes = base.get("image", b"")
                    if len(raw_bytes) < 24 * 1024 or w < 64 or h < 64:
                        continue
                    pix = fitz.Pixmap(doc, xref)
                    if pix.alpha or pix.n > 4:
                        continue
                    if pix.colorspace and pix.colorspace.n > 3:
                        pix = fitz.Pixmap(fitz.csRGB, pix)
                    if max(w, h) > 1600:
                        scale = 1600.0 / float(max(w, h))
                        from PIL import Image
                        import io
                        im = Image.open(io.BytesIO(raw_bytes)).convert("RGB")
                        im.thumbnail((1600, 1600))
                        buf = io.BytesIO()
                        im.save(buf, format="JPEG", quality=75, optimize=True)
                        new_bytes = buf.getvalue()
                    else:
                        new_bytes = pix.tobytes("jpeg", jpg_quality=75)
                    if len(new_bytes) + 2048 < len(raw_bytes):
                        page.replace_image(xref, stream=new_bytes)
                except Exception:
                    continue

        doc.save(
            str(dst),
            garbage=4,
            deflate=True,
            clean=True,
            deflate_images=True,
            deflate_fonts=True,
        )
    finally:
        doc.close()

    # Never inflate an already maximally-compressed PDF
    if dst.is_file() and src.is_file() and dst.stat().st_size > src.stat().st_size and src.resolve() != dst.resolve():
        shutil.copy2(src, dst)
    return 0


def cmd_to_md(src: Path, dst: Path) -> int:
    import fitz

    dst.parent.mkdir(parents=True, exist_ok=True)
    doc = fitz.open(str(src))
    parts = []
    try:
        # Compute median font size across document for heading inference
        sizes = []
        for page in doc:
            d = page.get_text("dict")
            for b in d.get("blocks", []):
                if b.get("type") != 0:
                    continue
                for line in b.get("lines", []):
                    for sp in line.get("spans", []):
                        if sp.get("text", "").strip():
                            sizes.append(float(sp.get("size", 11.0)))
        sizes.sort()
        median_sz = sizes[len(sizes) // 2] if sizes else 11.0

        for idx, page in enumerate(doc, 1):
            page_lines = [f"## Page {idx}", ""]

            # Extract tables via MuPDF find_tables if available
            table_bboxes = []
            try:
                tf = page.find_tables()
                for tbl in getattr(tf, "tables", []):
                    rows = tbl.extract()
                    if rows and len(rows) >= 2 and len(rows[0]) >= 2:
                        table_bboxes.append(fitz.Rect(tbl.bbox))
                        header = [str(c or "").replace("\n", " ").strip() for c in rows[0]]
                        md_tbl = [
                            "| " + " | ".join(header) + " |",
                            "| " + " | ".join(["---"] * len(header)) + " |",
                        ]
                        for r in rows[1:]:
                            cells = [str(c or "").replace("\n", " ").strip() for c in r]
                            while len(cells) < len(header):
                                cells.append("")
                            md_tbl.append("| " + " | ".join(cells[: len(header)]) + " |")
                        page_lines.append("\n".join(md_tbl))
                        page_lines.append("")
            except Exception:
                pass

            d = page.get_text("dict")
            for b in d.get("blocks", []):
                if b.get("type") != 0:
                    continue
                brect = fitz.Rect(b["bbox"])
                if any(brect.intersects(tb) for tb in table_bboxes):
                    continue
                text_chunks = []
                max_sz = 0.0
                for line in b.get("lines", []):
                    ltxt = "".join(sp.get("text", "") for sp in line.get("spans", [])).strip()
                    if ltxt:
                        text_chunks.append(ltxt)
                        for sp in line.get("spans", []):
                            max_sz = max(max_sz, float(sp.get("size", 0.0)))
                para = " ".join(text_chunks).strip()
                if not para:
                    continue
                if max_sz >= median_sz * 1.45 and max_sz >= 15.0:
                    page_lines.append(f"# {para}")
                elif max_sz >= median_sz * 1.22 and max_sz >= 13.0:
                    page_lines.append(f"### {para}")
                else:
                    page_lines.append(para)
                page_lines.append("")

            parts.append("\n".join(page_lines).strip())
    finally:
        doc.close()

    md_out = "\n\n---\n\n".join(parts) + "\n"
    dst.write_text(md_out, encoding="utf-8")
    return 0


def cmd_to_images(src: Path, out_dir: Path, dpi: int, fmt: str) -> int:
    import fitz

    out_dir.mkdir(parents=True, exist_ok=True)
    ext = fmt.lower()
    if ext not in ("png", "jpg", "jpeg", "webp"):
        ext = "png"
    stem = src.stem
    doc = fitz.open(str(src))
    try:
        for i, page in enumerate(doc, 1):
            pix = page.get_pixmap(dpi=max(72, min(600, dpi)))
            out_path = out_dir / f"{stem}_page_{i:03d}.{ext}"
            if ext in ("jpg", "jpeg"):
                pix.save(str(out_path))
            elif ext == "webp":
                from PIL import Image
                import io
                im = Image.open(io.BytesIO(pix.tobytes("png")))
                im.save(str(out_path), format="WEBP", quality=85)
            else:
                pix.save(str(out_path))
    finally:
        doc.close()
    return 0


def main() -> int:
    multiprocessing.freeze_support()
    _force_utf8_stdio()

    if len(sys.argv) >= 2 and sys.argv[1] in ("--version", "-V"):
        import pdf2docx
        import fitz
        print(f"folio-pdf2docx {getattr(pdf2docx, '__version__', '0.5.8')} (PyMuPDF {fitz.VersionBind})")
        return 0

    args = sys.argv[1:]
    if not args:
        print("Usage: folio-pdf2docx <convert|compress|to-md|to-images> ...", file=sys.stderr)
        return 2

    sub = args[0]
    rest = args[1:]
    if sub not in ("convert", "compress", "to-md", "to-images"):
        sub = "convert"
        rest = args

    if len(rest) < 2:
        print(f"Usage: folio-pdf2docx {sub} <input.pdf> <output>", file=sys.stderr)
        return 2

    src = Path(rest[0])
    dst = Path(rest[1])
    if not src.is_file():
        print(f"Input PDF not found: {src}", file=sys.stderr)
        return 1

    try:
        if sub == "convert":
            return cmd_convert(src, dst)
        if sub == "compress":
            return cmd_compress(src, dst)
        if sub == "to-md":
            return cmd_to_md(src, dst)
        if sub == "to-images":
            dpi = int(rest[2]) if len(rest) >= 3 else 150
            fmt = rest[3] if len(rest) >= 4 else "png"
            return cmd_to_images(src, dst, dpi, fmt)
    except Exception as exc:
        print(f"folio-pdf2docx {sub} error: {exc}", file=sys.stderr)
        traceback.print_exc(file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
