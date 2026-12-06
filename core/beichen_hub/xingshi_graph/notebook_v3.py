from __future__ import annotations

import hashlib
import json
import os
import sqlite3
import threading
import uuid
from collections.abc import Callable, Mapping, Sequence
from contextlib import suppress
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from functools import wraps
from pathlib import Path
from typing import Any, Literal

from ..contracts import utc_now
from .sqlite_database import SQLiteDatabase


NOTEBOOK_V3_SCHEMA_VERSION = 4
NOTEBOOK_V3_MAX_ACTIVE_TASKS = 32
NOTEBOOK_V3_MAX_FIELD_CHARACTERS = 16_384
NOTEBOOK_V3_MAX_LIST_ITEMS = 32
NOTEBOOK_V3_MAX_LIST_ITEM_CHARACTERS = 4_096
NOTEBOOK_V3_ACTIVE_NOTE_TOTAL_CHARACTERS = 32_768

LEDGER_COMPLETION_SUMMARY_HINT = (
    "账本已清空，这不代表业务已完成或消息已送达。普通正文是公开回复，不是私有小结；"
    "不要因清空账本额外输出自我小结、身份清单或内部 route_id。按当前任务要求报告已确认的"
    "业务结果和未完事项，普通回复沿用原回复目标，不另发一份重复消息。确有任务要求或已有"
    "承诺的主动通知时，按现有授权、可信目标和发送回执处理；未知结果不宣称成功。"
)

# This is a model-visible host instruction, not a ledger field. The prompt
# renderer appends it only for a first-party frozen ledger-content fragment.
LEDGER_SYSTEM_FOOTER = (
    "[固定收尾要求，不可修改] 当前线程账本有内容。完成当前工作后，调用 xsy_ledger_clear "
    "清空这份账本的全部可写内容。"
)

TEMPORARY_MEMO_GUIDE = (
    "临时备忘（temporary_memo）不是记忆库或历史流水账，只保留仍未完成、仍需跟进的事项和必要的下一步；"
    "已确认完成、取消或过时的事项及时从当前备忘移除，不反复追加完成记录。"
    "仍有未完事项时用 xsy_active_note_set 改写保留它们，全部结清才用 xsy_active_note_clear 清空该字段；"
    "结果不明的操作标明待核实，不当作完成，也不据旧备忘重做可能已生效的操作。"
    "其他笔记字段仍按各自用途保留有效内容，不因一项任务完成就清空全部笔记；需要定时执行的事项另走自动任务。"
)

ACTIVE_NOTE_FIELD_DEFINITIONS: tuple[tuple[str, str, str], ...] = (
    (
        "current_inner_state",
        "当前内在状态",
        "只记录确实希望持续看见一段时间的内在状态；短暂波动不必写。",
    ),
    (
        "ideas_and_wishes",
        "想法与愿望",
        "记录仍想继续思考的想法或较长期愿望；不是承诺、待办或自动任务。",
    ),
    (
        "temporary_memo",
        "临时备忘笔记",
        TEMPORARY_MEMO_GUIDE,
    ),
    (
        "self_reflection_reference",
        "自我反思改进参考",
        "谨慎记录一条需要实际行为验证的反思；无必要不写，七天内不评分。",
    ),
    (
        "interests_and_arrangements",
        "兴趣和安排",
        "记录当前兴趣点、愿望和期待性质的安排；不是具体计划或到期任务。",
    ),
    (
        "emotion_calibration",
        "情绪校准",
        "记录可能持续一段时间的情绪及原因。",
    ),
)
ACTIVE_NOTE_FIELD_KEYS = frozenset(item[0] for item in ACTIVE_NOTE_FIELD_DEFINITIONS)
ACTIVE_NOTE_ORDER = {item[0]: index for index, item in enumerate(ACTIVE_NOTE_FIELD_DEFINITIONS)}
REFLECTION_FIELD_KEY = "self_reflection_reference"
EMOTION_FIELD_KEY = "emotion_calibration"
EMOTION_EXPRESSION_SCOPE = ("expression", "casual_chat")


NOTEBOOK_V3_SCHEMA = """
CREATE TABLE IF NOT EXISTS schema_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS thread_ledger_containers (
    logical_work_thread_id TEXT NOT NULL,
    thread_work_generation INTEGER NOT NULL,
    create_outbox_id TEXT NOT NULL UNIQUE,
    create_idempotency_key TEXT NOT NULL UNIQUE,
    source_run_id TEXT NOT NULL,
    lifecycle_state TEXT NOT NULL,
    revision INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY(logical_work_thread_id, thread_work_generation),
    CHECK(thread_work_generation >= 1),
    CHECK(lifecycle_state IN ('open', 'closing')),
    CHECK(revision >= 1)
);

CREATE TABLE IF NOT EXISTS thread_ledger_tasks (
    ledger_task_id TEXT PRIMARY KEY,
    logical_work_thread_id TEXT NOT NULL,
    thread_work_generation INTEGER NOT NULL,
    ordinal INTEGER NOT NULL,
    goal TEXT NOT NULL,
    current_activity_and_progress TEXT NOT NULL,
    confirmed_evidence_json TEXT NOT NULL,
    operations_and_results_json TEXT NOT NULL,
    next_step TEXT NOT NULL,
    waiting_or_blockers_json TEXT NOT NULL,
    source_path_ref TEXT,
    visibility TEXT NOT NULL,
    revision INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY(logical_work_thread_id, thread_work_generation)
        REFERENCES thread_ledger_containers(logical_work_thread_id, thread_work_generation)
        ON DELETE CASCADE,
    UNIQUE(logical_work_thread_id, thread_work_generation, ordinal),
    CHECK(revision >= 1),
    CHECK(visibility IN ('thread', 'private'))
);
CREATE INDEX IF NOT EXISTS idx_thread_ledger_tasks_container
ON thread_ledger_tasks(logical_work_thread_id, thread_work_generation, ordinal);

CREATE TABLE IF NOT EXISTS thread_ledger_tombstones (
    logical_work_thread_id TEXT NOT NULL,
    thread_work_generation INTEGER NOT NULL,
    destroy_outbox_id TEXT NOT NULL UNIQUE,
    destroy_idempotency_key TEXT NOT NULL UNIQUE,
    fencing_token TEXT NOT NULL,
    terminal_kind TEXT NOT NULL,
    terminal_proof_id TEXT NOT NULL,
    terminal_proof_receipt_id TEXT NOT NULL,
    container_revision INTEGER NOT NULL,
    destroyed_at TEXT NOT NULL,
    receipt_sha256 TEXT NOT NULL,
    PRIMARY KEY(logical_work_thread_id, thread_work_generation)
);

CREATE TABLE IF NOT EXISTS active_note_fields (
    field_key TEXT PRIMARY KEY,
    display_name TEXT NOT NULL,
    guidance TEXT NOT NULL,
    content TEXT NOT NULL,
    reason TEXT,
    expression_scope_json TEXT,
    revision INTEGER NOT NULL,
    modified_at TEXT,
    modified_by TEXT NOT NULL,
    CHECK(revision >= 0)
);

CREATE TABLE IF NOT EXISTS active_note_field_revisions (
    revision_id TEXT PRIMARY KEY,
    field_key TEXT NOT NULL,
    revision INTEGER NOT NULL,
    operation TEXT NOT NULL,
    content TEXT NOT NULL,
    reason TEXT,
    expression_scope_json TEXT,
    modified_at TEXT NOT NULL,
    modified_by TEXT NOT NULL,
    content_sha256 TEXT NOT NULL,
    UNIQUE(field_key, revision),
    FOREIGN KEY(field_key) REFERENCES active_note_fields(field_key) ON DELETE RESTRICT
);

CREATE TABLE IF NOT EXISTS notebook_backup_change_log (
    change_seq INTEGER PRIMARY KEY AUTOINCREMENT,
    table_name TEXT NOT NULL,
    record_key TEXT NOT NULL,
    operation TEXT NOT NULL,
    revision INTEGER NOT NULL,
    schema_version INTEGER NOT NULL,
    payload_json TEXT,
    payload_sha256 TEXT NOT NULL,
    occurred_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_notebook_backup_changes_record
ON notebook_backup_change_log(table_name, record_key, change_seq);

CREATE TABLE IF NOT EXISTS notebook_backup_cursors (
    target_id TEXT PRIMARY KEY,
    last_backed_up_change_seq INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK(last_backed_up_change_seq >= 0),
    CHECK(revision >= 1)
);

CREATE TABLE IF NOT EXISTS active_note_reflection_executions (
    execution_id TEXT PRIMARY KEY,
    formal_run_id TEXT NOT NULL,
    formal_step_id TEXT NOT NULL,
    field_key TEXT NOT NULL,
    target_revision INTEGER NOT NULL,
    target_content TEXT NOT NULL,
    target_modified_at TEXT,
    target_content_sha256 TEXT NOT NULL,
    daily_commit_receipt_sha256 TEXT NOT NULL,
    daily_source_manifest_sha256 TEXT NOT NULL,
    checked_at TEXT NOT NULL,
    daily_cutoff TEXT NOT NULL,
    eligibility TEXT NOT NULL,
    score_allowed INTEGER NOT NULL,
    evidence_bundle_json TEXT,
    evidence_bundle_sha256 TEXT,
    review_id TEXT,
    input_sha256 TEXT NOT NULL,
    prepare_receipt_json TEXT NOT NULL,
    prepare_receipt_sha256 TEXT NOT NULL,
    state TEXT NOT NULL,
    result_artifact_ref TEXT,
    result_artifact_sha256 TEXT,
    result_receipt_json TEXT,
    result_receipt_sha256 TEXT,
    revision INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(formal_run_id, formal_step_id),
    CHECK(score_allowed IN (0, 1)),
    CHECK(eligibility IN ('empty', 'not_mature', 'already_reviewed',
                          'evidence_unavailable', 'due')),
    CHECK(state IN ('prepared', 'committed', 'governance_outbox_pending',
                    'active_note_updated', 'active_note_revision_conflict')),
    CHECK(revision >= 1),
    FOREIGN KEY(field_key) REFERENCES active_note_fields(field_key) ON DELETE RESTRICT
);

CREATE TABLE IF NOT EXISTS active_note_reflection_reviews (
    review_id TEXT PRIMARY KEY,
    execution_id TEXT NOT NULL UNIQUE,
    field_key TEXT NOT NULL,
    target_revision INTEGER NOT NULL,
    score INTEGER,
    decision TEXT,
    rationale TEXT,
    thought TEXT,
    active_note_update_json TEXT,
    result_sha256 TEXT,
    state TEXT NOT NULL,
    revision INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(field_key, target_revision),
    CHECK(score IS NULL OR (score >= 1 AND score <= 10)),
    CHECK(state IN ('prepared', 'committed', 'governance_outbox_pending',
                    'active_note_updated', 'active_note_revision_conflict')),
    CHECK(revision >= 1),
    FOREIGN KEY(execution_id) REFERENCES active_note_reflection_executions(execution_id)
        ON DELETE RESTRICT
);

CREATE TABLE IF NOT EXISTS active_note_reflection_governance (
    review_id TEXT PRIMARY KEY,
    governance_request_id TEXT NOT NULL UNIQUE,
    canonical_document_json TEXT NOT NULL,
    document_sha256 TEXT NOT NULL,
    submission_receipt_sha256 TEXT,
    submission_receipt_json TEXT,
    approval_receipt_sha256 TEXT,
    application_receipt_json TEXT,
    application_receipt_sha256 TEXT,
    applied_receipt_sha256 TEXT,
    state TEXT NOT NULL,
    revision INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    CHECK(state IN ('pending', 'submitted', 'approved', 'applied',
                    'applied_stale_note_not_cleared')),
    CHECK(revision >= 1),
    FOREIGN KEY(review_id) REFERENCES active_note_reflection_reviews(review_id)
        ON DELETE RESTRICT
);
"""

NOTEBOOK_V3_MIGRATIONS: dict[int, str] = {
    1: ";\n".join(
        statement
        for statement in NOTEBOOK_V3_SCHEMA.split(";\n")
        if "active_note_reflection_" in statement
    ).replace("    submission_receipt_json TEXT,\n", "")
    + ";\n",
    2: """
    ALTER TABLE thread_ledger_tombstones
        ADD COLUMN terminal_proof_id TEXT NOT NULL DEFAULT 'legacy-unverified';
    ALTER TABLE thread_ledger_tombstones
        ADD COLUMN terminal_proof_receipt_id TEXT NOT NULL DEFAULT 'legacy-unverified';
    """,
    3: "ALTER TABLE active_note_reflection_governance ADD COLUMN submission_receipt_json TEXT;",
}


@dataclass(frozen=True, slots=True)
class ThreadLedgerRef:
    logical_work_thread_id: str
    thread_work_generation: int


@dataclass(frozen=True, slots=True)
class LedgerReadyReceipt:
    outbox_id: str
    thread_ref: ThreadLedgerRef
    container_revision: int
    created_at: str


@dataclass(frozen=True, slots=True)
class LedgerDestroyReceipt:
    outbox_id: str
    thread_ref: ThreadLedgerRef
    ledger_empty: bool
    terminal_kind: str
    terminal_proof_id: str
    terminal_proof_receipt_id: str
    destroyed_at: str
    receipt_sha256: str


@dataclass(frozen=True, slots=True)
class ThreadLedgerTask:
    ledger_task_id: str
    thread_ref: ThreadLedgerRef
    ordinal: int
    goal: str
    current_activity_and_progress: str
    confirmed_evidence: tuple[str, ...]
    operations_and_results: tuple[str, ...]
    next_step: str
    waiting_or_blockers: tuple[str, ...]
    source_path_ref: str | None
    visibility: str
    revision: int
    created_at: str
    updated_at: str

    def to_dict(self) -> dict[str, Any]:
        return {
            "ledger_task_id": self.ledger_task_id,
            "logical_work_thread_id": self.thread_ref.logical_work_thread_id,
            "thread_work_generation": self.thread_ref.thread_work_generation,
            "ordinal": self.ordinal,
            "goal": self.goal,
            "current_activity_and_progress": self.current_activity_and_progress,
            "confirmed_evidence": list(self.confirmed_evidence),
            "operations_and_results": list(self.operations_and_results),
            "next_step": self.next_step,
            "waiting_or_blockers": list(self.waiting_or_blockers),
            "source_path_ref": self.source_path_ref,
            "visibility": self.visibility,
            "revision": self.revision,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
        }


@dataclass(frozen=True, slots=True)
class LedgerTaskWriteOutcome:
    task: ThreadLedgerTask
    disposition: Literal["created", "updated", "unchanged"]


@dataclass(frozen=True, slots=True)
class ActiveNoteField:
    field_key: str
    display_name: str
    guidance: str
    content: str
    reason: str | None
    expression_scope: tuple[str, ...]
    revision: int
    modified_at: str | None
    modified_by: str

    def to_dict(self) -> dict[str, Any]:
        return {
            "field_key": self.field_key,
            "display_name": self.display_name,
            "guidance": self.guidance,
            "content": self.content,
            "reason": self.reason,
            "expression_scope": list(self.expression_scope),
            "revision": self.revision,
            "modified_at": self.modified_at,
            "modified_by": self.modified_by,
        }


@dataclass(frozen=True, slots=True)
class ActiveNoteWriteOutcome:
    field: ActiveNoteField
    disposition: Literal["updated", "unchanged"]


@dataclass(frozen=True, slots=True)
class ActiveStatusSnapshot:
    revision: str
    active_subagents: tuple[str, ...] = ()
    active_governance_votes: tuple[str, ...] = ()


@dataclass(frozen=True, slots=True)
class NotebookContextSnapshot:
    frozen_at: str
    thread_ref: ThreadLedgerRef
    container_revision: int
    tasks: tuple[ThreadLedgerTask, ...]
    active_status: ActiveStatusSnapshot
    active_notes: tuple[ActiveNoteField, ...]
    backup_change_seq: int

    def render_prompt_segments(self) -> tuple[str, ...]:
        segments: list[str] = []
        if self.tasks:
            lines = ["[当前逻辑工作线程的自动记账]"]
            for task in self.tasks:
                lines.extend(
                    (
                        task.goal
                        and (
                            f"任务 {task.ordinal}"
                            f"（ledger_task_id={task.ledger_task_id}）：{task.goal}"
                        ),
                        task.current_activity_and_progress
                        and f"当前行为与进展：{task.current_activity_and_progress}",
                        task.confirmed_evidence
                        and "已确认的证据：" + "；".join(task.confirmed_evidence),
                        task.operations_and_results
                        and "已执行的操作及结果："
                        + "；".join(task.operations_and_results),
                        task.next_step and f"下一步：{task.next_step}",
                        task.waiting_or_blockers
                        and "等待或阻塞：" + "；".join(task.waiting_or_blockers),
                        "",
                    )
                )
            segments.append("\n".join(str(line) for line in lines if line).rstrip())
        status_lines: list[str] = []
        if self.active_status.active_subagents:
            status_lines.append(
                "当前智能体任务：" + "、".join(self.active_status.active_subagents)
            )
        if self.active_status.active_governance_votes:
            status_lines.append(
                "当前核心管理员投票："
                + "；".join(self.active_status.active_governance_votes)
            )
        if status_lines:
            segments.append("[自动状态，只读]\n" + "\n".join(status_lines))
        notes = render_active_notes(self.active_notes)
        if notes:
            segments.append(notes)
        return tuple(segments)


def render_active_notes(fields: Sequence[ActiveNoteField]) -> str:
    lines = []
    for field in fields:
        if not field.content:
            continue
        line = f"{field.display_name}：{field.content}"
        if field.field_key == EMOTION_FIELD_KEY and field.reason:
            line += f"\n原因：{field.reason}"
        lines.append(line)
    return "[主动笔记]\n" + "\n".join(lines) if lines else ""


@dataclass(frozen=True, slots=True)
class _ThreadLedgerWorkingSet:
    lifecycle_state: str
    container_revision: int
    tasks: tuple[ThreadLedgerTask, ...]


def _serialized_working_set(method: Callable[..., Any]) -> Callable[..., Any]:
    @wraps(method)
    def wrapped(self: "SQLiteNotebookV3Repository", *args: Any, **kwargs: Any) -> Any:
        with self._working_set_lock:
            return method(self, *args, **kwargs)

    return wrapped


