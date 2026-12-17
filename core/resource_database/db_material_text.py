"""Extract the reading flow of local text, Word and EPUB documents."""

from __future__ import annotations

import base64
import codecs
import html
import mimetypes
import posixpath
import re
import xml.etree.ElementTree as ET
from pathlib import Path, PurePosixPath
from urllib.parse import unquote, unquote_to_bytes, urlsplit
from zipfile import ZipFile

from .db_material_common import (
    Block, Document, MaterialError, Picture, TARGET_BLOCK_CHARS, TXT_SOURCE_SEPARATORS_SINCE, Text, Unit, group_blocks,
    text_blocks,
)


def _tag(node: ET.Element) -> str:
    return node.tag.rsplit("}", 1)[-1]


def _attr(node: ET.Element, name: str, default: str = "") -> str:
    return next((value for key, value in node.attrib.items() if key.rsplit("}", 1)[-1] == name), default)


def _child(node: ET.Element, name: str) -> ET.Element | None:
    return next((item for item in node if _tag(item) == name), None)


def _section(node: ET.Element, name: str) -> ET.Element | None:
    return next((item for item in node.iter() if _tag(item) == name), None)


def _member(archive: ZipFile, name: str, *, image: bool = False) -> bytes:
    try:
        info = archive.getinfo(name)
        if info.file_size > (128 if image else 64) * 1024 * 1024:
            raise MaterialError("material_part_too_large", f"Document part is too large: {name}")
        payload = archive.read(info)
    except KeyError as exc:
        raise MaterialError("material_part_missing", f"Document requires missing part: {name}") from exc
    if image and not payload:
        raise MaterialError("material_image_missing", f"Document image is empty: {name}")
    return payload


def _part(base: str, target: str) -> str | None:
    ref = urlsplit(target)
    if ref.scheme or ref.netloc or not ref.path:
        return None
    target_path = unquote(ref.path)
    if "\\" in target_path or "\x00" in target_path:
        return None
    combined = target_path.lstrip("/") if target_path.startswith("/") else posixpath.join(posixpath.dirname(base), target_path)
    name = posixpath.normpath(combined)
    return name if name not in {".", ".."} and not name.startswith("../") else None


def _zip_picture(archive: ZipFile, part: str, alt: str) -> Picture:
    suffix = PurePosixPath(part).suffix
    return Picture(lambda: _member(archive, part, image=True), suffix, alt, source_ref=part)


def _figure_reference(ref: str) -> Text:
    return Text(f"[External image reference not imported: {ref}]", "figure_reference")


def _missing_picture(reference: str) -> bytes:
    raise MaterialError("material_image_missing", f"Word image relationship is missing: {reference}")


def decode_material_text(text: bytes, *, allow_gb18030: bool = False) -> str:
    if text.startswith((codecs.BOM_UTF32_BE, codecs.BOM_UTF32_LE)):
        return text.decode("utf-32")
    if text.startswith((codecs.BOM_UTF16_BE, codecs.BOM_UTF16_LE)):
        return text.decode("utf-16")
    try:
        value = text.decode("utf-8-sig")
    except UnicodeDecodeError:
        if not allow_gb18030:
            raise
        value = text.decode("gb18030")
    if "\x00" in value:
        raise MaterialError("text_encoding_unknown", "Use a UTF-8, BOM-marked UTF-16/32 or GB18030 text file")
    return value


TXT_READER_REVISION = TXT_SOURCE_SEPARATORS_SINCE
_CN_NUM = r"[0-9\uff10-\uff19\u3007\u96f6\u4e00\u4e8c\u4e09\u56db\u4e94\u516d\u4e03\u516b\u4e5d\u5341\u767e\u5343\u4e24\u5169\u5eff\u5345]+"
_CN_SECTION = re.compile(rf"\u7b2c[ \t]*{_CN_NUM}[ \t]*(?P<kind>[\u5377\u90e8\u7bc7\u7ae0\u56de\u7bc0\u8282\u8f2f\u8f91])"
                         r"(?:(?:[\s:\uff1a\u3001\u2013\u2014-]+)(?P<title>\S.*))?")
