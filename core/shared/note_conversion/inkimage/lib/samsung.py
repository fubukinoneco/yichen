"""Samsung page manifest, native renderer and separately placed PDF paper."""

from __future__ import annotations

import base64
import math
import re
import struct
import subprocess
import zipfile
import xml.etree.ElementTree as ET
from collections import defaultdict, deque

from .core import MAX_VECTOR_BYTES, ConversionError, page_numbers, require


class Cursor:
    def __init__(self, data):
        self.data, self.pos = data, 0

    def take(self, n):
        if n < 0 or self.pos + n > len(self.data):
            raise ConversionError("三星索引或纸张定位记录不完整。")
        start = self.pos
        self.pos += n
        return self.data[start : self.pos]

    def values(self, fmt):
        return struct.unpack(fmt, self.take(struct.calcsize(fmt)))

    def short(self):
        return self.values("<H")[0]

    def word(self):
        return self.values("<I")[0]

    def string(self):
        return self.take(self.short() * 2).decode("utf-16-le")

    def mask(self):
        return int.from_bytes(self.take(self.take(1)[0]), "little")


def page_entries(z):
    names = sorted(n for n in z.namelist() if n.endswith(".page"))
    if "pageIdInfo.dat" not in z.namelist():
        return names
    by_uuid = defaultdict(deque)
    for name in names:
        with z.open(name) as stream:
            # Use the UUID *inside* the header, as the Samsung reader does.
            prefix = stream.read(8)
            layer, flex = struct.unpack("<II", prefix)
            size = flex or layer
            if not 8 <= size <= 1024 * 1024:
                raise ConversionError("三星页面固定头长度无效。")
            header = Cursor(prefix + stream.read(size - 8))
        header.pos = 8
        header.mask()
        header.mask()
        header.take(20)
        by_uuid[header.string()].append(name)
    r = Cursor(z.read("pageIdInfo.dat"))
    r.take(32)
    order = []
    for _ in range(r.short()):
        uid = r.string()
        r.take(32)
        if by_uuid[uid]:
            order.append(by_uuid[uid].popleft())
    claimed = set(order)
    return order + [n for n in names if n not in claimed]


def media_names(z):
    names = z.namelist()
    bindings = {}

    def add(i, name):
        bindings[i] = None if i in bindings else name

    if "media/mediaInfo.dat" in names:
        r = Cursor(z.read("media/mediaInfo.dat"))
        if r.word() <= 3001:
            raise ConversionError("尚未支持此旧版三星媒体索引。")
        for _ in range(r.short()):
            item = Cursor(r.take(r.word()))
            add(item.word(), "media/" + item.string())
    else:
        for name in names:
            match = re.match(r"media/(\d+)@", name)
            if match:
                add(int(match[1]), name)
    return bindings


def pdf_records(z, entry):
    with z.open(entry) as stream:
        header = stream.read(8)
        layer, flex = struct.unpack("<II", header)
        if flex == 0:
            return []
        if not 8 <= flex <= layer <= 8 * 1024 * 1024:
            raise ConversionError("纸张元数据的长度超出可校验范围。")
        data = header + stream.read(layer - 8)
    r = Cursor(data)
    r.pos = 8
    r.mask()
    bits = r.mask()
    if not bits & 256:
        return []
    r.take(20)
    r.string()
    r.take(8)
    if r.pos + 4 > flex:
        raise ConversionError("缺少纸张矩形的编码版本。")
    version = r.word()
    r.pos = flex
    if bits & 1:
        r.take(32)
    if bits & 2:
        for _ in range(r.short()):
            r.string()
    if bits & 4:
        r.string()
    for k in range(3, 8):
        if bits & (1 << k):
            r.word()
    records = []
    for _ in range(r.short()):
        bind, index = r.values("<ii")
        box = r.values("<4i" if version >= 2034 else "<4f")
        records.append((bind, index, box))
    return records


