from __future__ import annotations

import hashlib
import threading
from types import SimpleNamespace

import pytest

from core.beichen_hub.agent.runner import _trusted_desktop_capture_scope
from core.beichen_hub.capabilities.outbound import _trusted_host_scope
from core.beichen_hub.contracts import HubRunStatus
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import (
    CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION,
    CONNECTOR_INGRESS_HOST_INSTALL_OPERATION,
    SidecarApplicationRuntime,
    _SidecarYichenHostBridge,
    _validate_native_trusted_host_scope,
)
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError, SidecarRequest
from core.beichen_hub.xingshi_boundary_pending import (
    DESKTOP_HISTORY_WORKSPACE, task_boundary_history_session,
)
from core.beichen_hub.xingshi_notice_policy import (
    XINGSHI_NOTICE_OPERATION, XingshiNotice, build_xingshi_notice_event,
    is_trusted_xingshi_notice, is_trusted_xingshi_task_boundary,
)

from .test_sidecar_application import (
    CaptureResponder, _TrustedActivityHostGateway, _pin_test_primary_chat, resource_fixture,
)
from .test_xingshi_task_boundary import boundary_notice, trusted_boundary_event


def internal_notice_scope(event):
    notice = event.payload.data["notice"]
    return {
        "scope_kind": "xingshi_notice",
        "owner_id": notice["actor_id"], "workspace_id": notice["workspace_id"],
        "event_id": event.event_id, "identity_epoch": 3, "worker_generation": 7,
    }


@pytest.mark.parametrize("phase", ["start", "end"])
def test_internal_notice_scope_is_canonical_and_cannot_become_desktop_authority(phase):
    event = build_xingshi_notice_event(boundary_notice(phase))
    scope = internal_notice_scope(event)
    trusted = _SidecarYichenHostBridge._event_with_connector_host_scope(event, {"host_scope": scope})
    assert is_trusted_xingshi_task_boundary(trusted)
    assert trusted.reply_target is None and trusted.actor.kind == "service"
    assert _trusted_desktop_capture_scope(scope) is None
    assert _trusted_host_scope(SimpleNamespace(source=trusted.source)) is None
    with pytest.raises(ValueError, match="beichen.conversation_host_scope_invalid"):
        _validate_native_trusted_host_scope(scope, actor_id="owner", workspace_id="workspace", session_id="desktop")
    assert not is_trusted_xingshi_task_boundary(event)
    # Only the host response supplies proof; supplied event metadata is removed.
    stripped = _SidecarYichenHostBridge._event_with_connector_host_scope(trusted, {})
    assert "beichen_trusted_host_scope" not in stripped.source.metadata
    assert not is_trusted_xingshi_task_boundary(stripped)


@pytest.mark.parametrize("field,value", [
    ("scope_kind", "desktop"), ("owner_id", "other-owner"),
    ("workspace_id", "other-workspace"), ("event_id", "evt_another"),
    ("identity_epoch", 0), ("identity_epoch", True), ("worker_generation", 0),
    ("worker_generation", True), ("principal_id", "invented-principal"),
    ("desktop_session_id", "invented-session"),
])
def test_internal_notice_scope_rejects_mismatched_or_expanded_proofs(field, value):
    event = build_xingshi_notice_event(boundary_notice())
    scope = {**internal_notice_scope(event), field: value}
    with pytest.raises(SidecarHostGatewayError, match="sidecar.host_gateway_context_invalid"):
        _SidecarYichenHostBridge._event_with_connector_host_scope(event, {"host_scope": scope})
    forged = event.model_copy(update={"source": event.source.model_copy(update={
        "metadata": {**event.source.metadata, "beichen_trusted_host_scope": scope},
    })})
    assert not is_trusted_xingshi_notice(forged)


@pytest.mark.parametrize("source_updates", [
    {"adapter": "external"}, {"instance_id": "external"}, {"module_id": "external"},
])
def test_internal_notice_scope_cannot_relabel_external_sources(source_updates):
    event = build_xingshi_notice_event(boundary_notice())
    forged = event.model_copy(update={"source": event.source.model_copy(update=source_updates)})
    with pytest.raises(SidecarHostGatewayError, match="sidecar.host_gateway_context_invalid"):
        _SidecarYichenHostBridge._event_with_connector_host_scope(forged, {"host_scope": internal_notice_scope(event)})


@pytest.mark.parametrize("field", ["actor", "session", "source_identity"])
def test_internal_notice_scope_requires_the_exact_internal_actor_session_and_source_identity(field):
    event = build_xingshi_notice_event(boundary_notice())
    if field == "actor":
        forged = event.model_copy(update={"actor": event.actor.model_copy(update={"external_id": "other-service"})})
    elif field == "session":
        forged = event.model_copy(update={"session": event.session.model_copy(update={"session_id": "xingshi-notice:owner:other-workspace"})})
    else:
        forged = event.model_copy(update={"source": event.source.model_copy(update={"metadata": {
            **event.source.metadata, "owner_id": "other-owner",
        }})})
    with pytest.raises(SidecarHostGatewayError, match="sidecar.host_gateway_context_invalid"):
        _SidecarYichenHostBridge._event_with_connector_host_scope(forged, {"host_scope": internal_notice_scope(event)})


