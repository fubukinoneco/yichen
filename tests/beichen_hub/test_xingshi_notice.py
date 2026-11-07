from __future__ import annotations

import hashlib
import threading
from dataclasses import replace
from types import SimpleNamespace

import pytest
from pydantic import ValidationError

from core.beichen_hub.command_router import CommandRoutingProcessor
from core.beichen_hub.contracts import HubRunStatus
from core.beichen_hub.recovery.self_repair_policy import self_repair_event_activation
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub.sidecar_application import (
    CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION,
    CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
    CONNECTOR_INGRESS_HOST_INSTALL_OPERATION,
    SidecarApplicationRuntime,
)
from core.beichen_hub.sidecar_protocol import SidecarRequest
from core.beichen_hub.xingshi_notice_policy import (
    XINGSHI_NOTICE_OPERATION,
    XingshiNotice,
    build_xingshi_notice_event,
    is_trusted_xingshi_notice,
)

from .test_self_repair_dispatch import (
    _NotebookDialogueScript,
    _scripted_final,
    _scripted_tool_call,
)
from .test_sidecar_application import (
    CaptureResponder,
    _TrustedActivityHostGateway,
    _pin_test_primary_chat,
    resource_fixture,
)
from .test_yichen_gateway_capabilities import XingshiBasicStoreBridge


def notice_payload(kind="formal_failed", **data_updates):
    source = "job-formal:9" if kind == "formal_failed" else "repair-task-1"
    identity = "\0".join((kind, "owner", "workspace", source))
    data = (
        {
            "database_workspace_id": "database-workspace",
            "formal_run_id": "formal-run",
            "queue_job_id": "job-formal",
            "queue_revision": 9,
            "queue_state": "failed",
            "task_kind": "weekly_journal",
            "period_key": "2026-W37",
            "step_id": None,
            "operation": None,
            "attempt_count": None,
            "max_attempts": None,
            "error_code": "xingshi.formal.preflight_failed",
        }
        if kind == "formal_failed"
        else {
            "schema_version": 1,
            "evidence_kind": "xingshi_basic_store_async_recovery",
            "task_id": source,
            "actor_id": "owner",
            "workspace_id": "workspace",
            "activation_id": None,
            "task_settlement": None,
            "state": "failed",
            "result": None,
            "error_code": "xingshi.formal.basic_store.recovery_interrupted",
            "effect_state": "unknown_after_host_restart",
            "recorded_at_unix_ms": 1_789_300_000_000,
        }
    )
    data.update(data_updates)
    return {
        "schema_version": 1,
        "kind": kind,
        "notice_id": hashlib.sha256(identity.encode()).hexdigest(),
        "source_id": source,
        "actor_id": "owner",
        "workspace_id": "workspace",
        "recorded_at_unix_ms": 1_789_300_000_000,
        "data": data,
    }


def test_notice_without_model_run_routes_normally_and_flags_cannot_forge_it():
    notice = XingshiNotice.model_validate(notice_payload())
    event = build_xingshi_notice_event(notice)
    assert is_trusted_xingshi_notice(event)
    assert self_repair_event_activation(event) is None
    assert not CommandRoutingProcessor._is_silent_event(
        SimpleNamespace(trigger_event=event)
    )
    assert event.execution.control_mode == "workspace"
    assert event.actor.kind == "service"
    assert event.reply_target is None
    forged = event.model_copy(
        update={"metadata": {**event.metadata, "beichen_self_repair": True}}
    )
    assert not is_trusted_xingshi_notice(forged)
    assert CommandRoutingProcessor._is_silent_event(
        SimpleNamespace(trigger_event=forged)
    )
    wrong_source = event.model_copy(
        update={"source": event.source.model_copy(update={"adapter": "external"})}
    )
    assert not is_trusted_xingshi_notice(wrong_source)


@pytest.mark.parametrize(
    "updates",
    [
        {"effect_state": "not_started"},
        {"state": "completed"},
        {"result": {"outcome": "success"}},
        {"effect_state": "unknown_other_state"},
        {"task_settlement": {"automatic_resume": True}},
        {"actor_id": "other-owner"},
    ],
)
def test_repair_notice_rejects_contradictory_or_wrong_owner_facts(updates):
    with pytest.raises(ValidationError):
        XingshiNotice.model_validate(notice_payload("repair_completed", **updates))


def test_notice_rejects_unrepresentable_time_and_accepts_explicit_not_started():
    payload = notice_payload()
    payload["recorded_at_unix_ms"] = 2**64 - 1
    with pytest.raises(ValidationError):
        XingshiNotice.model_validate(payload)
    notice = XingshiNotice.model_validate(
        notice_payload(
            "repair_completed",
            effect_state="not_started",
            error_code="xingshi.formal.basic_store.recovery_dispatch_failed",
        )
    )
    assert is_trusted_xingshi_notice(build_xingshi_notice_event(notice))


