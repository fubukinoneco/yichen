"""Isolated shared worker for document materials and in-memory conversion.

The worker is intentionally business-free: it receives one JSON request on
stdin and returns one bounded JSON response on stdout. It knows nothing about
corpora, slicing, reviews, or knowledge indexing. Operations:

  probe        classify a file by extension and return page count / pdf kind
  extract      extract full text for docx / epub / text-pdf (non-OCR channel)
  render_page  render one PDF page (or normalize one image) to a PNG file
  verify_copy  verify a cleaned copy exists and matches its manifest features
  export_pdf_pages  convert ordered PNG page bytes to one bounded PDF copy

PDF support uses pypdfium2 from the bundled OCR runtime; docx/epub use only the
Python standard library (zipfile + XML/HTML parsing).
"""

from __future__ import annotations

import contextlib
import base64
import hashlib
import io
import json
import math
from pathlib import Path
import re
import sys
import zipfile
from typing import Any


PROTOCOL = "yichen.llm-workbench-material-worker.v1"

MAX_INPUT_BYTES = 64 * 1024 * 1024
MAX_OUTPUT_TEXT_BYTES = 2 * 1024 * 1024
MAX_RENDER_BYTES = 64 * 1024 * 1024
MAX_PAGES = 4_096
MAX_PDF_PROBE_SAMPLE_PAGES = 32
DOCUMENT_PDF_MAX_PAGES = 256
DOCUMENT_PDF_MAX_INPUT_BYTES = 32 * 1024 * 1024
DOCUMENT_PDF_MAX_OUTPUT_BYTES = 32 * 1024 * 1024
DOCUMENT_PDF_MAX_PAGE_PIXELS = 16_000_000
DOCUMENT_PDF_MAX_TOTAL_PIXELS = 128_000_000
DOCUMENT_PDF_MAX_PAGE_POINTS = 14_400
CONTEXT_PDF_MAX_PAGES = 128
CONTEXT_PDF_MAX_TEXT_BYTES = 512 * 1024
CONTEXT_PDF_MAX_INPUT_BYTES = 10 * 1024 * 1024
CONTEXT_PDF_MAX_MEMORY_BYTES = 512 * 1024 * 1024
PDF_PAGE_OBJECT_IMAGE = 3
TEXT_EXTENSIONS = frozenset(
    {
        "csv",
        "htm",
        "html",
        "json",
        "jsonl",
        "log",
        "markdown",
        "md",
        "rst",
        "toml",
        "tsv",
        "txt",
        "xml",
        "yaml",
        "yml",
    }
)
DOCUMENT_EXTENSIONS = frozenset({"docx", "epub", "pdf"})
IMAGE_EXTENSIONS = frozenset({"bmp", "jpeg", "jpg", "png", "tif", "tiff", "webp"})


class _MaterialFailure(ValueError):
    def __init__(self, code: str, detail: str) -> None:
        super().__init__(detail)
        self.code = code
        self.detail = detail


def _response(payload: dict[str, Any]) -> None:
    sys.stdout.write(json.dumps(payload, ensure_ascii=True, separators=(",", ":")))
    sys.stdout.flush()


def _failure(code: str, detail: str) -> dict[str, Any]:
    return {"ok": False, "code": code, "detail": detail[:4096]}


def _sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _extension(file_name: str) -> str:
    return Path(file_name).suffix.lstrip(".").lower()


def _route(file_name: str) -> str:
    extension = _extension(file_name)
    if extension in TEXT_EXTENSIONS:
        return "direct_text"
    if extension in DOCUMENT_EXTENSIONS:
        return "extract_document"
    if extension in IMAGE_EXTENSIONS:
        return "ocr_image"
    return "unsupported"


def _read_bounded(path: Path, limit: int) -> tuple[bytes, str]:
    try:
        resolved = path.resolve(strict=True)
    except OSError as error:
        raise ValueError("input_unreadable") from error
    if not resolved.is_file() or resolved.is_symlink():
        raise ValueError("input_unreadable")
    with resolved.open("rb") as handle:
        data = handle.read(limit + 1)
    if not data or len(data) > limit:
        raise ValueError("input_size_invalid")
    return data, _sha256(data)


