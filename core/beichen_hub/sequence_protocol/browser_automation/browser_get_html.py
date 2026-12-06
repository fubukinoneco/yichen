"""Browser Get HTML Script for Sequence Protocol."""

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


async def _get_html(
    scope: str,
    page_id: str,
    selector: str = "html",
    timeout: float = 30000,
    wait_for_selector: bool = True,
) -> Dict[str, Any]:
    """Get HTML content from an element using a selector."""
    page = get_page(scope, page_id)
    if page is None:
        return {
            "success": False,
            "error": f"Page instance {page_id} not found. Please navigate to a URL first.",
        }
    if wait_for_selector and selector != "html":
        await page.wait_for_selector(selector, timeout=timeout)

    html = await page.inner_html(selector, timeout=timeout)

    return {
        "success": True,
        "page_id": page_id,
        "selector": selector,
        "html": html,
        "url": page.url,
        "title": await page.title(),
    }


def get_html(
    scope: str,
    page_id: str,
    selector: str = "html",
    timeout: float = 30000,
    wait_for_selector: bool = True,
) -> Dict[str, Any]:
    """Get HTML content (sync wrapper)."""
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
            _get_html(scope, page_id, selector, timeout, wait_for_selector),
        )
    except Exception as e:
        return {
            "success": False,
            "error": f"Failed to get HTML: {str(e)}",
        }


def run(**kwargs: Any) -> Dict[str, Any]:
    """Entry point for the script node."""
    try:
        scope = require_protocol_scope(kwargs)
    except BrowserScopeError as exc:
        return scope_error(exc)
    page_id = kwargs.get("page_id") or kwargs.get("browser_navigate.page_id")
    selector = kwargs.get("selector", "html")

    if not page_id:
        return {"success": False, "error": "page_id is required. Please navigate to a URL first."}

    timeout = kwargs.get("timeout", 30000)
    wait_for_selector = kwargs.get("wait_for_selector", True)

    return get_html(
        scope=scope,
        page_id=page_id,
        selector=selector,
        timeout=timeout,
        wait_for_selector=wait_for_selector,
    )
