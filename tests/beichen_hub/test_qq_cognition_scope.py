from __future__ import annotations

import pytest

from core.beichen_hub.connectors.napcat import NapCatQQConnector
from core.beichen_hub.contracts import HubRunStatus, SubmissionResult
from core.beichen_hub.information_control.adapters import LegacyInboundEventAdapter
from core.beichen_hub.sidecar_application import _SidecarYichenHostBridge


@pytest.mark.parametrize("group", [False, True])
def test_qq_authority_pins_formal_channel_path_before_context_requests(group: bool) -> None:
    connector = NapCatQQConnector()
    raw = {
        "post_type": "message", "message_type": "group" if group else "private",
        "message_id": 42, "time": 1793598820, "user_id": 20002, "self_id": 30003,
        "message": [{"type": "text", "data": {"text": "status"}}],
    }
    if group:
        raw["group_id"] = 10001
    event = connector.bridge.to_inbound_event(connector.information_from_onebot_event(raw))
    calls = []

    class Gateway:
        def request(self, **values):
            calls.append(values)
            if values["operation"].endswith("authority_issue"):
                return {"authority_token": "a" * 32, "expires_in_seconds": 30, "host_scope": None}
            if values["operation"].endswith("authority_bind"):
                return {"bound": True}
            raise AssertionError(values["operation"])

    bridge = _SidecarYichenHostBridge(Gateway())
    bridge.install_connector_ingress("connector-parent")
    accepted = SubmissionResult(event_id=event.event_id, run_id="run_" + "b" * 32,
        accepted=True, scheduled=True, current_status=HubRunStatus.RUNNING)

    def submit(trusted, bind):
        assert trusted.source == event.source
        bind(accepted)
        return accepted

    assert bridge.submit_connector_event(event, submit, record_activity=False) == accepted
    issued = calls[0]["payload"]
    normalized = LegacyInboundEventAdapter().channel_path(event)
    assert issued["cognition_channel_path"] == normalized.model_dump(mode="json") == {
        "ingress_domain": "external_channel", "stable_endpoint": "qq:30003",
        "activity_scope": "group:10001" if group else "direct:20002",
    }
    assert issued["source_adapter"] == "napcat.qq.main"
    assert issued["session_id"] == ("qq:group:10001" if group else "qq:private:20002")
    assert issued["actor_external_id"] == "20002"
    assert calls[1]["payload"]["run_id"] == str(accepted.run_id)


def test_qq_identity_path_survives_runtime_recreation_but_separates_accounts_and_groups() -> None:
    def path(instance, receiver=30003, group=False):
        connector = NapCatQQConnector(runtime_instance_id=instance)
        raw = {"post_type": "message", "message_type": "group" if group else "private",
            "message_id": 42, "time": 1793598820, "user_id": 20002, "self_id": receiver,
            "message": [{"type": "text", "data": {"text": "status"}}]}
        if group:
            raw["group_id"] = 20002
        event = connector.bridge.to_inbound_event(connector.information_from_onebot_event(raw))
        return LegacyInboundEventAdapter().channel_path(event)

    original = path("installation-before-upgrade")
    assert original == path("installation-after-upgrade")
    assert original == path("installation-after-restart")
    assert original != path("installation-after-upgrade", receiver=40004)
    assert original != path("installation-after-upgrade", group=True)
