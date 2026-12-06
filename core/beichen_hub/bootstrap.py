from __future__ import annotations

import json
import math
import re
import threading
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Mapping, Protocol

from .bootstrap_contracts import BootstrapEffectsGate, BootstrapProgressSink
from .diagnostic_evidence import collect_safe_exception_evidence
from .sidecar_protocol import (
    SidecarHostGateway,
    SidecarRequest,
    SidecarResponder,
)


BOOTSTRAP_CONTROL_CONTRACT = "managed-sidecar.bootstrap-control.v1"
SUPERVISED_BOOTSTRAP_CONTRACT = "beichen.supervised.v1"
SUPERVISED_BOOTSTRAP_PROTOCOL = "beichen-sidecar-bootstrap.v2"
BOOTSTRAP_CONTROL_MAX_FRAME_BYTES = 16 * 1024
BOOTSTRAP_PROGRESS_LEASE_SECONDS = 180.0
SHARED_CHANNEL_FENCE_OPERATION = "beichen.channels.fence"
SHARED_CHANNEL_FENCE_REQUEST_PREFIX = "private-beichen-channel-fence-"

_LOWER_HEX_64 = re.compile(r"^[0-9a-f]{64}$")
_SAFE_ID = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$")
_NAMESPACE = re.compile(r"^[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)+$")


class BootstrapContractError(RuntimeError):
    def __init__(self, code: str, *, stage: str) -> None:
        super().__init__(code)
        self.code = code
        self.stage = stage


class WorkerRuntime(Protocol):
    def bind_bootstrap_contracts(
        self,
        effects_gate: BootstrapEffectsGate,
        progress: BootstrapProgressSink,
    ) -> None: ...

    def start(self, host_gateway: SidecarHostGateway | None = None) -> None: ...

    def grant_bootstrap_effects(self, receipt_sha256: str) -> None: ...

    def stop(self) -> None: ...

    def handle(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
        cancelled: threading.Event,
    ) -> None: ...


@dataclass(frozen=True)
class BootstrapOwnerBinding:
    worker_generation: int
    data_generation: str


@dataclass(frozen=True)
class BeginLoadCommand:
    binding: BootstrapOwnerBinding
    receipt_sha256: str
    native_conversation_reset_owner_id: str | None = None
    native_owner_person_id: str | None = None


@dataclass(frozen=True)
class GrantEffectsCommand:
    worker_generation: int
    receipt_sha256: str


@dataclass(frozen=True)
class CancelLoadingCommand:
    worker_generation: int
    reason_code: str


BootstrapControlCommand = BeginLoadCommand | GrantEffectsCommand | CancelLoadingCommand


@dataclass(frozen=True)
class BootstrapFailure:
    diagnostic_code: str
    stage_id: str
    component_name: str | None
    logical_path: str | None
    exception_type: str | None
    os_error: int | None
    sqlite_error_name: str | None
    diagnostic_stack_fingerprint: str | None


def _strict_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON key")
        result[key] = value
    return result


def _require_exact_keys(
    value: Mapping[str, Any],
    *,
    required: set[str],
    optional: set[str] | None = None,
) -> None:
    keys = set(value)
    allowed = required | (optional or set())
    if keys != required and not (required <= keys <= allowed):
        raise BootstrapContractError(
            "beichen.bootstrap_control_invalid",
            stage="bootstrap.control.validate",
        )


def _require_hex64(value: Any) -> str:
    if not isinstance(value, str) or _LOWER_HEX_64.fullmatch(value) is None:
        raise BootstrapContractError(
            "beichen.bootstrap_control_invalid",
            stage="bootstrap.control.validate",
        )
    return value


def _require_safe_id(value: Any) -> str:
    if not isinstance(value, str) or _SAFE_ID.fullmatch(value) is None:
        raise BootstrapContractError(
            "beichen.bootstrap_control_invalid",
            stage="bootstrap.control.validate",
        )
    return value


def _require_worker_generation(value: Any) -> int:
    if (
        not isinstance(value, int)
        or isinstance(value, bool)
        or not (0 < value < 2**64)
    ):
        raise BootstrapContractError(
            "beichen.bootstrap_control_invalid",
            stage="bootstrap.control.validate",
        )
    return value


