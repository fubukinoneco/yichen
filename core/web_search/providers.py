from __future__ import annotations

import email.utils
import html
import ipaddress
import json
import math
import re
import time
from collections.abc import Callable, Iterable
from dataclasses import dataclass
from html.parser import HTMLParser
from typing import Any
from urllib.parse import parse_qsl, urlencode, urlsplit, urlunsplit

import httpx

from core.browser_security.financial_policy import FinancialPolicyDenied, require_nonfinancial_url


SO360_SEARCH_ENDPOINT = "https://www.so.com/s"
DEEPSEEK_SEARCH_ENDPOINT = "https://api.deepseek.com/v1/tools/search"
MAX_UPSTREAM_RESPONSE_BYTES = 2_097_152
MAX_RETRY_AFTER_MS = 3_600_000
_TRACKING_QUERY_KEYS = frozenset({"fbclid", "gclid", "mc_cid", "mc_eid", "ref_src"})
_MODEL_SNIPPET_LIMIT = 200
_MODEL_SNIPPET_SENTENCE_END = re.compile(
    r"""[。！？!?]+["')”’）」』]*|\.["')”’）」』]*(?=\s)"""
)


class SearchProviderError(RuntimeError):
    """Bounded provider error without upstream bodies, queries, or credentials."""

    def __init__(self, code: str, *, retry_after_ms: int | None = None) -> None:
        if not isinstance(code, str) or re.fullmatch(r"[a-z0-9_]{1,160}", code) is None:
            raise ValueError("search provider error code is invalid")
        if retry_after_ms is not None and (
            type(retry_after_ms) is not int
            or not 1 <= retry_after_ms <= MAX_RETRY_AFTER_MS
        ):
            raise ValueError("search provider retry hint is invalid")
        super().__init__(code)
        self.code = code
        self.retry_after_ms = retry_after_ms


@dataclass(frozen=True, slots=True)
class ProviderSearchResult:
    provider: str
    results: list[dict[str, Any]]
    truncated: bool


@dataclass(frozen=True, slots=True)
class _SearchBudget:
    """Absolute checkpoints; an in-flight sync read retains its socket timeout."""

    deadline: float
    clock: Callable[[], float]
    cancelled: Any

    def remaining(self) -> float:
        _raise_if_cancelled(self.cancelled)
        remaining = self.deadline - self.clock()
        if remaining <= 0:
            raise SearchProviderError("timeout")
        return remaining


def search_web(
    backend: str,
    query: str,
    *,
    limit: int = 8,
    api_key: str = "",
    timeout_seconds: float = 15.0,
    transport: httpx.BaseTransport | None = None,
    cancelled: Any = None,
    monotonic_clock: Callable[[], float] = time.monotonic,
) -> ProviderSearchResult:
    """Execute exactly one selected provider, without configuration or fallback."""

    if not isinstance(backend, str) or backend not in {"local_no_api", "deepseek_api"}:
        raise SearchProviderError("backend_unsupported")
    if (
        not isinstance(query, str)
        or not query.strip()
        or len(query) > 512
        or any(ord(character) < 32 and character not in "\t\n\r" for character in query)
    ):
        raise SearchProviderError("query_invalid")
    if type(limit) is not int or not 1 <= limit <= 20:
        raise SearchProviderError("limit_invalid")
    if (
        isinstance(timeout_seconds, bool)
        or not isinstance(timeout_seconds, (float, int))
        or not math.isfinite(timeout_seconds)
        or not 0 < timeout_seconds <= 60
    ):
        raise SearchProviderError("timeout_invalid")
    budget = _SearchBudget(monotonic_clock() + timeout_seconds, monotonic_clock, cancelled)
    budget.remaining()
    if backend == "deepseek_api":
        if len(query) > 128:
            raise SearchProviderError("query_too_long")
        if (
            not isinstance(api_key, str)
            or not api_key
            or len(api_key) > 8192
            or any(character.isspace() for character in api_key)
        ):
            raise SearchProviderError("api_key_missing" if not api_key else "api_key_invalid")
        rows = _deepseek_search(
            query, limit, api_key=api_key, transport=transport, budget=budget,
        )
        provider = "deepseek_api"
        upstream_truncated = len(rows) > limit
    else:
        query = re.sub(r"\s+", " ", query).strip()
        requested = min(max(limit * 3, limit + 1), 21)
        rows = _so360_html(
            query, requested, transport=transport, budget=budget,
        )
        provider = "so360_html"
        upstream_truncated = len(rows) > limit
    budget.remaining()
    results, truncated = normalize_search_results(rows, limit)
    budget.remaining()
    return ProviderSearchResult(provider, results, upstream_truncated or truncated)


