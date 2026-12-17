from __future__ import annotations

from html.parser import HTMLParser
import codecs
from pathlib import Path
from tempfile import TemporaryDirectory
from time import monotonic
from typing import TYPE_CHECKING
from xml.etree import ElementTree
from zipfile import ZipFile

from .tasks import KnowledgeError

if TYPE_CHECKING:
    from core.beichen_hub.capabilities.provider import ToolExecutionContext
    from core.beichen_hub.multimedia_toolkit.service import MultimediaService

_MAX_TEXT_BYTES = 32 * 1024 * 1024
_HIDDEN_HTML = frozenset({"head", "script", "style", "noscript", "template", "nav", "footer", "svg"})
_BLOCK_HTML = frozenset({"p", "br", "article", "section", "div", "main", "h1", "h2", "h3", "h4", "h5", "h6",
                         "li", "blockquote", "tr", "pre"})


def bounded_bytes(path: Path) -> bytes:
    with path.open("rb") as source:
        data = source.read(_MAX_TEXT_BYTES + 1)
    if len(data) > _MAX_TEXT_BYTES:
        raise KnowledgeError("knowledge.material_text_too_large")
    return data


def decode_text(data: bytes) -> str:
    if data.startswith((codecs.BOM_UTF16_LE, codecs.BOM_UTF16_BE)):
        return data.decode("utf-16")
    if b"\x00" in data:
        raise KnowledgeError("knowledge.material_not_text")
    for encoding in ("utf-8-sig", "gb18030"):
        try:
            return data.decode(encoding)
        except UnicodeError:
            pass
    raise KnowledgeError("knowledge.material_encoding_unsupported")


class _DocumentText(HTMLParser):
    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.parts: list[str] = []
        self.suppressed: list[str] = []

    def handle_starttag(self, tag: str, attrs) -> None:
        if tag in _HIDDEN_HTML:
            self.suppressed.append(tag)
        if not self.suppressed and tag in _BLOCK_HTML:
            self.parts.append("\n")

    def handle_endtag(self, tag: str) -> None:
        if self.suppressed and tag == self.suppressed[-1]:
            self.suppressed.pop()
        if not self.suppressed and tag in _BLOCK_HTML:
            self.parts.append("\n")

    def handle_data(self, data: str) -> None:
        if not self.suppressed:
            self.parts.append(data)


def html_text(text: str) -> str:
    parser = _DocumentText()
    parser.feed(text)
    parser.close()
    return "\n\n".join(line for line in (" ".join(part.split()) for part in "".join(parser.parts).splitlines()) if line)


def read_plain(path: Path) -> str:
    value = decode_text(bounded_bytes(path))
    return html_text(value) if path.suffix.lower() in {".html", ".htm"} else value


def read_odt(path: Path) -> str:
    with ZipFile(path) as archive, archive.open("content.xml") as xml:
        data = xml.read(_MAX_TEXT_BYTES + 1)
    if len(data) > _MAX_TEXT_BYTES:
        raise KnowledgeError("knowledge.material_text_too_large")
    namespace = "urn:oasis:names:tc:opendocument:xmlns:text:1.0"
    tags = {f"{{{namespace}}}p", f"{{{namespace}}}h"}
    return "\n\n".join("".join(node.itertext()) for node in ElementTree.fromstring(data).iter() if node.tag in tags)


def read_webpage(url: str, scratch: Path, context: ToolExecutionContext) -> str:
    from core.beichen_hub.multimedia_toolkit.sources import download_public

    with TemporaryDirectory(prefix="page-", dir=scratch) as temporary:
        response = Path(temporary) / "body"
        download_public(
            url, response, cancelled=context.is_cancelled, maximum=8 * 1024 * 1024,
            deadline=monotonic() + 45,
            headers={"accept": "text/html,application/xhtml+xml,text/plain;q=0.9"},
        )
        text = decode_text(bounded_bytes(response))
    if text.lstrip().startswith("<"):
        return html_text(text)
    return text


def read_video(url: str, media: MultimediaService, context: ToolExecutionContext) -> str:
    receipt = media.read_media({"source": {"url": url}, "max_audio_seconds": 300}, context)
    material_ref = receipt["material_ref"]
    start = -1.0
    while (next_start := receipt.get("next_start_seconds")) is not None:
        if receipt.get("status") != "ready":
            raise KnowledgeError(receipt.get("code") or "knowledge.video_transcript_unavailable")
        if next_start <= start:
            raise KnowledgeError("knowledge.video_transcript_incomplete")
        start = next_start
        receipt = media.read_media({"material_ref": material_ref, "start_seconds": start,
                                    "max_audio_seconds": 300}, context)
    if receipt.get("status") != "ready" or not receipt.get("segment_count"):
        raise KnowledgeError(receipt.get("code") or "knowledge.video_transcript_unavailable")
    scope = {"material_ref": material_ref,
             "ranges": [{"start_seconds": 0, "end_seconds": receipt["media"]["duration_seconds"]}]}
    chunks: list[str] = []
    while True:
        page = media.read_segments(scope, context)
        chunks.extend(segment["text"] for segment in page["segments"] if segment.get("text"))
        cursor = page.get("next_cursor")
        if cursor is None:
            return "\n\n".join(chunks)
        scope["cursor"] = cursor