def parse_bootstrap_control_payload(
    value: Mapping[str, Any],
) -> BootstrapControlCommand:
    try:
        encoded_size = len(
            json.dumps(value, ensure_ascii=True, separators=(",", ":")).encode("utf-8")
        )
    except (TypeError, ValueError) as exc:
        raise BootstrapContractError(
            "beichen.bootstrap_control_invalid",
            stage="bootstrap.control.validate",
        ) from exc
    if encoded_size > BOOTSTRAP_CONTROL_MAX_FRAME_BYTES:
        raise BootstrapContractError(
            "beichen.bootstrap_control_invalid",
            stage="bootstrap.control.validate",
        )

    common = {
        "contract",
        "command",
        "worker_generation",
    }
    command_type = value.get("command")
    if value.get("contract") != BOOTSTRAP_CONTROL_CONTRACT:
        raise BootstrapContractError(
            "beichen.bootstrap_control_invalid",
            stage="bootstrap.control.validate",
        )
    if command_type == "begin_load":
        _require_exact_keys(
            value,
            required=common | {"data_generation", "receipt_sha256"},
            optional={"native_conversation_reset_owner_id", "native_owner_person_id"},
        )
        return BeginLoadCommand(
            binding=BootstrapOwnerBinding(
                worker_generation=_require_worker_generation(value["worker_generation"]),
                data_generation=_require_safe_id(value["data_generation"]),
            ),
            receipt_sha256=_require_hex64(value["receipt_sha256"]),
            native_conversation_reset_owner_id=(
                _require_safe_id(value["native_conversation_reset_owner_id"])
                if "native_conversation_reset_owner_id" in value
                else None
            ),
            native_owner_person_id=(
                _require_safe_id(value["native_owner_person_id"])
                if "native_owner_person_id" in value
                else None
            ),
        )
    if command_type == "grant_effects":
        _require_exact_keys(
            value,
            required=common | {"receipt_sha256"},
        )
        return GrantEffectsCommand(
            worker_generation=_require_worker_generation(value["worker_generation"]),
            receipt_sha256=_require_hex64(value["receipt_sha256"]),
        )
    if command_type == "cancel_loading":
        _require_exact_keys(value, required=common | {"reason_code"})
        reason_code = value["reason_code"]
        if not isinstance(reason_code, str) or _NAMESPACE.fullmatch(reason_code) is None:
            raise BootstrapContractError(
                "beichen.bootstrap_control_invalid",
                stage="bootstrap.control.validate",
            )
        return CancelLoadingCommand(
            worker_generation=_require_worker_generation(value["worker_generation"]),
            reason_code=reason_code,
        )
    raise BootstrapContractError(
        "beichen.bootstrap_control_invalid",
        stage="bootstrap.control.validate",
    )


class DataRootMarkerVerifier:
    def __init__(
        self,
        data_root: Path,
        *,
        marker_name: str,
        generation_field: str,
        incident_id: str | None = None,
    ) -> None:
        if marker_name not in {".yichen-generation.v1", ".yichen-repair-shell.v1"}:
            raise ValueError("unsupported bootstrap marker")
        self._data_root = data_root
        self._marker_name = marker_name
        self._generation_field = generation_field
        self._incident_id = incident_id

    def verify(self, command: BeginLoadCommand) -> None:
        marker_path = self._data_root / self._marker_name
        try:
            if self._data_root.is_symlink() or not self._data_root.is_dir():
                raise BootstrapContractError(
                    "beichen.data_root_marker_invalid",
                    stage="bootstrap.data_root.verify",
                )
            if marker_path.is_symlink() or not marker_path.is_file():
                raise BootstrapContractError(
                    "beichen.data_root_marker_invalid",
                    stage="bootstrap.data_root.verify",
                )
            with marker_path.open("rb") as handle:
                raw = handle.read(BOOTSTRAP_CONTROL_MAX_FRAME_BYTES + 1)
        except BootstrapContractError:
            raise
        except OSError as exc:
            raise BootstrapContractError(
                "beichen.data_root_marker_unreadable",
                stage="bootstrap.data_root.verify",
            ) from exc
        if not raw or len(raw) > BOOTSTRAP_CONTROL_MAX_FRAME_BYTES:
            raise BootstrapContractError(
                "beichen.data_root_marker_invalid",
                stage="bootstrap.data_root.verify",
            )
        try:
            marker = json.loads(
                raw.decode("utf-8"),
                object_pairs_hook=_strict_object,
            )
        except (UnicodeDecodeError, ValueError) as exc:
            raise BootstrapContractError(
                "beichen.data_root_marker_invalid",
                stage="bootstrap.data_root.verify",
            ) from exc
        if not isinstance(marker, dict) or marker.get("schema_version") != 1:
            raise BootstrapContractError(
                "beichen.data_root_marker_invalid",
                stage="bootstrap.data_root.verify",
            )
        try:
            _require_hex64(marker.get("owner_digest"))
        except BootstrapContractError as exc:
            raise BootstrapContractError(
                "beichen.data_root_marker_invalid",
                stage="bootstrap.data_root.verify",
            ) from exc
        if marker.get(self._generation_field) != command.binding.data_generation:
            raise BootstrapContractError(
                "beichen.data_root_marker_generation_mismatch",
                stage="bootstrap.data_root.verify",
            )
        if self._incident_id is not None and marker.get("incident_id") != self._incident_id:
            raise BootstrapContractError(
                "beichen.repair_incident_mismatch",
                stage="bootstrap.data_root.verify",
            )
        for field in ("generation_kind", "origin_role", "origin_transaction_id"):
            try:
                _require_safe_id(marker.get(field))
            except BootstrapContractError as exc:
                raise BootstrapContractError(
                    "beichen.data_root_marker_invalid",
                    stage="bootstrap.data_root.verify",
                ) from exc


def _runtime_agent_max_active_seconds(runtime: WorkerRuntime) -> float | None:
    read_budget = getattr(runtime, "agent_max_active_seconds", None)
    if not callable(read_budget):
        return None
    value = read_budget()
    if (
        not isinstance(value, (int, float))
        or isinstance(value, bool)
        or not math.isfinite(float(value))
        or float(value) <= 0
    ):
        return None
    return float(value)


