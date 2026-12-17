from __future__ import annotations

import json

import httpx
import pytest

from core.web_search.providers import (
    DEEPSEEK_SEARCH_ENDPOINT,
    SO360_SEARCH_ENDPOINT,
    project_model_search_snippet,
    search_web,
)


@pytest.mark.parametrize("snippet", ["", "Short query match", "\u754c" * 200])
def test_model_projection_keeps_short_snippets_verbatim(snippet: str) -> None:
    assert project_model_search_snippet(snippet) == snippet


@pytest.mark.parametrize("sentence", [
    "\u754c" * 132 + "\u3002\u300d",
    'This source matches the query. It says "' + "relevant text " * 9 + 'confirmed."',
])
def test_model_projection_prefers_a_complete_sentence(sentence: str) -> None:
    assert 100 <= len(sentence) < 200
    assert project_model_search_snippet(sentence + " " + "context " * 31) == sentence + "\u2026"


def test_model_projection_limit_counts_unicode_characters_not_bytes() -> None:
    snippet = "\U00020000" * 233
    assert project_model_search_snippet(snippet) == snippet[:199] + "\u2026"


@pytest.mark.parametrize("backend", ["deepseek_api", "local_no_api"])
def test_model_projection_preserves_the_single_provider_request_and_raw_excerpt(backend: str) -> None:
    upstream_snippet = "Relevant search match " + "x" * 340
    calls = []

    def respond(request: httpx.Request) -> httpx.Response:
        calls.append(request)
        if backend == "deepseek_api":
            assert request.method == "POST" and str(request.url) == DEEPSEEK_SEARCH_ENDPOINT
            assert json.loads(request.content) == {"query": "match", "count": 20, "need_content": False}
            return httpx.Response(200, json={"results": [{
                "title": "Record",
                "url": "https://example.com/record",
                "snippet": upstream_snippet,
                "summary": "Alternative synopsis",
            }]})
        assert request.method == "GET" and str(request.url).split("?", 1)[0] == SO360_SEARCH_ENDPOINT
        assert dict(request.url.params) == {"q": "match"}
        assert "authorization" not in request.headers
        return httpx.Response(200, text=(
            '<li class="res-list"><h3><a data-mdurl="https://example.com/record">Record</a></h3>'
            f'<p class="res-list-summary">{upstream_snippet}</p></li>'
        ), headers={"content-type": "text/html"})

    result = search_web(
        backend, "match", limit=20, api_key="fixture-key", transport=httpx.MockTransport(respond),
    )

    assert len(calls) == 1
    assert len(result.results) == 1
    assert project_model_search_snippet(result.results[0]["snippet"]) == upstream_snippet[:199] + "\u2026"
    assert result.results[0]["snippet"] == upstream_snippet
