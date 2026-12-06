from __future__ import annotations

import io
import json
import threading
from pathlib import Path
from queue import Queue
from types import SimpleNamespace
from typing import Any

import pytest

from core.beichen_hub.bootstrap import (
    BOOTSTRAP_CONTROL_CONTRACT,
    BeginLoadCommand,
    BootstrapContractError,
    BootstrapOwnerBinding,
    CancelLoadingCommand,
    GrantEffectsCommand,
    WorkerRuntimeController,
    parse_bootstrap_control_payload,
)
from core.beichen_hub.bootstrap_contracts import (
    BootstrapEffectsGate,
    BootstrapProgressSink,
)
from core.beichen_hub.sequence_protocol.project_navigation_owner import OPERATION, PREFIX
from core.beichen_hub.sidecar import SidecarRoots, _supervised_reserved_operations
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.beichen_hub.sidecar_protocol import SidecarHostGateway, SidecarProtocolServer, SidecarRequest

from .test_sidecar_protocol import TOKEN, decode, encode, hello, request, shutdown


RECEIPT = "a" * 64
GRANT = "b" * 64


class _MarkerVerifier:
    def __init__(self) -> None:
        self.commands: list[BeginLoadCommand] = []

    def verify(self, command: BeginLoadCommand) -> None:
        self.commands.append(command)


class _Runtime:
    def __init__(self, *, agent_max_active_seconds: float = 86_400.0) -> None:
        self.effects_gate: BootstrapEffectsGate | None = None
        self.progress: BootstrapProgressSink | None = None
        self.start_count = 0
        self.stop_count = 0
        self.grant_count = 0
        self.handle_count = 0
        self.native_owner = None
        self._agent_max_active_seconds = agent_max_active_seconds

    def bind_bootstrap_contracts(
        self,
        effects_gate: BootstrapEffectsGate,
        progress: BootstrapProgressSink,
    ) -> None:
        effects_gate.require_closed()
        self.effects_gate = effects_gate
        self.progress = progress

    def bind_native_owner_person(self, owner_id: str) -> None:
        assert self.start_count == 0
        assert self.effects_gate is not None
        self.effects_gate.require_closed()
        self.native_owner = owner_id

    def start(self, host_gateway: SidecarHostGateway | None = None) -> None:
        assert host_gateway is not None
        assert self.effects_gate is not None
        self.effects_gate.require_closed()
        self.start_count += 1

    def grant_bootstrap_effects(self, receipt_sha256: str) -> None:
        assert self.effects_gate is not None
        self.effects_gate.grant(receipt_sha256)
        self.grant_count += 1

    def stop(self) -> None:
        self.stop_count += 1

    def handle(self, _request: Any, responder: Any, _cancelled: Any) -> None:
        self.handle_count += 1
        responder.complete({"handled": True})

    def agent_max_active_seconds(self) -> float:
        return self._agent_max_active_seconds


class _Responder:
    def __init__(self) -> None:
        self.result: dict[str, object] | None = None
        self.failure: tuple[str, bool] | None = None

    def complete(self, payload: dict[str, object]) -> None:
        self.result = payload

    def fail(self, code: str, *, retryable: bool = False) -> None:
        self.failure = (code, retryable)


def _controller(runtime: _Runtime) -> tuple[WorkerRuntimeController, _MarkerVerifier]:
    verifier = _MarkerVerifier()
    controller = WorkerRuntimeController(
        worker_mode="normal",
        runtime_factory=lambda: runtime,
        marker_verifier=verifier,  # type: ignore[arg-type]
    )
    controller.mark_core_ready(SidecarHostGateway())
    return controller, verifier


def _begin(worker_generation: int = 7) -> BeginLoadCommand:
    return BeginLoadCommand(
        binding=BootstrapOwnerBinding(
            worker_generation=worker_generation,
            data_generation="data-generation-01",
        ),
        receipt_sha256=RECEIPT,
    )


def _join(thread: threading.Thread | None) -> None:
    assert thread is not None
    thread.join(timeout=1)
    assert not thread.is_alive()


