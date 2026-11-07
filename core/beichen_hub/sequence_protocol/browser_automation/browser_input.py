"""Browser Input Script for Sequence Protocol."""

from typing import Any, Dict

# Import shared page instances
from core.beichen_hub.sequence_protocol.browser_automation.event_loop import run_async
from core.beichen_hub.sequence_protocol.browser_automation.shared import (
    BrowserScopeError,
    PLAYWRIGHT_AVAILABLE,
    get_page,
    require_protocol_scope,
    scope_error,
    validate_protocol_scope,
)


async def _input_text(
    scope: str,
    page_id: str,
    selector: str,
    text: str,
    clear: bool = True,
    timeout: float = 30000,
    wait_for_selector: bool = True,
) -> Dict[str, Any]:
    """Input text into an element using a selector."""
    page = get_page(scope, page_id)
    if page is None:
        return {
            "success": False,
            "error": f"Page instance {page_id} not found. Please navigate to a URL first.",
        }
    if wait_for_selector:
        await page.wait_for_selector(selector, timeout=timeout)

    if clear:
        await page.fill(selector, "", timeout=timeout)

    await page.fill(selector, text, timeout=timeout)

    return {
        "success": True,
        "page_id": page_id,
        "selector": selector,
        "text_input": text,
        "url": page.url,
        "title": await page.title(),
    }


def input_text(
    scope: str,
    page_id: str,
    selector: str,
    text: str,
    clear: bool = True,
    timeout: float = 30000,
    wait_for_selector: bool = True,
) -> Dict[str, Any]:
    """Input text into an element (sync wrapper)."""
    try:
        scope = validate_protocol_scope(scope)
    except BrowserScopeError as exc:
        return scope_error(exc)
    if not PLAYWRIGHT_AVAILABLE:
        return {
            "success": False,
            "error": "Playwright is not installed. Please install it with 'pip install playwright' and then 'playwright install'.",
        }
    try:
        return run_async(
            scope,
            _input_text(
                scope,
                page_id,
                selector,
                text,
                clear,
                timeout,
                wait_for_selector,
            ),
        )
    except Exception as e:
        return {
            "success": False,
            "error": f"Failed to input text: {str(e)}",
        }


def run(**kwargs: Any) -> Dict[str, Any]:
    """Entry point for the script node."""
    try:
        scope = require_protocol_scope(kwargs)
    except BrowserScopeError as exc:
        return scope_error(exc)
    page_id = kwargs.get("page_id") or kwargs.get("browser_navigate.page_id")
    selector = kwargs.get("selector")
    text = kwargs.get("text")

    if not page_id:
        return {"success": False, "error": "page_id is required. Please navigate to a URL first."}
    if not selector:
        return {"success": False, "error": "selector is required."}
    if text is None:
        return {"success": False, "error": "text is required."}

    clear = kwargs.get("clear", True)
    timeout = kwargs.get("timeout", 30000)
    wait_for_selector = kwargs.get("wait_for_selector", True)

    return input_text(
        scope=scope,
        page_id=page_id,
        selector=selector,
        text=text,
        clear=clear,
        timeout=timeout,
        wait_for_selector=wait_for_selector,
    )
