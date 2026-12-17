"""Merge the embedded page, calibrated pen drawing, paper and photo/text elements."""

from __future__ import annotations

import io
from contextlib import ExitStack, closing

from .core import MAX_ARCHIVE_BYTES, ConversionError, page_numbers, require
from .output import export_pdf_page


def huawei_pages(path, selection, log):
    pymupdf = require("pymupdf")
    Canvas = require("reportlab.pdfgen.canvas").Canvas
    from ..vendor.huawei_notes_exporter.archive import extract_hinote
    from ..vendor.huawei_notes_exporter.render import draw_ink, draw_paper, draw_elements

    note = extract_hinote(path, max_uncompressed_bytes=MAX_ARCHIVE_BYTES)
    with ExitStack() as stack:
        source = (
            stack.enter_context(pymupdf.open(stream=note.embedded_pdf, filetype="pdf"))
            if note.embedded_pdf
            else None
        )
        if source and source.needs_pass:
            raise ConversionError("华为笔记内嵌的 PDF 需要密码。")
        if not note.explicit_backgrounds and source:
            # Older exports map pages by position. Keep standalone pages carrying
            # actual ink/elements beyond the PDF rather than dropping handwriting.
            plan = [(note.pages.get(i + 1), i) for i in range(len(source))]
            plan.extend(
                (p, None)
                for n, p in sorted(note.pages.items())
                if n > len(source) and (p.pencil or p.elements or p.background)
            )
        else:
            plan = [(p, p.pdf_page_index) for _, p in sorted(note.pages.items())]
        for n in page_numbers(selection, len(plan)):
            p, index = plan[n - 1]
            with pymupdf.open() as composed:
                if index is not None:
                    if not source or not 0 <= index < len(source):
                        raise ConversionError(f"第 {n} 页的 PDF 底图引用无效。")
                    composed.insert_pdf(source, from_page=index, to_page=index)
                    page = composed[0]
                    if page.rotation:
                        page.remove_rotation()
                else:
                    w = (
                        source[0].rect.width
                        if source
                        else (p.pencil.canvas_width if p and p.pencil else 1000)
                    )
                    if p is None or not 1 / 100 <= p.ratio <= 100 or not 1 <= w <= 200_000:
                        raise ConversionError("Huawei page geometry is out of bounds.", code="limits_exceeded")
                    page = composed.new_page(width=w, height=w / p.ratio)
                w, h = page.rect.width, page.rect.height
                if p:
                    buffer = io.BytesIO()
                    surface = Canvas(buffer, pagesize=(w, h), pageCompression=1)
                    if index is None:
                        draw_paper(surface, p.background, p.page_color, w, h)
                        if p.background and p.background not in ("base1", "base3"):
                            log(
                                f"第 {n} 页纸张样式 {p.background} 的纹样未经验证，已保留记录的纸色。"
                            )
                    draw_elements(surface, p.elements, w, h)
                    if p.pencil:
                        draw_ink(surface, p.pencil, p.ratio, w, h)
                    surface.showPage()
                    surface.save()
                    with pymupdf.open(
                        stream=buffer.getvalue(), filetype="pdf"
                    ) as overlay:
                        if overlay[0].get_contents():
                            page.show_pdf_page(page.rect, overlay, 0)
                count = len(p.pencil.strokes) if p and p.pencil else 0
                log(
                    f"华为第 {n}/{len(plan)} 页：{count} 条笔画，"
                    + ("内嵌 PDF 底图。" if index is not None else "笔记纸张。")
                )
                yield n, len(plan), page


def convert_huawei(path, output, opts, log):
    with closing(huawei_pages(path, opts.pages, log)) as pages:
        for n, _, page in pages:
            vector, bitmap = export_pdf_page(page, output / f"page-{n:04d}", opts)
            yield n, vector, bitmap
            vector.unlink()
            bitmap.unlink()
