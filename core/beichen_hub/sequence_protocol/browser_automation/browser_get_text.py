"""Browser Get Text script for Sequence Protocol."""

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

# Text truncation settings
MAX_TEXT_LENGTH = 10000  # ~10k characters


async def _get_text(
    scope: str,
    page_id: str | None = None,
    selector: str | None = None,
    max_length: int = MAX_TEXT_LENGTH,
) -> Dict[str, Any]:
    """Get text from a page owned by the same protocol invocation."""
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
    if selector:
        try:
            element = await page.query_selector(selector)
            if element:
                text_content = await element.text_content() or ""
            else:
                text_content = ""
        except Exception:
            text_content = ""
    else:
        # Get body text if no selector provided
        text_content = await page.text_content("body") or ""

    # Truncate and notify about truncation
    truncated = False
    original_length = len(text_content)
    remaining = 0

    if original_length > max_length:
        text_content = text_content[:max_length]
        truncated = True
        remaining = original_length - max_length

    return {
        "success": True,
        "page_id": page_id,
        "selector": selector,
        "text": text_content,
        "truncated": truncated,
        "original_length": original_length,
        "remaining": remaining,
        "max_length": max_length,
        "url": page.url,
        "title": await page.title(),
        "notice": (
            f"注意：文本已被截断，还有 {remaining} 个字符未显示。如需获取剩余内容，请再次发起请求。"
            if truncated else ""
        ),
    }


def get_text(
    scope: str,
    page_id: str | None = None,
    selector: str | None = None,
    max_length: int = MAX_TEXT_LENGTH,
) -> Dict[str, Any]:
    """Get text from page (sync wrapper)."""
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
        return run_async(scope, _get_text(scope, page_id, selector, max_length))
    except Exception as e:
        return {
            "success": False,
            "error": f"Failed to get text: {str(e)}",
        }


def run(**kwargs: Any) -> Dict[str, Any]:
    """Entry point for the script node.

    Args:
        **kwargs: Arguments passed to the script, may include:
            page_id: Page instance ID to use (optional)
            selector: CSS selector for specific element (optional)
            max_length: Max text length (optional, default 10000)

    Returns:
        Dictionary with script result.
    """
    try:
        scope = require_protocol_scope(kwargs)
    except BrowserScopeError as exc:
        return scope_error(exc)
    page_id = kwargs.get("page_id") or kwargs.get("browser_navigate.page_id")
    selector = kwargs.get("selector")
    max_length = int(kwargs.get("max_length", MAX_TEXT_LENGTH))

    return get_text(scope, page_id, selector, max_length)


# Protocol Interface Card definition
_card = {
    "kind": "script",
    "ref_id": "core/beichen_hub/sequence_protocol/browser_automation/browser_get_text.py",
    "display_name": "Browser Get Text",
    "description": "Get text content from page. This is the primary method for viewing web pages.",
    "source": "browser_automation",
}
