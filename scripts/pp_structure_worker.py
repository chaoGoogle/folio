#!/usr/bin/env python3
"""
Folio PaddleOCR PP-StructureV3 Portable Worker
- Supports fast cold-start CLI (`convert`) AND persistent warm daemon (`serve`) for 0s warm reuse.
- Immediately disables PaddleX online hoster connectivity probing to prevent 30-120s hangs.
- Uses streamlined high-accuracy model sets (skips 694MB formula & 109MB seal & redundant region det)
  and GPU batching (`text_recognition_batch_size=16`) for high GPU utilization and fast startup.
- Emits real-time `FOLIO_PROGRESS:<pct>:<message>` lines (including 2s heartbeat during model download/load).
"""

import argparse
import json
import os
import re
import sys
import tempfile
import threading
import time
from pathlib import Path

# Must be set BEFORE importing paddle / paddleocr / paddlex
os.environ.setdefault("PADDLE_PDX_DISABLE_MODEL_SOURCE_CHECK", "True")
os.environ.setdefault("DISABLE_MODEL_SOURCE_CHECK", "True")
os.environ.setdefault("PADDLE_PDX_HUGGING_FACE_ENDPOINT", "https://hf-mirror.com")
os.environ.setdefault("FLAGS_use_mkldnn", "0")

for _stream in (sys.stdout, sys.stderr):
    if hasattr(_stream, "reconfigure"):
        try:
            _stream.reconfigure(encoding="utf-8", errors="replace")
        except Exception:
            pass


def emit_progress(pct: int, msg: str) -> None:
    line = f"FOLIO_PROGRESS:{max(0, min(100, pct))}:{msg}"
    try:
        print(line, flush=True)
    except UnicodeEncodeError:
        sys.stdout.buffer.write((line + "\n").encode("utf-8", errors="replace"))
        sys.stdout.flush()


_DLL_DIR_HANDLES = []
_PIPELINE_CACHE: dict[tuple[str, str], object] = {}


def register_cuda_dll_dirs() -> None:
    """Register bundled NVIDIA CUDA/cuDNN DLL directories for embedded Python on Windows."""
    if sys.platform != "win32":
        return
    base = Path(sys.executable).resolve().parent
    sp = base / "Lib" / "site-packages"
    candidates: list[Path] = []
    paddle_libs = sp / "paddle" / "libs"
    if paddle_libs.is_dir():
        candidates.append(paddle_libs)
    nv_root = sp / "nvidia"
    if nv_root.is_dir():
        for sub in nv_root.iterdir():
            for rel in ("bin", "lib"):
                d = sub / rel
                if d.is_dir():
                    candidates.append(d)
    path_entries = os.environ.get("PATH", "").split(os.pathsep)
    added_path = []
    for d in candidates:
        s = str(d)
        if hasattr(os, "add_dll_directory"):
            try:
                _DLL_DIR_HANDLES.append(os.add_dll_directory(s))
            except Exception:
                pass
        if s not in path_entries:
            added_path.append(s)
    if added_path:
        os.environ["PATH"] = os.pathsep.join(added_path + path_entries)


def detect_paddle_cuda() -> tuple[bool, str]:
    register_cuda_dll_dirs()
    try:
        import paddle

        if not paddle.device.is_compiled_with_cuda():
            return False, "当前安装的 Paddle 并非 CUDA 构建"
        count = int(paddle.device.cuda.device_count())
        if count <= 0:
            return False, "Paddle CUDA 构建未检测到可用 GPU"
        paddle.set_device("gpu:0")
        t = paddle.zeros([2, 2], dtype="float32")
        _ = float(t.sum().item())
        return True, f"检测到 {count} 个 CUDA 设备"
    except Exception as e:
        print(f"[WARN] CUDA kernel smoke check failed: {e}", file=sys.stderr, flush=True)
        return False, f"{type(e).__name__}: {e}"


def resolve_runtime_device(
    req_device: str, has_cuda: bool, cuda_error: str = ""
) -> tuple[str, str]:
    if req_device == "cpu":
        return "cpu", "CPU 多线程（已手动指定）"
    if has_cuda:
        return "gpu:0", "NVIDIA GPU (CUDA)"
    if req_device == "gpu":
        raise RuntimeError(
            "强制 GPU 模式不可用：当前 Paddle 进程未检测到可用 CUDA GPU；"
            f"请检查 NVIDIA 驱动和 paddlepaddle-gpu 安装。诊断：{cuda_error or '未检测到 CUDA 设备'}"
        )
    return "cpu", "CPU 多线程优化"


