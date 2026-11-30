#!/usr/bin/env python3
"""Standalone CLI wrapper for ArtifexSoftware/pdf2docx (MIT) bundled as folio-pdf2docx.exe."""
import multiprocessing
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


def main() -> int:
    multiprocessing.freeze_support()
    _force_utf8_stdio()

    if len(sys.argv) >= 2 and sys.argv[1] in ("--version", "-V"):
        import pdf2docx
        print(f"folio-pdf2docx {getattr(pdf2docx, '__version__', '0.5.8')}")
        return 0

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
    try:
        from pdf2docx import Converter

        cv = Converter(str(src))
        try:
            cv.convert(str(dst), start=0, end=None, multi_processing=False)
        finally:
            cv.close()
    except Exception as exc:
        print(f"pdf2docx error: {exc}", file=sys.stderr)
        traceback.print_exc(file=sys.stderr)
        return 1

    if not dst.is_file() or dst.stat().st_size < 500:
        print("Conversion produced empty or missing DOCX", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
