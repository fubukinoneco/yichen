"""Small, dependency-free OOXML package writer for the two note exporters."""
from __future__ import annotations

import xml.etree.ElementTree as ET
from collections.abc import Mapping
from zipfile import ZipFile


NS = {
    "w": "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
    "r": "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
    "wp": "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing",
    "a": "http://schemas.openxmlformats.org/drawingml/2006/main",
    "pic": "http://schemas.openxmlformats.org/drawingml/2006/picture",
    "asvg": "http://schemas.microsoft.com/office/drawing/2016/SVG/main",
    "pkg": "http://schemas.openxmlformats.org/package/2006/relationships",
    "ct": "http://schemas.openxmlformats.org/package/2006/content-types",
}
for prefix, namespace in NS.items():
    ET.register_namespace(prefix, namespace)

REL_OFFICE_DOCUMENT = NS["r"] + "/officeDocument"


def q(prefix: str, local: str) -> str:
    return f"{{{NS[prefix]}}}{local}"


def element(parent: ET.Element, tag: str, attrs: Mapping[str, str] | None = None) -> ET.Element:
    def qualified(name: str) -> str:
        return q(*name.split(":", 1)) if ":" in name else name

    return ET.SubElement(parent, qualified(tag), {qualified(k): v for k, v in (attrs or {}).items()})


def write_package(
    archive: ZipFile,
    document: ET.Element,
    relationships: ET.Element,
    *,
    media_types: Mapping[str, str] | None = None,
) -> None:
    types = ET.Element(q("ct", "Types"))
    defaults = {
        "rels": "application/vnd.openxmlformats-package.relationships+xml",
        "xml": "application/xml",
        **(media_types or {}),
    }
    for ext, mime in defaults.items():
        element(types, "ct:Default", {"Extension": ext, "ContentType": mime})
    element(types, "ct:Override", {
        "PartName": "/word/document.xml",
        "ContentType": "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
    })
    package_relationships = ET.Element(q("pkg", "Relationships"))
    element(package_relationships, "pkg:Relationship", {
        "Id": "rIdDocument", "Type": REL_OFFICE_DOCUMENT, "Target": "word/document.xml",
    })
    for name, root in (
        ("[Content_Types].xml", types),
        ("_rels/.rels", package_relationships),
        ("word/document.xml", document),
        ("word/_rels/document.xml.rels", relationships),
    ):
        archive.writestr(name, ET.tostring(root, encoding="utf-8", xml_declaration=True))
