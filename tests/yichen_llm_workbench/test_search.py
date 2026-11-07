from __future__ import annotations

import concurrent.futures
import json
import threading
import time
from pathlib import Path
from typing import Any

import httpx
import pytest
from pydantic import ValidationError

import core.yichen_llm_workbench.search as search_module
from core.web_search import DEEPSEEK_SEARCH_ENDPOINT, SO360_SEARCH_ENDPOINT
from core.yichen_llm_workbench.config_store import WorkbenchConfigStore
from core.yichen_llm_workbench.contracts import WebSearchRequest, WebSearchSettingsConfig
from core.yichen_llm_workbench.search import (
    LOCAL_PROVIDER_COOLDOWN_SECONDS,
    LOCAL_PROVIDER_TRANSIENT_COOLDOWN_SECONDS,
    WebSearchError,
    WebSearchResearchIntent,
    WebSearchService,
    build_research_search_snapshot,
)


PROJECT_ROOT = Path(__file__).resolve().parents[2]
RESOURCE_CONFIG = PROJECT_ROOT / "core" / "yichen_llm_workbench" / "config"


def test_packaged_search_configuration_is_independent_and_defaults_to_no_api(
    tmp_path: Path,
) -> None:
    store = WorkbenchConfigStore(tmp_path / "config", RESOURCE_CONFIG)

    store.initialize()

    settings = store.load_search()
    assert store.search_path == (tmp_path / "config" / "search.json").resolve()
    assert settings.backend.value == "local_no_api"
    assert settings.api_key == ""
    assert settings.default_limit == 8
    assert settings.default_region == "cn-zh"


def test_search_contract_rejects_unknown_fields_and_oversized_queries() -> None:
    assert len(WebSearchRequest(query="x" * 512).query) == 512
    with pytest.raises(ValidationError):
        WebSearchRequest.model_validate({"query": "x", "unexpected": True})
    with pytest.raises(ValidationError):
        WebSearchRequest.model_validate({"query": "x" * 513})


def test_local_no_api_search_is_singleflight_and_waiter_cancels_promptly() -> None:
    lock = threading.Lock()
    release = threading.Event()
    running = threading.Event()
    active = 0
    maximum = 0

    def runner(*_arguments: Any) -> list[dict[str, Any]]:
        nonlocal active, maximum
        with lock:
            active += 1
            maximum = max(maximum, active)
            running.set()
        assert release.wait(timeout=2)
        with lock:
            active -= 1
        return []

    service = WebSearchService(
        WebSearchSettingsConfig(),
        so360_runner=runner,
        local_no_api_min_interval_seconds=0,
    )
    failures: list[BaseException] = []

    def invoke(cancellation: threading.Event | None = None) -> None:
        try:
            service.search(
                WebSearchRequest(query="bounded"),
                cancelled=cancellation,
            )
        except BaseException as error:  # pragma: no cover - asserted below
            failures.append(error)

    cancellation = threading.Event()
    first = threading.Thread(target=invoke)
    second = threading.Thread(target=invoke, args=(cancellation,))
    first.start()
    assert running.wait(timeout=1)
    second.start()
    with pytest.raises(WebSearchError, match="^llm.web_search.busy$"):
        service.search(WebSearchRequest(query="third"))
    cancellation.set()
    second.join(timeout=0.5)
    assert not second.is_alive()
    release.set()
    first.join(timeout=2)
    assert not first.is_alive()
    service.close()

    assert maximum == 1
    assert len(failures) == 1
    assert str(failures[0]) == "llm.web_search.cancelled"


def test_local_no_api_search_spaces_consecutive_public_search_chains() -> None:
    starts: list[float] = []

    def runner(*_arguments: Any) -> list[dict[str, Any]]:
        starts.append(time.monotonic())
        return [{"title": "result", "url": "https://example.com/result"}]

    service = WebSearchService(
        WebSearchSettingsConfig(request_timeout_seconds=2),
        so360_runner=runner,
        local_no_api_min_interval_seconds=0.05,
    )
    try:
        service.search(WebSearchRequest(query="first"))
        service.search(WebSearchRequest(query="second"))
    finally:
        service.close()

    assert len(starts) == 2
    assert starts[1] - starts[0] >= 0.04


