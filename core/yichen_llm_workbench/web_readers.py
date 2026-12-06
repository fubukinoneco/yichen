from __future__ import annotations

import codecs
import html
import json
import re
import time
from collections.abc import Callable
from dataclasses import dataclass
from html.parser import HTMLParser
from itertools import accumulate, islice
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


_HEADINGS = frozenset({"h1", "h2", "h3", "h4", "h5", "h6"})
_BLOCK_TAGS = _HEADINGS | {
    "article",
    "blockquote",
    "br",
    "caption",
    "dd",
    "details",
    "div",
    "dl",
    "dt",
    "figcaption",
    "figure",
    "form",
    "header",
    "hr",
    "li",
    "main",
    "ol",
    "p",
    "pre",
    "section",
    "summary",
    "table",
    "tr",
    "ul",
}
_VOID_TAGS = frozenset(
    {
        "area",
        "base",
        "br",
        "col",
        "embed",
        "hr",
        "img",
        "input",
        "link",
        "meta",
        "param",
        "source",
        "track",
        "wbr",
    }
)
_RAW_TAGS = frozenset({"iframe", "script", "style", "textarea", "title", "xmp"})
_FOREIGN_TAGS = frozenset({"math", "svg"})
_SKIP_TAGS = (
    _RAW_TAGS
    | _FOREIGN_TAGS
    | {
        "aside",
        "button",
        "canvas",
        "datalist",
        "footer",
        "head",
        "label",
        "legend",
        "nav",
        "noembed",
        "noframes",
        "noscript",
        "object",
        "option",
        "plaintext",
        "select",
        "template",
    }
)
_SKIP_ROLES = frozenset(
    {"banner", "complementary", "contentinfo", "menu", "menubar", "navigation"}
)
_HEAD_CONTENT = _RAW_TAGS | {"base", "link", "meta", "noscript", "template"}
_SCOPE_STOPS = _RAW_TAGS | _FOREIGN_TAGS | {"template"}
_HIDDEN_STYLE = re.compile(
    r"(?:^|;)\s*(?:display\s*:\s*none|visibility\s*:\s*(?:hidden|collapse)|"
    r"content-visibility\s*:\s*hidden)\s*(?:!\s*important\s*)?(?=;|$)",
    re.I,
)
_CSS_COMMENT = re.compile(r"/\*.*?(?:\*/|\Z)", re.S)
_MOUNT_IDS = frozenset({"app", "app-root", "root", "__next", "__nuxt"})
_SCRIPT_TYPES = frozenset({"", "module", "text/javascript", "application/javascript"})
_CHALLENGE_FORM_ID = re.compile(r"(?:^|[\s_-])challenge-form(?:$|[\s_-])", re.I)
_CHALLENGE_CONTROL = re.compile(
    r"(?:^|[\s_-])(?:captcha|recaptcha|hcaptcha)(?:$|[\s_-])", re.I
)
_CHALLENGE_PROMPTS = frozenset(
    {
        "checking your browser",
        "please verify you are a human",
        "please verify you are human",
        "verify you are a human",
        "verify you are human",
        "\u8bf7\u5b8c\u6210\u9a8c\u8bc1",
        "\u8bf7\u5b8c\u6210\u4eba\u673a\u9a8c\u8bc1",
        "\u30ed\u30dc\u30c3\u30c8\u3067\u306f\u3042\u308a\u307e\u305b\u3093",
        "\ub85c\ubd07\uc774 \uc544\ub2d9\ub2c8\ub2e4",
    }
)
_PLACEHOLDERS = frozenset(
    {
        "access denied",
        "authentication required",
        "captcha",
        "loading",
        "log in",
        "login",
        "please sign in",
        "please wait",
        "sign in",
        "sign in to continue",
        "\u52a0\u8f7d\u4e2d",
        "\u6b63\u5728\u52a0\u8f7d",
        "\u8bbf\u95ee\u88ab\u62d2\u7edd",
        "\u8bf7\u767b\u5f55\u540e\u7ee7\u7eed",
    }
)
_ENABLE_JS_NOTICE = re.compile(
    r"\b(?:please enable|you need to enable) javascript\b", re.I
)
_MAX_HTML_DEPTH = 128
_MAX_TEXT_BLOCKS = 128 * 1024


