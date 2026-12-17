"""Admit only passive, self-contained renderer output before creating a DOCX part."""
from __future__ import annotations

import base64
import io
import math
import re
import xml.etree.ElementTree as ET

from .inkimage.lib.core import MAX_VECTOR_BYTES, ConversionError, Options, require
from .inkimage.lib.output import fit_preview_size, native_fallback_size
from .inkimage.lib.raster import validate_dimensions

_NS = "http://www.w3.org/2000/svg"
_XLINK = "http://www.w3.org/1999/xlink"
ET.register_namespace("", _NS)
ET.register_namespace("xlink", _XLINK)

_TAGS = frozenset({
    "a", "circle", "clipPath", "defs", "desc", "ellipse", "filter", "g", "image",
    "line", "linearGradient", "marker", "mask", "metadata", "path", "pattern",
    "polygon", "polyline", "radialGradient", "rect", "stop", "style", "svg",
    "symbol", "text", "textPath", "title", "tspan", "use", "feBlend",
    "feColorMatrix", "feComponentTransfer", "feComposite", "feFlood",
    "feFuncA", "feFuncB", "feFuncG", "feFuncR", "feGaussianBlur", "feMerge",
    "feMergeNode", "feOffset",
})
_DATA = re.compile(r"data:image/(png|jpeg|gif|webp|svg\+xml);base64,([A-Za-z0-9+/=\s]+)\Z")
_FRAGMENT = re.compile(r"#[A-Za-z0-9_.:-]+\Z")
_URL = re.compile(r"""url\s*\(\s*(['"]?)(#[A-Za-z0-9_.:-]+)\1\s*\)""", re.IGNORECASE)
_TEXT_CONTAINERS = frozenset({"text", "tspan", "textPath"})
_LINK_ATTRIBUTES = frozenset({"href", "target", "download", "ping", "rel", "referrerpolicy", "hreflang", "type"})
_SAMSUNG_FONT_FACE = re.compile(
    r'@font-face\{font-family:"sdocx-face-[a-f0-9]{64}";font-weight:[0-9]{1,4};'
    r'font-style:(?:normal|italic|oblique);src:url\("data:font/(?:ttf|otf);base64,'
    r'([A-Za-z0-9+/=]+)"\) format\("(?:truetype|opentype)"\)\}'
)


def _passive_value(value: str, *, css: bool) -> None:
    if css and any(item in value for item in ("@", "\\", "/*")):
        raise ConversionError("Renderer generated unsupported CSS.")
    if re.search(r"url\s*\(", _URL.sub("", value), re.IGNORECASE):
        raise ConversionError("Renderer generated a non-local SVG reference.")


def _passive_style(value: str) -> None:
    # The pinned Samsung renderer embeds its own font subset with this exact grammar.
    def validate_font(match: re.Match[str]) -> str:
        if len(match[1]) > 8 * 1024**2:
            raise ConversionError("Embedded font subset is too large.", code="limits_exceeded")
        font = base64.b64decode(match[1], validate=True)
        if not font.startswith((b"\x00\x01\x00\x00", b"OTTO")):
            raise ConversionError("Renderer generated an invalid font subset.")
        return ""

    _passive_value(_SAMSUNG_FONT_FACE.sub(validate_font, value), css=True)


def _href(value: str, tag: str, nesting: int) -> str:
    if _FRAGMENT.fullmatch(value):
        return value
    match = _DATA.fullmatch(value)
    if tag != "image" or not match:
        raise ConversionError("Renderer generated a non-local SVG reference.")
    kind, payload = match.groups()
    raw = base64.b64decode("".join(payload.split()), validate=True)
    if kind == "svg+xml":
        if nesting >= 2:
            raise ConversionError("Nested SVG depth is outside the supported limit.", code="limits_exceeded")
        nested = _parse_vector(raw, nesting + 1)
        raw = ET.tostring(nested, encoding="utf-8")
        return f"data:image/svg+xml;base64,{base64.b64encode(raw).decode('ascii')}"
    from PIL import Image

    with Image.open(io.BytesIO(raw), formats=[kind.upper()]) as image:
        validate_dimensions(*image.size)
        if getattr(image, "n_frames", 1) != 1:
            raise ConversionError("Animated image cannot be used as a native page layer.")
    return value