class SQLiteNotebookV3Repository:
    """Independent SQLite notebook for thread ledgers and active self-notes."""

    def __init__(self, path: str | Path, *, busy_timeout_ms: int = 5_000) -> None:
        self.database = SQLiteDatabase(
            path,
            schema_name="notebook_v3",
            supported_schema_version=NOTEBOOK_V3_SCHEMA_VERSION,
            schema_sql=NOTEBOOK_V3_SCHEMA,
            busy_timeout_ms=busy_timeout_ms,
            migrations=NOTEBOOK_V3_MIGRATIONS,
        )
        self._working_set_lock = threading.RLock()
        self._thread_working_sets: dict[
            ThreadLedgerRef, _ThreadLedgerWorkingSet
        ] = {}
        self._active_notes_working_set: tuple[ActiveNoteField, ...] = ()
        self._working_set_change_seq: int | None = None
        self._working_set_ready = False

    @property
    def path(self) -> Path:
        return self.database.path

    @_serialized_working_set
    def start(self) -> None:
        self.database.start()
        self._ensure_active_note_fields()
        self._restore_working_set()

    @_serialized_working_set
    def stop(self) -> None:
        try:
            self.database.stop()
        finally:
            self._thread_working_sets.clear()
            self._active_notes_working_set = ()
            self._working_set_change_seq = None
            self._working_set_ready = False

    @property
    def available(self) -> bool:
        with self._working_set_lock:
            return self.database.started and self._working_set_ready

    @_serialized_working_set
    def reload_working_set(self) -> None:
        """Explicitly accept database changes made outside this owner instance."""

        self._restore_working_set()

    def _restore_working_set(self) -> None:
        with self.database.transaction() as connection:
            container_rows = connection.execute(
                "SELECT * FROM thread_ledger_containers"
            ).fetchall()
            task_rows = connection.execute(
                """
                SELECT * FROM thread_ledger_tasks
                ORDER BY logical_work_thread_id, thread_work_generation, ordinal
                """
            ).fetchall()
            note_rows = connection.execute("SELECT * FROM active_note_fields").fetchall()
            change_row = connection.execute(
                "SELECT COALESCE(MAX(change_seq), 0) FROM notebook_backup_change_log"
            ).fetchone()
        grouped: dict[ThreadLedgerRef, list[ThreadLedgerTask]] = {}
        for row in task_rows:
            task = _decode_task(row)
            grouped.setdefault(task.thread_ref, []).append(task)
        self._thread_working_sets = {
            ThreadLedgerRef(
                str(row["logical_work_thread_id"]),
                int(row["thread_work_generation"]),
            ): _ThreadLedgerWorkingSet(
                lifecycle_state=str(row["lifecycle_state"]),
                container_revision=int(row["revision"]),
                tasks=tuple(
                    grouped.get(
                        ThreadLedgerRef(
                            str(row["logical_work_thread_id"]),
                            int(row["thread_work_generation"]),
                        ),
                        (),
                    )
                ),
            )
            for row in container_rows
        }
        self._active_notes_working_set = tuple(
            sorted(
                (_decode_active_note(row) for row in note_rows),
                key=lambda item: ACTIVE_NOTE_ORDER[item.field_key],
            )
        )
        self._working_set_change_seq = int(change_row[0])
        self._working_set_ready = True

    def _require_working_set(self) -> None:
        if not self._working_set_ready:
            raise RuntimeError("notebook.working_set_unavailable")

    def _thread_working_set(self, ref: ThreadLedgerRef) -> _ThreadLedgerWorkingSet:
        self._require_working_set()
        try:
            return self._thread_working_sets[ref]
        except KeyError as exc:
            raise KeyError("notebook.thread_ledger_container_not_found") from exc

    def _advance_working_set_change_seq(self, count: int) -> None:
        if self._working_set_change_seq is not None:
            self._working_set_change_seq += count

    def _replace_active_note_working_set(self, field: ActiveNoteField) -> None:
        self._active_notes_working_set = tuple(
            sorted(
                (
                    field if item.field_key == field.field_key else item
                    for item in self._active_notes_working_set
                ),
                key=lambda item: ACTIVE_NOTE_ORDER[item.field_key],
            )
        )

    def health(self) -> dict[str, Any]:
        return self.database.health(
            table_counts=(
                "thread_ledger_containers",
                "thread_ledger_tasks",
                "thread_ledger_tombstones",
                "active_note_fields",
                "active_note_reflection_executions",
                "active_note_reflection_reviews",
                "active_note_reflection_governance",
                "notebook_backup_change_log",
            )
        )

    @_serialized_working_set
    def ensure_thread_container(
        self,
        *,
        outbox_id: str,
        thread_ref: ThreadLedgerRef,
        idempotency_key: str,
        source_run_id: str,
    ) -> LedgerReadyReceipt:
        outbox_id = _bounded_text(outbox_id, "outbox_id", 160)
        idempotency_key = _bounded_text(idempotency_key, "idempotency_key", 512)
        source_run_id = _bounded_text(source_run_id, "source_run_id", 160)
        ref = _validated_thread_ref(thread_ref)
        now = utc_now().isoformat()
        created = False
        with self.database.transaction() as connection:
            tombstone = connection.execute(
                """
                SELECT destroy_outbox_id FROM thread_ledger_tombstones
                WHERE logical_work_thread_id = ? AND thread_work_generation = ?
                """,
                (ref.logical_work_thread_id, ref.thread_work_generation),
            ).fetchone()
            if tombstone is not None:
                raise RuntimeError("notebook.thread_ledger_generation_destroyed")
            existing = connection.execute(
                """
                SELECT * FROM thread_ledger_containers
                WHERE logical_work_thread_id = ? AND thread_work_generation = ?
                """,
                (ref.logical_work_thread_id, ref.thread_work_generation),
            ).fetchone()
            if existing is None:
                created = True
                connection.execute(
                    """
                    INSERT INTO thread_ledger_containers(
                        logical_work_thread_id, thread_work_generation,
                        create_outbox_id, create_idempotency_key, source_run_id,
                        lifecycle_state, revision, created_at, updated_at
                    ) VALUES(?, ?, ?, ?, ?, 'open', 1, ?, ?)
                    """,
                    (
                        ref.logical_work_thread_id,
                        ref.thread_work_generation,
                        outbox_id,
                        idempotency_key,
                        source_run_id,
                        now,
                        now,
                    ),
                )
                payload = {
                    "logical_work_thread_id": ref.logical_work_thread_id,
                    "thread_work_generation": ref.thread_work_generation,
                    "create_outbox_id": outbox_id,
                    "create_idempotency_key": idempotency_key,
                    "source_run_id": source_run_id,
                    "lifecycle_state": "open",
                    "revision": 1,
                    "created_at": now,
                    "updated_at": now,
                }
                _append_change(
                    connection,
                    table_name="thread_ledger_containers",
                    record_key=_thread_record_key(ref),
                    operation="create",
                    revision=1,
                    payload=payload,
                    occurred_at=now,
                )
                revision = 1
                created_at = now
            else:
                if (
                    str(existing["create_outbox_id"]) != outbox_id
                    or str(existing["create_idempotency_key"]) != idempotency_key
                    or str(existing["source_run_id"]) != source_run_id
                ):
                    raise RuntimeError("notebook.thread_ledger_create_conflict")
                revision = int(existing["revision"])
                created_at = str(existing["created_at"])
        cached = self._thread_working_sets.get(ref)
        if created:
            if cached is not None:
                raise RuntimeError("notebook.working_set_container_conflict")
            self._thread_working_sets[ref] = _ThreadLedgerWorkingSet(
                lifecycle_state="open",
                container_revision=revision,
                tasks=(),
            )
            self._advance_working_set_change_seq(1)
        elif cached is None or cached.container_revision != revision:
            raise RuntimeError("notebook.working_set_container_mismatch")
        return LedgerReadyReceipt(outbox_id, ref, revision, created_at)

    @_serialized_working_set
    def create_task(
        self,
        thread_ref: ThreadLedgerRef,
        *,
        goal: str,
        current_activity_and_progress: str = "",
        confirmed_evidence: Sequence[str] = (),
        operations_and_results: Sequence[str] = (),
        next_step: str = "",
        waiting_or_blockers: Sequence[str] = (),
        source_path_ref: str | None = None,
        visibility: Literal["thread", "private"] = "thread",
    ) -> ThreadLedgerTask:
        ref = _validated_thread_ref(thread_ref)
        values = _validated_task_values(
            goal=goal,
            current_activity_and_progress=current_activity_and_progress,
            confirmed_evidence=confirmed_evidence,
            operations_and_results=operations_and_results,
            next_step=next_step,
            waiting_or_blockers=waiting_or_blockers,
            source_path_ref=source_path_ref,
            visibility=visibility,
        )
        now = utc_now().isoformat()
        task_id = "LDT_" + uuid.uuid4().hex
        working = self._thread_working_set(ref)
        if working.lifecycle_state != "open":
            raise RuntimeError("notebook.thread_ledger_closing")
        if len(working.tasks) >= NOTEBOOK_V3_MAX_ACTIVE_TASKS:
            raise RuntimeError("notebook.thread_ledger_task_limit")
        ordinal = max((item.ordinal for item in working.tasks), default=0) + 1
        with self.database.transaction() as connection:
            task = _insert_ledger_task(
                connection,
                ref=ref,
                container_revision=working.container_revision,
                task_id=task_id,
                ordinal=ordinal,
                values=values,
                occurred_at=now,
            )
        working = self._thread_working_set(ref)
        self._thread_working_sets[ref] = _ThreadLedgerWorkingSet(
            lifecycle_state=working.lifecycle_state,
            container_revision=working.container_revision + 1,
            tasks=(*working.tasks, task),
        )
        self._advance_working_set_change_seq(1)
        return task

    def write_task_current(
        self,
        thread_ref: ThreadLedgerRef,
        *,
        ledger_task_id: str | None = None,
        goal: str | None = None,
        current_activity_and_progress: str | None = None,
        confirmed_evidence: Sequence[str] | None = None,
        operations_and_results: Sequence[str] | None = None,
        next_step: str | None = None,
        waiting_or_blockers: Sequence[str] | None = None,
        source_path_ref: str | None = None,
        visibility: Literal["thread", "private"] | None = None,
    ) -> ThreadLedgerTask:
        """Atomically create or update the current thread's writable ledger content."""

        return self.write_task_current_with_outcome(
            thread_ref,
            ledger_task_id=ledger_task_id,
            goal=goal,
            current_activity_and_progress=current_activity_and_progress,
            confirmed_evidence=confirmed_evidence,
            operations_and_results=operations_and_results,
            next_step=next_step,
            waiting_or_blockers=waiting_or_blockers,
            source_path_ref=source_path_ref,
            visibility=visibility,
        ).task

    @_serialized_working_set
    def write_task_current_with_outcome(
        self,
        thread_ref: ThreadLedgerRef,
        *,
        ledger_task_id: str | None = None,
        goal: str | None = None,
        current_activity_and_progress: str | None = None,
        confirmed_evidence: Sequence[str] | None = None,
        operations_and_results: Sequence[str] | None = None,
        next_step: str | None = None,
        waiting_or_blockers: Sequence[str] | None = None,
        source_path_ref: str | None = None,
        visibility: Literal["thread", "private"] | None = None,
    ) -> LedgerTaskWriteOutcome:
        """Return the row and disposition from the same serialized write."""

        ref = _validated_thread_ref(thread_ref)
        working = self._thread_working_set(ref)
        if working.lifecycle_state != "open":
            raise RuntimeError("notebook.thread_ledger_closing")
        current: ThreadLedgerTask | None = None
        if ledger_task_id is None and not working.tasks:
            if goal is None:
                raise ValueError("goal is required when the thread ledger is empty")
            values = _validated_task_values(
                goal=goal,
                current_activity_and_progress=(
                    "" if current_activity_and_progress is None else current_activity_and_progress
                ),
                confirmed_evidence=(
                    () if confirmed_evidence is None else confirmed_evidence
                ),
                operations_and_results=(
                    () if operations_and_results is None else operations_and_results
                ),
                next_step="" if next_step is None else next_step,
                waiting_or_blockers=(
                    () if waiting_or_blockers is None else waiting_or_blockers
                ),
                source_path_ref=source_path_ref,
                visibility="thread" if visibility is None else visibility,
            )
            task_id = "LDT_" + uuid.uuid4().hex
        else:
            if ledger_task_id is None:
                if len(working.tasks) != 1:
                    raise RuntimeError("notebook.thread_ledger_write_target_ambiguous")
                current = working.tasks[0]
            else:
                task_id = _bounded_text(ledger_task_id, "ledger_task_id", 160)
                current = next(
                    (item for item in working.tasks if item.ledger_task_id == task_id),
                    None,
                )
                if current is None:
                    raise KeyError("notebook.thread_ledger_task_not_found")
            if all(
                value is None
                for value in (
                    goal,
                    current_activity_and_progress,
                    confirmed_evidence,
                    operations_and_results,
                    next_step,
                    waiting_or_blockers,
                    source_path_ref,
                    visibility,
                )
            ):
                raise ValueError("at least one ledger field is required for an update")
            values = _validated_task_values(
                goal=current.goal if goal is None else goal,
                current_activity_and_progress=(current.current_activity_and_progress if current_activity_and_progress is None else current_activity_and_progress),
                confirmed_evidence=(current.confirmed_evidence if confirmed_evidence is None else confirmed_evidence),
                operations_and_results=(current.operations_and_results if operations_and_results is None else operations_and_results),
                next_step=current.next_step if next_step is None else next_step,
                waiting_or_blockers=(current.waiting_or_blockers if waiting_or_blockers is None else waiting_or_blockers),
                source_path_ref=(current.source_path_ref if source_path_ref is None else source_path_ref),
                visibility=current.visibility if visibility is None else visibility,
            )
            if _ledger_task_matches_values(current, values):
                return LedgerTaskWriteOutcome(task=current, disposition="unchanged")
        now = utc_now().isoformat()
        with self.database.transaction() as connection:
            if current is None:
                task = _insert_ledger_task(
                    connection,
                    ref=ref,
                    container_revision=working.container_revision,
                    task_id=task_id,
                    ordinal=1,
                    values=values,
                    occurred_at=now,
                )
                tasks = (*working.tasks, task)
            else:
                task = _update_ledger_task(
                    connection,
                    ref=ref,
                    container_revision=working.container_revision,
                    current=current,
                    values=values,
                    occurred_at=now,
                )
                tasks = tuple(
                    task if item.ledger_task_id == task.ledger_task_id else item
                    for item in working.tasks
                )
        self._thread_working_sets[ref] = _ThreadLedgerWorkingSet(
            lifecycle_state="open",
            container_revision=working.container_revision + 1,
            tasks=tasks,
        )
        self._advance_working_set_change_seq(1)
        return LedgerTaskWriteOutcome(
            task=task, disposition="created" if current is None else "updated"
        )

    @_serialized_working_set
    def clear_tasks_current(self, thread_ref: ThreadLedgerRef) -> int:
        """Atomically clear every writable task row, preserving container and notes."""

        ref = _validated_thread_ref(thread_ref)
        working = self._thread_working_set(ref)
        if working.lifecycle_state != "open":
            raise RuntimeError("notebook.thread_ledger_closing")
        if not working.tasks:
            return 0
        now = utc_now().isoformat()
        with self.database.transaction() as connection:
            connection.execute(
                """
                DELETE FROM thread_ledger_tasks
                WHERE logical_work_thread_id = ? AND thread_work_generation = ?
                """,
                (ref.logical_work_thread_id, ref.thread_work_generation),
            )
            for task in working.tasks:
                task_id = task.ledger_task_id
                deleted_revision = task.revision + 1
                _append_change(
                    connection,
                    table_name="thread_ledger_tasks",
                    record_key=task_id,
                    operation="delete",
                    revision=deleted_revision,
                    payload={
                        "ledger_task_id": task_id,
                        "logical_work_thread_id": ref.logical_work_thread_id,
                        "thread_work_generation": ref.thread_work_generation,
                        "deleted_revision": deleted_revision,
                    },
                    occurred_at=now,
                )
            _touch_container(connection, ref, working.container_revision, now)
        cleared_count = len(working.tasks)
        self._thread_working_sets[ref] = _ThreadLedgerWorkingSet(
            lifecycle_state="open",
            container_revision=working.container_revision + 1,
            tasks=(),
        )
        self._advance_working_set_change_seq(cleared_count)
        return cleared_count

    @_serialized_working_set
    def list_tasks(self, thread_ref: ThreadLedgerRef) -> tuple[ThreadLedgerTask, ...]:
        ref = _validated_thread_ref(thread_ref)
        return self._thread_working_set(ref).tasks

    @_serialized_working_set
    def ledger_completion_witness(
        self, thread_ref: ThreadLedgerRef, *, permitted_source_run_ids: Sequence[str],
    ) -> dict[str, Any]:
        """Read durable write history and live rows, not a model's completion claim."""
        ref = _validated_thread_ref(thread_ref)
        permitted = {str(value) for value in permitted_source_run_ids if str(value)}
        with self.database.transaction() as connection:
            container = connection.execute(
                """SELECT source_run_id, lifecycle_state, revision
                   FROM thread_ledger_containers
                   WHERE logical_work_thread_id = ? AND thread_work_generation = ?""",
                (ref.logical_work_thread_id, ref.thread_work_generation),
            ).fetchone()
            if container is None or str(container["source_run_id"]) not in permitted:
                raise RuntimeError("notebook.formal_ledger_owner_mismatch")
            if container["lifecycle_state"] != "open":
                raise RuntimeError("notebook.thread_ledger_closing")
            task_count = int(connection.execute(
                """SELECT COUNT(*) FROM thread_ledger_tasks
                   WHERE logical_work_thread_id = ? AND thread_work_generation = ?""",
                (ref.logical_work_thread_id, ref.thread_work_generation),
            ).fetchone()[0])
            change = connection.execute(
                """SELECT change_seq, record_key, payload_json, payload_sha256
                   FROM notebook_backup_change_log
                   WHERE table_name = 'thread_ledger_tasks'
                     AND operation IN ('create', 'update')
                     AND json_extract(payload_json, '$.logical_work_thread_id') = ?
                     AND json_extract(payload_json, '$.thread_work_generation') = ?
                   ORDER BY change_seq DESC LIMIT 1""",
                (ref.logical_work_thread_id, ref.thread_work_generation),
            ).fetchone()
        if change is not None:
            payload_json = str(change["payload_json"])
            if hashlib.sha256(payload_json.encode("utf-8")).hexdigest() != change["payload_sha256"]:
                raise RuntimeError("notebook.formal_ledger_witness_corrupted")
            payload = json.loads(payload_json)
            if (
                payload.get("logical_work_thread_id") != ref.logical_work_thread_id
                or payload.get("thread_work_generation") != ref.thread_work_generation
                or payload.get("ledger_task_id") != change["record_key"]
            ):
                raise RuntimeError("notebook.formal_ledger_witness_corrupted")
        return {
            "logical_work_thread_id": ref.logical_work_thread_id,
            "thread_work_generation": ref.thread_work_generation,
            "source_run_id": str(container["source_run_id"]),
            "container_revision": int(container["revision"]),
            "successful_write": change is not None,
            "write_change_seq": int(change["change_seq"]) if change is not None else None,
            "active_task_count": task_count,
        }

    @_serialized_working_set
    def get_task(
        self, thread_ref: ThreadLedgerRef, ledger_task_id: str
    ) -> ThreadLedgerTask:
        ref = _validated_thread_ref(thread_ref)
        task_id = _bounded_text(ledger_task_id, "ledger_task_id", 160)
        task = next(
            (
                item
                for item in self._thread_working_set(ref).tasks
                if item.ledger_task_id == task_id
            ),
            None,
        )
        if task is None:
            raise KeyError("notebook.thread_ledger_task_not_found")
        return task

    def update_task(
        self,
        thread_ref: ThreadLedgerRef,
        ledger_task_id: str,
        *,
        expected_revision: int,
        goal: str | None = None,
        current_activity_and_progress: str | None = None,
        confirmed_evidence: Sequence[str] | None = None,
        operations_and_results: Sequence[str] | None = None,
        next_step: str | None = None,
        waiting_or_blockers: Sequence[str] | None = None,
        source_path_ref: str | None = None,
        visibility: Literal["thread", "private"] | None = None,
    ) -> ThreadLedgerTask:
        return self._update_task(
            thread_ref,
            ledger_task_id,
            expected_revision=_positive_integer(
                expected_revision, "expected_revision"
            ),
            goal=goal,
            current_activity_and_progress=current_activity_and_progress,
            confirmed_evidence=confirmed_evidence,
            operations_and_results=operations_and_results,
            next_step=next_step,
            waiting_or_blockers=waiting_or_blockers,
            source_path_ref=source_path_ref,
            visibility=visibility,
        )

    def update_task_current(
        self,
        thread_ref: ThreadLedgerRef,
        ledger_task_id: str,
        *,
        goal: str | None = None,
        current_activity_and_progress: str | None = None,
        confirmed_evidence: Sequence[str] | None = None,
        operations_and_results: Sequence[str] | None = None,
        next_step: str | None = None,
        waiting_or_blockers: Sequence[str] | None = None,
        source_path_ref: str | None = None,
        visibility: Literal["thread", "private"] | None = None,
    ) -> ThreadLedgerTask:
        return self._update_task(
            thread_ref,
            ledger_task_id,
            expected_revision=None,
            goal=goal,
            current_activity_and_progress=current_activity_and_progress,
            confirmed_evidence=confirmed_evidence,
            operations_and_results=operations_and_results,
            next_step=next_step,
            waiting_or_blockers=waiting_or_blockers,
            source_path_ref=source_path_ref,
            visibility=visibility,
        )

    @_serialized_working_set
    def _update_task(
        self,
        thread_ref: ThreadLedgerRef,
        ledger_task_id: str,
        *,
        expected_revision: int | None,
        goal: str | None,
        current_activity_and_progress: str | None,
        confirmed_evidence: Sequence[str] | None,
        operations_and_results: Sequence[str] | None,
        next_step: str | None,
        waiting_or_blockers: Sequence[str] | None,
        source_path_ref: str | None,
        visibility: Literal["thread", "private"] | None,
    ) -> ThreadLedgerTask:
        ref = _validated_thread_ref(thread_ref)
        task_id = _bounded_text(ledger_task_id, "ledger_task_id", 160)
        working = self._thread_working_set(ref)
        if working.lifecycle_state != "open":
            raise RuntimeError("notebook.thread_ledger_closing")
        current = next(
            (item for item in working.tasks if item.ledger_task_id == task_id),
            None,
        )
        if current is None:
            raise KeyError("notebook.thread_ledger_task_not_found")
        if expected_revision is not None and current.revision != expected_revision:
            raise RuntimeError("notebook.thread_ledger_revision_conflict")
        now = utc_now().isoformat()
        values = _validated_task_values(
            goal=current.goal if goal is None else goal,
            current_activity_and_progress=(
                current.current_activity_and_progress
                if current_activity_and_progress is None
                else current_activity_and_progress
            ),
            confirmed_evidence=(
                current.confirmed_evidence
                if confirmed_evidence is None
                else confirmed_evidence
            ),
            operations_and_results=(
                current.operations_and_results
                if operations_and_results is None
                else operations_and_results
            ),
            next_step=current.next_step if next_step is None else next_step,
            waiting_or_blockers=(
                current.waiting_or_blockers
                if waiting_or_blockers is None
                else waiting_or_blockers
            ),
            source_path_ref=(
                current.source_path_ref if source_path_ref is None else source_path_ref
            ),
            visibility=current.visibility if visibility is None else visibility,
        )
        if _ledger_task_matches_values(current, values):
            if expected_revision is not None:
                with self.database.transaction() as connection:
                    row = connection.execute(
                        "SELECT revision FROM thread_ledger_tasks WHERE ledger_task_id = ?",
                        (task_id,),
                    ).fetchone()
                    if row is None or int(row["revision"]) != current.revision:
                        raise RuntimeError("notebook.thread_ledger_revision_conflict")
            return current
        now = utc_now().isoformat()
        with self.database.transaction() as connection:
            task = _update_ledger_task(
                connection,
                ref=ref,
                container_revision=working.container_revision,
                current=current,
                values=values,
                occurred_at=now,
            )
        self._thread_working_sets[ref] = _ThreadLedgerWorkingSet(
            lifecycle_state="open",
            container_revision=working.container_revision + 1,
            tasks=tuple(
                task if item.ledger_task_id == task_id else item
                for item in working.tasks
            ),
        )
        self._advance_working_set_change_seq(1)
        return task

    def finish_task(
        self,
        thread_ref: ThreadLedgerRef,
        ledger_task_id: str,
        *,
        expected_revision: int,
    ) -> None:
        self._finish_task(
            thread_ref,
            ledger_task_id,
            expected_revision=_positive_integer(
                expected_revision, "expected_revision"
            ),
        )

    def finish_task_current(
        self,
        thread_ref: ThreadLedgerRef,
        ledger_task_id: str,
    ) -> None:
        self._finish_task(thread_ref, ledger_task_id, expected_revision=None)

    @_serialized_working_set
    def _finish_task(
        self,
        thread_ref: ThreadLedgerRef,
        ledger_task_id: str,
        *,
        expected_revision: int | None,
    ) -> None:
        ref = _validated_thread_ref(thread_ref)
        task_id = _bounded_text(ledger_task_id, "ledger_task_id", 160)
        working = self._thread_working_set(ref)
        if working.lifecycle_state != "open":
            raise RuntimeError("notebook.thread_ledger_closing")
        task = next(
            (item for item in working.tasks if item.ledger_task_id == task_id),
            None,
        )
        if task is None:
            raise KeyError("notebook.thread_ledger_task_not_found")
        if expected_revision is not None and task.revision != expected_revision:
            raise RuntimeError("notebook.thread_ledger_revision_conflict")
        now = utc_now().isoformat()
        with self.database.transaction() as connection:
            deleted = connection.execute(
                "DELETE FROM thread_ledger_tasks WHERE ledger_task_id = ? AND revision = ?",
                (task_id, task.revision),
            ).rowcount
            if deleted != 1:
                raise RuntimeError("notebook.thread_ledger_revision_conflict")
            _append_change(
                connection,
                table_name="thread_ledger_tasks",
                record_key=task_id,
                operation="delete",
                revision=task.revision + 1,
                payload={
                    "ledger_task_id": task_id,
                    "logical_work_thread_id": ref.logical_work_thread_id,
                    "thread_work_generation": ref.thread_work_generation,
                    "deleted_revision": task.revision + 1,
                },
                occurred_at=now,
            )
            _touch_container(connection, ref, working.container_revision, now)
        self._thread_working_sets[ref] = _ThreadLedgerWorkingSet(
            lifecycle_state="open",
            container_revision=working.container_revision + 1,
            tasks=tuple(item for item in working.tasks if item.ledger_task_id != task_id),
        )
        self._advance_working_set_change_seq(1)

    @_serialized_working_set
    def begin_closing(
        self, thread_ref: ThreadLedgerRef, *, expected_revision: int
    ) -> int:
        ref = _validated_thread_ref(thread_ref)
        expected_revision = _positive_integer(expected_revision, "expected_revision")
        working = self._thread_working_sets.get(ref)
        if working is None:
            tombstone = self.database.read_one(
                """
                SELECT 1 FROM thread_ledger_tombstones
                WHERE logical_work_thread_id = ? AND thread_work_generation = ?
                """,
                (ref.logical_work_thread_id, ref.thread_work_generation),
            )
            if tombstone is not None:
                raise RuntimeError("notebook.thread_ledger_generation_destroyed")
            raise KeyError("notebook.thread_ledger_container_not_found")
        if (
            working.lifecycle_state == "closing"
            and working.container_revision == expected_revision + 1
        ):
            return working.container_revision
        if working.lifecycle_state != "open":
            raise RuntimeError("notebook.thread_ledger_not_open")
        if working.container_revision != expected_revision:
            raise RuntimeError("notebook.thread_ledger_revision_conflict")
        if working.tasks:
            raise RuntimeError("notebook.thread_ledger_not_empty")
        now = utc_now().isoformat()
        with self.database.transaction() as connection:
            next_revision = expected_revision + 1
            updated = connection.execute(
                """
                UPDATE thread_ledger_containers
                SET lifecycle_state = 'closing', revision = ?, updated_at = ?
                WHERE logical_work_thread_id = ? AND thread_work_generation = ?
                  AND revision = ?
                """,
                (
                    next_revision,
                    now,
                    ref.logical_work_thread_id,
                    ref.thread_work_generation,
                    expected_revision,
                ),
            ).rowcount
            if updated != 1:
                raise RuntimeError("notebook.thread_ledger_revision_conflict")
            payload = {
                "logical_work_thread_id": ref.logical_work_thread_id,
                "thread_work_generation": ref.thread_work_generation,
                "lifecycle_state": "closing",
                "revision": next_revision,
                "updated_at": now,
            }
            _append_change(
                connection,
                table_name="thread_ledger_containers",
                record_key=_thread_record_key(ref),
                operation="closing",
                revision=next_revision,
                payload=payload,
                occurred_at=now,
            )
        self._thread_working_sets[ref] = _ThreadLedgerWorkingSet(
            lifecycle_state="closing",
            container_revision=next_revision,
            tasks=(),
        )
        self._advance_working_set_change_seq(1)
        return next_revision

    @_serialized_working_set
    def destroy_thread_container(
        self,
        *,
        outbox_id: str,
        thread_ref: ThreadLedgerRef,
        idempotency_key: str,
        expected_revision: int,
        fencing_token: str,
        terminal_kind: str,
        terminal_proof_id: str,
        terminal_proof_receipt_id: str,
    ) -> LedgerDestroyReceipt:
        ref = _validated_thread_ref(thread_ref)
        outbox_id = _bounded_text(outbox_id, "outbox_id", 160)
        idempotency_key = _bounded_text(idempotency_key, "idempotency_key", 512)
        fencing_token = _bounded_text(fencing_token, "fencing_token", 512)
        terminal_kind = _bounded_text(terminal_kind, "terminal_kind", 64)
        terminal_proof_id = _bounded_text(
            terminal_proof_id,
            "terminal_proof_id",
            160,
        )
        terminal_proof_receipt_id = _bounded_text(
            terminal_proof_receipt_id,
            "terminal_proof_receipt_id",
            512,
        )
        expected_revision = _positive_integer(expected_revision, "expected_revision")
        working = self._thread_working_sets.get(ref)
        if working is not None:
            if working.lifecycle_state != "closing":
                raise RuntimeError("notebook.thread_ledger_not_closing")
            if working.container_revision != expected_revision:
                raise RuntimeError("notebook.thread_ledger_revision_conflict")
            if working.tasks:
                raise RuntimeError("notebook.thread_ledger_not_empty")
        replay = False
        now = utc_now().isoformat()
        with self.database.transaction() as connection:
            existing = connection.execute(
                """
                SELECT * FROM thread_ledger_tombstones
                WHERE logical_work_thread_id = ? AND thread_work_generation = ?
                """,
                (ref.logical_work_thread_id, ref.thread_work_generation),
            ).fetchone()
            if existing is not None:
                if (
                    str(existing["destroy_outbox_id"]) != outbox_id
                    or str(existing["destroy_idempotency_key"]) != idempotency_key
                    or str(existing["fencing_token"]) != fencing_token
                    or str(existing["terminal_kind"]) != terminal_kind
                    or str(existing["terminal_proof_id"]) != terminal_proof_id
                    or str(existing["terminal_proof_receipt_id"])
                    != terminal_proof_receipt_id
                ):
                    raise RuntimeError("notebook.thread_ledger_destroy_conflict")
                receipt = _decode_destroy_receipt(existing)
                replay = True
            else:
                if working is None:
                    raise KeyError("notebook.thread_ledger_container_not_found")
                receipt_payload = {
                    "destroy_outbox_id": outbox_id,
                    "logical_work_thread_id": ref.logical_work_thread_id,
                    "thread_work_generation": ref.thread_work_generation,
                    "ledger_empty": True,
                    "terminal_kind": terminal_kind,
                    "terminal_proof_id": terminal_proof_id,
                    "terminal_proof_receipt_id": terminal_proof_receipt_id,
                    "container_revision": expected_revision,
                    "destroyed_at": now,
                }
                receipt_sha256 = _sha256_json(receipt_payload)
                connection.execute(
                    """
                    INSERT INTO thread_ledger_tombstones(
                        logical_work_thread_id, thread_work_generation,
                        destroy_outbox_id, destroy_idempotency_key, fencing_token,
                        terminal_kind, terminal_proof_id, terminal_proof_receipt_id,
                        container_revision, destroyed_at, receipt_sha256
                    ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    """,
                    (
                        ref.logical_work_thread_id,
                        ref.thread_work_generation,
                        outbox_id,
                        idempotency_key,
                        fencing_token,
                        terminal_kind,
                        terminal_proof_id,
                        terminal_proof_receipt_id,
                        expected_revision,
                        now,
                        receipt_sha256,
                    ),
                )
                deleted = connection.execute(
                    """
                    DELETE FROM thread_ledger_containers
                    WHERE logical_work_thread_id = ? AND thread_work_generation = ?
                      AND lifecycle_state = 'closing' AND revision = ?
                    """,
                    (
                        ref.logical_work_thread_id,
                        ref.thread_work_generation,
                        expected_revision,
                    ),
                ).rowcount
                if deleted != 1:
                    raise RuntimeError("notebook.thread_ledger_revision_conflict")
                _append_change(
                    connection,
                    table_name="thread_ledger_containers",
                    record_key=_thread_record_key(ref),
                    operation="destroy",
                    revision=expected_revision + 1,
                    payload={
                        **receipt_payload,
                        "destroy_idempotency_key": idempotency_key,
                        "fencing_token": fencing_token,
                        "receipt_sha256": receipt_sha256,
                    },
                    occurred_at=now,
                )
                receipt = LedgerDestroyReceipt(
                    outbox_id=outbox_id,
                    thread_ref=ref,
                    ledger_empty=True,
                    terminal_kind=terminal_kind,
                    terminal_proof_id=terminal_proof_id,
                    terminal_proof_receipt_id=terminal_proof_receipt_id,
                    destroyed_at=now,
                    receipt_sha256=receipt_sha256,
                )
        if not replay:
            self._thread_working_sets.pop(ref, None)
            self._advance_working_set_change_seq(1)
        return receipt

    @_serialized_working_set
    def release_ready_revision(self, thread_ref: ThreadLedgerRef) -> int | None:
        """Return the exact open-container revision only when its ledger is empty."""

        ref = _validated_thread_ref(thread_ref)
        try:
            working = self._thread_working_set(ref)
        except KeyError:
            return None
        return (
            working.container_revision
            if working.lifecycle_state == "open" and not working.tasks
            else None
        )

    @_serialized_working_set
    def read_active_notes(self) -> tuple[ActiveNoteField, ...]:
        self._require_working_set()
        return self._active_notes_working_set

    def set_active_note(
        self,
        field_key: str,
        *,
        content: str,
        expected_revision: int,
        modified_by: str,
        reason: str | None = None,
    ) -> ActiveNoteField:
        return self._set_active_note(
            field_key,
            content=content,
            expected_revision=_nonnegative_integer(
                expected_revision, "expected_revision"
            ),
            modified_by=modified_by,
            reason=reason,
        ).field

    def set_active_note_current(
        self,
        field_key: str,
        *,
        content: str,
        modified_by: str,
        reason: str | None = None,
    ) -> ActiveNoteField:
        return self.set_active_note_current_with_outcome(
            field_key, content=content, modified_by=modified_by, reason=reason
        ).field

    def set_active_note_current_with_outcome(
        self,
        field_key: str,
        *,
        content: str,
        modified_by: str,
        reason: str | None = None,
    ) -> ActiveNoteWriteOutcome:
        """Return the field and disposition from the same serialized write."""

        return self._set_active_note(
            field_key,
            content=content,
            expected_revision=None,
            modified_by=modified_by,
            reason=reason,
        )

    @_serialized_working_set
    def _set_active_note(
        self,
        field_key: str,
        *,
        content: str,
        expected_revision: int | None,
        modified_by: str,
        reason: str | None,
    ) -> ActiveNoteWriteOutcome:
        key = _validated_active_note_key(field_key)
        content = _bounded_text(
            content,
            "content",
            NOTEBOOK_V3_MAX_FIELD_CHARACTERS,
            allow_empty=True,
        )
        modified_by = _bounded_text(modified_by, "modified_by", 128)
        if key == EMOTION_FIELD_KEY:
            if content and not (reason or "").strip():
                raise ValueError("emotion calibration requires a reason")
            reason = _bounded_text(
                reason or "",
                "reason",
                4_096,
                allow_empty=not bool(content),
            ) or None
            expression_scope = EMOTION_EXPRESSION_SCOPE if content else ()
        else:
            if reason not in (None, ""):
                raise ValueError("reason is valid only for emotion calibration")
            reason = None
            expression_scope = ()
        self._require_working_set()
        current = next(
            (item for item in self._active_notes_working_set if item.field_key == key),
            None,
        )
        if current is None:
            raise RuntimeError("notebook.active_note_schema_incomplete")
        current_revision = current.revision
        if expected_revision is not None and current_revision != expected_revision:
            raise RuntimeError("notebook.active_note_revision_conflict")
        current_total = sum(len(item.content) for item in self._active_notes_working_set)
        proposed_total = current_total - len(current.content) + len(content)
        if proposed_total > NOTEBOOK_V3_ACTIVE_NOTE_TOTAL_CHARACTERS:
            raise ValueError("active note total character limit exceeded")
        if (
            content == current.content
            and reason == current.reason
            and tuple(expression_scope) == current.expression_scope
            and modified_by == current.modified_by
        ):
            if expected_revision is not None:
                with self.database.transaction() as connection:
                    row = connection.execute(
                        "SELECT revision FROM active_note_fields WHERE field_key = ?",
                        (key,),
                    ).fetchone()
                    if row is None or int(row["revision"]) != current_revision:
                        raise RuntimeError("notebook.active_note_revision_conflict")
            return ActiveNoteWriteOutcome(field=current, disposition="unchanged")
        revision = current_revision + 1
        operation = "clear" if not content else "set"
        scope_json = _canonical_json(expression_scope) if expression_scope else None
        now = utc_now().isoformat()
        with self.database.transaction() as connection:
            updated = connection.execute(
                """
                UPDATE active_note_fields
                SET content = ?, reason = ?, expression_scope_json = ?,
                    revision = ?, modified_at = ?, modified_by = ?
                WHERE field_key = ? AND revision = ?
                """,
                (
                    content,
                    reason,
                    scope_json,
                    revision,
                    now,
                    modified_by,
                    key,
                    current_revision,
                ),
            ).rowcount
            if updated != 1:
                raise RuntimeError("notebook.active_note_revision_conflict")
            content_payload = {
                "field_key": key,
                "revision": revision,
                "content": content,
                "reason": reason,
                "expression_scope": list(expression_scope),
                "modified_at": now,
                "modified_by": modified_by,
            }
            content_payload_json = _canonical_json(content_payload)
            content_payload_sha256 = hashlib.sha256(
                content_payload_json.encode("utf-8")
            ).hexdigest()
            connection.execute(
                """
                INSERT INTO active_note_field_revisions(
                    revision_id, field_key, revision, operation, content, reason,
                    expression_scope_json, modified_at, modified_by, content_sha256
                ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    "ANR_" + uuid.uuid4().hex,
                    key,
                    revision,
                    operation,
                    content,
                    reason,
                    scope_json,
                    now,
                    modified_by,
                    content_payload_sha256,
                ),
            )
            _append_change(
                connection,
                table_name="active_note_fields",
                record_key=key,
                operation=operation,
                revision=revision,
                payload=content_payload,
                serialized_payload_json=content_payload_json,
                payload_sha256=content_payload_sha256,
                occurred_at=now,
            )
        result = ActiveNoteField(
            field_key=current.field_key,
            display_name=current.display_name,
            guidance=current.guidance,
            content=content,
            reason=reason,
            expression_scope=tuple(expression_scope),
            revision=revision,
            modified_at=now,
            modified_by=modified_by,
        )
        self._replace_active_note_working_set(result)
        self._advance_working_set_change_seq(1)
        return ActiveNoteWriteOutcome(field=result, disposition="updated")

    @_serialized_working_set
    def reflection_due(self, *, now: datetime | None = None) -> bool:
        self._require_working_set()
        field = next(
            (
                item
                for item in self._active_notes_working_set
                if item.field_key == REFLECTION_FIELD_KEY
            ),
            None,
        )
        if field is None or not field.content.strip() or field.modified_at is None:
            return False
        modified_at = datetime.fromisoformat(field.modified_at)
        if modified_at.tzinfo is None:
            modified_at = modified_at.replace(tzinfo=timezone.utc)
        current = now or utc_now()
        return current > modified_at + timedelta(days=7)

    def inspect_reflection_task_preview(
        self,
        request: Mapping[str, Any],
    ) -> dict[str, Any]:
        """Preview task-bound reflection eligibility without consuming a review."""
        values = _validated_reflection_task_preview_request(request)
        checked_at = _parse_utc_timestamp(values["checked_at"], "checked_at")
        cutoff = _parse_utc_timestamp(values["daily_cutoff"], "daily_cutoff")
        if cutoff > checked_at:
            raise ValueError("reflection cutoff is after checked_at")
        execution_id = "NRE_" + _sha256_json(
            [values["formal_run_id"], values["formal_step_id"]]
        )[:40]
        with self.database.transaction() as connection:
            target = connection.execute(
                "SELECT * FROM active_note_fields WHERE field_key = ?",
                (REFLECTION_FIELD_KEY,),
            ).fetchone()
            if target is None:
                raise RuntimeError("notebook.reflection_field_missing")
            content = str(target["content"])
            modified_at = (
                None if target["modified_at"] is None else str(target["modified_at"])
            )
            blank = not content.strip()
            mature = False
            if not blank and modified_at is not None:
                modified = _parse_utc_timestamp(modified_at, "target_modified_at")
                mature = checked_at > modified + timedelta(days=7)
            prior = connection.execute(
                """
                SELECT execution_id FROM active_note_reflection_reviews
                WHERE field_key = ? AND target_revision = ?
                """,
                (REFLECTION_FIELD_KEY, int(target["revision"])),
            ).fetchone()
            already_reviewed = (
                prior is not None and str(prior["execution_id"]) != execution_id
            )
            input_sha256 = _sha256_json(values)
            body = {
                **values,
                "target": {
                    "field_key": REFLECTION_FIELD_KEY,
                    "revision": int(target["revision"]),
                    "content": content,
                    "modified_at": modified_at,
                    "content_sha256": hashlib.sha256(
                        content.encode("utf-8")
                    ).hexdigest(),
                },
                "blank": blank,
                "mature_strictly_over_7d": mature,
                "already_reviewed": already_reviewed,
                "input_sha256": input_sha256,
            }
            return {
                **body,
                "preview_receipt_sha256": _sha256_json(body),
            }

    def inspect_reflection_target(
        self,
        request: Mapping[str, Any],
    ) -> dict[str, Any]:
        """Read the target needed to freeze evidence without consuming a review."""
        values = _validated_reflection_target_request(request)
        checked_at = _parse_utc_timestamp(values["checked_at"], "checked_at")
        cutoff = _parse_utc_timestamp(values["daily_cutoff"], "daily_cutoff")
        if cutoff > checked_at:
            raise ValueError("reflection cutoff is after checked_at")
        with self.database.transaction() as connection:
            target = connection.execute(
                "SELECT * FROM active_note_fields WHERE field_key = ?",
                (REFLECTION_FIELD_KEY,),
            ).fetchone()
            if target is None:
                raise RuntimeError("notebook.reflection_field_missing")
            content = str(target["content"])
            modified_at = (
                None if target["modified_at"] is None else str(target["modified_at"])
            )
            blank = not content.strip()
            mature = False
            if not blank and modified_at is not None:
                modified = _parse_utc_timestamp(modified_at, "target_modified_at")
                mature = checked_at > modified + timedelta(days=7)
            input_sha256 = _sha256_json(values)
            body = {
                **values,
                "target": {
                    "field_key": REFLECTION_FIELD_KEY,
                    "revision": int(target["revision"]),
                    "content": content,
                    "modified_at": modified_at,
                    "content_sha256": hashlib.sha256(
                        content.encode("utf-8")
                    ).hexdigest(),
                },
                "blank": blank,
                "mature_strictly_over_7d": mature,
                "input_sha256": input_sha256,
            }
            return {
                **body,
                "target_receipt_sha256": _sha256_json(body),
            }

    def prepare_reflection(
        self,
        request: Mapping[str, Any],
        *,
        evidence_bundle: Mapping[str, Any] | None,
    ) -> dict[str, Any]:
        """Atomically bind one daily execution to the note revision seen at start."""
        values = _validated_reflection_prepare_request(request)
        target_receipt = values.pop("target_receipt")
        evidence = None if evidence_bundle is None else dict(evidence_bundle)
        execution_id = "NRE_" + _sha256_json(
            [values["formal_run_id"], values["formal_step_id"]]
        )[:40]
        input_value = {
            **values,
            "target_receipt": target_receipt,
            "evidence_bundle": evidence,
        }
        input_sha256 = _sha256_json(input_value)
        now = utc_now().isoformat()
        with self.database.transaction() as connection:
            existing = connection.execute(
                "SELECT * FROM active_note_reflection_executions WHERE execution_id = ?",
                (execution_id,),
            ).fetchone()
            if existing is not None:
                if str(existing["input_sha256"]) != input_sha256:
                    raise RuntimeError("notebook.reflection_execution_conflict")
                return json.loads(str(existing["prepare_receipt_json"]))

            target = connection.execute(
                "SELECT * FROM active_note_fields WHERE field_key = ?",
                (REFLECTION_FIELD_KEY,),
            ).fetchone()
            if target is None:
                raise RuntimeError("notebook.reflection_field_missing")
            target_revision = int(target["revision"])
            target_content = str(target["content"])
            target_modified_at = (
                None if target["modified_at"] is None else str(target["modified_at"])
            )
            if (
                target_revision != int(target_receipt["target"]["revision"])
                or target_content != str(target_receipt["target"]["content"])
                or hashlib.sha256(target_content.encode("utf-8")).hexdigest()
                != str(target_receipt["target"]["content_sha256"])
                or target_modified_at != target_receipt["target"]["modified_at"]
            ):
                raise RuntimeError("notebook.reflection_target_drift")
            checked_at = _parse_utc_timestamp(values["checked_at"], "checked_at")
            cutoff = _parse_utc_timestamp(values["daily_cutoff"], "daily_cutoff")
            if cutoff > checked_at:
                raise ValueError("reflection cutoff is after checked_at")
            eligibility = "empty"
            if target_content.strip() and target_modified_at is not None:
                modified = _parse_utc_timestamp(target_modified_at, "target_modified_at")
                if checked_at <= modified + timedelta(days=7):
                    eligibility = "not_mature"
                elif evidence is None or not _valid_reflection_evidence(
                    evidence,
                    field_key=REFLECTION_FIELD_KEY,
                    target_revision=target_revision,
                    window_start=target_modified_at,
                    window_end=values["daily_cutoff"],
                ):
                    eligibility = "evidence_unavailable"
                else:
                    eligibility = "due"
            score_allowed = eligibility == "due"
            review_id: str | None = None
            if score_allowed:
                review_id = "NRV_" + _sha256_json(
                    [REFLECTION_FIELD_KEY, target_revision]
                )[:40]
                prior = connection.execute(
                    """
                    SELECT review_id, execution_id FROM active_note_reflection_reviews
                    WHERE field_key = ? AND target_revision = ?
                    """,
                    (REFLECTION_FIELD_KEY, target_revision),
                ).fetchone()
                if prior is not None and str(prior["execution_id"]) != execution_id:
                    # Exactly-once scoring belongs to the first execution for this revision.
                    eligibility = "already_reviewed"
                    score_allowed = False
                    review_id = None

            receipt_body = {
                "schema_version": 1,
                "execution_id": execution_id,
                "formal_run_id": values["formal_run_id"],
                "formal_step_id": values["formal_step_id"],
                "daily_commit_receipt_sha256": values[
                    "daily_commit_receipt_sha256"
                ],
                "daily_source_manifest_sha256": values[
                    "daily_source_manifest_sha256"
                ],
                "checked_at": values["checked_at"],
                "daily_cutoff": values["daily_cutoff"],
                "eligibility": eligibility,
                "score_allowed": score_allowed,
                "target": {
                    "field_key": REFLECTION_FIELD_KEY,
                    "revision": target_revision,
                    "content": target_content,
                    "modified_at": target_modified_at,
                    "content_sha256": hashlib.sha256(
                        target_content.encode("utf-8")
                    ).hexdigest(),
                },
                "evidence_window": (
                    None
                    if evidence is None
                    else {
                        "window_start": evidence.get("window_start"),
                        "window_end_exclusive": evidence.get(
                            "window_end_exclusive"
                        ),
                        "record_count": evidence.get("record_count"),
                        "source_fingerprint_sha256": evidence.get(
                            "source_fingerprint_sha256"
                        ),
                        "p0_batch_refs": evidence.get("p0_batch_refs"),
                        "coverage_sha256": evidence.get("coverage_sha256"),
                    }
                ),
                "review_id": review_id,
                "input_sha256": input_sha256,
            }
            receipt = {
                **receipt_body,
                "receipt_sha256": _sha256_json(receipt_body),
            }
            row_value = {
                "execution_id": execution_id,
                "formal_run_id": values["formal_run_id"],
                "formal_step_id": values["formal_step_id"],
                "field_key": REFLECTION_FIELD_KEY,
                "target_revision": target_revision,
                "target_content": target_content,
                "target_modified_at": target_modified_at,
                "target_content_sha256": receipt_body["target"]["content_sha256"],
                "daily_commit_receipt_sha256": values[
                    "daily_commit_receipt_sha256"
                ],
                "daily_source_manifest_sha256": values[
                    "daily_source_manifest_sha256"
                ],
                "checked_at": values["checked_at"],
                "daily_cutoff": values["daily_cutoff"],
                "eligibility": eligibility,
                "score_allowed": int(score_allowed),
                "evidence_bundle_json": (
                    None if evidence is None else _canonical_json(evidence)
                ),
                "evidence_bundle_sha256": (
                    None if evidence is None else _sha256_json(evidence)
                ),
                "review_id": review_id,
                "input_sha256": input_sha256,
                "prepare_receipt_json": _canonical_json(receipt),
                "prepare_receipt_sha256": receipt["receipt_sha256"],
                "state": "prepared",
                "result_artifact_ref": None,
                "result_artifact_sha256": None,
                "result_receipt_json": None,
                "result_receipt_sha256": None,
                "revision": 1,
                "created_at": now,
                "updated_at": now,
            }
            _insert_reflection_execution(connection, row_value)
            _append_change(
                connection,
                table_name="active_note_reflection_executions",
                record_key=execution_id,
                operation="upsert",
                revision=1,
                payload=row_value,
                occurred_at=now,
            )
            if review_id is not None:
                review_value = {
                    "review_id": review_id,
                    "execution_id": execution_id,
                    "field_key": REFLECTION_FIELD_KEY,
                    "target_revision": target_revision,
                    "score": None,
                    "decision": None,
                    "rationale": None,
                    "thought": None,
                    "active_note_update_json": None,
                    "result_sha256": None,
                    "state": "prepared",
                    "revision": 1,
                    "created_at": now,
                    "updated_at": now,
                }
                _insert_reflection_review(connection, review_value)
                _append_change(
                    connection,
                    table_name="active_note_reflection_reviews",
                    record_key=review_id,
                    operation="upsert",
                    revision=1,
                    payload=review_value,
                    occurred_at=now,
                )
        self._working_set_change_seq = None
        return receipt

    @_serialized_working_set
    def commit_reflection(
        self,
        request: Mapping[str, Any],
        *,
        result_artifact_ref: str,
        result_artifact_sha256: str,
    ) -> dict[str, Any]:
        values = _validated_reflection_result(request)
        artifact_ref = _bounded_text(result_artifact_ref, "result_artifact_ref", 512)
        artifact_sha = _required_sha256(result_artifact_sha256, "result_artifact_sha256")
        result_sha256 = _sha256_json(values)
        now = utc_now().isoformat()
        note_changed: bool | None = None
        note_update: Mapping[str, Any] | None = None
        with self.database.transaction() as connection:
            execution = connection.execute(
                "SELECT * FROM active_note_reflection_executions WHERE execution_id = ?",
                (values["execution_id"],),
            ).fetchone()
            if execution is None:
                raise RuntimeError("notebook.reflection_execution_missing")
            if str(execution["prepare_receipt_sha256"]) != values[
                "prepare_receipt_sha256"
            ]:
                raise RuntimeError("notebook.reflection_prepare_receipt_mismatch")
            if execution["result_receipt_json"] is not None:
                if str(execution["result_artifact_sha256"]) != artifact_sha:
                    raise RuntimeError("notebook.reflection_result_conflict")
                return json.loads(str(execution["result_receipt_json"]))

            score_allowed = bool(execution["score_allowed"])
            eligibility = str(execution["eligibility"])
            score = values["score"]
            update = values["active_note_update"]
            document = values["prompt_change_document"]
            if not score_allowed:
                if score is not None or document is not None:
                    raise ValueError("notebook.reflection_score_not_allowed")
                if update is not None:
                    if eligibility != "empty":
                        raise ValueError("notebook.reflection_score_not_allowed")
                    if not str(update["content"]).strip():
                        raise ValueError("notebook.reflection_initial_note_empty")
                decision = "observed_without_score"
            else:
                if score is None:
                    raise ValueError("notebook.reflection_score_required")
                decision = _reflection_decision(score)
                if score <= 8 and document is not None:
                    raise ValueError("notebook.reflection_governance_not_allowed")
                if score >= 9 and (update is not None or document is None):
                    raise ValueError("notebook.reflection_governance_document_required")

            review_id = None if execution["review_id"] is None else str(execution["review_id"])
            state = "committed"
            governance_request_id: str | None = None
            if update is not None:
                note_update = update
                if (
                    update["expected_revision"] != int(execution["target_revision"])
                    or (score_allowed and review_id is None)
                ):
                    raise ValueError("notebook.reflection_note_update_binding_invalid")
                note_changed = _reflection_active_note_cas_update(
                    connection,
                    update,
                    modified_by="beichen_reflection",
                    occurred_at=now,
                )
                state = (
                    "active_note_updated"
                    if note_changed
                    else "active_note_revision_conflict"
                )
            if document is not None:
                if review_id is None:
                    raise ValueError("notebook.reflection_review_missing")
                governance_request_id = "NRG_" + _sha256_json(
                    [review_id, document["document_sha256"]]
                )[:40]
                governance_value = {
                    "review_id": review_id,
                    "governance_request_id": governance_request_id,
                    "canonical_document_json": _canonical_json(document),
                    "document_sha256": document["document_sha256"],
                    "submission_receipt_sha256": None,
                    "submission_receipt_json": None,
                    "approval_receipt_sha256": None,
                    "application_receipt_json": None,
                    "application_receipt_sha256": None,
                    "applied_receipt_sha256": None,
                    "state": "pending",
                    "revision": 1,
                    "created_at": now,
                    "updated_at": now,
                }
                _insert_reflection_governance(connection, governance_value)
                _append_change(
                    connection,
                    table_name="active_note_reflection_governance",
                    record_key=governance_request_id,
                    operation="upsert",
                    revision=1,
                    payload=governance_value,
                    occurred_at=now,
                )
                state = "governance_outbox_pending"

            if review_id is not None:
                review = connection.execute(
                    "SELECT * FROM active_note_reflection_reviews WHERE review_id = ?",
                    (review_id,),
                ).fetchone()
                if review is None:
                    raise RuntimeError("notebook.reflection_review_missing")
                review_revision = int(review["revision"]) + 1
                review_value = {
                    **{key: review[key] for key in review.keys()},
                    "score": score,
                    "decision": decision,
                    "rationale": values["rationale"],
                    "thought": values.get("thought"),
                    "active_note_update_json": (
                        None if update is None else _canonical_json(update)
                    ),
                    "result_sha256": result_sha256,
                    "state": state,
                    "revision": review_revision,
                    "updated_at": now,
                }
                _replace_reflection_review(connection, review_value)
                _append_change(
                    connection,
                    table_name="active_note_reflection_reviews",
                    record_key=review_id,
                    operation="upsert",
                    revision=review_revision,
                    payload=review_value,
                    occurred_at=now,
                )
            receipt_body = {
                "schema_version": 1,
                "execution_id": values["execution_id"],
                "review_id": review_id,
                "score": score,
                "decision": decision,
                "state": state,
                "governance_request_id": governance_request_id,
                "result_artifact_ref": artifact_ref,
                "result_artifact_sha256": artifact_sha,
            }
            receipt = {**receipt_body, "receipt_sha256": _sha256_json(receipt_body)}
            execution_value = {
                **{key: execution[key] for key in execution.keys()},
                "state": state,
                "result_artifact_ref": artifact_ref,
                "result_artifact_sha256": artifact_sha,
                "result_receipt_json": _canonical_json(receipt),
                "result_receipt_sha256": receipt["receipt_sha256"],
                "revision": int(execution["revision"]) + 1,
                "updated_at": now,
            }
            _replace_reflection_execution(connection, execution_value)
            _append_change(
                connection,
                table_name="active_note_reflection_executions",
                record_key=values["execution_id"],
                operation="upsert",
                revision=execution_value["revision"],
                payload=execution_value,
                occurred_at=now,
            )
        if note_changed and note_update is not None:
            current = next(
                item
                for item in self._active_notes_working_set
                if item.field_key == REFLECTION_FIELD_KEY
            )
            self._replace_active_note_working_set(
                ActiveNoteField(
                    field_key=current.field_key,
                    display_name=current.display_name,
                    guidance=current.guidance,
                    content=str(note_update["content"]),
                    reason=None,
                    expression_scope=(),
                    revision=current.revision + 1,
                    modified_at=now,
                    modified_by="beichen_reflection",
                )
            )
        elif note_changed is False:
            self._restore_working_set()
        self._working_set_change_seq = None
        return receipt

    def replay_reflection(self, execution_id: str) -> dict[str, Any]:
        identifier = _bounded_text(execution_id, "execution_id", 160)
        row = self.database.read_one(
            "SELECT * FROM active_note_reflection_executions WHERE execution_id = ?",
            (identifier,),
        )
        if row is None:
            raise RuntimeError("notebook.reflection_execution_missing")
        governance = None
        if row["review_id"] is not None:
            governance_row = self.database.read_one(
                "SELECT * FROM active_note_reflection_governance WHERE review_id = ?",
                (str(row["review_id"]),),
            )
            governance = (
                None
                if governance_row is None
                else {key: governance_row[key] for key in governance_row.keys()}
            )
        return {
            "execution_id": identifier,
            "state": str(row["state"]),
            "prepare_receipt": json.loads(str(row["prepare_receipt_json"])),
            "result_receipt": (
                None
                if row["result_receipt_json"] is None
                else json.loads(str(row["result_receipt_json"]))
            ),
            "governance": governance,
        }

    @_serialized_working_set
    def reconcile_reflection_governance(
        self, request: Mapping[str, Any]
    ) -> dict[str, Any]:
        values = _validated_reflection_reconcile_request(request)
        now = utc_now().isoformat()
        with self.database.transaction() as connection:
            governance = connection.execute(
                """
                SELECT * FROM active_note_reflection_governance
                WHERE governance_request_id = ?
                """,
                (values["governance_request_id"],),
            ).fetchone()
            if governance is None:
                raise RuntimeError("notebook.reflection_governance_missing")
            if str(governance["document_sha256"]) != values["document_sha256"]:
                raise RuntimeError("notebook.reflection_governance_document_mismatch")
            if str(governance["state"]).startswith("applied"):
                return {
                    "schema_version": 1,
                    "governance_request_id": values["governance_request_id"],
                    "document_sha256": values["document_sha256"],
                    "state": str(governance["state"]),
                    "applied_receipt_sha256": str(
                        governance["applied_receipt_sha256"]
                    ),
                }
            review = connection.execute(
                "SELECT * FROM active_note_reflection_reviews WHERE review_id = ?",
                (str(governance["review_id"]),),
            ).fetchone()
            if review is None:
                raise RuntimeError("notebook.reflection_review_missing")
            target_revision = int(review["target_revision"])
            cleared = _reflection_active_note_cas_update(
                connection,
                {
                    "expected_revision": target_revision,
                    "content": "",
                    "reason": None,
                },
                modified_by="governance_application",
                occurred_at=now,
            )
            state = "applied" if cleared else "applied_stale_note_not_cleared"
            applied_body = {
                "schema_version": 1,
                "governance_request_id": values["governance_request_id"],
                "document_sha256": values["document_sha256"],
                "approval_receipt_sha256": values["approval_receipt_sha256"],
                "application_receipt_sha256": values[
                    "application_receipt_sha256"
                ],
                "state": state,
            }
            applied_sha = _sha256_json(applied_body)
            governance_value = {
                **{key: governance[key] for key in governance.keys()},
                "approval_receipt_sha256": values["approval_receipt_sha256"],
                "application_receipt_json": _canonical_json(
                    values["application_receipt"]
                ),
                "application_receipt_sha256": values[
                    "application_receipt_sha256"
                ],
                "applied_receipt_sha256": applied_sha,
                "state": state,
                "revision": int(governance["revision"]) + 1,
                "updated_at": now,
            }
            _replace_reflection_governance(connection, governance_value)
            _append_change(
                connection,
                table_name="active_note_reflection_governance",
                record_key=values["governance_request_id"],
                operation="upsert",
                revision=governance_value["revision"],
                payload=governance_value,
                occurred_at=now,
            )
        if cleared:
            current = next(
                item
                for item in self._active_notes_working_set
                if item.field_key == REFLECTION_FIELD_KEY
            )
            self._replace_active_note_working_set(
                ActiveNoteField(
                    field_key=current.field_key,
                    display_name=current.display_name,
                    guidance=current.guidance,
                    content="",
                    reason=None,
                    expression_scope=(),
                    revision=current.revision + 1,
                    modified_at=now,
                    modified_by="governance_application",
                )
            )
        else:
            self._restore_working_set()
        self._working_set_change_seq = None
        return {**applied_body, "applied_receipt_sha256": applied_sha}

    def prepare_reflection_governance_submission(
        self,
        execution_id: str,
        freeze_candidate: Callable[[dict[str, Any]], dict[str, Any]],
    ) -> dict[str, Any]:
        """Persist the fixed candidate in the existing reflection outbox."""
        replay = self.replay_reflection(execution_id)
        governance = replay["governance"]
        if governance is None:
            raise RuntimeError("notebook.reflection_governance_missing")
        with self.database.transaction() as connection:
            row = connection.execute(
                "SELECT * FROM active_note_reflection_governance WHERE review_id = ?",
                (governance["review_id"],),
            ).fetchone()
            if row["submission_receipt_json"] is not None:
                return json.loads(str(row["submission_receipt_json"]))
            document = json.loads(str(row["canonical_document_json"]))
            review = connection.execute(
                "SELECT rationale FROM active_note_reflection_reviews WHERE review_id = ?",
                (row["review_id"],),
            ).fetchone()
            submission = {
                "governance_request_id": str(row["governance_request_id"]),
                "document_sha256": str(row["document_sha256"]),
                "proposal_id": reflection_proposal_id(
                    str(row["governance_request_id"]), str(row["document_sha256"])
                ),
                "kind": "persona_update" if document["target_kind"] == "persona_prompt" else "work_mode_update",
                # The full assessment stays in the review; governance has a short single-line label.
                "reason": " ".join(str(review["rationale"]).split())[:512],
                "candidate": freeze_candidate(document),
                "submitted": False,
            }
            self._save_reflection_submission(connection, row, submission)
            return submission

    def record_reflection_governance_submission(
        self, execution_id: str, proposal_id: str, candidate_sha256: str
    ) -> dict[str, Any]:
        governance = self.replay_reflection(execution_id)["governance"]
        if governance is None or governance["submission_receipt_json"] is None:
            raise RuntimeError("notebook.reflection_governance_missing")
        with self.database.transaction() as connection:
            row = connection.execute(
                "SELECT * FROM active_note_reflection_governance WHERE review_id = ?",
                (governance["review_id"],),
            ).fetchone()
            submission = json.loads(str(row["submission_receipt_json"]))
            if (
                proposal_id != submission["proposal_id"]
                or candidate_sha256 != submission["candidate"]["candidate_sha256"]
            ):
                raise RuntimeError("notebook.reflection_submission_mismatch")
            if not submission["submitted"]:
                submission["submitted"] = True
                self._save_reflection_submission(connection, row, submission)
            return submission

    def _save_reflection_submission(
        self, connection: sqlite3.Connection, row: sqlite3.Row, submission: dict[str, Any]
    ) -> None:
        now = utc_now().isoformat()
        value = {
            **dict(row),
            "submission_receipt_json": _canonical_json(submission),
            "submission_receipt_sha256": _sha256_json(submission),
            "state": "submitted" if submission["submitted"] and row["state"] == "pending" else row["state"],
            "revision": int(row["revision"]) + 1,
            "updated_at": now,
        }
        _replace_reflection_governance(connection, value)
        _append_change(
            connection, table_name="active_note_reflection_governance",
            record_key=str(row["governance_request_id"]), operation="upsert",
            revision=value["revision"], payload=value, occurred_at=now,
        )
        self._working_set_change_seq = None

    def reconcile_reflection_proposal_application(
        self, *, proposal_id: str, candidate_sha256: str, approval_receipt_sha256: str,
    ) -> None:
        rows = self.database.read_all(
            "SELECT * FROM active_note_reflection_governance WHERE submission_receipt_json IS NOT NULL"
        )
        for row in rows:
            submission = json.loads(str(row["submission_receipt_json"]))
            if submission["proposal_id"] != proposal_id:
                continue
            if submission["candidate"]["candidate_sha256"] != candidate_sha256:
                raise RuntimeError("notebook.reflection_submission_mismatch")
            application_receipt = {
                "schema_version": 1,
                "governance_request_id": str(row["governance_request_id"]),
                "document_sha256": str(row["document_sha256"]),
                "approved": True,
                "applied": True,
                "approval_receipt_sha256": approval_receipt_sha256,
            }
            self.reconcile_reflection_governance({
                "schema_version": 1,
                "governance_request_id": str(row["governance_request_id"]),
                "document_sha256": str(row["document_sha256"]),
                "approval_receipt_sha256": approval_receipt_sha256,
                "application_receipt": application_receipt,
                "application_receipt_sha256": _sha256_json(application_receipt),
            })
            return

    def read_active_note_revisions(
        self, field_key: str, *, limit: int = 10
    ) -> tuple[dict[str, Any], ...]:
        key = _validated_active_note_key(field_key)
        limit = min(_positive_integer(limit, "limit"), 50)
        rows = self.database.read_all(
            """
            SELECT revision_id, field_key, revision, operation, content, reason,
                   expression_scope_json, modified_at, modified_by, content_sha256
            FROM active_note_field_revisions
            WHERE field_key = ? ORDER BY revision DESC LIMIT ?
            """,
            (key, limit),
        )
        return tuple(
            {
                "revision_id": str(row["revision_id"]),
                "field_key": str(row["field_key"]),
                "revision": int(row["revision"]),
                "operation": str(row["operation"]),
                "content": str(row["content"]),
                "reason": None if row["reason"] is None else str(row["reason"]),
                "expression_scope": (
                    []
                    if row["expression_scope_json"] is None
                    else list(_decode_text_list(row["expression_scope_json"]))
                ),
                "modified_at": str(row["modified_at"]),
                "modified_by": str(row["modified_by"]),
                "content_sha256": str(row["content_sha256"]),
            }
            for row in rows
        )

    def cleanup_active_note_revisions(
        self,
        *,
        now: datetime | None = None,
        retention_days: int = 7,
    ) -> dict[str, Any]:
        """Discard expired active-note display snapshots through the backup chain.

        ``active_note_fields`` remains the authoritative current value.  The
        revision rows are a short-lived inspection trail, so a real deletion is
        recorded as one deterministic cleanup event for offline restore.
        """
        retention = _positive_integer(retention_days, "retention_days")
        current = utc_now() if now is None else now
        if not isinstance(current, datetime):
            raise TypeError("now must be datetime")
        if current.tzinfo is None:
            current = current.replace(tzinfo=timezone.utc)
        cutoff = (current.astimezone(timezone.utc) - timedelta(days=retention)).isoformat()
        with self.database.transaction() as connection:
            deleted = connection.execute(
                """
                DELETE FROM active_note_field_revisions
                WHERE julianday(modified_at) < julianday(?)
                """,
                (cutoff,),
            ).rowcount
            if deleted:
                _append_change(
                    connection,
                    table_name="active_note_field_revisions",
                    record_key="retention",
                    operation="cleanup_before",
                    revision=1,
                    payload={"cutoff": cutoff},
                    occurred_at=current.astimezone(timezone.utc).isoformat(),
                )
                self._working_set_change_seq = None
        return {
            "status": "completed" if deleted else "noop",
            "deleted_count": int(deleted),
            "cutoff": cutoff,
            "retention_days": retention,
        }

    @_serialized_working_set
    def freeze_context(
        self,
        thread_ref: ThreadLedgerRef,
        *,
        active_status_provider: Callable[[], ActiveStatusSnapshot] | None = None,
    ) -> NotebookContextSnapshot:
        ref = _validated_thread_ref(thread_ref)
        status = (
            active_status_provider()
            if active_status_provider is not None
            else ActiveStatusSnapshot(revision="none")
        )
        if not isinstance(status, ActiveStatusSnapshot):
            raise TypeError("active status provider returned an invalid snapshot")
        working = self._thread_working_set(ref)
        if self._working_set_change_seq is None:
            row = self.database.read_one(
                "SELECT COALESCE(MAX(change_seq), 0) AS change_seq FROM notebook_backup_change_log"
            )
            self._working_set_change_seq = int(row["change_seq"]) if row is not None else 0
        return NotebookContextSnapshot(
            frozen_at=utc_now().isoformat(),
            thread_ref=ref,
            container_revision=working.container_revision,
            tasks=working.tasks,
            active_status=status,
            active_notes=self._active_notes_working_set,
            backup_change_seq=self._working_set_change_seq,
        )

    def read_backup_delta(
        self, *, after_change_seq: int, cutoff_change_seq: int, limit: int = 1_000
    ) -> tuple[dict[str, Any], ...]:
        after_change_seq = _nonnegative_integer(after_change_seq, "after_change_seq")
        cutoff_change_seq = _nonnegative_integer(cutoff_change_seq, "cutoff_change_seq")
        limit = _positive_integer(limit, "limit")
        if cutoff_change_seq < after_change_seq:
            raise ValueError("backup cutoff precedes cursor")
        rows = self.database.read_all(
            """
            SELECT * FROM notebook_backup_change_log
            WHERE change_seq > ? AND change_seq <= ?
            ORDER BY change_seq LIMIT ?
            """,
            (after_change_seq, cutoff_change_seq, min(limit, 10_000)),
        )
        return tuple({key: row[key] for key in row.keys()} for row in rows)

    def current_change_seq(self) -> int:
        row = self.database.read_one(
            "SELECT COALESCE(MAX(change_seq), 0) AS change_seq FROM notebook_backup_change_log"
        )
        return int(row["change_seq"]) if row is not None else 0

    def backup_cursor(self, target_id: str) -> tuple[int, int]:
        target = _bounded_text(target_id, "target_id", 160)
        row = self.database.read_one(
            """
            SELECT last_backed_up_change_seq, revision
            FROM notebook_backup_cursors WHERE target_id = ?
            """,
            (target,),
        )
        return (0, 0) if row is None else (int(row[0]), int(row[1]))

    def advance_backup_cursor(
        self,
        target_id: str,
        *,
        expected_change_seq: int,
        cutoff_change_seq: int,
        expected_revision: int,
    ) -> int:
        target = _bounded_text(target_id, "target_id", 160)
        expected_change_seq = _nonnegative_integer(
            expected_change_seq, "expected_change_seq"
        )
        cutoff_change_seq = _nonnegative_integer(cutoff_change_seq, "cutoff_change_seq")
        expected_revision = _nonnegative_integer(expected_revision, "expected_revision")
        if cutoff_change_seq < expected_change_seq:
            raise ValueError("backup cursor cannot move backwards")
        now = utc_now().isoformat()
        with self.database.transaction() as connection:
            row = connection.execute(
                "SELECT * FROM notebook_backup_cursors WHERE target_id = ?", (target,)
            ).fetchone()
            current_seq = 0 if row is None else int(row["last_backed_up_change_seq"])
            current_revision = 0 if row is None else int(row["revision"])
            if current_seq != expected_change_seq or current_revision != expected_revision:
                raise RuntimeError("notebook.backup_cursor_conflict")
            revision = current_revision + 1
            connection.execute(
                """
                INSERT INTO notebook_backup_cursors(
                    target_id, last_backed_up_change_seq, revision, updated_at
                ) VALUES(?, ?, ?, ?)
                ON CONFLICT(target_id) DO UPDATE SET
                    last_backed_up_change_seq = excluded.last_backed_up_change_seq,
                    revision = excluded.revision,
                    updated_at = excluded.updated_at
                """,
                (target, cutoff_change_seq, revision, now),
            )
        return revision

    def _ensure_active_note_fields(self) -> None:
        with self.database.transaction() as connection:
            rows = connection.execute("SELECT field_key FROM active_note_fields").fetchall()
            existing = {str(row["field_key"]) for row in rows}
            unsupported = existing - ACTIVE_NOTE_FIELD_KEYS
            if unsupported:
                raise RuntimeError("notebook.active_note_schema_has_legacy_fields")
            for key, display_name, guidance in ACTIVE_NOTE_FIELD_DEFINITIONS:
                connection.execute(
                    """
                    INSERT INTO active_note_fields(
                        field_key, display_name, guidance, content, reason,
                        expression_scope_json, revision, modified_at, modified_by
                    ) VALUES(?, ?, ?, '', NULL, NULL, 0, NULL, 'system')
                    ON CONFLICT(field_key) DO UPDATE SET
                        display_name = excluded.display_name,
                        guidance = excluded.guidance
                    """,
                    (key, display_name, guidance),
                )


class NotebookIncrementalBackupService:
    """Writes immutable Notebook delta segments and advances a separate cursor."""

    def __init__(
        self,
        repository: SQLiteNotebookV3Repository,
        backup_directory: str | Path,
        *,
        target_id: str = "notebook_monthly_primary",
    ) -> None:
        self._repository = repository
        self._backup_directory = Path(backup_directory).resolve()
        self._target_id = _bounded_text(target_id, "target_id", 160)

    def run(self, *, cutoff_change_seq: int | None = None) -> dict[str, Any]:
        last_seq, cursor_revision = self._repository.backup_cursor(self._target_id)
        cutoff = (
            self._repository.current_change_seq()
            if cutoff_change_seq is None
            else _nonnegative_integer(cutoff_change_seq, "cutoff_change_seq")
        )
        if cutoff < last_seq:
            raise RuntimeError("notebook.backup_cutoff_behind_cursor")
        if cutoff == last_seq:
            chain = NotebookIncrementalRestoreService(
                self._backup_directory
            ).inspect_chain(expected_target_id=self._target_id)
            return {
                "status": "noop",
                "target_id": self._target_id,
                "from_change_seq": last_seq,
                "to_change_seq": cutoff,
                "entry_count": 0,
                "chain_sha256": chain["chain_sha256"],
                "segment_count": chain["segment_count"],
            }
        pages: list[dict[str, Any]] = []
        page_cursor = last_seq
        while page_cursor < cutoff:
            page = self._repository.read_backup_delta(
                after_change_seq=page_cursor,
                cutoff_change_seq=cutoff,
                limit=10_000,
            )
            if not page:
                break
            pages.extend(page)
            next_cursor = int(page[-1]["change_seq"])
            if next_cursor <= page_cursor:
                raise RuntimeError("notebook.backup_delta_pagination_stalled")
            page_cursor = next_cursor
        changes = tuple(pages)
        if not changes or int(changes[-1]["change_seq"]) != cutoff:
            raise RuntimeError("notebook.backup_delta_not_contiguous")
        expected = last_seq + 1
        for change in changes:
            if int(change["change_seq"]) != expected:
                raise RuntimeError("notebook.backup_delta_not_contiguous")
            expected += 1
        self._backup_directory.mkdir(parents=True, exist_ok=True)
        segment_name = f"notebook_delta_{last_seq + 1:020d}_{cutoff:020d}.jsonl"
        segment_path = self._backup_directory / segment_name
        payload = "".join(
            _canonical_json({key: change[key] for key in sorted(change)}) + "\n"
            for change in changes
        ).encode("utf-8")
        payload_sha256 = hashlib.sha256(payload).hexdigest()
        manifest_path = segment_path.with_suffix(".manifest.json")
        manifest = {
            "schema_version": 1,
            "target_id": self._target_id,
            "from_change_seq": last_seq + 1,
            "to_change_seq": cutoff,
            "entry_count": len(changes),
            "segment_file": segment_name,
            "segment_sha256": payload_sha256,
            "created_at": utc_now().isoformat(),
        }
        if segment_path.exists() or manifest_path.exists():
            if (
                not segment_path.exists()
                or not manifest_path.exists()
                or hashlib.sha256(segment_path.read_bytes()).hexdigest() != payload_sha256
                or json.loads(manifest_path.read_text(encoding="utf-8"))[
                    "segment_sha256"
                ]
                != payload_sha256
            ):
                raise RuntimeError("notebook.backup_segment_conflict")
        else:
            _atomic_write(segment_path, payload)
            _atomic_write(
                manifest_path,
                (_canonical_json(manifest) + "\n").encode("utf-8"),
            )
        next_revision = self._repository.advance_backup_cursor(
            self._target_id,
            expected_change_seq=last_seq,
            cutoff_change_seq=cutoff,
            expected_revision=cursor_revision,
        )
        chain = NotebookIncrementalRestoreService(
            self._backup_directory
        ).inspect_chain(expected_target_id=self._target_id)
        if chain["to_change_seq"] != cutoff:
            raise RuntimeError("notebook.backup_chain_cutoff_mismatch")
        return {
            "status": "completed",
            **manifest,
            "segment_path": str(segment_path),
            "manifest_path": str(manifest_path),
            "cursor_revision": next_revision,
            "chain_sha256": chain["chain_sha256"],
            "segment_count": chain["segment_count"],
        }


class NotebookIncrementalRestoreService:
    """Offline, verified replay of a complete immutable Notebook delta chain."""

    def __init__(self, backup_directory: str | Path) -> None:
        self._backup_directory = Path(backup_directory).resolve()

    def restore(
        self,
        repository: SQLiteNotebookV3Repository,
        *,
        mode: Literal["empty", "replace"],
        expected_chain_sha256: str,
        expected_target_id: str | None = None,
    ) -> dict[str, Any]:
        if repository.database.started:
            raise RuntimeError("notebook.restore_requires_offline_repository")
        if mode not in {"empty", "replace"}:
            raise ValueError("notebook restore mode is invalid")
        if not _is_sha256(expected_chain_sha256):
            raise ValueError("notebook restore expected chain hash is invalid")
        changes, chain = self._verified_chain(expected_target_id=expected_target_id)
        if chain["chain_sha256"] != expected_chain_sha256:
            raise RuntimeError("notebook.restore_chain_hash_mismatch")
        target = repository.path
        target_binding = hashlib.sha256(str(target).encode("utf-8")).hexdigest()
        receipt_path = (
            self._backup_directory
            / "restore_receipts"
            / f"{chain['chain_sha256']}_{target_binding}.json"
        )
        if receipt_path.is_file():
            receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
            _validate_restore_receipt(receipt, chain, target_binding, mode)
            if not target.is_file() or _notebook_logical_sha256(target) != receipt[
                "logical_sha256"
            ]:
                raise RuntimeError("notebook.restore_receipt_target_mismatch")
            return receipt
        if mode == "empty" and target.exists() and not _notebook_database_is_empty(target):
            raise RuntimeError("notebook.restore_target_not_empty")

        target.parent.mkdir(parents=True, exist_ok=True)
        staging = target.with_name(f".{target.name}.restore-{uuid.uuid4().hex}.tmp")
        staged_repository = SQLiteNotebookV3Repository(staging)
        try:
            staged_repository.start()
            with staged_repository.database.transaction() as connection:
                for change in changes:
                    _restore_notebook_change(connection, change)
                    connection.execute(
                        """
                        INSERT INTO notebook_backup_change_log(
                            change_seq, table_name, record_key, operation, revision,
                            schema_version, payload_json, payload_sha256, occurred_at
                        ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?)
                        """,
                        tuple(
                            change[key]
                            for key in (
                                "change_seq",
                                "table_name",
                                "record_key",
                                "operation",
                                "revision",
                                "schema_version",
                                "payload_json",
                                "payload_sha256",
                                "occurred_at",
                            )
                        ),
                    )
                connection.execute(
                    """
                    INSERT INTO notebook_backup_cursors(
                        target_id, last_backed_up_change_seq, revision, updated_at
                    ) VALUES(?, ?, ?, ?)
                    """,
                    (
                        chain["target_id"],
                        chain["to_change_seq"],
                        chain["segment_count"],
                        utc_now().isoformat(),
                    ),
                )
            staged_repository.stop()
            logical_sha256 = _notebook_logical_sha256(staging)
            _replace_offline_database(staging, target)
        finally:
            with suppress(FileNotFoundError):
                staging.unlink()
            with suppress(FileNotFoundError):
                staging.with_name(staging.name + "-wal").unlink()
            with suppress(FileNotFoundError):
                staging.with_name(staging.name + "-shm").unlink()

        body = {
            "schema_version": 1,
            "mode": mode,
            "target_path_sha256": target_binding,
            "target_id": chain["target_id"],
            "from_change_seq": 1,
            "to_change_seq": chain["to_change_seq"],
            "entry_count": len(changes),
            "segment_count": chain["segment_count"],
            "chain_sha256": chain["chain_sha256"],
            "logical_sha256": logical_sha256,
            "restored_at": utc_now().isoformat(),
        }
        receipt = {**body, "receipt_sha256": _sha256_json(body)}
        receipt_path.parent.mkdir(parents=True, exist_ok=True)
        _atomic_write(
            receipt_path,
            (_canonical_json(receipt) + "\n").encode("utf-8"),
        )
        return receipt

    def inspect_chain(self, *, expected_target_id: str | None = None) -> dict[str, Any]:
        """Return the fully verified chain descriptor used as an external anchor."""

        _, chain = self._verified_chain(expected_target_id=expected_target_id)
        return dict(chain)

    def _verified_chain(
        self,
        *,
        expected_target_id: str | None = None,
    ) -> tuple[tuple[dict[str, Any], ...], dict[str, Any]]:
        if expected_target_id is not None:
            expected_target_id = _bounded_text(
                expected_target_id,
                "expected_target_id",
                160,
            )
        manifests = sorted(self._backup_directory.glob("notebook_delta_*.manifest.json"))
        if not manifests:
            if expected_target_id is None:
                raise RuntimeError("notebook.restore_backup_chain_missing")
            chain_body = {
                "target_id": expected_target_id,
                "to_change_seq": 0,
                "segment_count": 0,
                "manifest_sha256s": [],
            }
            return (), {
                **chain_body,
                "chain_sha256": _sha256_json(chain_body),
            }
        expected_seq = 1
        target_id: str | None = None
        changes: list[dict[str, Any]] = []
        manifest_hashes: list[str] = []
        for manifest_path in manifests:
            raw_manifest = manifest_path.read_bytes()
            manifest_hashes.append(hashlib.sha256(raw_manifest).hexdigest())
            try:
                manifest = json.loads(raw_manifest.decode("utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                raise RuntimeError("notebook.restore_manifest_invalid") from exc
            required = {
                "schema_version",
                "target_id",
                "from_change_seq",
                "to_change_seq",
                "entry_count",
                "segment_file",
                "segment_sha256",
                "created_at",
            }
            if not isinstance(manifest, dict) or set(manifest) != required:
                raise RuntimeError("notebook.restore_manifest_invalid")
            current_target = _bounded_text(manifest["target_id"], "target_id", 160)
            start = _positive_integer(manifest["from_change_seq"], "from_change_seq")
            end = _positive_integer(manifest["to_change_seq"], "to_change_seq")
            count = _positive_integer(manifest["entry_count"], "entry_count")
            segment_name = manifest["segment_file"]
            if (
                manifest["schema_version"] != 1
                or start != expected_seq
                or end < start
                or count != end - start + 1
                or target_id not in {None, current_target}
                or expected_target_id not in {None, current_target}
                or not isinstance(segment_name, str)
                or Path(segment_name).name != segment_name
                or not _is_sha256(manifest["segment_sha256"])
                or not isinstance(manifest["created_at"], str)
            ):
                raise RuntimeError("notebook.restore_manifest_invalid")
            target_id = current_target
            segment_path = self._backup_directory / segment_name
            payload = segment_path.read_bytes() if segment_path.is_file() else b""
            if hashlib.sha256(payload).hexdigest() != manifest["segment_sha256"]:
                raise RuntimeError("notebook.restore_segment_hash_mismatch")
            lines = payload.splitlines()
            if len(lines) != count:
                raise RuntimeError("notebook.restore_segment_count_mismatch")
            for line in lines:
                try:
                    change = json.loads(line.decode("utf-8"))
                except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                    raise RuntimeError("notebook.restore_change_invalid") from exc
                _validate_notebook_backup_change(change, expected_seq)
                changes.append(change)
                expected_seq += 1
        chain_body = {
            "target_id": target_id,
            "to_change_seq": expected_seq - 1,
            "segment_count": len(manifests),
            "manifest_sha256s": manifest_hashes,
        }
        return tuple(changes), {
            **chain_body,
            "chain_sha256": _sha256_json(chain_body),
        }


_BACKUP_CHANGE_KEYS = {
    "change_seq",
    "table_name",
    "record_key",
    "operation",
    "revision",
    "schema_version",
    "payload_json",
    "payload_sha256",
    "occurred_at",
}


def _is_sha256(value: Any) -> bool:
    return (
        isinstance(value, str)
        and len(value) == 64
        and all(character in "0123456789abcdef" for character in value)
    )


def _validate_notebook_backup_change(change: Any, expected_seq: int) -> None:
    if not isinstance(change, dict) or set(change) != _BACKUP_CHANGE_KEYS:
        raise RuntimeError("notebook.restore_change_invalid")
    integer_fields = ("change_seq", "revision", "schema_version")
    if any(
        not isinstance(change[field], int) or isinstance(change[field], bool)
        for field in integer_fields
    ) or (
        change["change_seq"] != expected_seq
        or change["revision"] < 1
        or change["schema_version"] not in {3, NOTEBOOK_V3_SCHEMA_VERSION}
    ):
        raise RuntimeError("notebook.restore_change_invalid")
    table = change["table_name"]
    operation = change["operation"]
    valid_operations = {
        "thread_ledger_containers": {"create", "closing", "destroy"},
        "thread_ledger_tasks": {"create", "update", "delete"},
        "active_note_fields": {"set", "clear"},
        "active_note_field_revisions": {"cleanup_before"},
        "active_note_reflection_executions": {"upsert"},
        "active_note_reflection_reviews": {"upsert"},
        "active_note_reflection_governance": {"upsert"},
    }
    if (
        table not in valid_operations
        or operation not in valid_operations[table]
        or not isinstance(change["record_key"], str)
        or not change["record_key"]
        or not isinstance(change["occurred_at"], str)
        or not change["occurred_at"]
        or not _is_sha256(change["payload_sha256"])
    ):
        raise RuntimeError("notebook.restore_change_invalid")
    payload_json = change["payload_json"]
    if not isinstance(payload_json, str):
        raise RuntimeError("notebook.restore_change_invalid")
    if hashlib.sha256(payload_json.encode("utf-8")).hexdigest() != change[
        "payload_sha256"
    ]:
        raise RuntimeError("notebook.restore_change_payload_hash_mismatch")
    try:
        payload = json.loads(payload_json)
    except json.JSONDecodeError as exc:
        raise RuntimeError("notebook.restore_change_invalid") from exc
    if not isinstance(payload, dict) or _canonical_json(payload) != payload_json:
        raise RuntimeError("notebook.restore_change_invalid")


def _restore_notebook_change(
    connection: sqlite3.Connection,
    change: dict[str, Any],
) -> None:
    payload = json.loads(change["payload_json"])
    table = str(change["table_name"])
    operation = str(change["operation"])
    revision = int(change["revision"])
    occurred_at = str(change["occurred_at"])
    reflection_tables = {
        "active_note_reflection_executions": (
            _REFLECTION_EXECUTION_COLUMNS,
            "execution_id",
        ),
        "active_note_reflection_reviews": (_REFLECTION_REVIEW_COLUMNS, "review_id"),
        "active_note_reflection_governance": (
            _REFLECTION_GOVERNANCE_COLUMNS,
            "review_id",
        ),
    }
    if table in reflection_tables:
        if table == "active_note_reflection_governance" and change["schema_version"] == 3:
            payload.setdefault("submission_receipt_json", None)
        columns, primary_key = reflection_tables[table]
        if operation != "upsert" or set(payload) != set(columns):
            raise RuntimeError("notebook.restore_change_transition_invalid")
        current = connection.execute(
            f"SELECT revision FROM {table} WHERE {primary_key} = ?",
            (payload[primary_key],),
        ).fetchone()
        if current is None:
            if revision != 1:
                raise RuntimeError("notebook.restore_change_transition_invalid")
            _insert_row(connection, table, columns, payload)
        else:
            if int(current["revision"]) + 1 != revision:
                raise RuntimeError("notebook.restore_change_transition_invalid")
            _update_row(connection, table, columns, payload, primary_key)
        return
    if table == "active_note_field_revisions":
        cutoff = _validated_active_note_revision_cleanup_change(
            payload,
            operation=operation,
            record_key=str(change["record_key"]),
            revision=revision,
        )
        connection.execute(
            """
            DELETE FROM active_note_field_revisions
            WHERE julianday(modified_at) < julianday(?)
            """,
            (cutoff,),
        )
        return
    if table == "thread_ledger_containers":
        thread_id = _bounded_text(
            payload["logical_work_thread_id"], "logical_work_thread_id", 160
        )
        generation = _positive_integer(
            payload["thread_work_generation"], "thread_work_generation"
        )
        if operation == "create":
            if revision != 1 or payload.get("revision") != 1:
                raise RuntimeError("notebook.restore_change_transition_invalid")
            connection.execute(
                """
                INSERT INTO thread_ledger_containers(
                    logical_work_thread_id, thread_work_generation,
                    create_outbox_id, create_idempotency_key, source_run_id,
                    lifecycle_state, revision, created_at, updated_at
                ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    thread_id,
                    generation,
                    payload["create_outbox_id"],
                    payload["create_idempotency_key"],
                    payload["source_run_id"],
                    payload["lifecycle_state"],
                    revision,
                    payload["created_at"],
                    payload["updated_at"],
                ),
            )
        elif operation == "closing":
            updated = connection.execute(
                """
                UPDATE thread_ledger_containers
                SET lifecycle_state = 'closing', revision = ?, updated_at = ?
                WHERE logical_work_thread_id = ? AND thread_work_generation = ?
                  AND revision = ?
                """,
                (revision, payload["updated_at"], thread_id, generation, revision - 1),
            ).rowcount
            if updated != 1:
                raise RuntimeError("notebook.restore_change_transition_invalid")
        else:
            required = {
                "destroy_outbox_id",
                "destroy_idempotency_key",
                "fencing_token",
                "terminal_kind",
                "container_revision",
                "destroyed_at",
                "receipt_sha256",
            }
            if not required <= payload.keys() or revision != payload["container_revision"] + 1:
                raise RuntimeError("notebook.restore_destroy_provenance_missing")
            # A validated historical destroy payload may lack host-proof
            # provenance. Preserve that absence instead of silently
            # fabricating current-proof evidence; a later replay with a real
            # proof will conflict and remain fail-closed.
            terminal_proof_id = payload.get("terminal_proof_id", "legacy-unverified")
            terminal_proof_receipt_id = payload.get(
                "terminal_proof_receipt_id",
                "legacy-unverified",
            )
            connection.execute(
                """
                INSERT INTO thread_ledger_tombstones(
                    logical_work_thread_id, thread_work_generation,
                    destroy_outbox_id, destroy_idempotency_key, fencing_token,
                    terminal_kind, terminal_proof_id, terminal_proof_receipt_id,
                    container_revision, destroyed_at, receipt_sha256
                ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                """,
                (
                    thread_id,
                    generation,
                    payload["destroy_outbox_id"],
                    payload["destroy_idempotency_key"],
                    payload["fencing_token"],
                    payload["terminal_kind"],
                    terminal_proof_id,
                    terminal_proof_receipt_id,
                    payload["container_revision"],
                    payload["destroyed_at"],
                    payload["receipt_sha256"],
                ),
            )
            deleted = connection.execute(
                """
                DELETE FROM thread_ledger_containers
                WHERE logical_work_thread_id = ? AND thread_work_generation = ?
                  AND revision = ?
                """,
                (thread_id, generation, payload["container_revision"]),
            ).rowcount
            if deleted != 1:
                raise RuntimeError("notebook.restore_change_transition_invalid")
        return
    if table == "thread_ledger_tasks":
        task_id = _bounded_text(payload["ledger_task_id"], "ledger_task_id", 160)
        thread_id = _bounded_text(
            payload["logical_work_thread_id"], "logical_work_thread_id", 160
        )
        generation = _positive_integer(
            payload["thread_work_generation"], "thread_work_generation"
        )
        if operation == "delete":
            deleted = connection.execute(
                "DELETE FROM thread_ledger_tasks WHERE ledger_task_id = ? AND revision = ?",
                (task_id, revision - 1),
            ).rowcount
            if deleted != 1:
                raise RuntimeError("notebook.restore_change_transition_invalid")
        else:
            values = (
                thread_id,
                generation,
                payload["ordinal"],
                payload["goal"],
                payload["current_activity_and_progress"],
                _canonical_json(payload["confirmed_evidence"]),
                _canonical_json(payload["operations_and_results"]),
                payload["next_step"],
                _canonical_json(payload["waiting_or_blockers"]),
                payload["source_path_ref"],
                payload["visibility"],
                revision,
                payload["created_at"],
                payload["updated_at"],
            )
            if operation == "create":
                if revision != 1:
                    raise RuntimeError("notebook.restore_change_transition_invalid")
                connection.execute(
                    """
                    INSERT INTO thread_ledger_tasks(
                        ledger_task_id, logical_work_thread_id, thread_work_generation,
                        ordinal, goal, current_activity_and_progress,
                        confirmed_evidence_json, operations_and_results_json,
                        next_step, waiting_or_blockers_json, source_path_ref,
                        visibility, revision, created_at, updated_at
                    ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    """,
                    (task_id, *values),
                )
            else:
                updated = connection.execute(
                    """
                    UPDATE thread_ledger_tasks SET
                        logical_work_thread_id = ?, thread_work_generation = ?,
                        ordinal = ?, goal = ?, current_activity_and_progress = ?,
                        confirmed_evidence_json = ?, operations_and_results_json = ?,
                        next_step = ?, waiting_or_blockers_json = ?, source_path_ref = ?,
                        visibility = ?, revision = ?, created_at = ?, updated_at = ?
                    WHERE ledger_task_id = ? AND revision = ?
                    """,
                    (*values, task_id, revision - 1),
                ).rowcount
                if updated != 1:
                    raise RuntimeError("notebook.restore_change_transition_invalid")
        touched = connection.execute(
            """
            UPDATE thread_ledger_containers
            SET revision = revision + 1, updated_at = ?
            WHERE logical_work_thread_id = ? AND thread_work_generation = ?
            """,
            (occurred_at, thread_id, generation),
        ).rowcount
        if touched != 1:
            raise RuntimeError("notebook.restore_change_transition_invalid")
        return

    key = _validated_active_note_key(payload["field_key"])
    if revision != payload["revision"] or operation not in {"set", "clear"}:
        raise RuntimeError("notebook.restore_change_transition_invalid")
    current = connection.execute(
        "SELECT revision FROM active_note_fields WHERE field_key = ?", (key,)
    ).fetchone()
    if current is None or int(current["revision"]) != revision - 1:
        raise RuntimeError("notebook.restore_change_transition_invalid")
    scope = payload["expression_scope"]
    scope_json = _canonical_json(scope) if scope else None
    connection.execute(
        """
        UPDATE active_note_fields SET content = ?, reason = ?, expression_scope_json = ?,
            revision = ?, modified_at = ?, modified_by = ? WHERE field_key = ?
        """,
        (
            payload["content"],
            payload["reason"],
            scope_json,
            revision,
            payload["modified_at"],
            payload["modified_by"],
            key,
        ),
    )
    connection.execute(
        """
        INSERT INTO active_note_field_revisions(
            revision_id, field_key, revision, operation, content, reason,
            expression_scope_json, modified_at, modified_by, content_sha256
        ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        """,
        (
            f"RESTORE_ANR_{int(change['change_seq']):020d}",
            key,
            revision,
            operation,
            payload["content"],
            payload["reason"],
            scope_json,
            payload["modified_at"],
            payload["modified_by"],
            _sha256_json(payload),
        ),
    )


