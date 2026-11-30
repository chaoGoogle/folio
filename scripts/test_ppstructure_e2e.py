#!/usr/bin/env python3
"""Windows x64 CI Real End-to-End Smoke Test for PaddleOCR PP-StructureV3 Portable Runtime."""
import os
import re
import subprocess
import sys
import zipfile
from pathlib import Path


def create_scanned_test_pdf(out_pdf: Path) -> None:
    """Create a realistic scanned-style PDF page with crisp high-contrast text via Pillow."""
    from PIL import Image, ImageDraw, ImageFont

    img = Image.new("RGB", (1240, 1754), "white")
    draw = ImageDraw.Draw(img)
    font_big = None
    font_body = None
    for cand in [
        r"C:\Windows\Fonts\arial.ttf",
        r"C:\Windows\Fonts\segoeui.ttf",
        r"C:\Windows\Fonts\calibri.ttf",
    ]:
        if os.path.isfile(cand):
            font_big = ImageFont.truetype(cand, 46)
            font_body = ImageFont.truetype(cand, 32)
            break
    if font_big is None:
        font_big = ImageFont.load_default()
        font_body = font_big

    draw.text((100, 140), "Folio PaddleOCR Report", fill="black", font=font_big)
    draw.text(
        (100, 240),
        "This scanned PDF verifies real Windows x64 PP-StructureV3 conversion.",
        fill="black",
        font=font_body,
    )
    draw.text(
        (100, 310),
        "Layout detection and text recognition must output editable Word text.",
        fill="black",
        font=font_body,
    )
    # Draw a simple 2x2 table
    draw.rectangle([100, 420, 900, 560], outline="black", width=3)
    draw.line([100, 490, 900, 490], fill="black", width=3)
    draw.line([500, 420, 500, 560], fill="black", width=3)
    draw.text((130, 438), "Engine", fill="black", font=font_body)
    draw.text((530, 438), "Status", fill="black", font=font_body)
    draw.text((130, 508), "PaddleOCR", fill="black", font=font_body)
    draw.text((530, 508), "PASS", fill="black", font=font_body)

    img.save(str(out_pdf), "PDF", resolution=150.0)


def main() -> int:
    stage_dir = Path(sys.argv[1]).resolve()
    py_exe = stage_dir / "python.exe"
    worker = stage_dir / "pp_structure_worker.py"
    assert py_exe.is_file(), f"Missing {py_exe}"
    assert worker.is_file(), f"Missing {worker}"

    runner_temp = Path(os.environ.get("RUNNER_TEMP", ".")).resolve()
    e2e_dir = runner_temp / "pp_e2e"
    e2e_models = runner_temp / "pp_e2e_models"
    e2e_dir.mkdir(parents=True, exist_ok=True)
    e2e_models.mkdir(parents=True, exist_ok=True)

    # 1. Self-check
    utf8_env = {**os.environ, "PYTHONIOENCODING": "utf-8", "PYTHONUTF8": "1"}
    r0 = subprocess.run([str(py_exe), str(worker), "--self-check"], cwd=str(stage_dir), env=utf8_env)
    assert r0.returncode == 0, f"self-check failed: {r0.returncode}"

    # 2. Generate realistic scanned test PDF with text + table
    smoke_pdf = e2e_dir / "smoke_pp.pdf"
    smoke_docx = e2e_dir / "smoke_pp.docx"
    create_scanned_test_pdf(smoke_pdf)
    assert smoke_pdf.is_file() and smoke_pdf.stat().st_size > 1000

    # 3. Run REAL PP-StructureV3 PDF -> DOCX conversion
    r1 = subprocess.run(
        [
            str(py_exe),
            str(worker),
            "convert",
            str(smoke_pdf),
            str(smoke_docx),
            "--tier",
            "lite",
            "--models-dir",
            str(e2e_models),
        ],
        cwd=str(stage_dir),
        env=utf8_env,
    )
    assert r1.returncode == 0, f"Real PP-StructureV3 convert failed: {r1.returncode}"
    assert smoke_docx.is_file() and smoke_docx.stat().st_size > 500, "Output DOCX missing or too small"

    with zipfile.ZipFile(smoke_docx) as z:
        xml = z.read("word/document.xml").decode("utf-8", errors="replace")
        texts = "".join(re.findall(r"<w:t[^>]*>([^<]*)</w:t>", xml))
        print(f"Extracted DOCX text ({len(texts)} chars): {texts[:300]}", flush=True)
        assert any(k in texts for k in ("Folio", "PaddleOCR", "Report", "Engine")), (
            f"Recognized text missing in DOCX: {texts[:300]}"
        )

    print(
        f"Windows x64 REAL PP-StructureV3 PDF->DOCX E2E: PASS ({smoke_docx.stat().st_size} bytes)",
        flush=True,
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
