from __future__ import annotations

import html
import ipaddress
import os
import ssl
import threading
import time
import uuid
from collections import Counter
from contextlib import contextmanager
from dataclasses import replace
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs

import pytest
from pydantic import ValidationError

from core.beichen_hub import (
    CapabilitiesConfig, CapabilityExecutor, CapabilityRegistry, JsonPersonaStateStore,
    LogicalWorkThreadRef, ToolCallItem, ToolExecutionContext, ToolExecutionStatus, work_mode_scope_key,
)
from core.beichen_hub.connectors.native import NATIVE_CONNECTOR_ID, NATIVE_RUNTIME_ADAPTER, NATIVE_RUNTIME_INSTANCE_ID
from core.beichen_hub.contracts import new_execution_id, new_invocation_id, new_run_id
from core.beichen_hub.contracts.capability import CapabilityInvocationGrant
from core.beichen_hub.tools.computer_use_programmatic.backend import PlaywrightChromium
from core.beichen_hub.tools.computer_use_programmatic.contract import Grant, JobPlan, LoopbackTarget, Scope
from core.beichen_hub.tools.computer_use_programmatic.provider import ProgrammaticComputerUseProvider, programmatic_scope
from core.beichen_hub.tools.computer_use_programmatic.service import ComputerUseProgrammaticService

from .runtime_factories import message_event
from .test_capability_executor import RecordingRecorder


def plan(*, timeout: int = 12, message: str = "isolated-result") -> dict:
    return {
        "steps": [
            {"action": "navigate", "path": "/form"},
            {"action": "read", "test_id": "long"},
            {"action": "fill", "test_id": "message", "text": message},
            {"action": "submit", "test_id": "apply"},
        ],
        "verify": {"path": "/status", "test_id": "outcome", "equals": message},
        "timeout_seconds": timeout,
    }


@pytest.mark.parametrize("path", ["/../status", "/%2fstatus", "https://127.0.0.1:80/", "file:///other", "//other", "/form?x=1"])
def test_plan_rejects_noncanonical_paths(path):
    args = plan()
    args["steps"][0]["path"] = path
    with pytest.raises(ValidationError):
        JobPlan.model_validate(args)


@pytest.mark.parametrize("variant", ["script", "profile", "second_submit", "no_readback", "no_observation"])
def test_plan_is_declared_and_bounded(variant):
    args = plan()
    if variant == "script":
        args["steps"][1] = {"action": "evaluate", "code": "1 + 1"}
    elif variant == "profile":
        args["profile"] = "personal"
    elif variant == "second_submit":
        args["steps"].append(args["steps"][-1])
    elif variant == "no_readback":
        args.pop("verify")
    else:
        args = {"steps": [{"action": "navigate", "path": "/form"}]}
    with pytest.raises(ValidationError):
        JobPlan.model_validate(args)


@pytest.fixture
def service(tmp_path):
    binary = os.environ.get("YICHEN_PROGRAMMATIC_CU_CHROMIUM")
    if not binary:
        pytest.skip("set an explicitly approved headless shell to run isolated Chromium tests")
    pytest.importorskip("playwright.async_api")
    runner = ComputerUseProgrammaticService(
        PlaywrightChromium(executable=Path(binary), scratch_root=tmp_path.resolve())
    )
    yield runner
    assert runner.close(), "the isolated job did not close"
    assert not list(tmp_path.glob("programmatic-cu-*")), "profile was not removed after browser exit"


def certificate(tmp_path, name):
    pytest.importorskip("cryptography")
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import ec
    from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

    key = ec.generate_private_key(ec.SECP256R1())
    now = datetime.now(timezone.utc)
    subject = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "Isolated programmatic CU fixture")])
    cert = (x509.CertificateBuilder().subject_name(subject).issuer_name(subject).public_key(key.public_key())
            .serial_number(x509.random_serial_number()).not_valid_before(now - timedelta(minutes=1))
            .not_valid_after(now + timedelta(hours=1))
            .add_extension(x509.SubjectAlternativeName([x509.IPAddress(ipaddress.ip_address("127.0.0.1"))]), False)
            .add_extension(x509.BasicConstraints(ca=False, path_length=None), True)
            .add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]), False)
            .sign(key, hashes.SHA256()))
    cert_pem = cert.public_bytes(serialization.Encoding.PEM)
    material = tmp_path / f"{name}.pem"
    material.write_bytes(cert_pem + key.private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption(),
    ))
    return material, cert_pem.decode("ascii")