def _page_count_text(text: str) -> int:
    return 1


def _docx_text(path: Path) -> tuple[str, int]:
    """Extract paragraph text from a .docx (OOXML) file using stdlib zipfile."""
    with zipfile.ZipFile(path) as archive:
        names = {name.lower(): name for name in archive.namelist()}
        target = names.get("word/document.xml")
        if target is None:
            raise ValueError("docx_missing_document")
        document = archive.read(target)
    from xml.etree import ElementTree

    root = ElementTree.fromstring(document)
    paragraphs: list[str] = []
    for paragraph in root.iter():
        if not _local_name(paragraph.tag) == "p":
            continue
        text = "".join(
            node.text or ""
            for node in paragraph.iter()
            if _local_name(node.tag) == "t"
        )
        if text.strip():
            paragraphs.append(text)
    return "\n\n".join(paragraphs), 1


def _local_name(tag: str) -> str:
    return tag.rsplit("}", 1)[-1].rsplit(":", 1)[-1]


def _epub_text(path: Path) -> tuple[str, int]:
    """Extract text from an .epub (zip of XHTML documents)."""
    with zipfile.ZipFile(path) as archive:
        names = archive.namelist()
        spine = _epub_spine(archive, names)
        pages: list[str] = []
        for name in spine:
            raw = archive.read(name)
            pages.append(_html_to_text(raw))
    if not pages:
        raise ValueError("epub_no_content")
    return "\n\n".join(page for page in pages if page.strip()), max(1, len(pages))


def _epub_spine(archive: zipfile.ZipFile, names: list[str]) -> list[str]:
    lower = {name.lower(): name for name in names}
    container = lower.get("meta-inf/container.xml")
    if container is None:
        raise ValueError("epub_missing_container")
    from xml.etree import ElementTree

    try:
        root = ElementTree.fromstring(archive.read(container))
    except Exception as error:
        raise ValueError("epub_container_invalid") from error
    rootfile = root.find(".//{*}rootfile")
    if rootfile is None or rootfile.get("full-path") is None:
        raise ValueError("epub_container_invalid")
    opf_path = rootfile.get("full-path") or ""
    opf = lower.get(opf_path.lower())
    if opf is None:
        raise ValueError("epub_opf_missing")
    opf_root = ElementTree.fromstring(archive.read(opf))
    base = str(Path(opf_path).parent)

    manifest: dict[str, str] = {}
    for item in opf_root.findall(".//{*}manifest/{*}item"):
        item_id = item.get("id")
        href = item.get("href")
        media = (item.get("media-type") or "").lower()
        if item_id and href and ("html" in media or "xml" in media or href.lower().endswith((".xhtml", ".html"))):
            manifest[item_id] = href
    spine_items: list[str] = []
    for itemref in opf_root.findall(".//{*}spine/{*}itemref"):
        idref = itemref.get("idref")
        href = manifest.get(idref or "")
        if href:
            spine_items.append(href)
    if not spine_items:
        spine_items = sorted(
            name
            for name in names
            if name.lower().endswith((".xhtml", ".html"))
        )
    resolved: list[str] = []
    for href in spine_items:
        relative = (Path(base) / href).as_posix()
        candidates = [relative, relative.lstrip("/")]
        matched = next((name for name in names if name in candidates or name.lower() == relative.lower()), None)
        if matched is not None:
            resolved.append(matched)
    if not resolved:
        raise ValueError("epub_no_content")
    return resolved


def _html_to_text(raw: bytes) -> str:
    from html.parser import HTMLParser

    class _TextCollector(HTMLParser):
        def __init__(self) -> None:
            super().__init__(convert_charrefs=True)
            self.parts: list[str] = []
            self._skip = 0

        def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
            if tag in {"script", "style", "head", "title"}:
                self._skip += 1
            elif tag in {"p", "div", "br", "h1", "h2", "h3", "li", "tr", "section", "article"}:
                self.parts.append("\n")

        def handle_endtag(self, tag: str) -> None:
            if tag in {"script", "style", "head", "title"} and self._skip > 0:
                self._skip -= 1

        def handle_data(self, data: str) -> None:
            if self._skip == 0 and data.strip():
                self.parts.append(data)

    parser = _TextCollector()
    try:
        parser.feed(raw.decode("utf-8", errors="replace"))
    except Exception:
        parser.close()
    lines = [line.strip() for line in "".join(parser.parts).splitlines()]
    return "\n".join(line for line in lines if line)