def should_fallback_to_cpu(req_device: str, runtime_device: str) -> bool:
    return req_device == "auto" and runtime_device.startswith("gpu")


def dir_size_mb(path: Path) -> float:
    if not path.is_dir():
        return 0.0
    total = 0
    for root, _, files in os.walk(path):
        for fn in files:
            try:
                total += os.path.getsize(os.path.join(root, fn))
            except OSError:
                pass
    return total / 1048576.0


def count_pdf_pages(pdf_path: Path) -> int:
    if pdf_path.suffix.lower() != ".pdf":
        return 1
    try:
        import pypdfium2 as pdfium

        doc = pdfium.PdfDocument(str(pdf_path))
        n = len(doc)
        doc.close()
        return max(1, n)
    except Exception:
        return 0


def parse_args() -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Folio PaddleOCR PP-StructureV3 Worker")
    p.add_argument("--self-check", action="store_true", help="Verify PaddleOCR runtime imports")
    sub = p.add_subparsers(dest="cmd")

    c = sub.add_parser("convert", help="Convert PDF/image to editable DOCX via PP-StructureV3")
    c.add_argument("input", help="Source PDF or image path")
    c.add_argument("output", help="Destination .docx path")
    c.add_argument("--tier", choices=["lite", "full"], default="lite")
    c.add_argument("--device", choices=["auto", "gpu", "cpu"], default="auto")
    c.add_argument("--models-dir", default="", help="Persistent cache directory for PaddleX models")
    c.add_argument("--cn-mirror", action="store_true", help="Use Baidu BOS mirror for fast CN download")

    s = sub.add_parser("serve", help="Persistent JSONL warm worker daemon")
    s.add_argument("--models-dir", default="", help="Persistent cache directory for PaddleX models")
    s.add_argument("--cn-mirror", action="store_true", help="Use Baidu BOS mirror for fast CN download")
    return p.parse_args()


