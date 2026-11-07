from __future__ import annotations

import threading
from contextlib import suppress
from typing import Protocol

from ..bootstrap_contracts import BootstrapEffectsGate, BootstrapProgressSink
from ..sidecar_protocol import SidecarHostGateway, SidecarRequest, SidecarResponder
from .repair_channel import (
    REPAIR_CHANNEL_CONTROL_OPERATION,
    RepairChannelError,
)


REPAIR_ALLOWED_OPERATIONS = frozenset(
    {
        "conversation.send",
    }
)

_REPAIR_CONVERSATION_FIELDS = (
    "text",
    "session_id",
    "actor_id",
    "actor_name",
    "workspace_id",
)

class RepairChannelPort(Protocol):
    def bind_host_gateway(self, host_gateway: SidecarHostGateway) -> None: ...

    def start(self) -> None: ...

    def stop(self) -> None: ...

    def control(self, payload: dict[str, object]) -> dict[str, object]: ...

    def handle(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
        cancelled: threading.Event,
    ) -> None: ...


class RepairRuntime:
    """Isolated runtime with only the native repair host gateway, not normal services."""

    def __init__(self, *, channel_port: RepairChannelPort | None = None) -> None:
        self._channel_port = channel_port
        self._lock = threading.Lock()
        self._prepared = False
        self._started = False
        self._effects_gate: BootstrapEffectsGate | None = None
        self._progress: BootstrapProgressSink | None = None

    def bind_bootstrap_contracts(
        self,
        effects_gate: BootstrapEffectsGate,
        progress: BootstrapProgressSink,
    ) -> None:
        effects_gate.require_closed()
        with self._lock:
            if self._started or self._effects_gate is not None:
                raise RuntimeError("beichen.bootstrap_contracts_already_bound")
            self._effects_gate = effects_gate
            self._progress = progress
        progress.advance("bootstrap.repair_bound", component="RepairRuntime")

    def start(self, host_gateway: SidecarHostGateway | None = None) -> None:
        with self._lock:
            if self._prepared or self._started:
                raise RuntimeError("beichen.repair_runtime_already_started")
            effects_gate = self._effects_gate
            progress = self._progress
        if effects_gate is None or progress is None:
            raise RuntimeError("beichen.bootstrap_contracts_unavailable")
        effects_gate.require_closed()
        if host_gateway is not None and self._channel_port is not None:
            self._channel_port.bind_host_gateway(host_gateway)
        progress.advance("bootstrap.repair_prepare", component="RepairRuntime")
        with self._lock:
            self._prepared = True

    def grant_bootstrap_effects(self, receipt_sha256: str) -> None:
        with self._lock:
            if not self._prepared or self._started:
                raise RuntimeError("beichen.effects_grant_invalid")
            effects_gate = self._effects_gate
            progress = self._progress
            channel_port = self._channel_port
        if effects_gate is None or progress is None:
            raise RuntimeError("beichen.bootstrap_contracts_unavailable")
        effects_gate.grant(receipt_sha256)
        progress.advance("bootstrap.repair_activate", component="RepairRuntime")
        try:
            if channel_port is not None:
                channel_port.start()
        except BaseException:
            if channel_port is not None:
                with suppress(BaseException):
                    channel_port.stop()
            effects_gate.cancel()
            raise
        with self._lock:
            self._prepared = False
            self._started = True

    def stop(self) -> None:
        with self._lock:
            if not self._prepared and not self._started:
                return
            was_started = self._started
            self._prepared = False
            self._started = False
            channel_port = self._channel_port
        if was_started and channel_port is not None:
            channel_port.stop()

    def handle(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
        cancelled: threading.Event,
    ) -> None:
        with self._lock:
            effects_gate = self._effects_gate
            ready = (
                self._started
                and effects_gate is not None
                and effects_gate.snapshot().state == "open"
            )
            channel_port = self._channel_port
        if not ready:
            responder.fail("beichen.repair_runtime_unavailable", retryable=True)
            return
        if request.operation not in REPAIR_ALLOWED_OPERATIONS:
            responder.fail("beichen.repair_mode_restricted", retryable=False)
            return
        if channel_port is None:
            responder.fail("beichen.repair_channel_unavailable", retryable=True)
            return
        try:
            projected = _project_repair_conversation_request(request)
        except RepairChannelError as exc:
            responder.fail(exc.code, retryable=exc.retryable)
            return
        channel_port.handle(projected, responder, cancelled)

    def handle_channel_control(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
        cancelled: threading.Event,
    ) -> None:
        if request.operation != REPAIR_CHANNEL_CONTROL_OPERATION:
            responder.fail("beichen.repair_channel_request_invalid", retryable=False)
            return
        if cancelled.is_set():
            responder.fail("sidecar.request_cancelled", retryable=False)
            return
        with self._lock:
            effects_gate = self._effects_gate
            ready = (
                self._started
                and effects_gate is not None
                and effects_gate.snapshot().state == "open"
            )
            channel_port = self._channel_port
        if not ready or channel_port is None:
            responder.fail("beichen.repair_channel_unavailable", retryable=True)
            return
        try:
            result = channel_port.control(request.payload)
        except RepairChannelError as exc:
            responder.fail(exc.code, retryable=exc.retryable)
            return
        except BaseException:
            responder.fail("beichen.repair_channel_control_failed", retryable=True)
            return
        responder.complete(result)


def _project_repair_conversation_request(request: SidecarRequest) -> SidecarRequest:
    """Narrows the normal Desktop payload to the text-only repair contract."""

    payload = request.payload
    if any(field not in payload for field in _REPAIR_CONVERSATION_FIELDS):
        raise RepairChannelError("beichen.conversation_payload_invalid")
    if payload.get("attachments", []) != [] or payload.get("context_attachments", []) != []:
        raise RepairChannelError("beichen.repair_attachments_forbidden")
    if payload.get("interaction_response") is not None:
        raise RepairChannelError("beichen.repair_interactions_forbidden")
    projected = {field: payload[field] for field in _REPAIR_CONVERSATION_FIELDS}
    projected.update(
        {
            # Repair guidance never receives current-page/context projection or
            # the normal trusted-host scope. It retains only the shape required
            # by the isolated text channel validator.
            "activity_context": {},
            "attachments": [],
            "speech_input": payload.get("speech_input", False),
            "speech_output": payload.get("speech_output", False),
            "speech_voice_id": payload.get("speech_voice_id"),
        }
    )
    return SidecarRequest(
        request_id=request.request_id,
        operation=request.operation,
        trace=request.trace,
        payload=projected,
        max_output_bytes=request.max_output_bytes,
    )
