from __future__ import annotations

from dataclasses import dataclass

from .contracts import TaskLifecycleState, canonical_sha256
from .lifecycle import BarrierDomainEvidence, LifecycleController, LifecycleView
from .main_agent import b05_event_registry
from .planning import B05EventCodec
from .steps import (
    B05_TOOL_EFFECT_AUTHORITY_REF,
    CursorKind,
    StepExecutionCursor,
)
from .store.store import TaskExecutionStore
from .tools.execution_gateway import B03DurableToolAttemptLedger
from .tools.tool_attempt_records import (
    GatewayAttemptPhase,
    GatewayAttemptRecord,
    TOOL_ATTEMPT_SNAPSHOT_EVENT,
)


TOOL_FINALIZATION_AUTHORITY_REF = "workbench:v2:b09-tool-finalization"


class FinalizationBarrierError(RuntimeError):
    code = "llm.workbench.v2.finalization_barrier_error"


def cancelled_tool_intent_is_settled(
    view: LifecycleView,
    cursor: StepExecutionCursor,
    attempt: GatewayAttemptRecord | None,
) -> bool:
    """Cancellation settles effects without inventing normal Step completion."""
    if (
        not view.cancel_intent_recorded
        or view.task_execution.lifecycle_state not in {
            TaskLifecycleState.CANCELLING, TaskLifecycleState.FINALIZING
        }
        or cursor.kind is not CursorKind.TOOL_INTENT
    ):
        return False
    authorizations = tuple(
        item for item in view.effect_start_authorizations
        if item.kind == "tool" and item.idempotency_key == cursor.attempt_id
    )
    receipts = tuple(
        item for item in view.effect_start_receipts
        if item.kind == "tool" and item.idempotency_key == cursor.attempt_id
    )
    if attempt is None:
        return not authorizations and not receipts
    if (
        attempt.phase is not GatewayAttemptPhase.TERMINAL
        or len(authorizations) != 1
        or len(receipts) != 1
        or attempt.b04_effect_receipt != receipts[0]
    ):
        return False
    invocation = attempt.invocation
    verification = attempt.effect_start_verification
    receipt = receipts[0]
    return bool(
        invocation.execution_id == view.execution_id
        and invocation.generation == view.generation
        and invocation.step_id == cursor.step_id
        and invocation.attempt_ref == cursor.attempt_id
        and invocation.effect_intent_sha256 == canonical_sha256(cursor)
        and verification.effect_intent_sha256 == invocation.effect_intent_sha256
        and verification.tool_request_sha256 == cursor.request_sha256
        and receipt.authority_ref == B05_TOOL_EFFECT_AUTHORITY_REF
        and receipt.authorization_payload_sha256
        == authorizations[0].authorization_payload_sha256
    )


@dataclass(frozen=True)
class _ToolBarrierSnapshot:
    source_sequence: int
    source_head_sha256: str
    open_obligation_refs: tuple[str, ...]