def _notebook_database_is_empty(path: Path) -> bool:
    if not path.is_file() or path.stat().st_size == 0:
        return True
    connection = sqlite3.connect(path)
    try:
        tables = {
            str(row[0])
            for row in connection.execute(
                "SELECT name FROM sqlite_master WHERE type = 'table'"
            )
        }
        if "notebook_backup_change_log" not in tables:
            return False
        counts = [
            int(connection.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0])
            for table in (
                "thread_ledger_containers",
                "thread_ledger_tasks",
                "thread_ledger_tombstones",
                "active_note_field_revisions",
                "active_note_reflection_executions",
                "active_note_reflection_reviews",
                "active_note_reflection_governance",
                "notebook_backup_change_log",
            )
        ]
        active_content = int(
            connection.execute(
                "SELECT COUNT(*) FROM active_note_fields WHERE revision != 0 OR content != ''"
            ).fetchone()[0]
        )
        return not any(counts) and active_content == 0
    finally:
        connection.close()


def _notebook_logical_sha256(path: Path) -> str:
    connection = sqlite3.connect(path)
    connection.row_factory = sqlite3.Row
    try:
        value: dict[str, Any] = {}
        for table, order in (
            ("thread_ledger_containers", "logical_work_thread_id, thread_work_generation"),
            ("thread_ledger_tasks", "ledger_task_id"),
            ("thread_ledger_tombstones", "logical_work_thread_id, thread_work_generation"),
            ("active_note_fields", "field_key"),
            ("active_note_field_revisions", "field_key, revision"),
            ("active_note_reflection_executions", "execution_id"),
            ("active_note_reflection_reviews", "review_id"),
            ("active_note_reflection_governance", "review_id"),
            ("notebook_backup_change_log", "change_seq"),
            ("notebook_backup_cursors", "target_id"),
        ):
            value[table] = [
                {key: row[key] for key in row.keys()}
                for row in connection.execute(f"SELECT * FROM {table} ORDER BY {order}")
            ]
        return _sha256_json(value)
    finally:
        connection.close()


