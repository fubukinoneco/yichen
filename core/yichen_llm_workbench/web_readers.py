from __future__ import annotations

import codecs
import html
import json
import re
import time
from collections.abc import Callable
from dataclasses import dataclass
from html.parser import HTMLParser
from typing import Protocol

from .web_policy import (
    DirectReadLimitation,
    WebFailureStage,
    WebOpenDisposition,
    WebPolicyError,
)


HTML_READER_REF = "workbench.web-reader.html"
TEXT_READER_REF = "workbench.web-reader.text"
PDF_READER_REF = "workbench.web-reader.pdf"
WEB_READER_VERSION = 1


class ManagedPdfParser(Protocol):
    parser_ref: str
    parser_version: int

    def extract_text(self, content: bytes, *, max_characters: int) -> str: ...


class ManagedWebReaderPort(Protocol):
    """Production parser isolation port. It must preempt work at ``deadline``."""

    bounded_execution: bool
    parser_execution_ref: str

    def parse(
        self,
        content: bytes,
        *,
        content_type: str | None,
        parser_input_truncated: bool,
        max_characters: int,
        deadline: float,
    ) -> ParsedWebDocument: ...


@dataclass(frozen=True, slots=True)
class ParsedWebDocument:
    media_type: str
    charset: str | None
    parser_ref: str
    parser_version: int
    title: str | None
    headings: tuple[str, ...]
    normalized_text: str
    body_coverage: float
    disposition: WebOpenDisposition
    failure_stage: WebFailureStage | None
    failure_code: str | None
    direct_read_limitation: DirectReadLimitation | None
    parser_input_truncated: bool

class _ReadableHtmlParser(HTMLParser):
    _SKIP_TAGS = {"script", "style", "template", "svg", "noscript"}
    _BLOCK_TAGS = {
        "article",
        "aside",
        "blockquote",
        "br",
        "div",
        "footer",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "header",
        "li",
        "main",
        "nav",
        "p",
        "pre",
        "section",
        "table",
        "td",
        "th",
        "tr",
    }

    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.fragments: list[str] = []
        self.headings: list[str] = []
        self.title_fragments: list[str] = []
        self.script_count = 0
        self.dynamic_markers = 0
        self._skip_depth = 0
        self._title_depth = 0
        self._heading_depth = 0
        self._heading_fragments: list[str] = []

    def handle_starttag(
        self,
        tag: str,
        attrs: list[tuple[str, str | None]],
    ) -> None:
        lowered = tag.lower()
        attributes = {name.lower(): value or "" for name, value in attrs}
        if lowered == "script":
            self.script_count += 1
            if attributes.get("src") or attributes.get("type") in {
                "module",
                "application/json",
            }:
                self.dynamic_markers += 1
        if lowered in self._SKIP_TAGS:
            self._skip_depth += 1
        if lowered == "title":
            self._title_depth += 1
        if lowered in {"h1", "h2", "h3", "h4", "h5", "h6"}:
            self._heading_depth += 1
            self._heading_fragments = []
        if lowered in self._BLOCK_TAGS and not self._skip_depth:
            self.fragments.append("\n")
        marker_text = " ".join(
            (
                attributes.get("id", ""),
                attributes.get("class", ""),
                attributes.get("data-reactroot", ""),
            )
        ).casefold()
        if any(marker in marker_text for marker in ("__next", "app", "root", "react")):
            self.dynamic_markers += 1

    def handle_endtag(self, tag: str) -> None:
        lowered = tag.lower()
        if lowered in {"h1", "h2", "h3", "h4", "h5", "h6"} and self._heading_depth:
            heading = _normalize_text(" ".join(self._heading_fragments))
            if heading and len(self.headings) < 128:
                self.headings.append(heading[:512])
            self._heading_fragments = []
            self._heading_depth -= 1
        if lowered == "title" and self._title_depth:
            self._title_depth -= 1
        if lowered in self._SKIP_TAGS and self._skip_depth:
            self._skip_depth -= 1
        if lowered in self._BLOCK_TAGS and not self._skip_depth:
            self.fragments.append("\n")

    def handle_data(self, data: str) -> None:
        if self._skip_depth:
            return
        if self._title_depth:
            self.title_fragments.append(data)
        if self._heading_depth:
            self._heading_fragments.append(data)
        self.fragments.append(data)


