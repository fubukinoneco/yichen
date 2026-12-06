from __future__ import annotations

import gzip
import time
import zlib
from collections.abc import Iterable
from pathlib import Path

import pytest

import core.yichen_llm_workbench.web_open as web_open_module
from core.yichen_llm_workbench.web_open import (
    ManagedProcessWebSupervisor,
    ManagedRobotsPolicy,
    ManagedRobotsPolicyResult,
    StdlibPinnedWebTransport,
    WebFetchBudget,
    WebHttpResponse,
    WebOpenRequest,
    WebOpenService,
)
from core.yichen_llm_workbench.web_policy import (
    DirectReadLimitation,
    PublicWebTarget,
    WebFailureStage,
    WebOpenDisposition,
    WebOpenLimits,
    WebPolicyError,
    derive_same_origin_robots_target,
    resolve_public_target,
)
from core.yichen_llm_workbench.web_readers import ManagedBuiltinWebReader, WebReaderRegistry


class FakeTransport:
    def __init__(self, responses: Iterable[WebHttpResponse]) -> None:
        self.responses = list(responses)
        self.targets: list[PublicWebTarget] = []

    def fetch(
        self,
        target: PublicWebTarget,
        *,
        limits: WebOpenLimits,
        deadline: float,
        budget: WebFetchBudget,
    ) -> WebHttpResponse:
        del limits, deadline, budget
        self.targets.append(target)
        return self.responses.pop(0)


class DenyRobotsPolicy:
    def allowed_target(
        self,
        page_target: PublicWebTarget,
        _robots_target: PublicWebTarget,
        *,
        deadline: float,
    ) -> ManagedRobotsPolicyResult:
        del deadline
        assert page_target.normalized_url == ("https://example.test/robots-blocked")
        return ManagedRobotsPolicyResult(
            allowed=False,
            transfer_payload_bytes=0,
            decompressed_bytes=0,
        )


class AllowRobotsPolicy:
    def allowed_target(
        self,
        _page_target: PublicWebTarget,
        _robots_target: PublicWebTarget,
        *,
        deadline: float,
    ) -> ManagedRobotsPolicyResult:
        del deadline
        return ManagedRobotsPolicyResult(
            allowed=True,
            transfer_payload_bytes=0,
            decompressed_bytes=0,
        )


class ManagedResolver:
    resolver_ref = "test.web.managed-resolver"

    def resolve(self, _hostname: str, _port: int, *, deadline: float):
        del deadline
        return ("93.184.216.34",)


class ManagedAllowRobots:
    policy_ref = "test.web.managed-robots"

    def allowed_target(
        self,
        _page_target: PublicWebTarget,
        _robots_target: PublicWebTarget,
        *,
        deadline: float,
    ) -> ManagedRobotsPolicyResult:
        del deadline
        return ManagedRobotsPolicyResult(
            allowed=True,
            transfer_payload_bytes=0,
            decompressed_bytes=0,
        )


class ManagedPageTransport:
    transport_ref = "test.web.managed-transport"

    def fetch(self, target, *, limits, deadline, budget):
        del target, limits, deadline, budget
        body = b"<html><body>managed page body</body></html>"
        return WebHttpResponse(
            status_code=200,
            headers={"content-type": "text/html; charset=utf-8"},
            compressed_body=body,
            decoded_body=body,
            transfer_payload_bytes=len(body),
            decompressed_bytes=len(body),
        )


class ManagedReaders:
    parser_execution_ref = "test.web.managed-readers"

    def parse(self, content, **kwargs):
        return WebReaderRegistry(allow_inline_test_execution=True).parse(
            content, **kwargs
        )


@pytest.mark.parametrize(
    (
        "normalized_url",
        "scheme",
        "hostname",
        "port",
        "request_target",
        "approved_ip",
        "expected_robots_url",
    ),
    (
        (
            "https://example.test/page?view=public",
            "https",
            "example.test",
            443,
            "/page?view=public",
            "93.184.216.34",
            "https://example.test/robots.txt",
        ),
        (
            "http://example.test:8080/page",
            "http",
            "example.test",
            8080,
            "/page",
            "93.184.216.34",
            "http://example.test:8080/robots.txt",
        ),
        (
            "https://ipv6.example.test/page",
            "https",
            "ipv6.example.test",
            443,
            "/page",
            "2606:4700:4700::1111",
            "https://ipv6.example.test/robots.txt",
        ),
    ),
)
def test_robots_target_reuses_exact_validated_origin_and_ip_pin(
    normalized_url: str,
    scheme: str,
    hostname: str,
    port: int,
    request_target: str,
    approved_ip: str,
    expected_robots_url: str,
) -> None:
    page_target = PublicWebTarget(
        normalized_url=normalized_url,
        scheme=scheme,
        hostname=hostname,
        port=port,
        request_target=request_target,
        approved_ip=approved_ip,
        source_identity_ref="web-source:test",
    )

    robots_target = derive_same_origin_robots_target(page_target)

    assert robots_target.normalized_url == expected_robots_url
    assert robots_target.request_target == "/robots.txt"
    assert robots_target.scheme == page_target.scheme
    assert robots_target.hostname == page_target.hostname
    assert robots_target.port == page_target.port
    assert robots_target.approved_ip == page_target.approved_ip
    assert robots_target.source_identity_ref.startswith("web-source:")


def test_robots_target_rejects_forged_page_target_shape() -> None:
    forged = PublicWebTarget(
        normalized_url="https://example.test/page",
        scheme="https",
        hostname="example.test",
        port=443,
        request_target="/different",
        approved_ip="93.184.216.34",
        source_identity_ref="web-source:test",
    )

    with pytest.raises(WebPolicyError, match="target_authority_invalid"):
        derive_same_origin_robots_target(forged)


