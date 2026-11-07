"""Browser Screenshot script for Sequence Protocol."""

import base64
from typing import Any, Dict

# Import shared global state
from core.beichen_hub.sequence_protocol.browser_automation.event_loop import run_async
from core.beichen_hub.sequence_protocol.browser_automation.shared import (
    BrowserScopeError,
    PLAYWRIGHT_AVAILABLE,
    get_page,
    require_protocol_scope,
    scope_error,
    validate_protocol_scope,
)


async def _take_screenshot(
    scope: str,
    page_id: str | None = None,
    full_page: bool = True,
) -> Dict[str, Any]:
    """Take a screenshot of a page owned by this invocation."""
    if not isinstance(page_id, str) or not page_id:
        return {
            "success": False,
            "error": "page_id is required. Please navigate to a URL first.",
        }
    page = get_page(scope, page_id)
    if page is None:
        return {
            "success": False,
            "error": f"Page instance {page_id} not found. Please navigate to a URL first.",
        }
    screenshot_bytes = await page.screenshot(full_page=full_page)
    screenshot_base64 = base64.b64encode(screenshot_bytes).decode("utf-8")

    return {
        "success": True,
        "page_id": page_id,
        "full_page": full_page,
        "screenshot_preview": f"base64 data (length: {len(screenshot_base64)} chars)",
        "url": page.url,
        "title": await page.title(),
    }


def take_screenshot(
    scope: str,
    page_id: str | None = None,
    full_page: bool = True,
) -> Dict[str, Any]:
    """Take a screenshot (sync wrapper)."""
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
        return run_async(scope, _take_screenshot(scope, page_id, full_page))
    except Exception as e:
        return {
            "success": False,
            "error": f"Failed to take screenshot: {str(e)}",
        }


def run(**kwargs: Any) -> Dict[str, Any]:
    """Entry point for the script node."""
    try:
        scope = require_protocol_scope(kwargs)
    except BrowserScopeError as exc:
        return scope_error(exc)
    page_id = kwargs.get("page_id") or kwargs.get("browser_navigate.page_id")
    full_page = bool(kwargs.get("full_page", True))
    return take_screenshot(scope, page_id, full_page)


# Protocol Interface Card definition
_card = {
    "kind": "script",
    "ref_id": "core/beichen_hub/sequence_protocol/browser_automation/browser_screenshot.py",
    "display_name": "Browser Screenshot",
    "description": "Take a screenshot of the current browser page.",
    "source": "browser_automation",
}