class WebReaderRegistry:
    """Inline deterministic readers, available only to explicitly marked unit fixtures."""

    bounded_execution = False
    parser_execution_ref = "workbench.web-parser.inline-test-only"

    def __init__(
        self,
        *,
        pdf_parser: ManagedPdfParser | None = None,
        allow_inline_test_execution: bool = False,
        monotonic_clock: Callable[[], float] = time.monotonic,
    ) -> None:
        self._pdf_parser = pdf_parser
        self._allow_inline_test_execution = allow_inline_test_execution
        self._monotonic_clock = monotonic_clock

    def parse(
        self,
        content: bytes,
        *,
        content_type: str | None,
        parser_input_truncated: bool,
        max_characters: int,
        deadline: float,
    ) -> ParsedWebDocument:
        if not self._allow_inline_test_execution:
            raise WebPolicyError(
                "llm.web_open.parser_execution_unavailable",
                stage=WebFailureStage.PARSER,
                disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
            )
        self._require_deadline(deadline)
        parsed = self._parse_inline(
            content,
            content_type=content_type,
            parser_input_truncated=parser_input_truncated,
            max_characters=max_characters,
        )
        self._require_deadline(deadline)
        return parsed

    def _parse_inline(
        self,
        content: bytes,
        *,
        content_type: str | None,
        parser_input_truncated: bool,
        max_characters: int,
    ) -> ParsedWebDocument:
        media_type, declared_charset = _determine_media_type(content, content_type)
        if media_type == "application/pdf":
            return self._parse_pdf(
                content,
                parser_input_truncated=parser_input_truncated,
                max_characters=max_characters,
            )
        if media_type == "text/html":
            charset = _determine_charset(content, declared_charset, html_document=True)
            decoded = _decode(content, charset)
            return _parse_html(
                decoded,
                charset=charset,
                parser_input_truncated=parser_input_truncated,
                max_characters=max_characters,
            )
        if media_type.startswith("text/") or media_type in {
            "application/json",
            "application/ld+json",
            "application/xml",
            "application/xhtml+xml",
        }:
            charset = _determine_charset(content, declared_charset, html_document=False)
            decoded = _decode(content, charset)
            normalized = _normalize_text(decoded)[:max_characters]
            if not normalized:
                raise WebPolicyError(
                    "llm.web_open.content_empty",
                    stage=WebFailureStage.PARSER,
                    disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
                )
            disposition = (
                WebOpenDisposition.RESPONSE_TOO_LARGE_BUT_INDEXED
                if parser_input_truncated or len(_normalize_text(decoded)) > max_characters
                else WebOpenDisposition.SUCCEEDED
            )
            return ParsedWebDocument(
                media_type=media_type,
                charset=charset,
                parser_ref=TEXT_READER_REF,
                parser_version=WEB_READER_VERSION,
                title=None,
                headings=(),
                normalized_text=normalized,
                body_coverage=(
                    min(1.0, len(normalized) / max(1, len(_normalize_text(decoded))))
                ),
                disposition=disposition,
                failure_stage=None,
                failure_code=None,
                direct_read_limitation=None,
                parser_input_truncated=parser_input_truncated,
            )
        raise WebPolicyError(
            "llm.web_open.unsupported_media",
            stage=WebFailureStage.MIME,
            disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
        )

    def _require_deadline(self, deadline: float) -> None:
        if self._monotonic_clock() >= deadline:
            raise WebPolicyError(
                "llm.web_open.total_timeout",
                stage=WebFailureStage.PARSER,
                disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
            )

    def _parse_pdf(
        self,
        content: bytes,
        *,
        parser_input_truncated: bool,
        max_characters: int,
    ) -> ParsedWebDocument:
        if self._pdf_parser is None:
            raise WebPolicyError(
                "llm.web_open.pdf_parser_unavailable",
                stage=WebFailureStage.PARSER,
                disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
            )
        if parser_input_truncated:
            raise WebPolicyError(
                "llm.web_open.pdf_exceeds_parser_budget",
                stage=WebFailureStage.PARSER,
                disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
            )
        try:
            normalized = _normalize_text(
                self._pdf_parser.extract_text(content, max_characters=max_characters)
            )
        except Exception as error:
            raise WebPolicyError(
                "llm.web_open.pdf_parse_failed",
                stage=WebFailureStage.PARSER,
                disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
            ) from error
        if not normalized:
            raise WebPolicyError(
                "llm.web_open.pdf_text_unavailable",
                stage=WebFailureStage.PARSER,
                disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
            )
        return ParsedWebDocument(
            media_type="application/pdf",
            charset=None,
            parser_ref=self._pdf_parser.parser_ref,
            parser_version=self._pdf_parser.parser_version,
            title=None,
            headings=(),
            normalized_text=normalized[:max_characters],
            body_coverage=1.0 if len(normalized) <= max_characters else max_characters / len(normalized),
            disposition=(
                WebOpenDisposition.SUCCEEDED
                if len(normalized) <= max_characters
                else WebOpenDisposition.RESPONSE_TOO_LARGE_BUT_INDEXED
            ),
            failure_stage=None,
            failure_code=None,
            direct_read_limitation=None,
            parser_input_truncated=False,
        )