_CN_VOLUME = re.compile(rf"(?:[\u5377\u90e8\u7bc7]\s*(?:\u7b2c)?{_CN_NUM}|[\u4e0a\u4e2d\u4e0b]\u5377)"
                        r"(?:[\s:\uff1a\u3001\u2013\u2014-]+\S.*)?")
_CN_NUMBERED = re.compile(rf"(?:(?P<ordered>{_CN_NUM})\u3001|[\(\uff08](?P<bracket>{_CN_NUM})[\)\uff09])"
                          r"\s*(?P<title>[^\W\d_].*)")
_EN_SMALL = "one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen".split()
_EN_NUMBER = (r"(?:\d+(?:\.\d+)*|(?-i:[IVXLCDM]{1,8})|" + "|".join(_EN_SMALL)
              + r"|(?:twenty|thirty|forty|fifty|sixty|seventy|eighty|ninety)(?:[- ](?:"
              + "|".join(_EN_SMALL[:9]) + r"))?)")
_EN_SECTION = re.compile(rf"(?P<kind>chapter|part|book|volume|section)\s+{_EN_NUMBER}"
                         r"(?:(?P<separator>\s*[:.\u2013\u2014-]\s*|[ \t]+)(?P<title>.*))?", re.IGNORECASE)
_NUMBERED = re.compile(r"(?P<number>\d{1,3}(?:\.\d{1,3}){0,4}|[IVXLCDM]{1,8})"
                       r"(?P<separator>[.)\uff0e]\s*|\s+)(?P<title>[^\W\d_].*)")
_ATX = re.compile(r" {0,3}(#{1,6})[ \t]+(\S.*?)\s*")
_SETEXT = re.compile(r"(?:=+|-+)[ \t]*")
_FENCE = re.compile(r" {0,3}(`{3,}|~{3,})(.*)")
_DOT_LEADER = re.compile(r"(?:(?:[.\u00b7]\s*){3,}|\u2026{2,})\s*(?:\d+|[ivxlcdm]+)\s*$", re.IGNORECASE)
_CONTENTS_NAMES = {"contents", "table of contents", "\u76ee\u5f55", "\u76ee\u9304"}
_SECTION_NAMES = _CONTENTS_NAMES | {
    "abstract", "acknowledgments", "acknowledgements", "appendix", "bibliography", "conclusion", "conclusions",
    "discussion", "epilogue", "foreword", "findings", "introduction", "literature review", "materials and methods",
    "methodology", "methods", "preface", "prologue", "references", "research design", "results", "summary",
    "theoretical framework", "works cited", "\u6458\u8981", "\u524d\u8a00", "\u5e8f\u8a00", "\u7dd2\u8ad6", "\u7eea\u8bba",
    "\u5f15\u8a00", "\u7ed3\u8bba", "\u7d50\u8ad6", "\u53c2\u8003\u6587\u732e", "\u53c3\u8003\u6587\u737b",
    "\u81f4\u8c22", "\u81f4\u8b1d", "\u9644\u5f55", "\u9644\u9304",
}


def _short_title(value: str) -> bool:
    return (0 < len(value) <= 150 and not value.endswith((".", "!", "\u3002", "\uff01", "\uff1b", ";", ",", "\uff0c"))
            and not _DOT_LEADER.search(value))


