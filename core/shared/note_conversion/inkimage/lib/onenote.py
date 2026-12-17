"""Render active OneNote section pages; coordinates are in points."""

from __future__ import annotations

import base64
import io
import math
import re
from xml.sax.saxutils import escape

from ..vendor.inkterop.formats.onenote import reader as ink
from ..vendor.inkterop.formats.onenote.onestore import parse_onestore
from ..vendor.inkterop.ir import Channel
from ..vendor.inkterop.render.svg import _stroke_element

from .core import MAX_VECTOR_BYTES, ConversionError, page_numbers, require
from .raster import validate_dimensions


def integer(obj, key, default=None):
    entry = obj.props.get(key)
    return entry.value if entry and isinstance(entry.value, int) else default


def points(obj, key, default=0):
    n = ink._f32(obj.props.get(key))
    return n * 36 if n is not None and math.isfinite(n) else default


def ordered_pages(store, log):
    spaces = {s.gosid: s for s in store.object_spaces if ink._find_page_node(s)}
    root = store.root_space
    section = (
        next((o for o in root.objects.values() if o.jcid == 0x60007), None)
        if root
        else None
    )
    if section:
        order = []
        for oid in section.ref_array_at(ink.P_ELEMENT_CHILDREN) or []:
            series = root.objects.get(oid)
            if series and series.jcid == 0x60008:
                order.extend(s for s in series.osids if s in spaces)
        if order:
            return [spaces[s] for s in dict.fromkeys(order)]
    log("OneNote 未找到可用的节目录，按存储顺序读取页面。")
    return list(spaces.values())


def image_data(obj, space, store, data):
    for key in (0x1C3F, 0x34C8):
        container = space.objects.get(obj.ref_at(key))
        if not container:
            continue
        match = re.fullmatch(
            r"<ifndf>\{([0-9a-f-]+)\}", container.file_data_ref or "", re.I
        )
        if match and match[1].lower() in store.files:
            off, size = store.files[match[1].lower()]
            return data[off : off + size]
    return None


def image_element(obj, space, store, data, x, y):
    raw = image_data(obj, space, store, data)
    if not raw:
        return None
    width = points(obj, 0x34CD) or points(obj, 0x1C1B)
    height = points(obj, 0x34CE) or points(obj, 0x1C1C)
    mime = (
        "image/png"
        if raw.startswith(b"\x89PNG")
        else "image/jpeg"
        if raw.startswith(b"\xff\xd8\xff")
        else None
    )
    require("PIL")
    from PIL import Image

    with Image.open(io.BytesIO(raw)) as pic:
        validate_dimensions(*pic.size)
        if not mime or not width or not height:
            aspect = pic.width / pic.height
            width = width or (height * aspect if height else pic.width * 0.75)
            height = height or width / aspect
            if not mime:
                out = io.BytesIO()
                pic.convert("RGBA").save(out, format="PNG")
                raw = out.getvalue()
                mime = "image/png"
    if width <= 0 or height <= 0:
        raise ConversionError("OneNote 内嵌图片尺寸无效。")
    b64 = base64.b64encode(raw).decode("ascii")
    return (
        f'<image x="{x:g}" y="{y:g}" width="{width:g}" height="{height:g}" '
        f'preserveAspectRatio="none" xlink:href="data:{mime};base64,{b64}"/>',
        x + width,
        y + height,
    )


def paper(node, bounds):
    x, y, w, h = bounds
    rgba = integer(node, 0x1D2A)
    fill = f"#{rgba & 0xFFFFFF:06x}" if rgba is not None else "#ffffff"
    rect = f'x="{x:g}" y="{y:g}" width="{w:g}" height="{h:g}"'
    out = [f'<rect {rect} fill="{fill}"/>']
    mode = integer(node, 0x352D, 0)
    if not 1 <= mode <= 8:
        return out
    defaults = (9, 12, 16, 21, 10, 14, 20, 28)
    dx = points(node, 0x1CD7) or defaults[mode - 1]
    dy = points(node, 0x1CD4) or defaults[mode - 1]
    if min(dx, dy) < 0.1:
        return out
    c = integer(node, 0x1CD5, 0xFFCAEBFD) & 0xFFFFFF
    lines = f'<path d="M0 0H{dx:g}" stroke="#{c:06x}" fill="none" stroke-width=".7"/>'
    if mode >= 5:
        v = integer(node, 0x1CD8, c) & 0xFFFFFF
        lines += (
            f'<path d="M0 0V{dy:g}" stroke="#{v:06x}" fill="none" stroke-width=".7"/>'
        )
    out += [
        "<defs>",
        f'<pattern id="rules" width="{dx:g}" height="{dy:g}" patternUnits="userSpaceOnUse">',
        lines,
        "</pattern></defs>",
        f'<rect {rect} fill="url(#rules)"/>',
    ]
    return out


