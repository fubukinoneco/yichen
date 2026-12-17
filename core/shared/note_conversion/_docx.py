"""Write self-contained WordprocessingML packages; album pages are pictures."""
from __future__ import annotations

import os
import re
import xml.etree.ElementTree as ET
from pathlib import Path
from zipfile import ZipFile

from core.shared.note_ooxml import NS, REL_OFFICE_DOCUMENT, element as _el, q, write_package

from .inkimage.lib.core import MAX_ARCHIVE_BYTES, MAX_PAGES, ConversionError

REL_IMAGE = NS["r"] + "/image"
SVG_EXTENSION_URI = "{96DAC541-7B7A-43D3-8B79-37D633B846F1}"
MEDIA_TYPES = {"png": "image/png", "jpg": "image/jpeg", "svg": "image/svg+xml"}
_PACKAGE_PARTS = frozenset({"[Content_Types].xml", "_rels/.rels", "word/document.xml", "word/_rels/document.xml.rels"})
_ALBUM_PICTURE = "w:r/w:drawing/wp:inline/a:graphic/a:graphicData/pic:pic/pic:blipFill/a:blip"

_PAGE_WIDTH, _PAGE_HEIGHT = 11906, 16838
_MARGIN = 720
_WIDTH_EMU = (_PAGE_WIDTH - 2 * _MARGIN) * 635
_HEIGHT_EMU = (_PAGE_HEIGHT - 2 * _MARGIN - 420) * 635


def publish_new_file(staged: Path, target: Path) -> None:
    """Publish an already written file on the target volume without clobbering."""
    if os.name == "nt":
        staged.rename(target)
    else:
        os.link(staged, target)


class AlbumWriter:
    def __init__(self, archive: ZipFile) -> None:
        self.archive = archive
        self.document = ET.Element(q("w", "document"))
        self.body = _el(self.document, "w:body")
        self.relationships = ET.Element(q("pkg", "Relationships"))
        self.media_types: dict[str, str] = {}
        self.count = 0
        self.media_bytes = 0

    def _media(self, index: int, extension: str, data: bytes) -> str:
        self.media_bytes += len(data)
        if len(data) > 64 * 1024**2 or self.media_bytes > MAX_ARCHIVE_BYTES - 256 * 1024:
            raise ConversionError("Converted document is too large.", code="limits_exceeded")
        part = f"media/page-{index:04d}.{extension}"
        self.archive.writestr(f"word/{part}", data)
        self.media_types[extension] = MEDIA_TYPES[extension]
        rid = f"rIdPage{index}{'Svg' if extension == 'svg' else ''}"
        _el(self.relationships, "pkg:Relationship", {"Id": rid, "Type": REL_IMAGE, "Target": part})
        return rid

    def add_page(
        self,
        bitmap: bytes,
        extension: str,
        width: int,
        height: int,
        *,
        vector: bytes | None = None,
    ) -> None:
        self.count += 1
        if self.count > MAX_PAGES:
            raise ConversionError("Combined document has too many pages.", code="limits_exceeded")
        raster_id = self._media(self.count, extension, bitmap)
        vector_id = self._media(self.count, "svg", vector) if vector is not None else None
        scale = min(_WIDTH_EMU / width, _HEIGHT_EMU / height)
        dims = {"cx": str(max(1, round(width * scale))), "cy": str(max(1, round(height * scale)))}
        paragraph = _el(self.body, "w:p")
        pp = _el(paragraph, "w:pPr")
        _el(pp, "w:spacing", {"w:before": "0", "w:after": "0"})
        _el(pp, "w:jc", {"w:val": "center"})
        run = _el(paragraph, "w:r")
        if self.count > 1:
            _el(run, "w:br", {"w:type": "page"})
        inline = _el(_el(run, "w:drawing"), "wp:inline",
                     {"distT": "0", "distB": "0", "distL": "0", "distR": "0"})
        _el(inline, "wp:extent", dims)
        name = f"Page {self.count}"
        _el(inline, "wp:docPr", {"id": str(self.count), "name": name})
        graphic = _el(_el(inline, "a:graphic"), "a:graphicData", {"uri": NS["pic"]})
        picture = _el(graphic, "pic:pic")
        properties = _el(picture, "pic:nvPicPr")
        _el(properties, "pic:cNvPr", {"id": "0", "name": name})
        _el(properties, "pic:cNvPicPr")
        fill = _el(picture, "pic:blipFill")
        blip = _el(fill, "a:blip", {"r:embed": raster_id})
        if vector_id:
            ext = _el(_el(blip, "a:extLst"), "a:ext", {"uri": SVG_EXTENSION_URI})
            _el(ext, "asvg:svgBlip", {"r:embed": vector_id})
        _el(_el(fill, "a:stretch"), "a:fillRect")
        shape = _el(picture, "pic:spPr")
        transform = _el(shape, "a:xfrm")
        _el(transform, "a:off", {"x": "0", "y": "0"})
        _el(transform, "a:ext", dims)
        _el(_el(shape, "a:prstGeom", {"prst": "rect"}), "a:avLst")

    def finish(self) -> None:
        if not self.count:
            raise ConversionError("Source did not produce any pages.")
        section = _el(self.body, "w:sectPr")
        _el(section, "w:pgSz", {"w:w": str(_PAGE_WIDTH), "w:h": str(_PAGE_HEIGHT)})
        _el(section, "w:pgMar", {
            **{f"w:{key}": str(_MARGIN) for key in ("top", "right", "bottom", "left")},
            "w:header": "0", "w:footer": "0", "w:gutter": "0",
        })
        write_package(self.archive, self.document, self.relationships, media_types=self.media_types)


