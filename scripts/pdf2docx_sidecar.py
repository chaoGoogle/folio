#!/usr/bin/env python3
"""Standalone CLI wrapper for ArtifexSoftware/pdf2docx (MIT) bundled as folio-pdf2docx.exe."""
import sys
from pathlib import Path


def main() -> int:
    if len(sys.argv) >= 2 and sys.argv[1] in ("--version", "-V"):
        import pdf2docx
        print(f"folio-pdf2docx {getattr(pdf2docx, '__version__', '0.5.8')}")
        return 0

    # Support both: `folio-pdf2docx convert <in.pdf> <out.docx>` and `folio-pdf2docx <in.pdf> <out.docx>`
    args = sys.argv[1:]
    if args and args[0] == "convert":
        args = args[1:]
    if len(args) < 2:
        print("Usage: folio-pdf2docx convert <input.pdf> <output.docx>", file=sys.stderr)
        return 2

    src = Path(args[0])
    dst = Path(args[1])
    if not src.is_file():
        print(f"Input PDF not found: {src}", file=sys.stderr)
        return 1

    dst.parent.mkdir(parents=True, exist_ok=True)
    from pdf2docx import Converter

    cv = Converter(str(src))
    try:
        cv.convert(str(dst), start=0, end=None)
    finally:
        cv.close()

    if not dst.is_file() or dst.stat().st_size < 500:
        print("Conversion produced empty or missing DOCX", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
