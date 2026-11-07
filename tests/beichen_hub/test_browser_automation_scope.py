from __future__ import annotations

import asyncio
import threading

from core.beichen_hub.sequence_protocol.browser_automation import (
    browser_click,
    browser_close,
    browser_get_html,
    browser_get_text,
    browser_input,
    browser_launch,
    browser_navigate,
    browser_screenshot,
)
from core.beichen_hub.sequence_protocol.browser_automation.event_loop import (
    active_scopes,
    run_async,
    stop_scope,
)
from core.beichen_hub.sequence_protocol.browser_automation.shared import (
    clear_browser_state,
    get_browser_instances,
    get_page_instances,
    register_browser,
    register_page,
)


SCOPE_A = "inv_" + "a" * 32
SCOPE_B = "inv_" + "b" * 32


class _Closable:
    def __init__(self) -> None:
        self.closed = False

    async def close(self) -> None:
        self.closed = True


class _Playwright:
    def __init__(self) -> None:
        self.stopped = False

    async def stop(self) -> None:
        self.stopped = True


def _clear() -> None:
    for scope in (SCOPE_A, SCOPE_B):
        clear_browser_state(scope)
        stop_scope(scope)


def test_all_browser_scripts_fail_closed_without_trusted_scope() -> None:
    scripts = (
        browser_launch,
        browser_navigate,
        browser_get_text,
        browser_get_html,
        browser_input,
        browser_click,
        browser_screenshot,
        browser_close,
    )
    for script in scripts:
        result = script.run()
        assert result["success"] is False
        assert "Trusted protocol invocation scope" in result["error"]


def test_browser_and_page_ids_are_invisible_across_invocation_scopes() -> None:
    _clear()
    try:
        browser = _Closable()
        page = _Closable()
        register_browser(
            SCOPE_A,
            "browser-a",
            {"browser": browser, "playwright": _Playwright()},
        )
        register_page(
            SCOPE_A,
            "page-a",
            instance_id="browser-a",
            page=page,
        )

        navigation = asyncio.run(
            browser_navigate._navigate(
                SCOPE_B,
                "https://example.com",
                "browser-a",
            )
        )
        text = asyncio.run(browser_get_text._get_text(SCOPE_B, "page-a"))
        screenshot = asyncio.run(
            browser_screenshot._take_screenshot(SCOPE_B, "page-a")
        )

        assert navigation["success"] is False
        assert text["success"] is False
        assert screenshot["success"] is False
        assert set(get_browser_instances(SCOPE_A)) == {"browser-a"}
        assert set(get_page_instances(SCOPE_A)) == {"page-a"}
        assert get_browser_instances(SCOPE_B) == {}
        assert get_page_instances(SCOPE_B) == {}
    finally:
        _clear()


def test_close_detaches_only_the_current_invocation_resources() -> None:
    _clear()
    try:
        browser_a = _Closable()
        browser_b = _Closable()
        playwright_a = _Playwright()
        playwright_b = _Playwright()
        page_a = _Closable()
        page_b = _Closable()
        for scope, browser, playwright, page in (
            (SCOPE_A, browser_a, playwright_a, page_a),
            (SCOPE_B, browser_b, playwright_b, page_b),
        ):
            register_browser(
                scope,
                "same-id",
                {"browser": browser, "playwright": playwright},
            )
            register_page(
                scope,
                "same-page-id",
                instance_id="same-id",
                page=page,
            )

        result = asyncio.run(browser_close._close_browser(SCOPE_A, "same-id"))

        assert result == {"success": True, "closed_instances": ["same-id"]}
        assert browser_a.closed is True
        assert playwright_a.stopped is True
        assert page_a.closed is True
        assert browser_b.closed is False
        assert playwright_b.stopped is False
        assert page_b.closed is False
        assert get_browser_instances(SCOPE_A) == {}
        assert get_page_instances(SCOPE_A) == {}
        assert set(get_browser_instances(SCOPE_B)) == {"same-id"}
        assert set(get_page_instances(SCOPE_B)) == {"same-page-id"}

        cross_scope = asyncio.run(
            browser_close._close_browser(SCOPE_A, "same-id")
        )
        assert cross_scope["success"] is False
        assert set(get_browser_instances(SCOPE_B)) == {"same-id"}
    finally:
        _clear()


def test_event_loops_are_distinct_and_stopped_per_invocation() -> None:
    _clear()

    async def thread_id() -> int:
        return threading.get_ident()

    try:
        thread_a = run_async(SCOPE_A, thread_id())
        thread_b = run_async(SCOPE_B, thread_id())
        assert thread_a != thread_b
        assert {SCOPE_A, SCOPE_B} <= active_scopes()

        stop_scope(SCOPE_A)
        assert SCOPE_A not in active_scopes()
        assert SCOPE_B in active_scopes()
        assert run_async(SCOPE_B, thread_id()) == thread_b
    finally:
        _clear()