def _plain_heading(raw: str, *, standalone: bool) -> tuple[int, str, bool] | None:
    if match := _ATX.fullmatch(raw):
        title = re.sub(r"[ \t]+#+$", "", match[2])
        if not _DOT_LEADER.search(title):
            return len(match[1]), title, False
        return None
    line = raw.strip()
    if not _short_title(line):
        if line.endswith(".") and (marker := _EN_SECTION.fullmatch(line[:-1])) and not marker["title"]:
            return {"chapter": 2, "section": 3}.get(marker["kind"].lower(), 1), line, False
        return None
    if match := _CN_SECTION.fullmatch(line):
        kind = match["kind"]
        level = 3 if kind in "\u7bc0\u8282" else 2 if kind in "\u7ae0\u56de" else 1
        return level, line, False
    if _CN_VOLUME.fullmatch(line):
        return 1, line, False
    if match := _EN_SECTION.fullmatch(line):
        title = match["title"] or ""
        separator = match["separator"] or ""
        if title and separator.isspace() and title[0].islower():
            return None
        kind = match["kind"].lower()
        return {"chapter": 2, "section": 3}.get(kind, 1), line, bool(separator.strip())
    if not standalone:
        return None
    if line.casefold() in _SECTION_NAMES or re.fullmatch(r"appendix [A-Z0-9]+", line, re.I):
        return 1, line, False
    if match := _CN_NUMBERED.fullmatch(line):
        number = match["ordered"] or match["bracket"]
        if (not number.isdecimal() or len(number) < 3) and (match["ordered"] or not number.isdecimal()
                or re.match(r"[\u3400-\u9fff]", match["title"])):
            return 2, line, False
    if match := _NUMBERED.fullmatch(line):
        number, title = match["number"], match["title"]
        if re.match(r"[A-Za-z]\.(?:\s|[,\u2019])", title):
            return None
        if title.casefold() in _SECTION_NAMES or (not match["separator"].isspace() or "." in number) and not title[0].islower():
            return min(6, 2 + number.count(".")), line, False
    return None


def _plain_structure(lines: list[str]) -> dict[int, tuple[int, int, str]]:
    headings = {}
    fence = ""
    in_contents = False
    index = 0
    while index < len(lines):
        raw = lines[index].rstrip("\n")
        if match := _FENCE.fullmatch(raw):
            mark = match[1]
            if not fence:
                fence = mark
            elif mark.startswith(fence) and not match[2].strip():
                fence = ""
            index += 1
            continue
        if fence:
            index += 1
            continue
        before = index == 0 or not lines[index - 1].strip()
        after = index + 1 == len(lines) or not lines[index + 1].strip()
        candidate = _plain_heading(raw, standalone=before and after)
        end = index + 1
        if not candidate and before and _short_title(raw.strip()) and end < len(lines) and _SETEXT.fullmatch(lines[end].strip()):
            candidate = (1 if lines[end].strip().startswith("=") else 2, raw.strip(), False)
            end += 1
        if candidate:
            level, title, can_wrap = candidate
            next_index = end
            while next_index < len(lines) and not lines[next_index].strip():
                next_index += 1
            following = lines[next_index].strip() if next_index < len(lines) else ""
            next_heading = _plain_heading(following, standalone=True)
            is_contents = title.casefold() in _CONTENTS_NAMES
            if is_contents:
                in_contents = True
            elif _DOT_LEADER.search(following) or (in_contents and (not following or next_heading is not None)):
                index = end
                continue
            else:
                in_contents = False
                # A colon and a short title line can identify wrapped chapter-title text without joining prose.
                continuation = (can_wrap and not next_heading and _short_title(following) and len(following) <= 100
                                and next_index - end <= 1 and (title.endswith(":") or len(title) >= 60)
                                and not following.startswith(("[", "(", "\u300c", "\u300e"))
                                and (title.endswith(":") or sum(word[:1].isupper() for word in following.split()) >= 3))
                if continuation:
                    title = f"{title} {following}"
                    end = next_index + 1
            headings[index] = (end, level, title)
        index = end
    return headings


def _plain_blocks(lines: list[str], headings: dict[int, tuple[int, int, str]]):
    start = 0
    index = 0
    while index < len(lines):
        heading = headings.get(index)
        if heading:
            if start < index:
                yield from _plain_body("".join(lines[start:index]))
            end, level, _title = heading
            yield Text("".join(lines[index:end]), "heading", level)
            start = index = end
            continue
        if (not lines[index].strip() and index > start and lines[index - 1].strip()):
            end = index + 1
            while end < len(lines) and not lines[end].strip():
                end += 1
            yield from _plain_body("".join(lines[start:end]))
            start = index = end
        else:
            index += 1
    if start < len(lines):
        yield from _plain_body("".join(lines[start:]))


