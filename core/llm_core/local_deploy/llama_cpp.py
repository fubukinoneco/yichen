from __future__ import annotations

import math
import threading
from copy import deepcopy
from dataclasses import dataclass, field
from pathlib import Path
from time import monotonic
from typing import Any, Callable

from pydantic import ValidationError

from core.shared.local_llm.server import LocalLlamaServerError
from core.shared.local_llm.supervisor import LocalLlamaSupervisor

from ..artifacts import ArtifactManager
from ..contracts import (
    ChannelConfig,
    ChatOutput,
    ErrorInfo,
    LLMParameters,
    LLMRequest,
    Operation,
    ReasoningOutputItem,
    RuntimeConfig,
    TextOutputItem,
    ToolChoiceMode,
    UsageInfo,
)
from ..remote_call.base import ProviderAdapter, ProviderError, ProviderEvent, ProviderResult, chat_model_defaults, is_private_model_invocation
from ..remote_call.http_transport import (
    _ProviderRequestBudget,
    current_provider_cancellation_check,
    current_provider_request_budget,
)


_SUPPORTED_PARAMETERS = frozenset({
    "temperature", "top_p", "max_tokens", "stop", "response_format",
})
_UNCONFIGURED_MESSAGE = (
    "The local llama engine is unavailable: host-owned asset roots are not configured."
)
_ENGINE_MESSAGE = "The local llama engine could not complete the operation."
_RESPONSE_MESSAGE = "The local llama engine returned an unsupported or malformed response."


@dataclass(frozen=True, slots=True)
class LocalLlamaPaths:
    """Host-supplied roots; validation neither resolves nor creates paths."""

    resource_root: Path
    model_asset_root: Path | None = None

    def __post_init__(self) -> None:
        if not isinstance(self.resource_root, Path) or not self.resource_root.is_absolute():
            raise ValueError("Local llama resource_root must be an absolute Path.")
        if self.model_asset_root is not None and (
            not isinstance(self.model_asset_root, Path)
            or not self.model_asset_root.is_absolute()
        ):
            raise ValueError("Local llama model_asset_root must be an absolute Path.")


@dataclass(frozen=True, slots=True)
class _RuntimeSettings:
    worker_threads: int
    request_timeout_seconds: float
    generation_read_timeout_seconds: float


def _error(
    code: str,
    message: str,
    *,
    retryable: bool = False,
    status_code: int | None = None,
) -> ProviderError:
    return ProviderError(
        ErrorInfo(code=code, module="LOCAL", message=message, retryable=retryable),
        status_code=status_code,
    )


def _cancelled_error() -> ProviderError:
    return ProviderError(ErrorInfo(
        code="TASK-CANCELLED", module="TASK", message="provider request cancelled",
    ))


def _total_budget_error() -> ProviderError:
    return ProviderError(ErrorInfo(
        code="QUEUE-003",
        module="QUEUE",
        message="provider request exceeded its total timeout budget",
        retryable=True,
        details={"timeout_subtype": "total_budget"},
    ))


def _shutdown_error() -> ProviderError:
    return _error(
        "llm.local.shutdown_incomplete",
        "Local llama shutdown is incomplete; the engine remains unavailable.",
    )


def _copy_error(error: ProviderError) -> ProviderError:
    return ProviderError(
        error.error.model_copy(deep=True),
        status_code=error.status_code,
        retry_after=error.retry_after,
    )


def _engine_call(
    operation: Callable[[], Any],
    *,
    failure_code: str = "llm.local.request_failed",
) -> Any:
    try:
        return operation()
    except LocalLlamaServerError as exc:
        # Shared details may contain response text or filesystem paths.
        raise _error(
            exc.code,
            _ENGINE_MESSAGE,
            retryable=exc.retryable,
            status_code=exc.status_code,
        ) from None
    except Exception:
        raise _error(failure_code, _ENGINE_MESSAGE) from None


def _response_error() -> ProviderError:
    return _error("llm.local.response_invalid", _RESPONSE_MESSAGE)


