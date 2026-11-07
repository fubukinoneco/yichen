from __future__ import annotations

import ast
import asyncio
import json
import subprocess
import sys
import threading
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from importlib.resources import files
from pathlib import Path
from types import SimpleNamespace

import pytest

import core.browser_security.financial_policy as financial_policy

from core.beichen_hub.sequence_protocol.browser_automation import http_text_fetch
from core.beichen_hub.sequence_protocol.browser_automation.shared import (
    clear_browser_state,
    get_page,
    install_financial_guard,
    register_page,
)
from core.browser_security.financial_policy import (
    FinancialPolicyDenied,
    require_nonfinancial_url,
)
from core.yichen_llm_workbench.search import (
    WebSearchError,
    _require_nonfinancial_search_request,
)
from core.yichen_llm_workbench.web_policy import WebPolicyError, resolve_public_target


ROOT = Path(__file__).resolve().parents[2]
CASES = json.loads(
    files("core.browser_security")
    .joinpath("financial_policy_cases.json")
    .read_text("utf-8")
)


@pytest.mark.parametrize("case", CASES, ids=lambda case: case["url"])
def test_shared_destination_cases(case: dict) -> None:
    if case["allowed"]:
        require_nonfinancial_url(case["url"])
    else:
        with pytest.raises(FinancialPolicyDenied):
            require_nonfinancial_url(case["url"])


def test_financial_gate_rejects_before_workbench_dns() -> None:
    def resolver(*_args):
        pytest.fail("financial URL must not reach DNS")

    with pytest.raises(WebPolicyError, match="llm.web_open.financial_policy_denied"):
        resolve_public_target(
            "https://mall.example/#/wallet",
            resolver=resolver,
            allow_unbounded_test_resolver=True,
        )


@pytest.mark.parametrize(
    "invalid",
    [{"schema_version": True}, {"blocked_host_labels": []}, {"extra": "untrusted"}],
)
def test_invalid_rule_resource_fails_closed(tmp_path, monkeypatch, invalid) -> None:
    policy = json.loads(
        files("core.browser_security")
        .joinpath("financial_policy.json")
        .read_text("utf-8")
    )
    policy.update(invalid)
    (tmp_path / "financial_policy.json").write_text(json.dumps(policy), "utf-8")
    financial_policy._policy.cache_clear()
    monkeypatch.setattr(financial_policy, "files", lambda _package: tmp_path)
    try:
        with pytest.raises(FinancialPolicyDenied, match="policy_unavailable"):
            require_nonfinancial_url("https://mall.example/products")
    finally:
        financial_policy._policy.cache_clear()


def test_search_security_hook_does_not_treat_query_words_as_financial_page() -> None:
    import httpx

    _require_nonfinancial_search_request(
        httpx.Request("GET", "https://search.example/?q=payment+123.00")
    )
    with pytest.raises(WebSearchError, match="llm.web_search.financial_policy_denied"):
        _require_nonfinancial_search_request(
            httpx.Request("GET", "https://search.example/checkout")
        )


@pytest.fixture
def local_http():
    requests: list[str] = []

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            requests.append(self.path)
            if self.path in {"/redirect-to-pay", "/redirect-to-product"}:
                self.send_response(302)
                self.send_header(
                    "Location", "/checkout" if self.path.endswith("pay") else "/catalog"
                )
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.end_headers()
            self.wfile.write(
                b"<html><body><p>Ordinary product catalog.</p></body></html>"
            )

        def log_message(self, *_args):
            pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}", requests
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)


def test_local_http_financial_initial_and_redirect_are_not_loaded(local_http) -> None:
    base, requests = local_http
    assert http_text_fetch.run(url=base + "/checkout")["route"] == "blocked"
    assert requests == []
    blocked = http_text_fetch.run(url=base + "/redirect-to-pay")
    assert blocked["success"] is False
    assert blocked["route"] == "blocked"
    assert requests == ["/redirect-to-pay"]
    assert "/checkout" not in requests


def test_local_http_ordinary_merchant_and_redirect_remain_readable(local_http) -> None:
    base, requests = local_http
    result = http_text_fetch.run(url=base + "/redirect-to-product", min_text_length=5)
    assert result["success"] is True
    assert "Ordinary product catalog." in result["text"]
    assert requests == ["/redirect-to-product", "/catalog"]


def test_sequence_existing_page_financial_read_is_blocked() -> None:
    scope = "financial-test-scope"
    register_page(
        scope,
        "page-one",
        instance_id="browser-one",
        page=SimpleNamespace(url="https://mall.example/#/wallet"),
    )
    try:
        with pytest.raises(FinancialPolicyDenied):
            get_page(scope, "page-one")
        assert get_page("other-scope", "page-one") is None
    finally:
        clear_browser_state(scope)


def test_optional_browser_context_guard_handles_frames_and_popups_without_network() -> (
    None
):
    class Context:
        async def route(self, pattern, callback):
            self.pattern = pattern
            self.callback = callback

        async def add_init_script(self, *, script):
            self.script = script

    class Route:
        def __init__(self, url):
            self.request = SimpleNamespace(url=url)
            self.result = None

        async def abort(self, code):
            self.result = code

        async def continue_(self):
            self.result = "continued"

    async def scenario():
        context = Context()
        await install_financial_guard(SimpleNamespace(context=context))
        assert context.pattern == "**/*"
        assert "__YICHEN_FINANCIAL_POLICY__" not in context.script
        assert "__yichen_nonfinancial_document_v1" in context.script
        for url, expected in [
            ("https://mall.example/products", "continued"),
            ("https://mall.example/checkout", "blockedbyclient"),
            ("https://open.alipay.com/", "blockedbyclient"),
        ]:
            route = Route(url)
            await context.callback(route)
            assert route.result == expected

    asyncio.run(scenario())


@pytest.mark.parametrize(
    "spec_name", ["beichen-sidecar.spec", "llm-workbench-sidecar.spec"]
)
def test_both_sidecar_specs_include_shared_policy_resources(spec_name: str) -> None:
    tree = ast.parse((ROOT / "tools/sidecar" / spec_name).read_text("utf-8"))
    assert any(
        isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id == "collect_data_files"
        and node.args
        and isinstance(node.args[0], ast.Constant)
        and node.args[0].value == "core.browser_security"
        for node in ast.walk(tree)
    )
    assert files("core.browser_security").joinpath("financial_policy.json").is_file()
    assert files("core.browser_security").joinpath("financial_guard.js").is_file()


@pytest.mark.parametrize("include_policy", [True, False])
def test_archive_resource_loading_is_cwd_independent_and_missing_policy_fails_closed(
    tmp_path, include_policy
) -> None:
    archive = tmp_path / "policy.zip"
    with zipfile.ZipFile(archive, "w") as bundle:
        for name in ["__init__.py", "financial_policy.py"]:
            bundle.write(
                ROOT / "core/browser_security" / name,
                "packaged_browser_security/" + name,
            )
        if include_policy:
            bundle.write(
                ROOT / "core/browser_security/financial_policy.json",
                "packaged_browser_security/financial_policy.json",
            )
    script = "from packaged_browser_security.financial_policy import require_nonfinancial_url; require_nonfinancial_url('https://mall.example/products')"
    result = subprocess.run(
        [
            sys.executable,
            "-c",
            f"import sys; sys.path.insert(0, {str(archive)!r}); {script}",
        ],
        cwd=tmp_path,
        capture_output=True,
        text=True,
        check=False,
    )
    assert (result.returncode == 0) is include_policy
    if not include_policy:
        assert "browser_financial_policy.policy_unavailable" in result.stderr