def inline_ink(obj, space, x, y):
    """Place pen runs within a paragraph. Blank runs do not consume an InkData ID."""
    refs = [
        space.objects[oid]
        for oid in obj.ref_array_at(0x3458) or []
        if oid in space.objects and space.objects[oid].jcid == ink.JCID_INK_DATA
    ]
    if not refs:
        return None
    encoded = obj.props.get(0x3499)
    sets = encoded.value[1] if encoded and isinstance(encoded.value, tuple) else []
    ptr = 0
    current = x
    line_y = y
    bottom = y
    right = x
    parts = []
    total = 0

    def emit(ref, settings):
        nonlocal current, bottom, right, total
        strokes = [
            ink._build_stroke(space, oid, 0, 0, 1, 1)
            for oid in ref.ref_array_at(ink.P_INK_STROKES) or []
        ]
        strokes = [s for s in strokes if s is not None and s.x]
        if not strokes:
            return
        left = min(min(s.x) for s in strokes)
        top = min(min(s.y) for s in strokes)
        w = max(max(s.x) for s in strokes) - left
        h = max(max(s.y) for s in strokes) - top
        # The pen stream may be thousands of points away from the page origin.
        # Each embedded run retains its own pen coordinate frame.
        origin_x = ink._f32(settings.get(0x349E)) if settings else None
        origin_y = ink._f32(settings.get(0x349F)) if settings else None
        ox = origin_x * 36 if origin_x is not None else left
        oy = origin_y * 36 if origin_y is not None else top
        dx, dy = current - ox, line_y - oy
        parts.append(f'<g transform="translate({dx:g} {dy:g})">')
        parts.extend(_stroke_element(s, 0, 0, 1, False) for s in strokes)
        parts.append("</g>")
        advance = ink._f32(settings.get(0x34A0)) if settings else None
        current += max(1, 36 * advance if advance is not None else w)
        right = max(right, left + dx + w + 2, current)
        bottom = max(bottom, top + dy + h + 2)
        total += len(strokes)

    for settings in sets:
        if settings.get(0x349E) is not None or settings.get(0x34A0) is not None:
            if ptr < len(refs):
                emit(refs[ptr], settings)
                ptr += 1
        elif settings.get(0x1C27) is not None:
            current += 36 * (ink._f32(settings.get(0x1C27)) or 0)
        elif settings.get(0x344E) and settings.get(0x344E).value == 2:
            current = x
            line_y = bottom + 2
    for ref in refs[ptr:]:
        emit(ref, None)
    return "".join(parts), right, bottom, total