class _InvocationCancellation(threading.Event):
    """Latch the trusted attempt budget, including at supervisor admission.

    The synchronous is_set check matters: a polling thread alone could miss
    cancellation between adapter acceptance and supervisor._begin_invocation.
    This check only latches the Event; it never closes anything while the
    supervisor holds its state lock.
    """

    def __init__(self, budget: _ProviderRequestBudget | None, deadline: float) -> None:
        super().__init__()
        self.budget = budget
        self.deadline = deadline
        self._reason_lock = threading.Lock()
        self._reason: ProviderError | None = None

    @property
    def reason(self) -> ProviderError | None:
        with self._reason_lock:
            return self._reason

    def cancel(self, reason: ProviderError) -> None:
        with self._reason_lock:
            if self._reason is None:
                self._reason = reason
            super().set()

    def poll(self) -> ProviderError | None:
        reason = self.reason
        if reason is not None:
            return reason
        try:
            check = self.budget.cancellation_check if self.budget is not None else None
            if check is not None and check():
                reason = _cancelled_error()
            elif self.deadline <= monotonic():
                reason = _total_budget_error()
        except Exception:
            # A broken host callback must not permit native work or expose details.
            reason = _error("llm.local.request_failed", _ENGINE_MESSAGE)
        if reason is not None:
            self.cancel(reason)
        return self.reason

    def is_set(self) -> bool:
        self.poll()
        return super().is_set()


@dataclass(eq=False, slots=True)
class _Invocation:
    key: str
    cancellation: _InvocationCancellation
    done: threading.Event = field(default_factory=threading.Event)
    watcher: threading.Thread | None = None
    cleanup_failure: ProviderError | None = None