def _pdf_document(path: Path):
    import pypdfium2 as pdfium

    return pdfium.PdfDocument(str(path))


def _validated_pdf_page_count(document: Any, max_pages: int) -> int:
    page_count = len(document)
    if page_count <= 0:
        raise _MaterialFailure(
            "llm.workbench.material.pdf_unreadable",
            "pdf has no readable pages",
        )
    if max_pages <= 0 or page_count > max_pages:
        raise _MaterialFailure(
            "llm.workbench.material.page_limit_exceeded",
            f"pdf has {page_count} pages but the supported limit is {max_pages}",
        )
    return page_count


def _uniform_sample_indexes(page_count: int, limit: int) -> list[int]:
    if page_count <= 0 or limit <= 0:
        return []
    sample_count = min(page_count, limit)
    if sample_count == 1:
        return [0]
    return sorted(
        {
            round(ordinal * (page_count - 1) / (sample_count - 1))
            for ordinal in range(sample_count)
        }
    )


def _close_if_supported(value: Any) -> None:
    close = getattr(value, "close", None)
    if callable(close):
        close()


def _pdf_page_text(document: Any, page_index: int) -> str:
    page = document[page_index]
    try:
        return _pdf_open_page_text(page)
    finally:
        _close_if_supported(page)


def _context_probe_pdf(request: dict[str, Any]) -> dict[str, Any]:
    """Measure local PDF expansion, never return page contents to the caller."""
    from core.shared import _worker_isolation

    code = "llm.workbench.material.context_pdf_unverified"
    if not _worker_isolation._suppress_windows_native_error_dialogs() or not _worker_isolation._apply_memory_limit(
        CONTEXT_PDF_MAX_MEMORY_BYTES
    ):
        return _failure(code, "PDF context probe isolation is unavailable")
    try:
        expected_size, expected_digest = request["size_bytes"], request["sha256"]
        if type(expected_size) is not int or not 0 < expected_size <= CONTEXT_PDF_MAX_INPUT_BYTES:
            raise ValueError("PDF input bound")
        data, digest = _read_bounded(Path(request["input_path"]), expected_size)
        if len(data) != expected_size or digest != expected_digest or not data.startswith(b"%PDF-"):
            raise ValueError("PDF identity mismatch")
        # Open the exact checked bytes, not a second pathname resolution.
        import pypdfium2 as pdfium

        with contextlib.closing(pdfium.PdfDocument(data)) as document:
            pages = _validated_pdf_page_count(document, CONTEXT_PDF_MAX_PAGES)
            text_bytes = 0
            for index in range(pages):
                with contextlib.closing(document[index]) as page:
                    width, height = page.get_size()
                    if not all(math.isfinite(value) and 0 < value <= DOCUMENT_PDF_MAX_PAGE_POINTS
                               for value in (width, height)):
                        raise ValueError("PDF page dimensions")
                    # Count raw text even on image-dominant pages (PDFs can have an OCR layer).
                    text_bytes += len(_pdf_open_page_text(page).encode("utf-8"))
                    if text_bytes > CONTEXT_PDF_MAX_TEXT_BYTES:
                        raise ValueError("PDF text bound")
        return {"ok": True, "sha256": digest, "pages": pages, "text_bytes": text_bytes}
    except Exception:
        return _failure(code, "PDF context material could not be bounded")


def _pdf_open_page_text(page: Any) -> str:
    textpage = None
    try:
        with contextlib.redirect_stdout(sys.stderr):
            textpage = page.get_textpage()
            try:
                text = textpage.get_text_bounded()
            except AttributeError:
                text = textpage.get_text_range()
        return text or ""
    finally:
        if textpage is not None:
            _close_if_supported(textpage)


