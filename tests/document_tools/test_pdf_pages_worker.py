from __future__ import annotations

import base64
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys

import pytest

from core.yichen_llm_workbench import material_worker


ROOT = Path(__file__).resolve().parents[2]


@pytest.fixture(scope="module")
def bundled_runtime():
    configured = os.environ.get("YICHEN_DOCUMENT_TEST_RUNTIME_ROOT")
    candidates = [Path(configured)] if configured else [
        ROOT / "build" / "ocr-runtime-source" / "python-runtime",
        ROOT / "runtime" / "ocr-runtime" / "python-runtime",
    ]
    runtime = next((path for path in candidates if (path / "pypdfium2").is_dir()), None)
    if runtime is None:
        pytest.skip("existing bundled PDFium runtime is unavailable")
    sys.path.insert(0, str(runtime))
    try:
        import pypdfium2 as pdfium
        from PIL import Image

        assert Path(pdfium.__file__).resolve().is_relative_to(runtime.resolve())
        yield runtime, pdfium, Image
    finally:
        sys.path.remove(str(runtime))


def _png_page(image, width_points: float, height_points: float) -> dict:
    output = io.BytesIO()
    image.save(output, format="PNG")
    return {
        "png_base64": base64.b64encode(output.getvalue()).decode("ascii"),
        "width_points": width_points,
        "height_points": height_points,
    }


def _header_page(width: int = 1, height: int = 1, **dimensions) -> dict:
    # Metadata-only fixture: budget rejection must happen before image decoding.
    header = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR" + width.to_bytes(4, "big") + height.to_bytes(4, "big")
    return {
        "png_base64": base64.b64encode(header.ljust(33, b"\0")).decode("ascii"),
        "width_points": 72,
        "height_points": 96,
        **dimensions,
    }


def _read_pdf(result: dict, pdfium):
    assert result["ok"] is True, result
    payload = base64.b64decode(result["pdf_base64"], validate=True)
    assert len(payload) == result["byte_length"] <= material_worker.DOCUMENT_PDF_MAX_OUTPUT_BYTES
    assert payload.startswith(b"%PDF-")
    return pdfium.PdfDocument(payload)


def test_context_probe_measures_local_pdf_without_the_furnace_model_worker(bundled_runtime, tmp_path):
    runtime, pdfium, _image = bundled_runtime
    path = tmp_path / "context.pdf"
    document = pdfium.PdfDocument.new()
    try:
        document.new_page(72, 96).close()
        document.save(str(path))
    finally:
        document.close()
    data = path.read_bytes()
    digest = hashlib.sha256(data).hexdigest()
    # Make the frozen workbench exclusion effective even in a complete source checkout.
    launch = (
        "import runpy, sys; sys.modules['core.llm_core.ocr.worker'] = None; "
        "sys.path.insert(0, sys.argv[1]); "
        "runpy.run_module('core.yichen_llm_workbench.material_worker', run_name='__main__')"
    )
    result = subprocess.run(
        [sys.executable, "-c", launch, str(runtime)],
        input=json.dumps({"protocol": material_worker.PROTOCOL, "operation": "context_probe_pdf",
                          "input_path": str(path), "sha256": digest, "size_bytes": len(data)}),
        cwd=ROOT, text=True, capture_output=True, timeout=30, check=True,
    )
    assert json.loads(result.stdout) == {"ok": True, "sha256": digest, "pages": 1, "text_bytes": 0}


@pytest.mark.parametrize("dialogs, memory, oversized", [(False, True, False), (True, False, False),
                                                       (True, True, True)])
def test_context_probe_rejects_before_read_if_isolation_or_size_is_invalid(monkeypatch, dialogs, memory, oversized):
    from core.shared import _worker_isolation

    limits = []
    monkeypatch.setattr(_worker_isolation, "_suppress_windows_native_error_dialogs", lambda: dialogs)

    def limit(size):
        limits.append(size)
        return memory

    monkeypatch.setattr(_worker_isolation, "_apply_memory_limit", limit)
    monkeypatch.setattr(material_worker, "_read_bounded", lambda *_: pytest.fail("rejected before opening input"))
    size = material_worker.CONTEXT_PDF_MAX_INPUT_BYTES + 1 if oversized else 128
    result = material_worker._context_probe_pdf({"size_bytes": size, "sha256": "0" * 64, "input_path": "unused"})
    assert result["ok"] is False
    assert result["code"] == "llm.workbench.material.context_pdf_unverified"
    assert limits == ([512 * 1024 * 1024] if dialogs else [])


