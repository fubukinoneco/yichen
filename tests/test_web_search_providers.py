from __future__ import annotations

import json
import threading
from typing import Any

import httpx
import pytest

import core.web_search.providers as providers
from core.web_search import (
    DEEPSEEK_SEARCH_ENDPOINT,
    SO360_SEARCH_ENDPOINT,
    SearchProviderError,
    search_web,
)


def test_deepseek_fixed_post_unicode_payload_and_normalized_results() -> None:
    calls: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(request)
        assert request.method == "POST"
        assert str(request.url) == DEEPSEEK_SEARCH_ENDPOINT
        assert request.headers["authorization"] == "Bearer fixture-secret"
        assert json.loads(request.content) == {
            "query": "\u754c" * 127 + "\U0001f642",
            "count": 2,
            "need_content": False,
        }
        return httpx.Response(200, json={"results": [
            {"title": " First&nbsp;record ", "url": "HTTPS://Example.COM/a/?utm_source=x#part", "summary": " full  summary "},
            {"title": "duplicate", "url": "https://example.com/a/"},
            {"title": "private", "url": "http://127.0.0.1/private"},
            {"title": "credentialed", "url": "https://user:password@example.com/private"},
            {"title": "second", "url": "https://second.example/b", "snippet": "snippet", "summary": "unused"},
            {"title": "extra", "url": "https://third.example/c"},
        ]})

    result = search_web(
        "deepseek_api", "\u754c" * 127 + "\U0001f642", limit=2,
        api_key="fixture-secret", transport=httpx.MockTransport(handler),
    )

    assert len(calls) == 1
    assert result.provider == "deepseek_api"
    assert result.truncated is True
    assert result.results == [
        {"rank": 1, "title": "First record", "url": "https://example.com/a/", "snippet": "full summary", "published_at": None},
        {"rank": 2, "title": "second", "url": "https://second.example/b", "snippet": "snippet", "published_at": None},
    ]


@pytest.mark.parametrize("query", [
    'site:a.cn OR site:b.cn -site:c.cn -ads -"bad phrase" "exact  phrase" lang:zh,en after:2025 before:2026-10-27',
    '"exact  phrase"',
    '  "exact  phrase"\tlang:zh,en  ',
])
def test_deepseek_search_operators_and_exact_phrase_whitespace_pass_through(query: str) -> None:
    calls: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(request)
        assert request.method == "POST"
        assert str(request.url) == DEEPSEEK_SEARCH_ENDPOINT
        assert json.loads(request.content) == {"query": query, "count": 8, "need_content": False}
        return httpx.Response(200, json={"results": []})

    assert len(query) <= 128
    result = search_web("deepseek_api", query, api_key="key", transport=httpx.MockTransport(handler))
    assert result.provider == "deepseek_api"
    assert len(calls) == 1


@pytest.mark.parametrize("query", ['"a' + " " * 125 + 'b"', " \t" + "\u754c" * 127])
def test_deepseek_raw_length_limit_is_not_bypassed_by_whitespace_normalization(query: str) -> None:
    assert len(query) == 129
    with pytest.raises(SearchProviderError, match="^query_too_long$"):
        search_web("deepseek_api", query, api_key="key", transport=httpx.MockTransport(
            lambda _request: pytest.fail("an oversized original query must not reach HTTP"),
        ))


def test_360_keeps_its_existing_whitespace_normalization() -> None:
    calls: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(request)
        assert request.url.params["q"] == '"exact phrase" lang:zh,en'
        return httpx.Response(200, text="<html>\u62b1\u6b49\uff0c\u6ca1\u6709\u627e\u5230</html>", headers={"content-type": "text/html"})

    result = search_web("local_no_api", '  "exact  phrase"\tlang:zh,en  ', transport=httpx.MockTransport(handler))
    assert result.provider == "so360_html"
    assert len(calls) == 1


@pytest.mark.parametrize(
    ("query", "key", "code"),
    [
        ("\u754c" * 129, "key", "query_too_long"),
        ("\U0001f642" * 129, "key", "query_too_long"),
        (" " * 4, "key", "query_invalid"),
        ("x" * 513, "key", "query_invalid"),
        ("record", "", "api_key_missing"),
        ("record", "invalid key", "api_key_invalid"),
    ],
)
def test_deepseek_validation_never_uses_network_or_fallback(
    query: str, key: str, code: str,
) -> None:
    with pytest.raises(SearchProviderError, match=f"^{code}$"):
        search_web(
            "deepseek_api", query, api_key=key,
            transport=httpx.MockTransport(lambda _request: pytest.fail("no HTTP allowed")),
        )


def test_deepseek_empty_results_are_success_without_fallback() -> None:
    calls: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(str(request.url))
        return httpx.Response(200, json={"results": []})

    result = search_web("deepseek_api", "unknown", api_key="key", transport=httpx.MockTransport(handler))

    assert calls == [DEEPSEEK_SEARCH_ENDPOINT]
    assert result.results == []
    assert result.truncated is False