def _replace_offline_database(staging: Path, target: Path) -> None:
    old = target.with_name(f".{target.name}.pre-restore-{uuid.uuid4().hex}.tmp")
    moved_old = False
    try:
        if target.exists():
            os.replace(target, old)
            moved_old = True
        os.replace(staging, target)
    except Exception:
        if moved_old and not target.exists() and old.exists():
            os.replace(old, target)
        raise
    finally:
        with suppress(FileNotFoundError):
            old.unlink()


def _validate_restore_receipt(
    receipt: Any,
    chain: dict[str, Any],
    target_binding: str,
    mode: str,
) -> None:
    if not isinstance(receipt, dict):
        raise RuntimeError("notebook.restore_receipt_invalid")
    body = {key: value for key, value in receipt.items() if key != "receipt_sha256"}
    if (
        set(receipt) != {
            "schema_version",
            "mode",
            "target_path_sha256",
            "target_id",
            "from_change_seq",
            "to_change_seq",
            "entry_count",
            "segment_count",
            "chain_sha256",
            "logical_sha256",
            "restored_at",
            "receipt_sha256",
        }
        or receipt["schema_version"] != 1
        or receipt["mode"] != mode
        or receipt["target_path_sha256"] != target_binding
        or receipt["target_id"] != chain["target_id"]
        or receipt["to_change_seq"] != chain["to_change_seq"]
        or receipt["segment_count"] != chain["segment_count"]
        or receipt["chain_sha256"] != chain["chain_sha256"]
        or not _is_sha256(receipt["logical_sha256"])
        or receipt["receipt_sha256"] != _sha256_json(body)
    ):
        raise RuntimeError("notebook.restore_receipt_invalid")