def is_album_candidate(names: set[str]) -> bool:
    return _PACKAGE_PARTS <= names and bool({"word/media/page-0001.png", "word/media/page-0001.jpg"} & names)


def album_page_parts(archive: ZipFile) -> list[tuple[str, str | None]]:
    """Recognize the writer's fixed album profile, never general DOCX or ZIP."""
    def xml(name: str) -> ET.Element:
        if archive.getinfo(name).file_size > 256 * 1024:
            raise ValueError("Unexpected album markup size.")
        value = archive.read(name)
        if b"<!DOCTYPE" in value or b"<!ENTITY" in value or b"\0" in value:
            raise ValueError("Unexpected album markup.")
        return ET.fromstring(value)

    try:
        names = set(archive.namelist())
        if not is_album_candidate(names):
            raise ValueError("Missing album parts.")
        package_rels = xml("_rels/.rels")
        if (package_rels.tag != q("pkg", "Relationships") or len(package_rels) != 1
                or package_rels[0].tag != q("pkg", "Relationship")
                or package_rels[0].attrib != {"Id": "rIdDocument", "Type": REL_OFFICE_DOCUMENT,
                                              "Target": "word/document.xml"}):
            raise ValueError("Unexpected album document relationship.")
        doc = xml("word/document.xml")
        rels = xml("word/_rels/document.xml.rels")
        body = doc.find("w:body", NS)
        if (doc.tag != q("w", "document") or len(doc) != 1 or body is None
                or not 1 <= len(body) - 1 <= MAX_PAGES or body[-1].tag != q("w", "sectPr")
                or rels.tag != q("pkg", "Relationships") or not 1 <= len(rels) <= 2 * MAX_PAGES):
            raise ValueError("Unexpected album layout.")
        relationships = {rel.get("Id"): rel for rel in rels}
        expected_parts = set(_PACKAGE_PARTS)

        def picture_part(node, page, *, vector=False):
            key = q("r", "embed")
            suffix = "Svg" if vector else ""
            rid = f"rIdPage{page}{suffix}"
            if node.attrib != {key: rid}:
                raise ValueError("Unexpected album picture attributes.")
            rel = relationships.pop(rid)
            target = rel.get("Target", "")
            extensions = "svg" if vector else "png|jpg"
            if (rel.tag != q("pkg", "Relationship") or set(rel.attrib) != {"Id", "Target", "Type"}
                    or rel.get("Type") != REL_IMAGE or not re.fullmatch(rf"media/page-{page:04d}\.({extensions})", target)):
                raise ValueError("Unsupported album picture relationship.")
            part = "word/" + target
            expected_parts.add(part)
            return part

        if len(relationships) != len(rels):
            raise ValueError("Duplicate album relationship.")
        pages = []
        for page, paragraph in enumerate(body[:-1], 1):
            blip = paragraph.find(_ALBUM_PICTURE, NS)
            if (paragraph.tag != q("w", "p") or [node.tag for node in paragraph] != [q("w", "pPr"), q("w", "r")]
                    or blip is None or list(paragraph.iter(q("a", "blip"))) != [blip]
                    or paragraph.find(".//w:t", NS) is not None):
                raise ValueError("Unexpected album paragraph.")
            bitmap = picture_part(blip, page)
            extension = blip.find("a:extLst/a:ext", NS)
            vector = None
            if list(blip):
                svg = extension.find("asvg:svgBlip", NS) if extension is not None else None
                if (len(blip) != 1 or len(blip[0]) != 1 or extension is None or len(extension) != 1
                        or extension.get("uri") != SVG_EXTENSION_URI or svg is None):
                    raise ValueError("Unexpected album picture extension.")
                vector = picture_part(svg, page, vector=True)
            pages.append((bitmap, vector))
        if relationships or names != expected_parts:
            raise ValueError("Unexpected parts in the album.")
        return pages
    except (KeyError, ValueError, ET.ParseError) as exc:
        raise ConversionError("Not a supported mechanical conversion album.", code="unsupported_format") from exc