def test_control_payload_contract_is_command_specific_and_strict() -> None:
    begin = parse_bootstrap_control_payload(
        {
            "contract": BOOTSTRAP_CONTROL_CONTRACT,
            "command": "begin_load",
            "worker_generation": 7,
            "data_generation": "data-generation-01",
            "receipt_sha256": RECEIPT,
        }
    )
    assert begin == _begin()

    with pytest.raises(BootstrapContractError):
        parse_bootstrap_control_payload(
            {
                "contract": BOOTSTRAP_CONTROL_CONTRACT,
                "command": "grant_effects",
                "worker_generation": 7,
                "data_generation": "not-allowed-on-grant",
                "receipt_sha256": GRANT,
            }
        )


def test_native_hot_reload_reset_is_opt_in_typed_and_precedes_runtime_start() -> None:
    payload = {
        "contract": BOOTSTRAP_CONTROL_CONTRACT,
        "command": "begin_load",
        "worker_generation": 7,
        "data_generation": "data-generation-01",
        "receipt_sha256": RECEIPT,
        "native_conversation_reset_owner_id": "person-01",
    }
    command = parse_bootstrap_control_payload(payload)
    assert isinstance(command, BeginLoadCommand)
    assert command.native_conversation_reset_owner_id == "person-01"
    assert _begin().native_conversation_reset_owner_id is None
    for invalid_owner in (None, True, "", "../person-01", "person with space"):
        with pytest.raises(BootstrapContractError):
            parse_bootstrap_control_payload({**payload, "native_conversation_reset_owner_id": invalid_owner})

    class ResetRuntime(_Runtime):
        def __init__(self):
            super().__init__()
            self.reset_owner = None

        def bind_native_conversation_reset_owner(self, owner_id):
            assert self.start_count == 0
            assert self.effects_gate is not None
            self.effects_gate.require_closed()
            self.reset_owner = owner_id

        def start(self, host_gateway=None):
            assert self.reset_owner == "person-01"
            super().start(host_gateway)

    runtime = ResetRuntime()
    controller, verifier = _controller(runtime)
    controller.accept_control(command)
    _join(controller._loader)
    assert controller.health_snapshot()["runtime_state"] == "awaiting_grant"
    assert runtime.start_count == 1
    assert runtime.native_owner == "person-01"
    assert verifier.commands == [command]
    controller.stop()


def test_normal_start_binds_native_owner_without_requesting_conversation_reset() -> None:
    payload = {
        "contract": BOOTSTRAP_CONTROL_CONTRACT,
        "command": "begin_load",
        "worker_generation": 7,
        "data_generation": "data-generation-01",
        "receipt_sha256": RECEIPT,
        "native_owner_person_id": "person-01",
    }
    command = parse_bootstrap_control_payload(payload)
    assert isinstance(command, BeginLoadCommand)
    assert command.native_conversation_reset_owner_id is None
    runtime = _Runtime()  # No reset hook: an accidental reset fails startup.
    controller, verifier = _controller(runtime)
    mismatch = parse_bootstrap_control_payload({**payload, "native_conversation_reset_owner_id": "person-02"})
    with pytest.raises(BootstrapContractError, match="native_owner_binding_invalid"):
        controller.accept_control(mismatch)
    controller.accept_control(command)
    _join(controller._loader)
    assert controller.health_snapshot()["runtime_state"] == "awaiting_grant"
    assert runtime.native_owner == "person-01"
    assert verifier.commands == [command]
    controller.stop()

    repair = WorkerRuntimeController(
        worker_mode="repair", runtime_factory=lambda: runtime, marker_verifier=_MarkerVerifier(),
    )
    repair.mark_core_ready(SidecarHostGateway())
    with pytest.raises(BootstrapContractError, match="native_owner_binding_invalid"):
        repair.accept_control(command)
    repair.stop()


def test_native_hot_reload_reset_missing_hook_and_repair_worker_fail_closed() -> None:
    ordinary = _begin()
    command = BeginLoadCommand(
        binding=ordinary.binding, receipt_sha256=ordinary.receipt_sha256,
        native_conversation_reset_owner_id="person-01",
    )
    runtime = _Runtime()
    controller, _ = _controller(runtime)
    controller.accept_control(command)
    _join(controller._loader)
    assert controller.health_snapshot()["runtime_state"] == "start_failed"
    assert controller.health_snapshot()["diagnostic_code"] == "beichen.native_conversation_reset_unavailable"
    assert runtime.start_count == 0
    controller.stop()

    repair = WorkerRuntimeController(
        worker_mode="repair", runtime_factory=lambda: runtime,
        marker_verifier=_MarkerVerifier(),
    )
    repair.mark_core_ready(SidecarHostGateway())
    with pytest.raises(BootstrapContractError) as rejected:
        repair.accept_control(command)
    assert rejected.value.code == "beichen.native_conversation_reset_forbidden"
    assert repair.health_snapshot()["runtime_state"] == "awaiting_data"
    repair.stop()