_CJK_CHARACTER = r"\u3400-\u4dbf\u4e00-\u9fff\uf900-\ufaff"
_CJK_INTERCHARACTER_SPACE = re.compile(
    rf"(?<=[{_CJK_CHARACTER}]) (?=[{_CJK_CHARACTER}])"
)


def _normalize_pdf_text(text: str) -> tuple[str, int]:
    normalized = text.replace("\r\n", "\n").replace("\r", "\n").replace("\u00a0", " ")
    normalized, collapsed = _CJK_INTERCHARACTER_SPACE.subn("", normalized)
    return normalized.strip(), collapsed


def _rectangle_union_area(rectangles: list[tuple[float, float, float, float]]) -> float:
    if not rectangles:
        return 0.0
    x_edges = sorted({edge for left, _bottom, right, _top in rectangles for edge in (left, right)})
    area = 0.0
    for left, right in zip(x_edges, x_edges[1:]):
        if right <= left:
            continue
        intervals = sorted(
            (bottom, top)
            for rect_left, bottom, rect_right, top in rectangles
            if rect_left < right and rect_right > left and top > bottom
        )
        covered = 0.0
        current_bottom: float | None = None
        current_top: float | None = None
        for bottom, top in intervals:
            if current_bottom is None or current_top is None:
                current_bottom, current_top = bottom, top
            elif bottom > current_top:
                covered += current_top - current_bottom
                current_bottom, current_top = bottom, top
            else:
                current_top = max(current_top, top)
        if current_bottom is not None and current_top is not None:
            covered += current_top - current_bottom
        area += (right - left) * covered
    return area


def _pdf_open_page_is_image_dominant(page: Any) -> bool:
    width, height = page.get_size()
    if width <= 0 or height <= 0:
        raise ValueError("page_size_invalid")
    rectangles: list[tuple[float, float, float, float]] = []
    for image in page.get_objects(filter=[PDF_PAGE_OBJECT_IMAGE]):
        left, bottom, right, top = image.get_bounds()
        left, right = sorted((left, right))
        bottom, top = sorted((bottom, top))
        left = max(0.0, min(float(width), left))
        right = max(0.0, min(float(width), right))
        bottom = max(0.0, min(float(height), bottom))
        top = max(0.0, min(float(height), top))
        if right > left and top > bottom:
            rectangles.append((left, bottom, right, top))
    covered = _rectangle_union_area(rectangles)
    return covered * 100 >= float(width) * float(height) * 80


def _pdf_sample_page(document: Any, page_index: int, include_text: bool) -> tuple[bool, str | None]:
    page = document[page_index]
    try:
        image_dominant = _pdf_open_page_is_image_dominant(page)
        text = _pdf_open_page_text(page) if include_text else None
        return image_dominant, text
    finally:
        _close_if_supported(page)


def _pdf_kind(image_dominant_pages: list[bool], page_count: int) -> str:
    del page_count
    if not image_dominant_pages:
        return "text"
    image_pages = sum(image_dominant_pages)
    return "image" if image_pages * 100 >= len(image_dominant_pages) * 80 else "text"


def _analyze_pdf_text(
    path: Path,
    max_pages: int,
    *,
    extract_full_text: bool,
) -> tuple[list[str], int, str, list[str]]:
    document = _pdf_document(path)
    try:
        page_count = _validated_pdf_page_count(document, max_pages)
        sample_indexes = _uniform_sample_indexes(page_count, MAX_PDF_PROBE_SAMPLE_PAGES)
        sampled = {
            index: _pdf_sample_page(document, index, extract_full_text)
            for index in sample_indexes
        }
        pdf_kind = _pdf_kind([value[0] for value in sampled.values()], page_count)
        if not extract_full_text or pdf_kind == "image":
            return [], page_count, pdf_kind, []

        pages: list[str] = []
        collapsed_spaces = 0
        for index in range(page_count):
            if index in sampled:
                raw = sampled[index][1] or ""
            else:
                raw = _pdf_page_text(document, index)
            normalized, collapsed = _normalize_pdf_text(raw)
            collapsed_spaces += collapsed
            pages.append(normalized)
        warnings = []
        if collapsed_spaces > 0:
            warnings.append("pdf_cjk_intercharacter_spaces_normalized")
        return pages, page_count, pdf_kind, warnings
    finally:
        document.close()


