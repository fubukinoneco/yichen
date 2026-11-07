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

    def resolve_route(self, request: RouteRequest, *, default_route=None) -> dict[str, str]:
        return self._invoke("resolve_route", request, default_route=default_route)

    def route_definitions(self):
        return self._invoke("route_definitions")

    def materialize_inputs(
        self, *, execution_id: str, task_files: Sequence[TaskFileBinding] = (),
        asset_bindings: Sequence[AssetBinding] = (),
    ) -> MaterializedProviderInputs:
        return self._host._managed_input_materializer.materialize_task_inputs(
            execution_id=execution_id, task_files=task_files, asset_bindings=asset_bindings,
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
