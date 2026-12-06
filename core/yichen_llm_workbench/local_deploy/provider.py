from __future__ import annotations

import threading
from typing import Any

from ..contracts import (
    ChannelConfig,
    JobRequest,
    LOCAL_LLAMA_ADAPTER,
    ModelSpec,
    Operation,
    RuntimeConfig,
)
from ..providers import (
    ProviderAbortResult,
    ProviderExecutionError,
    merged_provider_parameters,
)
from .server import LocalLlamaServerError
from .supervisor import LocalLlamaSupervisor


class LocalLlamaProviderClient:
    """Per-job provider facade over the shared local llama.cpp supervisor."""

    def __init__(
        self,
        channel: ChannelConfig,
        runtime: RuntimeConfig,
        supervisor: LocalLlamaSupervisor,
    ) -> None:
        if channel.adapter != LOCAL_LLAMA_ADAPTER or not channel.system_managed:
            raise ValueError("local provider requires the built-in llama.cpp channel")
        self.channel = channel
        self.runtime = runtime
        self.supervisor = supervisor
        self._invocation_id: str | None = None
        self._cancellation = threading.Event()
        self._abort_lock = threading.Lock()
        self._abort_result: ProviderAbortResult | None = None
        self._wire_observer = None

    def bind_wire_observer(self, observer) -> None:
        if not callable(observer) or self._wire_observer is not None:
            raise ValueError("provider wire observer must be bound once")
        self._wire_observer = observer

    def bind_execution_context(
        self,
        invocation_id: str,
        cancellation: threading.Event,
    ) -> None:
        self._invocation_id = invocation_id
        self._cancellation = cancellation

    def execute(self, request: JobRequest, model: ModelSpec) -> dict[str, Any]:
        if request.operation != Operation.CHAT:
            raise ProviderExecutionError(
                "llm.operation_unsupported",
                "the built-in local models currently support chat operations only",
            )
        if model.provider_model != model.model_id:
            raise ProviderExecutionError(
                "llm.local.model_identity_invalid",
                "the built-in local model identity is invalid",
            )
        try:
            parameters = self._parameters(model, request)
            interactive = getattr(self._wire_observer, "interactive", None)
            if interactive is not None and interactive.output_limit is not None:
                parameters["max_tokens"] = interactive.output_limit
            return self.supervisor.chat(
                model.provider_model,
                request.input.get("messages"),
                parameters,
                invocation_key=self._invocation_id or request.key,
                cancellation=self._cancellation,
                channel=self.channel,
                runtime=self.runtime,
                **({"wire_observer": self._wire_observer} if self._wire_observer is not None else {}),
            )
        except LocalLlamaServerError as error:
            raise ProviderExecutionError(
                error.code,
                error.detail,
                retryable=error.retryable,
                status_code=error.status_code,
            ) from error

    def close(self) -> None:
        # The workbench owns the shared process; per-job clients release no process.
        return

    def abort(self) -> ProviderAbortResult:
        with self._abort_lock:
            if self._abort_result is not None:
                return self._abort_result
            self._cancellation.set()
            invocation_id = self._invocation_id
            if invocation_id is None:
                result = ProviderAbortResult(
                    provider_interrupted=True,
                    resources_released=True,
                    diagnostic="llm.provider_abort_no_active_execution",
                )
            else:
                try:
                    interrupted = self.supervisor.interrupt_current(invocation_id)
                except (OSError, RuntimeError):
                    result = ProviderAbortResult(
                        provider_interrupted=False,
                        resources_released=False,
                        diagnostic="llm.local_provider_abort_failed",
                    )
                else:
                    result = ProviderAbortResult(
                        provider_interrupted=True,
                        resources_released=True,
                        diagnostic=(
                            "llm.local_provider_abort_completed"
                            if interrupted
                            else "llm.provider_abort_no_active_execution"
                        ),
                    )
            self._abort_result = result
            return result

    @staticmethod
    def _parameters(model: ModelSpec, request: JobRequest) -> dict[str, Any]:
        parameters = merged_provider_parameters(model, request)
        response_format = parameters.get("response_format")
        if isinstance(response_format, str):
            if response_format in {"json", "json_object"}:
                parameters["response_format"] = {"type": "json_object"}
            elif response_format == "text":
                parameters["response_format"] = {"type": "text"}
            else:
                raise ProviderExecutionError(
                    "llm.request_invalid",
                    "response_format string must be 'json', 'json_object', or 'text'",
                )
        return parameters