def self_check() -> int:
    register_cuda_dll_dirs()
    import paddle
    import paddleocr
    from paddleocr import PPStructureV3  # noqa: F401
    import docx  # noqa: F401
    from bs4 import BeautifulSoup  # noqa: F401

    compiled_cuda = bool(paddle.device.is_compiled_with_cuda())
    dev_count = int(paddle.device.cuda.device_count()) if compiled_cuda else 0
    cuda_ok, _ = detect_paddle_cuda() if (compiled_cuda and dev_count > 0) else (False, "")
    print(
        f"OK paddle={paddle.__version__} paddleocr={getattr(paddleocr, '__version__', '3.x')} compiled_cuda={compiled_cuda} gpu_count={dev_count} cuda={cuda_ok}",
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
                    clean = line.replace("**", "").replace("__", "")
                    doc.add_paragraph(clean)

    out_docx.parent.mkdir(parents=True, exist_ok=True)
    doc.save(str(out_docx))


def build_pipeline(tier: str, runtime_device: str, cpu_threads: int):
    import paddle
    from paddleocr import PPStructureV3

    is_gpu = runtime_device.startswith("gpu")
    if is_gpu:
        paddle.set_device(runtime_device)
    rec_batch = 16 if is_gpu else 6

    common_kwargs = dict(
        use_doc_orientation_classify=False,
        use_doc_unwarping=False,
        use_textline_orientation=False,
        use_region_detection=False,
        use_table_recognition=True,
        use_formula_recognition=False,
        use_seal_recognition=False,
        use_chart_recognition=False,
        text_recognition_batch_size=rec_batch,
        enable_hpi=False,
        enable_mkldnn=False,
        device=runtime_device,
        cpu_threads=cpu_threads,
    )

    if tier == "full":
        return PPStructureV3(
            layout_detection_model_name="PP-DocLayout-L",
            text_detection_model_name="PP-OCRv5_server_det",
            text_recognition_model_name="PP-OCRv5_server_rec",
            **common_kwargs,
        )
    return PPStructureV3(
        layout_detection_model_name="PP-DocLayout-M",
        text_detection_model_name="PP-OCRv5_mobile_det",
        text_recognition_model_name="PP-OCRv5_mobile_rec",
        **common_kwargs,
    )


def get_or_build_pipeline(tier: str, runtime_device: str, cpu_threads: int, models_dir: Path | None, device_cn: str):
    key = (tier, runtime_device)
    if key in _PIPELINE_CACHE:
        emit_progress(48, f"已命中常驻热模型（{tier} 档 · {device_cn}），0 秒极速启动识别…")
        return _PIPELINE_CACHE[key]

    stop_hb = threading.Event()
    t0 = time.monotonic()

    def heartbeat() -> None:
        pct = 18
        while not stop_hb.wait(2.0):
            elapsed = int(time.monotonic() - t0)
            pct = min(49, pct + 2)
            cache_mb = dir_size_mb(models_dir) if models_dir else 0.0
            if cache_mb > 1.0:
                emit_progress(
                    pct,
                    f"正在加载/校验飞桨模型（已缓存 {cache_mb:.1f} MB · 已耗时 {elapsed}s · {device_cn}）…",
                )
            else:
                emit_progress(
                    pct,
                    f"正在初始化飞桨模型权重（已耗时 {elapsed}s · {device_cn}）…",
                )

    hb_thread = threading.Thread(target=heartbeat, daemon=True)
    hb_thread.start()
    try:
        pipe = build_pipeline(tier, runtime_device, cpu_threads)
    finally:
        stop_hb.set()
        hb_thread.join(timeout=1.0)

    _PIPELINE_CACHE[key] = pipe
    return pipe


def configure_env(models_dir_str: str, cn_mirror: bool) -> Path | None:
    os.environ["PADDLE_PDX_DISABLE_MODEL_SOURCE_CHECK"] = "True"
    os.environ["DISABLE_MODEL_SOURCE_CHECK"] = "True"
    os.environ["PADDLE_PDX_HUGGING_FACE_ENDPOINT"] = "https://hf-mirror.com"
    os.environ["FLAGS_use_mkldnn"] = "0"
    if cn_mirror:
        os.environ["PADDLE_PDX_MODEL_SOURCE"] = "BOS"
    if models_dir_str:
        mdir = Path(models_dir_str)
        mdir.mkdir(parents=True, exist_ok=True)
        os.environ["PADDLE_PDX_CACHE_HOME"] = str(mdir)
        os.environ["PADDLEOCR_HOME"] = str(mdir)
        return mdir
    return None

def execute_convert(
    input_str: str,
    output_str: str,
    tier: str,
    req_device: str,
    models_dir: Path | None,
) -> tuple[int, str, int, int]:
    emit_progress(8, "飞桨引擎已启动，正在检测 NVIDIA GPU / CPU 计算设备…")
    has_cuda, cuda_error = (False, "") if req_device == "cpu" else detect_paddle_cuda()
    try:
        runtime_device, device_cn = resolve_runtime_device(req_device, has_cuda, cuda_error)
    except RuntimeError as err:
        emit_progress(10, str(err))
        print(f"[ERROR] {err}", file=sys.stderr, flush=True)
        raise
    if req_device == "auto" and not has_cuda and cuda_error:
        emit_progress(10, f"CUDA 不可用（{cuda_error}），自动使用 CPU 多线程")
        print(f"[WARN] CUDA unavailable: {cuda_error}; using CPU", file=sys.stderr, flush=True)
    cpu_threads = min(os.cpu_count() or 4, 8)

    in_path = Path(input_str).resolve()
    out_docx = Path(output_str).resolve()
    if not in_path.is_file():
        print(f"Input file not found: {in_path}", file=sys.stderr, flush=True)
        return 2, runtime_device, 0, 0

    total_pages = count_pdf_pages(in_path)
    emit_progress(14, f"正在加载飞桨模型（{tier} 档 · {device_cn}）…")
    try:
        pipeline = get_or_build_pipeline(tier, runtime_device, cpu_threads, models_dir, device_cn)
    except Exception as gpu_err:
        if runtime_device.startswith("gpu"):
            if not should_fallback_to_cpu(req_device, runtime_device):
                emit_progress(18, f"强制 GPU 模型初始化失败：{gpu_err}")
                print(f"[ERROR] GPU model initialization failed: {gpu_err}", file=sys.stderr, flush=True)
                raise RuntimeError(f"GPU model initialization failed: {gpu_err}") from gpu_err
            emit_progress(18, f"NVIDIA GPU 初始化异常，自动回退 CPU 多线程继续…")
            print(f"[WARN] GPU init failed ({gpu_err}), falling back to CPU", file=sys.stderr, flush=True)
            runtime_device = "cpu"
            device_cn = "CPU 多线程（GPU 回退）"
            pipeline = get_or_build_pipeline(tier, runtime_device, cpu_threads, models_dir, device_cn)
        else:
            raise

    page_hint = f"共 {total_pages} 页" if total_pages > 0 else "准备逐页解析"
    emit_progress(52, f"模型已就绪（{device_cn} · {page_hint}），开始识别版面与表格…")

    def run_predict(active_pipeline, active_device_cn: str) -> tuple[list[Path], int]:
        with tempfile.TemporaryDirectory(prefix="folio_pp_") as tmp:
            tmp_dir = Path(tmp)
            md_files: list[Path] = []
            page_count = 0
            page_t0 = time.monotonic()
            for idx, res in enumerate(active_pipeline.predict(input=str(in_path))):
                page_count += 1
                dt = time.monotonic() - page_t0
                page_t0 = time.monotonic()
                if total_pages > 0:
                    pct = min(91, 52 + int(39 * page_count / total_pages))
                    label = f"正在深度识别第 {page_count}/{total_pages} 页（{active_device_cn} · {dt:.1f}s/页）…"
                else:
                    pct = min(91, 54 + page_count * 5)
                    label = f"正在深度识别第 {page_count} 页（{active_device_cn} · {dt:.1f}s）…"
                emit_progress(pct, label)
                page_dir = tmp_dir / f"page_{idx:04d}"
                page_dir.mkdir(parents=True, exist_ok=True)
                res.save_to_markdown(save_path=str(page_dir))
                found = sorted(page_dir.glob("*.md"))
                md_files.extend(found)
            if page_count == 0 or not md_files:
                return [], 0
            emit_progress(93, f"已识别 {page_count} 页，正在重建 Word 排版与表格…")
            markdown_bundle_to_docx(md_files, out_docx)
            return md_files, page_count

    try:
        md_files, page_count = run_predict(pipeline, device_cn)
    except Exception as pred_err:
        if runtime_device.startswith("gpu"):
            if not should_fallback_to_cpu(req_device, runtime_device):
                emit_progress(54, f"强制 GPU 推理失败：{pred_err}")
                print(f"[ERROR] GPU inference failed: {pred_err}", file=sys.stderr, flush=True)
                raise RuntimeError(f"GPU inference failed: {pred_err}") from pred_err
            emit_progress(54, "NVIDIA GPU 显存不足或推理异常，自动切换 CPU 多线程重试…")
            print(f"[WARN] GPU predict failed ({pred_err}), falling back to CPU", file=sys.stderr, flush=True)
            _PIPELINE_CACHE.pop((tier, runtime_device), None)
            runtime_device = "cpu"
            device_cn = "CPU 多线程（GPU 回退）"
            pipeline = get_or_build_pipeline(tier, runtime_device, cpu_threads, models_dir, device_cn)
            md_files, page_count = run_predict(pipeline, device_cn)
        else:
            raise

    if page_count == 0 or not md_files:
        print("PP-StructureV3 did not emit markdown output", file=sys.stderr, flush=True)
        return 4, runtime_device, 0, 0

    if not out_docx.is_file() or out_docx.stat().st_size < 500:
        print("Generated DOCX is missing or invalid", file=sys.stderr, flush=True)
        return 5, runtime_device, page_count, 0

    emit_progress(98, "飞桨深度恢复完成，正在执行质量体检…")
    return 0, runtime_device, page_count, out_docx.stat().st_size


def run_convert(args: argparse.Namespace) -> int:
    models_dir = configure_env(args.models_dir, args.cn_mirror)
    code, runtime_device, page_count, out_size = execute_convert(
        args.input,
        args.output,
        args.tier,
        getattr(args, "device", "auto"),
        models_dir,
    )
    if code == 0:
        print(f"OK tier={args.tier} device={runtime_device} pages={page_count} size={out_size}", flush=True)
    return code


def run_serve(args: argparse.Namespace) -> int:
    models_dir = configure_env(args.models_dir, args.cn_mirror)
    print("FOLIO_DAEMON_READY", flush=True)
    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        if line == "QUIT":
            break
        try:
            req = json.loads(line)
            if req.get("cn_mirror") is not None:
                configure_env(req.get("models_dir", args.models_dir), bool(req.get("cn_mirror")))
            code, runtime_device, page_count, out_size = execute_convert(
                req["input"],
                req["output"],
                req.get("tier", "lite"),
                req.get("device", "auto"),
                Path(req["models_dir"]) if req.get("models_dir") else models_dir,
            )
            if code == 0:
                print(
                    f"FOLIO_JOB_OK:{json.dumps({'device': runtime_device, 'pages': page_count, 'size': out_size}, ensure_ascii=False)}",
                    flush=True,
                )
            else:
                print(f"FOLIO_JOB_ERR:转换失败（exit_code={code}）", flush=True)
        except Exception as e:
            print(f"FOLIO_JOB_ERR:{e}", flush=True)
    return 0


def main() -> int:
    args = parse_args()
    if args.self_check:
        return self_check()
    if args.cmd == "convert":
        return run_convert(args)
    if args.cmd == "serve":
        return run_serve(args)
    print("Usage: pp_structure_worker.py --self-check | convert <in> <out> | serve", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