def _deepseek_search(
    query: str,
    count: int,
    *,
    api_key: str,
    transport: httpx.BaseTransport | None,
    budget: _SearchBudget,
) -> list[dict[str, Any]]:
    try:
        with httpx.Client(
            transport=transport,
            timeout=httpx.Timeout(budget.remaining()),
            follow_redirects=False,
            event_hooks={"request": [_require_nonfinancial_search_request]},
            trust_env=False,
            headers={
                "Accept": "application/json",
                "User-Agent": "YiChen-Web-Search/0.1",
                "Authorization": f"Bearer {api_key}",
            },
        ) as client:
            budget.remaining()
            with client.stream(
                "POST", DEEPSEEK_SEARCH_ENDPOINT,
                json={"query": query, "count": count, "need_content": False},
                timeout=httpx.Timeout(budget.remaining()),
            ) as response:
                budget.remaining()
                _raise_deepseek_status(response)
                payload = _bounded_json_response(response, budget=budget)
        budget.remaining()
    except SearchProviderError:
        raise
    except httpx.TimeoutException:
        raise SearchProviderError("timeout") from None
    except httpx.RequestError:
        raise SearchProviderError("upstream_unavailable") from None
    rows = payload.get("results")
    if not isinstance(rows, list) or any(not isinstance(row, dict) for row in rows):
        raise SearchProviderError("response_invalid")
    return rows[:50]


def _raise_deepseek_status(response: httpx.Response) -> None:
    status = response.status_code
    if status in {401, 403}:
        raise SearchProviderError("authentication_failed")
    if status == 402:
        raise SearchProviderError("insufficient_balance")
    if status in {408, 504}:
        raise SearchProviderError("timeout")
    if status == 429:
        raise SearchProviderError("rate_limited", retry_after_ms=_http_retry_after_ms(response))
    if status >= 500 or 300 <= status < 400:
        raise SearchProviderError("upstream_unavailable")
    if status >= 400:
        raise SearchProviderError("request_rejected")


def _require_nonfinancial_search_request(request: httpx.Request) -> None:
    try:
        require_nonfinancial_url(str(request.url))
    except FinancialPolicyDenied:
        raise SearchProviderError("financial_policy_denied") from None


def normalize_search_results(
    rows: Iterable[dict[str, Any]],
    limit: int,
) -> tuple[list[dict[str, Any]], bool]:
    results: list[dict[str, Any]] = []
    seen: set[str] = set()
    for row in rows:
        if not isinstance(row, dict):
            continue
        url = _normalized_public_url(row.get("url") or row.get("href"))
        title = _normalized_text(row.get("title"), 512)
        if url is None or not title:
            continue
        key = _deduplication_url(url)
        if key in seen:
            continue
        seen.add(key)
        if len(results) >= limit:
            return results, True
        results.append({
            "rank": len(results) + 1,
            "title": title,
            "url": url,
            "snippet": _normalized_text(
                row.get("snippet") or row.get("summary")
                or row.get("description") or row.get("body"), 4096,
            ),
            "published_at": _normalized_text(
                row.get("published_at") or row.get("date") or row.get("page_age"), 128,
            ) or None,
        })
    return results, False


def project_model_search_snippet(snippet: str) -> str:
    """Bound the existing query-related excerpt without shortening raw results."""
    if len(snippet) <= _MODEL_SNIPPET_LIMIT:
        return snippet

    end = _MODEL_SNIPPET_LIMIT - 1
    for match in _MODEL_SNIPPET_SENTENCE_END.finditer(snippet, 0, _MODEL_SNIPPET_LIMIT):
        if 100 <= match.end() < _MODEL_SNIPPET_LIMIT:
            end = match.end()

    excerpt = snippet[:end].rstrip()
    return excerpt if excerpt.endswith(("\u2026", "...")) else excerpt + "\u2026"