class ToolFinalizationObligationPort:
    """Derive the tool barrier from canonical B04, B05, and B09 facts."""

    def __init__(
        self,
        *,
        task_store: TaskExecutionStore,
        lifecycle: LifecycleController,
    ) -> None:
        if type(task_store) is not TaskExecutionStore:
            raise TypeError("tool barrier requires the exact B03 task store")
        if lifecycle.task_store is not task_store:
            raise FinalizationBarrierError(
                "tool barrier lifecycle uses another B03 task store"
            )
        self.task_store = task_store
        self.lifecycle = lifecycle
        self.canonical_data_root_sha256 = canonical_sha256(
            {"canonical_data_root": str(task_store.data_root)}
        )

    def _snapshot(self, view) -> _ToolBarrierSnapshot:
        attempts = B03DurableToolAttemptLedger(
            store=self.task_store,
            execution_id=view.execution_id,
        ).list_attempts()
        b05 = B05EventCodec(b05_event_registry()).read_fold(
            self.lifecycle,
            view.execution_id,
        )
        cursor_items = b05.tool_cursor_events
        if b05.tool_cursor_revision_conflicts:
            raise FinalizationBarrierError(
                "tool cursor revision is duplicated or regressed"
            )
        latest_by_attempt = {
            key: item.body.cursor
            for key, item in b05.latest_tool_cursor_by_attempt.items()
        }

        attempts_by_ref = {
            item.invocation.attempt_ref: item for item in attempts
        }
        open_refs = {
            item.invocation.attempt_ref
            for item in attempts
            if item.phase is not GatewayAttemptPhase.TERMINAL
        }
        for attempt_ref, cursor in latest_by_attempt.items():
            attempt = attempts_by_ref.get(attempt_ref)
            if cursor.kind is CursorKind.TOOL_INTENT and not cancelled_tool_intent_is_settled(
                view, cursor, attempt
            ):
                open_refs.add(attempt_ref)
            elif cursor.kind is not CursorKind.TOOL_INTENT and (
                attempt is None or attempt.phase is not GatewayAttemptPhase.TERMINAL
            ):
                open_refs.add(attempt_ref)
        for attempt_ref in attempts_by_ref.keys() - latest_by_attempt.keys():
            open_refs.add(attempt_ref)

        tool_authorizations = tuple(
            item
            for item in view.open_effect_start_authorizations
            if item.kind == "tool"
        )
        open_refs.update(
            f"effect-start:{item.authorization_payload_sha256}"
            for item in tool_authorizations
        )
        tool_receipts = tuple(
            item for item in view.effect_start_receipts if item.kind == "tool"
        )
        for receipt in tool_receipts:
            attempt = attempts_by_ref.get(receipt.idempotency_key)
            if attempt is None or attempt.b04_effect_receipt != receipt:
                open_refs.add(f"effect-start:{receipt.authorization_payload_sha256}")
        stream = self.lifecycle.read_domain_events(
            view.execution_id,
            event_types=(TOOL_ATTEMPT_SNAPSHOT_EVENT,),
        )
        source_sequence = max(
            (
                *(item.record.transaction_sequence for item in cursor_items),
                *(item.transaction_sequence for item in stream.events),
                *(item.authorized_sequence for item in tool_authorizations),
                *(item.committed_sequence for item in tool_receipts),
                0,
            )
        )
        facts = {
            "schema_version": "1.0",
            "canonical_data_root_sha256": self.canonical_data_root_sha256,
            "task_execution_id": view.execution_id,
            "generation": view.generation,
            "cancel_intent_recorded": view.cancel_intent_recorded,
            "attempts": [
                {
                    "attempt_ref": item.invocation.attempt_ref,
                    "generation": item.invocation.generation,
                    "phase": item.phase.value,
                    "record_sha256": item.record_sha256,
                }
                for item in attempts
            ],
            "tool_cursors": [
                item.body.cursor.model_dump(mode="json") for item in cursor_items
            ],
            "open_effect_start_authorizations": [
                item.authorization_payload_sha256 for item in tool_authorizations
            ],
            "tool_effect_receipts": [canonical_sha256(item) for item in tool_receipts],
        }
        return _ToolBarrierSnapshot(
            source_sequence=source_sequence,
            source_head_sha256=canonical_sha256(facts),
            open_obligation_refs=tuple(sorted(open_refs)),
        )

    def build_evidence(
        self,
        view,
        *,
        observed_at_unix_ms: int,
    ) -> BarrierDomainEvidence:
        snapshot = self._snapshot(view)
        values = {
            "domain": "tool",
            "task_execution_id": view.execution_id,
            "generation": view.generation,
            "source_authority": TOOL_FINALIZATION_AUTHORITY_REF,
            "source_sequence": snapshot.source_sequence,
            "source_head_sha256": snapshot.source_head_sha256,
            "closed": not snapshot.open_obligation_refs,
            "open_obligation_refs": list(snapshot.open_obligation_refs),
            "observed_at_unix_ms": observed_at_unix_ms,
        }
        return BarrierDomainEvidence(
            **{
                **values,
                "open_obligation_refs": snapshot.open_obligation_refs,
            },
            evidence_sha256=canonical_sha256(values),
        )

    def verify_evidence(self, evidence: BarrierDomainEvidence, view) -> bool:
        if (
            evidence.domain != "tool"
            or evidence.task_execution_id != view.execution_id
            or evidence.generation != view.generation
            or evidence.source_authority != TOOL_FINALIZATION_AUTHORITY_REF
        ):
            return False
        return evidence == self.build_evidence(
            view,
            observed_at_unix_ms=evidence.observed_at_unix_ms,
        )

    def __call__(self, evidence: BarrierDomainEvidence, view) -> bool:
        try:
            return self.verify_evidence(evidence, view)
        except Exception:
            return False


class TaskFinalizationBarrierCoordinator:
    """Publish only changed, closed evidence from the child and tool owners."""

    def __init__(
        self,
        *,
        lifecycle: LifecycleController,
        child_controller: object,
        tool_obligations: ToolFinalizationObligationPort,
    ) -> None:
        if (
            tool_obligations.lifecycle is not lifecycle
            or not callable(getattr(child_controller, "child_barrier_evidence", None))
        ):
            raise FinalizationBarrierError(
                "finalization barriers do not share one production lifecycle"
            )
        self.lifecycle = lifecycle
        self.child_controller = child_controller
        self.tool_obligations = tool_obligations

    @staticmethod
    def _same_source(
        current: BarrierDomainEvidence | None,
        candidate: BarrierDomainEvidence,
    ) -> bool:
        return bool(
            current is not None
            and current.domain == candidate.domain
            and current.task_execution_id == candidate.task_execution_id
            and current.generation == candidate.generation
            and current.source_authority == candidate.source_authority
            and current.source_sequence == candidate.source_sequence
            and current.source_head_sha256 == candidate.source_head_sha256
            and current.closed == candidate.closed
            and current.open_obligation_refs == candidate.open_obligation_refs
        )

    def refresh_closed(
        self,
        execution_id: str,
        *,
        observed_at_unix_ms: int,
        allow_unclosed_children: bool = False,
    ):
        view = self.lifecycle.read_lifecycle_view(execution_id)
        candidates: list[BarrierDomainEvidence] = []
        for domain in ("child", "tool"):
            if domain == "child":
                evidence = self.child_controller.child_barrier_evidence(
                    execution_id=execution_id,
                    observed_at_unix_ms=observed_at_unix_ms,
                )
            elif domain == "tool":
                evidence = self.tool_obligations.build_evidence(
                    view,
                    observed_at_unix_ms=observed_at_unix_ms,
                )
            if not evidence.closed and not (
                domain == "child" and allow_unclosed_children
            ):
                continue
            current = next(
                (item for item in view.barrier_evidence if item.domain == domain),
                None,
            )
            if self._same_source(current, evidence):
                continue
            candidates.append(evidence)
        if candidates:
            self.lifecycle.record_barrier_evidence_batch(
                tuple(candidates),
                command_id=(
                    "finalization-barriers-"
                    + canonical_sha256(
                        [
                            execution_id,
                            *(
                                f"{item.domain}:{item.source_head_sha256}"
                                for item in candidates
                            ),
                        ]
                    )[:48]
                ),
            )
        return self.lifecycle.read_lifecycle_view(execution_id)


__all__ = [
    "FinalizationBarrierError",
    "TOOL_FINALIZATION_AUTHORITY_REF",
    "TaskFinalizationBarrierCoordinator",
    "ToolFinalizationObligationPort",
]