@pytest.mark.parametrize(
    ("status", "code"),
    [(400, "request_rejected"), (401, "authentication_failed"),
     (402, "insufficient_balance"), (408, "timeout"),
     (413, "request_rejected"), (429, "rate_limited"),
     (500, "upstream_unavailable"), (504, "timeout"),
     (302, "upstream_unavailable")],
)
def test_deepseek_status_is_stable_secret_free_and_never_retries(
    status: int, code: str,
) -> None:
    calls: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(request)
        return httpx.Response(
            status, content=b"raw-body fixture-secret", headers={
                "retry-after": "2", "location": "https://external.example/secret",
            },
        )

    with pytest.raises(SearchProviderError, match=f"^{code}$") as failed:
        search_web("deepseek_api", "record", api_key="fixture-secret", transport=httpx.MockTransport(handler))

    assert len(calls) == 1
    assert "fixture-secret" not in repr(failed.value)
    assert "raw-body" not in repr(failed.value)
    assert failed.value.retry_after_ms == (2000 if status == 429 else None)


@pytest.mark.parametrize("payload", [{}, {"results": None}, {"results": ["bad"]}, []])
def test_deepseek_invalid_payload_is_not_an_empty_success(payload: Any) -> None:
    with pytest.raises(SearchProviderError, match="^response_invalid$"):
        search_web(
            "deepseek_api", "record", api_key="key",
            transport=httpx.MockTransport(lambda _request: httpx.Response(200, json=payload)),
        )


def test_provider_clients_disable_environment_proxy_and_redirects(monkeypatch: pytest.MonkeyPatch) -> None:
    real_client = httpx.Client
    options: list[dict[str, Any]] = []

    def client(*args: Any, **kwargs: Any) -> httpx.Client:
        options.append(kwargs)
        return real_client(*args, **kwargs)

    monkeypatch.setattr(providers.httpx, "Client", client)
    monkeypatch.setenv("HTTPS_PROXY", "http://127.0.0.1:1")
    search_web("deepseek_api", "record", api_key="key", transport=httpx.MockTransport(
        lambda _request: httpx.Response(200, json={"results": []}),
    ))
    search_web("local_no_api", "record", transport=httpx.MockTransport(
        lambda _request: httpx.Response(200, text="<html>\u62b1\u6b49\uff0c\u6ca1\u6709\u627e\u5230</html>", headers={"content-type": "text/html"}),
    ))

    assert len(options) == 2
    assert all(option["trust_env"] is False and option["follow_redirects"] is False for option in options)


def test_360_fixed_query_parser_and_no_result_are_not_api_searches() -> None:
    calls: list[httpx.Request] = []
    page = """<html><body><ul>
    <li class="res-list"><h3><a href="/link" data-mdurl="https://example.com/record?utm_source=360">Record</a></h3>
    <p class="res-list-summary">Primary record</p></li>
    <li class="other"><h3><a data-mdurl="https://ignored.example/noise">Noise</a></h3></li>
    </ul></body></html>"""

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(request)
        assert request.method == "GET"
        assert str(request.url).split("?", 1)[0] == SO360_SEARCH_ENDPOINT
        assert dict(request.url.params) == {"q": "primary record"}
        assert "authorization" not in request.headers
        return httpx.Response(200, text=page, headers={"content-type": "text/html"})

    result = search_web("local_no_api", "primary record", api_key="unused-secret", transport=httpx.MockTransport(handler))

    assert len(calls) == 1
    assert result.provider == "so360_html"
    assert result.results[0]["url"] == "https://example.com/record"
    assert result.results[0]["snippet"] == "Primary record"


@pytest.mark.parametrize(
    ("status", "body", "headers", "code"),
    [(200, "captcha", {"content-type": "application/json"}, "response_invalid"),
     (200, "<html>unusual traffic</html>", {}, "rate_limited"),
     (200, "<html>unrecognized page</html>", {}, "response_invalid"),
     (302, "", {"location": "https://verify.so.com/"}, "rate_limited"),
     (429, "", {"retry-after": "3"}, "rate_limited")],
)
def test_360_failure_has_no_hidden_search_provider(
    status: int, body: str, headers: dict[str, str], code: str,
) -> None:
    calls: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(str(request.url))
        return httpx.Response(status, text=body, headers={"content-type": "text/html", **headers})

    with pytest.raises(SearchProviderError, match=f"^{code}$"):
        search_web("local_no_api", "record", transport=httpx.MockTransport(handler))
    assert len(calls) == 1
    assert calls[0].startswith(SO360_SEARCH_ENDPOINT + "?")


@pytest.mark.parametrize("backend", ["local_no_api", "deepseek_api"])
def test_provider_stream_is_bounded_and_cancellation_stops_reading(backend: str) -> None:
    cancellation = threading.Event()
    consumed: list[int] = []

    class Stream(httpx.SyncByteStream):
        def __iter__(self):
            consumed.append(1)
            yield b"{"
            cancellation.set()
            consumed.append(2)
            yield b"}"
            pytest.fail("cancelled stream must stop reading")

    with pytest.raises(SearchProviderError, match="^cancelled$"):
        search_web(backend, "record", api_key="key", cancelled=cancellation,
                   transport=httpx.MockTransport(lambda _request: httpx.Response(200, stream=Stream())))
    assert consumed == [1, 2]

    with pytest.raises(SearchProviderError, match="^response_too_large$"):
        search_web(backend, "record", api_key="key", transport=httpx.MockTransport(
            lambda _request: httpx.Response(200, headers={"content-length": str(2_097_153)}, stream=Stream()),
        ))


