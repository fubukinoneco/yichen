import pytest

from core.web_search.research_policy import NO_MATCH_FEEDBACK, SearchPageNotice, SearchPages


def results(count):
    return [{"rank": i, "url": f"https://example.test/{i}", "snippet": "文" * 512}
            for i in range(1, count + 1)]


def test_five_visible_then_local_pages_from_one_result_set():
    pages = SearchPages()
    raw = results(20)
    first = pages.first("a", raw, attempt=pages.begin("a"), metadata={"provider": "fixture"})
    info = first["pagination"]
    assert (info["page"], info["total_pages"], info["total_results"], info["has_next"]) == (1, 4, 20, True)
    key = info["snapshot_id"]
    first["rows"][0]["url"] = "changed"
    cached = [pages.read("a", key, page) for page in (1, 2, 3, 4)]
    assert [r["rank"] for p in cached for r in p["rows"]] == list(range(1, 21))
    assert cached[-1]["pagination"]["has_next"] is False
    assert all(len(r["snippet"]) <= 200 for p in cached for r in p["rows"])
    assert cached[0]["rows"][0]["url"] == raw[0]["url"] and len(raw[0]["snippet"]) == 512
    assert cached[-1]["metadata"] == {"provider": "fixture"}
    with pytest.raises(SearchPageNotice, match="page_out_of_range"):
        pages.read("a", key, 5)


def test_three_reported_misses_stop_only_this_line_of_search():
    pages = SearchPages()
    prev = None
    for expected in (1, 2, 3):
        attempt = pages.begin("a", prev)
        assert attempt == expected
        item = pages.first("a", [] if expected == 1 else results(1), attempt)
        prev = item["pagination"]["snapshot_id"]
    # A nonempty result isn't automatically a hit. Conversely, a third search
    # that *did* help can still be read normally; the harness decides relevance.
    assert pages.read("a", prev, 1)["rows"][0]["rank"] == 1
    with pytest.raises(SearchPageNotice) as exhausted:
        pages.begin("a", prev)
    assert exhausted.value.feedback == NO_MATCH_FEEDBACK
    assert pages.begin("a") == 1


def test_expiry_replacement_and_ownership_do_not_fetch_a_replacement():
    now = [0]
    pages = SearchPages(capacity=2, ttl_seconds=10, clock=lambda: now[0])
    def new(scope):
        return pages.first(scope, results(6))["pagination"]["snapshot_id"]
    a, b = new("run-a"), new("run-b")
    with pytest.raises(SearchPageNotice, match="snapshot_unavailable"):
        pages.read("run-a", b, 2)
    now[0] = 4
    a2 = new("run-a")
    with pytest.raises(SearchPageNotice, match="snapshot_unavailable"):
        pages.read("run-a", a, 2)
    new("run-c")
    with pytest.raises(SearchPageNotice, match="snapshot_unavailable"):
        pages.read("run-b", b, 2)
    assert len(pages.read("run-a", a2, 2)["rows"]) == 1
    now[0] = 14
    with pytest.raises(SearchPageNotice, match="snapshot_unavailable"):
        pages.read("run-a", a2, 1)
