from __future__ import annotations

import json
import threading
import time
from pathlib import Path
from uuid import uuid4

import pytest

from core.beichen_hub.bootstrap import (
    BeginLoadCommand,
    BootstrapContractError,
    BootstrapOwnerBinding,
    DataRootMarkerVerifier,
    GrantEffectsCommand,
    WorkerRuntimeController,
)
from core.beichen_hub.sequence_protocol.external_contract import (
    MEDIA_PLAN_ID,
    SequenceDiscover,
    SequenceLookup,
    SequenceSubmit,
)
from core.beichen_hub.sidecar import SidecarRoots, _supervised_reserved_operations
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.beichen_hub.sidecar_protocol import SidecarHostGateway, SidecarRequest

from .test_external_sequence_owner import _scope
from .test_sidecar_application import CaptureResponder, resource_fixture


@pytest.mark.parametrize("cognition_fails", [False, True])
def test_original_shared_owner_runs_after_grant_before_any_cognition_recovery(
    tmp_path: Path, monkeypatch, cognition_fails: bool,
) -> None:
    data = tmp_path / "data"
    data.mkdir()
    roles = data / "runtime_state/beichen_hub/native_frontend.json"
    roles.parent.mkdir(parents=True)
    roles.write_text('{"roles":{"primary_chat":null}}', encoding="ascii")
    roots = SidecarRoots.resolve(str(data), str(resource_fixture(tmp_path / "resources")))
    roots = roots.with_channel_permit_root(str(tmp_path / "permits"))
    marker_name = ".yichen-generation.v1"
    (data / marker_name).write_text(json.dumps({
        "schema_version": 1, "owner_digest": "a" * 64, "generation_id": "data-generation",
        "generation_kind": "protected_normal", "origin_role": "candidate", "origin_transaction_id": "transaction",
    }), encoding="ascii")
    runtime = SidecarApplicationRuntime(roots)
    controller = WorkerRuntimeController(worker_mode="normal", runtime_factory=lambda: runtime,
        marker_verifier=DataRootMarkerVerifier(data, marker_name=marker_name, generation_field="generation_id"))
    controller.mark_core_ready(SidecarHostGateway())
    reserved, _ = _supervised_reserved_operations(controller, worker_mode="normal", repair_control_operation=None)

    def request(handler, operation, prefix, payload):
        answer = CaptureResponder()
        wire = SidecarRequest(prefix + uuid4().hex, operation, {}, payload, 4096)
        handler(wire, answer, threading.Event())
        return answer

    def sequence(action, payload):
        return request(controller.handle_workbench_sequence, f"host.workbench.sequence.{action}",
                       "private-workbench-sequence-", payload).result

    def channel(prefix="private-beichen-channel-fence-"):
        return request(reserved["beichen.channels.fence"], "beichen.channels.fence", prefix, {})

    offers = SequenceDiscover(scope=_scope()).model_dump(mode="json")
    assert sequence("discover", offers) == {"state": "unavailable"}
    with pytest.raises(BootstrapContractError, match="beichen.data_root_marker_generation_mismatch"):
        controller.accept_control(BeginLoadCommand(BootstrapOwnerBinding(7, "different-data"), "a" * 64))
    controller.accept_control(BeginLoadCommand(BootstrapOwnerBinding(7, "data-generation"), "a" * 64))
    controller._loader.join(timeout=15)
    assert controller.health_snapshot()["runtime_state"] == "awaiting_grant", controller.health_snapshot()
    assert controller.health_snapshot()["shared_services_ready"] is False
    assert channel().failure == ("beichen.channels.configuration_unavailable", True)
    assert sequence("discover", offers) == {"state": "unavailable"}
    with pytest.raises(BootstrapContractError, match="beichen.bootstrap_binding_mismatch"):
        controller.accept_control(GrantEffectsCommand(8, "b" * 64))

    app = runtime.application
    assert app is not None
    assert app.model_role_settings.runnable_binding("primary_chat") is None
    assert runtime.frontend is None and runtime.conversation_history is None
    assert app.runtime._coordinator is None
    assert app.runtime_state._database.started and not app.runtime_state._started
    assert app.runtime.generation == 0
    assert app.capability_registry.health()["status"] == "healthy"
    assert app.sequence_runtime.health()["status"] == "healthy"
    assert app.llm_gateway.health()["accepting"] is False

    ready, continue_cognition = threading.Event(), threading.Event()
    original = runtime._activate_cognition
    recovery = app.runtime_state.run_repository.recover_runnable
    recovery_calls = []

    def observe_recovery():
        recovery_calls.append(True)
        return recovery()

    def pause_cognition(receipt):
        ready.set()
        assert continue_cognition.wait(timeout=15)
        if cognition_fails:
            raise OSError("fixture cognition startup fault")
        original(receipt)

    monkeypatch.setattr(runtime, "_activate_cognition", pause_cognition)
    monkeypatch.setattr(app.runtime_state.run_repository, "recover_runnable", observe_recovery)
    try:
        controller.accept_control(GrantEffectsCommand(7, "b" * 64))
        assert ready.wait(timeout=15)
        shared = controller.health_snapshot()
        assert shared["runtime_state"] == "activating" and shared["shared_services_ready"] is True
        assert shared["effects_gate_state"] == "open"
        assert channel("ordinary-").failure == ("beichen.channels.request_invalid", False)
        assert channel().result["catalog_revision"] > 0
        assert request(controller.handle, "conversation.submit", "ordinary-", {}).failure == ("beichen.initializing", True)
        assert app.runtime._coordinator is None and not app.runtime_state._started
        assert not recovery_calls

        discovery = sequence("discover", offers)
        exported = next(item for item in discovery["exports"] if item["protocol_id"] == MEDIA_PLAN_ID)
        submit = SequenceSubmit.model_validate({"scope": _scope(), "call_id": uuid4().hex,
            "attempt_ref": "attempt-workbench", "controller_request_sha256": "c" * 64,
            "grant_id": discovery["grant_id"], "pin": exported["pin"], "protocol_id": MEDIA_PLAN_ID,
            "arguments": {"purpose": "audio_brief"}})
        assert sequence("submit", submit.model_dump(mode="json"))["state"] == "accepted"
        lookup = submit.model_dump(mode="json", include=set(SequenceLookup.model_fields))
        limit = time.monotonic() + 5
        while (result := sequence("read", lookup))["state"] in {"accepted", "running"} and time.monotonic() < limit:
            time.sleep(0.01)
        assert result["state"] == "completed" and result["output"]["purpose"] == "audio_brief"
        journal = app.sequence_runtime.invocation_journal
        invocation = "inv_" + submit.call_id
        receipt = journal.read(invocation)
        assert json.loads(receipt["caller_binding_json"])["kind"] == "workbench_external_sequence"
        assert app.runtime_state.run_repository.status_counts() == {k: 0 for k in app.runtime_state.run_repository.status_counts()}

        continue_cognition.set()
        controller._activator.join(timeout=15)
        assert not controller._activator.is_alive()
        final = controller.health_snapshot()
        assert journal.read(invocation) == receipt
        if cognition_fails:
            assert final["runtime_state"] == "start_failed", final
            assert final["shared_services_ready"] is False and final["effects_gate_state"] == "cancelled"
            assert not recovery_calls and runtime.application is None
            assert sequence("discover", offers) == {"state": "unavailable"}
        else:
            assert final["runtime_state"] == "ready", final
            assert final["shared_services_ready"] is True
            assert runtime.application is app and app.runtime.generation == 1
            assert app.runtime.health().accepting_events is True and recovery_calls == [True]
            assert sequence("read", lookup) == result
    finally:
        continue_cognition.set()
        controller.stop()
    assert controller.health_snapshot()["shared_services_ready"] is False
    assert sequence("discover", offers) == {"state": "unavailable"}
