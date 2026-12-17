"""Kernel-issued physical adapter for current-process task attempts.

The runtime broker consumes the kernel's one-use authorization when registering
the concrete queue record. This adapter is not a second task or budget authority.
"""

from __future__ import annotations

from collections.abc import Callable, Sequence
from dataclasses import dataclass
from enum import Enum
import threading
from typing import Any

from ..contracts import JobRequest, RouteRequest
from ..providers import ProviderExecutionError
from ..runtime import (
    _bind_v2_owned_runtime_executor, _invoke_v2_owned_runtime, _retire_current_owned_runtime,
)
from .contracts import AssetBinding, TaskFileBinding
from .provider_media import MaterializedProviderInputs
from .provider_runtime_host import ProviderRuntimeHost
from .task_runtime_state import RuntimeAttemptKind, RuntimeAttemptStatus, RuntimeAttemptToken, RuntimeTaskOwner


WireObserver = Callable[[str, dict[str, Any]], None]


_CURRENT_PROVIDER_FAILURE_CODES = frozenset({
    "llm.workbench.runtime_not_started", "llm.workbench.queue_full",
    "llm.workbench.invocation_conflict", "llm.workbench.invocation_not_found",
    "llm.workbench.v2_provider_execution_unauthorized",
    "llm.workbench.v2_provider_execution_guard_invalid",
    "llm.workbench.v2_provider_binding_invalid", "llm.workbench.v2_provider_kernel_owned",
    "llm.workbench.default_route_unavailable", "llm.workbench.channel_unavailable",
    "llm.workbench.model_unavailable", "llm.workbench.model_operation_unavailable",
    "llm.workbench.route_definition_changed", "llm.workbench.capability_unknown",
    "llm.workbench.capability_unavailable", "llm.workbench.channel_credential_missing",
    "llm.execution_failed", "llm.result_too_large", "llm.request_invalid",
    "llm.request_cancelled", "llm.channel_invalid", "llm.operation_unsupported",
    "llm.provider_execution_conflict", "llm.provider_request_failed",
    "llm.provider_unreachable", "llm.provider_generation_timeout",
    "llm.provider_context_length_unsupported", "llm.provider_response_too_large",
    "llm.provider_response_failed", "llm.provider_response_incomplete",
    "llm.provider_response_cancelled", "llm.provider_response_nonterminal",
    "llm.provider_response_invalid.content_type", "llm.provider_response_invalid.encoding",
    "llm.provider_response_invalid.json", "llm.provider_response_invalid.no_choices",
    "llm.provider_response_invalid.no_message", "llm.provider_response_invalid.no_output",
    "llm.provider_response_invalid.status", "llm.provider_response_invalid.not_object",
    "llm.provider_response_invalid.incomplete", "llm.background_not_supported",
    "llm.streaming_not_supported", "llm.asset_runtime_unavailable",
    "llm.asset_manifest_missing", "llm.asset_input_unsupported", "llm.local.runtime_missing",
    "llm.interactive.attachment_unavailable", "llm.interactive.attachment_media_unsupported",
    "llm.interactive.history_read_scope_changed",
    "llm.interactive.browser_capture_unavailable",
    "llm.interactive.agent_context_changed",
    "llm.interactive.sequence_catalog_changed", "llm.interactive.plugin_material_changed",
    "llm.task.sequence_catalog_changed",
    "llm.task.tool_image_unavailable",
    "llm.interactive.provider_protocol_unavailable",
    "llm.interactive.sequence_skill_unavailable",
    "llm.workbench.channels.recovering", "llm.workbench.channels.unavailable",
    "llm.workbench.channels.revoked", "llm.workbench.channels.channel_revoked",
    "llm.workbench.shared_channel_busy", "llm.provider_result_unknown",
})


def current_provider_failure_code(error: object) -> str | None:
    """Retain only fixed framework codes, never exception or HTTP free text."""
    if type(error) is ProviderExecutionError:
        code = error.code
    elif type(error) is RuntimeError and len(error.args) == 1:
        code = error.args[0]
    elif type(error) is dict:
        code = error.get("code")
    else:
        code = None
    return code if type(code) is str and code in _CURRENT_PROVIDER_FAILURE_CODES else None