def test_core_is_ready_before_runtime_and_publish_waits_for_effects_grant() -> None:
    runtime = _Runtime()
    controller, verifier = _controller(runtime)

    initial = controller.health_snapshot()
    assert initial["status"] == "core_ready"
    assert initial["runtime_state"] == "awaiting_data"
    assert initial["worker_generation"] is None
    assert runtime.start_count == 0

    controller.accept_control(_begin())
    _join(controller._loader)

    prepared = controller.health_snapshot()
    assert prepared["runtime_state"] == "awaiting_grant"
    assert "agent_max_active_seconds" not in prepared
    assert prepared["effects_gate_state"] == "closed"
    assert runtime.start_count == 1
    assert len(verifier.commands) == 1

    responder = _Responder()
    controller.handle(
        SidecarRequest("request-01", "conversation.send", {}, {}, 4096),
        responder,  # type: ignore[arg-type]
        threading.Event(),
    )
    assert responder.failure == ("beichen.initializing", True)
    assert runtime.handle_count == 0

    controller.accept_control(GrantEffectsCommand(7, GRANT))
    _join(controller._activator)

    ready = controller.health_snapshot()
    assert ready["status"] == "ready"
    assert ready["runtime_state"] == "ready"
    assert ready["effects_gate_state"] == "open"
    assert ready["agent_max_active_seconds"] == 86_400.0
    assert runtime.grant_count == 1


def test_supervised_system_health_route_projects_nondefault_agent_budget() -> None:
    runtime = _Runtime(agent_max_active_seconds=731.25)
    controller, _ = _controller(runtime)
    controller.accept_control(_begin())
    _join(controller._loader)
    controller.accept_control(GrantEffectsCommand(7, GRANT))
    _join(controller._activator)

    reserved_operations, _ = _supervised_reserved_operations(
        controller,
        worker_mode="normal",
        repair_control_operation=None,
    )
    responder = _Responder()
    reserved_operations["system.health"](
        SidecarRequest("health-01", "system.health", {}, {}, 4096),
        responder,
        threading.Event(),
    )

    assert responder.failure is None
    assert responder.result is not None
    assert responder.result["status"] == "ready"
    assert responder.result["agent_max_active_seconds"] == 731.25


