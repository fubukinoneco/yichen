from __future__ import annotations

import sqlite3
from dataclasses import dataclass
from datetime import datetime, timedelta
from typing import Protocol

from ..contracts.common import ensure_utc, utc_now
from ..contracts.work_thread import LogicalWorkThreadRef, LogicalWorkThreadStatus
from ..errors import HUB_STATE_DATABASE_FAILED, HubRuntimeError
from ..xingshi_graph.sqlite_database import SQLiteDatabase
from .contracts import (
    AgentTask,
    AgentTaskDeadlineChange,
    AgentTaskStatus,
    feedback_event_id_for_task,
)


AGENT_TASK_NOT_FOUND = "beichen.agent_task_not_found"
AGENT_TASK_CONFLICT = "beichen.agent_task_conflict"

_POST_ACK_RELEASE_SCAN_STATES = (
    LogicalWorkThreadStatus.THREAD_CREATING,
    LogicalWorkThreadStatus.READY,
    LogicalWorkThreadStatus.ACTIVE,
    LogicalWorkThreadStatus.PARKED,
    LogicalWorkThreadStatus.CLOSING,
)


@dataclass(frozen=True, slots=True)
class PostAckReleaseScanCursor:
    state: LogicalWorkThreadStatus
    updated_at: str
    thread_id: str
    row_id: int


@dataclass(frozen=True, slots=True)
class PostAckReleaseCandidatePage:
    candidates: tuple[AgentTask, ...]
    next_cursor: PostAckReleaseScanCursor | None
    inspected_thread_refs: tuple[LogicalWorkThreadRef, ...]
    inspected_threads: int


class AgentTaskChildWorkPort(Protocol):
    """The transaction-capable part of the M01 child-work repository."""

    def register_workbench_callback_in_transaction(
        self,
        connection: sqlite3.Connection,
        *,
        owner_run_id: str,
        callback_id: str,
    ) -> object: ...

    def settle_workbench_callback_in_transaction(
        self,
        connection: sqlite3.Connection,
        *,
        owner_run_id: str,
        callback_id: str,
    ) -> tuple[str, ...]: ...


