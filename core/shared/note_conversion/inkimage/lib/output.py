"""Shared sizing and single-page render output for standard document assembly."""

from __future__ import annotations

import itertools
import math
import xml.etree.ElementTree as ET
from pathlib import Path

from .core import MAX_VECTOR_BYTES, ConversionError, Options, page_numbers, require


def dimensions(width, height, opts: Options, vector=False):
    if not all(math.isfinite(v) and v > 0 for v in (width, height)):
        raise ConversionError("页面尺寸无效。")
    if opts.width is not None:
        wanted = opts.width
    elif vector:
        scale, floor = {
            "original": (8, 4096),
            "high": (4, 3072),
            "balanced": (2, 2048),
            "preview": (1, 0),
        }[opts.quality]
        wanted = max(floor, math.ceil(width * scale))
        if opts.quality == "preview":
            wanted = min(wanted, 1600)
    else:
        cap = {
            "original": max(width, height),
            "high": 6000,
            "balanced": 3200,
            "preview": 1600,
        }[opts.quality]
        wanted = max(1, round(width * min(1, cap / max(width, height))))
    return wanted, max(1, round(height * wanted / width))


def tiles(width, height, limit):
    cols, rows = (width + limit - 1) // limit, (height + limit - 1) // limit
    if cols * rows > 4096:
        raise ConversionError(
            f"此宽度将生成 {cols * rows} 片 PNG，请减小 --width 或选择 --format svg。"
        )
    for row, col in itertools.product(range(rows), range(cols)):
        x, y = col * limit, row * limit
        suffix = "" if cols * rows == 1 else f".r{row + 1:03d}-c{col + 1:03d}"
        yield x, y, min(limit, width - x), min(limit, height - y), suffix


def svg_frame(svg: str):
    # Read only the root start tag; a page may contain millions of coordinates.
    pos = svg.find("<svg")
    end = svg.find(">", pos)
    if pos < 0 or end < 0:
        raise ConversionError("解析器没有生成有效的 SVG 根元素。")
    opening = svg[pos : end + 1]
    root = ET.fromstring(opening + "</svg>")
    vb = root.get("viewBox")
    if vb:
        x, y, w, h = map(float, vb.replace(",", " ").split())
    else:
        x, y = 0, 0
        w, h = (float(root.attrib[k].removesuffix("px")) for k in ("width", "height"))
    if not all(math.isfinite(v) for v in (x, y, w, h)) or min(w, h) <= 0:
        raise ConversionError("SVG 页面尺寸无效。")
    return w, h, opening, svg[end + 1 :]


def fit_preview_size(width: float, height: float, max_edge: int) -> tuple[int, int]:
    if not all(math.isfinite(v) and 0.001 <= v <= 1_000_000 for v in (width, height)):
        raise ConversionError("Invalid page geometry.")
    if max(width, height) / min(width, height) > 1000:
        raise ConversionError("Page aspect ratio is outside the supported limit.", code="limits_exceeded")
    return (
        max(1, round(width * max_edge / max(width, height))),
        max(1, round(height * max_edge / max(width, height))),
    )


def native_fallback_size(width, height, opts):
    wanted = dimensions(width, height, opts, vector=True)
    return fit_preview_size(width, height, min(max(wanted), 4096))


def render_pdf_png(page, size, *, clip=None):
    pymupdf = require("pymupdf")
    rect = page.rect if clip is None else clip
    matrix = pymupdf.Matrix(size[0] / rect.width, size[1] / rect.height)
    if clip is not None:
        # Align the selected viewport to a fresh pixel grid rather than render
        # the rest of the PDF at crop scale.
        matrix.e = -rect.x0 * matrix.a
        matrix.f = -rect.y0 * matrix.d
    return page.get_pixmap(matrix=matrix, clip=clip, colorspace=pymupdf.csRGB, alpha=False).tobytes("png")


def export_pdf_page(page, dest: Path, opts: Options):
    size = native_fallback_size(page.rect.width, page.rect.height, opts)
    svg = page.get_svg_image(text_as_path=True)
    w, h, opening, body = svg_frame(svg)
    # PDF paper is opaque in the source viewer, including on dark backgrounds.
    vector = (opening + f'<rect width="{w}" height="{h}" fill="white"/>' + body).encode("utf-8")
    if len(vector) > MAX_VECTOR_BYTES:
        raise ConversionError("PDF page vector output is too large.", code="limits_exceeded")
    vector_path, bitmap_path = dest.with_suffix(".svg"), dest.with_suffix(".png")
    vector_path.write_bytes(vector)
    bitmap_path.write_bytes(render_pdf_png(page, size))
    return vector_path, bitmap_path


def convert_pdf(path, output, opts):
    pymupdf = require("pymupdf")
    with pymupdf.open(path, filetype="pdf") as document:
        if document.needs_pass:
            raise ConversionError("PDF requires a password.", code="encrypted_input")
        for n in page_numbers(opts.pages, len(document)):
            vector, bitmap = export_pdf_page(document[n - 1], output / f"page-{n:04d}", opts)
            yield n, vector, bitmap
            vector.unlink()
            bitmap.unlink()
