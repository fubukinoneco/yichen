"""Invocation-scoped state for Sequence browser automation scripts."""

from __future__ import annotations

import threading
from importlib.util import find_spec
from importlib.resources import files
import json
from typing import Any

from core.browser_security.financial_policy import (
    FinancialPolicyDenied,
    require_nonfinancial_url,
)


PLAYWRIGHT_AVAILABLE = find_spec("playwright") is not None
RUNTIME_SCOPE_ARGUMENT = "_runtime_protocol_invocation_id"


class BrowserScopeError(ValueError):
    """The script call did not carry a trusted protocol invocation scope."""


_state_lock = threading.RLock()
_browser_instances: dict[str, dict[str, Any]] = {}
_page_instances: dict[str, dict[str, dict[str, Any]]] = {}


def require_protocol_scope(arguments: dict[str, Any]) -> str:
    return validate_protocol_scope(arguments.get(RUNTIME_SCOPE_ARGUMENT))


def validate_protocol_scope(value: Any) -> str:
    if (
        not isinstance(value, str)
        or not value
        or value != value.strip()
        or len(value) > 512
    ):
        raise BrowserScopeError(
            "Trusted protocol invocation scope is required for browser automation."
        )
    return value


def scope_error(error: Exception) -> dict[str, Any]:
    return {"success": False, "error": str(error)}


def register_browser(scope: str, instance_id: str, data: Any) -> None:
    with _state_lock:
        _browser_instances.setdefault(scope, {})[instance_id] = data


def get_browser(scope: str, instance_id: str) -> Any | None:
    with _state_lock:
        return _browser_instances.get(scope, {}).get(instance_id)


def register_page(
    scope: str,
    page_id: str,
    *,
    instance_id: str,
    page: Any,
) -> None:
    with _state_lock:
        _page_instances.setdefault(scope, {})[page_id] = {
            "instance_id": instance_id,
            "page": page,
        }


def get_page(scope: str, page_id: str) -> Any | None:
    with _state_lock:
        record = _page_instances.get(scope, {}).get(page_id)
        page = record["page"] if record is not None else None
    if page is not None:
        require_nonfinancial_url(page.url)
    return page


async def install_financial_guard(page: Any) -> None:
    """Close the optional Playwright request/read route using the same policy."""

    async def guard_request(route: Any) -> None:
        try:
            require_nonfinancial_url(route.request.url)
        except FinancialPolicyDenied:
            await route.abort("blockedbyclient")
        else:
            await route.continue_()

    await page.context.route("**/*", guard_request)
    resources = files("core.browser_security")
    policy_json = resources.joinpath("financial_policy.json").read_text("utf-8")
    # Loading the validator first also fails closed on invalid/missing resources.
    require_nonfinancial_url("https://example.com/")
    script = resources.joinpath("financial_guard.js").read_text("utf-8")
    script = script.replace(
        "__YICHEN_FINANCIAL_POLICY__", json.dumps(json.loads(policy_json))
    )
    await page.context.add_init_script(script=script)


def pop_browser_resources(
    scope: str,
    instance_id: str,
) -> tuple[Any | None, dict[str, Any]]:
    """Atomically detach one browser and only its invocation-owned pages."""

    with _state_lock:
        browsers = _browser_instances.get(scope)
        browser_data = browsers.pop(instance_id, None) if browsers else None
        if browsers == {}:
            _browser_instances.pop(scope, None)

        pages = _page_instances.get(scope)
        detached: dict[str, Any] = {}
        if pages:
            for page_id, record in list(pages.items()):
                if record["instance_id"] == instance_id:
                    detached[page_id] = record["page"]
                    pages.pop(page_id, None)
            if not pages:
                _page_instances.pop(scope, None)
        return browser_data, detached


def has_browser_instances(scope: str) -> bool:
    with _state_lock:
        return bool(_browser_instances.get(scope))


def get_browser_instances(scope: str) -> dict[str, Any]:
    """Return a diagnostic snapshot for one invocation scope."""

    with _state_lock:
        return dict(_browser_instances.get(scope, {}))


def set_browser_instances(scope: str, instances: dict[str, Any]) -> None:
    """Register browser entries inside one explicit invocation scope."""

    for instance_id, data in instances.items():
        register_browser(scope, instance_id, data)


def get_page_instances(scope: str) -> dict[str, Any]:
    """Return a diagnostic page snapshot for one invocation scope."""

    with _state_lock:
        return {
            page_id: record["page"]
            for page_id, record in _page_instances.get(scope, {}).items()
        }


def set_page_instances(
    scope: str,
    instances: dict[str, Any],
    *,
    instance_id: str,
) -> None:
    """Register page entries under their owning scoped browser."""

    for page_id, page in instances.items():
        register_page(
            scope,
            page_id,
            instance_id=instance_id,
            page=page,
        )


def clear_browser_state(scope: str) -> None:
    """Forget one invocation scope without touching any other invocation."""

    with _state_lock:
        _browser_instances.pop(scope, None)
        _page_instances.pop(scope, None)