_REFLECTION_EXECUTION_COLUMNS = (
    "execution_id", "formal_run_id", "formal_step_id", "field_key",
    "target_revision", "target_content", "target_modified_at",
    "target_content_sha256", "daily_commit_receipt_sha256",
    "daily_source_manifest_sha256", "checked_at", "daily_cutoff",
    "eligibility", "score_allowed", "evidence_bundle_json",
    "evidence_bundle_sha256", "review_id", "input_sha256",
    "prepare_receipt_json", "prepare_receipt_sha256", "state",
    "result_artifact_ref", "result_artifact_sha256", "result_receipt_json",
    "result_receipt_sha256", "revision", "created_at", "updated_at",
)
_REFLECTION_REVIEW_COLUMNS = (
    "review_id", "execution_id", "field_key", "target_revision", "score",
    "decision", "rationale", "thought", "active_note_update_json",
    "result_sha256", "state", "revision", "created_at", "updated_at",
)
_REFLECTION_GOVERNANCE_COLUMNS = (
    "review_id", "governance_request_id", "canonical_document_json",
    "document_sha256", "submission_receipt_sha256", "submission_receipt_json", "approval_receipt_sha256",
    "application_receipt_json", "application_receipt_sha256",
    "applied_receipt_sha256", "state", "revision", "created_at", "updated_at",
)


