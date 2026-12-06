from __future__ import annotations

from dataclasses import dataclass
from collections.abc import Callable
from typing import Any, Protocol, runtime_checkable

from .contracts import (
    LedgerDestroyReceipt,
    LedgerLifecycleOperation,
    LedgerLifecycleOutbox,
    LedgerReadyReceipt,
    LogicalWorkThreadChildWork,
    LogicalWorkThreadRecord,
    LogicalWorkThreadRef,
    LogicalWorkThreadStatus,
    LogicalWorkThreadTerminalProof,
    LogicalWorkThreadTerminalKind,
    ResponseDeliveryStatus,
    RunId,
)
from .errors import HUB_WORK_THREAD_RELEASE_DENIED, HubRuntimeError
from .state_store.logical_work_thread_repository import (
    SQLiteLogicalWorkThreadRepository,
)


@runtime_checkable
class ThreadLedgerPort(Protocol):
    """The narrow M01-to-M02 ledger lifecycle boundary.

    Returning ``None`` means the command remains pending. It is never a
    successful acknowledgement. For a destroy command, M02 must compare-and-
    swap ``expected_ledger_revision`` into closing, persist the immutable fence
    and terminal proof, then return the closing/tombstone revision in its
    receipt. M02 can instead consume the durable outbox and later call the
    receipt methods on ``LogicalWorkThreadService``.
    """

    def create_logical_work_thread(
        self,
        command: LedgerLifecycleOutbox,
    ) -> LedgerReadyReceipt | None:
        ...

    def destroy_logical_work_thread(
        self,
        command: LedgerLifecycleOutbox,
    ) -> LedgerDestroyReceipt | None:
        ...

    def release_ready_revision(self, ref: LogicalWorkThreadRef) -> int | None:
        """Return the exact empty-ledger revision, otherwise ``None``."""

        ...


@runtime_checkable
class WorkThreadReleaseReadinessPort(Protocol):
    """Application-owned cross-store release readiness check.

    M01 owns the Run and proof checks itself. This port covers effects and
    child work whose ownership may live outside the M01 database. A missing
    port is deliberately fail-closed.
    """

    def blockers(
        self,
        *,
        ref: LogicalWorkThreadRef,
        bound_run_ids: tuple[RunId, ...],
    ) -> tuple[str, ...]:
        ...

    def transactional_blockers(
        self,
        connection: Any,
        ref: LogicalWorkThreadRef,
        bound_run_ids: tuple[RunId, ...],
    ) -> tuple[str, ...]:
        """Recheck M01-owned effects inside the closing transaction."""

        ...


class RuntimeWorkThreadReleaseReadiness:
    """Concrete application adapter for response, effect, and child checks."""

    def __init__(
        self,
        *,
        response_outbox: Any,
        outbound_intents: Any,
        tool_executions: Any,
        durable_child_work_checker: Callable[
            [LogicalWorkThreadRef, tuple[RunId, ...]], tuple[str, ...]
        ]
        | None = None,
        active_child_work_checker: Callable[
            [LogicalWorkThreadRef, tuple[RunId, ...]], tuple[str, ...]
        ]
        | None = None,
    ) -> None:
        self._response_outbox = response_outbox
        self._outbound_intents = outbound_intents
        self._tool_executions = tool_executions
        self._durable_child_work_checker = durable_child_work_checker
        self._active_child_work_checker = active_child_work_checker

    def blockers(
        self,
        *,
        ref: LogicalWorkThreadRef,
        bound_run_ids: tuple[RunId, ...],
    ) -> tuple[str, ...]:
        blockers: list[str] = []
        for run_id in bound_run_ids:
            for response in self._response_outbox.inspect_run(run_id):
                if response.status in {
                    ResponseDeliveryStatus.PENDING,
                    ResponseDeliveryStatus.LEASED,
                }:
                    blockers.append(f"pending_response:{response.response_id}")
        blockers.extend(
            self._outbound_intents.release_blockers_for_runs(bound_run_ids)
        )
        blockers.extend(self._tool_executions.release_blockers_for_runs(bound_run_ids))
        if self._durable_child_work_checker is None:
            blockers.append("durable_child_work_readiness_unbound")
        else:
            try:
                blockers.extend(self._durable_child_work_checker(ref, bound_run_ids))
            except Exception as exc:
                blockers.append(
                    f"durable_child_work_readiness_failed:{type(exc).__name__}"
                )
        if self._active_child_work_checker is not None:
            try:
                blockers.extend(self._active_child_work_checker(ref, bound_run_ids))
            except Exception as exc:
                blockers.append(f"child_work_readiness_failed:{type(exc).__name__}")
        return tuple(sorted(set(blockers)))

    def transactional_blockers(
        self,
        connection: Any,
        ref: LogicalWorkThreadRef,
        bound_run_ids: tuple[RunId, ...],
    ) -> tuple[str, ...]:
        """Read only M01 effect blockers under the thread closing write lock.

        Durable child work is already reconciled and checked by the logical
        work-thread repository in this same transaction. Active in-memory
        children remain a supplementary preflight signal rather than a source
        of storage authority.
        """

        del ref
        blockers = list(
            self._response_outbox.release_blockers_for_runs_in_transaction(
                connection,
                bound_run_ids,
            )
        )
        blockers.extend(
            self._outbound_intents.release_blockers_for_runs_in_transaction(
                connection,
                bound_run_ids,
            )
        )
        blockers.extend(
            self._tool_executions.release_blockers_for_runs_in_transaction(
                connection,
                bound_run_ids,
            )
        )
        return tuple(sorted(set(blockers)))