class LocalLlamaAdapter(ProviderAdapter):
    provider_id = "yichen_local"
    operations = frozenset({Operation.CHAT})

    def __init__(
        self,
        channel: ChannelConfig,
        runtime: RuntimeConfig,
        artifacts: ArtifactManager,
        *,
        paths: LocalLlamaPaths | None = None,
    ) -> None:
        super().__init__(channel, runtime, artifacts)
        self.paths = paths
        # ChannelConfig enforces the managed single-model, single-worker identity.
        self._model = channel.models[0]
        # No lifecycle lock spans chat/generation or a watcher join.
        self._lifecycle_lock = threading.RLock()
        self._accepting = False
        self._failure: ProviderError | None = None
        self._invocation: _Invocation | None = None
        self._supervisor = (
            _engine_call(
                lambda: LocalLlamaSupervisor(
                    paths.resource_root,
                    model_asset_root=paths.model_asset_root,
                ),
                failure_code="llm.local.configuration_invalid",
            )
            if paths is not None
            else None
        )
        if self._supervisor is not None:
            # Shared start enables acceptance; it does not launch a process.
            self._start()

    def execute(
        self,
        request: LLMRequest,
        progress: Callable[[ProviderEvent], None] | None = None,
        resume_state: dict[str, Any] | None = None,
    ) -> ProviderResult:
        del progress
        # Capture in the provider thread, not in the new watcher thread. Never
        # obtain cancellation, deadlines, or roots from request metadata/options.
        budget = current_provider_request_budget()
        configured_timeout = float(self.runtime.retry.timeout_seconds)
        if budget is None:
            budget = _ProviderRequestBudget(
                deadline=monotonic() + configured_timeout,
                cancellation_check=current_provider_cancellation_check(),
            )
        cancellation = _InvocationCancellation(budget, budget.deadline)
        reason = cancellation.poll()
        if reason is not None:
            raise _copy_error(reason) from None
        if resume_state:
            raise _error("llm.request_invalid", "Local llama does not support resuming requests.")
        messages = self._messages(request)
        parameters = self._parameters(request)
        with self._lifecycle_lock:
            # Recheck after conversion/permit waiting and after any completed
            # reconnect. A previously cancelled host attempt cannot be revived.
            reason = cancellation.poll()
            if reason is not None:
                raise _copy_error(reason) from None
            supervisor = self._supervisor
            if supervisor is None:
                raise _error("llm.local.configuration_invalid", _UNCONFIGURED_MESSAGE)
            if not self._accepting:
                if self._failure is not None:
                    raise _copy_error(self._failure) from None
                raise _error("llm.local.runtime_stopped", "The local llama engine is unavailable.")
            if self._invocation is not None:
                # The managed channel already owns admission/queuing. Do not add
                # a second queue for overlapping direct calls to this adapter.
                raise _error(
                    "llm.local.request_failed",
                    "The local llama engine is already handling a request.",
                    retryable=True,
                )
            invocation = _Invocation(request.request_id, cancellation)
            self._invocation = invocation

        value: Any = None
        engine_failure: ProviderError | None = None
        try:
            self._start_watcher(invocation)
            self._poll_invocation(invocation)
            if cancellation.reason is None:
                remaining = max(0.001, cancellation.deadline - monotonic())
                timeout = min(budget.owner_io_timeout or configured_timeout, remaining)
                settings = _RuntimeSettings(
                    worker_threads=self.runtime.worker_threads,
                    request_timeout_seconds=timeout,
                    generation_read_timeout_seconds=remaining if budget.owner_read_deadline else timeout,
                )
                # The session's HTTP timeouts are per phase (and warm sessions
                # retain them). The Event/watchdog enforce the one captured
                # absolute deadline across asset loading, startup and generation.
                value = _engine_call(lambda: supervisor.chat(
                    self._model.provider_model,
                    messages,
                    parameters,
                    invocation_key=invocation.key,
                    cancellation=cancellation,
                    channel=self.channel,
                    runtime=settings,
                ))
        except ProviderError as exc:
            engine_failure = exc
        finally:
            try:
                # Also catch expiry/cancellation when chat returns before the
                # polling thread is scheduled, including an apparent success.
                self._poll_invocation(invocation)
            finally:
                invocation.done.set()
                try:
                    if invocation.watcher is not None:
                        invocation.watcher.join()
                finally:
                    with self._lifecycle_lock:
                        if self._invocation is invocation:
                            self._invocation = None

        if invocation.cleanup_failure is not None:
            raise _copy_error(invocation.cleanup_failure) from None
        if cancellation.reason is not None:
            raise _copy_error(cancellation.reason) from None
        if engine_failure is not None:
            raise engine_failure from None
        return self._result(value)

    def _messages(self, request: LLMRequest) -> list[dict[str, str]]:
        if (
            request.route.channel_id != self.channel.channel_id
            or request.route.model_id != self._model.model_id
        ):
            raise _error("llm.request_invalid", "The request does not match the local llama route.")
        if request.operation != Operation.CHAT or request.stream:
            raise _error("llm.request_invalid", "Local llama supports non-streaming text chat only.")
        if request.tools or request.tool_choice.mode != ToolChoiceMode.AUTO:
            raise _error("llm.request_invalid", "Local llama does not support tools.")
        if any(
            getattr(request.input, name) is not None
            for name in ("texts", "query", "documents", "prompt", "media", "text")
        ) or not request.input.messages:
            raise _error("llm.request_invalid", "Local llama accepts chat messages only.")
        converted: list[dict[str, str]] = []
        for message in request.input.messages:
            if (
                message.role not in {"system", "user", "assistant"}
                or message.tool_calls
                or message.tool_call_id is not None
            ):
                raise _error("llm.request_invalid", "Local llama does not support tool-call history.")
            if any(
                part.type != "text" or not isinstance(part.text, str)
                for part in message.content
            ):
                raise _error("llm.request_invalid", "Local llama accepts text message content only.")
            # Do not serialize or forward original provenance fields.
            converted.append({
                "role": message.role,
                "content": "".join(part.text or "" for part in message.content),
            })
        return converted

    def _parameters(self, request: LLMRequest) -> dict[str, Any]:
        defaults = deepcopy(chat_model_defaults(self._model.default_parameters))
        default_options = defaults.pop("provider_options", {})
        defaults.pop("artifact_policy", None)
        fields = request.parameters.model_dump(
            exclude_none=True,
            exclude={"provider_options", "artifact_policy"},
        )
        effective: dict[str, Any] = {}
        options = dict(request.parameters.provider_options)
        think = options.pop("think", None) if is_private_model_invocation() else None
        if think is not None and type(think) is not bool:
            raise _error("llm.request_invalid", "Local llama received unsupported thinking options.")
        for source in (defaults, default_options, options, fields):
            if not isinstance(source, dict) or set(source) - _SUPPORTED_PARAMETERS:
                raise _error("llm.request_invalid", "Local llama received unsupported parameters.")
            effective.update(source)
        try:
            parameters = LLMParameters.model_validate(effective)
        except (ValidationError, TypeError, ValueError):
            raise _error("llm.request_invalid", "Local llama sampling or response format is invalid.") from None
        if any(
            value is not None and not math.isfinite(value)
            for value in (parameters.temperature, parameters.top_p)
        ):
            raise _error("llm.request_invalid", "Local llama sampling or response format is invalid.")
        wire = {
            name: getattr(parameters, name)
            for name in ("temperature", "top_p", "max_tokens", "stop")
            if getattr(parameters, name) is not None
        }
        if think is not None:
            wire["think"] = think
        response_format = parameters.response_format
        if isinstance(response_format, str):
            wire["response_format"] = {
                "type": "text" if response_format == "text" else "json_object",
            }
        elif response_format is not None:
            if response_format["type"] == "json_object":
                wire["response_format"] = {"type": "json_object"}
            else:
                wire["response_format"] = {
                    "type": "json_schema",
                    "json_schema": {
                        name: deepcopy(response_format[name])
                        for name in ("name", "strict", "schema")
                    },
                }
        return wire

    @staticmethod
    def _result(value: Any) -> ProviderResult:
        if not isinstance(value, dict) or set(value) - {"data", "artifacts", "usage"}:
            raise _response_error()
        if value.get("artifacts", []) != []:
            raise _response_error()
        data = value.get("data")
        if not isinstance(data, dict) or set(data) - {
            "text", "reasoning", "finish_reason", "provider_response_id",
        }:
            raise _response_error()
        if not isinstance(data.get("text"), str):
            raise _response_error()
        for name in ("reasoning", "finish_reason", "provider_response_id"):
            if data.get(name) is not None and not isinstance(data[name], str):
                raise _response_error()
        if data.get("finish_reason") in {"tool_calls", "function_call"}:
            raise _response_error()
        raw_usage = value.get("usage")
        usage = None
        if raw_usage is not None:
            if not isinstance(raw_usage, dict) or set(raw_usage) - {
                "input_tokens", "output_tokens", "total_tokens", "provider_usage",
            }:
                raise _response_error()
            try:
                usage = UsageInfo.model_validate(deepcopy(raw_usage), strict=True)
            except (ValidationError, TypeError, ValueError):
                raise _response_error() from None
            if any(
                count is not None and count < 0
                for count in (usage.input_tokens, usage.output_tokens, usage.total_tokens)
            ):
                raise _response_error()
        items: list[TextOutputItem | ReasoningOutputItem] = []
        if data.get("reasoning"):
            items.append(ReasoningOutputItem(text=data["reasoning"]))
        items.append(TextOutputItem(text=data["text"]))
        return ProviderResult(
            data=ChatOutput(
                items=items,
                finish_reason=data.get("finish_reason"),
                provider_response_id=data.get("provider_response_id"),
            ).to_event_data(),
            usage=usage,
        )

    def _start_watcher(self, invocation: _Invocation) -> None:
        try:
            watcher = threading.Thread(
                target=self._watch_budget,
                args=(invocation,),
                name="llm-core-local-llama-watchdog",
                daemon=False,
            )
            watcher.start()
            invocation.watcher = watcher
        except Exception:
            raise _error("llm.local.request_failed", _ENGINE_MESSAGE) from None

    def _watch_budget(self, invocation: _Invocation) -> None:
        while not invocation.done.is_set():
            self._poll_invocation(invocation)
            if invocation.cancellation.reason is not None:
                return
            invocation.done.wait(min(
                0.05,
                max(0.0, invocation.cancellation.deadline - monotonic()),
            ))

    def _poll_invocation(self, invocation: _Invocation) -> None:
        if invocation.cancellation.poll() is not None:
            self._retire_invocation(invocation)

    def _retire_invocation(self, invocation: _Invocation) -> None:
        with self._lifecycle_lock:
            # Object identity, not merely request_id: even a reused request_id
            # cannot let an old watcher retire a post-reconnect successor.
            if self._invocation is not invocation:
                return
            supervisor = self._supervisor
            if supervisor is None:
                return
            # poll() latched the cancellation Event BEFORE interruption. Admission
            # remains locked until cleanup is confirmed; no generation holds it.
            try:
                _engine_call(
                    lambda: supervisor.interrupt_current(invocation.key),
                    failure_code="llm.local.shutdown_incomplete",
                )
            except ProviderError:
                failure = _shutdown_error()
                self._accepting = False
                self._failure = failure
                self._invocation = None
                invocation.cleanup_failure = failure
                return
            try:
                # interrupt_current returns only a bool. Obtain the actual close
                # report while this invocation still exclusively owns admission.
                # This is also safe before _begin_invocation: its Event is set.
                self._stop()
                self._start()
            except ProviderError as exc:
                invocation.cleanup_failure = exc

    def _start(self) -> None:
        if self._supervisor is None:
            return
        try:
            _engine_call(self._supervisor.start, failure_code="llm.local.configuration_invalid")
        except ProviderError as exc:
            self._accepting = False
            self._failure = exc
            raise
        self._failure = None
        self._accepting = True

    def _stop(self) -> None:
        self._accepting = False
        invocation = self._invocation
        if invocation is not None:
            invocation.cancellation.poll()
            invocation.cancellation.cancel(_error(
                "llm.local.request_cancelled",
                "The local llama request was retired.",
                retryable=True,
            ))
        # Invalidate watchers before closing/reopening, including pending chat
        # calls which have not reached the supervisor's _begin_invocation yet.
        self._invocation = None
        if self._supervisor is None:
            return
        try:
            report = _engine_call(
                self._supervisor.close,
                failure_code="llm.local.shutdown_incomplete",
            )
            if (
                not isinstance(report, dict)
                or report.get("stopped") is not True
                or report.get("cleanup_complete") is not True
            ):
                raise _shutdown_error()
        except ProviderError:
            failure = _shutdown_error()
            self._failure = failure
            if invocation is not None:
                invocation.cleanup_failure = failure
            raise failure from None
        self._failure = None

    def reconnect(self) -> None:
        with self._lifecycle_lock:
            self._stop()
            # Never replace the supervisor or accept work without confirmed cleanup.
            self._start()

    def close(self) -> None:
        with self._lifecycle_lock:
            self._stop()

    def health(self) -> dict[str, Any]:
        with self._lifecycle_lock:
            base = {"provider_id": self.provider_id, "channel_id": self.channel.channel_id}
            if self._supervisor is None:
                return {
                    **base, "status": "unconfigured",
                    "error_code": "llm.local.configuration_invalid",
                    "error": _UNCONFIGURED_MESSAGE,
                }
            if self._failure is not None:
                return {
                    **base, "status": "error",
                    "error_code": self._failure.error.code,
                    "error": self._failure.error.message,
                }
            if not self._accepting:
                return {
                    **base, "status": "unavailable",
                    "error_code": "llm.local.runtime_stopped",
                    "error": "The local llama engine is unavailable.",
                }
            try:
                reason = _engine_call(
                    lambda: self._supervisor.route_unavailable_reason(self._model.provider_model),
                    failure_code="llm.local.configuration_invalid",
                )
            except ProviderError as exc:
                return {
                    **base, "status": "error",
                    "error_code": exc.error.code, "error": exc.error.message,
                }
            if reason is not None:
                return {
                    **base, "status": "unavailable", "error_code": reason,
                    "error": "Local llama assets are unavailable.",
                }
            return {**base, "status": "ready"}