def add_paper(z, entry, svg_path, log):
    records = pdf_records(z, entry)
    if not records:
        return
    pymupdf = require("pymupdf")

    bindings = media_names(z)
    layers = []
    opened = {}
    try:
        for bind, index, box in records:
            name = bindings.get(bind)
            if name not in z.namelist():
                raise ConversionError(f"找不到 PDF 底图资源 {bind}。")
            if name not in opened:
                opened[name] = pymupdf.open(stream=z.read(name), filetype="pdf")
            doc = opened[name]
            if not 0 <= index < len(doc):
                raise ConversionError(f"PDF 底图页码 {index + 1} 无效。")
            x, y, right, bottom = box
            w, h = right - x, bottom - y
            if not all(math.isfinite(v) for v in box) or min(w, h) <= 0:
                raise ConversionError("文件中缺少有效的 PDF 底图放置范围。")
            paper = doc[index].get_svg_image(text_as_path=True)
            encoded = base64.b64encode(paper.encode("utf-8")).decode("ascii")
            # Independent image namespace avoids collisions between PDF glyph/clip IDs.
            layers.append(
                f'<image xmlns:xlink="http://www.w3.org/1999/xlink" x="{x}" y="{y}" '
                f'width="{w}" height="{h}" preserveAspectRatio="xMidYMid meet" '
                f'xlink:href="data:image/svg+xml;base64,{encoded}"/>'
            )
    finally:
        for doc in opened.values():
            doc.close()
    svg = svg_path.read_text(encoding="utf-8")
    bg = re.match(r"\s*<svg\b[^>]*>\s*<rect\b[^>]*?/>", svg)
    if not bg:
        raise ConversionError("不能确定 PDF 底图与笔迹的图层顺序。")
    svg_path.write_text(
        svg[: bg.end()] + "".join(layers) + svg[bg.end() :], encoding="utf-8"
    )
    log(f"已按页内定位合成 {len(layers)} 个 PDF 底图。")


def ink_over_pictures(path):
    """Partition the pinned renderer's placed-image elements and visible foreground.

    The native 1.0.1 renderer emits placed media via render_image(). Pen textures in
    definitions are paint resources, not placed pictures. Retain group transforms,
    nested SVG viewports, clipping and inherited styles in both paint passes.
    """
    ns = "http://www.w3.org/2000/svg"

    def q(name):
        return f"{{{ns}}}{name}"

    root = ET.parse(path).getroot()
    defs_tags = {
        q(n)
        for n in (
            "defs",
            "clipPath",
            "mask",
            "pattern",
            "filter",
            "style",
            "title",
            "desc",
            "metadata",
            "symbol",
            "linearGradient",
            "radialGradient",
            "marker",
        )
    }
    groups = {q(n) for n in ("svg", "g", "a")}
    count = 0

    def split(node):
        nonlocal count
        if node.tag == q("image"):
            count += 1
            return node, None
        if node.tag not in groups:
            return None, node
        below, above = [], []
        for child in node:
            low, high = split(child)
            if low is not None:
                below.append(low)
            if high is not None:
                above.append(high)
        if not below:
            return None, node
        if not above:
            return node, None
        clone = ET.Element(node.tag, dict(node.attrib))
        clone.attrib.pop("id", None)
        clone.extend(below)
        node[:] = above
        return clone, node

    paper, pictures, foreground = [], [], []
    for idx, node in enumerate(root):
        if (
            node.tag in defs_tags
            or (idx == 0 and node.tag == q("rect"))
            or "data-page-template" in node.attrib
        ):
            paper.append(node)
            continue
        low, high = split(node)
        if low is not None:
            pictures.append(low)
        if high is not None:
            foreground.append(high)
    if count:
        root[:] = paper
        ET.SubElement(root, q("g"), {"data-inkimage-layer": "pictures"}).extend(
            pictures
        )
        ET.SubElement(root, q("g"), {"data-inkimage-layer": "foreground"}).extend(
            foreground
        )
        ET.register_namespace("", ns)
        ET.register_namespace("xlink", "http://www.w3.org/1999/xlink")
        ET.ElementTree(root).write(path, encoding="utf-8", xml_declaration=False)
    return count