def test_material_worker_command_exports_ordered_pages_with_exact_geometry_and_pixels(
    bundled_runtime,
) -> None:
    runtime, pdfium, Image = bundled_runtime
    palettes = [
        [(230, 50, 90), (40, 180, 70), (60, 90, 230), (240, 190, 20)],
        [(35, 110, 190), (210, 80, 40), (150, 210, 50), (80, 50, 180)],
    ]
    sizes = [(64, 96), (96, 64)]
    pages = []
    for (width, height), colors in zip(sizes, palettes, strict=True):
        with Image.new("RGB", (width, height)) as image:
            for color, box in zip(
                colors,
                [(0, 0, width // 2, height // 2), (width // 2, 0, width, height // 2),
                 (0, height // 2, width // 2, height), (width // 2, height // 2, width, height)],
                strict=True,
            ):
                image.paste(color, box)
            pages.append(_png_page(image, width, height))
    completed = subprocess.run(
        [sys.executable, "-m", "core.yichen_llm_workbench.sidecar", "--material-worker",
         "--ocr-runtime-root", str(runtime.parent)],
        input=json.dumps({"protocol": material_worker.PROTOCOL, "operation": "export_pdf_pages", "pages": pages}),
        text=True,
        capture_output=True,
        cwd=ROOT,
        timeout=120,
        check=False,
    )
    assert completed.returncode == 0, completed.stderr
    result = json.loads(completed.stdout)
    assert result["page_count"] == 2
    document = _read_pdf(result, pdfium)
    try:
        assert len(document) == 2
        for index, ((width, height), colors) in enumerate(zip(sizes, palettes, strict=True)):
            page = document[index]
            try:
                assert page.get_size() == (width, height)
                textpage = page.get_textpage()
                try:
                    assert textpage.get_text_bounded() == ""
                finally:
                    textpage.close()
                bitmap = page.render(scale=1)
                try:
                    with bitmap.to_pil().convert("RGB") as image:
                        for position, expected in zip(
                            [(width // 4, height // 4), (width * 3 // 4, height // 4),
                             (width // 4, height * 3 // 4), (width * 3 // 4, height * 3 // 4)],
                            colors,
                            strict=True,
                        ):
                            actual = image.getpixel(position)
                            assert max(abs(left - right) for left, right in zip(actual, expected, strict=True)) <= 1
                finally:
                    bitmap.close()
            finally:
                page.close()
    finally:
        document.close()


def test_export_flattens_transparency_on_white_without_using_material_paths(
    bundled_runtime, monkeypatch: pytest.MonkeyPatch,
) -> None:
    _runtime, pdfium, Image = bundled_runtime
    with Image.new("RGBA", (24, 24), (0, 0, 0, 0)) as image:
        image.paste((255, 0, 0, 128), (6, 6, 18, 18))
        page_input = _png_page(image, 24, 24)

    def forbidden(*_args, **_kwargs):
        raise AssertionError("in-memory conversion must not use material path operations")

    monkeypatch.setattr(material_worker, "_read_bounded", forbidden)
    monkeypatch.setattr(material_worker, "_pdf_document", forbidden)
    document = _read_pdf(material_worker._export_pdf_pages({"pages": [page_input]}), pdfium)
    try:
        page = document[0]
        try:
            bitmap = page.render(scale=1)
            try:
                with bitmap.to_pil().convert("RGB") as image:
                    assert image.getpixel((2, 2)) == (255, 255, 255)
                    assert image.getpixel((12, 12)) == (255, 127, 127)
            finally:
                bitmap.close()
        finally:
            page.close()
    finally:
        document.close()


@pytest.mark.parametrize("pages", [[], [_header_page()] * 257, None, {}])
def test_export_rejects_empty_or_excess_page_count(pages) -> None:
    result = material_worker._export_pdf_pages({"pages": pages})
    assert result["ok"] is False
    assert result["code"] == "document.pdf.invalid_request"
    assert "pdf_base64" not in result


@pytest.mark.parametrize("dimension", [0, -1, float("nan"), float("inf"), 14_400.1, True, 10**400])
def test_export_rejects_invalid_physical_dimensions(dimension) -> None:
    result = material_worker._export_pdf_pages({"pages": [_header_page(width_points=dimension)]})
    assert result["ok"] is False
    assert result["code"] == "document.pdf.invalid_page"


@pytest.mark.parametrize("encoded", ["", "%%%", "AA==\n", "AB==", base64.b64encode(b"not PNG").decode("ascii")])
def test_export_rejects_non_png_or_noncanonical_base64(encoded: str) -> None:
    page = _header_page()
    page["png_base64"] = encoded
    result = material_worker._export_pdf_pages({"pages": [page]})
    assert result["ok"] is False
    assert result["code"] == "document.pdf.invalid_page"


def test_export_rejects_path_and_unknown_page_fields() -> None:
    page = _header_page()
    page["input_path"] = "C:/untrusted.png"
    assert material_worker._export_pdf_pages({"pages": [page]})["code"] == "document.pdf.invalid_page"
    assert material_worker._export_pdf_pages({"pages": [_header_page()], "output_path": "C:/output.pdf"})["code"] == "document.pdf.invalid_request"


def test_pixel_budgets_are_checked_before_png_decode() -> None:
    assert material_worker._validated_pdf_page_images([_header_page(4000, 4000)] * 8)
    for pages in [[_header_page(4001, 4000)], [_header_page(4000, 4000)] * 9]:
        result = material_worker._export_pdf_pages({"pages": pages})
        assert result["ok"] is False
        assert result["code"] == "document.pdf.input_too_large"


def test_png_input_budget_rejects_oversize_without_truncation(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(material_worker, "DOCUMENT_PDF_MAX_INPUT_BYTES", 32)
    result = material_worker._export_pdf_pages({"pages": [_header_page()]})
    assert result["ok"] is False
    assert result["code"] == "document.pdf.input_too_large"
    assert "pdf_base64" not in result


def test_worker_rejects_corrupt_png_that_passes_header_budget_checks(bundled_runtime) -> None:
    result = material_worker._export_pdf_pages({"pages": [_header_page()]})
    assert result["ok"] is False
    assert result["code"] == "document.pdf.invalid_page"


def test_pdf_output_budget_rejects_whole_result_without_truncation(
    bundled_runtime, monkeypatch: pytest.MonkeyPatch,
) -> None:
    _runtime, _pdfium, Image = bundled_runtime
    with Image.new("RGB", (8, 8), "white") as image:
        page = _png_page(image, 72, 96)
    monkeypatch.setattr(material_worker, "DOCUMENT_PDF_MAX_OUTPUT_BYTES", 100)
    result = material_worker._export_pdf_pages({"pages": [page]})
    assert result["ok"] is False
    assert result["code"] == "document.pdf.output_too_large"
    assert "pdf_base64" not in result


def test_new_pdf_limits_do_not_modify_legacy_material_limits() -> None:
    assert material_worker.MAX_INPUT_BYTES == 64 * 1024 * 1024
    assert material_worker.MAX_OUTPUT_TEXT_BYTES == 2 * 1024 * 1024
    assert material_worker.MAX_PAGES == 4096
    assert material_worker.DOCUMENT_PDF_MAX_PAGES == 256
    assert material_worker.DOCUMENT_PDF_MAX_INPUT_BYTES == 32 * 1024 * 1024
    assert material_worker.DOCUMENT_PDF_MAX_OUTPUT_BYTES == 32 * 1024 * 1024
    assert material_worker.DOCUMENT_PDF_MAX_PAGE_PIXELS == 16_000_000
    assert material_worker.DOCUMENT_PDF_MAX_TOTAL_PIXELS == 128_000_000