def _pdf_text_pages(path: Path, max_pages: int) -> tuple[list[str], int]:
    pages, page_count, _pdf_kind_value, _warnings = _analyze_pdf_text(
        path,
        max_pages,
        extract_full_text=True,
    )
    return pages, page_count


def _pdf_render_page(path: Path, page_index: int, output_path: Path, max_bytes: int) -> dict[str, Any]:
    document = _pdf_document(path)
    try:
        if page_index < 0 or page_index >= len(document):
            raise ValueError("page_index_invalid")
        page = document[page_index]
        bitmap = page.render(scale=2.0)
        image = bitmap.to_pil()
        buffer = io.BytesIO()
        image.save(buffer, format="PNG")
        payload = buffer.getvalue()
        if not payload or len(payload) > max_bytes:
            raise ValueError("render_size_invalid")
        output_path.parent.mkdir(parents=True, exist_ok=True)
        with output_path.open("wb") as handle:
            handle.write(payload)
        return {
            "width": image.width,
            "height": image.height,
            "size_bytes": len(payload),
            "sha256": _sha256(payload),
        }
    finally:
        document.close()


def _probe(request: dict[str, Any]) -> dict[str, Any]:
    input_path = Path(str(request.get("input_path") or ""))
    file_name = str(request.get("file_name") or input_path.name)
    limit = int(request.get("max_input_bytes") or MAX_INPUT_BYTES)
    if limit <= 0 or limit > MAX_INPUT_BYTES:
        return _failure("llm.workbench.material.limits_invalid", "limit out of range")
    data, digest = _read_bounded(input_path, limit)
    route = _route(file_name)
    pages = 1
    pdf_kind: str | None = None
    if _extension(file_name) == "pdf":
        try:
            _pages, page_count, pdf_kind, _warnings = _analyze_pdf_text(
                input_path,
                MAX_PAGES,
                extract_full_text=False,
            )
            pages = page_count
        except _MaterialFailure as error:
            return _failure(error.code, error.detail)
        except Exception as error:
            return _failure("llm.workbench.material.pdf_unreadable", str(error)[:2048])
    return {
        "ok": True,
        "route": route,
        "pages": pages,
        "pdf_kind": pdf_kind,
        "size_bytes": len(data),
        "sha256": digest,
    }


def _extract(request: dict[str, Any]) -> dict[str, Any]:
    input_path = Path(str(request.get("input_path") or ""))
    file_name = str(request.get("file_name") or input_path.name)
    limit = int(request.get("max_input_bytes") or MAX_INPUT_BYTES)
    max_output = int(request.get("max_output_bytes") or MAX_OUTPUT_TEXT_BYTES)
    if limit <= 0 or limit > MAX_INPUT_BYTES or max_output <= 0 or max_output > MAX_OUTPUT_TEXT_BYTES:
        return _failure("llm.workbench.material.limits_invalid", "limit out of range")
    data, digest = _read_bounded(input_path, limit)
    extension = _extension(file_name)
    warnings: list[str] = []
    try:
        if extension == "docx":
            text, pages = _docx_text(input_path)
            pdf_kind = None
        elif extension == "epub":
            text, pages = _epub_text(input_path)
            pdf_kind = None
        elif extension == "pdf":
            text_pages, page_count, pdf_kind, warnings = _analyze_pdf_text(
                input_path,
                MAX_PAGES,
                extract_full_text=True,
            )
            pages = page_count
            if pdf_kind == "image":
                return {
                    "ok": True,
                    "route": "ocr_image",
                    "pdf_kind": pdf_kind,
                    "pages": pages,
                    "text": "",
                    "line_count": 0,
                    "byte_length": len(data),
                    "sha256": digest,
                    "warnings": ["pdf_image_route"],
                }
            text = "\n\n".join(text_pages)
        else:
            return _failure("llm.workbench.material.extract_unsupported", "unsupported extension")
    except _MaterialFailure as error:
        return _failure(error.code, error.detail)
    except ValueError as error:
        return _failure("llm.workbench.material.extract_failed", str(error)[:2048])
    except Exception as error:
        return _failure("llm.workbench.material.extract_failed", str(error)[:2048])
    if pages <= 0:
        return _failure("llm.workbench.material.extract_failed", "material has no readable pages")
    if pages > MAX_PAGES:
        return _failure(
            "llm.workbench.material.page_limit_exceeded",
            f"material has {pages} pages but the supported limit is {MAX_PAGES}",
        )
    encoded = text.encode("utf-8", errors="replace")
    if len(encoded) > max_output:
        return _failure("llm.workbench.material.output_too_large", "extracted text exceeds limit")
    return {
        "ok": True,
        "route": "extract_document",
        "pdf_kind": pdf_kind,
        "pages": pages,
        "text": text,
        "line_count": text.count("\n") + 1 if text else 0,
        "byte_length": len(data),
        "sha256": digest,
        "warnings": warnings,
    }


