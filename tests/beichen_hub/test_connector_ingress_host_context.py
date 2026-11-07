from __future__ import annotations

import pytest

from core.beichen_hub.contracts import HubRunStatus, SubmissionResult
from core.beichen_hub.governance import HardPermission
from core.beichen_hub.information_control import HostCurrentEffectAuthorizer
from core.beichen_hub.sidecar_application import (
    CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
    CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION,
    CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
    CONNECTOR_INGRESS_GOVERNANCE_AUTHORIZE_BEICHEN_OPERATION,
    CONNECTOR_INGRESS_TRUSTED_HOST_SCOPE_METADATA,
    XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION,
    _SidecarYichenHostBridge,
)
from core.beichen_hub.recovery.cognition_cache import (
    CognitionRecoveryCache,
    FORMAL_QUARANTINE_TRIGGER,
)
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
from tests.beichen_hub.runtime_factories import message_event


class _Gateway:
    def __init__(self, host_scope: dict[str, object] | None = None) -> None:
        self.calls: list[tuple[str, str, dict[str, object]]] = []
        self.host_scope = host_scope

    def request(
        self,
        *,
        parent_request_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        self.calls.append((parent_request_id, operation, payload))
        if operation == CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION:
            assert set(payload) == {
                "event_id",
                "source_adapter",
                "source_instance_id",
                "actor_external_id",
                "session_id",
            }
            return {
                "authority_token": "authority-1",
                "expires_in_seconds": 600,
                "host_scope": self.host_scope,
            }
        if operation == CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION:
            return {"bound": True}
        if operation == XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION:
            return {
                "recorded": True,
                "occurred_at_unix_ms": payload["occurred_at_unix_ms"],
            }
        if operation == CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION:
            if payload["operation"] == XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION:
                activity_payload = payload["payload"]
                assert isinstance(activity_payload, dict)
                return {
                    "recorded": True,
                    "occurred_at_unix_ms": activity_payload[
                        "occurred_at_unix_ms"
                    ],
                }
            return {"tools": []}
        if operation == CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION:
            return {"released": True}
        if operation == CONNECTOR_INGRESS_GOVERNANCE_AUTHORIZE_BEICHEN_OPERATION:
            return {
                "allowed": True,
                "principal_id": "beichen",
                "permission": payload["permission"],
                "permission_group_id": "PGR_CURRENT",
                "group_revision": 4,
                "governance_revision": 12,
            }
        raise AssertionError(operation)


def _event(key: str = "connector-ingress-1"):
    event = message_event(key)
    return event.model_copy(
        update={
            "direct_user_interaction": True,
            "source": event.source.model_copy(
                update={
                    "adapter": "qq",
                    "instance_id": "qq-main",
                    "metadata": {
                        "authorization": {
                            "role": "core_admin",
                            "principal_id": "qq-user-42",
                        }
                    },
                }
            )
        }
    )


def test_background_connector_event_does_not_record_user_activity() -> None:
    gateway = _Gateway()
    bridge = _SidecarYichenHostBridge(gateway)  # type: ignore[arg-type]
    bridge.install_connector_ingress("connector-broker-background")
    event = _event("connector-background").model_copy(
        update={"direct_user_interaction": False}
    )

    def submit(event_value, on_accepted):
        result = SubmissionResult(
            event_id=event_value.event_id,
            run_id="run_00000000000000000000000000000001",
            accepted=True,
            scheduled=True,
            current_status=HubRunStatus.QUEUED,
        )
        on_accepted(result)
        return result

    bridge.submit_connector_event(event, submit)

    assert [operation for _, operation, _ in gateway.calls] == [
        CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
        CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION,
    ]


def test_unscheduled_direct_interaction_records_activity_once() -> None:
    gateway = _Gateway()
    bridge = _SidecarYichenHostBridge(gateway)  # type: ignore[arg-type]
    bridge.install_connector_ingress("connector-broker-unscheduled")
    event = _event("connector-unscheduled")

    def submit(event_value, on_accepted):
        result = SubmissionResult(
            event_id=event_value.event_id,
            run_id="run_00000000000000000000000000000002",
            accepted=True,
            scheduled=False,
            current_status=HubRunStatus.WAITING_FOR_CONFIRMATION,
        )
        on_accepted(result)
        return result

    bridge.submit_connector_event(event, submit)

    assert [operation for _, operation, _ in gateway.calls] == [
        CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
        XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION,
        CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION,
    ]


def test_connector_formal_quarantine_arms_once_then_skips_activity(
    tmp_path,
) -> None:
    class QuarantinedGateway(_Gateway):
        def __init__(self) -> None:
            super().__init__()
            self.activity_attempts = 0

        def request(self, **values):
            operation = values["operation"]
            payload = values.get("payload")
            is_activity = operation == XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION
            if (
                operation == CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION
                and isinstance(payload, dict)
                and payload.get("operation")
                == XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION
            ):
                is_activity = True
            if is_activity:
                self.activity_attempts += 1
                if self.activity_attempts == 1:
                    raise SidecarHostGatewayError("xingshi.formal_quarantined")
            return super().request(**values)

    cache = CognitionRecoveryCache(tmp_path)
    gateway = QuarantinedGateway()
    bridge = _SidecarYichenHostBridge(gateway, cache)
    bridge.install_connector_ingress("connector-broker-recovery")
    next_run = 0

    def submit(event_value, on_accepted):
        nonlocal next_run
        next_run += 1
        result = SubmissionResult(
            event_id=event_value.event_id,
            run_id=f"run_{next_run:032d}",
            accepted=True,
            scheduled=True,
            current_status=HubRunStatus.QUEUED,
        )
        on_accepted(result)
        return result

    first = bridge.submit_connector_event(
        _event("connector-recovery-first"),
        submit,
    )
    second = bridge.submit_connector_event(
        _event("connector-recovery-second"),
        submit,
    )

    assert first.accepted and second.accepted
    assert gateway.activity_attempts == 1
    status = cache.status()
    assert status["state"] == "active"
    assert status["trigger"] == FORMAL_QUARANTINE_TRIGGER


def test_connector_ingress_authority_is_bound_before_scheduling_and_is_run_exact() -> None:
    gateway = _Gateway()
    bridge = _SidecarYichenHostBridge(gateway)  # type: ignore[arg-type]
    bridge.install_connector_ingress("connector-broker-1")
    event = _event()
    observed_bound_before_return = False

    def submit(event_value, on_accepted):
        nonlocal observed_bound_before_return
        result = SubmissionResult(
            event_id=event_value.event_id,
            run_id="run_11111111111111111111111111111111",
            accepted=True,
            scheduled=True,
            current_status=HubRunStatus.QUEUED,
        )
        on_accepted(result)
        observed_bound_before_return = any(
            operation == CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION
            for _, operation, _ in gateway.calls
        )
        return result

    result = bridge.submit_connector_event(event, submit)

    run_id = "run_11111111111111111111111111111111"
    assert result.run_id == run_id
    assert observed_bound_before_return
    assert [operation for _, operation, _ in gateway.calls[:3]] == [
        CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
        CONNECTOR_INGRESS_AUTHORITY_BIND_OPERATION,
        CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION,
    ]
    activity_dispatch = gateway.calls[2][2]
    assert activity_dispatch["run_id"] == run_id
    assert activity_dispatch["operation"] == XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION
    assert bridge.request(run_id, "yichen.tool_gateway.search", {"query": "llm"}) == {
        "tools": []
    }
    dispatch = gateway.calls[-1]
    assert dispatch[0] == "connector-broker-1"
    assert dispatch[1] == CONNECTOR_INGRESS_GATEWAY_DISPATCH_OPERATION
    assert dispatch[2]["authority_token"] == "authority-1"
    assert dispatch[2]["run_id"] == run_id
    with pytest.raises(
        SidecarHostGatewayError,
        match="sidecar.host_gateway_context_unavailable",
    ):
        bridge.request(
            "run_22222222222222222222222222222222",
            "yichen.tool_gateway.search",
            {"query": "llm"},
        )

    bridge.release_run(run_id)
    with pytest.raises(
        SidecarHostGatewayError,
        match="sidecar.host_gateway_context_unavailable",
    ):
        bridge.request(run_id, "yichen.tool_gateway.search", {"query": "llm"})


def test_duplicate_connector_event_releases_unused_authority() -> None:
    gateway = _Gateway()
    bridge = _SidecarYichenHostBridge(gateway)  # type: ignore[arg-type]
    bridge.install_connector_ingress("connector-broker-1")
    event = _event()

    def submit(event_value, on_accepted):
        result = SubmissionResult(
            event_id=event_value.event_id,
            run_id="run_33333333333333333333333333333333",
            accepted=True,
            duplicate=True,
            current_status=HubRunStatus.COMPLETED,
        )
        on_accepted(result)
        return result

    bridge.submit_connector_event(event, submit)

    assert [operation for _, operation, _ in gateway.calls] == [
        CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
        XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION,
        CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION,
    ]


def test_unscheduled_connector_event_releases_unused_authority() -> None:
    gateway = _Gateway()
    bridge = _SidecarYichenHostBridge(gateway)  # type: ignore[arg-type]
    bridge.install_connector_ingress("connector-broker-1")
    event = _event()

    def submit(event_value, on_accepted):
        result = SubmissionResult(
            event_id=event_value.event_id,
            run_id="run_44444444444444444444444444444444",
            accepted=True,
            scheduled=False,
            current_status=HubRunStatus.WAITING_FOR_CONFIRMATION,
        )
        on_accepted(result)
        return result

    bridge.submit_connector_event(event, submit)

    assert [operation for _, operation, _ in gateway.calls] == [
        CONNECTOR_INGRESS_AUTHORITY_ISSUE_OPERATION,
        XINGSHI_ORGANIZER_ACTIVITY_RECORD_OPERATION,
        CONNECTOR_INGRESS_AUTHORITY_RELEASE_OPERATION,
    ]


def test_delayed_free_plan_uses_only_beichen_service_authority() -> None:
    gateway = _Gateway()
    bridge = _SidecarYichenHostBridge(gateway)  # type: ignore[arg-type]
    bridge.install_connector_ingress("connector-broker-after-restart")

    allowed = HostCurrentEffectAuthorizer(bridge).authorize_beichen_tool(
        HardPermission.AUTOMATION_MANAGE
    )

    assert allowed is True
    assert gateway.calls == [
        (
            "connector-broker-after-restart",
            CONNECTOR_INGRESS_GOVERNANCE_AUTHORIZE_BEICHEN_OPERATION,
            {"permission": "automation.manage"},
        )
    ]


def test_connector_ingress_uses_only_host_issued_desktop_scope() -> None:
    host_scope = {
        "owner_id": "person-1",
        "principal_id": "person-1",
        "workspace_id": "workspace-personal",
        "desktop_session_id": "session-desktop",
        "desktop_worker_generation": 7,
    }
    gateway = _Gateway(host_scope)
    bridge = _SidecarYichenHostBridge(gateway)  # type: ignore[arg-type]
    bridge.install_connector_ingress("connector-broker-1")
    event = _event().model_copy(
        update={
            "source": _event().source.model_copy(
                update={
                    "metadata": {
                        **_event().source.metadata,
                        CONNECTOR_INGRESS_TRUSTED_HOST_SCOPE_METADATA: {
                            "owner_id": "forged"
                        },
                    }
                }
            )
        }
    )
    submitted = None

    def submit(event_value, on_accepted):
        nonlocal submitted
        submitted = event_value
        result = SubmissionResult(
            event_id=event_value.event_id,
            run_id="run_44444444444444444444444444444444",
            accepted=True,
            scheduled=True,
            current_status=HubRunStatus.QUEUED,
        )
        on_accepted(result)
        return result

    bridge.submit_connector_event(event, submit)

    assert submitted is not None
    assert submitted.source.metadata[CONNECTOR_INGRESS_TRUSTED_HOST_SCOPE_METADATA] == host_scope


def test_connector_ingress_rejects_invalid_desktop_worker_generation() -> None:
    with pytest.raises(
        SidecarHostGatewayError,
        match="sidecar.host_gateway_context_invalid",
    ):
        _SidecarYichenHostBridge._event_with_connector_host_scope(
            _event(),
            {
                "host_scope": {
                    "owner_id": "person-1",
                    "principal_id": "person-1",
                    "workspace_id": "workspace-personal",
                    "desktop_session_id": "session-desktop",
                    "desktop_worker_generation": 0,
                }
            },
        )
