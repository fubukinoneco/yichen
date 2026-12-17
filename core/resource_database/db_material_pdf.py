"""Page-level PDF material extraction using the project's packaged PDFium."""

from __future__ import annotations

import io
import math
import re
import tempfile
import threading
from collections.abc import Callable, Iterator
from contextlib import closing, contextmanager, suppress
from pathlib import Path

from .db_material_common import Block, Document, MaterialError, Picture, Text, Unit, text_blocks


OcrPage = Callable[..., dict]
Rect = tuple[float, float, float, float]
_PDF_LOCK = threading.Lock()
_PAGE_NUMBER = re.compile(r"[-\u2013\u2014 \t]*(?:(?:page\b|p\.|\u7b2c)[ \t]*)?\d{1,8}"
                          r"(?:[ \t]*(?:/|of)[ \t]*\d{1,8})?(?:[ \t]*\u9875)?[-\u2013\u2014 \t]*", re.IGNORECASE)


def _pdfium():
    try:
        import pypdfium2
    except (ImportError, OSError) as exc:
        raise MaterialError("pdf_runtime_unavailable", "The packaged PDF reader is unavailable") from exc
    return pypdfium2


def _bounds(rect: Rect, canvas: Rect) -> Rect:
    left, bottom, right, top = rect
    return max(left, canvas[0]), max(bottom, canvas[1]), min(right, canvas[2]), min(top, canvas[3])


def _area(rect: Rect) -> float:
    left, bottom, right, top = rect
    return max(0.0, right - left) * max(0.0, top - bottom)


def _covered(rectangles: list[Rect]) -> float:
    x = sorted({edge for rect in rectangles for edge in (rect[0], rect[2])})
    area = 0.0
    for left, right in zip(x, x[1:]):
        spans = sorted((b, t) for l, b, r, t in rectangles if l < right and r > left)
        high = float("-inf")
        for bottom, top in spans:
            if top > high:
                area += (right - left) * (top - max(high, bottom))
                high = top
    return area


def _normalize(text: str) -> str:
    return text.replace("\r\n", "\n").replace("\r", "\n").replace("\x00", "").strip()


def _page_blocks(value: str, role: str) -> Iterator[Text]:
    for paragraph in re.split(r"\n[ \t]*\n", value):
        lines = paragraph.splitlines(keepends=True)
        for start in range(0, len(lines), 10):
            yield from text_blocks("".join(lines[start:start + 10]), role)


def _png(pil_image) -> bytes:
    out = io.BytesIO()
    if pil_image.mode not in {"1", "L", "P", "RGB", "RGBA"}:
        pil_image = pil_image.convert("RGB")
    pil_image.save(out, format="PNG")
    return out.getvalue()


def _object_image(obj, region: Rect) -> Picture:
    with closing(obj.get_bitmap(render=True, scale_to_original=False)) as bitmap:
        return Picture(_png(bitmap.to_pil()), ".png", "PDF figure", region=region)


def _page_image_bounds(obj) -> Rect:
    region = obj.get_bounds()
    container = obj.container
    while container is not None:
        region = container.get_matrix().on_rect(*region)
        container = container.container
    return region


def _bitmap_rect(converter, rect: Rect) -> Rect:
    left, bottom, right, top = rect
    points = [converter.to_bitmap(x, y) for x in (left, right) for y in (bottom, top)]
    xs, ys = zip(*points)
    return min(xs), min(ys), max(xs), max(ys)


def _render(page, rects: list[Rect]) -> tuple[bytes, list[Rect]]:
    width, height = page.get_size()
    if not (width > 0 and height > 0 and math.isfinite(width * height)):
        raise MaterialError("pdf_page_invalid", "PDF page has invalid dimensions")
    scale = min(2.0, math.sqrt(10_000_000 / (width * height)), 8000 / max(width, height))
    with closing(page.render(scale=scale)) as bitmap:
        converter = bitmap.get_posconv(page) if rects else None
        return _png(bitmap.to_pil()), [_bitmap_rect(converter, rect) for rect in rects]


def _native_anchors(textpage, text: str) -> list[tuple[Rect, int]]:
    anchors = []
    offset = 0
    for index in range(textpage.count_rects()):
        left, bottom, right, top = textpage.get_rect(index)
        excerpt = _normalize(textpage.get_text_bounded(left=left, bottom=bottom, right=right, top=top))
        position = text.find(excerpt, offset) if excerpt else -1
        if position >= 0:
            anchors.append(((left, -top, right, -bottom), position))
            offset = position + len(excerpt)
    return anchors