def _insert_row(
    connection: sqlite3.Connection,
    table: str,
    columns: tuple[str, ...],
    value: Mapping[str, Any],
) -> None:
    connection.execute(
        f"INSERT INTO {table}({', '.join(columns)}) VALUES({', '.join('?' for _ in columns)})",
        tuple(value[column] for column in columns),
    )


def _update_row(
    connection: sqlite3.Connection,
    table: str,
    columns: tuple[str, ...],
    value: Mapping[str, Any],
    primary_key: str,
) -> None:
    mutable = tuple(column for column in columns if column != primary_key)
    connection.execute(
        f"UPDATE {table} SET {', '.join(column + ' = ?' for column in mutable)} "
        f"WHERE {primary_key} = ?",
        tuple(value[column] for column in mutable) + (value[primary_key],),
    )


def _insert_reflection_execution(connection: sqlite3.Connection, value: Mapping[str, Any]) -> None:
    _insert_row(connection, "active_note_reflection_executions", _REFLECTION_EXECUTION_COLUMNS, value)


def _replace_reflection_execution(connection: sqlite3.Connection, value: Mapping[str, Any]) -> None:
    _update_row(connection, "active_note_reflection_executions", _REFLECTION_EXECUTION_COLUMNS, value, "execution_id")


def _insert_reflection_review(connection: sqlite3.Connection, value: Mapping[str, Any]) -> None:
    _insert_row(connection, "active_note_reflection_reviews", _REFLECTION_REVIEW_COLUMNS, value)


