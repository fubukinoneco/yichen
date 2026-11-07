"""Browser Launch script for Sequence Protocol."""

import uuid
from typing import Any, Dict

try:
    from playwright.async_api import async_playwright
    PLAYWRIGHT_AVAILABLE = True
except ImportError:
    PLAYWRIGHT_AVAILABLE = False

# Import shared global state
from core.beichen_hub.sequence_protocol.browser_automation.event_loop import run_async
from core.beichen_hub.sequence_protocol.browser_automation.shared import (
    BrowserScopeError,
    register_browser,
    require_protocol_scope,
    scope_error,
    validate_protocol_scope,
)


async def _launch_browser(
    scope: str,
    browser_type: str = "chromium",
    headless: bool = True,
) -> Dict[str, Any]:
    """Launch a browser instance."""
    playwright = await async_playwright().start()
    browser_launcher = getattr(playwright, browser_type)
    browser = await browser_launcher.launch(headless=headless)
    instance_id = f"{browser_type}_{uuid.uuid4().hex[:8]}"

    register_browser(
        scope,
        instance_id,
        {
            "playwright": playwright,
            "browser": browser,
            "browser_type": browser_type,
        },
    )

    return {
        "success": True,
        "instance_id": instance_id,
        "browser_type": browser_type,
        "headless": headless,
    }


def launch_browser(
    scope: str,
    browser_type: str = "chromium",
    headless: bool = True,
) -> Dict[str, Any]:
    """Launch a browser instance (sync wrapper)."""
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
        return run_async(scope, _launch_browser(scope, browser_type, headless))
    except Exception as e:
        return {
            "success": False,
            "error": f"Failed to launch browser: {str(e)}",
        }


def run(**kwargs: Any) -> Dict[str, Any]:
    """Entry point for the script node."""
    try:
        scope = require_protocol_scope(kwargs)
    except BrowserScopeError as exc:
        return scope_error(exc)
    browser_type = kwargs.get("browser_type", "chromium")
    headless = bool(kwargs.get("headless", True))
    return launch_browser(scope, browser_type, headless)


# Protocol Interface Card definition
_card = {
    "kind": "script",
    "ref_id": "core/beichen_hub/sequence_protocol/browser_automation/browser_launch.py",
    "display_name": "Browser Launch",
    "description": "Launch a browser instance (Chromium, Firefox, or WebKit) in headless or headed mode.",
    "source": "browser_automation",
}