@dataclass(slots=True)
class _FormEvidence:
    interactive: bool = False


@dataclass(frozen=True, slots=True)
class _TextBlock:
    text: str
    kind: str
    link_heavy: bool
    placeholder: bool
    challenge_prompt: bool
    form: _FormEvidence | None

    @property
    def interactive_copy(self) -> bool:
        return self.form is not None and self.form.interactive

    @property
    def readable(self) -> bool:
        return not (
            self.link_heavy
            or self.placeholder
            or self.challenge_prompt
            or self.interactive_copy
        )

    @property
    def prose(self) -> bool:
        return self.readable and self.kind not in _HEADINGS


@dataclass(slots=True)
class _HtmlFrame:
    tag: str
    visible: bool
    kind: str
    linked: bool
    form: _FormEvidence | None
    boundary: bool
    landmark: int
    mount: bool
    first_block: int
    title: bool = False
    executable_script: bool = False
    javascript_notice: bool = False
    closed_details: bool = False
    cells: int = 0


class _ReadableHtmlParser(HTMLParser):
    """Collect visible text blocks and rank landmark spans without retaining a DOM."""

    CDATA_CONTENT_ELEMENTS = ("script", "style", "iframe", "xmp")

    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.title_fragments: list[str] = []
        self.has_script = False
        self.empty_mount = False
        self.has_password_form = False
        self.has_challenge_control = False
        self._seen_body = False
        self._seen_title = False
        self._javascript_notice = ""
        self._frames: list[_HtmlFrame] = []
        self._blocks: list[_TextBlock] = []
        self._landmarks: list[tuple[int, int, int]] = []
        self._last_readable = 0
        self._parts: list[str] = []
        self._kind = ""
        self._form: _FormEvidence | None = None
        self._linked_characters = 0
        self._other_characters = 0

    @property
    def asks_for_javascript(self) -> bool:
        return _ENABLE_JS_NOTICE.search(self._javascript_notice) is not None

    def finish(self, *, input_truncated: bool) -> None:
        if not input_truncated:
            self.close()
        # A parser byte prefix may end inside a tag or attribute; do not
        # flush the tokenizer's unfinished input as visible document text.
        self._close_from(0)
        self._flush()

    def selected_blocks(self) -> list[_TextBlock]:
        if self._landmarks:
            # A form's controls may follow its copy. Rank spans after parsing,
            # so that a form identified as interactive cannot win on that copy.
            scores = list(
                accumulate(
                    (len(block.text) if block.prose else 0 for block in self._blocks),
                    initial=0,
                )
            )
            best = max(
                (
                    (rank, scores[stop] - scores[start], -start, stop)
                    for rank, start, stop in self._landmarks
                    if scores[stop] > scores[start]
                ),
                default=None,
            )
            if best is not None:
                _rank, _score, neg_start, stop = best
                return self._blocks[-neg_start:stop]
        # Without a useful landmark, retain visible text except link-heavy
        # blocks. In particular, a menu cannot establish that body text exists.
        return [block for block in self._blocks if not block.link_heavy]

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        if self._frames and self._frames[-1].tag in _RAW_TAGS:
            return
        if self._frames and self._frames[-1].tag == "head" and tag not in _HEAD_CONTENT:
            self._close_from(len(self._frames) - 1)
        self._close_optional(tag)
        parent = self._frames[-1] if self._frames else None
        attributes = dict(reversed(attrs))  # HTML keeps the first duplicate attribute.
        role = ((attributes.get("role") or "").lower().split() or [""])[0]
        hidden = (
            "hidden" in attributes
            or (attributes.get("aria-hidden") or "").strip().lower() == "true"
            or _HIDDEN_STYLE.search(_CSS_COMMENT.sub("", attributes.get("style") or ""))
            is not None
        )
        allowed = not hidden and (
            parent is None
            or (parent.visible and (not parent.closed_details or tag == "summary"))
        )
        in_head = (
            not hidden
            and parent is not None
            and parent.tag == "head"
            and not self._seen_body
        )
        site_header = tag == "header" and not any(
            frame.landmark or frame.tag == "section" for frame in self._frames
        )
        visible = (
            allowed
            and tag not in _SKIP_TAGS
            and role not in _SKIP_ROLES
            and not site_header
            and (tag != "dialog" or "open" in attributes)
        )
        landmark = 0
        if visible:
            landmark = 2 if tag == "main" or role == "main" else int(tag == "article")
        mount = visible and (
            (attributes.get("id") or "").casefold() in _MOUNT_IDS
            or tag == "app-root"
            or "data-reactroot" in attributes
        )
        if tag == "body" and allowed:
            self._seen_body = True
        in_row = (
            parent is not None and parent.kind == "tr" and tag not in {"table", "tr"}
        )
        boundary = visible and (
            (tag in _BLOCK_TAGS and not in_row) or landmark != 0 or mount
        )
        if boundary:
            self._flush()
        elif visible and in_row and tag in _BLOCK_TAGS and self._parts:
            self._parts.append(" ")
        linked = (tag == "a" and "href" in attributes) or (
            parent is not None and parent.linked
        )
        form = parent.form if parent is not None else None
        if tag == "form":
            form = _FormEvidence()
        input_type = (attributes.get("type") or "").lower() if tag == "input" else ""
        if (
            visible
            and form is not None
            and input_type == "password"
            and "disabled" not in attributes
        ):
            self.has_password_form = True
            form.interactive = True
        challenge_form = (
            visible
            and tag == "form"
            and _CHALLENGE_FORM_ID.search(attributes.get("id") or "")
        )
        challenge_control = (
            (
                visible
                and tag == "input"
                and input_type != "hidden"
                and "disabled" not in attributes
            )
            or (allowed and tag == "iframe")
        ) and any(
            _CHALLENGE_CONTROL.search(attributes.get(name) or "")
            for name in ("id", "name", "class", "title")
        )
        if challenge_form or challenge_control:
            self.has_challenge_control = True
            if form is not None:
                form.interactive = True
        if tag in _VOID_TAGS:
            return
        if len(self._frames) >= _MAX_HTML_DEPTH:
            raise ValueError("HTML nesting limit exceeded")
        if (
            visible
            and tag in {"td", "th"}
            and parent is not None
            and parent.tag == "tr"
        ):
            if parent.cells:
                if not self._parts:
                    self._kind, self._form = "tr", form
                self._parts.append(" | ")
            parent.cells += 1
        title = (
            (allowed or in_head)
            and tag == "title"
            and (parent is None or parent.tag in {"html", "head"})
            and not (self._seen_title or self._seen_body)
        )
        self._seen_title |= title
        executable_script = (
            (allowed or in_head)
            and tag == "script"
            and (attributes.get("type") or "").strip().lower() in _SCRIPT_TYPES
        )
        self.has_script |= executable_script and bool(attributes.get("src"))
        javascript_notice = (allowed and tag == "noscript") or (
            not hidden
            and tag not in _SKIP_TAGS
            and parent is not None
            and parent.javascript_notice
        )
        self._frames.append(
            _HtmlFrame(
                tag=tag,
                visible=visible,
                kind=tag if boundary else parent.kind if parent is not None else "",
                linked=linked,
                form=form,
                boundary=boundary,
                landmark=landmark,
                mount=mount,
                first_block=len(self._blocks),
                title=title,
                executable_script=executable_script,
                javascript_notice=javascript_notice,
                closed_details=tag == "details" and "open" not in attributes,
            )
        )

    def handle_endtag(self, tag: str) -> None:
        if tag not in _VOID_TAGS:
            self._close_open({tag}, _SCOPE_STOPS, stay_visible=True)

    def handle_startendtag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        self.handle_starttag(tag, attrs)
        # HTML ignores the self-closing slash for ordinary elements. Keep an
        # excluded scope excluded rather than leaking its descendants.
        if tag in _FOREIGN_TAGS:
            self.handle_endtag(tag)

    def handle_data(self, data: str) -> None:
        frame = self._frames[-1] if self._frames else None
        if frame is not None:
            if frame.title:
                self.title_fragments.append(data)
            if frame.executable_script and data.strip():
                self.has_script = True
            if frame.javascript_notice and len(self._javascript_notice) < 1024:
                self._javascript_notice += data[: 1024 - len(self._javascript_notice)]
            if not frame.visible or frame.closed_details:
                return
        if not self._parts:
            self._kind = frame.kind if frame is not None else ""
            self._form = frame.form if frame is not None else None
        self._parts.append(data)
        if frame is not None and frame.linked:
            self._linked_characters += len(data.strip())
        elif any(character.isalnum() for character in data):
            self._other_characters += len(data.strip())

    def _close_optional(self, tag: str) -> None:
        # Recover common omitted end tags without applying a full HTML5 tree builder.
        if tag in _BLOCK_TAGS and tag != "br":
            self._close_open(
                {"p"},
                {"body", "li", "table", "td", "th", "template"},
                stay_visible=True,
            )
        if tag == "li":
            self._close_open({"li"}, {"ul", "ol", "template"}, stay_visible=True)
        elif tag in {"dt", "dd"}:
            self._close_open({"dt", "dd"}, {"dl", "template"}, stay_visible=True)
        elif tag in {"td", "th"}:
            self._close_open(
                {"td", "th"}, {"tr", "table", "template"}, stay_visible=True
            )
        elif tag == "tr":
            self._close_open({"tr"}, {"table", "template"}, stay_visible=True)

    def _close_open(
        self,
        tags: set[str],
        stops: set[str] | frozenset[str],
        *,
        stay_visible: bool = False,
    ) -> None:
        scoped_visibility = (
            self._frames[-1].visible if stay_visible and self._frames else None
        )
        for index in range(len(self._frames) - 1, -1, -1):
            frame = self._frames[index]
            if scoped_visibility is not None and frame.visible != scoped_visibility:
                return
            if frame.tag in tags:
                self._close_from(index)
                return
            if frame.tag in stops:
                return

    def _close_from(self, index: int) -> None:
        while len(self._frames) > index:
            frame = self._frames.pop()
            if not frame.boundary:
                if (
                    frame.visible
                    and frame.kind == "tr"
                    and frame.tag in _BLOCK_TAGS
                    and self._parts
                ):
                    self._parts.append(" ")
                continue
            self._flush()
            if frame.mount and self._last_readable <= frame.first_block:
                self.empty_mount = True
            if frame.landmark and frame.first_block < len(self._blocks):
                self._landmarks.append(
                    (frame.landmark, frame.first_block, len(self._blocks))
                )

    def _flush(self) -> None:
        if not self._parts:
            return
        raw = "".join(self._parts).replace("\x00", "")
        text = (
            raw.replace("\r\n", "\n").replace("\r", "\n").strip("\n")
            if self._kind == "pre"
            else " ".join(raw.split())
        )
        if text.strip() and (self._kind != "tr" or text.strip(" |")):
            if len(self._blocks) >= _MAX_TEXT_BLOCKS:
                raise ValueError("HTML text block limit exceeded")
            marker = ""
            if self._kind not in {"blockquote", "pre"} and len(text) <= 128:
                marker = text.casefold().rstrip(" .!:\u2026\u3002\uff01")
            block = _TextBlock(
                text=text,
                kind=self._kind,
                link_heavy=self._kind != "pre"
                and self._linked_characters > 2 * self._other_characters,
                placeholder=marker in _PLACEHOLDERS,
                challenge_prompt=marker in _CHALLENGE_PROMPTS,
                form=self._form,
            )
            self._blocks.append(block)
            if block.readable:
                self._last_readable = len(self._blocks)
        self._parts.clear()
        self._linked_characters = 0
        self._other_characters = 0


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
            decoded = _decode(content, charset, final=not parser_input_truncated)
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


