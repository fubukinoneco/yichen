"""Offline admission probe: real Python owners with a bounded native-port double."""

from __future__ import annotations

from copy import deepcopy
import json
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub import BeichenHubRuntime, HubRuntimeConfig, RuntimeStateConfig, RuntimeStateService
from core.beichen_hub.framework_channel import FrameworkChannelService
from core.beichen_hub.framework_pdi import admission_ack_for
from core.beichen_hub.recovery.cognition_cache import CognitionRecoveryCache
from core.beichen_hub.recovery.self_repair import SelfRepairDispatcher
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.sidecar_application import (
    CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION,
    CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
    XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION,
    _SidecarYichenHostBridge,
    _record_host_gateway_failure,
)
from core.beichen_hub.sidecar_protocol import SidecarHostGateway, SidecarHostGatewayError
from core.beichen_hub.xingshi_graph.config import XingshiConfig
from core.beichen_hub.xingshi_graph.recorder import XingshiRecorder

from .test_framework_channel import pdi_receiver_fixture
from .test_framework_pdi import pdi_message


class _NoModelProcessor:
    calls = 0

    def process(self, _context):
        self.calls += 1
        raise AssertionError("the admission probe must not execute a model or processor")


class _NativePortLoopback:
    """Exercise the real host gateway while replacing only native host effects."""

    def __init__(self, gateway, receiver, failure):
        self.gateway = gateway
        self.receiver = receiver
        self.failure = failure
        self.operations = []
        self.issue_event = None
        self.token = "5" * 32

    def write(self, frame):
        assert frame["type"] == "host_request"
        operation, payload = frame["operation"], frame["payload"]
        self.operations.append(operation)
        error = None
        if operation == CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION:
            self.issue_event = deepcopy(payload["native_pdi_admission"]["event"])
            assert "pdi_native_receiver" not in self.issue_event["source"]["metadata"]
            result = {"authority_token": self.token, "expires_in_seconds": 600,
                      "host_scope": None, "pdi_native_receiver": self.receiver}
        elif operation == CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION:
            event = deepcopy(payload["native_pdi_event"])
            assert event["source"]["metadata"].pop("pdi_native_receiver") == self.receiver
            assert event == self.issue_event
            assert payload["authority_token"] == self.token
            if self.failure == "native_bind":
                error = "beichen.connector_ingress_authority_scope_mismatch"
            result = {"bound": True}
        elif operation == CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION:
            assert payload["operation"] == XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION
            if self.failure == "activity":
                error = "xingshi.organizer_activity_record_failed"
            result = {"recorded": True,
                      "occurred_at_unix_ms": payload["payload"]["occurred_at_unix_ms"]}
        elif operation == CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION:
            result = {"released": True}
        else:
            raise AssertionError("unexpected native-port operation")
        response = {"type": "host_failure" if error else "host_result", "protocol_version": frame["protocol_version"],
                    "gateway_request_id": frame["gateway_request_id"]}
        response["code" if error else "payload"] = error if error else result
        self.gateway.resolve(response)


@pytest.mark.parametrize("failure", ["none", "native_bind", "activity"])
@pytest.mark.parametrize("route", ["local_v1", "relay_v2"])
def test_real_python_pdi_admission_boundary_without_model(tmp_path, failure, route):
    if route == "local_v1":
        receiver = pdi_receiver_fixture(host_device_id="9" * 32)
        receiver["source_workspace_id"] = receiver["host_workspace_id"]
        message = pdi_message(
            host_device_id=receiver["host_device_id"],
            source_workspace_id=receiver["source_workspace_id"],
            source_device_id=receiver["device_id"], account_id=receiver["native_principal_id"],
            conversation_kind="group", text="PDI-SUBMISSION-OFFLINE fresh synthetic input",
        ).model_dump(mode="json")
    else:
        vector = json.loads((Path(__file__).parent / "fixtures/framework_pdi_v3_native_event.json").read_text())
        receiver, message = vector["receiver"], vector["message"]
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path / "evidence")))
    cache = CognitionRecoveryCache(tmp_path / "recovery")
    gateway = SidecarHostGateway()
    native = _NativePortLoopback(gateway, receiver, failure)
    gateway.bind(native)
    bridge = _SidecarYichenHostBridge(gateway, cache)
    bridge.install_connector_ingress("offline-pdi-admission-parent")
    processor = _NoModelProcessor()
    runtime = BeichenHubRuntime(
        processor=processor, repository=state.run_repository,
        logical_work_threads=state.logical_work_threads,
        recorder=XingshiRecorder(evidence.trace_repository),
        terminal_run_observer=bridge.release_run,
        config=HubRuntimeConfig(graceful_shutdown_timeout_seconds=0),
    )
    # The whole acceptance path runs, but no worker can cross into model work.
    runtime.bind_execution_readiness(lambda _event, _run_id: False)
    runtime.configure_admission_acknowledgements(admission_ack_for)
    repair = SelfRepairDispatcher(
        cache=cache, submit_event=lambda _event: pytest.fail("unexpected repair submission"),
        find_run=state.run_repository.find_by_deduplication_key,
        get_run=state.run_repository.get,
        model_route=lambda: pytest.fail("unexpected model route lookup"),
    )
    bridge.bind_self_repair(lambda run: state.run_repository.get(run).root_event, repair.observe_tool_result)
    appearance = SimpleNamespace(model_dump=lambda: {"ai_name": "Current", "avatar_data_url": None})
    application = SimpleNamespace(
        runtime=runtime, runtime_state=state, runtime_evidence=evidence,
        persona_store=SimpleNamespace(snapshot_with_static_revision=lambda:
            (SimpleNamespace(appearance=appearance), "offline-revision")),
    )
    gateway.set_failure_observer(lambda value: _record_host_gateway_failure(application, value))
    service = FrameworkChannelService(
        application, data_root=tmp_path / "framework",
        submit_connector_event=lambda event, **scope: bridge.submit_connector_event(
            event, runtime.submit_event_with_acceptance, **scope),
    )
    service.settings.update({"expected_revision": 0, "group_require_trigger": True,
                             "group_regex_triggers": ["^PDI-SUBMISSION-OFFLINE"],
                             "join_connected_servers": True})
    state.start()
    evidence.start()
    runtime.start()
    caught = None
    try:
        try:
            reply = service.handle("framework.pdi.message.submit", {
                "message": message, "native_proof_ref": native.token,
            })
            assert reply["accepted"] is True
        except SidecarHostGatewayError as error:
            caught = {"exception_type": type(error).__name__, "error_code": error.code}
        runs = state._database.read_all("SELECT run_id, status FROM runs")
        assert len(runs) == 1
        run_id = runs[0]["run_id"]
        thread = state.logical_work_threads.thread_for_run(run_id)
        names = [row["name"] for row in evidence.trace_database.read_all(
            "SELECT name FROM trace_records ORDER BY row_number")]
        assert thread.creation_pending is True
        assert processor.calls == 0
        assert "inbound.event.received" in names
        assert ("inbound.event.submitted" in names) is (failure == "none")
        assert runs[0]["status"] == ("queued" if failure == "none" else "cancelled")
        assert (caught is None) is (failure == "none")
        print(json.dumps({"route": route, "failure": failure, "exception": caught, "run_status": runs[0]["status"],
            "trace_names": names, "logical_thread_status": thread.status.value,
            "creation_pending": thread.creation_pending, "processor_calls": processor.calls,
            "host_operations": native.operations,
            "native_effects_are_test_doubles": True}, sort_keys=True))
    finally:
        runtime.stop()
        gateway.close()
        evidence.stop()
        state.stop()