@dataclass(frozen=True, slots=True)
class WorkThreadModelGate:
    ready: bool
    ref: LogicalWorkThreadRef
    retry_after_seconds: float | None = None
    reason: str | None = None


class LogicalWorkThreadService:
    """M01 lifecycle controller for durable work threads and M02 ledger receipts."""

    component_name = "logical_work_threads"

    def __init__(
        self,
        repository: SQLiteLogicalWorkThreadRepository,
        *,
        ledger_port: ThreadLedgerPort | None = None,
        release_readiness_port: WorkThreadReleaseReadinessPort | None = None,
        retry_after_seconds: float = 0.25,
    ) -> None:
        if retry_after_seconds <= 0:
            raise ValueError("logical work-thread retry delay must be positive")
        self._repository = repository
        self._ledger_port = ledger_port
        self._release_readiness_port = release_readiness_port
        self._retry_after_seconds = retry_after_seconds

    @property
    def ledger_port_bound(self) -> bool:
        return self._ledger_port is not None

    def bind_ledger_port(self, ledger_port: ThreadLedgerPort) -> None:
        if not isinstance(ledger_port, ThreadLedgerPort):
            raise TypeError("ledger_port does not implement ThreadLedgerPort")
        self._ledger_port = ledger_port
        if self._repository.started:
            self.replay_pending()

    @property
    def release_readiness_port_bound(self) -> bool:
        return self._release_readiness_port is not None

    def bind_release_readiness_port(
        self,
        release_readiness_port: WorkThreadReleaseReadinessPort,
    ) -> None:
        if not isinstance(release_readiness_port, WorkThreadReleaseReadinessPort):
            raise TypeError(
                "release_readiness_port does not implement WorkThreadReleaseReadinessPort"
            )
        self._release_readiness_port = release_readiness_port

    def bind_run(self, run_id: RunId) -> LogicalWorkThreadRef:
        return self._repository.ensure_bound(run_id).ref

    def thread_for_run(self, run_id: RunId) -> LogicalWorkThreadRecord:
        return self._repository.get_for_run(run_id)

    def queued_handoff_paths(self) -> set[str]:
        return self._repository.queued_handoff_paths()

    def prepare_for_model(self, run_id: RunId) -> WorkThreadModelGate:
        """Hard-gate model work until M02 returned the exact create receipt."""

        thread = self._repository.ensure_bound(run_id)
        if thread.status == LogicalWorkThreadStatus.CLOSING:
            return WorkThreadModelGate(
                ready=False,
                ref=thread.ref,
                reason="logical_work_thread_closing",
            )
        if thread.status == LogicalWorkThreadStatus.RELEASED:
            return WorkThreadModelGate(
                ready=False,
                ref=thread.ref,
                reason="logical_work_thread_released",
            )
        # A staged release is the pre-destruction fence. It closes the old
        # logical work instance before M02 tombstones its ledger, so a late
        # input must be routed as a new work thread rather than reopen it.
        if thread.release_requested:
            return WorkThreadModelGate(
                ready=False,
                ref=thread.ref,
                reason="logical_work_thread_release_fenced",
            )
        if thread.status == LogicalWorkThreadStatus.THREAD_CREATING:
            command = self._repository.create_ledger_command(thread.ref)
            self._deliver(command)
            thread = self._repository.get(thread.ref)
        if thread.status in {
            LogicalWorkThreadStatus.READY,
            LogicalWorkThreadStatus.PARKED,
            LogicalWorkThreadStatus.ACTIVE,
        }:
            return WorkThreadModelGate(
                ready=True,
                ref=self._repository.mark_active(thread.ref).ref,
            )
        return WorkThreadModelGate(
            ready=False,
            ref=thread.ref,
            retry_after_seconds=self._retry_after_seconds,
            reason=(
                "m02_ledger_port_unbound"
                if self._ledger_port is None
                else "m02_ledger_receipt_pending"
            ),
        )

    def inherit_same_path(
        self,
        *,
        source_run_id: RunId,
        target_run_id: RunId,
    ) -> LogicalWorkThreadRef:
        """The sole automatic inheritance rule: an explicit same-path handoff."""

        return self._repository.inherit_same_path(
            source_run_id=source_run_id,
            target_run_id=target_run_id,
        ).ref

    def park_for_run(self, run_id: RunId) -> LogicalWorkThreadRecord | None:
        return self._repository.park_for_run(run_id)

    def park_after_terminal_run(
        self,
        run_id: RunId,
    ) -> LogicalWorkThreadRecord | None:
        """Park only after every Run sharing this logical thread is terminal."""

        return self._repository.park_if_all_bound_runs_terminal(run_id)

    def _issue_terminal_proof_from_host_facts(
        self,
        *,
        source_run_id: RunId,
        terminal_kind: LogicalWorkThreadTerminalKind,
        handoff_target_run_id: RunId | None = None,
    ) -> LogicalWorkThreadTerminalProof:
        """Derive a proof from durable Run facts, never caller-provided receipts.

        This intentionally stays behind ``LogicalWorkThreadHostControl``.  The
        LLM capability surface never receives that control object, and neither
        a proof id nor a host receipt can be asserted by a caller.
        """

        authorization = self._repository.authorize_terminal_outcome(
            source_run_id=source_run_id,
            terminal_kind=terminal_kind,
            handoff_target_run_id=handoff_target_run_id,
        )
        return self._repository.issue_terminal_proof_from_authorization(
            authorization.authorization_id
        )

    def register_workbench_callback_child(
        self,
        *,
        owner_run_id: RunId,
        callback_id: str,
    ) -> LogicalWorkThreadChildWork:
        return self._repository.register_workbench_callback_child(
            owner_run_id=owner_run_id,
            callback_id=callback_id,
        )

    def mark_workbench_callback_active(
        self,
        *,
        owner_run_id: RunId,
        callback_id: str,
    ) -> LogicalWorkThreadChildWork:
        return self._repository.mark_workbench_callback_active(
            owner_run_id=owner_run_id,
            callback_id=callback_id,
        )

    def settle_workbench_callback(
        self,
        *,
        owner_run_id: RunId,
        callback_id: str,
    ) -> tuple[RunId, ...]:
        return self._repository.settle_workbench_callback(
            owner_run_id=owner_run_id,
            callback_id=callback_id,
        )

    def register_managed_child_run(
        self,
        *,
        owner_run_id: RunId,
        child_run_id: RunId,
    ) -> LogicalWorkThreadChildWork:
        return self._repository.register_managed_child_run(
            owner_run_id=owner_run_id,
            child_run_id=child_run_id,
        )

    def settle_managed_child_run_if_terminal(
        self,
        child_run_id: RunId,
    ) -> tuple[RunId, ...]:
        return self._repository.settle_managed_child_run_if_terminal(child_run_id)

    def request_release(
        self,
        *,
        terminal_proof_id: str,
    ) -> LogicalWorkThreadRecord:
        """Attempt a release previously authorized by a durable host proof.

        Staging records the durable intent but does not fence the thread.  The
        closing transaction installs the admission fence only after readiness
        and the transaction-local child-work checks both pass.
        """

        thread, proof = self._repository.stage_release_request(terminal_proof_id)
        return self._attempt_release(thread, proof)

    def request_preflighted_autonomous_release(
        self,
        *,
        terminal_proof_id: str,
    ) -> LogicalWorkThreadRecord:
        """Record an autonomous intent after its read-only full preflight."""

        thread, proof = self._repository.stage_release_request(terminal_proof_id)
        return self._attempt_release(thread, proof)

    def retry_release_after_terminal_event(
        self,
        run_id: RunId,
    ) -> LogicalWorkThreadRecord | None:
        """Best-effort retry used by terminal Run and response-delivery hooks."""

        proof = self._repository.pending_release_proof_for_run(run_id)
        if proof is None:
            return None
        thread = self._repository.get(proof.ref)
        if thread.status == LogicalWorkThreadStatus.RELEASED:
            return thread
        try:
            return self._attempt_release(thread, proof)
        except HubRuntimeError as exc:
            if exc.code == HUB_WORK_THREAD_RELEASE_DENIED:
                return self._repository.get(proof.ref)
            raise

    def retry_deferred_release_for_thread(
        self,
        ref: LogicalWorkThreadRef,
    ) -> LogicalWorkThreadRecord | None:
        """Retry an already-requested proof without deriving a new terminal kind."""

        proof = self._repository.pending_release_proof(ref)
        if proof is None:
            return None
        thread = self._repository.get(ref)
        if thread.status == LogicalWorkThreadStatus.RELEASED:
            return thread
        if not self._repository.all_bound_runs_terminal(ref):
            return thread
        try:
            return self._attempt_release(thread, proof)
        except HubRuntimeError as exc:
            if exc.code == HUB_WORK_THREAD_RELEASE_DENIED:
                return self._repository.get(ref)
            raise

    def autonomous_release_is_ready(self, run_id: RunId) -> bool:
        """Preflight every release owner before fencing a completed thread.

        This check is deliberately read-only.  The formal release path repeats
        readiness after the proof is staged, while the repository atomically
        rejects newly registered durable child work before it installs the
        release fence.
        """

        thread = self._repository.get_for_run(run_id)
        if (
            thread.status != LogicalWorkThreadStatus.PARKED
            or thread.release_requested
        ):
            return False
        if not self._repository.all_bound_runs_terminal(thread.ref):
            return False
        readiness_port = self._release_readiness_port
        if readiness_port is None:
            return False
        bound_run_ids = self._repository.bound_run_ids(thread.ref)
        if readiness_port.blockers(ref=thread.ref, bound_run_ids=bound_run_ids):
            return False
        ledger_port = self._ledger_port
        return (
            ledger_port is not None
            and ledger_port.release_ready_revision(thread.ref) is not None
        )

    def record_ready_receipt(
        self,
        receipt: LedgerReadyReceipt,
    ) -> LogicalWorkThreadRecord:
        return self._repository.acknowledge_ready(receipt)

    def record_destroy_receipt(
        self,
        receipt: LedgerDestroyReceipt,
    ) -> LogicalWorkThreadRecord:
        return self._repository.acknowledge_destroy(receipt)

    def pending_outbox(self) -> tuple[LedgerLifecycleOutbox, ...]:
        return self._repository.pending_outbox()

    def recover_after_crash(self) -> tuple[LogicalWorkThreadRecord, ...]:
        """Park interrupted work and resume durable release intents/outboxes."""

        parked = self._repository.recover_after_crash()
        self.replay_pending()
        for proof in self._repository.pending_release_intents_for_open_threads():
            thread = self._repository.get(proof.ref)
            if thread.status in {
                LogicalWorkThreadStatus.CLOSING,
                LogicalWorkThreadStatus.RELEASED,
            }:
                continue
            try:
                self._attempt_release(thread, proof)
            except HubRuntimeError as exc:
                if exc.code != HUB_WORK_THREAD_RELEASE_DENIED:
                    raise
        return parked

    def replay_pending(self) -> None:
        for command in self._repository.pending_outbox():
            self._deliver(command)

    def health(self) -> dict[str, object]:
        return {
            "status": "healthy" if self._ledger_port is not None else "degraded",
            "ledger_port_bound": self._ledger_port is not None,
            "release_readiness_port_bound": self._release_readiness_port is not None,
            "thread_status_counts": self._repository.status_counts(),
            "pending_outbox": len(self._repository.pending_outbox()),
        }

    def _deliver(self, command: LedgerLifecycleOutbox) -> None:
        port = self._ledger_port
        if port is None:
            return
        try:
            receipt = (
                port.create_logical_work_thread(command)
                if command.operation == LedgerLifecycleOperation.CREATE
                else port.destroy_logical_work_thread(command)
            )
            if receipt is None:
                self._repository.record_delivery_attempt(command.outbox_id, error=None)
                return
            if command.operation == LedgerLifecycleOperation.CREATE:
                if not isinstance(receipt, LedgerReadyReceipt):
                    raise TypeError("create ledger port returned an invalid receipt")
                self._repository.acknowledge_ready(receipt)
            else:
                if not isinstance(receipt, LedgerDestroyReceipt):
                    raise TypeError("destroy ledger port returned an invalid receipt")
                self._repository.acknowledge_destroy(receipt)
            self._repository.record_delivery_attempt(command.outbox_id, error=None)
        except Exception as exc:
            self._repository.record_delivery_attempt(
                command.outbox_id,
                error=f"{type(exc).__name__}: {exc}",
            )

    def _attempt_release(
        self,
        thread: LogicalWorkThreadRecord,
        proof: LogicalWorkThreadTerminalProof,
    ) -> LogicalWorkThreadRecord:
        if thread.status == LogicalWorkThreadStatus.CLOSING:
            self.replay_pending()
            return self._repository.get(thread.ref)
        if thread.status == LogicalWorkThreadStatus.RELEASED:
            return thread
        readiness_port = self._release_readiness_port
        revision = self._release_ready_revision(
            thread,
            readiness_port=readiness_port,
        )
        command = self._repository.begin_closing(
            thread.ref,
            expected_ledger_revision=revision,
            terminal_proof_id=proof.proof_id,
            release_blocker_checker=readiness_port.transactional_blockers,
        )
        self._deliver(command)
        return self._repository.get(thread.ref)

    def _release_ready_revision(
        self,
        thread: LogicalWorkThreadRecord,
        *,
        readiness_port: WorkThreadReleaseReadinessPort | None,
    ) -> int:
        if readiness_port is None:
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "Release is fail-closed until the application binds child-work readiness.",
                retryable=True,
                details={
                    **thread.ref.model_dump(mode="json"),
                    "blockers": ["release_readiness_port_unbound"],
                },
            )
        bound_run_ids = self._repository.bound_run_ids(thread.ref)
        blockers = readiness_port.blockers(
            ref=thread.ref,
            bound_run_ids=bound_run_ids,
        )
        if blockers:
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "A logical work thread still has pending responses, effects, or child work.",
                retryable=True,
                details={
                    **thread.ref.model_dump(mode="json"),
                    "blockers": list(blockers),
                },
            )
        ledger_port = self._ledger_port
        if ledger_port is None:
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "Release requires a bound M02 ledger lifecycle port.",
                retryable=True,
                details=thread.ref.model_dump(mode="json"),
            )
        revision = ledger_port.release_ready_revision(thread.ref)
        if revision is None:
            raise HubRuntimeError(
                HUB_WORK_THREAD_RELEASE_DENIED,
                "Release requires an empty, open M02 ledger at an exact revision.",
                retryable=True,
                details=thread.ref.model_dump(mode="json"),
            )
        return revision


