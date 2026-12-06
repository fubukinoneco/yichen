from __future__ import annotations

import threading
from typing import Any

import pytest

from core.beichen_hub.bootstrap_contracts import (
    BootstrapEffectsGate,
    BootstrapProgressSink,
)
from core.beichen_hub.recovery import REPAIR_ALLOWED_OPERATIONS, RepairRuntime
from core.beichen_hub.sidecar_protocol import SidecarHostGateway, SidecarRequest


class _ChannelPort:
    def __init__(self) -> None:
        self.started = 0
        self.stopped = 0
        self.handled = 0
        self.last_request: SidecarRequest | None = None

    def start(self) -> None:
        self.started += 1

    def bind_host_gateway(self, gateway) -> None:
        self.gateway = gateway

    def stop(self) -> None:
        self.stopped += 1

    def handle(self, request: Any, responder: Any, _cancelled: Any) -> None:
        self.handled += 1
        self.last_request = request
        responder.complete({"repair": "ok"})


class _Responder:
    def __init__(self) -> None:
        self.result: dict[str, object] | None = None
        self.failure: tuple[str, bool] | None = None

    def complete(self, payload: dict[str, object]) -> None:
        self.result = payload

    def fail(self, code: str, *, retryable: bool = False) -> None:
        self.failure = (code, retryable)


def _request(
    operation: str,
    payload: dict[str, object] | None = None,
) -> SidecarRequest:
    return SidecarRequest(
        "repair-01",
        operation,
        {},
        payload
        or {
            "text": "请检查当前修复状态",
            "session_id": "session-01",
            "actor_id": "person-01",
            "actor_name": "Owner",
            "workspace_id": "workspace-01",
            "activity_context": {},
            "attachments": [],
            "speech_input": False,
            "speech_output": False,
            "speech_voice_id": None,
        },
        4096,
    )


def test_repair_runtime_prepares_closed_and_starts_channel_only_after_grant() -> None:
    channel = _ChannelPort()
    runtime = RepairRuntime(channel_port=channel)
    gate = BootstrapEffectsGate(3)
    runtime.bind_bootstrap_contracts(gate, BootstrapProgressSink())

    runtime.start(None)
    assert channel.started == 0
    gate.require_closed()

    runtime.grant_bootstrap_effects("a" * 64)
    assert channel.started == 1
    gate.require_open()

    responder = _Responder()
    runtime.handle(
        _request("conversation.send"),
        responder,  # type: ignore[arg-type]
        threading.Event(),
    )
    assert responder.result == {"repair": "ok"}

    runtime.stop()
    assert channel.stopped == 1


def test_repair_runtime_binds_native_narrow_gateway_but_rejects_non_allowlisted_work() -> None:
    channel = _ChannelPort()
    runtime = RepairRuntime(channel_port=channel)
    gate = BootstrapEffectsGate(3)
    runtime.bind_bootstrap_contracts(gate, BootstrapProgressSink())

    gateway = SidecarHostGateway()
    runtime.start(gateway)
    assert channel.gateway is gateway
    runtime.grant_bootstrap_effects("a" * 64)
    responder = _Responder()
    runtime.handle(
        _request("xingshi.node.execute"),
        responder,  # type: ignore[arg-type]
        threading.Event(),
    )
    assert responder.failure == ("beichen.repair_mode_restricted", False)
    assert "xingshi.node.execute" not in REPAIR_ALLOWED_OPERATIONS


def test_repair_runtime_projects_the_real_normal_payload_to_text_only_fields() -> None:
    channel = _ChannelPort()
    runtime = RepairRuntime(channel_port=channel)
    gate = BootstrapEffectsGate(3)
    runtime.bind_bootstrap_contracts(gate, BootstrapProgressSink())
    runtime.start(None)
    runtime.grant_bootstrap_effects("a" * 64)

    responder = _Responder()
    runtime.handle(
        _request(
            "conversation.send",
            {
                "text": "请继续诊断正式记忆库",
                "session_id": "session-01",
                "actor_id": "person-01",
                "actor_name": "Owner",
                "workspace_id": "workspace-01",
                "activity_context": {"surface": "desktop"},
                "attachments": [],
                "speech_input": False,
                "speech_output": False,
                "speech_voice_id": None,
                "beichen_trusted_host_scope": {
                    "person_id": "person-01",
                    "workspace_id": "workspace-01",
                },
                "context_text": "must not enter isolated repair guidance",
                "context_attachments": [],
                "interaction_response": None,
            },
        ),
        responder,  # type: ignore[arg-type]
        threading.Event(),
    )

    assert responder.result == {"repair": "ok"}
    assert channel.last_request is not None
    assert channel.last_request.payload == {
        "text": "请继续诊断正式记忆库",
        "session_id": "session-01",
        "actor_id": "person-01",
        "actor_name": "Owner",
        "workspace_id": "workspace-01",
        "activity_context": {},
        "attachments": [],
        "speech_input": False,
        "speech_output": False,
        "speech_voice_id": None,
    }