def render_page(space, store, data, log):
    root, node = ink._find_page_node(space)
    back, marks = [], []
    seen = set()
    text_rows = {}
    warnings = set()
    xmin = ymin = 0.0
    xmax = points(node, ink.P_PAGE_WIDTH, 612) or 612
    ymax = points(node, ink.P_PAGE_HEIGHT, 792) or 792
    strokes_count = 0

    def cover(x, y, right, bottom):
        nonlocal xmin, ymin, xmax, ymax
        if not all(math.isfinite(v) for v in (x, y, right, bottom)):
            raise ConversionError("OneNote 页面包含无效坐标。")
        xmin, ymin, xmax, ymax = (
            min(xmin, x),
            min(ymin, y),
            max(xmax, right),
            max(ymax, bottom),
        )

    def walk(oid, base_x, base_y, depth=0):
        nonlocal strokes_count
        if oid in seen or depth > 64 or oid not in space.objects:
            return
        obj = space.objects[oid]
        if obj.jcid == ink.JCID_INK_CONTAINER:
            strokes = []
            ink._collect_ink(space, oid, base_x, base_y, strokes, seen)
            for s in strokes:
                if not s.x:
                    continue
                widths = s.channels.get(Channel.WIDTH) or [s.appearance.width or 1]
                half = max(max(widths) / 2, 0.5)
                cover(
                    min(s.x) - half, min(s.y) - half, max(s.x) + half, max(s.y) + half
                )
                marks.append(_stroke_element(s, 0, 0, 1, False))
                strokes_count += 1
            return
        seen.add(oid)
        x = base_x + points(obj, ink.P_OFFSET_HORIZ)
        y = base_y + points(obj, ink.P_OFFSET_VERT)
        if obj.jcid == 0x60011:
            pic = image_element(obj, space, store, data, x, y)
            if pic:
                tag, right, bottom = pic
                (back if integer(obj, 0x1D13) else marks).append(tag)
                cover(x, y, right, bottom)
            else:
                warnings.add("存在未能定位的外链或旧版图片。")
            return
        if obj.jcid == ink.JCID_RICH_TEXT:
            top = text_rows.get((x, y), y)
            entry = obj.props.get(ink.P_RICH_TEXT_UNICODE)
            if entry and isinstance(entry.value, bytes):
                text = ink._utf16(entry.value).replace("\ufffc", "")
                # Strip characters that XML 1.0 cannot represent.
                text = re.sub(r"[\x00-\x08\x0b\x0c\x0e-\x1f\ufffe\uffff]", "", text)
                for line in text.splitlines():
                    top += 14
                    marks.append(
                        f'<text x="{x:g}" y="{top:g}" font-size="12">{escape(line)}</text>'
                    )
                    cover(
                        x,
                        top - 14,
                        x + sum(12 if ord(c) > 255 else 7 for c in line),
                        top + 3,
                    )
                text_rows[(x, y)] = top
            inline = inline_ink(obj, space, x, top)
            if inline:
                element, right, bottom, count = inline
                marks.append(element)
                cover(x, top, right, bottom)
                strokes_count += count
                text_rows[(x, y)] = bottom + 2
        # Follow content edges only. OCR caches and old object revisions are not display layers.
        for key in (0x1D5F, ink.P_ELEMENT_CHILDREN, ink.P_CONTENT_CHILDREN):
            for child in obj.ref_array_at(key) or []:
                walk(child, x, y, depth + 1)

    walk(root, 0, 0)
    # Unreachable containers may be historical revisions, not visible content.
    for oid, obj in space.objects.items():
        if obj.jcid == ink.JCID_INK_CONTAINER and oid not in seen:
            warnings.add("有未定位的笔迹容器（可能为行内对象或历史版本）。")
            break
    if warnings:
        log("OneNote 页面兼容性：" + " ".join(sorted(warnings)))
    w, h = xmax - xmin, ymax - ymin
    bounds = (xmin, ymin, w, h)
    head = (
        f'<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" '
        f'viewBox="{xmin:g} {ymin:g} {w:g} {h:g}" width="{w:g}" height="{h:g}">'
    )
    log(f"已生成 {strokes_count} 条 OneNote 笔画。")
    return "\n".join([head, *paper(node, bounds), *back, *marks, "</svg>"])


def onenote_pages(path, selection, log):
    data = path.read_bytes()
    store = parse_onestore(data)
    pages = ordered_pages(store, log)
    for n in page_numbers(selection, len(pages)):
        log(f"OneNote 第 {n}/{len(pages)} 页")
        value = render_page(pages[n - 1], store, data, log).encode("utf-8")
        if len(value) > MAX_VECTOR_BYTES:
            raise ConversionError("OneNote page vector output is too large.", code="limits_exceeded")
        yield n, len(pages), value


def convert_one(path, work, opts, log):
    for n, _, value in onenote_pages(path, opts.pages, log):
        svg = work / f"page-{n:04d}.svg"
        svg.write_bytes(value)
        yield n, svg, None
        svg.unlink()
