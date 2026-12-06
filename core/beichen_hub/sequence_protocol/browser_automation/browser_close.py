"""Browser Close script for Sequence Protocol."""

from typing import Any, Dict

# Import shared global state
from core.beichen_hub.sequence_protocol.browser_automation.event_loop import (
    run_async,
    stop_scope,
)
from core.beichen_hub.sequence_protocol.browser_automation.shared import (
    BrowserScopeError,
    PLAYWRIGHT_AVAILABLE,
    has_browser_instances,
    pop_browser_resources,
    require_protocol_scope,
    scope_error,
    validate_protocol_scope,
)


async def _close_browser(
    scope: str,
    instance_id: str | None = None,
) -> Dict[str, Any]:
    """Close one browser owned by this protocol invocation."""
    if not isinstance(instance_id, str) or not instance_id:
        return {
            "success": False,
            "error": "instance_id is required. Please launch a browser first.",
            "closed_instances": [],
        }
    browser_data, pages = pop_browser_resources(scope, instance_id)
    if browser_data is None:
        return {
            "success": False,
            "error": f"Browser instance {instance_id} not found in this invocation.",
            "closed_instances": [],
        }
    for page in pages.values():
        try:
            await page.close()
        except Exception:
            pass
    await browser_data["browser"].close()
    await browser_data["playwright"].stop()

    return {
        "success": True,
        "closed_instances": [instance_id],
    }


def close_browser(
    scope: str,
    instance_id: str | None = None,
) -> Dict[str, Any]:
    """Close a browser instance (sync wrapper)."""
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
        return run_async(scope, _close_browser(scope, instance_id))
    except Exception as e:
        return {
            "success": False,
            "error": f"Failed to close browser: {str(e)}",
        }
    finally:
        if not has_browser_instances(scope):
            stop_scope(scope)


def run(**kwargs: Any) -> Dict[str, Any]:
    """Entry point for the script node."""
    try:
        scope = require_protocol_scope(kwargs)
    except BrowserScopeError as exc:
        return scope_error(exc)
    instance_id = kwargs.get("instance_id") or kwargs.get("browser_launch.instance_id")
    return close_browser(scope, instance_id)


# Protocol Interface Card definition
_card = {
    "kind": "script",
    "ref_id": "core/beichen_hub/sequence_protocol/browser_automation/browser_close.py",
    "display_name": "Browser Close",
    "description": "Clean up and close the browser instance.",
    "source": "browser_automation",
}