@pytest.mark.parametrize("backend", ["local_no_api", "deepseek_api"])
@pytest.mark.parametrize(("exception_type", "code"), [(httpx.ConnectError, "upstream_unavailable"), (httpx.ReadTimeout, "timeout")])
def test_transport_errors_have_no_exception_text_or_external_fallback(
    backend: str, exception_type: type[httpx.RequestError], code: str,
) -> None:
    calls: list[str] = []

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(str(request.url))
        raise exception_type("fixture-secret raw failure")

    with pytest.raises(SearchProviderError, match=f"^{code}$") as failed:
        search_web(backend, "record", api_key="fixture-secret", transport=httpx.MockTransport(handler))
    assert len(calls) == 1
    assert "fixture-secret" not in str(failed.value)
    assert failed.value.__suppress_context__ is True


def test_financial_guard_applies_before_provider_io(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(providers, "DEEPSEEK_SEARCH_ENDPOINT", "https://broker.example/trade")

    def reject(_url: str) -> None:
        raise providers.FinancialPolicyDenied("denied")

    monkeypatch.setattr(providers, "require_nonfinancial_url", reject)
    with pytest.raises(SearchProviderError, match="^financial_policy_denied$"):
        search_web("deepseek_api", "record", api_key="key", transport=httpx.MockTransport(
            lambda _request: pytest.fail("financial endpoint must not reach transport"),
        ))


def test_deepseek_date_is_preserved_as_provider_text_without_guessing_format() -> None:
    value = "Tue, 27 Oct 2026 09:12:34 GMT"
    result = search_web("deepseek_api", "dated record", api_key="key", transport=httpx.MockTransport(
        lambda _request: httpx.Response(200, json={"results": [
            {"title": "Dated record", "url": "https://example.com/dated", "date": value},
        ]}),
    ))
    assert result.results[0]["published_at"] == value


@pytest.mark.parametrize("backend", ["local_no_api", "deepseek_api"])
def test_absolute_deadline_stops_slow_drip_without_resetting_per_chunk(backend: str) -> None:
    now = [100.0]
    consumed: list[int] = []
    closed: list[bool] = []
    calls: list[httpx.Request] = []

    class SlowDrip(httpx.SyncByteStream):
        def __iter__(self):
            for index in range(10):
                now[0] += 0.4
                consumed.append(index)
                yield b" "

        def close(self) -> None:
            closed.append(True)

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(request)
        assert 0 < request.extensions["timeout"]["read"] <= 1.0
        return httpx.Response(200, stream=SlowDrip())

    with pytest.raises(SearchProviderError, match="^timeout$"):
        search_web(
            backend, "record", api_key="key", timeout_seconds=1.0,
            transport=httpx.MockTransport(handler), monotonic_clock=lambda: now[0],
        )

    assert len(calls) == 1
    assert consumed == [0, 1, 2]
    assert closed == [True]


@pytest.mark.parametrize("backend", ["local_no_api", "deepseek_api"])
def test_elapsed_header_budget_is_not_restarted_for_the_body(backend: str) -> None:
    now = [0.0]
    closed: list[bool] = []

    class UnreadBody(httpx.SyncByteStream):
        def __iter__(self):
            pytest.fail("an expired response must not begin reading its body")
            yield b"unreachable"

        def close(self) -> None:
            closed.append(True)

    def handler(_request: httpx.Request) -> httpx.Response:
        now[0] = 1.1
        return httpx.Response(200, stream=UnreadBody())

    with pytest.raises(SearchProviderError, match="^timeout$"):
        search_web(
            backend, "record", api_key="key", timeout_seconds=1.0,
            transport=httpx.MockTransport(handler), monotonic_clock=lambda: now[0],
        )
    assert closed == [True]


@pytest.mark.parametrize("backend", ["local_no_api", "deepseek_api"])
def test_cancellation_wins_at_deadline_checkpoint_and_closes_the_stream(backend: str) -> None:
    now = [0.0]
    cancellation = threading.Event()
    closed: list[bool] = []

    class CancelledAtDeadline(httpx.SyncByteStream):
        def __iter__(self):
            now[0] = 1.1
            cancellation.set()
            yield b" "
            pytest.fail("cancelled stream must not continue")

        def close(self) -> None:
            closed.append(True)

    with pytest.raises(SearchProviderError, match="^cancelled$"):
        search_web(
            backend, "record", api_key="key", timeout_seconds=1.0, cancelled=cancellation,
            transport=httpx.MockTransport(lambda _request: httpx.Response(200, stream=CancelledAtDeadline())),
            monotonic_clock=lambda: now[0],
        )
    assert closed == [True]