def test_closed_search_generation_must_finish_before_reopen() -> None:
    lock = threading.Lock()
    entered = threading.Event()
    release = threading.Event()
    active = 0
    maximum = 0
    calls = 0
    worker_threads: list[threading.Thread] = []

    def runner(*_arguments: Any) -> list[dict[str, Any]]:
        nonlocal active, maximum, calls
        with lock:
            calls += 1
            active += 1
            maximum = max(maximum, active)
            worker_threads.append(threading.current_thread())
            entered.set()
        assert release.wait(timeout=2)
        with lock:
            active -= 1
        return [{"title": "result", "url": "https://example.com/result"}]

    service = WebSearchService(
        WebSearchSettingsConfig(),
        so360_runner=runner,
        local_no_api_min_interval_seconds=0,
    )
    failures: list[BaseException] = []

    def invoke() -> None:
        try:
            service.search(WebSearchRequest(query="old generation"))
        except BaseException as error:  # pragma: no cover - asserted below
            failures.append(error)

    invocation = threading.Thread(target=invoke)
    invocation.start()
    assert entered.wait(timeout=1)

    service.close()
    with pytest.raises(WebSearchError, match="^llm.web_search.busy$"):
        service.start()

    release.set()
    invocation.join(timeout=2)
    assert not invocation.is_alive()

    service.start()
    assert not worker_threads[0].is_alive()
    try:
        recovered = service.search(WebSearchRequest(query="new generation"))
    finally:
        service.close()

    assert failures == []
    assert recovered["results"][0]["url"] == "https://example.com/result"
    assert calls == 2
    assert maximum == 1