@pytest.mark.parametrize("blocker", ["shared_services_lock", "shared_admission", "project_fence"])
def test_supervised_heartbeat_does_not_block_later_host_reply(
    monkeypatch: pytest.MonkeyPatch, blocker: str,
) -> None:
    class BusyRuntime(SidecarApplicationRuntime):
        def start(self, host_gateway=None):
            self.gateway = host_gateway
            self.application = SimpleNamespace(
                start_shared_model_executor=lambda: None,
                stop=lambda: None,
                agent_runner=SimpleNamespace(config=SimpleNamespace(max_active_seconds=731.25)),
            )
            self.yichen_bridge = object()

        def _activate_cognition(self, receipt_sha256):
            pass

        def handle(self, incoming, responder, cancelled):
            with self._external_sequence_lock:
                result = self.gateway.request(
                    parent_request_id=incoming.request_id, operation="test.business.wait",
                    payload={}, timeout_seconds=3,
                )
            responder.complete(result)

        def handle_project_navigation(self, incoming, responder, *, generation, fence):
            with fence():
                self.handle(incoming, responder, None)

        def handle_shared_channel_fence(self, incoming, responder, cancelled):
            responder.complete({"fenced": True})

    runtime = BusyRuntime(SidecarRoots(Path("unused-data"), Path("unused-resources")))
    controller = WorkerRuntimeController(
        worker_mode="normal", runtime_factory=lambda: runtime, marker_verifier=_MarkerVerifier(),
    )
    reserved, background = _supervised_reserved_operations(
        controller, worker_mode="normal", repair_control_operation=None,
    )
    reserved[OPERATION] = controller.handle_project_navigation
    background.add(OPERATION)
    server = SidecarProtocolServer(
        controller.handle, reserved_operations=reserved, background_reserved_operations=background,
    )
    controller.mark_core_ready(server.host_gateway)
    controller.accept_control(_begin())
    _join(controller._loader)
    controller.accept_control(GrantEffectsCommand(7, GRANT))
    _join(controller._activator)

    shared_admission = threading.Event()
    if blocker == "shared_admission":
        original_readiness = runtime.shared_services_ready

        def observe_readiness():
            shared_admission.set()
            return original_readiness()

        monkeypatch.setattr(runtime, "shared_services_ready", observe_readiness)

    operation, busy_id = (
        (OPERATION, PREFIX + "busy") if blocker == "project_fence" else ("test.business.wait", "busy")
    )
    host_requests: Queue[dict[str, object]] = Queue()

    class ObservedOutput(io.BytesIO):
        def write(self, data):
            count = super().write(data)
            frame = json.loads(data)
            if frame["type"] == "host_request":
                host_requests.put(frame)
            return count

    channel_request_id = "private-beichen-channel-fence-contended"

    def input_frames():
        yield from encode(hello(), request(busy_id, operation=operation))
        pending = host_requests.get(timeout=3)
        assert pending["parent_request_id"] == busy_id
        if blocker == "shared_admission":
            yield from encode(request(channel_request_id, operation="beichen.channels.fence"))
            assert shared_admission.wait(timeout=2)
        yield from encode(
            request("health", operation="system.health"),
            {
                "type": "host_result",
                "protocol_version": pending["protocol_version"],
                "gateway_request_id": pending["gateway_request_id"],
                "payload": {"settled": True},
            },
            shutdown(),
        )

    frames = input_frames()
    output = ObservedOutput()
    try:
        server.serve(SimpleNamespace(readline=lambda _: next(frames, b"")), output, TOKEN)
    finally:
        controller.stop()
    replies = {frame["request_id"]: frame for frame in decode(output) if "request_id" in frame}
    assert None not in replies, replies
    assert replies[busy_id]["payload"] == {"settled": True}
    health = replies["health"]["payload"]
    assert health["runtime_state"] == "ready"
    assert health["effects_gate_state"] == "open"
    assert health["shared_services_ready"] is True
    assert health["worker_generation"] == 7
    assert health["data_generation"] == "data-generation-01"
    if blocker == "shared_admission":
        assert replies[channel_request_id]["payload"] == {"fenced": True}


def test_stale_generation_cannot_grant_or_cancel_current_worker() -> None:
    runtime = _Runtime()
    controller, _ = _controller(runtime)
    controller.accept_control(_begin())
    _join(controller._loader)

    with pytest.raises(BootstrapContractError):
        controller.accept_control(GrantEffectsCommand(8, GRANT))
    with pytest.raises(BootstrapContractError):
        controller.accept_control(
            CancelLoadingCommand(8, "supervisor.progress_stalled")
        )


def test_start_failure_keeps_first_cause_and_stops_partial_runtime_once() -> None:
    class FailingRuntime(_Runtime):
        def start(self, host_gateway: SidecarHostGateway | None = None) -> None:
            super().start(host_gateway)
            raise OSError(5, "sensitive path must not be returned")

    runtime = FailingRuntime()
    controller, _ = _controller(runtime)
    controller.accept_control(_begin())
    _join(controller._loader)

    failed = controller.health_snapshot()
    assert failed["runtime_state"] == "start_failed"
    assert failed["diagnostic_code"] == "beichen.runtime_start_failed"
    assert failed["failure"]["os_error"] == 5
    assert "sensitive" not in repr(failed)
    assert runtime.stop_count == 1


def test_construct_failure_preserves_a_safe_exception_code() -> None:
    class CodedBootstrapError(RuntimeError):
        code = "sidecar.runtime_dependency_unavailable"

    verifier = _MarkerVerifier()

    def fail_construct() -> _Runtime:
        raise CodedBootstrapError("sensitive dependency detail")

    controller = WorkerRuntimeController(
        worker_mode="normal",
        runtime_factory=fail_construct,
        marker_verifier=verifier,  # type: ignore[arg-type]
    )
    controller.mark_core_ready(SidecarHostGateway())
    controller.accept_control(_begin())
    _join(controller._loader)

    failed = controller.health_snapshot()
    assert failed["runtime_state"] == "start_failed"
    assert failed["diagnostic_code"] == "sidecar.runtime_dependency_unavailable"
    assert "sensitive" not in repr(failed)