def _plain_body(value: str):
    for start in range(0, len(value), TARGET_BLOCK_CHARS):
        yield Text(value[start:start + TARGET_BLOCK_CHARS])


def plain_document(source: Path) -> Document:
    try:
        content = decode_material_text(source.read_bytes(), allow_gb18030=True).replace("\r\n", "\n").replace("\r", "\n")
    except UnicodeDecodeError as exc:
        raise MaterialError("text_encoding_unknown", "Use a UTF-8, BOM-marked UTF-16/32 or GB18030 text file") from exc
    if not content.strip():
        return Document("", 0, [].__getitem__)
    lines = content.splitlines(keepends=True)
    headings = _plain_structure(lines)
    titles = iter(headings.values())
    units = []
    line = 1
    for _, blocks in group_blocks(_plain_blocks(lines, headings)):
        text = "".join(block.text for block in blocks)
        start_line, line = line, line + text.count("\n")
        final_line = max(start_line, line - int(text.endswith("\n")))
        title, details = "", {}
        if blocks[0].level is not None:
            _, level, title = next(titles)
            details = {"heading_level": level}
        units.append(Unit(f"Lines {start_line}-{final_line}", blocks,
                          "txt_contents" if title.casefold() in _CONTENTS_NAMES else "txt", title, details=details))
    return Document("", len(units), units.__getitem__)


def _relationships(archive: ZipFile, part: str) -> dict[str, tuple[str, bool, str]]:
    path = PurePosixPath(part)
    rels_name = str(path.parent / "_rels" / f"{path.name}.rels")
    if rels_name not in archive.namelist():
        return {}
    return {
        rel.attrib["Id"]: (rel.get("Target", ""), rel.get("TargetMode") == "External", rel.get("Type", ""))
        for rel in ET.fromstring(_member(archive, rels_name)) if "Id" in rel.attrib
    }


def _word_heading(para: ET.Element, styles: dict[str, int]) -> int | None:
    properties = _child(para, "pPr")
    if properties is None:
        return None
    outline = _child(properties, "outlineLvl")
    if outline is not None and (level := _attr(outline, "val")).isdigit() and int(level) < 9:
        return int(level) + 1
    style = _child(properties, "pStyle")
    return styles.get(_attr(style, "val")) if style is not None else None


def _word_styles(archive: ZipFile) -> dict[str, int]:
    styles = {f"Heading{i}": i for i in range(1, 10)}
    styles["Title"] = 1
    if "word/styles.xml" not in archive.namelist():
        return styles
    for style in ET.fromstring(_member(archive, "word/styles.xml")):
        props = _child(style, "pPr")
        outline = _child(props, "outlineLvl") if props is not None else None
        if outline is not None and (level := _attr(outline, "val")).isdigit() and int(level) < 9:
            styles[_attr(style, "styleId")] = int(level) + 1
    return styles


