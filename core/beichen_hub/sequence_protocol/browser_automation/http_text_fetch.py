"""Lightweight HTTP text fetch before launching a browser."""

from __future__ import annotations

import re
import urllib.request
from html.parser import HTMLParser
from typing import Any

from core.browser_security.financial_policy import (
    FinancialPolicyDenied,
    require_nonfinancial_url,
)
from core.browser_security.tls import create_public_https_context


class _NonfinancialRedirectHandler(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, request, fp, code, msg, headers, newurl):
        require_nonfinancial_url(newurl)
        return super().redirect_request(request, fp, code, msg, headers, newurl)


class _TextExtractor(HTMLParser):
    def __init__(self) -> None:
        super().__init__()
        self._skip_depth = 0
        self.parts: list[str] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        del attrs
        if tag.lower() in {"script", "style", "noscript"}:
            self._skip_depth += 1

    def handle_endtag(self, tag: str) -> None:
        if tag.lower() in {"script", "style", "noscript"} and self._skip_depth:
            self._skip_depth -= 1

    def handle_data(self, data: str) -> None:
        if self._skip_depth:
            return
        text = " ".join(data.split())
        if text:
            self.parts.append(text)


def _html_to_text(value: str) -> str:
    parser = _TextExtractor()
    parser.feed(value)
    return re.sub(r"\s+", " ", " ".join(parser.parts)).strip()


def run(
    *,
    url: str = "",
    timeout_seconds: float = 15.0,
    max_length: int = 10000,
    min_text_length: int = 120,
    **kwargs: Any,
) -> dict[str, Any]:
    del kwargs
    if not url.strip():
        return {
            "success": False,
            "route": "browser",
            "error": "url is required for lightweight HTTP fetch",
        }
    try:
        require_nonfinancial_url(url)
    except FinancialPolicyDenied as error:
        return {"success": False, "route": "blocked", "url": url, "error": str(error)}
    request = urllib.request.Request(
        url,
        headers={
            "User-Agent": (
                "Mozilla/5.0 BeichenSequenceProtocol/0.1 (lightweight text fetch)"
            )
        },
    )
    try:
        opener = urllib.request.build_opener(
            _NonfinancialRedirectHandler(),
            urllib.request.HTTPSHandler(context=create_public_https_context()),
        )
        with opener.open(request, timeout=timeout_seconds) as response:
            require_nonfinancial_url(response.geturl())
            raw = response.read()
            content_type = response.headers.get("Content-Type", "")
            charset = response.headers.get_content_charset() or "utf-8"
        text = raw.decode(charset, errors="replace")
        if "html" in content_type.lower() or "<html" in text[:4096].lower():
            text = _html_to_text(text)
        original_length = len(text)
        truncated = original_length > max_length
        if truncated:
            text = text[:max_length]
        route = "text_ok" if len(text.strip()) >= min_text_length else "browser"
        return {
            "success": True,
            "route": route,
            "url": url,
            "content_type": content_type,
            "text": text,
            "original_length": original_length,
            "truncated": truncated,
            "max_length": max_length,
            "notice": (
                "Lightweight HTTP fetch was sufficient; browser launch can be skipped."
                if route == "text_ok"
                else "Lightweight fetch produced too little text; use browser automation."
            ),
        }
    except FinancialPolicyDenied as error:
        return {"success": False, "route": "blocked", "url": url, "error": str(error)}
    except Exception as exc:
        return {
            "success": False,
            "route": "browser",
            "url": url,
            "error": str(exc),
            "notice": "Lightweight fetch failed; use browser automation.",
        }


_card = {
    "kind": "script",
    "ref_id": "core/beichen_hub/sequence_protocol/browser_automation/http_text_fetch.py",
    "display_name": "HTTP Text Fetch",
    "description": "Fetch readable page text without launching a browser.",
    "source": "browser_automation",
}