def test_v2_owner_releases_token_when_queued_search_future_is_cancelled(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """A queued v2 dispatch must not pin its service owner after close()."""

    from core.yichen_llm_workbench.v2.tools import web as web_tools_module

    entered = threading.Event()
    release = threading.Event()
    tokens: list[object | None] = []
    failures: list[BaseException] = []

    class _Authority:
        pass

    authority = _Authority()

    def runner(*_arguments: Any) -> list[dict[str, Any]]:
        entered.set()
        assert release.wait(timeout=2)
        return [{"title": "result", "url": "https://example.com/result"}]

    service = WebSearchService(
        WebSearchSettingsConfig(),
        so360_runner=runner,
        local_no_api_min_interval_seconds=0,
    )
    original_executor = service._executor
    service._executor = concurrent.futures.ThreadPoolExecutor(
        max_workers=1,
        thread_name_prefix="queued-web-search-test",
    )
    original_executor.shutdown(wait=True, cancel_futures=True)

    original_register = search_module._register_v2_web_search_execution

    def track_token(*arguments: Any, **kwargs: Any) -> object | None:
        token = original_register(*arguments, **kwargs)
        tokens.append(token)
        return token

    monkeypatch.setattr(
        web_tools_module,
        "_web_runtime_authority_can_claim_service",
        lambda *_arguments, **_kwargs: True,
    )
    monkeypatch.setattr(
        web_tools_module,
        "_web_runtime_authority_can_invoke_service",
        lambda *_arguments, **_kwargs: True,
    )
    monkeypatch.setattr(
        search_module,
        "_register_v2_web_search_execution",
        track_token,
    )

    claimed = False
    released_owner = False
    invocations: list[threading.Thread] = []

    def invoke(query: str) -> None:
        try:
            search_module._invoke_v2_web_search_service(
                service,
                authority,
                object(),
                object(),
                WebSearchRequest(query=query),
            )
        except BaseException as error:  # asserted by lifecycle facts below
            failures.append(error)

    try:
        search_module._claim_v2_web_search_service(service, authority)
        claimed = True
        first = threading.Thread(target=invoke, args=("running",))
        second = threading.Thread(target=invoke, args=("queued",))
        invocations.extend((first, second))
        first.start()
        assert entered.wait(timeout=1)
        second.start()

        deadline = time.monotonic() + 1
        while len(service._active_futures) != 2 and time.monotonic() < deadline:
            time.sleep(0.005)
        assert len(service._active_futures) == 2
        assert len(tokens) == 2

        service.close()
        second.join(timeout=1)
        assert not second.is_alive()
        release.set()
        first.join(timeout=2)
        assert not first.is_alive()

        deadline = time.monotonic() + 1
        while service._active_futures and time.monotonic() < deadline:
            time.sleep(0.005)
        assert service._active_futures == set()
        assert search_module._v2_web_search_service_owner_is_releasable(
            service,
            authority,
        )
        search_module._release_v2_web_search_service(service, authority)
        released_owner = True
    finally:
        release.set()
        for invocation in invocations:
            invocation.join(timeout=2)
        service.close()
        if claimed and not released_owner:
            for token in tokens:
                search_module._abandon_v2_web_search_execution(service, token)
            if search_module._v2_web_search_service_owner_is_releasable(
                service,
                authority,
            ):
                search_module._release_v2_web_search_service(service, authority)

    assert len(failures) == 1
    assert isinstance(failures[0], WebSearchError)


def test_research_snapshot_is_discovery_only_and_tracks_source_novelty() -> None:
    first = build_research_search_snapshot(
        {
            "backend": "local_no_api",
            "provider": "so360_html",
            "query": "public record",
            "retrieved_at_unix_ms": 1,
            "truncated": False,
            "results": [
                {
                    "rank": 1,
                    "title": "Record",
                    "url": "https://example.com/item?utm_source=x&id=2",
                    "snippet": "A provider snapshot, not page evidence.",
                }
            ],
        },
        intent=WebSearchResearchIntent(
            purpose="Locate the primary public record",
            unknowns=("Which page is authoritative?",),
        ),
        query_cluster=("public   record", "public record primary"),
    )

    source_ref = first["sources"][0]["source_identity_ref"]
    second = build_research_search_snapshot(
        {
            "backend": "local_no_api",
            "provider": "so360_html",
            "query": "public record",
            "retrieved_at_unix_ms": 2,
            "truncated": False,
            "results": [
                {
                    "rank": 1,
                    "title": "Record again",
                    "url": "https://example.com/item?id=2&utm_medium=y",
                    "snippet": "Still only a search snapshot.",
                }
            ],
        },
        intent=WebSearchResearchIntent(
            purpose="Check whether discovery adds a new source",
            unknowns=("Is there a second source?",),
        ),
        query_cluster=("public record",),
        prior_source_identity_refs=(source_ref,),
    )

    assert first["evidence_status"] == "discovery_only"
    assert first["search_snapshot_is_page_body"] is False
    assert first["sources"][0]["url"] == "https://example.com/item?id=2"
    assert first["novelty"]["new_source_count"] == 1
    assert second["novelty"]["duplicate_source_identity_refs"] == [source_ref]
    assert second["novelty"]["zero_gain"] is True


def test_research_snapshot_brackets_ipv6_and_rejects_empty_or_zero_ports() -> None:
    intent = WebSearchResearchIntent(
        purpose="Preserve a canonical public source identity",
        unknowns=("Which source was discovered?",),
    )
    snapshot = build_research_search_snapshot(
        {
            "query": "ipv6 record",
            "results": [
                {
                    "rank": 1,
                    "title": "IPv6 record",
                    "url": "https://[2606:4700:4700::1111]:8443/path",
                }
            ],
        },
        intent=intent,
        query_cluster=("ipv6 record",),
    )

    assert snapshot["sources"][0]["url"] == (
        "https://[2606:4700:4700::1111]:8443/path"
    )
    for invalid in ("https://example.com:/path", "https://example.com:0/path"):
        with pytest.raises(ValueError, match="port"):
            build_research_search_snapshot(
                {
                    "query": "invalid port",
                    "results": [{"rank": 1, "title": "bad", "url": invalid}],
                },
                intent=intent,
                query_cluster=("invalid port",),
            )


@pytest.mark.parametrize("backend", ["brave_api", "baidu_html", "bing_rss", "duckduckgo_lightweight"])
def test_retired_configuration_resets_to_360_without_reusing_key(
    tmp_path: Path, backend: str,
) -> None:
    store = WorkbenchConfigStore(tmp_path / "config", RESOURCE_CONFIG)
    store.initialize()
    legacy = store.load_search().model_dump(mode="json")
    legacy.update({"backend": backend, "api_key": "retired-key", "default_limit": 11})
    store.search_path.write_text(json.dumps(legacy), encoding="utf-8")

    with pytest.warns(RuntimeWarning, match="reset to 360"):
        store.initialize()

    migrated = store.load_search()
    assert migrated.backend.value == "local_no_api"
    assert migrated.api_key == ""
    assert migrated.default_limit == 11
    assert json.loads(store.search_path.read_text(encoding="utf-8"))["api_key"] == ""


def test_so360_normalization_remains_shared_with_injected_adapter() -> None:
    calls: list[tuple[Any, ...]] = []

    def runner(*arguments: Any) -> list[dict[str, Any]]:
        calls.append(arguments)
        return [
            {"title": "  CPU&nbsp;Z ", "href": "HTTPS://Example.COM/tool/?utm_source=x#x", "body": "hardware  utility"},
            {"title": "duplicate", "href": "https://example.com/tool/"},
            {"title": "private", "href": "http://127.0.0.1/internal"},
            {"title": "second", "url": "https://second.example/page?gclid=x"},
            {"title": "extra", "url": "https://third.example/page"},
        ]

    service = WebSearchService(WebSearchSettingsConfig(default_limit=2), so360_runner=runner)
    try:
        result = service.search(WebSearchRequest(
            query="  cpu-z \n official ", region="us-en",
            safesearch="strict", time_range="week",
        ))
    finally:
        service.close()
    assert calls[0][:-1] == ("cpu-z \n official", "us-en", "strict", "week", 6)
    assert result["provider"] == "so360_html"
    assert result["truncated"] is True
    assert [row["url"] for row in result["results"]] == [
        "https://example.com/tool/", "https://second.example/page",
    ]
    assert result["results"][0]["title"] == "CPU Z"
    assert result["results"][0]["snippet"] == "hardware utility"


@pytest.mark.parametrize(
    ("code", "cooldown"),
    [
        ("llm.web_search.timeout", LOCAL_PROVIDER_TRANSIENT_COOLDOWN_SECONDS),
        ("llm.web_search.rate_limited", LOCAL_PROVIDER_COOLDOWN_SECONDS),
        ("llm.web_search.response_invalid", 0),
    ],
)
def test_only_360_is_attempted_and_existing_cooldown_contract_is_preserved(
    code: str, cooldown: float,
) -> None:
    now = [100.0]
    calls: list[str] = []

    def runner(query: str, *_arguments: Any) -> list[dict[str, Any]]:
        calls.append(query)
        raise WebSearchError(code)

    service = WebSearchService(
        WebSearchSettingsConfig(), so360_runner=runner,
        monotonic_clock=lambda: now[0], local_no_api_min_interval_seconds=0,
    )
    try:
        for query in ("first", "second"):
            with pytest.raises(WebSearchError, match=f"^{code}$") as failed:
                service.search(WebSearchRequest(query=query))
            assert (failed.value.retry_after_ms is not None) == (cooldown > 0)
        assert len(calls) == (1 if cooldown else 2)
        now[0] += cooldown + 0.001
        with pytest.raises(WebSearchError, match=f"^{code}$"):
            service.search(WebSearchRequest(query="third"))
        assert len(calls) == (2 if cooldown else 3)
    finally:
        service.close()


def test_deepseek_uses_shared_provider_and_never_360() -> None:
    calls: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(request)
        assert request.method == "POST"
        assert str(request.url) == DEEPSEEK_SEARCH_ENDPOINT
        assert request.headers["authorization"] == "Bearer test-deepseek-key"
        assert json.loads(request.content) == {"query": "primary record", "count": 3, "need_content": False}
        return httpx.Response(200, json={"results": [
            {"title": "Primary", "url": "https://example.com/primary", "summary": "record"},
        ]})

    service = WebSearchService(
        WebSearchSettingsConfig(backend="deepseek_api", api_key="test-deepseek-key"),
        http_transport=httpx.MockTransport(handler),
        so360_runner=lambda *_arguments: pytest.fail("DeepSeek must not fall back"),
    )
    try:
        result = service.search(WebSearchRequest(query="primary record", limit=3))
    finally:
        service.close()
    assert len(calls) == 1
    assert result["backend"] == result["provider"] == "deepseek_api"
    assert result["results"][0]["snippet"] == "record"


@pytest.mark.parametrize("query", ["\u754c" * 129, '"a' + " " * 125 + 'b"'])
def test_deepseek_129_character_query_is_rejected_before_measurement_or_io(query: str) -> None:
    class Recorder:
        def begin_provider_call(self, _provider: str) -> str:
            pytest.fail("invalid provider query must not claim physical I/O")

    service = WebSearchService(
        WebSearchSettingsConfig(backend="deepseek_api", api_key="test-key"),
        http_transport=httpx.MockTransport(lambda _request: pytest.fail("no provider I/O")),
    )
    try:
        request = WebSearchRequest(query=query)
        assert len(request.query) == 129
        with pytest.raises(WebSearchError, match="^llm.web_search.query_too_long$"):
            service.search(request, measurement_recorder=Recorder())
    finally:
        service.close()


@pytest.mark.parametrize("query", [
    'site:a.cn OR site:b.cn -site:c.cn -ads -"bad phrase" "exact  phrase" lang:zh,en after:2025 before:2026-10-27',
    '  "exact  phrase" lang:zh,en  ',
])
def test_deepseek_formal_request_preserves_operator_and_phrase_syntax_to_http(query: str) -> None:
    expected = query.strip()
    calls: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(request)
        assert request.method == "POST"
        assert str(request.url) == DEEPSEEK_SEARCH_ENDPOINT
        assert json.loads(request.content) == {"query": expected, "count": 8, "need_content": False}
        return httpx.Response(200, json={"results": []})

    request = WebSearchRequest(query=query, region="US-EN")
    assert request.query == expected
    assert '"exact  phrase"' in request.query
    assert request.region == "us-en"
    service = WebSearchService(
        WebSearchSettingsConfig(backend="deepseek_api", api_key="key"),
        http_transport=httpx.MockTransport(handler),
    )
    try:
        result = service.search(request)
    finally:
        service.close()
    assert result["query"] == expected
    assert result["backend"] == result["provider"] == "deepseek_api"
    assert len(calls) == 1


def test_360_formal_request_retains_existing_http_whitespace_normalization() -> None:
    calls: list[httpx.Request] = []

    def handler(request: httpx.Request) -> httpx.Response:
        calls.append(request)
        assert request.method == "GET"
        assert str(request.url).split("?", 1)[0] == SO360_SEARCH_ENDPOINT
        assert request.url.params["q"] == '"exact phrase" lang:zh,en'
        return httpx.Response(200, headers={"content-type": "text/html"}, text="""
            <html><li class="res-list"><h3>
            <a data-mdurl="https://example.com/record">Record</a>
            </h3></li></html>
        """)

    request = WebSearchRequest(query='  "exact  phrase"\tlang:zh,en  ')
    assert request.query == '"exact  phrase"\tlang:zh,en'
    service = WebSearchService(WebSearchSettingsConfig(), http_transport=httpx.MockTransport(handler))
    try:
        result = service.search(request)
    finally:
        service.close()
    assert len(calls) == 1
    assert result["provider"] == "so360_html"
    assert result["results"][0]["url"] == "https://example.com/record"


@pytest.mark.parametrize("query", [" \t\n ", "valid\x00invalid"])
def test_search_request_preserves_blank_and_control_character_rejection(query: str) -> None:
    with pytest.raises(ValidationError):
        WebSearchRequest(query=query)