def test_existing_desktop_boundary_scope_and_frozen_payload_remain_replayable():
    event = trusted_boundary_event(boundary_notice())
    replay = _SidecarYichenHostBridge._event_with_connector_host_scope(event, {
        "host_scope": event.source.metadata["beichen_trusted_host_scope"],
    })
    assert is_trusted_xingshi_task_boundary(replay)
    assert replay.payload == event.payload


def native_scope_bridge_notices(owner_id: str, workspace_id: str) -> list[dict]:
    notices = []
    for phase in ("start", "end"):
        payload = boundary_notice(phase, task_kind="daily_cognition_and_temporary_knowledge").model_dump(mode="json")
        payload.update(actor_id=owner_id, workspace_id=workspace_id)
        identity = "\0".join((payload["kind"], owner_id, workspace_id, payload["source_id"]))
        payload["notice_id"] = hashlib.sha256(identity.encode()).hexdigest()
        notice = XingshiNotice.model_validate(payload)
        event = build_xingshi_notice_event(notice)
        notices.append({"notice": payload, "issue_payload": {
            "event_id": event.event_id, "source_adapter": event.source.adapter,
            "source_instance_id": event.source.instance_id, "actor_external_id": event.actor.external_id,
            "session_id": event.session.session_id,
        }})
    return notices


def accept_native_scope_bridge_notices(tmp_path, deliveries: list[dict]) -> dict:
    roots = SidecarRoots.resolve(str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources")))
    _pin_test_primary_chat(roots)
    finished = threading.Event()
    issued = {item["issue_payload"]["event_id"]: item for item in deliveries}
    bound = {}
    model_calls = []

    class Gateway(_TrustedActivityHostGateway):
        def request(self, **values):
            operation, payload = values["operation"], values["payload"]
            if operation == CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION:
                delivery = issued[payload["event_id"]]
                assert payload == delivery["issue_payload"]
                return delivery["issued"]
            if operation == CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION:
                delivery = issued[payload["event_id"]]
                assert payload["authority_token"] == delivery["issued"]["authority_token"]
                bound[payload["run_id"]] = payload["event_id"]
                return {"bound": True}
            if operation == CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION:
                if payload["run_id"] is not None:
                    assert payload["run_id"] in bound
                    finished.set()
                return {"released": True}
            return super().request(**values)

    sidecar = SidecarApplicationRuntime(roots)
    sidecar.start(host_gateway=Gateway())
    try:
        application = sidecar.application
        adapter = application.llm_core_runtime.manager._adapters["local_test"]
        def forbid_model(request, **kwargs):
            model_calls.append(request)
            raise AssertionError("an internal task notice must not call a model")
        adapter.execute = forbid_model
        installed = CaptureResponder()
        sidecar.handle(SidecarRequest(request_id="notice-scope-install", operation=CONNECTOR_INGRESS_HOST_INSTALL_OPERATION,
            trace={}, payload={"parent_request_id": "notice-scope-parent"}, max_output_bytes=4096), installed, threading.Event())
        assert installed.failure is None
        kinds = []
        for index, delivery in enumerate(deliveries):
            finished.clear()
            responder = CaptureResponder()
            sidecar.handle(SidecarRequest(request_id=f"notice-scope-{index}", operation=XINGSHI_NOTICE_OPERATION,
                trace={}, payload=delivery["notice"], max_output_bytes=4096), responder, threading.Event())
            assert responder.failure is None, responder.failure
            assert responder.result["accepted"] is True
            assert finished.wait(10), "silent notice run must finish without a model"
            record = application.runtime.get_run_record(responder.result["notification_run_id"])
            assert record.state.status == HubRunStatus.COMPLETED
            assert record.state.current_invocation_id is None
            assert is_trusted_xingshi_task_boundary(record.root_event)
            assert record.root_event.source.metadata["beichen_trusted_host_scope"] == delivery["issued"]["host_scope"]
            kinds.append(delivery["notice"]["kind"])
        owner, workspace = deliveries[0]["notice"]["actor_id"], deliveries[0]["notice"]["workspace_id"]
        history = sidecar.conversation_history.list_messages(workspace_id=DESKTOP_HISTORY_WORKSPACE,
            actor_id=owner, session_id=task_boundary_history_session(owner, workspace))
        assert [item["role"] for item in history["messages"]] == ["system", "system"]
        pending = application.task_boundary_pending.pending_fragments(owner, workspace, max_fragments=8, max_characters=32_768)
        assert len(pending) == 2 and model_calls == []
        return {"accepted_kinds": kinds, "history_count": len(history["messages"]),
            "pending_count": len(pending), "model_call_count": len(model_calls)}
    finally:
        sidecar.stop()


def test_internal_cognition_start_and_end_are_accepted_before_first_chat(tmp_path):
    deliveries = native_scope_bridge_notices("owner", "workspace")
    for index, item in enumerate(deliveries):
        event = build_xingshi_notice_event(XingshiNotice.model_validate(item["notice"]))
        item["issued"] = {"authority_token": f"native-notice-{index}", "expires_in_seconds": 30,
            "host_scope": internal_notice_scope(event)}
    result = accept_native_scope_bridge_notices(tmp_path, deliveries)
    assert result["accepted_kinds"] == ["task_boundary_start", "task_boundary_end"]