def _normalized_text(value: object, maximum: int) -> str:
    if not isinstance(value, str):
        return ""
    return re.sub(r"\s+", " ", html.unescape(value)).strip()[:maximum]


def _normalized_public_url(value: object) -> str | None:
    if not isinstance(value, str) or len(value) > 8192:
        return None
    try:
        parsed = urlsplit(value.strip())
        if (
            parsed.scheme.lower() not in {"http", "https"}
            or not parsed.hostname
            or parsed.username is not None
            or parsed.password is not None
        ):
            return None
        hostname = parsed.hostname.lower().encode("idna").decode("ascii")
        if hostname == "localhost":
            return None
        try:
            address = ipaddress.ip_address(hostname)
        except ValueError:
            address = None
        if address is not None and not address.is_global:
            return None
        port = parsed.port
    except (UnicodeError, ValueError):
        return None
    rendered_host = f"[{hostname}]" if ":" in hostname else hostname
    if port is not None and not (
        (parsed.scheme.lower() == "http" and port == 80)
        or (parsed.scheme.lower() == "https" and port == 443)
    ):
        rendered_host = f"{rendered_host}:{port}"
    query = urlencode(
        [
            (key, item)
            for key, item in parse_qsl(parsed.query, keep_blank_values=True)
            if key.lower() not in _TRACKING_QUERY_KEYS
            and not key.lower().startswith("utm_")
        ],
        doseq=True,
    )
    return urlunsplit(
        (
            parsed.scheme.lower(),
            rendered_host,
            parsed.path or "/",
            query,
            "",
        )
    )


def _deduplication_url(url: str) -> str:
    parsed = urlsplit(url)
    path = parsed.path.rstrip("/") or "/"
    return urlunsplit((parsed.scheme, parsed.netloc, path, parsed.query, ""))


class _So360ResultParser(HTMLParser):
    def __init__(self, max_results: int) -> None:
        super().__init__(convert_charrefs=True)
        self.max_results = max_results
        self.results: list[dict[str, Any]] = []
        self.saw_result_container = False
        self.document_text: list[str] = []
        self._document_text_length = 0
        self._stack: list[tuple[str, bool, bool, bool, bool, bool, bool]] = []
        self._capture_url: str | None = None
        self._capture_title: list[str] = []
        self._capture_summary: list[str] = []
        self._active_result_index: int | None = None

    def handle_starttag(
        self,
        tag: str,
        attrs: list[tuple[str, str | None]],
    ) -> None:
        tag = tag.lower()
        attributes = {
            name.lower(): value for name, value in attrs if isinstance(name, str)
        }
        class_tokens = set((attributes.get("class") or "").split())
        parent_in_result = any(frame[1] for frame in self._stack)
        is_result_container = "res-list" in class_tokens
        in_result = parent_in_result or is_result_container
        if is_result_container:
            self.saw_result_container = True
            self._active_result_index = None
        parent_in_h3 = any(frame[2] for frame in self._stack)
        in_h3 = parent_in_h3 or (tag == "h3" and in_result)
        capture_anchor = (
            tag == "a"
            and in_result
            and in_h3
            and self._capture_url is None
            and len(self.results) < self.max_results
            and bool(attributes.get("data-mdurl"))
        )
        if capture_anchor:
            self._capture_url = attributes["data-mdurl"]
            self._capture_title = []
        parent_in_summary = any(frame[4] for frame in self._stack)
        starts_summary = (
            in_result
            and not parent_in_summary
            and bool(
                class_tokens
                & {
                    "res-list-summary",
                    "res-desc",
                }
            )
        )
        in_summary = parent_in_summary or starts_summary
        if starts_summary:
            self._capture_summary = []
        self._stack.append(
            (
                tag,
                in_result,
                in_h3,
                capture_anchor,
                in_summary,
                starts_summary,
                is_result_container,
            )
        )

    def handle_startendtag(
        self,
        tag: str,
        attrs: list[tuple[str, str | None]],
    ) -> None:
        self.handle_starttag(tag, attrs)
        self.handle_endtag(tag)

    def handle_endtag(self, tag: str) -> None:
        tag = tag.lower()
        matched_index = next(
            (
                index
                for index in range(len(self._stack) - 1, -1, -1)
                if self._stack[index][0] == tag
            ),
            None,
        )
        if matched_index is None:
            return
        closed = self._stack[matched_index:]
        del self._stack[matched_index:]
        if any(frame[3] for frame in closed):
            self._finish_anchor_capture()
        if any(frame[5] for frame in closed):
            self._finish_summary_capture()
        if any(frame[6] for frame in closed):
            self._active_result_index = None

    def handle_data(self, data: str) -> None:
        if self._capture_url is not None:
            self._capture_title.append(data)
        if any(frame[4] for frame in self._stack):
            self._capture_summary.append(data)
        if self._document_text_length < 131_072:
            remaining = 131_072 - self._document_text_length
            fragment = data[:remaining]
            self.document_text.append(fragment)
            self._document_text_length += len(fragment)

    def finish(self) -> None:
        if self._capture_url is not None:
            self._finish_anchor_capture()
        if self._capture_summary:
            self._finish_summary_capture()

    def _finish_anchor_capture(self) -> None:
        url = self._capture_url
        title = _normalized_text("".join(self._capture_title), 512)
        self._capture_url = None
        self._capture_title = []
        if url and title:
            self.results.append(
                {
                    "title": title,
                    "url": url,
                    "snippet": "",
                }
            )
            self._active_result_index = len(self.results) - 1

    def _finish_summary_capture(self) -> None:
        snippet = _normalized_text("".join(self._capture_summary), 4096)
        self._capture_summary = []
        index = self._active_result_index
        if snippet and index is not None and index < len(self.results):
            self.results[index]["snippet"] = snippet


