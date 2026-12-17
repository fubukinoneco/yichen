"""Bounded, provisional document text for the private design stream."""

from __future__ import annotations

from dataclasses import dataclass, field
from hashlib import sha256
from time import monotonic_ns
from typing import Callable

from pydantic_core import from_json


# Same wire spelling as InteractiveCodec.tool_function_name, without importing
# the Workbench owner into the provider sidecar.
_CREATE = "wb_" + sha256(b"workbench.common.design-create-file.v1").hexdigest()[:32]
_WRITE = "wb_" + sha256(b"workbench.common.design-write-pages.v1").hexdigest()[:32]
DESIGN_PREVIEW_TOOL_NAMES = frozenset({_CREATE, _WRITE})
_FORMATS = ("chat", "pptx", "docx")
_FIELDS = {"format", "title", "page_number", "page_title", "body"}
_CREATE_FIELDS = {"selection_ref", "title", "format", "pages"}
_WRITE_FIELDS = {"file_id", "expected_revision", "write_token", "start_page", "delete_count", "pages"}
_PAGE_FIELDS = {"title", "body"}
_MAX_TITLE = 128
_MAX_BODY_BYTES = 12 * 1024
_MAX_ARGUMENT_BYTES = 64 * 1024
_SAMPLE_INTERVAL_NS = 150_000_000
_SMALL_SAMPLE_INTERVAL_NS = 600_000_000
_MIN_SAMPLE_GROWTH = 48


def validate_design_preview(value: object) -> dict | None:
    if type(value) is not dict or value.keys() != _FIELDS:
        return None
    format_value, page = value["format"], value["page_number"]
    if ((format_value is not None and (type(format_value) is not str or format_value not in _FORMATS))
            or type(page) is not int or not 1 <= page <= 200):
        return None
    for key in ("title", "page_title", "body"):
        body = key == "body"
        text = value[key]
        if type(text) is not str or len(text) > (_MAX_BODY_BYTES if body else _MAX_TITLE):
            return None
        if any(ord(char) < 32 and (not body or char not in "\t\r\n") for char in text):
            return None
        try:
            if len(text.encode("utf-8")) > _MAX_BODY_BYTES:
                return None
        except UnicodeError:
            return None
    if not (value["title"].strip() or value["page_title"].strip() or value["body"].strip()):
        return None
    return dict(value)


@dataclass(slots=True)
class _Call:
    name: str
    source: bytearray | None = field(default_factory=bytearray)
    sample_ns: int | None = None
    sample_bytes: int = 0
    start_page: int | None = None

    def project(self, raw: object) -> dict | None:
        assert self.source
        create = self.name == _CREATE
        if type(raw) is not dict or raw.keys() - (_CREATE_FIELDS if create else _WRITE_FIELDS):
            return None
        pages = raw.get("pages", [])
        if type(pages) is not list or len(pages) > 16:
            return None
        page = pages[-1] if pages else {}
        if type(page) is not dict or page.keys() - _PAGE_FIELDS:
            return None
        if create:
            start = 1
            title, format_value = raw.get("title", ""), raw.get("format")
            if format_value is not None and format_value not in _FORMATS:
                if type(format_value) is not str or not any(fmt.startswith(format_value) for fmt in _FORMATS):
                    return None
                format_value = None
        else:
            if not pages:
                return None
            title, format_value = "", None
            start = raw.get("start_page")
            if type(start) is not int or not 1 <= start <= 200:
                return None
            if self.start_page is None:
                # The partial parser may return a number before its last digit.
                if 48 <= self.source[-1] <= 57:
                    return None
                self.start_page = start
            elif start != self.start_page:
                return None
        page_title, body = page.get("title", ""), page.get("body", "")
        if any(type(text) is not str for text in (title, page_title, body)):
            return None
        text_prefix = body[:_MAX_BODY_BYTES].encode("utf-8")[:_MAX_BODY_BYTES].decode("utf-8", "ignore")
        return validate_design_preview({"format": format_value, "title": title[:_MAX_TITLE],
            "page_number": start + max(0, len(pages) - 1), "page_title": page_title[:_MAX_TITLE], "body": text_prefix})


class DesignPreviewStream:
    def __init__(self, names: frozenset[str], emit: Callable[[dict], None]):
        self._names = names
        self._emit = emit
        self._index: int | None = None
        self._call: _Call | None = None
        self._last_preview: dict | None = None

    def feed(self, index: int, name: str, fragment: str, *, first: bool) -> None:
        call = self._call
        if call is None:
            if not first or name not in self._names:
                return
            self._index = index
            call = self._call = _Call(name)
        elif index != self._index:
            return
        source = call.source
        if source is None:
            return
        if name != call.name or len(fragment) > _MAX_ARGUMENT_BYTES - len(source):
            call.source = None
            return
        try:
            raw = fragment.encode("utf-8")
            if len(raw) > _MAX_ARGUMENT_BYTES - len(source):
                call.source = None
                return
            source.extend(raw)
            now = monotonic_ns()
            if call.sample_ns is not None:
                elapsed = now - call.sample_ns
                if (elapsed < _SAMPLE_INTERVAL_NS or len(source) - call.sample_bytes < _MIN_SAMPLE_GROWTH
                        and elapsed < _SMALL_SAMPLE_INTERVAL_NS):
                    return
            call.sample_ns, call.sample_bytes = now, len(source)
            # Sample only growing, bounded prefixes. The parser holds back an
            # unfinished escape or surrogate pair instead of guessing text.
            preview = call.project(from_json(source, allow_partial="trailing-strings", allow_inf_nan=False))
        except (ValueError, RecursionError):
            return  # The terminal parser alone owns tool-call validity.
        if preview is not None and preview != self._last_preview:
            self._last_preview = preview
            self._emit(preview)