class LogicalWorkThreadHostControl:
    """Trusted host-only control for terminal facts and durable child ownership.

    This object is composed by ``BeichenApplication`` but is never registered
    as an LLM capability.  It accepts only durable Run identities; M01 creates
    every proof/receipt identity after checking the persisted facts itself.
    """

    def __init__(self, service: LogicalWorkThreadService) -> None:
        self._service = service

    def issue_goal_completion_proof(
        self,
        source_run_id: RunId,
    ) -> LogicalWorkThreadTerminalProof:
        return self._issue(
            source_run_id=source_run_id,
            terminal_kind=LogicalWorkThreadTerminalKind.GOAL_COMPLETED,
        )

    def issue_authorized_cancellation_proof(
        self,
        source_run_id: RunId,
    ) -> LogicalWorkThreadTerminalProof:
        return self._issue(
            source_run_id=source_run_id,
            terminal_kind=LogicalWorkThreadTerminalKind.AUTHORIZED_CANCELLATION,
        )

    def issue_handoff_completed_proof(
        self,
        *,
        source_run_id: RunId,
        target_run_id: RunId,
    ) -> LogicalWorkThreadTerminalProof:
        return self._issue(
            source_run_id=source_run_id,
            terminal_kind=LogicalWorkThreadTerminalKind.HANDOFF_COMPLETED,
            handoff_target_run_id=target_run_id,
        )

    def request_goal_completion_release(
        self,
        source_run_id: RunId,
    ) -> LogicalWorkThreadRecord:
        return self._request(self.issue_goal_completion_proof(source_run_id))

    def request_goal_completion_release_if_ready(
        self,
        source_run_id: RunId,
    ) -> LogicalWorkThreadRecord:
        """Idempotently stage autonomous release for a completed host Run.

        A readiness denial is expected while final responses, effects, child
        work, or ledger tasks remain. In that case the thread stays parked and
        unfenced; later terminal events repeat this host-owned operation.
        """

        retried = self._service.retry_release_after_terminal_event(source_run_id)
        if retried is not None:
            return retried
        thread = self._service.thread_for_run(source_run_id)
        if not self._service.autonomous_release_is_ready(source_run_id):
            return thread
        try:
            proof = self.issue_goal_completion_proof(source_run_id)
            return self._service.request_preflighted_autonomous_release(
                terminal_proof_id=proof.proof_id,
            )
        except HubRuntimeError as exc:
            if exc.code != HUB_WORK_THREAD_RELEASE_DENIED:
                raise
            return self._service.thread_for_run(source_run_id)

    def request_authorized_cancellation_release(
        self,
        source_run_id: RunId,
    ) -> LogicalWorkThreadRecord:
        return self._request(self.issue_authorized_cancellation_proof(source_run_id))

    def request_handoff_completed_release(
        self,
        *,
        source_run_id: RunId,
        target_run_id: RunId,
    ) -> LogicalWorkThreadRecord:
        return self._request(
            self.issue_handoff_completed_proof(
                source_run_id=source_run_id,
                target_run_id=target_run_id,
            )
        )

    def register_workbench_callback(
        self,
        *,
        owner_run_id: RunId,
        callback_id: str,
    ) -> LogicalWorkThreadChildWork:
        return self._service.register_workbench_callback_child(
            owner_run_id=owner_run_id,
            callback_id=callback_id,
        )

    def mark_workbench_callback_active(
        self,
        *,
        owner_run_id: RunId,
        callback_id: str,
    ) -> LogicalWorkThreadChildWork:
        return self._service.mark_workbench_callback_active(
            owner_run_id=owner_run_id,
            callback_id=callback_id,
        )

    def settle_workbench_callback(
        self,
        *,
        owner_run_id: RunId,
        callback_id: str,
    ) -> tuple[RunId, ...]:
        return self._service.settle_workbench_callback(
            owner_run_id=owner_run_id,
            callback_id=callback_id,
        )

    def register_managed_child_run(
        self,
        *,
        owner_run_id: RunId,
        child_run_id: RunId,
    ) -> LogicalWorkThreadChildWork:
        return self._service.register_managed_child_run(
            owner_run_id=owner_run_id,
            child_run_id=child_run_id,
        )

    def _issue(
        self,
        *,
        source_run_id: RunId,
        terminal_kind: LogicalWorkThreadTerminalKind,
        handoff_target_run_id: RunId | None = None,
    ) -> LogicalWorkThreadTerminalProof:
        return self._service._issue_terminal_proof_from_host_facts(
            source_run_id=source_run_id,
            terminal_kind=terminal_kind,
            handoff_target_run_id=handoff_target_run_id,
        )

    def _request(
        self,
        proof: LogicalWorkThreadTerminalProof,
    ) -> LogicalWorkThreadRecord:
        return self._service.request_release(terminal_proof_id=proof.proof_id)