def _parse_vector(value: bytes, nesting: int = 0) -> ET.Element:
    if len(value) > MAX_VECTOR_BYTES:
        raise ConversionError("Vector page is too large.", code="limits_exceeded")
    if b"<!DOCTYPE" in value or b"<!ENTITY" in value or b"\0" in value:
        raise ConversionError("Unsupported SVG markup.")
    try:
        root = ET.fromstring(value)
    except ET.ParseError as exc:
        raise ConversionError("Renderer did not produce XML.") from exc
    if root.tag != f"{{{_NS}}}svg":
        raise ConversionError("Renderer did not produce an SVG page.")
    stack = [(root, 0, None)]
    count = 0
    while stack:
        node, depth, parent_tag = stack.pop()
        count += 1
        if depth > 64 or count > 240_000:
            raise ConversionError("Vector page structure is too large.", code="limits_exceeded")
        namespace, _, tag = node.tag.rpartition("}")
        if namespace != "{" + _NS or tag not in _TAGS:
            raise ConversionError("Renderer generated an unsupported SVG element.")
        link = tag == "a"
        if link:
            # SVG text layout skips groups: a detached inline link needs a
            # text span, while a link wrapping shapes remains a plain group.
            tag = "tspan" if parent_tag in _TEXT_CONTAINERS else "g"
            node.tag = f"{{{_NS}}}{tag}"
        if tag == "style" and node.text:
            _passive_style(node.text)
        for key, item in list(node.attrib.items()):
            local = key.rsplit("}", 1)[-1]
            if link and (key in _LINK_ATTRIBUTES or key.startswith(f"{{{_XLINK}}}")):
                node.attrib.pop(key)
            elif local == "href" and key in ("href", f"{{{_XLINK}}}href"):
                node.set(key, _href(item, tag, nesting))
            elif local.lower().startswith("on") or local in {"href", "base", "src"}:
                raise ConversionError("Renderer generated an unsupported active SVG attribute.")
            else:
                _passive_value(item, css=local == "style")
        stack.extend((child, depth + 1, tag) for child in node)
    return root


def safe_vector(value: bytes) -> bytes:
    return ET.tostring(_parse_vector(value), encoding="utf-8")


def _page_geometry(root: ET.Element) -> tuple[float, float]:
    view = root.get("viewBox")
    if view:
        x, y, width, height = (float(v) for v in view.replace(",", " ").split())
    else:
        x = y = 0
        width, height = (float(root.attrib[name].removesuffix("px").removesuffix("pt")) for name in ("width", "height"))
        root.set("viewBox", f"0 0 {width:g} {height:g}")
    if (not all(math.isfinite(v) and abs(v) <= 1_000_000 for v in (x, y, width, height))
            or min(width, height) <= 0):
        raise ConversionError("Invalid SVG page geometry.")
    return width, height


def _render(root: ET.Element) -> bytes:
    return require("resvg_py").svg_to_bytes(svg_string=ET.tostring(root, encoding="unicode"))


def vector_and_bitmap(value: bytes, opts: Options) -> tuple[bytes, bytes]:
    root = _parse_vector(value)
    width, height = _page_geometry(root)
    size = native_fallback_size(width, height, opts)
    vector = ET.tostring(root, encoding="utf-8")
    root.set("width", str(size[0]))
    root.set("height", str(size[1]))
    return vector, _render(root)


def render_vector_preview(value: bytes, box, max_edge: int, *, keep_traced_bitmap=False) -> bytes | None:
    root = _parse_vector(value)
    if keep_traced_bitmap and "data-inkimage-trace" in root.attrib:
        return None
    width, height = _page_geometry(root)
    fit_preview_size(width, height, max_edge)
    left, top, right, bottom = box
    region = width * left, height * top, width * (right - left), height * (bottom - top)
    pw, ph = fit_preview_size(*region[2:], max_edge)
    # Nest the full viewport so percentage sizes and a non-zero source viewBox
    # keep the same meaning at page and crop scale.
    outer = ET.Element(f"{{{_NS}}}svg", {
        "width": str(pw), "height": str(ph), "preserveAspectRatio": "none",
        "viewBox": " ".join(format(part, ".12g") for part in region),
    })
    # The outer crop already clips inside the source page. A redundant inner
    # viewport clip can drop artwork under nested clip paths in resvg.
    root.attrib.update(x="0", y="0", width=str(width), height=str(height), overflow="visible")
    outer.append(root)
    return _render(outer)