def _visible_paper_entries(z, entries, visible_count):
    if len(entries) == visible_count:
        return entries
    # Layout can repaginate the stored records. Do not bind a PDF background
    # to a visible index unless both sides of the original mapping agree.
    if any(pdf_records(z, entry) for entry in entries):
        raise ConversionError("Cannot verify PDF background positions for repaginated Samsung notes.")
    return None


def convert_samsung(path, work, opts, log, *, program):
    with zipfile.ZipFile(path) as z:
        entries = page_entries(z)
        page_numbers("all", len(entries))
        selected = None
        selected_entries = None
        paper_entries = None
        visible_count = None
        # A single-page read renders that page first. The pinned CLI reports
        # visible count before it resolves the selection.
        single = re.fullmatch(r"[0-9]{1,3}", opts.pages)
        group = [int(single[0])] if single else [1]
        done = 0
        seen_warnings = set()
        while group:
            raw = work / "samsung.svg"
            cmd = [
                str(program),
                str(path),
                "--pages",
                ",".join(map(str, group)),
                "-o",
                str(raw),
            ]
            with (work / "samsung.log").open("w+b") as report_file:
                result = subprocess.run(
                    cmd, stdout=report_file, stderr=subprocess.STDOUT,
                    stdin=subprocess.DEVNULL, cwd=work, timeout=45,
                    creationflags=subprocess.CREATE_NO_WINDOW if hasattr(subprocess, "CREATE_NO_WINDOW") else 0,
                )
                if report_file.tell() > 2 * 1024**2:
                    raise ConversionError("Samsung conversion report is too large.", code="limits_exceeded")
                report_file.seek(0)
                report = report_file.read().decode("utf-8", "replace")
            total = re.search(r"(?m)^([0-9]+) visible page\(s\), [0-9]+ stored page record\(s\)\s*$", report)
            if result.returncode:
                if selected is None and total:
                    page_numbers(opts.pages, int(total[1]))
                tail = report.strip().splitlines()[-1:] or [str(result.returncode)]
                raise ConversionError("三星解析失败：" + tail[0])
            if not total:
                raise ConversionError("三星解析器结果中缺少可见页数；请使用随包版本。")
            if selected is None:
                visible_count = int(total[1])
                selected = page_numbers(opts.pages, visible_count)
                paper_entries = _visible_paper_entries(z, entries, visible_count)
                log(f"三星笔记：{total[1]} 个可见页，{len(entries)} 个存储页记录。")
                if paper_entries is not None:
                    selected_entries = {paper_entries[n - 1] for n in selected}
                if group[0] not in selected:
                    raw.unlink()
                    group = selected[:4]
                    continue
            elif visible_count != int(total[1]):
                raise ConversionError("Samsung visible page count changed during conversion.")
            for line in report.splitlines():
                if not line.startswith("Warning") or line in seen_warnings:
                    continue
                entry = re.match(r"Warning \[[^\]]+\] (.+?\.page):", line)
                if entry and selected_entries is not None and entry[1] not in selected_entries:
                    continue
                seen_warnings.add(line)
                log("解析器提示：" + line)
            for n in group:
                rendered = raw if len(group) == 1 else work / f"samsung_page{n - 1}.svg"
                if not rendered.is_file() or rendered.stat().st_size > MAX_VECTOR_BYTES:
                    raise ConversionError(f"解析器没有生成第 {n} 页。")
                detail = re.search(rf"(?m)^\s*Page {n - 1}: (.+)", report)
                if detail:
                    log(f"第 {n} 页：{detail[1]}")
                if opts.samsung_order == "ink-top":
                    count = ink_over_pictures(rendered)
                    if count:
                        log(f"第 {n} 页：已将笔迹置于 {count} 个插图对象之上。")
                try:
                    if paper_entries is not None:
                        add_paper(z, paper_entries[n - 1], rendered, log)
                except (
                    ConversionError,
                    ValueError,
                    KeyError,
                    struct.error,
                    RuntimeError,
                ) as e:
                    # An omitted paper layer would change the meaning of the ink.
                    raise ConversionError(f"第 {n} 页的底图无法完整合成：{e}") from e
                yield n, visible_count, rendered
                rendered.unlink()
            done += len(group)
            group = selected[done : done + 4]
