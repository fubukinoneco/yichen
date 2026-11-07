"""Pure response/exception contracts; no admission authority, PG or provider."""
from __future__ import annotations

import importlib.util
import io
import json
import threading
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub.sidecar_protocol import (
    SidecarHostGatewayError, SidecarProtocolServer, SidecarRequest, SidecarResponder, _FrameWriter,
)
from core.beichen_hub import HubRuntimeConfig, InMemoryRunRepository
from core.beichen_hub.bootstrap_contracts import BootstrapEffectsGate
from core.beichen_hub.confirmation_policy import SameActorConfirmationPolicy
from core.beichen_hub.coordinator import RunCoordinator
from core.beichen_hub.errors import HUB_RUNTIME_NOT_RUNNING, HubRuntimeError

from .runtime_factories import message_event


@pytest.fixture
def worker_module(monkeypatch):
    fixtures = Path(__file__).resolve().parents[1] / "fixtures"
    monkeypatch.syspath_prepend(str(fixtures))
    spec = importlib.util.spec_from_file_location("i3_fixture_handler_contract", fixtures / "xingshi_migration_app_worker.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _failure_frame(module, tmp_path, error):
    diagnostics = module.FixtureAdmissionDiagnostics(tmp_path / "diagnostics.json")
    runtime = object.__new__(module.MigrationRuntime)
    runtime.diagnostics = diagnostics
    runtime.gate = SimpleNamespace(require_open=lambda: None)

    def submit(_payload):
        raise error

    runtime.tasks = SimpleNamespace(submit=submit)
    output = io.BytesIO()
    request = SidecarRequest("pure-fixture-request", module.MIGRATION_REQUEST_OPERATION, {}, {}, 4096)
    responder = SidecarResponder(request, _FrameWriter(output))
    server = SidecarProtocolServer(diagnostics.wrap_controller(runtime.handle, operation=module.MIGRATION_REQUEST_OPERATION))
    server._run_request(request, responder, threading.Event())
    return json.loads(output.getvalue()), json.loads((tmp_path / "diagnostics.json").read_text(encoding="ascii"))


@pytest.mark.parametrize("error,code,kind", [
    (SidecarHostGatewayError("xingshi.migration.scope_changed"), "xingshi.migration.scope_changed", "SidecarHostGatewayError"),
    (TypeError("private message must not be persisted"), "fixture.operation_failed", "TypeError"),
])
def test_same_handler_preserves_original_failure_and_only_closed_metadata(worker_module, tmp_path, error, code, kind):
    frame, metadata = _failure_frame(worker_module, tmp_path, error)
    assert frame["code"] == code
    assert metadata == [{
        "boundary": "runtime", "stage": "migration_task_submit", "exception_kind": kind,
        "failure_code": code if isinstance(error, SidecarHostGatewayError) else None,
    }]
    assert "private message" not in json.dumps(metadata)


def test_same_handler_unrepresentable_code_uses_fixed_fixture_failure(worker_module, tmp_path):
    error = SidecarHostGatewayError("not a valid namespace or private material")
    frame, metadata = _failure_frame(worker_module, tmp_path, error)
    assert frame["code"] == "fixture.operation_failed"
    assert metadata == [{
        "boundary": "runtime", "stage": "migration_task_submit", "exception_kind": "SidecarHostGatewayError", "failure_code": None,
    }]
    assert "private material" not in json.dumps(metadata)


def test_fixture_bootstrap_uses_original_ingress_and_keeps_closed_guard(worker_module, tmp_path):
    gate = BootstrapEffectsGate(1)
    coordinator = RunCoordinator(
        generation=1, config=HubRuntimeConfig(worker_threads=1, input_queue_size=8),
        repository=InMemoryRunRepository(), processor=SimpleNamespace(),
        confirmation_policy=SameActorConfirmationPolicy(), publish_response=lambda *_args, **_kwargs: None,
        effects_gate=gate,
    )
    runtime = object.__new__(worker_module.MigrationRuntime)
    runtime.gate, runtime.coordinator = gate, coordinator
    coordinator.start()
    try:
        with pytest.raises(HubRuntimeError) as closed:
            coordinator.enable_ingress()
        assert closed.value.code == HUB_RUNTIME_NOT_RUNNING
        gate.grant("1" * 64)
        coordinator.activate_effects()
        assert gate.snapshot().state == "open"
        with pytest.raises(HubRuntimeError) as failure:
            coordinator.submit(message_event("pure-closed-ingress"))
        assert failure.value.code == HUB_RUNTIME_NOT_RUNNING
        frame, metadata = _failure_frame(worker_module, tmp_path, failure.value)
        assert frame["code"] == "fixture.operation_failed"
        assert metadata == [{
            "boundary": "runtime", "stage": "migration_task_submit", "exception_kind": "HubRuntimeError", "failure_code": None,
        }]
        runtime.grant_bootstrap_effects("1" * 64)
        assert coordinator._accepting is True
    finally:
        coordinator.stop(graceful_timeout_seconds=1)