@pytest.mark.parametrize("kind", ["formal_failed", "repair_completed"])
def test_real_hub_notice_deduplicates_lost_ack_and_reaches_normal_model(
    tmp_path, monkeypatch, kind
):
    roots = SidecarRoots.resolve(
        str(tmp_path / "data"), str(resource_fixture(tmp_path / "resources"))
    )
    _pin_test_primary_chat(roots)
    finished = threading.Event()
    business = XingshiBasicStoreBridge()

    class Gateway(_TrustedActivityHostGateway):
        bound = []

        def request(self, **values):
            operation, payload = values["operation"], values["payload"]
            if operation == CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION:
                assert payload["source_adapter"] == "beichen_internal"
                assert (
                    payload["source_instance_id"]
                    == payload["actor_external_id"]
                    == "beichen.xingshi.notice"
                )
                return {
                    "authority_token": "notice-authority",
                    "expires_in_seconds": 30,
                    "host_scope": {
                        "owner_id": "owner",
                        "principal_id": "native-owner",
                        "workspace_id": "workspace",
                        "desktop_session_id": "desktop",
                        "desktop_worker_generation": 1,
                    },
                }
            if operation == CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION:
                self.bound.append(payload["run_id"])
                return {"bound": True}
            if operation == CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION:
                if payload["run_id"] is not None:
                    finished.set()
                return {"released": True}
            if operation == CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION:
                assert payload["run_id"] in self.bound
                if payload["operation"] == "xingshi.formal.basic_store.probe":
                    assert payload["authority_token"] == "notice-authority"
                    return business.request(
                        payload["run_id"], payload["operation"], payload["payload"]
                    )
                return super().request(
                    parent_request_id=values["parent_request_id"],
                    operation=payload["operation"],
                    payload=payload["payload"],
                )
            return super().request(**values)

    sidecar = SidecarApplicationRuntime(roots)
    sidecar.start(host_gateway=Gateway())
    script = _NotebookDialogueScript()
    script.replace(
        [
            _scripted_tool_call(
                "describe-probe",
                "beichen_describe_capability",
                {"name": "xingshi_basic_store_probe"},
            ),
            _scripted_tool_call("probe", "xingshi_basic_store_probe", {}),
            _scripted_final(
                "The failed chain remains terminal. Review evidence before choosing a new action."
            ),
        ]
    )
    try:
        application = sidecar.application
        adapter = application.llm_core_runtime.manager._adapters["local_test"]
        monkeypatch.setattr(
            adapter,
            "execute",
            lambda request, progress=None, resume_state=None: script.execute(request),
        )
        installed = CaptureResponder()
        sidecar.handle(
            SidecarRequest(
                request_id="notice-install",
                operation=CONNECTOR_INGRESS_HOST_INSTALL_OPERATION,
                trace={},
                payload={"parent_request_id": "notice-parent"},
                max_output_bytes=4096,
            ),
            installed,
            threading.Event(),
        )
        assert installed.failure is None
        payload = notice_payload(kind)
        if kind == "repair_completed":
            sidecar.cognition_recovery_cache.arm(
                trigger="manual_repair", incident_id="notice-test"
            )
            payload["data"]["activation_id"] = (
                sidecar.cognition_recovery_cache.status()["activation_id"]
            )
        first = CaptureResponder()
        request = SidecarRequest(
            request_id="notice-delivery-1",
            operation=XINGSHI_NOTICE_OPERATION,
            trace={},
            payload=payload,
            max_output_bytes=4096,
        )
        sidecar.handle(request, first, threading.Event())
        assert first.failure is None, first.failure
        assert first.result["accepted"] is True
        assert finished.wait(10)
        # Simulate losing the first transport response after Hub durable admission.
        second = CaptureResponder()
        sidecar.handle(
            replace(request, request_id="notice-delivery-2"), second, threading.Event()
        )
        assert second.failure is None, second.failure
        assert second.result["duplicate"] is True
        assert (
            first.result["notification_run_id"] == second.result["notification_run_id"]
        )
        record = application.runtime.get_run_record(first.result["notification_run_id"])
        assert record.state.status == HubRunStatus.COMPLETED, record.state
        assert is_trusted_xingshi_notice(record.root_event)
        assert self_repair_event_activation(record.root_event) is None
        assert len(script.requests) == 3
        assert [operation for _, operation, _ in business.calls] == [
            "xingshi.formal.basic_store.probe"
        ]
        assert record.state.current_invocation_id is not None
        if kind == "repair_completed":
            records = sidecar.cognition_recovery_cache.self_repair_records(
                payload["data"]["activation_id"]
            )
            assert any(
                row.get("notification_run_id") == first.result["notification_run_id"]
                for row in records.values()
            )
            assert sidecar.self_repair_dispatcher.dispatch(resume=True) is False
    finally:
        sidecar.stop()