def _so360_html(
    query: str,
    max_results: int,
    *,
    transport: httpx.BaseTransport | None = None,
    budget: _SearchBudget,
) -> list[dict[str, Any]]:
    budget.remaining()
    try:
        with httpx.Client(
            transport=transport,
            timeout=httpx.Timeout(budget.remaining()),
            follow_redirects=False,
            event_hooks={"request": [_require_nonfinancial_search_request]},
            trust_env=False,
            headers={
                "Accept": "text/html,application/xhtml+xml",
                "Accept-Language": "zh-CN,zh;q=0.9,en;q=0.5",
                "User-Agent": "YiChen-Web-Search/0.1",
            },
        ) as client:
            budget.remaining()
            with client.stream(
                "GET",
                SO360_SEARCH_ENDPOINT,
                params={"q": query},
                timeout=httpx.Timeout(budget.remaining()),
            ) as response:
                budget.remaining()
                _raise_html_search_status(response)
                content_type = response.headers.get("content-type", "")
                if content_type and not any(
                    kind in content_type.lower()
                    for kind in ("text/html", "application/xhtml+xml")
                ):
                    raise SearchProviderError("response_invalid")
                body = _bounded_response_bytes(response, budget=budget)
    except SearchProviderError:
        raise
    except httpx.TimeoutException:
        raise SearchProviderError("timeout") from None
    except httpx.RequestError:
        raise SearchProviderError("upstream_unavailable") from None
    budget.remaining()
    parser = _So360ResultParser(max_results)
    try:
        parser.feed(body.decode("utf-8", errors="replace"))
        parser.close()
        parser.finish()
        budget.remaining()
    except (UnicodeError, ValueError):
        raise SearchProviderError("response_invalid") from None
    valid_results = [
        result
        for result in parser.results
        if _normalized_public_url(result.get("url")) is not None
    ]
    document_text = re.sub(r"\s+", " ", "".join(parser.document_text)).lower()
    anti_bot_markers = (
        "安全验证",
        "人机验证",
        "请输入验证码",
        "访问过于频繁",
        "异常访问",
        "访问受限",
        "please verify you are human",
        "unusual traffic",
    )
    if any(marker in document_text for marker in anti_bot_markers):
        raise SearchProviderError("rate_limited")
    body_lower = body[:131_072].lower()
    if any(
        marker in body_lower
        for marker in (b"verifycaptcha", b'name="captcha"', b'id="captcha"')
    ):
        raise SearchProviderError("rate_limited")
    if valid_results:
        return valid_results
    no_result_markers = (
        "抱歉，没有找到",
        "没有找到相关结果",
        "未找到相关结果",
    )
    if any(marker in document_text for marker in no_result_markers):
        return []
    if parser.saw_result_container:
        raise SearchProviderError("response_invalid")
    raise SearchProviderError("response_invalid")