class CurrentProviderSubmissionState(str, Enum):
    NOT_REGISTERED = "not_registered"
    REGISTERED = "registered"
    UNKNOWN = "unknown"


@dataclass(frozen=True, slots=True)
class CurrentProviderSubmissionOutcome:
    state: CurrentProviderSubmissionState
    execution_started: bool | None
    physical_finished: bool | None


class CurrentTaskProviderAdapter:
    """One shared adapter, including all children, registered by its kernel.

Construction does not bind authority. The kernel must first retain this exact
instance as _current_provider_executor, then call bind(). The existing runtime
claim must already name that kernel. No unclaimed execution path exists here.
"""

    def __init__(self, *, kernel: object, host: ProviderRuntimeHost) -> None:
        self._production_kernel = kernel
        self._host = host
        self._runtime = host._runtime
        self._active = threading.local()
        self._lock = threading.RLock()
        self._attempts: dict[tuple[str, str], tuple[RuntimeTaskOwner, RuntimeAttemptToken]] = {}
        self._consumed: set[tuple[str, str]] = set()
        self._bound = False

    def bind(self) -> None:
        with self._lock:
            if self._bound:
                raise RuntimeError("current provider adapter is already bound")
            _bind_v2_owned_runtime_executor(
                self._runtime, self._production_kernel, self, "current_provider",
            )
            self._bound = True

    def _invoke(self, operation: str, *args: object, **kwargs: object):
        return _invoke_v2_owned_runtime(
            self._runtime, self, "current_provider", operation, *args, **kwargs,
        )

    def resolve_route(self, request: RouteRequest, *, default_route=None, channel_snapshot=None) -> dict[str, str]:
        return self._invoke("resolve_route", request, default_route=default_route, channel_snapshot=channel_snapshot)

    def route_definitions(self):
        return self._invoke("route_definitions")

    def materialize_inputs(
        self, *, execution_id: str, task_files: Sequence[TaskFileBinding] = (),
        asset_bindings: Sequence[AssetBinding] = (),
    ) -> MaterializedProviderInputs:
        return self._host._managed_input_materializer.materialize_task_inputs(
            execution_id=execution_id, task_files=task_files, asset_bindings=asset_bindings,
        )

    def materialize_interactive_copies(self, *, execution_id: str, attachments) -> MaterializedProviderInputs:
        return self._host._managed_input_materializer.materialize_interactive_copies(
            execution_id=execution_id, attachments=attachments,
        )

    def materialize_tool_image(self, *, execution_id: str, image) -> MaterializedProviderInputs:
        return self._host._managed_input_materializer.materialize_tool_image(execution_id=execution_id, image=image)

    def release_tool_image(self, *, execution_id: str, originating_execution_id: str, image) -> None:
        self._host._managed_input_materializer.release_tool_image(execution_id=execution_id,
            originating_execution_id=originating_execution_id, image=image)

    def materialize_voice_copy(self, *, execution_id: str, wav: bytes) -> MaterializedProviderInputs:
        if not self._bound:
            raise RuntimeError("current provider adapter is not bound")
        return self._host._managed_input_materializer.materialize_voice_copy(execution_id=execution_id, wav=wav)

    def materialize_interactive_browser_capture(self, *, execution_id: str, artifact) -> MaterializedProviderInputs:
        from .agent_runtime.browser_capture import checked_capture
        from .provider_media import ProviderInputMaterializationError
        from .tools.execution_context import ToolExecutionContextError

        artifact = checked_capture((artifact,))

        def read_capture(owner_id, ref):
            try:
                data = self._production_kernel.artifact_store.read_artifact(owner_id, ref)
            except (OSError, ToolExecutionContextError):
                raise ProviderInputMaterializationError("browser capture readback failed") from None
            if not data.startswith(b"\x89PNG\r\n\x1a\n"):
                raise ProviderInputMaterializationError("browser capture is not a PNG")
            return data

        return self._host._managed_input_materializer.materialize_task_artifacts(
            execution_id=execution_id, artifacts=(artifact,), read_artifact=read_capture,
        )

    def submit(
        self, owner: RuntimeTaskOwner, token: RuntimeAttemptToken, request: JobRequest,
        *, wire_observer: WireObserver | None = None,
    ) -> dict[str, Any]:
        if (type(request) is not JobRequest or token.kind is not RuntimeAttemptKind.MODEL
                or request.job_id != token.execution_id or request.step_id != token.attempt_id
                or not request.channel_id or not request.model_id
                or not request.definition_fingerprint):
            raise ValueError("provider request must name its exact attempt and resolved route")
        owner.attempt(token)
        key = (request.job_id, request.step_id)
        with self._lock:
            if key in self._attempts or getattr(self._active, "scope", None) is not None:
                raise RuntimeError("provider attempt submit is single-use")
            # Retain even an uncertain submit: it must never become redispatchable.
            self._attempts[key] = (owner, token)
            self._active.scope = (owner, token, request, wire_observer)
            try:
                return self._invoke("submit", request, channel_snapshot=(
                    self._production_kernel.current_provider_channel_snapshot(request)
                ))
            finally:
                del self._active.scope

    def _current_submit_scope(self, *, request: JobRequest):
        scope = getattr(self._active, "scope", None)
        if scope is None or request != scope[2]:
            return None
        return scope[0], scope[1], scope[3]

    def _require_attempt(self, owner: RuntimeTaskOwner, token: RuntimeAttemptToken) -> None:
        with self._lock:
            bound = self._attempts.get((token.execution_id, token.attempt_id))
            if bound is None or bound[0] is not owner or bound[1] is not token:
                raise RuntimeError("provider operation has no matching submitted attempt")

    def poll(self, owner: RuntimeTaskOwner, token: RuntimeAttemptToken) -> dict[str, Any]:
        self._require_attempt(owner, token)
        return self._invoke("poll", token.execution_id, token.attempt_id)

    def submission_outcome(self, owner: RuntimeTaskOwner, token: RuntimeAttemptToken) -> CurrentProviderSubmissionOutcome:
        """Classify a failed submit from broker registration, never journal hints.

        REGISTERED retains a concrete observable job: cancel/wait and settle it.
        NOT_REGISTERED proves no record was handed to a worker by this submit.
        UNKNOWN must retain responsibility and must never permit redispatch.
        Call before consume_terminal; consumed records intentionally disappear.
        """
        attempt = owner.attempt(token)
        if attempt.status not in {RuntimeAttemptStatus.CLAIMED, RuntimeAttemptStatus.DISPATCHED, RuntimeAttemptStatus.UNKNOWN}:
            raise RuntimeError("submission outcome requires an unsettled attempt")
        key = (token.execution_id, token.attempt_id)
        with self._lock:
            if key in self._consumed:
                raise RuntimeError("submission outcome cannot be queried after terminal consumption")
            if key not in self._attempts:
                return CurrentProviderSubmissionOutcome(CurrentProviderSubmissionState.NOT_REGISTERED, False, False)
            self._require_attempt(owner, token)
        try:
            result = self._invoke("submission_outcome", owner, token)
            return CurrentProviderSubmissionOutcome(CurrentProviderSubmissionState(result["state"]),
                result["execution_started"], result["physical_finished"])
        except Exception:
            return CurrentProviderSubmissionOutcome(CurrentProviderSubmissionState.UNKNOWN, None, None)

    def wait(
        self, owner: RuntimeTaskOwner, token: RuntimeAttemptToken,
        timeout_seconds: float | None = None,
    ) -> dict[str, Any]:
        self._require_attempt(owner, token)
        return self._invoke("wait", token.execution_id, token.attempt_id,
                            timeout_seconds=timeout_seconds)

    def completion_signal(self, owner: RuntimeTaskOwner, token: RuntimeAttemptToken):
        """Park a logical turn until its exact physical attempt has settled."""
        self._require_attempt(owner, token)
        return self._invoke("completion_signal", token.execution_id, token.attempt_id)

    def reconcile_furnace(self, owner, token):
        from .furnace_client import FurnaceTransportError, _FurnaceInvocation

        self._require_attempt(owner, token)
        if owner.attempt(token).status is not RuntimeAttemptStatus.UNKNOWN:
            return None
        with self._runtime._lock:
            record = self._runtime._jobs.get(f"{token.execution_id}\0{token.attempt_id}")
            if record is None or record.furnace_snapshot is None or not record.logical_finished.done():
                return None
            invocation = record.resource_provider
            if record.physical_finished.done() and not record.furnace_unknown:
                output, error = (record.output or record.late_output or {}), (record.error or record.late_error or {})
                if type(invocation) is not _FurnaceInvocation:
                    if record.furnace_started:
                        return None
                    # The broker sets resource_provider before any invocation can submit.
                    return {"effect": "not_executed", "physical_finished": True, "physically_started": False, "usage": {}}
                effect = invocation.effect
                if effect == "not_started" and not invocation.submitted:
                    effect = "not_executed"
                return {"effect": effect, "physical_finished": True,
                        "physically_started": invocation.physical_started,
                        "usage": output.get("usage", error.get("usage"))}
            if type(invocation) is not _FurnaceInvocation:
                return None
        try:
            proof = invocation.reconcile()
        except FurnaceTransportError:
            return None
        with self._runtime._lock:
            if invocation.physical_done and not record.physical_finished.done():
                record.physical_finished.set_result(None)
            record.furnace_started |= invocation.physical_started
        return proof

    def furnace_delivery_deadline(self, owner, token):
        from .furnace_client import _FurnaceInvocation

        self._require_attempt(owner, token)
        with self._runtime._lock:
            record = self._runtime._jobs.get(f"{token.execution_id}\0{token.attempt_id}")
            invocation = None if record is None else record.resource_provider
            if type(invocation) is _FurnaceInvocation:
                return invocation.receipt_deadline, invocation.delivery_obsolete
        return None, False

    def abandon_furnace_delivery(self, owner, token):
        self._require_attempt(owner, token)
        if owner.attempt(token).status is not RuntimeAttemptStatus.UNKNOWN:
            return False
        result = self._invoke("abandon_model_delivery", token.execution_id, token.attempt_id, owner=owner, token=token)
        if not (result.get("consumed") or result.get("already_consumed")):
            return False
        with self._lock:
            self._attempts.pop((token.execution_id, token.attempt_id), None)
        return True

    def cancel(self, owner: RuntimeTaskOwner, token: RuntimeAttemptToken) -> dict[str, Any]:
        self._require_attempt(owner, token)
        return self._invoke("cancel", token.execution_id, token.attempt_id)

    def consume_terminal(self, owner: RuntimeTaskOwner, token: RuntimeAttemptToken) -> dict[str, Any]:
        self._require_attempt(owner, token)
        result = self._invoke("consume_terminal", token.execution_id, token.attempt_id)
        with self._lock:
            self._consumed.add((token.execution_id, token.attempt_id))
        return result

    def release_session(self, owner: RuntimeTaskOwner) -> dict[str, Any]:
        execution_id = owner.snapshot().version.execution_id
        with self._lock:
            if any(bound[0] is not owner for key, bound in self._attempts.items()
                   if key[0] == execution_id):
                raise RuntimeError("provider session has a different owner")
            result = self._invoke("release_session", execution_id)
            # An empty broker session is not proof that an uncertain owner
            # attempt settled. Keep its single-use identity until reconciliation.
            if result.get("released") and owner.snapshot().open_attempt_count == 0:
                self._attempts = {key: bound for key, bound in self._attempts.items()
                                  if key[0] != execution_id}
                self._consumed = {key for key in self._consumed if key[0] != execution_id}
            return result

    def stop(self, *, interrupt=None) -> None:
        self._invoke("stop", interrupt=interrupt)

    def retire(self) -> int:
        result = _retire_current_owned_runtime(self._runtime, self._production_kernel, self)
        with self._lock:
            self._attempts.clear()
            self._consumed.clear()
            self._bound = False
        return result
