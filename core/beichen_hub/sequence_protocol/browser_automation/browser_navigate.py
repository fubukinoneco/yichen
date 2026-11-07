"""Browser Navigate script for Sequence Protocol."""

import uuid
from typing import Any, Dict

# Import shared global state
from core.beichen_hub.sequence_protocol.browser_automation.event_loop import run_async
from core.beichen_hub.sequence_protocol.browser_automation.shared import (
    BrowserScopeError,
    PLAYWRIGHT_AVAILABLE,
    get_browser,
    install_financial_guard,
    register_page,
    require_protocol_scope,
    scope_error,
    validate_protocol_scope,
)


async def _navigate(
    scope: str,
    url: str = "http://example.com",
    instance_id: str | None = None,
) -> Dict[str, Any]:
    """Navigate using a browser owned by the same protocol invocation."""
    if not isinstance(instance_id, str) or not instance_id:
        return {
            "success": False,
            "error": "instance_id is required. Please launch a browser first.",
            "action": "close",
        }
    browser_data = get_browser(scope, instance_id)
    if browser_data is None:
        return {
            "success": False,
            "error": f"Browser instance {instance_id} not found. Please launch a browser first.",
            "action": "close",
        }
    browser = browser_data["browser"]

    from core.browser_security.financial_policy import require_nonfinancial_url

    require_nonfinancial_url(url)

    # Create page
    page = await browser.new_page(service_workers="block")
    try:
        await install_financial_guard(page)
    except Exception:
        await page.close()
        raise
    page_id = f"{instance_id}_page_{uuid.uuid4().hex[:8]}"

    register_page(
        scope,
        page_id,
        instance_id=instance_id,
        page=page,
    )

    # Navigate
    response = await page.goto(url, wait_until="networkidle", timeout=30000)
    require_nonfinancial_url(page.url)
    title = await page.title()

    return {
        "success": True,
        "page_id": page_id,
        "url": url,
        "title": title,
        "status": response.status if response else None,
        "action": "get_text",
    }


def navigate(
    scope: str,
    url: str = "http://example.com",
    instance_id: str | None = None,
) -> Dict[str, Any]:
    """Navigate to a URL (sync wrapper)."""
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
        return run_async(scope, _navigate(scope, url, instance_id))
    except Exception as e:
        return {
            "success": False,
            "error": f"Failed to navigate: {str(e)}",
            "action": "get_text",
        }


def run(**kwargs: Any) -> Dict[str, Any]:
    """Entry point for the script node."""
    try:
        scope = require_protocol_scope(kwargs)
    except BrowserScopeError as exc:
        return scope_error(exc)
    url = kwargs.get("url", "http://example.com")
    instance_id = kwargs.get("instance_id") or kwargs.get("browser_launch.instance_id")
    return navigate(scope, url, instance_id)


# Protocol Interface Card definition
_card = {
    "kind": "script",
    "ref_id": "core/beichen_hub/sequence_protocol/browser_automation/browser_navigate.py",
    "display_name": "Browser Navigate",
    "description": "Navigate a browser to a specific URL and capture the page title.",
    "source": "browser_automation",
}
