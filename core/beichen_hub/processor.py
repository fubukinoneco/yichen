from __future__ import annotations

from collections.abc import Callable, Mapping
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import asdict, dataclass, field
from typing import TYPE_CHECKING, Any, Protocol

from core.llm_core.llm_manager import RouteSnapshot

from .contracts import (
    HubResponse,
    HubResponseItem,
    HubResponseKind,
    HubRunPhase,
    HubRunState,
    InboundEvent,
    InvocationId,
    LogicalWorkThreadRef,
    RunId,
    RunDirective,
)

if TYPE_CHECKING:
    from core.llm_core.remote_call.providers.deepseek.continuation import DeepSeekToolContinuation
    from .agent.request_builder import AgentRouteOutputLimit
    from .information_control import ModelVisibleInformation
    from .capabilities.provider import GovernanceCallerBinding
    from .contracts.managed_child import (
        ManagedChildBinding, ManagedChildRunEvidence, ManagedChildTerminalReceipt,
    )


class RunCancelledError(RuntimeError):
    pass


class RunSafeBoundaryRequested(RuntimeError):
    def __init__(self, reason: str) -> None:
        super().__init__(reason)
        self.reason = reason


@dataclass(frozen=True, slots=True)
class RunModelSnapshot:
    primary: Mapping[str, Any] | None
    vision: Mapping[str, Any] | None
    routes: RouteSnapshot | None = field(repr=False)
    stt: Mapping[str, Any] | None = None
    tts: Mapping[str, Any] | None = None
    tool_continuation: DeepSeekToolContinuation | None = field(default=None, repr=False, compare=False)
    chat_output_limit: AgentRouteOutputLimit | None = None
    chat_carries_tool_transcript: bool = False

    def interaction_binding(self, run_id: RunId, interaction_id: str) -> str | None:
        if self.routes is None or not self.primary or not self.primary.get("enabled", True):
            return None
        return self.routes.interaction_binding({
            "run": run_id, "wait": interaction_id,
            "roles": [dict(role) if role is not None else None
                      for role in (self.primary, self.vision, self.stt, self.tts)],
            "output_limit": asdict(self.chat_output_limit) if self.chat_output_limit is not None else None,
        })


_RUN_MODELS = ContextVar("beichen_run_models", default=None)


@contextmanager
def capture_run_model_scope(context: RunContext):
    token = _RUN_MODELS.set(context)
    try:
        yield
    finally:
        _RUN_MODELS.reset(token)


def current_run_model_scope(run_id: RunId) -> RunContext | None:
    context = _RUN_MODELS.get()
    if context is not None and context.model_snapshot is not None and context.run_state.run_id == run_id:
        return context
    return None


@dataclass(frozen=True, slots=True)
class RunContext:
    run_state: HubRunState
    root_event: InboundEvent
    trigger_event: InboundEvent
    generation: int
    _advance_phase: Callable[[HubRunPhase, InvocationId | None], HubRunState]
    _publish: Callable[
        [
            HubResponseKind,
            list[HubResponseItem],
            Mapping[str, Any] | None,
            str | None,
        ],
        HubResponse | None,
    ]
    _is_cancelled: Callable[[], bool]
    model_visible_information: ModelVisibleInformation | None = None
    resumed_root_information: ModelVisibleInformation | None = field(default=None, repr=False, kw_only=True)
    logical_work_thread: LogicalWorkThreadRef | None = None
    budget_owner_run_id: RunId | None = None
    managed_child_binding: ManagedChildBinding | None = None
    governance_caller_binding: GovernanceCallerBinding | None = None
    managed_child_terminals: tuple[ManagedChildTerminalReceipt, ...] = ()
    model_snapshot: RunModelSnapshot | None = field(default=None, repr=False)
    _record_managed_child_evidence: Callable[[ManagedChildRunEvidence], None] | None = None
    _has_later_input: Callable[[], bool] = lambda: False
    _next_later_input: Callable[[], tuple[str, str] | None] = lambda: None
    _is_auxiliary_attention: Callable[[], bool] = lambda: False
    _safe_boundary_reason: Callable[[], str | None] = lambda: None
    _begin_effect: Callable[[], str | None] = lambda: None
    _inherit_later_input_work_thread: Callable[[RunId], LogicalWorkThreadRef | None] = (
        lambda _run_id: None
    )

    def advance_phase(
        self,
        phase: HubRunPhase,
        *,
        current_invocation_id: InvocationId | None = None,
    ) -> HubRunState:
        self.raise_if_cancelled()
        return self._advance_phase(phase, current_invocation_id)

    def publish(
        self,
        kind: HubResponseKind,
        items: list[HubResponseItem],
        *,
        metadata: Mapping[str, Any] | None = None,
        emission_key: str | None = None,
    ) -> HubResponse | None:
        self.raise_if_cancelled()
        return self._publish(kind, items, metadata, emission_key)

    def is_cancelled(self) -> bool:
        return self._is_cancelled()

    def record_managed_child_evidence(self, evidence: ManagedChildRunEvidence) -> None:
        if self._record_managed_child_evidence is not None:
            self.raise_if_cancelled()
            self._record_managed_child_evidence(evidence)

    def raise_if_cancelled(self) -> None:
        if self.is_cancelled():
            raise RunCancelledError("run generation is no longer active")

    def has_later_input(self) -> bool:
        return self._has_later_input()

    def next_later_input(self) -> tuple[str, str] | None:
        """Return the next durable same-path Run and its root event."""

        return self._next_later_input()

    def is_auxiliary_attention(self) -> bool:
        return self._is_auxiliary_attention()

    def safe_boundary_reason(self) -> str | None:
        return self._safe_boundary_reason()

    def begin_effect(self) -> str | None:
        """Linearize a model/tool effect against later input and model switching."""

        self.raise_if_cancelled()
        return self._begin_effect()

    def inherit_later_input_work_thread(
        self,
        target_run_id: RunId,
    ) -> LogicalWorkThreadRef | None:
        """Explicitly transfer this work-thread identity to a same-path handoff."""

        return self._inherit_later_input_work_thread(target_run_id)


class RunProcessor(Protocol):
    def process(self, context: RunContext) -> RunDirective:
        ...


class ManagedRuntimeComponent(Protocol):
    @property
    def component_name(self) -> str:
        ...

    def start(self) -> None:
        ...

    def stop(self) -> None:
        ...

    def health(self) -> Mapping[str, Any]:
        ...


class RuntimeEventSource(Protocol):
    @property
    def component_name(self) -> str:
        ...

    def start(
        self,
        *,
        submit_event: Callable[[Any], Any],
        get_run: Callable[[RunId], HubRunState],
    ) -> None:
        ...

    def stop(self) -> None:
        ...

    def health(self) -> Mapping[str, Any]:
        ...
