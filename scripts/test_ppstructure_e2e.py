#!/usr/bin/env python3
"""Windows x64 CI Real End-to-End Smoke Test for PaddleOCR PP-StructureV3 Portable Runtime."""
import os
import subprocess
import sys
import zipfile
from pathlib import Path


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
    r0 = subprocess.run([str(py_exe), str(worker), "--self-check"], cwd=str(stage_dir))
    assert r0.returncode == 0, f"self-check failed: {r0.returncode}"

    # 2. Generate real test PDF
    smoke_pdf = e2e_dir / "smoke_pp.pdf"
    smoke_docx = e2e_dir / "smoke_pp.docx"
    pdf_bytes = b"""%PDF-1.4
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >> endobj
4 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj
5 0 obj << /Length 74 >> stream
BT /F1 24 Tf 72 720 Td (Folio PaddleOCR Windows E2E Test) Tj ET
endstream endobj
xref
0 6
0000000000 65535 f 
0000000009 00000 n 
0000000058 00000 n 
0000000115 00000 n 
0000000241 00000 n 
0000000309 00000 n 
trailer << /Size 6 /Root 1 0 R >>
startxref
433
%%EOF
"""
    smoke_pdf.write_bytes(pdf_bytes)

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
    )
    assert r1.returncode == 0, f"Real PP-StructureV3 convert failed: {r1.returncode}"
    assert smoke_docx.is_file() and smoke_docx.stat().st_size > 500, "Output DOCX missing or too small"

    with zipfile.ZipFile(smoke_docx) as z:
        xml = z.read("word/document.xml").decode("utf-8", errors="replace")
        assert "Folio" in xml or "PaddleOCR" in xml, f"Recognized text missing in DOCX: {xml[:400]}"

    print(f"Windows x64 REAL PP-StructureV3 PDF->DOCX E2E: PASS ({smoke_docx.stat().st_size} bytes)", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