class WorkerRuntimeController:
    _TERMINAL_STATES = frozenset({"start_failed", "stopping", "stopped"})

    def __init__(
        self,
        *,
        worker_mode: str,
        runtime_factory: Callable[[], WorkerRuntime],
        marker_verifier: DataRootMarkerVerifier,
        incident_id: str | None = None,
        progress_lease_seconds: float = BOOTSTRAP_PROGRESS_LEASE_SECONDS,
        progress_sink: BootstrapProgressSink | None = None,
    ) -> None:
        if worker_mode not in {"normal", "repair"}:
            raise ValueError("worker_mode must be normal or repair")
        if (
            not isinstance(progress_lease_seconds, (int, float))
            or progress_lease_seconds <= 0
        ):
            raise ValueError("progress_lease_seconds must be positive")
        self._worker_mode = worker_mode
        self._runtime_factory = runtime_factory
        self._marker_verifier = marker_verifier
        self._incident_id = incident_id
        self._progress_lease_seconds = float(progress_lease_seconds)
        # Commit scopes and retirement take this fence before the state lock.
        # Health only takes the state lock, never the commit fence.
        self._project_navigation_fence = threading.RLock()
        self._lock = threading.RLock()
        self._state = "booting"
        self._host_gateway: SidecarHostGateway | None = None
        self._binding: BootstrapOwnerBinding | None = None
        self._loading_runtime: WorkerRuntime | None = None
        self._prepared_runtime: WorkerRuntime | None = None
        self._active_runtime: WorkerRuntime | None = None
        self._loader: threading.Thread | None = None
        self._activator: threading.Thread | None = None
        self._cancel_loading = threading.Event()
        self._effects_gate: BootstrapEffectsGate | None = None
        self._runtime_contracts_bound = False
        self._load_receipt_sha256: str | None = None
        self._native_conversation_reset_owner_id: str | None = None
        self._native_owner_person_id: str | None = None
        self._effects_grant_sha256: str | None = None
        self._first_failure: BootstrapFailure | None = None
        self._progress = progress_sink or BootstrapProgressSink()

    def mark_core_ready(self, host_gateway: SidecarHostGateway) -> None:
        with self._lock:
            if self._state != "booting":
                raise BootstrapContractError(
                    "beichen.bootstrap_state_conflict",
                    stage="bootstrap.core_ready",
                )
            self._host_gateway = host_gateway
            self._state = "awaiting_data"
            self._advance_progress_locked("bootstrap.awaiting_data")

    def accept_control(self, command: BootstrapControlCommand) -> str:
        if isinstance(command, BeginLoadCommand):
            self._begin_load(command)
            return "loading"
        if isinstance(command, GrantEffectsCommand):
            self._grant_effects(command)
            return "activating"
        self._cancel(command)
        return "stopping"

    def handle_bootstrap_control(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
        cancelled: threading.Event,
    ) -> None:
        del cancelled
        if request.operation != "system.bootstrap_control":
            responder.fail("beichen.bootstrap_control_invalid", retryable=False)
            return
        try:
            command = parse_bootstrap_control_payload(
                request.payload,
            )
            response_state = self.accept_control(command)
        except BootstrapContractError as exc:
            responder.fail(exc.code, retryable=False)
            return
        responder.complete(
            {
                "contract": BOOTSTRAP_CONTROL_CONTRACT,
                "accepted": True,
                "command": request.payload["command"],
                "worker_generation": request.payload["worker_generation"],
                "runtime_state": response_state,
            }
        )

    def handle_repair_channel_control(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
        cancelled: threading.Event,
    ) -> None:
        if request.operation != "system.repair_channel_control":
            responder.fail("beichen.repair_channel_request_invalid", retryable=False)
            return
        with self._lock:
            runtime = self._active_runtime
            allowed = self._worker_mode == "repair" and self._state == "ready"
        if not allowed or runtime is None:
            responder.fail("beichen.repair_channel_unavailable", retryable=True)
            return
        handler = getattr(runtime, "handle_channel_control", None)
        if not callable(handler):
            responder.fail("beichen.repair_channel_unavailable", retryable=True)
            return
        handler(request, responder, cancelled)

    def handle_workbench_sequence(
        self, request: SidecarRequest, responder: SidecarResponder, cancelled: threading.Event,
    ) -> None:
        from .sequence_protocol.external_contract import SEQUENCE_NATIVE_OPERATIONS
        from core.shared.sequence_edit_wire import EDIT_OPERATION
        from core.shared.sequence_mcp_wire import MCP_NATIVE_OPERATIONS
        from core.shared.sequence_skill_wire import SKILL_NATIVE_OPERATIONS

        if (request.operation not in SEQUENCE_NATIVE_OPERATIONS | MCP_NATIVE_OPERATIONS | SKILL_NATIVE_OPERATIONS | {EDIT_OPERATION}
                or not request.request_id.startswith("private-workbench-sequence-")):
            responder.fail("beichen.external_sequence_request_invalid", retryable=False)
            return
        runtime = self._shared_runtime()
        handler = getattr(runtime, "handle_workbench_sequence", None)
        if not callable(handler):
            responder.complete({"state": "unavailable"})
            return
        handler(request, responder, cancelled)

    def handle_shared_channel_fence(self, request: SidecarRequest, responder: SidecarResponder,
                                    cancelled: threading.Event) -> None:
        if (request.operation != SHARED_CHANNEL_FENCE_OPERATION
                or not request.request_id.startswith(SHARED_CHANNEL_FENCE_REQUEST_PREFIX)):
            responder.fail("beichen.channels.request_invalid", retryable=False)
            return
        runtime = self._shared_runtime()
        handler = getattr(runtime, "handle_shared_channel_fence", None)
        if not callable(handler):
            responder.fail("beichen.channels.configuration_unavailable", retryable=True)
            return
        handler(request, responder, cancelled)

    def handle_furnace_private(self, request: SidecarRequest, responder: SidecarResponder,
                               cancelled: threading.Event) -> None:
        from .furnace_private import OPERATIONS, REQUEST_PREFIX

        if request.operation not in OPERATIONS or not request.request_id.startswith(REQUEST_PREFIX):
            responder.fail("furnace.invalid_request", retryable=False)
            return
        runtime = self._shared_runtime()
        handler = getattr(runtime, "handle_furnace_private", None)
        if not callable(handler):
            responder.fail("furnace.unavailable", retryable=True)
            return
        handler(request, responder, cancelled)

    def _shared_runtime(self) -> WorkerRuntime | None:
        with self._lock:
            runtime = self._shared_runtime_candidate_locked()
        # Admission still uses the runtime's authoritative check, which may
        # wait on Sequence work. Recheck the controller after that wait.
        ready = getattr(runtime, "shared_services_ready", None)
        if not callable(ready) or ready() is not True:
            return None
        with self._lock:
            return runtime if self._shared_runtime_candidate_locked() is runtime else None

    def _shared_runtime_candidate_locked(self) -> WorkerRuntime | None:
        if self._worker_mode != "normal" or self._state not in {"activating", "ready"}:
            return None
        return self._active_runtime if self._state == "ready" else self._prepared_runtime

    def handle_project_navigation(self, request, responder, cancelled) -> None:
        from contextlib import contextmanager
        from .sequence_protocol.project_navigation_owner import OPERATION, PREFIX

        if request.operation != OPERATION or not request.request_id.startswith(PREFIX):
            responder.fail("beichen.sequence.project_navigation_invalid", retryable=False)
            return
        with self._lock:
            runtime, binding = self._active_runtime, self._binding
            allowed = self._worker_mode == "normal" and self._state == "ready" and binding is not None

        @contextmanager
        def fence():
            with self._project_navigation_fence:
                with self._lock:
                    if (not allowed or self._active_runtime is not runtime or self._binding is not binding
                            or self._state != "ready" or cancelled.is_set()):
                        raise RuntimeError("Native project navigation scope expired")
                yield

        if not allowed or runtime is None:
            responder.fail("beichen.sequence.project_navigation_unavailable", retryable=True)
            return
        runtime.handle_project_navigation(request, responder, generation=binding.worker_generation, fence=fence)

    def handle_sequence_repository(self, request: SidecarRequest, responder: SidecarResponder,
                                   cancelled: threading.Event) -> None:
        from .sequence_protocol.repo_install import REPOSITORY_OPERATION, REPOSITORY_REQUEST_PREFIX

        if request.operation != REPOSITORY_OPERATION or not request.request_id.startswith(REPOSITORY_REQUEST_PREFIX):
            responder.fail("beichen.sequence.repository_request_invalid", retryable=False)
            return
        with self._lock:
            runtime, binding = self._active_runtime, self._binding
            allowed = self._worker_mode == "normal" and self._state == "ready" and binding is not None
        handler = getattr(runtime, "handle_sequence_repository", None) if allowed else None
        if not callable(handler):
            responder.fail("beichen.sequence.repository_unavailable", retryable=False)
            return
        handler(request, responder, cancelled, generation=binding.worker_generation)

    def control_failed(
        self,
        diagnostic_code: str,
        stage_id: str,
        exc: BaseException | None = None,
    ) -> None:
        runtimes: list[WorkerRuntime]
        with self._project_navigation_fence, self._lock:
            previous_state = self._state
            self._cancel_loading.set()
            gate = self._effects_gate
            self._record_first_failure_locked(diagnostic_code, stage_id, exc)
            self._state = "start_failed"
            runtimes = []
            if self._active_runtime is not None:
                runtimes.append(self._active_runtime)
            if previous_state == "awaiting_grant" and self._prepared_runtime is not None:
                runtimes.append(self._prepared_runtime)
            self._active_runtime = None
            if previous_state != "activating":
                self._prepared_runtime = None
        if gate is not None:
            gate.cancel()
        for runtime in runtimes:
            self._stop_runtime(runtime)

    def report_causal_progress(
        self,
        stage_id: str,
        *,
        component_name: str | None = None,
        completed_units: int | None = None,
        total_units: int | None = None,
        interruptibility: str = "cooperative",
    ) -> None:
        if _NAMESPACE.fullmatch(stage_id) is None:
            raise ValueError("stage_id must be a stable namespace")
        if (
            component_name is not None
            and _SAFE_ID.fullmatch(component_name) is None
        ):
            raise ValueError("component_name is invalid")
        if completed_units is not None and (
            not isinstance(completed_units, int)
            or isinstance(completed_units, bool)
            or completed_units < 0
        ):
            raise ValueError("completed_units is invalid")
        if total_units is not None and (
            not isinstance(total_units, int)
            or isinstance(total_units, bool)
            or total_units < 0
        ):
            raise ValueError("total_units is invalid")
        if (
            completed_units is not None
            and total_units is not None
            and completed_units > total_units
        ):
            raise ValueError("completed_units exceeds total_units")
        if interruptibility not in {"cooperative", "process_only"}:
            raise ValueError("interruptibility is invalid")
        with self._lock:
            if self._state in self._TERMINAL_STATES:
                return
            self._advance_progress_locked(
                stage_id,
                component_name=component_name,
                completed_units=completed_units,
                total_units=total_units,
                interruptibility=interruptibility,
            )

    def handle(
        self,
        request: SidecarRequest,
        responder: SidecarResponder,
        cancelled: threading.Event,
    ) -> None:
        if request.operation == "system.health":
            if request.payload:
                responder.fail("beichen.health_request_invalid", retryable=False)
                return
            responder.complete(self.health_snapshot())
            return
        with self._lock:
            runtime = self._active_runtime
            state = self._state
            diagnostic_code = (
                self._first_failure.diagnostic_code if self._first_failure is not None else None
            )
        if runtime is None:
            responder.fail(
                diagnostic_code or "beichen.initializing",
                retryable=state not in self._TERMINAL_STATES,
            )
            return
        try:
            runtime.handle(request, responder, cancelled)
        except BaseException as exc:
            if self._handle_required_runtime_failure(runtime, responder, exc):
                return
            raise

    def _handle_required_runtime_failure(
        self,
        runtime: WorkerRuntime,
        responder: SidecarResponder,
        exc: BaseException,
    ) -> bool:
        if getattr(exc, "beichen_requires_repair", False) is not True:
            return False
        diagnostic_code = getattr(exc, "beichen_diagnostic_code", None)
        if (
            not isinstance(diagnostic_code, str)
            or len(diagnostic_code) > 128
            or _NAMESPACE.fullmatch(diagnostic_code) is None
        ):
            return False
        stage_id = getattr(exc, "beichen_failure_stage", None)
        if not isinstance(stage_id, str) or _NAMESPACE.fullmatch(stage_id) is None:
            stage_id = "runtime.operation.failed"

        gate: BootstrapEffectsGate | None = None
        stop_runtime = False
        with self._project_navigation_fence, self._lock:
            if self._state == "ready" and self._active_runtime is runtime:
                self._cancel_loading.set()
                gate = self._effects_gate
                self._record_first_failure_locked(
                    diagnostic_code,
                    stage_id,
                    exc,
                )
                self._state = "start_failed"
                self._active_runtime = None
                stop_runtime = True
            elif self._first_failure is not None:
                diagnostic_code = self._first_failure.diagnostic_code

        if gate is not None:
            gate.cancel()
        try:
            if not responder.terminal:
                responder.fail(diagnostic_code, retryable=False)
        finally:
            if stop_runtime:
                self._schedule_runtime_stop(runtime)
        return True

    def health_snapshot(self) -> dict[str, Any]:
        # This is served on the frame reader. Use the generation gate's
        # published proof, not a runtime admission check under a business lock.
        with self._lock:
            progress = self._progress.snapshot()
            first_failure = self._first_failure
            binding = self._binding
            gate = self._effects_gate.snapshot() if self._effects_gate is not None else None
            stalled = (
                self._state in {"loading", "activating"}
                and self._progress.seconds_since_last_progress()
                >= self._progress_lease_seconds
            )
            progress_detail = dict(progress.detail)
            result: dict[str, Any] = {
                "status": "ready" if self._state == "ready" else "core_ready",
                "protocol": SUPERVISED_BOOTSTRAP_PROTOCOL,
                "bootstrap_contract": SUPERVISED_BOOTSTRAP_CONTRACT,
                "worker_mode": self._worker_mode,
                "runtime_state": self._state,
                "stage": progress.stage,
                "component_name": progress.component,
                "progress_sequence": progress.sequence,
                "progress_detail": progress_detail,
                "completed_units": progress_detail.get("completed_units"),
                "total_units": progress_detail.get("total_units"),
                "last_causal_progress_at_unix_ms": progress.last_causal_progress_at_unix_ms,
                "progress_lease_seconds": self._progress_lease_seconds,
                "progress_stalled": stalled,
                "interruptibility": progress_detail.get(
                    "interruptibility",
                    "cooperative",
                ),
                "diagnostic_stack_fingerprint": progress_detail.get(
                    "diagnostic_stack_fingerprint"
                ),
                "incident_id": self._incident_id,
                "diagnostic_code": (
                    first_failure.diagnostic_code if first_failure is not None else None
                ),
                "effects_gate_state": gate.state if gate is not None else "closed",
                "effects_gate_enforced": self._runtime_contracts_bound,
                "shared_services_ready": (
                    self._worker_mode == "normal"
                    and self._state in {"activating", "ready"}
                    and gate is not None
                    and gate.shared_services_ready
                ),
                "worker_generation": (
                    binding.worker_generation if binding is not None else None
                ),
                "data_generation": binding.data_generation if binding is not None else None,
            }
            if self._state == "ready" and self._active_runtime is not None:
                agent_max_active_seconds = _runtime_agent_max_active_seconds(
                    self._active_runtime
                )
                if agent_max_active_seconds is not None:
                    result["agent_max_active_seconds"] = agent_max_active_seconds
            if first_failure is not None:
                result["failure"] = {
                    "stage": first_failure.stage_id,
                    "component_name": first_failure.component_name,
                    "logical_path": first_failure.logical_path,
                    "exception_type": first_failure.exception_type,
                    "os_error": first_failure.os_error,
                    "sqlite_error_name": first_failure.sqlite_error_name,
                    "diagnostic_stack_fingerprint": (
                        first_failure.diagnostic_stack_fingerprint
                    ),
                }
            return result

    def stop(self) -> None:
        runtimes: list[WorkerRuntime] = []
        with self._project_navigation_fence, self._lock:
            if self._state == "stopped":
                return
            previous_state = self._state
            self._cancel_loading.set()
            gate = self._effects_gate
            self._state = "stopping"
            self._advance_progress_locked("bootstrap.stopping", interruptibility="process_only")
            if self._active_runtime is not None:
                runtimes.append(self._active_runtime)
            if previous_state == "awaiting_grant" and self._prepared_runtime is not None:
                runtimes.append(self._prepared_runtime)
            self._active_runtime = None
            if previous_state != "activating":
                self._prepared_runtime = None
        if gate is not None:
            gate.cancel()
        for runtime in runtimes:
            self._stop_runtime(runtime)
        with self._lock:
            self._state = "stopped"
            self._advance_progress_locked("bootstrap.stopped", interruptibility="process_only")

    def _begin_load(self, command: BeginLoadCommand) -> None:
        if (
            command.native_conversation_reset_owner_id is not None
            and self._worker_mode != "normal"
        ):
            raise BootstrapContractError(
                "beichen.native_conversation_reset_forbidden",
                stage="bootstrap.control.begin_load",
            )
        native_owner, reset_owner = command.native_owner_person_id, command.native_conversation_reset_owner_id
        if native_owner is not None and (self._worker_mode != "normal" or reset_owner not in (None, native_owner)):
            raise BootstrapContractError(
                "beichen.native_owner_binding_invalid",
                stage="bootstrap.control.begin_load",
            )
        with self._lock:
            if self._state != "awaiting_data" or self._binding is not None:
                raise BootstrapContractError(
                    "beichen.bootstrap_begin_load_rejected",
                    stage="bootstrap.control.begin_load",
                )
        self._marker_verifier.verify(command)
        with self._lock:
            if self._state != "awaiting_data" or self._binding is not None:
                raise BootstrapContractError(
                    "beichen.bootstrap_begin_load_rejected",
                    stage="bootstrap.control.begin_load",
                )
            self._binding = command.binding
            self._load_receipt_sha256 = command.receipt_sha256
            self._native_conversation_reset_owner_id = command.native_conversation_reset_owner_id
            self._native_owner_person_id = native_owner or reset_owner
            self._effects_gate = BootstrapEffectsGate(
                command.binding.worker_generation
            )
            self._state = "loading"
            self._advance_progress_locked("bootstrap.runtime_construct")
            self._loader = threading.Thread(
                target=self._load_runtime,
                name=f"beichen-{self._worker_mode}-runtime-loader",
                daemon=True,
            )
            try:
                self._loader.start()
            except RuntimeError as exc:
                self._record_first_failure_locked(
                    "beichen.runtime_loader_unavailable",
                    "bootstrap.runtime_loader",
                    exc,
                )
                if self._state not in {"stopping", "stopped"}:
                    self._state = "start_failed"
                raise BootstrapContractError(
                    "beichen.runtime_loader_unavailable",
                    stage="bootstrap.runtime_loader",
                ) from exc

    def _load_runtime(self) -> None:
        runtime: WorkerRuntime | None = None
        loader_stage = "bootstrap.runtime_construct"
        try:
            runtime = self._runtime_factory()
            loader_stage = "bootstrap.runtime_bind"
            with self._lock:
                if self._state != "loading":
                    dispose = True
                    gate = None
                else:
                    dispose = False
                    gate = self._effects_gate
            if dispose:
                self._stop_runtime(runtime)
                return
            if gate is None:
                raise BootstrapContractError(
                    "beichen.bootstrap_contracts_unavailable",
                    stage="bootstrap.runtime_bind",
                )
            bind_contracts = getattr(runtime, "bind_bootstrap_contracts", None)
            if not callable(bind_contracts):
                raise BootstrapContractError(
                    "beichen.bootstrap_contracts_unavailable",
                    stage="bootstrap.runtime_bind",
                )
            bind_contracts(gate, self._progress)
            if self._native_owner_person_id is not None:
                bind_owner = getattr(runtime, "bind_native_owner_person", None)
                if not callable(bind_owner):
                    raise BootstrapContractError(
                        "beichen.native_owner_binding_invalid",
                        stage="bootstrap.runtime_bind",
                    )
                bind_owner(self._native_owner_person_id)
            if self._native_conversation_reset_owner_id is not None:
                bind_reset = getattr(runtime, "bind_native_conversation_reset_owner", None)
                if not callable(bind_reset):
                    raise BootstrapContractError(
                        "beichen.native_conversation_reset_unavailable",
                        stage="bootstrap.runtime_bind",
                    )
                bind_reset(self._native_conversation_reset_owner_id)
            loader_stage = "bootstrap.runtime_prepare"
            with self._lock:
                if self._state != "loading" or self._cancel_loading.is_set():
                    dispose = True
                else:
                    dispose = False
                    self._runtime_contracts_bound = True
                    self._loading_runtime = runtime
                    self._advance_progress_locked("bootstrap.runtime_prepare")
                    host_gateway = self._host_gateway
            if dispose:
                self._stop_runtime(runtime)
                return
            gate.require_closed()
            runtime.start(host_gateway)
            with self._lock:
                self._loading_runtime = None
                if self._state != "loading" or self._cancel_loading.is_set():
                    dispose = True
                else:
                    dispose = False
                    self._prepared_runtime = runtime
                    self._state = "awaiting_grant"
                    self._advance_progress_locked("bootstrap.awaiting_grant")
            if dispose:
                self._stop_runtime(runtime)
        except BaseException as exc:
            if runtime is not None:
                self._stop_runtime(runtime)
            with self._lock:
                self._loading_runtime = None
                diagnostic_code = (
                    exc.code
                    if isinstance(exc, BootstrapContractError)
                    else "beichen.runtime_construct_failed"
                    if loader_stage == "bootstrap.runtime_construct"
                    else "beichen.runtime_start_failed"
                )
                diagnostic_stage = (
                    exc.stage
                    if isinstance(exc, BootstrapContractError)
                    else loader_stage
                )
                self._record_first_failure_locked(
                    diagnostic_code,
                    diagnostic_stage,
                    exc,
                )
                if self._state not in {"stopping", "stopped"}:
                    self._state = "start_failed"

    def _grant_effects(self, command: GrantEffectsCommand) -> None:
        with self._lock:
            self._require_worker_generation_locked(command.worker_generation)
            if self._state != "awaiting_grant" or self._prepared_runtime is None:
                raise BootstrapContractError(
                    "beichen.bootstrap_grant_rejected",
                    stage="bootstrap.control.grant_effects",
                )
            if not self._runtime_supports_effects_gate_locked():
                raise BootstrapContractError(
                    "beichen.effects_gate_unavailable",
                    stage="bootstrap.effects_gate",
                )
            gate = self._effects_gate
            if gate is None:
                raise BootstrapContractError(
                    "beichen.effects_gate_unavailable",
                    stage="bootstrap.effects_gate",
                )
            self._state = "activating"
            self._advance_progress_locked("bootstrap.effects_activate")
        activator = threading.Thread(
            target=self._activate_runtime,
            args=(command,),
            name=f"beichen-{self._worker_mode}-runtime-activate",
            daemon=True,
        )
        with self._lock:
            self._activator = activator
        try:
            activator.start()
        except RuntimeError as exc:
            with self._lock:
                gate = self._effects_gate
                runtime = self._prepared_runtime
                self._prepared_runtime = None
                self._record_first_failure_locked(
                    "beichen.runtime_activator_unavailable",
                    "bootstrap.effects_activate",
                    exc,
                )
                if self._state not in {"stopping", "stopped"}:
                    self._state = "start_failed"
            if gate is not None:
                gate.cancel()
            if runtime is not None:
                self._stop_runtime(runtime)
            raise BootstrapContractError(
                "beichen.runtime_activator_unavailable",
                stage="bootstrap.effects_activate",
            ) from exc

        # The control acknowledgement only commits the request to activate.
        # Activation may legitimately include slow component work, so it must
        # remain observable through health instead of inheriting the short
        # synchronous control-frame timeout.

    def _cancel(self, command: CancelLoadingCommand) -> None:
        with self._lock:
            self._require_worker_generation_locked(command.worker_generation)
            if self._state not in {"loading", "awaiting_grant", "activating"}:
                raise BootstrapContractError(
                    "beichen.bootstrap_cancel_rejected",
                    stage="bootstrap.control.cancel_loading",
                )
            previous_state = self._state
            self._cancel_loading.set()
            gate = self._effects_gate
            self._record_first_failure_locked(
                "beichen.runtime_loading_cancelled",
                "bootstrap.control.cancel_loading",
            )
            runtime = (
                self._prepared_runtime if previous_state == "awaiting_grant" else None
            )
            if previous_state != "activating":
                self._prepared_runtime = None
            self._state = "stopping"
            self._advance_progress_locked(
                "bootstrap.stopping",
                interruptibility="process_only",
            )
        if gate is not None:
            gate.cancel()
        if runtime is not None:
            self._stop_runtime(runtime)

    def _require_worker_generation_locked(self, worker_generation: int) -> None:
        if (
            self._binding is None
            or self._binding.worker_generation != worker_generation
        ):
            raise BootstrapContractError(
                "beichen.bootstrap_binding_mismatch",
                stage="bootstrap.control.authorize",
            )

    def _activate_runtime(self, command: GrantEffectsCommand) -> None:
        with self._lock:
            runtime = self._prepared_runtime
            gate = self._effects_gate
        if runtime is None:
            return
        try:
            self._progress.advance("bootstrap.effects_activate")
            grant_effects = getattr(runtime, "grant_bootstrap_effects")
            grant_effects(command.receipt_sha256)
            if gate is None:
                raise RuntimeError("beichen.effects_gate_unavailable")
            gate.require_open()
        except BaseException as exc:
            if gate is not None:
                gate.cancel()
            with self._lock:
                if self._prepared_runtime is runtime:
                    self._prepared_runtime = None
                self._record_first_failure_locked(
                    "beichen.effects_grant_failed",
                    "bootstrap.effects_gate",
                    exc,
                )
                if self._state not in {"stopping", "stopped"}:
                    self._state = "start_failed"
            self._stop_runtime(runtime)
            return
        dispose = False
        with self._lock:
            if (
                self._state != "activating"
                or self._prepared_runtime is not runtime
                or self._cancel_loading.is_set()
            ):
                dispose = True
                if self._prepared_runtime is runtime:
                    self._prepared_runtime = None
            else:
                self._effects_grant_sha256 = command.receipt_sha256
                self._active_runtime = runtime
                self._prepared_runtime = None
                self._state = "ready"
                self._advance_progress_locked("bootstrap.ready")
        if dispose:
            self._stop_runtime(runtime)

    def _runtime_supports_effects_gate_locked(self) -> bool:
        runtime = self._prepared_runtime or self._active_runtime
        return (
            self._runtime_contracts_bound
            and self._effects_gate is not None
            and runtime is not None
            and callable(getattr(runtime, "grant_bootstrap_effects", None))
        )

    def _advance_progress_locked(
        self,
        stage_id: str,
        *,
        component_name: str | None = None,
        completed_units: int | None = None,
        total_units: int | None = None,
        interruptibility: str = "cooperative",
    ) -> None:
        detail: dict[str, str | int | bool | None] = {
            "interruptibility": interruptibility,
        }
        if completed_units is not None:
            detail["completed_units"] = completed_units
        if total_units is not None:
            detail["total_units"] = total_units
        previous_fingerprint = self._progress.snapshot().detail.get(
            "diagnostic_stack_fingerprint"
        )
        if isinstance(previous_fingerprint, str):
            detail["diagnostic_stack_fingerprint"] = previous_fingerprint
        self._progress.advance(
            stage_id,
            component_name,
            detail,
        )

    def _record_first_failure_locked(
        self,
        diagnostic_code: str,
        stage_id: str,
        exc: BaseException | None = None,
    ) -> None:
        if self._first_failure is not None:
            return
        exception_type: str | None = None
        os_error: int | None = None
        sqlite_error_name: str | None = None
        fingerprint: str | None = None
        component_name: str | None = None
        logical_path: str | None = None
        if exc is not None:
            evidence = collect_safe_exception_evidence(
                exc,
                fallback_diagnostic_code=diagnostic_code,
            )
            diagnostic_code = evidence.diagnostic_code or diagnostic_code
            component_name = evidence.component_name
            logical_path = evidence.logical_path
            exception_type = evidence.exception_type
            os_error = evidence.os_error
            sqlite_error_name = evidence.sqlite_error_name
            fingerprint = evidence.diagnostic_stack_fingerprint
        self._first_failure = BootstrapFailure(
            diagnostic_code=diagnostic_code,
            stage_id=stage_id,
            component_name=component_name,
            logical_path=logical_path,
            exception_type=exception_type,
            os_error=os_error,
            sqlite_error_name=sqlite_error_name,
            diagnostic_stack_fingerprint=fingerprint,
        )
        previous = self._progress.snapshot()
        detail = dict(previous.detail)
        detail["interruptibility"] = "process_only"
        detail["diagnostic_stack_fingerprint"] = fingerprint
        self._progress.advance(
            stage_id,
            previous.component,
            detail,
        )

    @staticmethod
    def _stop_runtime(runtime: WorkerRuntime) -> None:
        try:
            runtime.stop()
        except BaseException:
            pass

    def _schedule_runtime_stop(self, runtime: WorkerRuntime) -> None:
        stopper = threading.Thread(
            target=self._stop_runtime,
            args=(runtime,),
            name=f"beichen-{self._worker_mode}-runtime-failure-stop",
            daemon=True,
        )
        try:
            stopper.start()
        except RuntimeError:
            # The failed controller remains observable for supervisor isolation;
            # never stop an active runtime from its own request thread.
            pass