def _replace_reflection_review(connection: sqlite3.Connection, value: Mapping[str, Any]) -> None:
    _update_row(connection, "active_note_reflection_reviews", _REFLECTION_REVIEW_COLUMNS, value, "review_id")


def _insert_reflection_governance(connection: sqlite3.Connection, value: Mapping[str, Any]) -> None:
    _insert_row(connection, "active_note_reflection_governance", _REFLECTION_GOVERNANCE_COLUMNS, value)


def _replace_reflection_governance(connection: sqlite3.Connection, value: Mapping[str, Any]) -> None:
    _update_row(connection, "active_note_reflection_governance", _REFLECTION_GOVERNANCE_COLUMNS, value, "review_id")


def _validated_active_note_revision_cleanup_change(
    payload: Mapping[str, Any],
    *,
    operation: str,
    record_key: str,
    revision: int,
) -> str:
    if (
        operation != "cleanup_before"
        or record_key != "retention"
        or revision != 1
        or set(payload) != {"cutoff"}
    ):
        raise RuntimeError("notebook.restore_change_transition_invalid")
    cutoff = payload["cutoff"]
    if not isinstance(cutoff, str) or not cutoff:
        raise RuntimeError("notebook.restore_change_transition_invalid")
    try:
        parsed = datetime.fromisoformat(cutoff)
    except ValueError as exc:
        raise RuntimeError("notebook.restore_change_transition_invalid") from exc
    if parsed.tzinfo is None or parsed.astimezone(timezone.utc).isoformat() != cutoff:
        raise RuntimeError("notebook.restore_change_transition_invalid")
    return cutoff


def _parse_utc_timestamp(value: Any, name: str) -> datetime:
    if not isinstance(value, str) or not value:
        raise ValueError(f"reflection {name} is invalid")
    try:
        parsed = datetime.fromisoformat(value)
    except ValueError as exc:
        raise ValueError(f"reflection {name} is invalid") from exc
    if parsed.tzinfo is None:
        raise ValueError(f"reflection {name} is invalid")
    return parsed.astimezone(timezone.utc)


def _required_sha256(value: Any, name: str) -> str:
    if not _is_sha256(value):
        raise ValueError(f"reflection {name} is invalid")
    return str(value)


def _validated_reflection_task_preview_request(
    request: Mapping[str, Any],
) -> dict[str, Any]:
    required = {
        "schema_version",
        "formal_run_id",
        "formal_step_id",
        "daily_source_manifest_sha256",
        "checked_at",
        "daily_cutoff",
    }
    value = dict(request)
    if set(value) != required or value.get("schema_version") != 1:
        raise ValueError("notebook reflection task preview request is invalid")
    value["formal_run_id"] = _bounded_text(
        value["formal_run_id"], "formal_run_id", 160
    )
    value["formal_step_id"] = _bounded_text(
        value["formal_step_id"], "formal_step_id", 160
    )
    value["daily_source_manifest_sha256"] = _required_sha256(
        value["daily_source_manifest_sha256"], "daily_source_manifest_sha256"
    )
    _parse_utc_timestamp(value["checked_at"], "checked_at")
    _parse_utc_timestamp(value["daily_cutoff"], "daily_cutoff")
    return value


def _validated_reflection_target_request(request: Mapping[str, Any]) -> dict[str, Any]:
    required = {
        "schema_version", "formal_run_id", "formal_step_id",
        "daily_commit_receipt_sha256", "daily_source_manifest_sha256",
        "checked_at", "daily_cutoff",
    }
    value = dict(request)
    if set(value) != required or value.get("schema_version") != 1:
        raise ValueError("notebook reflection target request is invalid")
    value["formal_run_id"] = _bounded_text(value["formal_run_id"], "formal_run_id", 160)
    value["formal_step_id"] = _bounded_text(value["formal_step_id"], "formal_step_id", 160)
    value["daily_commit_receipt_sha256"] = _required_sha256(
        value["daily_commit_receipt_sha256"], "daily_commit_receipt_sha256"
    )
    value["daily_source_manifest_sha256"] = _required_sha256(
        value["daily_source_manifest_sha256"], "daily_source_manifest_sha256"
    )
    _parse_utc_timestamp(value["checked_at"], "checked_at")
    _parse_utc_timestamp(value["daily_cutoff"], "daily_cutoff")
    return value


def _validated_reflection_prepare_request(request: Mapping[str, Any]) -> dict[str, Any]:
    value = dict(request)
    target_receipt_value = value.pop("target_receipt", None)
    base = _validated_reflection_target_request(value)
    if not isinstance(target_receipt_value, Mapping):
        raise ValueError("notebook reflection prepare request is invalid")
    target_receipt = dict(target_receipt_value)
    required_receipt = {
        *base,
        "target", "blank", "mature_strictly_over_7d", "input_sha256",
        "target_receipt_sha256",
    }
    if set(target_receipt) != required_receipt:
        raise ValueError("notebook reflection target receipt is invalid")
    for key, expected in base.items():
        if target_receipt.get(key) != expected:
            raise ValueError("notebook reflection target receipt binding is invalid")
    target = target_receipt.get("target")
    if not isinstance(target, Mapping):
        raise ValueError("notebook reflection target receipt is invalid")
    target = dict(target)
    if set(target) != {
        "field_key", "revision", "content", "modified_at", "content_sha256"
    }:
        raise ValueError("notebook reflection target receipt is invalid")
    revision = target.get("revision")
    content = target.get("content")
    modified_at = target.get("modified_at")
    if (
        target.get("field_key") != REFLECTION_FIELD_KEY
        or not isinstance(revision, int)
        or isinstance(revision, bool)
        or revision < 0
        or not isinstance(content, str)
        or len(content) > 16_384
        or (modified_at is not None and not isinstance(modified_at, str))
        or target.get("content_sha256")
        != hashlib.sha256(content.encode("utf-8")).hexdigest()
        or not isinstance(target_receipt.get("blank"), bool)
        or not isinstance(target_receipt.get("mature_strictly_over_7d"), bool)
        or bool(target_receipt["blank"]) != (not content.strip())
        or (target_receipt["blank"] and target_receipt["mature_strictly_over_7d"])
    ):
        raise ValueError("notebook reflection target receipt is invalid")
    if modified_at is not None:
        _parse_utc_timestamp(modified_at, "target_modified_at")
    input_sha256 = _required_sha256(
        target_receipt.get("input_sha256"), "target_input_sha256"
    )
    receipt_sha256 = _required_sha256(
        target_receipt.get("target_receipt_sha256"), "target_receipt_sha256"
    )
    if input_sha256 != _sha256_json(base):
        raise ValueError("notebook reflection target receipt is invalid")
    receipt_body = {
        key: item
        for key, item in target_receipt.items()
        if key != "target_receipt_sha256"
    }
    if receipt_sha256 != _sha256_json(receipt_body):
        raise ValueError("notebook reflection target receipt is invalid")
    return {**base, "target_receipt": target_receipt}


def _valid_reflection_evidence(
    evidence: Mapping[str, Any],
    *,
    field_key: str,
    target_revision: int,
    window_start: str,
    window_end: str,
) -> bool:
    required = {
        "schema_version", "field_key", "target_revision", "window_start",
        "window_end_exclusive", "record_count", "source_fingerprint_sha256",
        "p0_batch_refs", "p0_batches", "coverage_complete", "coverage_sha256",
    }
    if set(evidence) != required or evidence.get("schema_version") != 1:
        return False
    body = {key: evidence[key] for key in evidence if key != "coverage_sha256"}
    refs = evidence.get("p0_batch_refs")
    batches = evidence.get("p0_batches")
    record_refs = (
        [
            record_ref
            for batch in batches
            if isinstance(batch, dict) and isinstance(batch.get("record_refs"), list)
            for record_ref in batch["record_refs"]
        ]
        if isinstance(batches, list)
        else []
    )
    return bool(
        evidence.get("field_key") == field_key
        and evidence.get("target_revision") == target_revision
        and evidence.get("window_start") == window_start
        and evidence.get("window_end_exclusive") == window_end
        and evidence.get("coverage_complete") is True
        and isinstance(evidence.get("record_count"), int)
        and not isinstance(evidence.get("record_count"), bool)
        and int(evidence["record_count"]) >= 0
        and _is_sha256(evidence.get("source_fingerprint_sha256"))
        and isinstance(refs, list)
        and len(refs) == len(set(refs))
        and all(isinstance(ref, str) and ref for ref in refs)
        and isinstance(batches, list)
        and refs == [batch.get("batch_ref") for batch in batches if isinstance(batch, dict)]
        and len(record_refs) == len(set(record_refs))
        and evidence.get("record_count") == len(record_refs)
        and all(
            isinstance(batch, dict)
            and set(batch) == {"batch_ref", "record_refs", "content", "batch_sha256"}
            and isinstance(batch["record_refs"], list)
            and len(batch["record_refs"]) == len(set(batch["record_refs"]))
            and isinstance(batch["content"], str)
            and _is_sha256(batch["batch_sha256"])
            and hashlib.sha256(batch["content"].encode("utf-8")).hexdigest()
            == batch["batch_sha256"]
            for batch in batches
        )
        and evidence.get("coverage_sha256") == _sha256_json(body)
    )


def _validated_reflection_result(request: Mapping[str, Any]) -> dict[str, Any]:
    allowed = {
        "schema_version", "execution_id", "prepare_receipt_sha256", "score",
        "rationale", "thought", "active_note_update", "prompt_change_document",
    }
    value = dict(request)
    if set(value) - allowed or value.get("schema_version") != 1:
        raise ValueError("notebook reflection result is invalid")
    for required in ("execution_id", "prepare_receipt_sha256", "score", "rationale"):
        if required not in value:
            raise ValueError("notebook reflection result is invalid")
    value["execution_id"] = _bounded_text(value["execution_id"], "execution_id", 160)
    value["prepare_receipt_sha256"] = _required_sha256(
        value["prepare_receipt_sha256"], "prepare_receipt_sha256"
    )
    score = value["score"]
    if score is not None and (
        not isinstance(score, int) or isinstance(score, bool) or not 1 <= score <= 10
    ):
        raise ValueError("notebook reflection score is invalid")
    value["rationale"] = _bounded_text(value["rationale"], "rationale", 16_384)
    thought = value.get("thought")
    if thought is not None:
        thought = _bounded_text(thought, "thought", 16_384)
        if not thought.strip():
            raise ValueError("notebook reflection empty thought is forbidden")
        value["thought"] = thought
    update = value.get("active_note_update")
    if update is not None:
        if not isinstance(update, Mapping) or set(update) != {
            "expected_revision", "content", "reason"
        }:
            raise ValueError("notebook reflection active note update is invalid")
        expected = update["expected_revision"]
        if not isinstance(expected, int) or isinstance(expected, bool) or expected < 0:
            raise ValueError("notebook reflection active note update is invalid")
        value["active_note_update"] = {
            "expected_revision": expected,
            "content": _bounded_text(
                update["content"], "content", NOTEBOOK_V3_MAX_FIELD_CHARACTERS
            ),
            "reason": (
                None
                if update["reason"] is None
                else _bounded_text(update["reason"], "reason", 4_096)
            ),
        }
    document = value.get("prompt_change_document")
    if document is not None:
        value["prompt_change_document"] = _validated_prompt_change_document(document)
    return value


