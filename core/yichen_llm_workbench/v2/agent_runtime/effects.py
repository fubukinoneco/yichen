"""Private conversation capability over the already-running effect harness."""

from __future__ import annotations

from collections.abc import Callable, Generator
from concurrent.futures import Future
from dataclasses import replace
from functools import partial
from typing import TYPE_CHECKING, Literal, ParamSpec, Protocol, TypeVar

from ..task_runtime_budget import BudgetEffectKind, current_child_tranche_limits
from ..task_runtime_coordinator import CurrentBudgetExhausted, CurrentTaskCancelled, _CurrentProviderFailure
from ..task_runtime_state import RuntimeAttemptKind, RuntimeAttemptStatus
from ..task_runtime_tools import tool_outcome_is_resolved
from ..tools.execution_context import ToolExecutionContextError

if TYPE_CHECKING:
    from ..budget import BudgetLimitVector, SettlementDisposition
    from ..contracts import ArtifactRef, BudgetVector
    from ..measurements import MeasuredBudgetVector
    from ..provider_media import MaterializedProviderInputs
    from ..task_runtime_budget import RuntimeBudgetSettlement
    from ..task_runtime_coordinator import CurrentTaskCoordinator, CurrentToolEffect
    from ..task_runtime_state import RuntimeAttemptToken, RuntimeDataRef
    from ..task_runtime_tools import CurrentToolResult
    from .codec import InteractiveToolCall
    from .context_media import PdfContextCost
    from .contracts import InteractiveAttachmentSource
    from .runtime import _Turn


__all__ = ["CurrentBudgetExhausted", "CurrentTaskCancelled", "InteractiveEffectPort", "InteractiveProviderFailure"]
InteractiveProviderFailure = _CurrentProviderFailure
_P = ParamSpec("_P")
_T = TypeVar("_T")


class _EffectRecord(Protocol):
    def __call__(self, turn: _Turn, kind: str, payload: dict, *, attempt_id: str) -> RuntimeDataRef | None: ...


class _ToolEffect(Protocol):
    def __call__(self, turn: _Turn, call: InteractiveToolCall, *, record: _EffectRecord,
                 authorize_dispatch: Callable[[], bool]) -> CurrentToolEffect: ...


class _ToolDispatchScope(Protocol):
    def __call__(self, execute: _ToolEffect, turn: _Turn, call: InteractiveToolCall, *, record: _EffectRecord,
                 authorize_dispatch: Callable[[], bool]) -> CurrentToolEffect: ...