class LogicalWorkThreadChildWorkRegistry:
    """Capability-facing subset with no terminal-proof or release authority."""

    def __init__(self, service: LogicalWorkThreadService) -> None:
        self._service = service

    def register_workbench_callback(
        self,
        *,
        owner_run_id: RunId,
        callback_id: str,
    ) -> LogicalWorkThreadChildWork:
        return self._service.register_workbench_callback_child(
            owner_run_id=owner_run_id,
            callback_id=callback_id,
        )

    def mark_workbench_callback_active(
        self,
        *,
        owner_run_id: RunId,
        callback_id: str,
    ) -> LogicalWorkThreadChildWork:
        return self._service.mark_workbench_callback_active(
            owner_run_id=owner_run_id,
            callback_id=callback_id,
        )

    def settle_workbench_callback(
        self,
        *,
        owner_run_id: RunId,
        callback_id: str,
    ) -> tuple[RunId, ...]:
        return self._service.settle_workbench_callback(
            owner_run_id=owner_run_id,
            callback_id=callback_id,
        )

    def register_managed_child_run(
        self,
        *,
        owner_run_id: RunId,
        child_run_id: RunId,
    ) -> LogicalWorkThreadChildWork:
        return self._service.register_managed_child_run(
            owner_run_id=owner_run_id,
            child_run_id=child_run_id,
        )