def _text_in_vertical_margin(textpage, canvas: Rect, rotation: int) -> bool:
    axis = 0 if rotation in {90, 270} else 1
    low, high = canvas[axis], canvas[axis + 2]
    margin = (high - low) * 0.12
    count = textpage.count_rects()
    return margin > 0 and count > 0 and all(
        rect[axis + 2] <= low + margin or rect[axis] >= high - margin
        for rect in (textpage.get_rect(index) for index in range(count))
    )


def _ocr_anchors(text: str, regions: list) -> list[tuple[Rect, int]]:
    anchors = []
    offset = 0
    for region in regions:
        if not isinstance(region, dict) or not region.get("text") or not region.get("polygon"):
            continue
        excerpt = _normalize(region["text"])
        position = text.find(excerpt, offset) if excerpt else -1
        if position >= 0:
            points = region["polygon"]
            xs = [point["x"] for point in points]
            ys = [point["y"] for point in points]
            anchors.append(((min(xs), min(ys), max(xs), max(ys)), position))
            offset = position + len(excerpt)
    return anchors


def _interleave(text: str, figures: list[tuple[Rect, Picture]], anchors: list[tuple[Rect, int]], role: str) -> list[Block]:
    placements = []
    for bounds, figure in figures:
        left, top, right, bottom = bounds
        inline = [(rect[0] - right, index) for rect, index in anchors
                  if rect[0] >= right and rect[1] < bottom and rect[3] > top]
        below = [(rect[1] - bottom, index) for rect, index in anchors
                 if rect[1] >= bottom and rect[0] < right and rect[2] > left]
        offset = min(inline or below, default=(0, len(text)))[1]
        placements.append((offset, top, left, figure))
    blocks: list[Block] = []
    previous = 0
    for offset, _top, _left, picture in sorted(placements, key=lambda value: value[:3]):
        blocks.extend(_page_blocks(text[previous:offset], role))
        blocks.append(picture)
        previous = offset
    blocks.extend(_page_blocks(text[previous:], role))
    return blocks


def _ocr_result(ocr_page: OcrPage | None, work: Path, page: int, png: bytes) -> dict:
    if ocr_page is None:
        raise MaterialError("database_ocr_unavailable", f"Page {page} requires Workbench OCR")
    with tempfile.NamedTemporaryFile(dir=work, prefix=f"ocr-page-{page}-", suffix=".png", delete=False) as source:
        requested = Path(source.name)
    try:
        requested.write_bytes(png)
        result = ocr_page(requested, page=page)
    finally:
        requested.unlink(missing_ok=True)
    if not isinstance(result, dict) or not isinstance(result.get("text"), str):
        raise MaterialError("database_ocr_result_invalid", f"Page {page} did not return a successful OCR result")
    return result