class InteractiveEffectPort:
    """Give the conversation driver no Task admission, journal, or raw worker handles."""

    def __init__(self, coordinator: CurrentTaskCoordinator) -> None:
        self._harness = coordinator

    @property
    def owner_epoch(self) -> str:
        return self._harness.registry.owner_epoch

    def submit_turn(self, run: Callable[[_Turn], Generator[Future | None, None, None]], turn: _Turn) -> Future[None]:
        lane = self._harness._main_workers if turn.binding.child is None else self._harness._child_workers
        return lane.submit(run, turn)

    def run_auxiliary(self, run: Callable[_P, _T], *args: _P.args, **kwargs: _P.kwargs) -> Future[_T]:
        return self._harness.scheduler.run_tool(run, *args, **kwargs)

    def run_model(
        self, turn: _Turn, messages: list[dict], parameters: dict, *, record: _EffectRecord,
        kind: Literal["model", "compaction"], native_tool_state: bool = False, admission_tokens: int | None = None,
    ) -> Generator[Future, None, dict]:
        limits = turn.spec.context_limits
        if limits is not None and admission_tokens is not None:
            turn.spec = replace(turn.spec, context_limits=replace(limits,
                request_output_tokens=limits.output_for_input(admission_tokens)))
        try:
            return (yield from self._harness._model(turn, messages, parameters, record=record, output_data=True,
                                                   native_tool_state=native_tool_state, interactive_kind=kind))
        finally:
            if limits is not None and admission_tokens is not None:
                turn.spec = replace(turn.spec, context_limits=limits)

    def run_tool(
        self, turn: _Turn, call: InteractiveToolCall, *, record: _EffectRecord,
        authorize_dispatch: Callable[[], bool], dispatch_scope: _ToolDispatchScope | None, effect_current=None,
    ) -> Future[CurrentToolEffect]:
        # A scope wrapper arms its one-use proof on the same physical worker.
        execute = partial(self._harness._tool_effect, observe_tool=True,
                          **({"effect_current": effect_current} if effect_current is not None else {}))
        runner = execute if dispatch_scope is None else partial(dispatch_scope, execute)
        return self._harness.scheduler.run_tool(runner, turn, call, record=record,
                                                authorize_dispatch=authorize_dispatch)

    def reserve_child(self, turn: _Turn, tranche: BudgetVector) -> tuple[RuntimeAttemptToken, int]:
        return self._harness._claim(turn, RuntimeAttemptKind.CHILD, current_child_tranche_limits(tranche),
                                    BudgetEffectKind.CHILD)

    def dispatch_child(self, turn: _Turn, token: RuntimeAttemptToken, reservation: int) -> None:
        # The caller appends its own durable dispatch fence before this edge.
        self._harness._dispatch(turn, token, reservation)

    def settle_child(self, turn: _Turn, token: RuntimeAttemptToken, reservation: int, usage: MeasuredBudgetVector,
                     disposition: SettlementDisposition, result: RuntimeDataRef, *,
                     provider_reply_usage: BudgetLimitVector | None) -> RuntimeBudgetSettlement:
        return self._harness._settle(turn, token, reservation, usage, disposition, result,
                                     provider_reply_usage=provider_reply_usage)

    def resolve_child(self, turn: _Turn, token: RuntimeAttemptToken, reservation: int, usage: MeasuredBudgetVector,
                      *, provider_reply_usage: BudgetLimitVector, record: _EffectRecord) -> None:
        self._harness._resolve_responsibility(turn, token, reservation, usage, RuntimeAttemptStatus.FAILED, {},
                                               provider_reply_usage=provider_reply_usage, record=record)

    def watch_tool_result(self, turn: _Turn, token: RuntimeAttemptToken,
                          on_result: Callable[[CurrentToolResult], bool]) -> None:
        if self._harness.tools.owns_responsibility(owner=turn.owner, token=token):
            self._harness.kernel.responsibility_observer.watch(owner=turn.owner, token=token, on_result=on_result)

    def read_tool_receipt(self, turn: _Turn, token: RuntimeAttemptToken) -> CurrentToolResult | None:
        try:
            return self._harness.tools.reconcile(owner=turn.owner, token=token)
        except ToolExecutionContextError:
            return None

    def reconcile_tool(self, turn: _Turn, token: RuntimeAttemptToken, reservation: int, result: CurrentToolResult,
                       *, record: _EffectRecord) -> bool:
        outcome = result.outcome
        if outcome is None or not tool_outcome_is_resolved(outcome):
            return False
        state = str(outcome.state)
        self._harness._resolve_responsibility(turn, token, reservation, outcome.cumulative_usage,
            RuntimeAttemptStatus.COMPLETED if state == "succeeded" else RuntimeAttemptStatus.FAILED,
            {"physical_outcome": "succeeded" if state == "succeeded" else "cancelled" if state == "cancelled" else "failed"},
            record=record)
        self._harness.tools.acknowledge_reconciliation(owner=turn.owner, token=token)
        return True

    def materialize_copies(self, turn: _Turn, attachments: tuple[InteractiveAttachmentSource, ...]) -> MaterializedProviderInputs:
        return self._harness.provider.materialize_interactive_copies(execution_id=turn.execution_id, attachments=attachments)

    def materialize_browser_capture(self, turn: _Turn, artifact: ArtifactRef) -> MaterializedProviderInputs:
        return self._harness.provider.materialize_interactive_browser_capture(execution_id=turn.execution_id,
                                                                              artifact=artifact)

    def read_committed_tool_attachment(self, turn: _Turn, artifact: ArtifactRef) -> bytes:
        from ..provider_media import ProviderInputMaterializationError

        if turn.shutdown_requested or artifact not in turn.artifacts:
            raise ProviderInputMaterializationError("tool attachment is not part of the current turn")
        try:
            return self._harness.kernel.artifact_store.read_artifact(turn.execution_id, artifact)
        except (OSError, ToolExecutionContextError):
            raise ProviderInputMaterializationError("current tool attachment readback failed") from None

    def materialize_tool_attachments(self, turn: _Turn, artifacts: tuple[ArtifactRef, ...]) -> MaterializedProviderInputs:
        return self._harness.kernel._provider_runtime_host._managed_input_materializer.materialize_task_artifacts(
            execution_id=turn.execution_id, artifacts=artifacts,
            read_artifact=lambda _, artifact: self.read_committed_tool_attachment(turn, artifact),
        )

    def inspect_context_media(self, turn: _Turn, media: MaterializedProviderInputs) -> Future[dict[str, PdfContextCost]]:
        from .context_media import probe_context_media

        return self.run_auxiliary(probe_context_media, media,
            input_root=self._harness.kernel._provider_runtime_host._asset_manager.input_root,
            cancellation_check=lambda: turn.shutdown_requested)

    def cancel_model(self, turn: _Turn, token: RuntimeAttemptToken) -> None:
        try:
            self._harness.provider.cancel(turn.owner, token)
        except (RuntimeError, KeyError):
            pass  # The shared adapter checks again if registration was in progress.

    def retire_turn(self, turn: _Turn) -> None:
        owner = turn.owner
        if owner is None:
            raise RuntimeError("interactive retirement requires an admitted owner")
        self._harness.provider.release_session(owner)
        if turn.attachments or turn.tool_attachments_staged or turn.spec.furnace_snapshot is not None:
            self._harness.kernel.release_interactive_inputs(turn)
        self._harness.tools.release_task(turn.execution_id)
        owner.retire(expected=owner.snapshot().version, command_id="retire")
        self._harness.kernel.retire_current_task(turn.execution_id, owner)
        self._harness.registry.forget_retired(owner)