def _validated_prompt_change_document(document: Any) -> dict[str, Any]:
    if not isinstance(document, Mapping):
        raise ValueError("notebook reflection prompt document is invalid")
    value = dict(document)
    required = {
        "schema_version", "document_kind", "operation", "target_kind",
        "target_id", "expected_prompt_sha256", "replacement_utf8",
        "document_sha256",
    }
    body = {key: value[key] for key in value if key != "document_sha256"}
    if (
        set(value) != required
        or value.get("schema_version") != 1
        or value.get("document_kind") != "immutable_prompt_change"
        or value.get("operation") != "replace"
        or value.get("target_kind") not in {"persona_prompt", "work_mode_prompt"}
        or not _is_sha256(value.get("expected_prompt_sha256"))
        or value.get("document_sha256") != _sha256_json(body)
    ):
        raise ValueError("notebook reflection prompt document is invalid")
    value["target_id"] = _bounded_text(value["target_id"], "target_id", 160)
    value["replacement_utf8"] = _bounded_text(
        value["replacement_utf8"], "replacement_utf8", 262_144
    )
    return value


def _validated_reflection_reconcile_request(request: Mapping[str, Any]) -> dict[str, Any]:
    required = {
        "schema_version", "governance_request_id", "document_sha256",
        "approval_receipt_sha256", "application_receipt",
        "application_receipt_sha256",
    }
    value = dict(request)
    if set(value) != required or value.get("schema_version") != 1:
        raise ValueError("notebook reflection reconcile request is invalid")
    value["governance_request_id"] = _bounded_text(
        value["governance_request_id"], "governance_request_id", 160
    )
    for key in (
        "document_sha256", "approval_receipt_sha256", "application_receipt_sha256"
    ):
        value[key] = _required_sha256(value[key], key)
    receipt = value["application_receipt"]
    if not isinstance(receipt, Mapping):
        raise ValueError("notebook reflection application receipt is invalid")
    receipt_value = dict(receipt)
    receipt_required = {
        "schema_version", "governance_request_id", "document_sha256",
        "approved", "applied", "approval_receipt_sha256",
    }
    if (
        set(receipt_value) != receipt_required
        or receipt_value.get("schema_version") != 1
        or receipt_value.get("governance_request_id")
        != value["governance_request_id"]
        or receipt_value.get("document_sha256") != value["document_sha256"]
        or receipt_value.get("approval_receipt_sha256")
        != value["approval_receipt_sha256"]
        or receipt_value.get("approved") is not True
        or receipt_value.get("applied") is not True
        or value["application_receipt_sha256"] != _sha256_json(receipt_value)
    ):
        raise ValueError("notebook reflection application receipt is invalid")
    value["application_receipt"] = receipt_value
    return value


def reflection_proposal_id(governance_request_id: str, document_sha256: str) -> str:
    return "GVP_" + hashlib.sha256(
        f"reflection:{governance_request_id}:{document_sha256}".encode("utf-8")
    ).hexdigest()


def _reflection_decision(score: int) -> str:
    if score <= 3:
        return "rethink"
    if score <= 5:
        return "optimize"
    if score <= 8:
        return "refine_and_test"
    return "governance_replacement"


def _reflection_active_note_cas_update(
    connection: sqlite3.Connection,
    update: Mapping[str, Any],
    *,
    modified_by: str,
    occurred_at: str,
) -> bool:
    expected = int(update["expected_revision"])
    content = str(update["content"])
    reason = None if update.get("reason") is None else str(update["reason"])
    revision = expected + 1
    changed = connection.execute(
        """
        UPDATE active_note_fields SET content = ?, reason = ?, expression_scope_json = NULL,
            revision = ?, modified_at = ?, modified_by = ?
        WHERE field_key = ? AND revision = ?
        """,
        (content, reason, revision, occurred_at, modified_by, REFLECTION_FIELD_KEY, expected),
    ).rowcount
    if changed != 1:
        return False
    operation = "clear" if not content else "set"
    payload = {
        "field_key": REFLECTION_FIELD_KEY,
        "revision": revision,
        "content": content,
        "reason": reason,
        "expression_scope": [],
        "modified_at": occurred_at,
        "modified_by": modified_by,
    }
    connection.execute(
        """
        INSERT INTO active_note_field_revisions(
            revision_id, field_key, revision, operation, content, reason,
            expression_scope_json, modified_at, modified_by, content_sha256
        ) VALUES(?, ?, ?, ?, ?, ?, NULL, ?, ?, ?)
        """,
        (
            "ANR_" + uuid.uuid4().hex, REFLECTION_FIELD_KEY, revision, operation,
            content, reason, occurred_at, modified_by, _sha256_json(payload),
        ),
    )
    _append_change(
        connection,
        table_name="active_note_fields",
        record_key=REFLECTION_FIELD_KEY,
        operation=operation,
        revision=revision,
        payload=payload,
        occurred_at=occurred_at,
    )
    return True


def _validated_task_values(
    *,
    goal: str,
    current_activity_and_progress: str,
    confirmed_evidence: Sequence[str],
    operations_and_results: Sequence[str],
    next_step: str,
    waiting_or_blockers: Sequence[str],
    source_path_ref: str | None,
    visibility: str,
) -> dict[str, Any]:
    if visibility not in {"thread", "private"}:
        raise ValueError("unsupported task visibility")
    return {
        "goal": _bounded_text(goal, "goal", NOTEBOOK_V3_MAX_FIELD_CHARACTERS),
        "current_activity_and_progress": _bounded_text(
            current_activity_and_progress,
            "current_activity_and_progress",
            NOTEBOOK_V3_MAX_FIELD_CHARACTERS,
            allow_empty=True,
        ),
        "confirmed_evidence": _bounded_text_list(confirmed_evidence, "confirmed_evidence"),
        "operations_and_results": _bounded_text_list(
            operations_and_results, "operations_and_results"
        ),
        "next_step": _bounded_text(
            next_step, "next_step", NOTEBOOK_V3_MAX_FIELD_CHARACTERS, allow_empty=True
        ),
        "waiting_or_blockers": _bounded_text_list(
            waiting_or_blockers, "waiting_or_blockers"
        ),
        "source_path_ref": (
            None
            if source_path_ref is None
            else _bounded_text(source_path_ref, "source_path_ref", 1_024)
        ),
        "visibility": visibility,
    }


def _ledger_task_matches_values(
    task: ThreadLedgerTask, values: Mapping[str, Any]
) -> bool:
    return (
        task.goal == values["goal"]
        and task.current_activity_and_progress
        == values["current_activity_and_progress"]
        and task.confirmed_evidence == tuple(values["confirmed_evidence"])
        and task.operations_and_results
        == tuple(values["operations_and_results"])
        and task.next_step == values["next_step"]
        and task.waiting_or_blockers == tuple(values["waiting_or_blockers"])
        and task.source_path_ref == values["source_path_ref"]
        and task.visibility == values["visibility"]
    )


def _insert_ledger_task(
    connection: sqlite3.Connection,
    *,
    ref: ThreadLedgerRef,
    container_revision: int,
    task_id: str,
    ordinal: int,
    values: Mapping[str, Any],
    occurred_at: str,
) -> ThreadLedgerTask:
    connection.execute(
        """
        INSERT INTO thread_ledger_tasks(
            ledger_task_id, logical_work_thread_id, thread_work_generation,
            ordinal, goal, current_activity_and_progress,
            confirmed_evidence_json, operations_and_results_json,
            next_step, waiting_or_blockers_json, source_path_ref,
            visibility, revision, created_at, updated_at
        ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)
        """,
        (
            task_id,
            ref.logical_work_thread_id,
            ref.thread_work_generation,
            ordinal,
            values["goal"],
            values["current_activity_and_progress"],
            _canonical_json(values["confirmed_evidence"]),
            _canonical_json(values["operations_and_results"]),
            values["next_step"],
            _canonical_json(values["waiting_or_blockers"]),
            values["source_path_ref"],
            values["visibility"],
            occurred_at,
            occurred_at,
        ),
    )
    task = ThreadLedgerTask(
        ledger_task_id=task_id,
        thread_ref=ref,
        ordinal=ordinal,
        goal=str(values["goal"]),
        current_activity_and_progress=str(values["current_activity_and_progress"]),
        confirmed_evidence=tuple(values["confirmed_evidence"]),
        operations_and_results=tuple(values["operations_and_results"]),
        next_step=str(values["next_step"]),
        waiting_or_blockers=tuple(values["waiting_or_blockers"]),
        source_path_ref=values["source_path_ref"],
        visibility=str(values["visibility"]),
        revision=1,
        created_at=occurred_at,
        updated_at=occurred_at,
    )
    _append_change(
        connection,
        table_name="thread_ledger_tasks",
        record_key=task_id,
        operation="create",
        revision=1,
        payload=task.to_dict(),
        occurred_at=occurred_at,
    )
    _touch_container(connection, ref, container_revision, occurred_at)
    return task


def _update_ledger_task(
    connection: sqlite3.Connection,
    *,
    ref: ThreadLedgerRef,
    container_revision: int,
    current: ThreadLedgerTask,
    values: Mapping[str, Any],
    occurred_at: str,
) -> ThreadLedgerTask:
    revision = current.revision + 1
    changed = connection.execute(
        """
        UPDATE thread_ledger_tasks SET
            goal = ?, current_activity_and_progress = ?,
            confirmed_evidence_json = ?, operations_and_results_json = ?,
            next_step = ?, waiting_or_blockers_json = ?, source_path_ref = ?,
            visibility = ?, revision = ?, updated_at = ?
        WHERE ledger_task_id = ? AND revision = ?
        """,
        (
            values["goal"],
            values["current_activity_and_progress"],
            _canonical_json(values["confirmed_evidence"]),
            _canonical_json(values["operations_and_results"]),
            values["next_step"],
            _canonical_json(values["waiting_or_blockers"]),
            values["source_path_ref"],
            values["visibility"],
            revision,
            occurred_at,
            current.ledger_task_id,
            current.revision,
        ),
    ).rowcount
    if changed != 1:
        raise RuntimeError("notebook.thread_ledger_revision_conflict")
    task = ThreadLedgerTask(
        ledger_task_id=current.ledger_task_id,
        thread_ref=ref,
        ordinal=current.ordinal,
        goal=str(values["goal"]),
        current_activity_and_progress=str(values["current_activity_and_progress"]),
        confirmed_evidence=tuple(values["confirmed_evidence"]),
        operations_and_results=tuple(values["operations_and_results"]),
        next_step=str(values["next_step"]),
        waiting_or_blockers=tuple(values["waiting_or_blockers"]),
        source_path_ref=values["source_path_ref"],
        visibility=str(values["visibility"]),
        revision=revision,
        created_at=current.created_at,
        updated_at=occurred_at,
    )
    _append_change(
        connection,
        table_name="thread_ledger_tasks",
        record_key=current.ledger_task_id,
        operation="update",
        revision=revision,
        payload=task.to_dict(),
        occurred_at=occurred_at,
    )
    _touch_container(connection, ref, container_revision, occurred_at)
    return task


def _decode_task(row: sqlite3.Row | None) -> ThreadLedgerTask:
    if row is None:
        raise RuntimeError("notebook.thread_ledger_task_missing")
    return ThreadLedgerTask(
        ledger_task_id=str(row["ledger_task_id"]),
        thread_ref=ThreadLedgerRef(
            str(row["logical_work_thread_id"]), int(row["thread_work_generation"])
        ),
        ordinal=int(row["ordinal"]),
        goal=str(row["goal"]),
        current_activity_and_progress=str(row["current_activity_and_progress"]),
        confirmed_evidence=_decode_text_list(row["confirmed_evidence_json"]),
        operations_and_results=_decode_text_list(row["operations_and_results_json"]),
        next_step=str(row["next_step"]),
        waiting_or_blockers=_decode_text_list(row["waiting_or_blockers_json"]),
        source_path_ref=(
            None if row["source_path_ref"] is None else str(row["source_path_ref"])
        ),
        visibility=str(row["visibility"]),
        revision=int(row["revision"]),
        created_at=str(row["created_at"]),
        updated_at=str(row["updated_at"]),
    )


def _decode_active_note(row: sqlite3.Row) -> ActiveNoteField:
    key = str(row["field_key"])
    if key not in ACTIVE_NOTE_FIELD_KEYS:
        raise RuntimeError("notebook.active_note_schema_has_legacy_fields")
    scope = () if row["expression_scope_json"] is None else _decode_text_list(row["expression_scope_json"])
    if key != EMOTION_FIELD_KEY and scope:
        raise RuntimeError("notebook.active_note_scope_invalid")
    if key == EMOTION_FIELD_KEY and scope not in ((), EMOTION_EXPRESSION_SCOPE):
        raise RuntimeError("notebook.active_note_scope_invalid")
    return ActiveNoteField(
        field_key=key,
        display_name=str(row["display_name"]),
        guidance=str(row["guidance"]),
        content=str(row["content"]),
        reason=None if row["reason"] is None else str(row["reason"]),
        expression_scope=scope,
        revision=int(row["revision"]),
        modified_at=None if row["modified_at"] is None else str(row["modified_at"]),
        modified_by=str(row["modified_by"]),
    )


def _decode_destroy_receipt(row: sqlite3.Row) -> LedgerDestroyReceipt:
    ref = ThreadLedgerRef(
        str(row["logical_work_thread_id"]), int(row["thread_work_generation"])
    )
    return LedgerDestroyReceipt(
        outbox_id=str(row["destroy_outbox_id"]),
        thread_ref=ref,
        ledger_empty=True,
        terminal_kind=str(row["terminal_kind"]),
        terminal_proof_id=str(row["terminal_proof_id"]),
        terminal_proof_receipt_id=str(row["terminal_proof_receipt_id"]),
        destroyed_at=str(row["destroyed_at"]),
        receipt_sha256=str(row["receipt_sha256"]),
    )


def _require_container(connection: sqlite3.Connection, ref: ThreadLedgerRef) -> sqlite3.Row:
    row = connection.execute(
        """
        SELECT * FROM thread_ledger_containers
        WHERE logical_work_thread_id = ? AND thread_work_generation = ?
        """,
        (ref.logical_work_thread_id, ref.thread_work_generation),
    ).fetchone()
    if row is None:
        tombstone = connection.execute(
            """
            SELECT 1 FROM thread_ledger_tombstones
            WHERE logical_work_thread_id = ? AND thread_work_generation = ?
            """,
            (ref.logical_work_thread_id, ref.thread_work_generation),
        ).fetchone()
        if tombstone is not None:
            raise RuntimeError("notebook.thread_ledger_generation_destroyed")
        raise KeyError("notebook.thread_ledger_container_not_found")
    return row


def _require_open_container(connection: sqlite3.Connection, ref: ThreadLedgerRef) -> sqlite3.Row:
    row = _require_container(connection, ref)
    if str(row["lifecycle_state"]) != "open":
        raise RuntimeError("notebook.thread_ledger_closing")
    return row


def _touch_container(
    connection: sqlite3.Connection, ref: ThreadLedgerRef, revision: int, now: str
) -> None:
    updated = connection.execute(
        """
        UPDATE thread_ledger_containers SET revision = ?, updated_at = ?
        WHERE logical_work_thread_id = ? AND thread_work_generation = ?
          AND revision = ?
        """,
        (
            revision + 1,
            now,
            ref.logical_work_thread_id,
            ref.thread_work_generation,
            revision,
        ),
    ).rowcount
    if updated != 1:
        raise RuntimeError("notebook.thread_ledger_revision_conflict")


def _append_change(
    connection: sqlite3.Connection,
    *,
    table_name: str,
    record_key: str,
    operation: str,
    revision: int,
    payload: Mapping[str, Any] | None,
    occurred_at: str,
    serialized_payload_json: str | None = None,
    payload_sha256: str | None = None,
) -> None:
    payload_json = serialized_payload_json
    if payload_json is None and payload is not None:
        payload_json = _canonical_json(payload)
    digest = payload_sha256
    if digest is None:
        digest = hashlib.sha256((payload_json or "").encode("utf-8")).hexdigest()
    connection.execute(
        """
        INSERT INTO notebook_backup_change_log(
            table_name, record_key, operation, revision, schema_version,
            payload_json, payload_sha256, occurred_at
        ) VALUES(?, ?, ?, ?, ?, ?, ?, ?)
        """,
        (
            table_name,
            record_key,
            operation,
            revision,
            NOTEBOOK_V3_SCHEMA_VERSION,
            payload_json,
            digest,
            occurred_at,
        ),
    )


def _validated_thread_ref(ref: ThreadLedgerRef) -> ThreadLedgerRef:
    if not isinstance(ref, ThreadLedgerRef):
        raise TypeError("thread_ref must be ThreadLedgerRef")
    return ThreadLedgerRef(
        _bounded_text(ref.logical_work_thread_id, "logical_work_thread_id", 160),
        _positive_integer(ref.thread_work_generation, "thread_work_generation"),
    )


def _validated_active_note_key(field_key: str) -> str:
    key = _bounded_text(field_key, "field_key", 80)
    if key not in ACTIVE_NOTE_FIELD_KEYS:
        raise ValueError("unsupported active note field")
    return key


def _bounded_text(
    value: str,
    name: str,
    maximum: int,
    *,
    allow_empty: bool = False,
) -> str:
    if not isinstance(value, str):
        raise TypeError(f"{name} must be text")
    normalized = value.strip()
    if not normalized and not allow_empty:
        raise ValueError(f"{name} must not be empty")
    if len(normalized) > maximum:
        raise ValueError(f"{name} exceeds its limit")
    return normalized


def _bounded_text_list(values: Sequence[str], name: str) -> tuple[str, ...]:
    if isinstance(values, (str, bytes)):
        raise TypeError(f"{name} must be a list")
    normalized = tuple(
        _bounded_text(value, f"{name} item", NOTEBOOK_V3_MAX_LIST_ITEM_CHARACTERS)
        for value in values
    )
    if len(normalized) > NOTEBOOK_V3_MAX_LIST_ITEMS:
        raise ValueError(f"{name} has too many items")
    return normalized


def _positive_integer(value: int, name: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value < 1:
        raise ValueError(f"{name} must be a positive integer")
    return value


def _nonnegative_integer(value: int, name: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        raise ValueError(f"{name} must be a nonnegative integer")
    return value


def _decode_text_list(value: Any) -> tuple[str, ...]:
    decoded = json.loads(str(value))
    if not isinstance(decoded, list) or any(not isinstance(item, str) for item in decoded):
        raise RuntimeError("notebook list payload is invalid")
    return tuple(decoded)


def _thread_record_key(ref: ThreadLedgerRef) -> str:
    return f"{ref.logical_work_thread_id}:{ref.thread_work_generation}"


def _canonical_json(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def _sha256_json(value: Any) -> str:
    return hashlib.sha256(_canonical_json(value).encode("utf-8")).hexdigest()


def _atomic_write(path: Path, payload: bytes) -> None:
    temporary = path.with_name(f".{path.name}.{uuid.uuid4().hex}.tmp")
    try:
        with temporary.open("xb") as handle:
            handle.write(payload)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
    finally:
        try:
            temporary.unlink(missing_ok=True)
        except OSError:
            pass