class ManagedBuiltinWebReader:
    """Picklable deterministic reader executed only inside the process supervisor."""

    __slots__ = ()
    bounded_execution = True
    parser_execution_ref = "workbench.web-parser.builtin-spawn.v1"

    def parse(
        self,
        content: bytes,
        *,
        content_type: str | None,
        parser_input_truncated: bool,
        max_characters: int,
        deadline: float,
    ) -> ParsedWebDocument:
        return WebReaderRegistry(allow_inline_test_execution=True).parse(
            content,
            content_type=content_type,
            parser_input_truncated=parser_input_truncated,
            max_characters=max_characters,
            deadline=deadline,
        )


def decode_http_preview(
    content: bytes,
    *,
    content_type: str | None,
    max_bytes: int = 8192,
) -> str:
    """Decode a bounded status/challenge preview with the reader charset rules."""

    if isinstance(max_bytes, bool) or not 256 <= max_bytes <= 64 * 1024:
        raise ValueError("web preview byte limit is invalid")
    preview = content[:max_bytes]
    media_type, declared_charset = _determine_media_type(preview, content_type)
    if media_type == "application/pdf":
        return ""
    charset = _determine_charset(
        preview,
        declared_charset,
        html_document=media_type == "text/html",
    )
    try:
        decoder = codecs.getincrementaldecoder(charset)(errors="strict")
        return decoder.decode(preview, final=len(content) <= max_bytes)
    except (LookupError, UnicodeDecodeError) as error:
        raise WebPolicyError(
            "llm.web_open.decode_failed",
            stage=WebFailureStage.CHARSET,
            disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
        ) from error


def _determine_media_type(
    content: bytes,
    content_type: str | None,
) -> tuple[str, str | None]:
    declared_media: str | None = None
    declared_charset: str | None = None
    if content_type:
        parts = [part.strip() for part in content_type.split(";")]
        candidate = parts[0].lower()
        if re.fullmatch(r"[a-z0-9!#$&^_.+-]+/[a-z0-9!#$&^_.+-]+", candidate):
            declared_media = candidate
        for part in parts[1:]:
            key, separator, value = part.partition("=")
            if separator and key.strip().lower() == "charset":
                declared_charset = value.strip().strip('"').lower()
                break
    prefix = content[:1024].lstrip()
    lower_prefix = prefix.lower()
    magic_media: str | None = None
    if content.startswith(b"%PDF-"):
        magic_media = "application/pdf"
    elif lower_prefix.startswith((b"<!doctype html", b"<html", b"<head", b"<body")):
        magic_media = "text/html"
    elif content.startswith((codecs.BOM_UTF8, codecs.BOM_UTF16_LE, codecs.BOM_UTF16_BE)):
        magic_media = "text/plain"
    if magic_media and declared_media and not _compatible_media(magic_media, declared_media):
        raise WebPolicyError(
            "llm.web_open.mime_magic_mismatch",
            stage=WebFailureStage.MIME,
            disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
        )
    media = magic_media or declared_media
    if media is None:
        try:
            content[:4096].decode("utf-8", errors="strict")
        except UnicodeDecodeError as error:
            raise WebPolicyError(
                "llm.web_open.mime_unknown",
                stage=WebFailureStage.MIME,
                disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
            ) from error
        media = "text/plain"
    if media == "application/xhtml+xml":
        media = "text/html"
    return media, declared_charset


def _compatible_media(magic: str, declared: str) -> bool:
    if magic == declared:
        return True
    if magic == "text/html" and declared in {"application/xhtml+xml", "text/plain"}:
        return True
    return False


def _determine_charset(
    content: bytes,
    declared: str | None,
    *,
    html_document: bool,
) -> str:
    bom: str | None = None
    if content.startswith(codecs.BOM_UTF8):
        bom = "utf-8-sig"
    elif content.startswith(codecs.BOM_UTF16_LE):
        bom = "utf-16-le"
    elif content.startswith(codecs.BOM_UTF16_BE):
        bom = "utf-16-be"
    if declared:
        normalized = _normalize_charset(declared)
        if bom and _charset_family(normalized) != _charset_family(bom):
            raise WebPolicyError(
                "llm.web_open.charset_conflict",
                stage=WebFailureStage.CHARSET,
                disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
            )
        return bom or normalized
    if bom:
        return bom
    if html_document:
        ascii_head = content[:4096].decode("ascii", errors="ignore")
        match = re.search(
            r"<meta[^>]+charset\s*=\s*['\"]?([a-zA-Z0-9._-]+)",
            ascii_head,
            re.I,
        )
        if match:
            return _normalize_charset(match.group(1))
    return "utf-8"