class SQLiteAgentTaskRepository:
    """Persist Beichen-owned waiting tasks in the existing runtime database."""

    def __init__(self, database: SQLiteDatabase) -> None:
        self._database = database

    @property
    def started(self) -> bool:
        return self._database.started

    def create(
        self,
        task: AgentTask,
        *,
        child_work: AgentTaskChildWorkPort | None = None,
    ) -> AgentTask:
        with self._database.transaction() as connection:
            return self._create_in_transaction(connection, task, child_work)

    def get(self, task_id: str) -> AgentTask | None:
        row = self._database.read_one(
            "SELECT * FROM agent_tasks WHERE task_id = ?",
            (task_id,),
        )
        return self._decode(row) if row is not None else None

    def get_by_feedback_correlation(
        self,
        feedback_correlation: str,
    ) -> AgentTask | None:
        row = self._database.read_one(
            "SELECT * FROM agent_tasks WHERE feedback_correlation = ?",
            (feedback_correlation,),
        )
        return self._decode(row) if row is not None else None

    def resolve(self, task_id_or_correlation: str) -> AgentTask | None:
        """Resolve either the local task id or the trusted callback key."""

        task = self.get(task_id_or_correlation)
        return task or self.get_by_feedback_correlation(task_id_or_correlation)

    def list_waiting(self, *, limit: int = 128) -> tuple[AgentTask, ...]:
        _validate_limit(limit)
        rows = self._database.read_all(
            """
            SELECT * FROM agent_tasks
            WHERE status = ?
            ORDER BY created_at, task_id
            LIMIT ?
            """,
            (AgentTaskStatus.WAITING.value, limit),
        )
        return tuple(self._decode(row) for row in rows)

    def claim_due(
        self,
        *,
        now: datetime | None = None,
        limit: int = 128,
        child_work: AgentTaskChildWorkPort | None = None,
        failure_summary: str = "Agent task wait deadline expired.",
    ) -> tuple[AgentTask, ...]:
        _validate_limit(limit)
        checked_now = ensure_utc(now or utc_now())
        with self._database.transaction() as connection:
            rows = connection.execute(
                """
                SELECT * FROM agent_tasks
                WHERE status = ? AND deadline_at <= ?
                ORDER BY deadline_at, task_id
                LIMIT ?
                """,
                (
                    AgentTaskStatus.WAITING.value,
                    checked_now.isoformat(),
                    limit,
                ),
            ).fetchall()
            expired: list[AgentTask] = []
            for row in rows:
                current = self._decode(row)
                expired.append(
                    self._transition_in_transaction(
                        connection,
                        current,
                        status=AgentTaskStatus.TIMED_OUT,
                        finished_at=checked_now,
                        failure_summary=failure_summary,
                        feedback_event_id=feedback_event_id_for_task(
                            current.task_id
                        ),
                        child_work=child_work,
                        settle_child=False,
                    )
                )
            return tuple(expired)

    def pending_feedback(
        self, *, limit: int = 128, exclude_workbench: bool = False
    ) -> tuple[AgentTask, ...]:
        _validate_limit(limit)
        rows = self._database.read_all(
            """
            SELECT * FROM agent_tasks
            WHERE feedback_event_id IS NOT NULL
              AND feedback_accepted_at IS NULL
              AND (? = 0 OR task_kind != 'workbench_task')
            ORDER BY finished_at, task_id
            LIMIT ?
            """,
            (int(exclude_workbench), limit),
        )
        return tuple(self._decode(row) for row in rows)

    def post_ack_release_candidate_page(
        self,
        *,
        limit: int = 128,
        after: PostAckReleaseScanCursor | None = None,
    ) -> PostAckReleaseCandidatePage:
        """Inspect a bounded open-thread page and select one task per thread."""

        _validate_limit(limit)
        start_index = 0
        if after is not None:
            try:
                start_index = _POST_ACK_RELEASE_SCAN_STATES.index(after.state)
            except ValueError as exc:
                raise ValueError("post-ACK release cursor has an invalid state") from exc

        inspected: list[sqlite3.Row] = []
        has_more = False
        for state_index in range(start_index, len(_POST_ACK_RELEASE_SCAN_STATES)):
            state = _POST_ACK_RELEASE_SCAN_STATES[state_index]
            remaining = limit - len(inspected)
            if remaining == 0:
                has_more = True
                break
            state_cursor = after if after is not None and state == after.state else None
            if state_cursor is None:
                rows = self._database.read_all(
                    """
                    SELECT rowid AS scan_row_id, state AS scan_state,
                           thread_id, thread_generation, updated_at
                    FROM logical_work_threads
                        INDEXED BY idx_logical_work_threads_state
                    WHERE state = ?
                    ORDER BY updated_at, thread_id, rowid
                    LIMIT ?
                    """,
                    (state.value, remaining + 1),
                )
            else:
                rows = self._database.read_all(
                    """
                    SELECT rowid AS scan_row_id, state AS scan_state,
                           thread_id, thread_generation, updated_at
                    FROM logical_work_threads
                        INDEXED BY idx_logical_work_threads_state
                    WHERE state = ?
                      AND (updated_at, thread_id, rowid) > (?, ?, ?)
                    ORDER BY updated_at, thread_id, rowid
                    LIMIT ?
                    """,
                    (
                        state.value,
                        state_cursor.updated_at,
                        state_cursor.thread_id,
                        state_cursor.row_id,
                        remaining + 1,
                    ),
                )
            inspected.extend(rows[:remaining])
            if len(rows) > remaining:
                has_more = True
                break
            after = None

        candidates: list[AgentTask] = []
        for thread in inspected:
            row = self._database.read_one(
                    """
                    SELECT *
                    FROM agent_tasks INDEXED BY idx_agent_tasks_post_ack_release
                    WHERE logical_work_thread_id = ?
                      AND logical_work_thread_generation = ?
                      AND task_kind = 'workbench_task'
                      AND feedback_accepted_at IS NOT NULL
                      AND logical_work_thread_id IS NOT NULL
                    ORDER BY task_id
                    LIMIT 1
                    """,
                    (thread["thread_id"], thread["thread_generation"]),
                )
            if row is not None:
                candidates.append(self._decode(row))

        next_cursor = None
        if inspected and has_more:
            last = inspected[-1]
            next_cursor = PostAckReleaseScanCursor(
                state=LogicalWorkThreadStatus(str(last["scan_state"])),
                updated_at=str(last["updated_at"]),
                thread_id=str(last["thread_id"]),
                row_id=int(last["scan_row_id"]),
            )
        return PostAckReleaseCandidatePage(
            candidates=tuple(candidates),
            next_cursor=next_cursor,
            inspected_thread_refs=tuple(
                LogicalWorkThreadRef(
                    thread_id=str(thread["thread_id"]),
                    generation=int(thread["thread_generation"]),
                )
                for thread in inspected
            ),
            inspected_threads=len(inspected),
        )

    def cancel(
        self,
        task_id_or_correlation: str,
        *,
        reason: str | None = None,
        finished_at: datetime | None = None,
        child_work: AgentTaskChildWorkPort | None = None,
    ) -> AgentTask:
        with self._database.transaction() as connection:
            current = self._require_in_transaction(
                connection,
                task_id_or_correlation,
            )
            if current.status is not AgentTaskStatus.WAITING:
                return current
            return self._transition_in_transaction(
                connection,
                current,
                status=AgentTaskStatus.CANCELLED,
                finished_at=ensure_utc(finished_at or utc_now()),
                failure_summary=reason,
                child_work=child_work,
                settle_child=True,
            )

    def mark_submission_failed(
        self,
        task_id_or_correlation: str,
        *,
        failure_summary: str,
        finished_at: datetime | None = None,
        child_work: AgentTaskChildWorkPort | None = None,
    ) -> AgentTask:
        with self._database.transaction() as connection:
            current = self._require_in_transaction(
                connection,
                task_id_or_correlation,
            )
            if current.status is not AgentTaskStatus.WAITING:
                return current
            return self._transition_in_transaction(
                connection,
                current,
                status=AgentTaskStatus.FAILED,
                finished_at=ensure_utc(finished_at or utc_now()),
                failure_summary=failure_summary,
                child_work=child_work,
                settle_child=True,
            )

    def settle_external_feedback(
        self,
        task_id_or_correlation: str,
        *,
        success: bool,
        result_summary: str | None = None,
        failure_summary: str | None = None,
        finished_at: datetime | None = None,
        child_work: AgentTaskChildWorkPort | None = None,
    ) -> AgentTask:
        with self._database.transaction() as connection:
            current = self._require_in_transaction(
                connection,
                task_id_or_correlation,
            )
            if current.status is not AgentTaskStatus.WAITING:
                return current
            status = (
                AgentTaskStatus.SUCCEEDED
                if success
                else AgentTaskStatus.FAILED
            )
            return self._transition_in_transaction(
                connection,
                current,
                status=status,
                finished_at=ensure_utc(finished_at or utc_now()),
                result_summary=result_summary if success else None,
                failure_summary=failure_summary if not success else None,
                feedback_event_id=feedback_event_id_for_task(current.task_id),
                child_work=child_work,
                settle_child=False,
            )

    def settle_workbench_terminal(
        self,
        task_id: str,
        *,
        terminal_disposition: str,
        result_summary: str | None = None,
        failure_summary: str | None = None,
        business_target_ref: str | None = None,
        finished_at: datetime | None = None,
        child_work: AgentTaskChildWorkPort | None = None,
    ) -> AgentTask:
        status_by_disposition = {
            "completed": AgentTaskStatus.SUCCEEDED,
            "failed": AgentTaskStatus.FAILED,
            "blocked": AgentTaskStatus.FAILED,
            "cancelled": AgentTaskStatus.CANCELLED,
        }
        status = status_by_disposition.get(terminal_disposition)
        if status is None:
            raise ValueError("unsupported Workbench terminal disposition")
        if business_target_ref is not None and not isinstance(
            business_target_ref, str
        ):
            raise ValueError("business target ref must be a string")
        with self._database.transaction() as connection:
            current = self._require_in_transaction(connection, task_id)
            if current.business_target_ref != business_target_ref:
                raise _conflict(
                    current.task_id,
                    "The Workbench terminal target does not match the local task.",
                )
            resolved_result = result_summary if status is AgentTaskStatus.SUCCEEDED else None
            resolved_failure = (
                None
                if status is AgentTaskStatus.SUCCEEDED
                else failure_summary or "Workbench task did not complete."
            )
            if current.status is not AgentTaskStatus.WAITING:
                if (
                    current.status is status
                    and current.result_summary == resolved_result
                    and current.failure_summary == resolved_failure
                    and current.terminal_disposition == terminal_disposition
                ):
                    return current
                raise _conflict(
                    current.task_id,
                    "The Workbench terminal report conflicts with the local task.",
                )
            return self._transition_in_transaction(
                connection,
                current,
                status=status,
                finished_at=ensure_utc(finished_at or utc_now()),
                result_summary=resolved_result,
                failure_summary=resolved_failure,
                feedback_event_id=feedback_event_id_for_task(current.task_id),
                terminal_disposition=terminal_disposition,
                child_work=child_work,
                settle_child=False,
            )

    def replace_deadline(
        self,
        task_id_or_correlation: str,
        *,
        deadline_at: datetime,
        updated_at: datetime | None = None,
    ) -> AgentTaskDeadlineChange:
        checked_deadline = ensure_utc(deadline_at)
        checked_updated_at = ensure_utc(updated_at or utc_now())
        with self._database.transaction() as connection:
            current = self._require_in_transaction(
                connection,
                task_id_or_correlation,
            )
            if current.status is not AgentTaskStatus.WAITING:
                raise _conflict(
                    current.task_id,
                    "A terminal agent task cannot receive more wait time.",
                )
            if checked_deadline <= current.created_at:
                raise ValueError("agent task deadline must be after creation")
            updated = AgentTask.model_validate(
                current.model_copy(
                    update={
                        "deadline_at": checked_deadline,
                        "deadline_updated_at": checked_updated_at,
                        "revision": current.revision + 1,
                    }
                )
            )
            cursor = connection.execute(
                """
                UPDATE agent_tasks
                SET deadline_at = ?, deadline_updated_at = ?, revision = ?
                WHERE task_id = ? AND status = ? AND revision = ?
                """,
                (
                    updated.deadline_at.isoformat(),
                    updated.deadline_updated_at.isoformat(),
                    updated.revision,
                    updated.task_id,
                    AgentTaskStatus.WAITING.value,
                    current.revision,
                ),
            )
            if cursor.rowcount != 1:
                raise _conflict(
                    current.task_id,
                    "The agent task changed while its deadline was updated.",
                    retryable=True,
                )
            return AgentTaskDeadlineChange(
                task=updated,
                previous_deadline_at=current.deadline_at,
                deadline_at=updated.deadline_at,
            )

    def extend_deadline(
        self,
        task_id_or_correlation: str,
        *,
        seconds: int,
        updated_at: datetime | None = None,
    ) -> AgentTaskDeadlineChange:
        """Atomically add time to the deadline currently in storage.

        Reading the current deadline and writing ``old + seconds`` must happen
        in one transaction. Otherwise two concurrent extensions could both
        read the same old value and one extension would be lost.
        """

        checked_seconds = _positive_seconds(seconds)
        checked_updated_at = ensure_utc(updated_at or utc_now())
        with self._database.transaction() as connection:
            current = self._require_in_transaction(
                connection,
                task_id_or_correlation,
            )
            if current.status is not AgentTaskStatus.WAITING:
                raise _conflict(
                    current.task_id,
                    "A terminal agent task cannot receive more wait time.",
                )
            try:
                extended_deadline = current.deadline_at + timedelta(
                    seconds=checked_seconds
                )
            except OverflowError as error:
                raise ValueError(
                    "wait deadline exceeds the supported datetime range"
                ) from error
            updated = AgentTask.model_validate(
                current.model_copy(
                    update={
                        "deadline_at": extended_deadline,
                        "deadline_updated_at": checked_updated_at,
                        "revision": current.revision + 1,
                    }
                )
            )
            cursor = connection.execute(
                """
                UPDATE agent_tasks
                SET deadline_at = ?, deadline_updated_at = ?, revision = ?
                WHERE task_id = ? AND status = ? AND revision = ?
                """,
                (
                    updated.deadline_at.isoformat(),
                    updated.deadline_updated_at.isoformat(),
                    updated.revision,
                    updated.task_id,
                    AgentTaskStatus.WAITING.value,
                    current.revision,
                ),
            )
            if cursor.rowcount != 1:
                raise _conflict(
                    current.task_id,
                    "The agent task changed while its deadline was extended.",
                    retryable=True,
                )
            return AgentTaskDeadlineChange(
                task=updated,
                previous_deadline_at=current.deadline_at,
                deadline_at=updated.deadline_at,
            )

    def acknowledge_feedback(
        self,
        task_id_or_correlation: str,
        *,
        feedback_event_id: str,
        accepted_at: datetime | None = None,
        child_work: AgentTaskChildWorkPort | None = None,
    ) -> AgentTask:
        checked_at = ensure_utc(accepted_at or utc_now())
        with self._database.transaction() as connection:
            current = self._require_in_transaction(
                connection,
                task_id_or_correlation,
            )
            if current.feedback_event_id != feedback_event_id:
                raise _conflict(
                    current.task_id,
                    "The feedback event id does not match the task.",
                )
            if current.feedback_accepted_at is not None:
                return current
            updated = AgentTask.model_validate(
                current.model_copy(
                    update={
                        "feedback_accepted_at": checked_at,
                        "revision": current.revision + 1,
                    }
                )
            )
            cursor = connection.execute(
                """
                UPDATE agent_tasks
                SET feedback_accepted_at = ?, revision = ?
                WHERE task_id = ? AND revision = ?
                  AND feedback_event_id = ?
                  AND feedback_accepted_at IS NULL
                """,
                (
                    updated.feedback_accepted_at.isoformat(),
                    updated.revision,
                    updated.task_id,
                    current.revision,
                    feedback_event_id,
                ),
            )
            if cursor.rowcount != 1:
                raise _conflict(
                    current.task_id,
                    "The agent task feedback acknowledgement raced another update.",
                    retryable=True,
                )
            if (
                child_work is not None
                and current.logical_work_thread_ref is not None
            ):
                child_work.settle_workbench_callback_in_transaction(
                    connection,
                    owner_run_id=current.owner_run_id,
                    callback_id=current.feedback_correlation,
                )
            return updated

    def _create_in_transaction(
        self,
        connection: sqlite3.Connection,
        task: AgentTask,
        child_work: AgentTaskChildWorkPort | None,
    ) -> AgentTask:
        existing_row = connection.execute(
            "SELECT * FROM agent_tasks WHERE task_id = ?",
            (task.task_id,),
        ).fetchone()
        if existing_row is None:
            existing_row = connection.execute(
                "SELECT * FROM agent_tasks WHERE feedback_correlation = ?",
                (task.feedback_correlation,),
            ).fetchone()
        if existing_row is not None:
            existing = self._decode(existing_row)
            if not _same_identity(existing, task):
                raise _conflict(
                    task.task_id,
                    "The agent task identity is already used by another task.",
                )
            return existing
        self._insert(connection, task)
        if child_work is not None and task.logical_work_thread_ref is not None:
            child_work.register_workbench_callback_in_transaction(
                connection,
                owner_run_id=task.owner_run_id,
                callback_id=task.feedback_correlation,
            )
        return task

    def _transition_in_transaction(
        self,
        connection: sqlite3.Connection,
        current: AgentTask,
        *,
        status: AgentTaskStatus,
        finished_at: datetime,
        result_summary: str | None = None,
        failure_summary: str | None = None,
        feedback_event_id: str | None = None,
        terminal_disposition: str | None = None,
        child_work: AgentTaskChildWorkPort | None = None,
        settle_child: bool = True,
    ) -> AgentTask:
        if current.status is not AgentTaskStatus.WAITING:
            return current
        updated = AgentTask.model_validate(
            current.model_copy(
                update={
                    "status": status,
                    "finished_at": ensure_utc(finished_at),
                    "result_summary": result_summary,
                    "failure_summary": failure_summary,
                    "feedback_event_id": feedback_event_id,
                    "feedback_accepted_at": None,
                    "terminal_disposition": terminal_disposition,
                    "revision": current.revision + 1,
                }
            )
        )
        cursor = connection.execute(
            """
            UPDATE agent_tasks SET
                status = ?, finished_at = ?, result_summary = ?,
                failure_summary = ?, feedback_event_id = ?,
                feedback_accepted_at = ?, terminal_disposition = ?, revision = ?
            WHERE task_id = ? AND status = ? AND revision = ?
            """,
            (
                updated.status.value,
                updated.finished_at.isoformat(),
                updated.result_summary,
                updated.failure_summary,
                updated.feedback_event_id,
                None,
                updated.terminal_disposition,
                updated.revision,
                updated.task_id,
                AgentTaskStatus.WAITING.value,
                current.revision,
            ),
        )
        if cursor.rowcount != 1:
            raise _conflict(
                current.task_id,
                "The agent task changed while its terminal state was recorded.",
                retryable=True,
            )
        if (
            settle_child
            and child_work is not None
            and current.logical_work_thread_ref is not None
        ):
            child_work.settle_workbench_callback_in_transaction(
                connection,
                owner_run_id=current.owner_run_id,
                callback_id=current.feedback_correlation,
            )
        return updated

    def _require_in_transaction(
        self,
        connection: sqlite3.Connection,
        task_id_or_correlation: str,
    ) -> AgentTask:
        row = connection.execute(
            "SELECT * FROM agent_tasks WHERE task_id = ?",
            (task_id_or_correlation,),
        ).fetchone()
        if row is None:
            row = connection.execute(
                "SELECT * FROM agent_tasks WHERE feedback_correlation = ?",
                (task_id_or_correlation,),
            ).fetchone()
        if row is None:
            raise _not_found(task_id_or_correlation)
        return self._decode(row)

    @staticmethod
    def _insert(connection: sqlite3.Connection, task: AgentTask) -> None:
        connection.execute(
            """
            INSERT INTO agent_tasks(
                task_id, task_name, task_summary, owner_run_id,
                logical_work_thread_id, logical_work_thread_generation,
                feedback_correlation, status, created_at, deadline_at,
                deadline_updated_at, finished_at, result_summary,
                failure_summary, feedback_event_id, feedback_accepted_at,
                business_target_ref, terminal_disposition, task_kind, revision,
                related_to_hint, feedback_prompt
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                task.task_id,
                task.task_name,
                task.task_summary,
                task.owner_run_id,
                (
                    task.logical_work_thread_ref.thread_id
                    if task.logical_work_thread_ref is not None
                    else None
                ),
                (
                    task.logical_work_thread_ref.generation
                    if task.logical_work_thread_ref is not None
                    else None
                ),
                task.feedback_correlation,
                task.status.value,
                task.created_at.isoformat(),
                task.deadline_at.isoformat(),
                task.deadline_updated_at.isoformat(),
                task.finished_at.isoformat() if task.finished_at else None,
                task.result_summary,
                task.failure_summary,
                task.feedback_event_id,
                (
                    task.feedback_accepted_at.isoformat()
                    if task.feedback_accepted_at
                    else None
                ),
                task.business_target_ref,
                task.terminal_disposition,
                task.task_kind,
                task.revision,
                task.related_to_hint,
                task.feedback_prompt,
            ),
        )

    @staticmethod
    def _decode(row: sqlite3.Row) -> AgentTask:
        try:
            thread_id = row["logical_work_thread_id"]
            thread_generation = row["logical_work_thread_generation"]
            ref = (
                LogicalWorkThreadRef(
                    thread_id=str(thread_id),
                    generation=int(thread_generation),
                )
                if thread_id is not None and thread_generation is not None
                else None
            )
            return AgentTask.model_validate(
                {
                    "task_id": row["task_id"],
                    "task_name": row["task_name"],
                    "task_summary": row["task_summary"],
                    "owner_run_id": row["owner_run_id"],
                    "logical_work_thread_ref": ref,
                    "business_target_ref": row["business_target_ref"],
                    "related_to_hint": row["related_to_hint"],
                    "feedback_prompt": row["feedback_prompt"],
                    "feedback_correlation": row["feedback_correlation"],
                    "status": row["status"],
                    "created_at": datetime.fromisoformat(row["created_at"]),
                    "deadline_at": datetime.fromisoformat(row["deadline_at"]),
                    "deadline_updated_at": datetime.fromisoformat(
                        row["deadline_updated_at"]
                    ),
                    "finished_at": (
                        datetime.fromisoformat(row["finished_at"])
                        if row["finished_at"] is not None
                        else None
                    ),
                    "result_summary": row["result_summary"],
                    "failure_summary": row["failure_summary"],
                    "feedback_event_id": row["feedback_event_id"],
                    "feedback_accepted_at": (
                        datetime.fromisoformat(row["feedback_accepted_at"])
                        if row["feedback_accepted_at"] is not None
                        else None
                    ),
                    "terminal_disposition": row["terminal_disposition"],
                    "task_kind": row["task_kind"],
                    "revision": int(row["revision"]),
                }
            )
        except Exception as error:
            raise HubRuntimeError(
                HUB_STATE_DATABASE_FAILED,
                "The stored Beichen agent task is invalid.",
            ) from error


def _same_identity(left: AgentTask, right: AgentTask) -> bool:
    return (
        left.task_id == right.task_id
        and left.task_name == right.task_name
        and left.task_summary == right.task_summary
        and left.owner_run_id == right.owner_run_id
        and left.logical_work_thread_ref == right.logical_work_thread_ref
        and left.business_target_ref == right.business_target_ref
        and left.related_to_hint == right.related_to_hint
        and left.feedback_prompt == right.feedback_prompt
        and left.task_kind == right.task_kind
        and left.feedback_correlation == right.feedback_correlation
    )


def _validate_limit(limit: int) -> None:
    if isinstance(limit, bool) or not isinstance(limit, int) or limit < 1:
        raise ValueError("agent task limit must be a positive integer")


def _positive_seconds(seconds: int) -> int:
    if isinstance(seconds, bool) or not isinstance(seconds, int) or seconds <= 0:
        raise ValueError("wait seconds must be a positive integer")
    try:
        timedelta(seconds=seconds)
    except OverflowError as error:
        raise ValueError(
            "wait seconds exceed the supported datetime range"
        ) from error
    return seconds


def _not_found(task_id_or_correlation: str) -> HubRuntimeError:
    return HubRuntimeError(
        AGENT_TASK_NOT_FOUND,
        "The Beichen agent task was not found.",
        details={"task_id": task_id_or_correlation},
    )


def _conflict(
    task_id: str,
    message: str,
    *,
    retryable: bool = False,
) -> HubRuntimeError:
    return HubRuntimeError(
        AGENT_TASK_CONFLICT,
        message,
        retryable=retryable,
        details={"task_id": task_id},
    )


__all__ = [
    "AGENT_TASK_CONFLICT",
    "AGENT_TASK_NOT_FOUND",
    "AgentTaskChildWorkPort",
    "SQLiteAgentTaskRepository",
]