def test_managed_robots_policy_reads_pinned_origin_and_applies_rules(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    body = b"User-agent: *\nDisallow: /private\nAllow: /\n"
    page_target = PublicWebTarget(
        normalized_url="https://example.test/public",
        scheme="https",
        hostname="example.test",
        port=443,
        request_target="/public",
        approved_ip="93.184.216.34",
        source_identity_ref="web-source:test",
    )
    robots_target = derive_same_origin_robots_target(page_target)
    fetched: list[PublicWebTarget] = []

    class RobotsTransport:
        def fetch(self, observed, *, limits, deadline, budget):
            del limits, deadline, budget
            fetched.append(observed)
            return WebHttpResponse(
                status_code=200,
                headers={"content-type": "text/plain; charset=utf-8"},
                compressed_body=body,
                decoded_body=body,
                transfer_payload_bytes=len(body),
                decompressed_bytes=len(body),
            )

    monkeypatch.setattr(
        web_open_module,
        "resolve_public_target",
        lambda *_args, **_kwargs: (_ for _ in ()).throw(
            AssertionError("robots policy must not resolve DNS")
        ),
    )
    monkeypatch.setattr(
        web_open_module,
        "StdlibPinnedWebTransport",
        RobotsTransport,
    )
    policy = ManagedRobotsPolicy()
    deadline = time.monotonic() + 1

    assert policy.allowed_target(
        page_target,
        robots_target,
        deadline=deadline,
    ).allowed
    private_target = PublicWebTarget(
        normalized_url="https://example.test/private/data",
        scheme="https",
        hostname="example.test",
        port=443,
        request_target="/private/data",
        approved_ip="93.184.216.34",
        source_identity_ref="web-source:test-private",
    )
    assert not policy.allowed_target(
        private_target,
        derive_same_origin_robots_target(private_target),
        deadline=deadline,
    ).allowed
    assert fetched == [robots_target, robots_target]


@pytest.mark.parametrize(
    ("status_code", "expected"),
    ((404, True), (410, True), (403, False), (503, False)),
)
def test_managed_robots_policy_has_explicit_missing_and_failure_semantics(
    monkeypatch: pytest.MonkeyPatch,
    status_code: int,
    expected: bool,
) -> None:
    page_target = PublicWebTarget(
        normalized_url="https://example.test/page",
        scheme="https",
        hostname="example.test",
        port=443,
        request_target="/page",
        approved_ip="93.184.216.34",
        source_identity_ref="web-source:test",
    )
    robots_target = derive_same_origin_robots_target(page_target)

    class RobotsTransport:
        def fetch(self, observed, *, limits, deadline, budget):
            del limits, deadline, budget
            assert observed == robots_target
            return WebHttpResponse(
                status_code=status_code,
                headers={},
                compressed_body=b"",
                decoded_body=b"",
                transfer_payload_bytes=0,
                decompressed_bytes=0,
            )

    monkeypatch.setattr(
        web_open_module,
        "StdlibPinnedWebTransport",
        RobotsTransport,
    )

    assert (
        ManagedRobotsPolicy()
        .allowed_target(
            page_target,
            robots_target,
            deadline=time.monotonic() + 1,
        )
        .allowed
        is expected
    )


class _BlockingMixin:
    def __init__(self, marker: str) -> None:
        self.marker = marker

    def _block(self) -> None:
        time.sleep(5)
        Path(self.marker).write_text("continued", encoding="utf-8")


class BlockingResolver(_BlockingMixin):
    resolver_ref = "test.web.blocking-resolver"

    def resolve(self, _hostname: str, _port: int, *, deadline: float):
        del deadline
        self._block()
        return ("93.184.216.34",)


class BlockingRobots(_BlockingMixin):
    policy_ref = "test.web.blocking-robots"

    def allowed_target(
        self,
        _page_target: PublicWebTarget,
        _robots_target: PublicWebTarget,
        *,
        deadline: float,
    ) -> ManagedRobotsPolicyResult:
        del deadline
        self._block()
        return ManagedRobotsPolicyResult(
            allowed=True,
            transfer_payload_bytes=0,
            decompressed_bytes=0,
        )


class BlockingTransport(_BlockingMixin):
    transport_ref = "test.web.blocking-transport"

    def fetch(self, target, *, limits, deadline, budget):
        del target, limits, deadline, budget
        self._block()
        raise AssertionError("terminated transport continued")


class BlockingReaders(_BlockingMixin):
    parser_execution_ref = "test.web.blocking-readers"

    def parse(self, content, **kwargs):
        del content, kwargs
        self._block()
        raise AssertionError("terminated parser continued")


class RedirectThenBlockingTransport(_BlockingMixin):
    transport_ref = "test.web.redirect-blocking-transport"

    def fetch(self, target, *, limits, deadline, budget):
        del limits, deadline, budget
        if target.request_target == "/start":
            body = b"redirect"
            return WebHttpResponse(
                status_code=302,
                headers={"location": "/next"},
                compressed_body=body,
                decoded_body=body,
                transfer_payload_bytes=len(body),
                decompressed_bytes=len(body),
            )
        self._block()
        raise AssertionError("terminated redirect worker continued")


class FakeSocket:
    def __init__(self) -> None:
        self.timeouts: list[float] = []

    def settimeout(self, value: float) -> None:
        self.timeouts.append(value)


class FakeStdlibResponse:
    def __init__(
        self,
        body: bytes,
        *,
        headers: list[tuple[str, str]],
        status: int = 200,
        on_read=None,
    ) -> None:
        self.status = status
        self._headers = headers
        self._body = body
        self._on_read = on_read

    def getheaders(self) -> list[tuple[str, str]]:
        return self._headers

    def read(self, _maximum: int) -> bytes:
        if self._on_read is not None:
            self._on_read()
        body, self._body = self._body, b""
        return body


class FakePinnedConnection:
    response: FakeStdlibResponse
    targets: list[PublicWebTarget] = []

    def __init__(self, target: PublicWebTarget, timeout: float) -> None:
        del timeout
        self.targets.append(target)
        self.sock = FakeSocket()

    def putrequest(self, *_args, **_kwargs) -> None:
        return None

    def putheader(self, *_args) -> None:
        return None

    def endheaders(self) -> None:
        return None

    def getresponse(self) -> FakeStdlibResponse:
        return self.response

    def close(self) -> None:
        return None


def response(
    body: bytes,
    *,
    status: int = 200,
    headers: dict[str, str] | None = None,
) -> WebHttpResponse:
    return WebHttpResponse(
        status_code=status,
        headers=headers or {"content-type": "text/html; charset=utf-8"},
        compressed_body=body,
        decoded_body=body,
        transfer_payload_bytes=len(body),
        decompressed_bytes=len(body),
    )


def service(**kwargs) -> WebOpenService:
    kwargs.setdefault(
        "readers",
        WebReaderRegistry(allow_inline_test_execution=True),
    )
    kwargs.setdefault("robots_policy", AllowRobotsPolicy())
    kwargs.setdefault("allow_unbounded_test_components", True)
    return WebOpenService(**kwargs)


def test_workbench_financial_redirect_does_not_fetch_or_resolve_denied_target() -> None:
    transport = FakeTransport(
        [response(b"", status=302, headers={"location": "https://open.alipay.com/"})]
    )
    resolutions = []

    def resolver(host, _port):
        resolutions.append(host)
        return ("93.184.216.34",)

    result = service(transport=transport, resolver=resolver).open(
        WebOpenRequest("https://mall.example/catalog")
    )
    assert result.failure_code == "llm.web_open.financial_policy_denied"
    assert result.disposition == WebOpenDisposition.POLICY_REJECTED
    assert resolutions == ["mall.example"]
    assert [target.hostname for target in transport.targets] == ["mall.example"]


@pytest.mark.parametrize(
    "address",
    [
        "127.0.0.1",
        "10.0.0.1",
        "169.254.169.254",
        "100.64.0.1",
        "::1",
        "fe80::1",
        "::ffff:127.0.0.1",
        "2001:db8::1",
    ],
)
def test_public_target_policy_rejects_every_non_public_dns_answer(address: str) -> None:
    with pytest.raises(WebPolicyError):
        resolve_public_target(
            "https://example.test/page",
            resolver=lambda _host, _port: (address,),
            allow_unbounded_test_resolver=True,
        )


def test_public_target_policy_rejects_userinfo_before_dns() -> None:
    with pytest.raises(WebPolicyError, match="userinfo_forbidden"):
        resolve_public_target(
            "https://user:secret@example.test/page",
            resolver=lambda _host, _port: pytest.fail("DNS must not run"),
            allow_unbounded_test_resolver=True,
        )


def test_public_target_policy_does_not_run_unbounded_callable_dns_by_default() -> None:
    with pytest.raises(WebPolicyError, match="dns_resolver_unavailable"):
        resolve_public_target(
            "https://example.test/page",
            resolver=lambda _host, _port: pytest.fail("unbounded DNS must not run"),
        )


@pytest.mark.parametrize(
    "url",
    ("https://example.test:/page", "https://example.test:0/page"),
)
def test_public_target_policy_rejects_empty_and_zero_ports(url: str) -> None:
    with pytest.raises(WebPolicyError, match="url_invalid"):
        resolve_public_target(
            url,
            resolver=lambda _host, _port: pytest.fail("DNS must not run"),
            allow_unbounded_test_resolver=True,
        )


def test_stdlib_transport_pins_the_approved_ip_and_rejects_content_length(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    target = resolve_public_target(
        "http://example.test/page",
        resolver=lambda _host, _port: ("93.184.216.34",),
        allow_unbounded_test_resolver=True,
    )
    FakePinnedConnection.targets = []
    FakePinnedConnection.response = FakeStdlibResponse(
        b"not read",
        headers=[("Content-Length", "9999"), ("Content-Type", "text/plain")],
    )
    monkeypatch.setattr(web_open_module, "_PinnedHTTPConnection", FakePinnedConnection)

    with pytest.raises(WebPolicyError, match="content_length_exceeded"):
        StdlibPinnedWebTransport().fetch(
            target,
            limits=WebOpenLimits(
                max_content_length_bytes=1024,
                max_transfer_payload_bytes=2048,
            ),
            deadline=web_open_module.time.monotonic() + 2,
            budget=WebFetchBudget(
                transfer_payload_bytes=2048,
                decompressed_bytes=4096,
            ),
        )

    assert FakePinnedConnection.targets[0].approved_ip == "93.184.216.34"


def test_stdlib_transport_bounds_decompression_before_parser(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    target = resolve_public_target(
        "http://example.test/compressed",
        resolver=lambda _host, _port: ("93.184.216.34",),
        allow_unbounded_test_resolver=True,
    )
    compressed = gzip.compress(b"x" * 20_000)
    FakePinnedConnection.targets = []
    FakePinnedConnection.response = FakeStdlibResponse(
        compressed,
        headers=[
            ("Content-Length", str(len(compressed))),
            ("Content-Encoding", "gzip"),
            ("Content-Type", "text/plain"),
        ],
    )
    monkeypatch.setattr(web_open_module, "_PinnedHTTPConnection", FakePinnedConnection)

    with pytest.raises(WebPolicyError, match="decompressed_limit_exceeded"):
        StdlibPinnedWebTransport().fetch(
            target,
            limits=WebOpenLimits(
                max_content_length_bytes=2048,
                max_transfer_payload_bytes=2048,
                max_decompressed_bytes=1024,
                max_parser_bytes=512,
            ),
            deadline=web_open_module.time.monotonic() + 2,
            budget=WebFetchBudget(
                transfer_payload_bytes=2048,
                decompressed_bytes=1024,
            ),
        )


def test_stdlib_transport_rejects_truncated_content_length(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    target = resolve_public_target(
        "http://example.test/truncated",
        resolver=lambda _host, _port: ("93.184.216.34",),
        allow_unbounded_test_resolver=True,
    )
    FakePinnedConnection.response = FakeStdlibResponse(
        b"short",
        headers=[("Content-Length", "12"), ("Content-Type", "text/plain")],
    )
    monkeypatch.setattr(web_open_module, "_PinnedHTTPConnection", FakePinnedConnection)

    with pytest.raises(WebPolicyError, match="content_length_mismatch"):
        StdlibPinnedWebTransport().fetch(
            target,
            limits=WebOpenLimits(),
            deadline=web_open_module.time.monotonic() + 2,
            budget=WebFetchBudget(
                transfer_payload_bytes=4096,
                decompressed_bytes=4096,
            ),
        )


@pytest.mark.parametrize(
    ("encoding", "body"),
    [
        ("gzip", gzip.compress(b"complete text")[:-4]),
        ("deflate", zlib.compress(b"complete text")[:-2]),
        ("gzip", gzip.compress(b"complete text") + b"trailing"),
    ],
)
def test_stdlib_transport_rejects_incomplete_or_trailing_compression_streams(
    monkeypatch: pytest.MonkeyPatch,
    encoding: str,
    body: bytes,
) -> None:
    target = resolve_public_target(
        "http://example.test/compressed-integrity",
        resolver=lambda _host, _port: ("93.184.216.34",),
        allow_unbounded_test_resolver=True,
    )
    FakePinnedConnection.response = FakeStdlibResponse(
        body,
        headers=[
            ("Content-Length", str(len(body))),
            ("Content-Encoding", encoding),
            ("Content-Type", "text/plain"),
        ],
    )
    monkeypatch.setattr(web_open_module, "_PinnedHTTPConnection", FakePinnedConnection)

    with pytest.raises(
        WebPolicyError, match="decompression_(?:incomplete|trailing_data)"
    ):
        StdlibPinnedWebTransport().fetch(
            target,
            limits=WebOpenLimits(),
            deadline=web_open_module.time.monotonic() + 2,
            budget=WebFetchBudget(
                transfer_payload_bytes=4096,
                decompressed_bytes=4096,
            ),
        )


def test_stdlib_transport_checks_deadline_after_a_read(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    now = [0.0]
    target = resolve_public_target(
        "http://example.test/slow",
        resolver=lambda _host, _port: ("93.184.216.34",),
        allow_unbounded_test_resolver=True,
    )
    FakePinnedConnection.response = FakeStdlibResponse(
        b"body",
        headers=[("Content-Length", "4"), ("Content-Type", "text/plain")],
        on_read=lambda: now.__setitem__(0, 2.0),
    )
    monkeypatch.setattr(web_open_module, "_PinnedHTTPConnection", FakePinnedConnection)
    monkeypatch.setattr(web_open_module.time, "monotonic", lambda: now[0])

    with pytest.raises(WebPolicyError, match="total_timeout"):
        StdlibPinnedWebTransport().fetch(
            target,
            limits=WebOpenLimits(),
            deadline=1.0,
            budget=WebFetchBudget(
                transfer_payload_bytes=4096,
                decompressed_bytes=4096,
            ),
        )


def test_redirects_are_manual_revalidated_and_connections_stay_ip_pinned() -> None:
    transport = FakeTransport(
        [
            response(
                b"",
                status=302,
                headers={"location": "https://second.test/final"},
            ),
            response(b"<html><title>Final</title><body>trusted body</body></html>"),
        ]
    )
    answers = {
        "first.test": ("93.184.216.34",),
        "second.test": ("142.250.72.14",),
    }
    opened = service(
        transport=transport,
        resolver=lambda host, _port: answers[host],
    )

    result = opened.open(WebOpenRequest("https://first.test/start"))

    assert result.disposition is WebOpenDisposition.SUCCEEDED
    assert result.redirect_count == 1
    assert [item.approved_ip for item in transport.targets] == [
        "93.184.216.34",
        "142.250.72.14",
    ]
    assert result.final_url == "https://second.test/final"
    assert result.direct_read_limitation is None


def test_dynamic_shell_reports_a_typed_direct_read_limitation() -> None:
    transport = FakeTransport(
        [
            response(
                b'<html><body><div id="root"></div><script src="app.js"></script></body></html>'
            )
        ]
    )
    opened = service(
        transport=transport,
        resolver=lambda _host, _port: ("93.184.216.34",),
    )

    result = opened.open(WebOpenRequest("https://example.test/app"))

    assert result.disposition is WebOpenDisposition.DYNAMIC_RENDER_REQUIRED
    assert result.direct_read_limitation is DirectReadLimitation.JAVASCRIPT_REQUIRED
    assert result.direct_read_baseline is True


def test_open_selects_visible_main_and_retains_text_structure() -> None:
    body = b"""<!doctype html><html><head><title>Document &amp; record</title></head><body>
      <header><h1>Site banner</h1></header>
      <nav><p>Menu text</p></nav><article><p>Unrelated promotion</p></article>
      <main hidden><p>Hidden landmark text</p></main>
      <div role="main"><article><header><h1>Field <em>notes</em></h1></header>
        <h2>Results</h2><p>First &amp;amp; <strong>second</strong> sentence.</p>
        <p hidden="false">Hidden paragraph</p><div aria-hidden="true"><h2>Hidden heading</h2></div>
        <p style="DISPLAY /* comment */ : none !important">Inline hidden</p>
        <p style="visibility: hidden">Invisible paragraph</p>
        <section role="navigation"><h2>Navigation heading</h2></section>
        <aside>Sidebar</aside><footer>Article footer</footer>
        <details><summary>Summary</summary><p>Closed detail</p></details>
        <ul><li>First item<li>Second item</ul>
        <table><tr><th>Year<th>Count<tr><td><p>2026</p><td>42</table>
        <pre>line 1\n  line 2</pre>
        <p>Read <a href="/page?token=not-public">the record</a> for context.</p>
      </article></div><footer>Site footer</footer></body></html>"""
    opened = service(
        transport=FakeTransport([response(body)]),
        resolver=lambda _host, _port: ("93.184.216.34",),
    )

    result = opened.open(WebOpenRequest("https://example.test/article"))

    assert result.disposition is WebOpenDisposition.SUCCEEDED
    assert result.title == "Document & record"
    assert result.headings == ("Field notes", "Results")
    assert result.normalized_text == (
        "Field notes\nResults\nFirst &amp; second sentence.\nSummary\n"
        "- First item\n- Second item\nYear | Count\n2026 | 42\nline 1\n  line 2\n"
        "Read the record for context."
    )
    assert type(result.body_coverage) is float and result.body_coverage == 1.0
    assert result.raw_body == body


def test_managed_html_reader_returns_selected_body_across_process_boundary() -> None:
    supervisor = ManagedProcessWebSupervisor(teardown_grace_seconds=0.1)
    opened = WebOpenService(
        transport=ManagedPageTransport(),
        resolver=ManagedResolver(),
        readers=ManagedBuiltinWebReader(),
        robots_policy=ManagedAllowRobots(),
        supervisor=supervisor,
    )

    result = opened.open(WebOpenRequest("https://example.test/page"))

    assert result.disposition is WebOpenDisposition.SUCCEEDED
    assert result.normalized_text == "managed page body"
    assert type(result.body_coverage) is float
    assert supervisor.active_worker_count == 0


@pytest.mark.parametrize(
    ("body", "expected"),
    [
        (
            b"<main><div id='root'></div></main><article><p>Article body</p></article><p>Outside</p>",
            "Article body",
        ),
        (
            b"<main><p>First landmark</p></main><div role='main'><p>More informative landmark</p></div>",
            "More informative landmark",
        ),
        (
            b"<nav><p>Menu</p></nav><ul><li><a href='/home'>Home</a></li></ul>"
            b"<div><h1>Brief</h1><p>First paragraph<p>Second paragraph</div><footer>Footer</footer>",
            "Brief\nFirst paragraph\nSecond paragraph",
        ),
        (
            b"<head><title>Title</title><h1>Readable heading</h1><p>Implicit body",
            "Readable heading\nImplicit body",
        ),
        (
            b"<div hidden><p>Hidden</div><p>Visible<iframe><p>Hidden fallback</iframe> body</p>",
            "Visible body",
        ),
        (
            b"<div hidden />Hidden content</div><p><svg /><math />Visible text</p>",
            "Visible text",
        ),
        (
            b"<form><main><p>Public facts in a content wrapper.</p></main>"
            b"<input type='search' name='q'></form>",
            "Public facts in a content wrapper.",
        ),
    ],
)
def test_open_ranks_landmarks_and_falls_back_to_visible_content(
    body: bytes, expected: str
) -> None:
    opened = service(
        transport=FakeTransport([response(body)]),
        resolver=lambda _host, _port: ("93.184.216.34",),
    )

    result = opened.open(WebOpenRequest("https://example.test/article"))

    assert result.disposition is WebOpenDisposition.SUCCEEDED
    assert result.normalized_text == expected


@pytest.mark.parametrize(
    ("body", "disposition", "limitation"),
    [
        (
            b"<article id='app'><h1>Update</h1><p>Open today.</p></article><script src='app.js'></script>",
            WebOpenDisposition.SUCCEEDED,
            None,
        ),
        (
            b"<article><h1>Captcha guide</h1><p>What does 'verify you are human' mean?</p>"
            b"<p>These instructions explain how to solve a captcha.</p></article>",
            WebOpenDisposition.SUCCEEDED,
            None,
        ),
        (
            b"<p>How to sign in with a password and log out again.</p>",
            WebOpenDisposition.SUCCEEDED,
            None,
        ),
        (
            b"<main><p>Read this public article.</p></main><form><input type='password'></form>",
            WebOpenDisposition.SUCCEEDED,
            None,
        ),
        (
            b"<html><head><title>Application</title></head><body><nav><h1>Menu</h1><p>"
            + b"Many navigation options. " * 100
            + b"</p></nav><ul><li><a href='/'>Browse all records</a></li></ul>"
            b"<main id='app'><span>Loading...</span></main><script src='app.js'></script></body></html>",
            WebOpenDisposition.DYNAMIC_RENDER_REQUIRED,
            DirectReadLimitation.JAVASCRIPT_REQUIRED,
        ),
        (
            b"<div class='application-root'></div><script src='app.js'></script>",
            WebOpenDisposition.CONTENT_INCOMPLETE,
            None,
        ),
        (
            b"<div id='app'></div><script type='application/json'>{}</script>",
            WebOpenDisposition.CONTENT_INCOMPLETE,
            None,
        ),
        (
            b"<noscript>Please enable <strong>JavaScript</strong> to run this page.</noscript>"
            b"<script type='module' src='bundle.js'></script>",
            WebOpenDisposition.DYNAMIC_RENDER_REQUIRED,
            DirectReadLimitation.JAVASCRIPT_REQUIRED,
        ),
        (
            b"<title>Verify you are human</title><div hidden>Verify you are human</div>"
            b"<input type='hidden' name='captcha-token'><script>const s='captcha';</script>",
            WebOpenDisposition.CONTENT_INCOMPLETE,
            None,
        ),
        (
            b"<main><p>Sign in to continue</p></main>",
            WebOpenDisposition.CONTENT_INCOMPLETE,
            None,
        ),
        (
            b"<main><form><p>Enter your credentials to see the requested record.</p>"
            b"<input type='password' value='not-for-egress'></form></main>",
            WebOpenDisposition.CONTENT_INCOMPLETE,
            DirectReadLimitation.INTERACTION_REQUIRED,
        ),
        (
            b"<main><h1>Security verification</h1><form id='challenge-form'>"
            b"<p>Complete the browser check to continue.</p></form></main>",
            WebOpenDisposition.ACCESS_CHALLENGE,
            None,
        ),
    ],
)
def test_open_distinguishes_html_content_from_shell_and_interaction_evidence(
    body: bytes,
    disposition: WebOpenDisposition,
    limitation: DirectReadLimitation | None,
) -> None:
    opened = service(
        transport=FakeTransport([response(body)]),
        resolver=lambda _host, _port: ("93.184.216.34",),
    )

    result = opened.open(WebOpenRequest("https://example.test/page"))

    assert result.http_status == 200
    assert result.disposition is disposition
    assert result.direct_read_limitation is limitation
    if disposition is WebOpenDisposition.SUCCEEDED:
        assert result.normalized_text
        assert result.failure_stage is None
    else:
        assert result.normalized_text == ""
        assert result.failure_stage is WebFailureStage.PARSER


@pytest.mark.parametrize(
    ("http_status", "body", "expected"),
    [
        (403, b"captcha verify you are human", WebOpenDisposition.ACCESS_CHALLENGE),
        (403, b"Forbidden", WebOpenDisposition.POLICY_REJECTED),
        (451, b"Unavailable for legal reasons", WebOpenDisposition.POLICY_REJECTED),
        (401, b"login", WebOpenDisposition.AUTHENTICATION_REQUIRED),
        (407, b"proxy login", WebOpenDisposition.AUTHENTICATION_REQUIRED),
        (429, b"slow down", WebOpenDisposition.RATE_LIMITED),
    ],
)
def test_challenge_auth_and_rate_limit_are_not_dynamic_read_limitations(
    http_status: int,
    body: bytes,
    expected: WebOpenDisposition,
) -> None:
    opened = service(
        transport=FakeTransport([response(body, status=http_status)]),
        resolver=lambda _host, _port: ("93.184.216.34",),
    )

    result = opened.open(WebOpenRequest("https://example.test/protected"))

    assert result.disposition is expected
    assert result.failure_stage is WebFailureStage.HTTP_STATUS
    assert result.direct_read_limitation is None


def test_non_utf8_multilingual_challenge_precedes_dynamic_read_classification() -> None:
    body = (
        "<html><body><div id='app'>\u8bf7\u5b8c\u6210\u9a8c\u8bc1</div>"
        "<script src='app.js'></script></body></html>"
    ).encode("gb18030")
    opened = service(
        transport=FakeTransport(
            [
                response(
                    body,
                    status=200,
                    headers={"content-type": "text/html; charset=gb18030"},
                )
            ]
        ),
        resolver=lambda _host, _port: ("93.184.216.34",),
    )

    result = opened.open(WebOpenRequest("https://example.test/challenge"))

    assert result.disposition is WebOpenDisposition.ACCESS_CHALLENGE
    assert result.failure_stage is WebFailureStage.PARSER
    assert result.failure_code == "llm.web_open.access_challenge"
    assert result.direct_read_limitation is None


def test_pdf_without_managed_parser_is_typed_unsupported() -> None:
    body = b"%PDF-1.7\nminimal"
    opened = service(
        transport=FakeTransport(
            [response(body, headers={"content-type": "application/pdf"})]
        ),
        resolver=lambda _host, _port: ("93.184.216.34",),
    )

    result = opened.open(WebOpenRequest("https://example.test/file.pdf"))

    assert result.disposition is WebOpenDisposition.UNSUPPORTED_MEDIA
    assert result.failure_code == "llm.web_open.pdf_parser_unavailable"
    assert result.direct_read_limitation is None


def test_robots_rejection_never_falls_through_to_transport() -> None:
    transport = FakeTransport([])
    opened = service(
        transport=transport,
        resolver=lambda _host, _port: ("93.184.216.34",),
        robots_policy=DenyRobotsPolicy(),
    )

    result = opened.open(WebOpenRequest("https://example.test/robots-blocked"))

    assert result.disposition is WebOpenDisposition.POLICY_REJECTED
    assert result.failure_code == "llm.web_open.robots_disallowed"
    assert result.direct_read_limitation is None
    assert transport.targets == []


def test_parser_budget_indexes_a_bounded_prefix_without_losing_raw_artifact_bytes() -> (
    None
):
    body = b"<html><body>" + b"evidence " * 400 + b"</body></html>"
    opened = service(
        limits=WebOpenLimits(max_parser_bytes=512),
        transport=FakeTransport([response(body)]),
        resolver=lambda _host, _port: ("93.184.216.34",),
    )

    result = opened.open(WebOpenRequest("https://example.test/large"))

    assert result.disposition is WebOpenDisposition.RESPONSE_TOO_LARGE_BUT_INDEXED
    assert result.parser_input_bytes == 512
    assert result.parser_input_truncated is True
    assert result.raw_body == body
    assert result.direct_read_limitation is None
    assert type(result.body_coverage) is float and result.body_coverage == 1.0


def test_truncated_html_prefix_keeps_complete_characters_without_claiming_completion() -> (
    None
):
    prefix = b"<html><body><main>Public evidence "
    ending = "\u4e2d\u6587".encode()
    body = prefix + ending + b"</main></body></html>"
    opened = service(
        limits=WebOpenLimits(max_parser_bytes=len(prefix) + len(ending) - 1),
        transport=FakeTransport([response(body)]),
        resolver=lambda _host, _port: ("93.184.216.34",),
    )

    result = opened.open(WebOpenRequest("https://example.test/large"))

    assert result.disposition is WebOpenDisposition.RESPONSE_TOO_LARGE_BUT_INDEXED
    assert result.parser_input_truncated is True
    assert result.normalized_text == "Public evidence \u4e2d"
    assert result.raw_body == body


@pytest.mark.parametrize(
    "body", [b"\xff<html><p>invalid inside prefix</p>", b"<html>broken suffix\xe4"]
)
def test_html_decode_still_rejects_corruption_not_explained_by_truncation(
    body: bytes,
) -> None:
    inline = WebReaderRegistry(allow_inline_test_execution=True)

    with pytest.raises(WebPolicyError) as error:
        inline.parse(
            body,
            content_type="text/html; charset=utf-8",
            parser_input_truncated=body.startswith(b"\xff"),
            max_characters=4096,
            deadline=time.monotonic() + 10,
        )

    assert error.value.code == "llm.web_open.decode_failed"
    assert error.value.stage is WebFailureStage.CHARSET


def test_truncated_shell_does_not_guess_why_body_is_unavailable() -> None:
    prefix = b"<html><body><div id='root'></div><script src='app.js'></script>"
    opened = service(
        limits=WebOpenLimits(max_parser_bytes=len(prefix)),
        transport=FakeTransport(
            [response(prefix + b"<main>Visible body</main></body></html>")]
        ),
        resolver=lambda _host, _port: ("93.184.216.34",),
    )

    result = opened.open(WebOpenRequest("https://example.test/page"))

    assert result.disposition is WebOpenDisposition.CONTENT_INCOMPLETE
    assert result.parser_input_truncated is True
    assert result.direct_read_limitation is None


def test_truncated_opening_tag_is_not_emitted_as_body_text() -> None:
    prefix = b"<main><p>Public evidence</p><a href='https://example.test/?token=private"
    opened = service(
        limits=WebOpenLimits(max_parser_bytes=len(prefix)),
        transport=FakeTransport([response(prefix + b"'>reference</a></main>")]),
        resolver=lambda _host, _port: ("93.184.216.34",),
    )

    result = opened.open(WebOpenRequest("https://example.test/large"))

    assert result.disposition is WebOpenDisposition.RESPONSE_TOO_LARGE_BUT_INDEXED
    assert result.normalized_text == "Public evidence"
    assert result.parser_input_truncated is True


def test_html_character_coverage_only_measures_selected_text() -> None:
    inline = WebReaderRegistry(allow_inline_test_execution=True)

    result = inline.parse(
        b"<nav>Unrelated navigation</nav><main><p>Selected</p><p>body</p></main>",
        content_type="text/html; charset=utf-8",
        parser_input_truncated=False,
        max_characters=8,
        deadline=time.monotonic() + 10,
    )

    assert result.disposition is WebOpenDisposition.RESPONSE_TOO_LARGE_BUT_INDEXED
    assert result.normalized_text == "Selected"
    assert result.body_coverage == 8 / len("Selected\nbody")


def test_excessive_html_nesting_fails_closed_without_leaking_hidden_text() -> None:
    body = b"<div hidden>" + b"<div>" * 200 + b"hidden text" + b"</div>" * 201
    opened = service(
        transport=FakeTransport([response(body)]),
        resolver=lambda _host, _port: ("93.184.216.34",),
    )

    result = opened.open(WebOpenRequest("https://example.test/page"))

    assert result.disposition is WebOpenDisposition.CONTENT_INCOMPLETE
    assert result.failure_code == "llm.web_open.html_parse_failed"
    assert result.normalized_text == ""


def test_open_projection_never_copies_raw_body_or_full_normalized_text() -> None:
    body = b"<html><body>" + b"public evidence " * 1000 + b"</body></html>"
    opened = service(
        transport=FakeTransport([response(body)]),
        resolver=lambda _host, _port: ("93.184.216.34",),
    )

    result = opened.open(WebOpenRequest("https://example.test/page"))
    projection = result.bounded_projection(max_bytes=4096)

    assert "raw_body_base64" not in projection
    assert "raw_body" not in projection
    assert projection["body_truncated"] is True
    assert result.normalized_text not in str(projection)


def test_malformed_redirect_location_is_a_typed_policy_result() -> None:
    opened = service(
        transport=FakeTransport(
            [
                response(
                    b"redirect",
                    status=302,
                    headers={"location": "http://[bad"},
                )
            ]
        ),
        resolver=lambda _host, _port: ("93.184.216.34",),
    )

    result = opened.open(WebOpenRequest("https://example.test/start"))

    assert result.disposition is WebOpenDisposition.POLICY_REJECTED
    assert result.failure_stage is WebFailureStage.REDIRECT
    assert result.failure_code == "llm.web_open.redirect_location_invalid"


def test_redirect_chain_enforces_total_payload_and_redirect_body_budgets() -> None:
    opened = service(
        limits=WebOpenLimits(
            max_content_length_bytes=100,
            max_transfer_payload_bytes=100,
            max_decompressed_bytes=200,
            max_parser_bytes=100,
            max_redirect_body_bytes=40,
        ),
        transport=FakeTransport(
            [
                response(
                    b"r" * 41,
                    status=302,
                    headers={"location": "https://second.test/final"},
                )
            ]
        ),
        resolver=lambda host, _port: {
            "first.test": ("93.184.216.34",),
            "second.test": ("142.250.72.14",),
        }[host],
    )

    result = opened.open(WebOpenRequest("https://first.test/start"))

    assert result.disposition is WebOpenDisposition.CONTENT_INCOMPLETE
    assert result.failure_code == "llm.web_open.redirect_body_limit_exceeded"
    assert result.transfer_payload_bytes == 41
    assert result.redirect_body_bytes == 41


def test_redirect_chain_enforces_one_total_transfer_and_decompressed_budget() -> None:
    opened = service(
        limits=WebOpenLimits(
            max_content_length_bytes=100,
            max_transfer_payload_bytes=100,
            max_decompressed_bytes=100,
            max_parser_bytes=100,
            max_redirect_body_bytes=100,
        ),
        transport=FakeTransport(
            [
                response(
                    b"r" * 60,
                    status=302,
                    headers={"location": "https://second.test/final"},
                ),
                response(b"f" * 60, headers={"content-type": "text/plain"}),
            ]
        ),
        resolver=lambda host, _port: {
            "first.test": ("93.184.216.34",),
            "second.test": ("142.250.72.14",),
        }[host],
    )

    result = opened.open(WebOpenRequest("https://first.test/start"))

    assert result.disposition is WebOpenDisposition.CONTENT_INCOMPLETE
    assert result.failure_code == "llm.web_open.transfer_limit_exceeded"
    assert result.transfer_payload_bytes == 120
    assert result.decompressed_bytes == 120


def test_default_service_is_dormant_without_bounded_dns_parser_and_robots() -> None:
    result = WebOpenService().open(WebOpenRequest("https://example.test/page"))

    assert result.disposition is WebOpenDisposition.UNSUPPORTED_MEDIA
    assert result.failure_code == "llm.web_open.dns_resolver_unavailable"
    assert result.direct_read_baseline is True


def test_service_checks_hop_deadline_after_unbounded_test_dns_returns() -> None:
    now = [0.0]

    def slow_resolver(_host: str, _port: int):
        now[0] = 2.0
        return ("93.184.216.34",)

    opened = service(
        limits=WebOpenLimits(
            connect_timeout_seconds=0.5,
            per_request_timeout_seconds=1.0,
            total_timeout_seconds=5.0,
        ),
        transport=FakeTransport([]),
        resolver=slow_resolver,
        monotonic_clock=lambda: now[0],
    )

    result = opened.open(WebOpenRequest("https://example.test/page"))

    assert result.disposition is WebOpenDisposition.NETWORK_FAILED
    assert result.failure_stage is WebFailureStage.DNS_POLICY
    assert result.failure_code == "llm.web_open.request_timeout"


def test_service_checks_chain_deadline_after_parser_returns() -> None:
    now = [0.0]
    inline = WebReaderRegistry(
        allow_inline_test_execution=True,
        monotonic_clock=lambda: now[0],
    )

    class SlowReader:
        bounded_execution = False

        def parse(self, content, **kwargs):
            now[0] = 6.0
            kwargs["deadline"] = 100.0
            return inline.parse(content, **kwargs)

    opened = service(
        limits=WebOpenLimits(
            connect_timeout_seconds=0.5,
            per_request_timeout_seconds=1.0,
            total_timeout_seconds=5.0,
        ),
        readers=SlowReader(),
        transport=FakeTransport(
            [response(b"plain text", headers={"content-type": "text/plain"})]
        ),
        resolver=lambda _host, _port: ("93.184.216.34",),
        monotonic_clock=lambda: now[0],
    )

    result = opened.open(WebOpenRequest("https://example.test/page"))

    assert result.disposition is WebOpenDisposition.CONTENT_INCOMPLETE
    assert result.failure_stage is WebFailureStage.PARSER
    assert result.failure_code == "llm.web_open.total_timeout"


@pytest.mark.parametrize("blocked_stage", ["dns", "robots", "transport", "parser"])
def test_managed_process_supervisor_hard_preempts_blocking_stage_without_leak(
    tmp_path: Path,
    blocked_stage: str,
) -> None:
    marker = tmp_path / f"continued-{blocked_stage}.txt"
    supervisor = ManagedProcessWebSupervisor(teardown_grace_seconds=0.1)
    resolver = (
        BlockingResolver(str(marker)) if blocked_stage == "dns" else ManagedResolver()
    )
    robots = (
        BlockingRobots(str(marker))
        if blocked_stage == "robots"
        else ManagedAllowRobots()
    )
    transport = (
        BlockingTransport(str(marker))
        if blocked_stage == "transport"
        else ManagedPageTransport()
    )
    readers = (
        BlockingReaders(str(marker)) if blocked_stage == "parser" else ManagedReaders()
    )
    service = WebOpenService(
        limits=WebOpenLimits(
            connect_timeout_seconds=0.1,
            read_timeout_seconds=0.1,
            per_request_timeout_seconds=0.7,
            total_timeout_seconds=1.4,
        ),
        transport=transport,
        resolver=resolver,
        readers=readers,
        robots_policy=robots,
        supervisor=supervisor,
    )

    started = time.monotonic()
    result = service.open(WebOpenRequest(url="https://example.test/page"))
    elapsed = time.monotonic() - started
    time.sleep(0.15)

    assert result.failure_code in {
        "llm.web_open.total_timeout",
        "llm.web_open.request_timeout",
    }
    assert elapsed < 4
    assert supervisor.active_worker_count == 0
    assert not marker.exists()


def test_redirect_chain_uses_same_hard_absolute_deadline(tmp_path: Path) -> None:
    marker = tmp_path / "continued-redirect.txt"
    supervisor = ManagedProcessWebSupervisor(teardown_grace_seconds=0.1)
    service = WebOpenService(
        limits=WebOpenLimits(
            connect_timeout_seconds=0.1,
            read_timeout_seconds=0.1,
            per_request_timeout_seconds=3.0,
            total_timeout_seconds=8.0,
        ),
        transport=RedirectThenBlockingTransport(str(marker)),
        resolver=ManagedResolver(),
        readers=ManagedReaders(),
        robots_policy=ManagedAllowRobots(),
        supervisor=supervisor,
    )

    result = service.open(WebOpenRequest(url="https://example.test/start"))
    time.sleep(0.15)

    assert result.failure_code in {
        "llm.web_open.total_timeout",
        "llm.web_open.request_timeout",
    }
    assert result.redirect_count == 1
    assert supervisor.active_worker_count == 0
    assert not marker.exists()