def _word_blocks(archive: ZipFile, part: str, root: ET.Element, styles: dict[str, int], role: str = "paragraph"):
    rels = _relationships(archive, part)

    def walk_structure(node: ET.Element, role: str):
        tag = _tag(node)
        if tag in {"del", "moveFrom", "pPr", "rPr"}:
            return
        if tag == "p":
            yield from read_paragraph(node, role)
        else:
            for child in node:
                yield from walk_structure(child, "table" if tag == "tbl" else role)

    def read_paragraph(para: ET.Element, role: str):
        level = _word_heading(para, styles)
        buffer: list[str] = []
        blocks: list[Block] = []

        def flush():
            value = "".join(buffer)
            buffer.clear()
            if value.strip():
                blocks.extend(text_blocks(value, "heading" if level is not None else role,
                                          level if not any(isinstance(block, Text) for block in blocks) else None))

        def walk(node: ET.Element):
            tag = _tag(node)
            if tag in {"pPr", "rPr", "del", "moveFrom", "instrText"}:
                return
            if tag == "AlternateContent":
                branch = next((item for item in node if _section(item, "blip") is not None
                               or _section(item, "imagedata") is not None), next(iter(node), None))
                if branch is not None:
                    walk(branch)
                return
            if tag == "t":
                buffer.append(node.text or "")
                return
            if tag == "tab":
                buffer.append("\t")
                return
            if tag in {"br", "cr"}:
                buffer.append("\n")
                return
            if tag in {"footnoteReference", "endnoteReference"}:
                buffer.append(f" [{tag.removesuffix('Reference')} {_attr(node, 'id')}] ")
                return
            if tag in {"drawing", "pict", "object"}:
                flush()
                props = _section(node, "docPr")
                alt = (_attr(props, "descr") or _attr(props, "title")) if props is not None else ""
                refs = [rid for src in node.iter() if _tag(src) in {"blip", "imagedata"}
                        if (rid := (_attr(src, "embed") or _attr(src, "link") or _attr(src, "id") or _attr(src, "relid")))]
                for rid in dict.fromkeys(refs):
                    if rid not in rels:
                        blocks.append(Picture(lambda ref=f"{part}#{rid}": _missing_picture(ref), "", alt))
                        continue
                    target, external, _ = rels[rid]
                    resolved = None if external else _part(part, target)
                    blocks.append(_zip_picture(archive, resolved, alt) if resolved else _figure_reference(target))
                textbox = _section(node, "txbxContent")
                if textbox is not None:
                    blocks.extend(walk_structure(textbox, role))
                if not refs and textbox is None:
                    blocks.append(Text(f"[Word drawing retained in layout.docx{': ' + alt if alt else ''}]", "figure_reference"))
                return
            for child in node:
                walk(child)

        walk(para)
        flush()
        yield from blocks

    yield from walk_structure(root, role)


def word_document(archive: ZipFile) -> Document:
    part = "word/document.xml"
    root = ET.fromstring(_member(archive, part))
    body = _child(root, "body")
    if body is None:
        raise MaterialError("material_document_invalid", "The Word package has no document body")
    title = ""
    if "docProps/core.xml" in archive.namelist():
        node = _section(ET.fromstring(_member(archive, "docProps/core.xml")), "title")
        title = (node.text or "").strip() if node is not None else ""
    styles = _word_styles(archive)
    units: list[Unit] = []

    def add(label: str, blocks):
        for number, (heading, group) in enumerate(group_blocks(blocks), 1):
            units.append(Unit(f"{label} {number}", group, "docx", heading))

    add("Document section", _word_blocks(archive, part, body, styles))
    supplemental = {"footnotes", "endnotes", "header", "footer"}
    seen = set()
    for target, external, relation in _relationships(archive, part).values():
        kind = relation.rsplit("/", 1)[-1]
        if external or kind not in supplemental or not (member := _part(part, target)) or member in seen:
            continue
        seen.add(member)
        section = ET.fromstring(_member(archive, member))
        if kind in {"footnotes", "endnotes"}:
            for note in section:
                if _attr(note, "type", "normal") == "normal":
                    add(f"{kind.removesuffix('s').title()} {_attr(note, 'id')}", _word_blocks(archive, member, note, styles, "note"))
        else:
            add(kind.title(), _word_blocks(archive, member, section, styles, kind))
    return Document(title, len(units), units.__getitem__)


_HTML_ENTITIES = re.compile(r"&([A-Za-z][A-Za-z0-9]*);")
_WEB_IMAGES = {"svg", "image", "img", "object"}
_HTML_HEADINGS = {f"h{i}" for i in range(1, 7)}
_HTML_BLOCKS = set("address article aside blockquote caption div dl dd dt figcaption figure footer header hr li ol main nav p pre section table tbody td th thead tr ul".split()) | _HTML_HEADINGS
_SKIP_HTML = {"head", "script", "style", "template", "iframe"}