def _raise_html_search_status(response: httpx.Response) -> None:
    if response.status_code == 429:
        raise SearchProviderError(
            "rate_limited",
            retry_after_ms=_http_retry_after_ms(response),
        )
    if 300 <= response.status_code < 400:
        if _is_verification_redirect(response.headers.get("location")):
            raise SearchProviderError("rate_limited")
        raise SearchProviderError("upstream_unavailable")
    if response.status_code >= 500:
        raise SearchProviderError("upstream_unavailable")
    if response.status_code >= 400:
        raise SearchProviderError("request_rejected")


def _is_verification_redirect(location: str | None) -> bool:
    if not location or len(location) > 8192:
        return False
    try:
        parsed = urlsplit(location)
        hostname = (parsed.hostname or "").casefold().rstrip(".")
    except (UnicodeError, ValueError):
        return False
    if hostname in {"verify.so.com"} or hostname.startswith(
        ("verify.", "captcha.")
    ):
        return True
    target = f"{parsed.path}?{parsed.query}".casefold()
    return any(
        marker in target
        for marker in (
            "/captcha",
            "verifycaptcha",
            "/verify",
            "m=verify",
            "a=verify",
            "antispider",
            "/challenge",
            "/sorry",
            "wappass",
        )
    )


def _bounded_response_bytes(
    response: httpx.Response,
    *,
    budget: _SearchBudget,
) -> bytes:
    budget.remaining()
    content_length = response.headers.get("content-length")
    if content_length is not None:
        try:
            if int(content_length) > MAX_UPSTREAM_RESPONSE_BYTES:
                raise SearchProviderError("response_too_large")
        except ValueError:
            raise SearchProviderError("response_invalid") from None
    chunks: list[bytes] = []
    size = 0
    stream = iter(response.iter_bytes())
    while True:
        budget.remaining()
        try:
            chunk = next(stream)
        except StopIteration:
            budget.remaining()
            break
        budget.remaining()
        size += len(chunk)
        if size > MAX_UPSTREAM_RESPONSE_BYTES:
            raise SearchProviderError("response_too_large")
        chunks.append(chunk)
    return b"".join(chunks)


def _bounded_json_response(
    response: httpx.Response,
    *,
    budget: _SearchBudget,
) -> dict[str, Any]:
    try:
        payload = json.loads(_bounded_response_bytes(response, budget=budget))
        budget.remaining()
    except (UnicodeDecodeError, json.JSONDecodeError):
        raise SearchProviderError("response_invalid") from None
    if not isinstance(payload, dict):
        raise SearchProviderError("response_invalid")
    return payload


def _bounded_retry_after_ms(seconds: float) -> int:
    return min(
        MAX_RETRY_AFTER_MS,
        max(1, math.ceil(seconds * 1_000)),
    )


def _http_retry_after_ms(response: httpx.Response) -> int | None:
    value = response.headers.get("retry-after")
    if value is None:
        return None
    try:
        seconds = float(value.strip())
    except ValueError:
        try:
            parsed = email.utils.parsedate_to_datetime(value)
            seconds = parsed.timestamp() - time.time()
        except (TypeError, ValueError, OverflowError):
            return None
    if not math.isfinite(seconds) or seconds <= 0:
        return None
    return _bounded_retry_after_ms(seconds)



def _cancelled(value: Any) -> bool:
    if value is None:
        return False
    is_set = getattr(value, "is_set", None)
    if callable(is_set):
        return bool(is_set())
    if callable(value):
        return bool(value())
    return bool(value)


def _raise_if_cancelled(value: Any) -> None:
    if _cancelled(value):
        raise SearchProviderError("cancelled")