def _decode(content: bytes, charset: str, *, final: bool = True) -> str:
    try:
        if not final:
            # The byte budget can split a multibyte character. Only an
            # incomplete trailing sequence is allowed, not invalid input.
            return codecs.getincrementaldecoder(charset)(errors="strict").decode(
                content, final=False
            )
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
        parser.finish(input_truncated=parser_input_truncated)
    except Exception as error:
        raise WebPolicyError(
            "llm.web_open.html_parse_failed",
            stage=WebFailureStage.PARSER,
            disposition=WebOpenDisposition.CONTENT_INCOMPLETE,
        ) from error

    blocks = parser.selected_blocks()
    readable = [block for block in blocks if block.readable]
    has_prose = any(block.prose for block in readable)
    # Status alone cannot diagnose these HTTP-success pages. An incomplete
    # parser prefix cannot establish that the rest of the page lacks prose.
    can_diagnose_shell = not (has_prose or parser_input_truncated)
    challenge = can_diagnose_shell and (
        parser.has_challenge_control or any(block.challenge_prompt for block in blocks)
    )
    password_form = can_diagnose_shell and parser.has_password_form
    dynamic_shell = can_diagnose_shell and not readable and parser.has_script and (
        parser.empty_mount or parser.asks_for_javascript
    )

    failure_stage: WebFailureStage | None = WebFailureStage.PARSER
    direct_read_limitation: DirectReadLimitation | None = None
    failure_code: str | None
    if challenge:
        disposition = WebOpenDisposition.ACCESS_CHALLENGE
        failure_code = "llm.web_open.access_challenge"
    elif password_form:
        # A visible password form establishes an interaction, not why a
        # website showed it or whether credentials would unlock this URL.
        disposition = WebOpenDisposition.CONTENT_INCOMPLETE
        failure_code = "llm.web_open.content_incomplete"
        direct_read_limitation = DirectReadLimitation.INTERACTION_REQUIRED
    elif dynamic_shell:
        disposition = WebOpenDisposition.DYNAMIC_RENDER_REQUIRED
        failure_code = "llm.web_open.javascript_required"
        direct_read_limitation = DirectReadLimitation.JAVASCRIPT_REQUIRED
    elif not readable:
        disposition = WebOpenDisposition.CONTENT_INCOMPLETE
        failure_code = "llm.web_open.content_incomplete"
    else:
        disposition = WebOpenDisposition.SUCCEEDED  # Budget handling below.
        failure_stage = None
        failure_code = None

    normalized_full = ""
    headings: tuple[str, ...] = ()
    if disposition is WebOpenDisposition.SUCCEEDED:
        kept = [
            block
            for block in blocks
            if not (
                block.interactive_copy or block.placeholder or block.challenge_prompt
            )
        ]
        normalized_full = "\n".join(
            f"- {block.text}" if block.kind == "li" else block.text for block in kept
        )
        headings = tuple(
            islice((block.text[:512] for block in kept if block.kind in _HEADINGS), 128)
        )
        if parser_input_truncated or len(normalized_full) > max_characters:
            disposition = WebOpenDisposition.RESPONSE_TOO_LARGE_BUT_INDEXED

    normalized = normalized_full[:max_characters]
    title = (
        " ".join("".join(parser.title_fragments).replace("\x00", "").split())[:512]
        or None
    )
    return ParsedWebDocument(
        media_type="text/html",
        charset=charset,
        parser_ref=HTML_READER_REF,
        parser_version=WEB_READER_VERSION,
        title=title,
        headings=headings,
        normalized_text=normalized,
        body_coverage=len(normalized) / max(1, len(normalized_full)),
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