def _xhtml(payload: bytes) -> ET.Element:
    try:
        return ET.fromstring(payload)
    except ET.ParseError:
        content = decode_material_text(payload)

        def entity(match: re.Match[str]) -> str:
            name = match[1]
            if name in {"lt", "gt", "amp", "apos", "quot"}:
                return match[0]
            return "".join(f"&#{ord(char)};" for char in html.unescape(match[0]))

        return ET.fromstring(_HTML_ENTITIES.sub(entity, content))


def _data_picture(uri: str, alt: str) -> Picture:
    header, separator, body = uri.partition(",")
    media = header.removeprefix("data:").split(";", 1)[0]
    if not separator or not media.startswith("image/"):
        raise MaterialError("material_image_invalid", "EPUB image contains an invalid inline data URI")
    suffix = mimetypes.guess_extension(media) or ""
    return Picture(base64.b64decode(unquote_to_bytes(body)) if header.endswith(";base64") else unquote_to_bytes(body), suffix, alt)


def _epub_picture(archive: ZipFile, member: str, ref: str, alt: str) -> Block:
    if ref.startswith("data:"):
        return _data_picture(ref, alt)
    resolved = _part(member, ref)
    return _zip_picture(archive, resolved, alt) if resolved else _figure_reference(ref)


def _epub_svg(archive: ZipFile, member: str, root: ET.Element) -> Picture:
    # Keep vector figures, but don't carry active or network content into the reading copy.
    for parent in list(root.iter()):
        for node in list(parent):
            if _tag(node).lower() in {"script", "style", "foreignobject"}:
                parent.remove(node)
        for attr, value in list(parent.attrib.items()):
            name = attr.rsplit("}", 1)[-1].lower()
            if name.startswith("on") or name == "style" and "url(" in value.lower():
                del parent.attrib[attr]
            if name == "href" and not value.startswith("#"):
                if _tag(parent).lower() == "image" and not value.startswith("data:") and (ref := _part(member, value)):
                    mime = mimetypes.guess_type(ref)[0] or "application/octet-stream"
                    parent.set(attr, f"data:{mime};base64," + base64.b64encode(_member(archive, ref, image=True)).decode("ascii"))
                elif _tag(parent).lower() != "image" or not value.startswith("data:image/"):
                    del parent.attrib[attr]
    if not root.tag.startswith("{"):
        root.set("xmlns", "http://www.w3.org/2000/svg")
    title = _section(root, "title")
    return Picture(ET.tostring(root, encoding="utf-8"), ".svg", "".join(title.itertext()) if title is not None else "")


def _epub_blocks(archive: ZipFile, member: str, root: ET.Element) -> list[Block]:
    blocks: list[Block] = []
    buffer: list[str] = []

    def flush(role: str, level: int | None):
        value = "".join(buffer)
        buffer.clear()
        blocks.extend(text_blocks(value.strip(" \n\t") if role != "preformatted" else value, role, level))

    def add(value: str | None, role: str):
        if value:
            buffer.append(value if role == "preformatted" else re.sub(r"\s+", " ", value))

    def walk(node: ET.Element, role: str = "paragraph", level: int | None = None):
        tag = _tag(node).lower()
        if tag in _SKIP_HTML:
            return
        if tag in _WEB_IMAGES:
            if tag == "svg":
                flush(role, level)
                # Most ebook covers wrap a single raster in an SVG viewBox. Keep its bytes directly.
                children = [child for child in node if _tag(child) not in {"desc", "title"}]
                if len(children) == 1 and _tag(children[0]) == "image" and (ref := _attr(children[0], "href")):
                    blocks.append(_epub_picture(archive, member, ref, _attr(node, "aria-label")))
                else:
                    blocks.append(_epub_svg(archive, member, node))
                return
            ref = _attr(node, "src") or _attr(node, "href") or _attr(node, "data")
            if ref and (tag != "object" or _attr(node, "type").startswith("image/")):
                flush(role, level)
                blocks.append(_epub_picture(archive, member, ref, _attr(node, "alt") or _attr(node, "title")))
                return
        if tag in {"br", "hr"}:
            buffer.append("\n")
            return
        boundary = tag in _HTML_BLOCKS
        if boundary:
            flush(role, level)
        local_role, local_level = role, level
        if tag in _HTML_HEADINGS:
            local_role, local_level = "heading", int(tag[1])
        elif tag in {"td", "th"}:
            local_role = "table"
        elif tag == "pre":
            local_role = "preformatted"
        elif tag == "figcaption":
            local_role = "caption"
        add(node.text, local_role)
        for child in node:
            walk(child, local_role, local_level)
            add(child.tail, local_role)
        if boundary:
            flush(local_role, local_level)

    body = _section(root, "body")
    walk(body if body is not None else root)
    flush("paragraph", None)
    return blocks