def _read_page(pdf, pdfium, index: int, heading: str, work: Path, ocr_page: OcrPage | None,
               *, scan_only=False) -> Unit | bytes | None:
    label = f"Page {index + 1}"
    raw = pdfium.raw
    footprints: list[tuple[Rect, Picture]] = []
    facsimile: bytes | None = None
    warnings: list[str] = []
    try:
        with _PDF_LOCK, closing(pdf[index]) as page, closing(page.get_textpage()) as textpage:
            text = _normalize(textpage.get_text_bounded(errors="replace"))
            canvas = page.get_bbox()
            page_area = _area(canvas)
            objects = list(page.get_objects())
            images = []
            unplaced = False
            for obj in objects:
                if obj.type != raw.FPDF_PAGEOBJ_IMAGE:
                    continue
                try:
                    box = _bounds(_page_image_bounds(obj), canvas)
                except pdfium.PdfiumError:
                    unplaced = True
                    continue
                if _area(box):
                    images.append((box, obj))

            visual_types = {raw.FPDF_PAGEOBJ_IMAGE, raw.FPDF_PAGEOBJ_PATH, raw.FPDF_PAGEOBJ_SHADING}
            visual = any(obj.type in visual_types for obj in objects)
            usable = bool(text.strip("\ufffd \t\n"))
            page_number_only = False
            if (page_area and _PAGE_NUMBER.fullmatch(text)
                    and _covered([box for box, _ in images]) >= 0.80 * page_area):
                with suppress(pdfium.PdfiumError):
                    page_number_only = _text_in_vertical_margin(textpage, canvas, page.get_rotation())
            scanned = (visual and not usable) or page_number_only
            if text and not usable and not scanned:
                raise MaterialError("pdf_text_unreadable", f"{label} has no usable text layer")
            if scan_only:
                return _render(page, [])[0] if scanned else None
            if scanned:
                # A separate embedded image may be anchored; the scan raster itself isn't a figure crop.
                large = any(_area(box) >= 0.65 * page_area for box, _ in images)
                figures = [(box, obj) for box, obj in images if large and _area(box) < 0.45 * page_area]
                facsimile, rendered = _render(page, [box for box, _ in figures])
                for region, (original, obj) in zip(rendered, figures):
                    with suppress(pdfium.PdfiumError, OSError):
                        footprints.append((region, _object_image(obj, original)))
            else:
                # Full-page backgrounds stay with the original page rather than breaking its reading flow.
                figures = [(box, obj) for box, obj in images if _area(box) < 0.80 * page_area]
                anchors = _native_anchors(textpage, text) if figures and not page.get_rotation() else []
                for box, obj in figures:
                    try:
                        left, bottom, right, top = box
                        footprints.append(((left, -top, right, -bottom), _object_image(obj, box)))
                    except (pdfium.PdfiumError, OSError):
                        unplaced = True
                if images or unplaced or not text or any(obj.type in {raw.FPDF_PAGEOBJ_PATH, raw.FPDF_PAGEOBJ_SHADING}
                                                        for obj in objects):
                    facsimile, _ = _render(page, [])
                if unplaced or figures and not anchors:
                    warnings.append("A figure without a reliable text anchor is retained in the original page image.")
    except (pdfium.PdfiumError, OSError) as exc:
        raise MaterialError("pdf_page_unreadable", f"Could not read {label.lower()}: {exc}") from exc

    details: dict[str, object] = {"page": index + 1}
    if scanned:
        result = _ocr_result(ocr_page, work, index + 1, facsimile)
        text = _normalize(result["text"])
        regions = result.get("regions") or []
        local_geometry = result.get("kind") != "chat_forward" and bool(regions)
        anchors = _ocr_anchors(text, regions) if footprints and local_geometry else []
        blocks = _interleave(text, footprints, anchors, "ocr")
        if footprints and not anchors:
            warnings.append("Separately embedded figures have no reliable text anchor; see their positions in the scan page.")
        if not text.strip("\ufffd \t\n"):
            warnings.append("OCR recognized no readable text; the original scan page is available for review.")
        warnings.append("Original scan page retained; illustrations not identified by OCR remain in the page image.")
        warnings.extend(str(warning) for warning in result.get("warnings") or [])
        details["ocr"] = {key: result[key] for key in ("task_id", "request_id", "source_sha256", "kind", "regions")
                          if key in result}
    else:
        blocks = _interleave(text, footprints, anchors, "paragraph")
    if facsimile is not None:
        blocks.append(Picture(facsimile, ".png", f"Original page {index + 1}", "page_facsimile"))
    return Unit(label, blocks, "pdf_ocr" if scanned else "pdf_text", heading, tuple(warnings), details)


@contextmanager
def pdf_document(source: Path, work: Path, ocr_page: OcrPage | None) -> Iterator[Document]:
    with _PDF_LOCK:
        try:
            pdfium = _pdfium()
        except (ImportError, OSError) as exc:
            raise MaterialError("pdf_reader_unavailable", "The project PDFium runtime is unavailable") from exc
        try:
            pdf = pdfium.PdfDocument(source)
        except (pdfium.PdfiumError, OSError) as exc:
            raise MaterialError("pdf_unreadable", f"PDF could not be opened: {exc}") from exc
    try:
        with _PDF_LOCK:
            headings: dict[int, str] = {}
            with suppress(pdfium.PdfiumError, UnicodeError):
                for mark in pdf.get_toc():
                    dest = mark.get_dest()
                    if dest is not None:
                        page = dest.get_index()
                        if page is not None:
                            headings.setdefault(page, mark.get_title())
            title = pdf.get_metadata_value("Title") or ""
            total = len(pdf)
        yield Document(title, total,
                       lambda index: _read_page(pdf, pdfium, index, headings.get(index, ""), work, ocr_page),
                       lambda index: _read_page(pdf, pdfium, index, "", work, None, scan_only=True))
    finally:
        with _PDF_LOCK:
            pdf.close()