_CHARSET_ALIASES = {
    "ascii": "ascii",
    "us-ascii": "ascii",
    "utf8": "utf-8",
    "utf-8": "utf-8",
    "utf-16": "utf-16",
    "utf-16le": "utf-16-le",
    "utf-16-le": "utf-16-le",
    "utf-16be": "utf-16-be",
    "utf-16-be": "utf-16-be",
    "iso-8859-1": "iso-8859-1",
    "latin1": "iso-8859-1",
    "windows-1252": "windows-1252",
    "gb18030": "gb18030",
    "gbk": "gb18030",
    "big5": "big5",
    "shift_jis": "shift_jis",
}


def _normalize_charset(value: str) -> str:
    normalized = _CHARSET_ALIASES.get(value.casefold())
    if normalized is None:
        raise WebPolicyError(
            "llm.web_open.charset_unsupported",
            stage=WebFailureStage.CHARSET,
            disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
        )
    return normalized


def _charset_family(value: str) -> str:
    return "utf-16" if value.startswith("utf-16") else value.removesuffix("-sig")


def _decode(content: bytes, charset: str) -> str:
    try:
        return content.decode(charset, errors="strict")
    except UnicodeDecodeError as error:
        raise WebPolicyError(
            "llm.web_open.decode_failed",
            stage=WebFailureStage.CHARSET,
            disposition=WebOpenDisposition.UNSUPPORTED_MEDIA,
        ) from error


def _parse_html(
    decoded: str,
    *,
    charset: str,
    parser_input_truncated: bool,
    max_characters: int,
) -> ParsedWebDocument:
    parser = _ReadableHtmlParser()
    try:
        parser.feed(decoded)
        parser.close()
    except Exception as error:
        raise WebPolicyError(
            "llm.web_open.html_parse_failed",
            stage=WebFailureStage.PARSER,
            disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
        ) from error
    normalized_full = _normalize_text(" ".join(parser.fragments))
    normalized = normalized_full[:max_characters]
    title = _normalize_text(" ".join(parser.title_fragments))[:512] or None
    dynamic_shell = (
        len(normalized_full) < 200
        and parser.script_count > 0
        and parser.dynamic_markers > 0
    )
    if dynamic_shell:
        disposition = WebOpenDisposition.DYNAMIC_RENDER_REQUIRED
        failure_stage = WebFailureStage.PARSER
        failure_code = "llm.web_open.javascript_required"
        direct_read_limitation = DirectReadLimitation.JAVASCRIPT_REQUIRED
    elif not normalized_full:
        disposition = WebOpenDisposition.CONTENT_INCOMPLETE
        failure_stage = WebFailureStage.PARSER
        failure_code = "llm.web_open.content_incomplete"
        direct_read_limitation = None
    elif parser_input_truncated or len(normalized_full) > max_characters:
        disposition = WebOpenDisposition.RESPONSE_TOO_LARGE_BUT_INDEXED
        failure_stage = None
        failure_code = None
        direct_read_limitation = None
    else:
        disposition = WebOpenDisposition.SUCCEEDED
        failure_stage = None
        failure_code = None
        direct_read_limitation = None
    return ParsedWebDocument(
        media_type="text/html",
        charset=charset,
        parser_ref=HTML_READER_REF,
        parser_version=WEB_READER_VERSION,
        title=title,
        headings=tuple(parser.headings),
        normalized_text=normalized,
        body_coverage=min(1.0, len(normalized) / max(1, len(normalized_full))),
        disposition=disposition,
        failure_stage=failure_stage,
        failure_code=failure_code,
        direct_read_limitation=direct_read_limitation,
        parser_input_truncated=parser_input_truncated,
    )


def _normalize_text(value: str) -> str:
    value = html.unescape(value).replace("\x00", "")
    value = re.sub(r"[\t\x0b\x0c\r ]+", " ", value)
    value = re.sub(r" *\n+ *", "\n", value)
    value = re.sub(r" {2,}", " ", value)
    return value.strip()


def canonical_document_json(document: ParsedWebDocument) -> bytes:
    return json.dumps(
        {
            "media_type": document.media_type,
            "charset": document.charset,
            "parser_ref": document.parser_ref,
            "parser_version": document.parser_version,
            "title": document.title,
            "headings": document.headings,
            "normalized_text": document.normalized_text,
        },
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")


__all__ = [
    "HTML_READER_REF",
    "ManagedBuiltinWebReader",
    "ManagedPdfParser",
    "ManagedWebReaderPort",
    "PDF_READER_REF",
    "ParsedWebDocument",
    "TEXT_READER_REF",
    "WEB_READER_VERSION",
    "WebReaderRegistry",
    "canonical_document_json",
    "decode_http_preview",
]
