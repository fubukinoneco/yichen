"""Project an installed package's static page without network or host authority."""

from __future__ import annotations

from base64 import b64encode
from html import escape
from html.parser import HTMLParser
from pathlib import PurePosixPath
import posixpath

from .manifest import PluginPackage, PluginPackageError, package_path


_MAX_PROJECTION = 768 * 1024
_MAX_HTML = 256 * 1024
_MAX_NESTING = 64
_TAGS = frozenset({
    "a", "abbr", "article", "aside", "b", "blockquote", "br", "caption", "code", "col", "colgroup",
    "dd", "details", "div", "dl", "dt", "em", "figcaption", "figure", "footer", "h1", "h2", "h3",
    "h4", "h5", "h6", "header", "hr", "i", "img", "kbd", "li", "main", "mark", "nav", "ol", "p",
    "pre", "s", "section", "small", "span", "strong", "sub", "summary", "sup", "table", "tbody",
    "td", "th", "thead", "tr", "ul",
})
_VOID = frozenset({"br", "col", "hr", "img"})
_BLOCKED_BODY = frozenset({"script", "iframe", "object", "svg", "math", "template", "title", "noscript"})
_ATTRS = frozenset({"id", "class", "title", "style", "lang", "dir", "alt", "width", "height",
                    "colspan", "rowspan", "role", "aria-label", "open"})
_IMAGES = {".png": "image/png", ".jpg": "image/jpeg", ".jpeg": "image/jpeg",
           ".gif": "image/gif", ".webp": "image/webp"}
_PREFIX = (
    '<!doctype html><meta charset="utf-8">'
    '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'; script-src \'none\'; '
    'style-src \'unsafe-inline\'; img-src data:; connect-src \'none\'; object-src \'none\'; '
    'frame-src \'none\'; form-action \'none\'; base-uri \'none\'">'
    '<meta name="referrer" content="no-referrer">'
)


class _ProjectPage(HTMLParser):
    def __init__(self, package: PluginPackage, entry: str) -> None:
        super().__init__(convert_charrefs=True)
        self.package = package
        self.directory = posixpath.dirname(entry)
        self.output = [_PREFIX]
        self.size = len(_PREFIX)
        self.open_tags: list[str] = []
        self.blocked: list[str] = []
        self.css: list[str] | None = None

    def add(self, html: str) -> None:
        self.size += len(html.encode("utf-8"))
        if self.size > _MAX_PROJECTION:
            raise PluginPackageError("plugin_page_too_large")
        self.output.append(html)

    def asset(self, reference: str | None, media_types: dict[str, str]) -> tuple[str, bytes] | None:
        if not reference or reference.startswith("/") or any(value in reference for value in (":", "\\", "%", "?", "#")):
            return None
        path = posixpath.normpath(posixpath.join(self.directory, reference))
        try:
            package_path(path)
        except ValueError:
            return None
        media = media_types.get(PurePosixPath(path).suffix.lower())
        content = self.package.files.get(path)
        if media is None or content is None:
            return None
        return media, content

    def data_url(self, media: str, content: bytes) -> str:
        if self.size + (4 * ((len(content) + 2) // 3)) > _MAX_PROJECTION:
            raise PluginPackageError("plugin_page_too_large")
        return "data:" + media + ";base64," + b64encode(content).decode("ascii")

    def add_css(self, css: str) -> None:
        # CSS remains package data, but cannot end its containing HTML rawtext.
        self.add("<style>" + css.replace("<", "\\3c ") + "</style>")

    def handle_starttag(self, tag, attrs):
        if tag in _BLOCKED_BODY:
            if len(self.blocked) >= _MAX_NESTING:
                raise PluginPackageError("plugin_page_invalid")
            self.blocked.append(tag)
            return
        if self.blocked:
            return
        values = dict(attrs)
        if tag == "style":
            self.css = []
        elif tag == "link" and (values.get("rel") or "").lower() == "stylesheet":
            asset = self.asset(values.get("href"), {".css": "text/css"})
            if asset is not None:
                self.add_css(asset[1].decode("utf-8", errors="replace"))
        elif tag in _TAGS:
            safe = {name: value for name, value in values.items() if name in _ATTRS and value is not None}
            if tag == "details" and "open" in values:
                safe["open"] = ""
            if tag == "img":
                source = self.asset(values.get("src"), _IMAGES)
                if source is None:
                    if alt := safe.get("alt"):
                        self.add(escape(alt))
                    return
                safe["src"] = self.data_url(*source)
            if tag == "a" and (href := values.get("href")) and href.startswith("#"):
                safe["href"] = href
            self.add("<" + tag + "".join(f' {key}="{escape(value, quote=True)}"' for key, value in safe.items()) + ">")
            if tag not in _VOID:
                if len(self.open_tags) >= _MAX_NESTING:
                    raise PluginPackageError("plugin_page_invalid")
                self.open_tags.append(tag)

    def handle_startendtag(self, tag, attrs):
        self.handle_starttag(tag, attrs)
        self.handle_endtag(tag)

    def handle_endtag(self, tag):
        if self.blocked:
            if tag == self.blocked[-1]:
                self.blocked.pop()
            return
        if tag == "style" and self.css is not None:
            self.add_css("".join(self.css))
            self.css = None
        if tag in self.open_tags:
            while self.open_tags:
                current = self.open_tags.pop()
                self.add("</" + current + ">")
                if current == tag:
                    break

    def handle_data(self, data):
        if not self.blocked:
            if self.css is None:
                self.add(escape(data))
            else:
                self.css.append(data)

    def finish(self) -> str:
        self.close()
        for tag in reversed(self.open_tags):
            self.add("</" + tag + ">")
        return "".join(self.output)


def project_page(package: PluginPackage) -> str:
    entry = package.manifest.page
    if entry is None:
        raise PluginPackageError("plugin_page_unavailable")
    content = package.files[entry]
    if len(content) > _MAX_HTML:
        raise PluginPackageError("plugin_page_too_large")
    projector = _ProjectPage(package, entry)
    projector.feed(content.decode("utf-8"))
    return projector.finish()