def _render_page(request: dict[str, Any]) -> dict[str, Any]:
    input_path = Path(str(request.get("input_path") or ""))
    file_name = str(request.get("file_name") or input_path.name)
    page_index = int(request.get("page_index") or 0)
    output_path = Path(str(request.get("output_path") or ""))
    limit = int(request.get("max_input_bytes") or MAX_INPUT_BYTES)
    if not output_path.is_absolute() or limit <= 0 or limit > MAX_INPUT_BYTES:
        return _failure("llm.workbench.material.request_invalid", "invalid render request")
    _read_bounded(input_path, limit)
    extension = _extension(file_name)
    try:
        if extension == "pdf":
            return {
                "ok": True,
                **_pdf_render_page(input_path, page_index, output_path, MAX_RENDER_BYTES),
            }
        if extension in IMAGE_EXTENSIONS:
            if page_index != 0:
                return _failure("llm.workbench.material.page_index_invalid", "images have one page")
            from PIL import Image

            with Image.open(input_path) as image:
                output_path.parent.mkdir(parents=True, exist_ok=True)
                image.save(output_path, format="PNG")
            payload = output_path.read_bytes()
            return {
                "ok": True,
                "width": image.width,
                "height": image.height,
                "size_bytes": len(payload),
                "sha256": _sha256(payload),
            }
        return _failure("llm.workbench.material.render_unsupported", "unsupported extension")
    except Exception as error:
        return _failure("llm.workbench.material.render_failed", str(error)[:2048])


def _verify_copy(request: dict[str, Any]) -> dict[str, Any]:
    copy_path = Path(str(request.get("copy_path") or ""))
    manifest_path = Path(str(request.get("manifest_path") or ""))
    expected_sha256 = str(request.get("expected_sha256") or "")
    expected_pages = int(request.get("expected_pages") or 0)
    reasons: list[str] = []
    if not copy_path.is_absolute() or not manifest_path.is_absolute():
        reasons.append("path_invalid")
    if not copy_path.is_file() or copy_path.is_symlink():
        reasons.append("copy_missing")
    if not manifest_path.is_file() or manifest_path.is_symlink():
        reasons.append("manifest_missing")
    if reasons:
        return {"ok": False, "reasons": reasons}
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except Exception:
        return {"ok": False, "reasons": ["manifest_invalid"]}
    if manifest.get("source_sha256") != expected_sha256:
        reasons.append("source_sha256_mismatch")
    if int(manifest.get("pages") or 0) != expected_pages:
        reasons.append("pages_mismatch")
    try:
        copy_bytes = copy_path.read_bytes()
    except OSError:
        reasons.append("copy_unreadable")
        return {"ok": False, "reasons": reasons}
    if int(manifest.get("byte_length") or 0) != len(copy_bytes):
        reasons.append("byte_length_mismatch")
    if _sha256(copy_bytes) != manifest.get("normalized_sha256"):
        reasons.append("content_sha256_mismatch")
    return {"ok": not reasons, "reasons": reasons}