@contextmanager
def http_server(handler, material=None):
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    if material is not None:
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.load_cert_chain(material)
        server.socket = tls.wrap_socket(server.socket, server_side=True)
    thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True)
    thread.start()
    try:
        yield server.server_port
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=1)
        assert not thread.is_alive(), "fixture server did not stop"


class Fixture:
    def __init__(self):
        self.counts = Counter()
        self.trap_requests = []
        self.value = "before"
        self.post_entered = threading.Event()
        self.release_post = threading.Event()
        self.pause_post = False
        self.pause_get = False
        self.first_get = threading.Event()
        self.release_get = threading.Event()
        self.misreport = False
        self.form_action = "/submit"


@pytest.fixture
def site(service, tmp_path):
    fixture = Fixture()
    material, cert = certificate(tmp_path, "independent-fixture")

    class Trap(BaseHTTPRequestHandler):
        def received(self):
            fixture.trap_requests.append(self.path)
            self.send_error(403)

        do_GET = received
        do_POST = received

        def log_message(self, *_):
            pass

    with http_server(Trap) as trap_port:
        class Site(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def send_html(self, markup):
                body = markup.encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                try:
                    self.wfile.write(body)
                except OSError:
                    pass  # An isolated job can be cancelled after this handler was reached.

            def do_GET(self):
                fixture.counts[("GET", self.path)] += 1
                if self.path == "/form":
                    self.send_html(
                        f'<img src="http://127.0.0.1:{trap_port}/pixel">'
                        f'<iframe src="http://127.0.0.1:{trap_port}/frame"></iframe>'
                        '<script>fetch("/site-script");</script>'
                        f'<form method="POST" action="{html.escape(fixture.form_action)}">'
                        '<input type="text" name="message" data-testid="message">'
                        '<button type="submit" data-testid="apply">Apply</button></form>'
                        f'<p data-testid="long">{"x" * 1_000}</p>'
                    )
                elif self.path == "/status":
                    fixture.first_get.set()
                    if fixture.pause_get:
                        fixture.release_get.wait(5)
                    value = "stale" if fixture.misreport else fixture.value
                    self.send_html(f'<p data-testid="outcome">{html.escape(value)}</p>')
                elif self.path == "/redirect":
                    self.send_response(303)
                    self.send_header("Location", f"http://127.0.0.1:{trap_port}/redirected")
                    self.end_headers()
                elif self.path == "/too-big":
                    self.send_html("x" * 70_000)
                else:
                    self.send_error(404)

            def do_POST(self):
                fixture.counts[("POST", self.path)] += 1
                if self.path != "/submit":
                    self.send_error(403)
                    return
                raw = self.rfile.read(int(self.headers["Content-Length"]))
                fixture.value = parse_qs(raw.decode())["message"][0]
                fixture.post_entered.set()
                if fixture.pause_post:
                    fixture.release_post.wait(5)
                self.send_html('<p data-testid="outcome">This POST response is not an effect readback.</p>')

        with http_server(Site, material) as port:
            target = LoopbackTarget("isolated-target", port, cert, frozenset({"/form", "/status", "/redirect", "/too-big"}), "/submit")
            yield target, fixture
            fixture.release_post.set()
            fixture.release_get.set()
    assert fixture.trap_requests == []


def grant_for(target):
    return Grant(uuid.uuid4().hex, Scope("owner", "principal", "workspace", "native-default", "session", "run", 1),
                 target, time.monotonic() + 60)


def terminal(get_status, *, timeout=18):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        receipt = get_status()
        if receipt["state"] not in {"accepted", "running", "cancelling"}:
            return receipt
        time.sleep(0.05)
    pytest.fail(f"no terminal programmatic job receipt: {receipt['state']}")


def start_job(service, grant, args=None, *, operation_id=None, is_current=lambda: True):
    accepted = service.start(grant, JobPlan.model_validate(args or plan()),
                             operation_id=operation_id or new_execution_id(), is_current=is_current)
    assert accepted["state"] == "accepted", accepted
    return accepted["job_id"]


@contextmanager
def beichen_executor(tmp_path, service, target):
    current = None
    provider = ProgrammaticComputerUseProvider(service, resolve_grant=lambda _: current)
    store = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(providers=(provider,), persona_store=store, config=CapabilitiesConfig())
    executor = CapabilityExecutor(registry=registry, recorder=RecordingRecorder())
    registry.start()
    executor.start()
    try:
        event = message_event("programmatic-cu:isolated")
        root = event.model_copy(update={
            "direct_user_interaction": True,
            "source": event.source.model_copy(update={
                "adapter": NATIVE_RUNTIME_ADAPTER, "instance_id": NATIVE_RUNTIME_INSTANCE_ID,
                "module_id": NATIVE_CONNECTOR_ID,
                "metadata": {
                    "source": {"metadata": {"workspace_id": "isolated-workspace"}},
                    "beichen_trusted_host_scope": {
                        "owner_id": "isolated-owner", "principal_id": event.actor.external_id,
                        "workspace_id": "isolated-workspace", "desktop_session_id": event.session.session_id,
                        "desktop_worker_generation": 1,
                    },
                },
            }),
        })
        mode_scope = work_mode_scope_key(root)
        mode = store.resolve_work_mode(mode_scope)
        catalog = registry.snapshot(mode, root.execution.control_mode)
        context = ToolExecutionContext(
            run_id=new_run_id(), invocation_id=new_invocation_id(), event_id=root.event_id,
            source=root.source, actor=root.actor, session=root.session, control_mode=root.execution.control_mode,
            work_mode=mode, work_mode_scope_key=mode_scope, catalog_snapshot=catalog, reply_target=root.reply_target,
            cancellation_check=lambda: False, logical_work_thread=LogicalWorkThreadRef(), root_event=root,
            execution_context=root.execution,
        )
        scope = programmatic_scope(context)
        assert scope is not None

        def set_approval(approved):
            nonlocal current
            current = Grant(uuid.uuid4().hex, scope, target, time.monotonic() + 60) if approved else None

        def invoke(action, arguments, *, disclose=True, context=context):
            name = f"beichen_computer_use_programmatic_{action}"
            definition = next(item for item in catalog.capabilities if item.llm_name == name)
            now = datetime.now(timezone.utc)
            invocation_id = new_invocation_id()
            d3 = CapabilityInvocationGrant(
                grant_id="capd3_" + uuid.uuid4().hex, definition_receipt_id="capd2_" + uuid.uuid4().hex,
                capability_id=definition.capability_id, llm_name=name, definition_hash=definition.definition_hash,
                catalog_generation=catalog.generation, catalog_hash=catalog.catalog_hash,
                work_mode_id=mode.definition.mode_id, control_mode=context.control_mode,
                run_id=context.run_id, invocation_id=invocation_id,
                logical_work_thread_id=context.logical_work_thread.thread_id,
                logical_work_thread_generation=context.logical_work_thread.generation,
                provider_id=root.execution.model_route.channel_id, model_id=root.execution.model_route.model_id,
                model_generation=0, configuration_revision=0,
                issued_at=now, expires_at=now + timedelta(seconds=10),
            )
            scoped = replace(context, invocation_id=invocation_id, provider_invocation_admitted_at=now,
                             invocation_grants={name: d3} if disclose else {})
            call = ToolCallItem(provider_call_id=uuid.uuid4().hex, tool_name=name, arguments=arguments)
            return executor.execute_ordered([call], catalog=catalog, context=scoped).results[0]

        yield invoke, set_approval, context
    finally:
        executor.stop()
        registry.stop()


def test_beichen_d3_and_host_approval_reach_real_chromium(tmp_path, site, service):
    target, fixture = site
    with beichen_executor(tmp_path, service, target) as (invoke, approve, context):
        assert invoke("start", plan()).error_code == "HUB-CAPABILITY-POLICY-DENIED"
        approve(True)
        assert invoke("start", plan(), disclose=False).error_code == "HUB-CAPABILITY-CATALOG-MISMATCH"
        assert invoke("start", plan(), context=replace(context, run_id=new_run_id())).error_code == "HUB-CAPABILITY-POLICY-DENIED"
        nested = replace(context, monitoring_parent_invocation_id="unqualified-visual-monitor")
        assert invoke("start", plan(), context=nested).status == ToolExecutionStatus.DENIED
        assert not fixture.counts
        result = invoke("start", plan())
        assert result.status == ToolExecutionStatus.SUCCEEDED, result.error_code
        assert result.output["state"] == "accepted"
        assert result.output["effect"] == "not_dispatched"
        args = {"job_id": result.output["job_id"]}
        receipt = terminal(lambda: invoke("status", args).output)
        assert (receipt["state"], receipt["reason"]) == ("completed", None), fixture.counts
        assert receipt["effect"] == "verified"
        assert receipt["readback"] == "isolated-result"
        assert receipt["cleanup"] == "closed"
        assert receipt["observations"] == [{"step": 1, "text": "x" * 256, "truncated": True}]
        assert invoke("cancel", args).output == receipt  # No rollback after the observed effect.
        assert fixture.value == "isolated-result"
        assert fixture.counts == {("GET", "/status"): 2, ("GET", "/form"): 1, ("POST", "/submit"): 1}
        next_job = invoke("start", plan(message="isolated-second-result")).output
        assert next_job["job_id"] != receipt["job_id"]
        next_args = {"job_id": next_job["job_id"]}
        assert terminal(lambda: invoke("status", next_args).output)["readback"] == "isolated-second-result"
    assert fixture.value == "isolated-second-result"
    assert fixture.counts == {("GET", "/status"): 4, ("GET", "/form"): 2, ("POST", "/submit"): 2}


@pytest.mark.parametrize("mode", ["read_only", "unknown_effect", "already_matches"])
def test_writes_need_approval_and_truthful_fresh_readback(site, service, mode):
    target, fixture = site
    if mode == "read_only":
        grant = grant_for(replace(target, submit_path=None))
        denied = service.start(grant, JobPlan.model_validate(plan()), operation_id=new_execution_id(), is_current=lambda: True)
        assert denied["reason"] == "submit_not_authorized"
        assert not fixture.counts
        args = {"steps": [{"action": "navigate", "path": "/status"}, {"action": "read", "test_id": "outcome"}]}
        job_id = start_job(service, grant, args)
        receipt = terminal(lambda: service.status(grant, job_id, is_current=lambda: True))
        assert receipt["state"] == "completed", receipt
        assert receipt["effect"] == "not_dispatched"
        assert receipt["observations"][0]["text"] == "before"
    else:
        if mode == "already_matches":
            fixture.value = "isolated-result"
        if mode == "unknown_effect":
            fixture.misreport = True
        grant = grant_for(target)
        job_id = start_job(service, grant)
        receipt = terminal(lambda: service.status(grant, job_id, is_current=lambda: True))
        assert receipt["state"] == "failed", receipt
        assert receipt["effect"] == ("unknown" if mode == "unknown_effect" else "not_dispatched")
        assert receipt["reason"] == ("readback_mismatch" if mode == "unknown_effect" else "readback_already_matches")
    assert fixture.counts["POST", "/submit"] == (1 if mode == "unknown_effect" else 0)


@pytest.mark.parametrize("mode", ["redirect", "too-big", "certificate_mismatch"])
def test_network_denials_fail_closed(tmp_path, site, service, mode):
    target, fixture = site
    if mode == "certificate_mismatch":
        _, other_cert = certificate(tmp_path, "unrelated")
        target = replace(target, endpoint_certificate=other_cert)
    grant = grant_for(target)
    path = "/form" if mode == "certificate_mismatch" else f"/{mode}"
    args = {"steps": [{"action": "navigate", "path": path}, {"action": "read", "test_id": "long"}]}
    job_id = start_job(service, grant, args)
    receipt = terminal(lambda: service.status(grant, job_id, is_current=lambda: True))
    assert receipt["state"] == "failed", receipt
    assert receipt["reason"] == {
        "redirect": "target_response_rejected", "too-big": "target_body_too_large",
        "certificate_mismatch": "target_transport_failed",
    }[mode]
    assert receipt["effect"] == "not_dispatched"
    assert fixture.counts == ({("GET", path): 1} if mode != "certificate_mismatch" else {})


def test_cancellation_after_submit_reports_unknown_and_does_not_retry(site, service):
    target, fixture = site
    fixture.pause_post = True
    grant = grant_for(target)
    operation_id = new_execution_id()
    job_id = start_job(service, grant, operation_id=operation_id)
    assert fixture.post_entered.wait(6)
    try:
        foreign = replace(grant, scope=replace(grant.scope, session_id="another-session"))
        assert service.cancel(foreign, job_id, is_current=lambda: True)["state"] == "rejected"
        cancellation = service.cancel(grant, job_id, is_current=lambda: True)
        assert cancellation["state"] in {"cancelling", "cancelled"}
        receipt = terminal(lambda: service.status(grant, job_id, is_current=lambda: True))
        assert receipt["state"] == "cancelled", receipt
        assert receipt["effect"] == "unknown"
        assert receipt["readback"] is None
        assert fixture.value == "isolated-result"
        assert fixture.counts["POST", "/submit"] == 1
    finally:
        fixture.release_post.set()
    original = service.start(grant, JobPlan.model_validate(plan()), operation_id=operation_id, is_current=lambda: True)
    assert original == receipt
    distinct = JobPlan.model_validate(plan(message="another-write"))
    assert service.start(grant, distinct, operation_id=operation_id, is_current=lambda: True)["reason"] == "execution_conflict"
    assert service.start(grant_for(target), distinct, operation_id=new_execution_id(),
                         is_current=lambda: True)["reason"] == "unreconciled_effect"
    reconciliation = {"steps": [
        {"action": "navigate", "path": "/status"}, {"action": "read", "test_id": "outcome"},
    ]}
    reader_id = start_job(service, grant, reconciliation)
    readback = terminal(lambda: service.status(grant, reader_id, is_current=lambda: True))
    assert readback["observations"][0]["text"] == "isolated-result"
    assert fixture.counts["POST", "/submit"] == 1
    assert service.status(grant, job_id, is_current=lambda: True)["effect"] == "unknown"


def test_browser_form_cannot_change_exact_post_path(site, service):
    target, fixture = site
    fixture.form_action = "/submit?extra=1"
    grant = grant_for(target)
    job_id = start_job(service, grant, plan(timeout=5))
    receipt = terminal(lambda: service.status(grant, job_id, is_current=lambda: True))
    assert receipt["state"] in {"failed", "timed_out"}, receipt
    assert receipt["effect"] == "not_dispatched"
    assert fixture.counts == {("GET", "/status"): 1, ("GET", "/form"): 1}


@pytest.mark.parametrize("mode", ["timeout", "revoke"])
def test_timeout_or_live_revocation_stops_before_dispatch(site, service, mode):
    target, fixture = site
    fixture.pause_get = True
    live = threading.Event()
    live.set()
    grant = grant_for(target)
    job_id = start_job(service, grant, plan(timeout=4), is_current=live.is_set)
    assert fixture.first_get.wait(3.8), "test did not reach real target before stop"
    try:
        if mode == "revoke":
            live.clear()
            assert service.status(grant, job_id, is_current=live.is_set)["state"] == "rejected"
        if mode == "revoke":
            # No model read after revocation. Inspect the test-owned runtime record only.
            receipt = terminal(service._jobs[job_id].receipt)
        else:
            receipt = terminal(lambda: service.status(grant, job_id, is_current=live.is_set))
        assert receipt["state"] == ("timed_out" if mode == "timeout" else "revoked"), receipt
        assert receipt["effect"] == "not_dispatched"
        assert fixture.counts["POST", "/submit"] == 0
    finally:
        fixture.release_get.set()