def epub_document(archive: ZipFile) -> Document:
    container = ET.fromstring(_member(archive, "META-INF/container.xml"))
    rootfile = _section(container, "rootfile")
    opf = _part("", _attr(rootfile, "full-path")) if rootfile is not None else None
    if not opf:
        raise MaterialError("material_document_invalid", "EPUB has no package path")
    package = ET.fromstring(_member(archive, opf))
    manifest, spine = _child(package, "manifest"), _child(package, "spine")
    if manifest is None or spine is None:
        raise MaterialError("material_document_invalid", "EPUB has no manifest or spine")
    entries = {_attr(item, "id"): item for item in manifest if _tag(item) == "item"}
    metadata = _child(package, "metadata")
    title_node = _section(metadata, "title") if metadata is not None else None
    title = "".join(title_node.itertext()).strip() if title_node is not None else ""
    spine_refs = [_attr(itemref, "idref") for itemref in spine if _tag(itemref) == "itemref"]
    cover_id = next((_attr(item, "content") for item in metadata or [] if _attr(item, "name") == "cover"), "")
    cover = next((item for key, item in entries.items() if key == cover_id or "cover-image" in _attr(item, "properties").split()), None)
    cover_part = _part(opf, _attr(cover, "href")) if cover is not None else None
    guide = _child(package, "guide")
    cover_page = next((_part(opf, _attr(item, "href")) for item in guide or [] if _attr(item, "type") == "cover"), None)
    linear_members = {_part(opf, _attr(entries[ref], "href")) for ref in spine_refs if ref in entries}
    distinct_cover = cover_part if cover_part not in linear_members and cover_page not in linear_members else None

    def read(index: int) -> Unit:
        if distinct_cover:
            if index == 0:
                return Unit("Cover", [_zip_picture(archive, distinct_cover, title)], "epub")
            index -= 1
        ref = spine_refs[index]
        item = entries.get(ref)
        if item is None:
            raise MaterialError("material_part_missing", f"EPUB requires missing spine entry: {ref}")
        media = _attr(item, "media-type")
        href = _attr(item, "href")
        member = _part(opf, href)
        if member and media in {"application/xhtml+xml", "text/html"}:
            blocks = _epub_blocks(archive, member, _xhtml(_member(archive, member)))
        elif member and media.startswith("image/"):
            blocks = [_zip_picture(archive, member, "")]
        else:
            raise MaterialError("material_part_unsupported", f"EPUB spine entry is not a local text or image: {href}")
        if not blocks:
            blocks = [Text("[No inline text or images in this EPUB section; see layout.epub.]", "figure_reference")]
        heading = next((block.text.strip() for block in blocks if isinstance(block, Text) and block.level is not None), "")
        return Unit(f"Chapter {index + 1}", blocks, "epub", heading, details={"source_part": member})

    return Document(title, len(spine_refs) + int(bool(distinct_cover)), read)