def _validated_pdf_page_images(pages: Any) -> list[tuple[bytes, float, float]]:
    if not isinstance(pages, list) or not 1 <= len(pages) <= DOCUMENT_PDF_MAX_PAGES:
        raise _MaterialFailure(
            "document.pdf.invalid_request", "PDF export requires between 1 and 256 page images"
        )
    total_bytes = 0
    total_pixels = 0
    validated: list[tuple[bytes, float, float]] = []
    max_encoded_bytes = ((DOCUMENT_PDF_MAX_INPUT_BYTES + 2) // 3) * 4
    for page in pages:
        if not isinstance(page, dict) or set(page) != {
            "png_base64", "width_points", "height_points"
        }:
            raise _MaterialFailure("document.pdf.invalid_page", "invalid PDF page fields")
        dimensions = (page["width_points"], page["height_points"])
        if not all(
            isinstance(value, (int, float))
            and not isinstance(value, bool)
            and 0 < value <= DOCUMENT_PDF_MAX_PAGE_POINTS
            and math.isfinite(value)
            for value in dimensions
        ):
            raise _MaterialFailure("document.pdf.invalid_page", "invalid PDF page dimensions")
        encoded = page["png_base64"]
        if not isinstance(encoded, str):
            raise _MaterialFailure("document.pdf.invalid_page", "PNG data must be base64")
        if len(encoded) > max_encoded_bytes:
            raise _MaterialFailure("document.pdf.input_too_large", "PNG byte budget exceeded")
        try:
            png = base64.b64decode(encoded, validate=True)
            if base64.b64encode(png).decode("ascii") != encoded:
                raise ValueError("noncanonical base64")
        except (ValueError, TypeError) as error:
            raise _MaterialFailure("document.pdf.invalid_page", "invalid PNG base64") from error
        total_bytes += len(png)
        if total_bytes > DOCUMENT_PDF_MAX_INPUT_BYTES:
            raise _MaterialFailure("document.pdf.input_too_large", "PNG byte budget exceeded")
        if len(png) < 33 or png[:8] != b"\x89PNG\r\n\x1a\n" or png[8:16] != b"\0\0\0\rIHDR":
            raise _MaterialFailure("document.pdf.invalid_page", "PDF export only accepts PNG")
        width = int.from_bytes(png[16:20], "big")
        height = int.from_bytes(png[20:24], "big")
        pixels = width * height
        if not 0 < pixels <= DOCUMENT_PDF_MAX_PAGE_PIXELS:
            raise _MaterialFailure("document.pdf.input_too_large", "PNG pixel budget exceeded")
        total_pixels += pixels
        if total_pixels > DOCUMENT_PDF_MAX_TOTAL_PIXELS:
            raise _MaterialFailure("document.pdf.input_too_large", "total PNG pixel budget exceeded")
        validated.append((png, float(dimensions[0]), float(dimensions[1])))
    return validated


class _BoundedPdfBuffer(io.BytesIO):
    def __init__(self, limit: int) -> None:
        super().__init__()
        self.limit = limit
        self.overflowed = False

    def write(self, data: Any) -> int:
        # PDFium's ctypes write callback cannot propagate Python exceptions.
        # Stop retaining bytes on overflow, then reject the entire export.
        if self.overflowed or self.tell() + len(data) > self.limit:
            self.overflowed = True
            return len(data)
        return super().write(data)


def _pdf_rgb_page(png: bytes, image_module: Any):
    try:
        with image_module.open(io.BytesIO(png), formats=["PNG"]) as image:
            if image.format != "PNG" or getattr(image, "n_frames", 1) != 1:
                raise ValueError("only single-frame PNG page images are supported")
            image.load()
            if "A" in image.getbands() or "transparency" in image.info:
                with image.convert("RGBA") as rgba:
                    background = image_module.new("RGB", image.size, "white")
                    with rgba.getchannel("A") as alpha:
                        background.paste(rgba, mask=alpha)
                    return background
            return image.convert("RGB")
    except Exception as error:
        raise _MaterialFailure("document.pdf.invalid_page", "PNG page could not be decoded") from error


def _export_pdf_pages(request: dict[str, Any]) -> dict[str, Any]:
    """Pure document conversion; no Workbench tasks, OCR, paths or saved state."""
    if set(request) - {"protocol", "operation", "pages"}:
        return _failure("document.pdf.invalid_request", "unknown PDF export request fields")
    try:
        pages = _validated_pdf_page_images(request.get("pages"))
    except _MaterialFailure as error:
        return _failure(error.code, error.detail)
    try:
        import pypdfium2 as pdfium
        from PIL import Image
    except Exception:
        return _failure("document.pdf.runtime_unavailable", "bundled document runtime is unavailable")
    try:
        # Validate all PNG structures before creating a PDF; pixel decoding is
        # still bounded and performed one page at a time during conversion.
        for png, _width, _height in pages:
            try:
                with Image.open(io.BytesIO(png), formats=["PNG"]) as image:
                    if image.format != "PNG" or getattr(image, "n_frames", 1) != 1:
                        raise ValueError("only single-frame PNG page images are supported")
                    image.verify()
            except Exception as error:
                raise _MaterialFailure("document.pdf.invalid_page", "invalid PNG page") from error

        with _BoundedPdfBuffer(DOCUMENT_PDF_MAX_OUTPUT_BYTES) as output:
            document = pdfium.PdfDocument.new()
            try:
                for png, width_points, height_points in pages:
                    page = document.new_page(width_points, height_points)
                    image_object = None
                    try:
                        with _pdf_rgb_page(png, Image) as image:
                            bitmap = pdfium.PdfBitmap.from_pil(image)
                            try:
                                image_object = pdfium.PdfImage.new(document)
                                image_object.set_bitmap(bitmap)
                            finally:
                                bitmap.close()
                        image_object.set_matrix(pdfium.PdfMatrix(width_points, 0, 0, height_points, 0, 0))
                        page.insert_obj(image_object)
                        page.gen_content()
                    finally:
                        if image_object is not None and image_object.page is None:
                            image_object.close()
                        page.close()
                document.save(output)
            finally:
                document.close()
            if output.overflowed:
                return _failure("document.pdf.output_too_large", "PDF byte budget exceeded")
            payload = output.getvalue()
        if not payload or len(payload) > DOCUMENT_PDF_MAX_OUTPUT_BYTES:
            return _failure("document.pdf.output_too_large", "PDF byte budget exceeded")

        check = pdfium.PdfDocument(payload)
        try:
            if len(check) != len(pages):
                raise ValueError("PDF page count did not match its input")
            for index, (_png, width_points, height_points) in enumerate(pages):
                page = check[index]
                try:
                    width, height = page.get_size()
                    if width <= 0 or height <= 0 or not math.isclose(
                        width, width_points, abs_tol=0.02
                    ) or not math.isclose(height, height_points, abs_tol=0.02):
                        raise ValueError("PDF page dimensions did not match their input")
                finally:
                    page.close()
        finally:
            check.close()
        return {
            "ok": True,
            "pdf_base64": base64.b64encode(payload).decode("ascii"),
            "byte_length": len(payload),
            "page_count": len(pages),
        }
    except _MaterialFailure as error:
        return _failure(error.code, error.detail)
    except Exception as error:
        return _failure("document.pdf.conversion_failed", str(error)[:2048])


def main() -> int:
    try:
        request = json.load(sys.stdin)
    except Exception as error:
        _response(_failure("llm.workbench.material.request_invalid", str(error)))
        return 0
    if request.get("protocol") != PROTOCOL:
        _response(_failure("llm.workbench.material.request_invalid", "protocol mismatch"))
        return 0
    operation = request.get("operation")
    if operation == "probe":
        _response(_probe(request))
    elif operation == "extract":
        _response(_extract(request))
    elif operation == "context_probe_pdf":
        _response(_context_probe_pdf(request))
    elif operation == "render_page":
        _response(_render_page(request))
    elif operation == "verify_copy":
        _response(_verify_copy(request))
    elif operation == "export_pdf_pages":
        _response(_export_pdf_pages(request))
    else:
        _response(_failure("llm.workbench.material.request_invalid", "operation invalid"))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
