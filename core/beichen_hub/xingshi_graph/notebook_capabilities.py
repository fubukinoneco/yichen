from __future__ import annotations

from collections.abc import Callable
from typing import Any

from ..capabilities.provider import CapabilityRegistration, ToolExecutionContext
from ..contracts import CapabilityDefinition, CapabilitySideEffect, ControlMode
from ..errors import HUB_CAPABILITY_ARGUMENTS_INVALID, HubRuntimeError
from .notebook_v3 import (
    ACTIVE_NOTE_FIELD_KEYS,
    EMOTION_FIELD_KEY,
    LEDGER_COMPLETION_SUMMARY_HINT,
    NOTEBOOK_V3_ACTIVE_NOTE_TOTAL_CHARACTERS,
    TEMPORARY_MEMO_GUIDE,
    ActiveNoteWriteOutcome,
    SQLiteNotebookV3Repository,
    ThreadLedgerRef,
)


class _Handler:
    def __init__(
        self, callback: Callable[[dict[str, Any], ToolExecutionContext], Any]
    ) -> None:
        self._callback = callback

    def execute(
        self, arguments: dict[str, Any], context: ToolExecutionContext
    ) -> Any:
        return self._callback(arguments, context)


class NotebookV3CapabilityProvider:
    provider_id = "xingshi.notebook.v3"

    def __init__(
        self,
        repository: SQLiteNotebookV3Repository,
        *,
        availability_provider: Callable[[], bool] | None = None,
    ) -> None:
        self._repository = repository
        self._availability_provider = availability_provider

    def load(self) -> tuple[CapabilityRegistration, ...]:
        if self._availability_provider is not None:
            try:
                if not self._availability_provider():
                    return ()
            except Exception:
                return ()
        task_fields = {
            "goal": {"type": "string", "maxLength": 16384},
            "current_activity_and_progress": {
                "type": "string",
                "maxLength": 16384,
            },
            "confirmed_evidence": {
                "type": "array",
                "items": {"type": "string", "maxLength": 4096},
                "maxItems": 32,
            },
            "operations_and_results": {
                "type": "array",
                "items": {"type": "string", "maxLength": 4096},
                "maxItems": 32,
            },
            "next_step": {"type": "string", "maxLength": 16384},
            "waiting_or_blockers": {
                "type": "array",
                "items": {"type": "string", "maxLength": 4096},
                "maxItems": 32,
            },
            "source_path_ref": {"type": "string", "maxLength": 1024},
            "visibility": {"type": "string", "enum": ["thread", "private"]},
        }
        return (
            self._cap(
                "xsy.notebook.ledger_write",
                "xsy_ledger_write",
                (
                    "在当前逻辑线程的既有账本容器中写入或更新简要内容，只返回标识回执而非正文。空账本或仅一项记录时省略 ledger_task_id；空账本必须有 goal，单项原位更新。动态账本有多个历史条目时使用精确 ledger_task_id。空字符串或列表会明确清空对应可写字段；宿主将每次写入绑定当前逻辑线程。"
                ),
                {
                    "ledger_task_id": {"type": "string", "maxLength": 160},
                    **task_fields,
                },
                self._ledger_write,
                side_effect=CapabilitySideEffect.WRITE,
            ),
            self._cap(
                "xsy.notebook.ledger_query",
                "xsy_ledger_query",
                (
                    "读取当前逻辑线程账本的完整内容；省略 ledger_task_id 读取全部条目，或传精确 ID 读取单项。"
                ),
                {
                    "ledger_task_id": {"type": "string", "maxLength": 160},
                },
                self._ledger_query,
            ),
            self._cap(
                "xsy.notebook.ledger_clear",
                "xsy_ledger_clear",
                (
                    "清空当前逻辑线程账本的全部可写内容，保留空容器及共享主动笔记字段；不会自行释放逻辑工作线程。空账本时不执行变更。"
                ),
                {},
                self._ledger_clear,
                side_effect=CapabilitySideEffect.WRITE,
            ),
            self._cap(
                "xsy.notebook.active_note_read",
                "xsy_active_note_read",
                (
                    "读取六个固定主动笔记字段的当前完整内容。"
                ),
                {},
                self._active_note_read,
            ),
            self._cap(
                "xsy.notebook.active_note_set",
                "xsy_active_note_set",
                (
                    "设置一个主动笔记字段；返回标识回执和剩余容量，不返回正文。"
                    "这是替换该字段的当前内容，不是追加历史。" + TEMPORARY_MEMO_GUIDE
                ),
                {
                    "field_key": {
                        "type": "string",
                        "enum": sorted(ACTIVE_NOTE_FIELD_KEYS),
                    },
                    "content": {"type": "string", "maxLength": 16384},
                    "reason": {
                        "type": "string",
                        "maxLength": 4096,
                        "description": "仅用于 emotion_calibration；情绪内容非空时必填，其他字段须省略。",
                    },
                },
                self._active_note_set,
                required=("field_key", "content"),
                side_effect=CapabilitySideEffect.WRITE,
            ),
            self._cap(
                "xsy.notebook.active_note_clear",
                "xsy_active_note_clear",
                (
                    "明确清空一个主动笔记字段并返回标识回执。"
                    "临时备忘仍有未完事项时改用 xsy_active_note_set 保留它们，不清空其他有效笔记。"
                ),
                {
                    "field_key": {
                        "type": "string",
                        "enum": sorted(ACTIVE_NOTE_FIELD_KEYS),
                    },
                },
                self._active_note_clear,
                required=("field_key",),
                side_effect=CapabilitySideEffect.WRITE,
            ),
            self._cap(
                "xsy.notebook.active_note_history",
                "xsy_active_note_history",
                "读取一个精确主动笔记字段的有界变更历史。",
                {
                    "field_key": {
                        "type": "string",
                        "enum": sorted(ACTIVE_NOTE_FIELD_KEYS),
                    },
                    "limit": {"type": "integer", "minimum": 1, "maximum": 50},
                },
                self._active_note_history,
                required=("field_key",),
            ),
        )

    @staticmethod
    def _thread_ref(context: ToolExecutionContext) -> ThreadLedgerRef:
        logical = getattr(context, "logical_work_thread", None)
        if logical is None:
            raise RuntimeError("notebook.logical_work_thread_context_missing")
        return ThreadLedgerRef(
            logical_work_thread_id=str(logical.thread_id),
            thread_work_generation=int(logical.generation),
        )

    def _ledger_write(
        self, arguments: dict[str, Any], context: ToolExecutionContext
    ) -> dict[str, Any]:
        values = self._task_arguments(arguments)
        try:
            outcome = self._repository.write_task_current_with_outcome(
                self._thread_ref(context),
                ledger_task_id=(
                    None
                    if arguments.get("ledger_task_id") is None
                    else str(arguments["ledger_task_id"])
                ),
                **values,
            )
        except RuntimeError as exc:
            if str(exc) != "notebook.thread_ledger_write_target_ambiguous":
                raise
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID,
                "The current ledger has multiple entries. Call xsy_ledger_query for diagnosis, then write with the exact ledger_task_id.",
            ) from exc
        except KeyError as exc:
            if exc.args != ("notebook.thread_ledger_task_not_found",):
                raise
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID,
                "The requested ledger entry does not exist in this logical thread. Call xsy_ledger_query for diagnosis and use an exact returned ledger_task_id.",
            ) from exc
        except ValueError as exc:
            message = str(exc)
            if message == "goal is required when the thread ledger is empty":
                guidance = "The current ledger is empty. Provide a nonempty goal in xsy_ledger_write."
            elif message == "at least one ledger field is required for an update":
                guidance = "Provide at least one writable ledger field when updating existing content."
            elif message == "goal must not be empty":
                guidance = "The ledger goal must not be empty."
            else:
                raise
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID,
                guidance,
            ) from exc
        result: dict[str, Any] = {
            "task": {
                "ledger_task_id": outcome.task.ledger_task_id,
                "updated_at": outcome.task.updated_at,
            },
            "disposition": outcome.disposition,
        }
        if outcome.disposition == "unchanged":
            result["guidance"] = "当前账本已符合提交的内容，无需为此原样重发或额外查询。"
        return result

    def _ledger_query(
        self, arguments: dict[str, Any], context: ToolExecutionContext
    ) -> dict[str, Any]:
        thread_ref = self._thread_ref(context)
        task_id = arguments.get("ledger_task_id")
        try:
            tasks = (
                self._repository.list_tasks(thread_ref)
                if task_id is None
                else (self._repository.get_task(thread_ref, str(task_id)),)
            )
        except KeyError as exc:
            if exc.args != ("notebook.thread_ledger_task_not_found",):
                raise
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID,
                "The requested ledger entry does not exist in this logical thread. Query without ledger_task_id to inspect the current entries.",
            ) from exc
        return self._ledger_tasks_projection(tasks)

    def _ledger_clear(
        self, arguments: dict[str, Any], context: ToolExecutionContext
    ) -> dict[str, Any]:
        del arguments
        cleared_count = self._repository.clear_tasks_current(self._thread_ref(context))
        result: dict[str, Any] = {
            "cleared": cleared_count > 0,
            "cleared_count": cleared_count,
            "disposition": "updated" if cleared_count else "unchanged",
        }
        if cleared_count:
            result["completion_summary_hint"] = LEDGER_COMPLETION_SUMMARY_HINT
        else:
            result["guidance"] = "当前账本已为空，无需再次清空或额外查询。"
        return result

    def _active_note_read(
        self, arguments: dict[str, Any], context: ToolExecutionContext
    ) -> dict[str, Any]:
        del arguments, context
        return {
            "fields": [
                self._active_note_field_projection(field)
                for field in self._repository.read_active_notes()
            ]
        }

    def _active_note_set(
        self, arguments: dict[str, Any], context: ToolExecutionContext
    ) -> dict[str, Any]:
        field_key = str(arguments["field_key"])
        reason = arguments.get("reason")
        if field_key != EMOTION_FIELD_KEY and reason not in (None, ""):
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID,
                "reason is only valid for emotion_calibration. Omit reason for this field; put any explanation in content.",
            )
        if field_key == EMOTION_FIELD_KEY and arguments["content"] and not str(reason or "").strip():
            raise HubRuntimeError(
                HUB_CAPABILITY_ARGUMENTS_INVALID,
                "Nonempty emotion_calibration content requires a reason.",
            )
        outcome = self._repository.set_active_note_current_with_outcome(
            field_key,
            content=str(arguments["content"]),
            reason=(None if reason is None else str(reason)),
            modified_by="beichen",
        )
        return self._active_note_projection(outcome)

    def _active_note_clear(
        self, arguments: dict[str, Any], context: ToolExecutionContext
    ) -> dict[str, Any]:
        del context
        outcome = self._repository.set_active_note_current_with_outcome(
            str(arguments["field_key"]),
            content="",
            modified_by="beichen",
        )
        return self._active_note_projection(outcome)

    def _active_note_history(
        self, arguments: dict[str, Any], context: ToolExecutionContext
    ) -> dict[str, Any]:
        del context
        revisions = self._repository.read_active_note_revisions(
            str(arguments["field_key"]), limit=int(arguments.get("limit", 10))
        )
        return {
            "history": [
                {
                    "field_key": item["field_key"],
                    "operation": item["operation"],
                    "content": item["content"],
                    "reason": item["reason"],
                    "modified_at": item["modified_at"],
                    "modified_by": item["modified_by"],
                }
                for item in revisions
            ]
        }

    def _active_note_projection(self, outcome: ActiveNoteWriteOutcome) -> dict[str, Any]:
        fields = self._repository.read_active_notes()
        total_characters = sum(len(item.content) for item in fields)
        estimated_tokens = (total_characters + 3) // 4
        result: dict[str, Any] = {
            "field": {
                "field_key": outcome.field.field_key,
                "modified_at": outcome.field.modified_at,
            },
            "estimated_total_tokens": estimated_tokens,
            "remaining_characters": max(
                0, NOTEBOOK_V3_ACTIVE_NOTE_TOTAL_CHARACTERS - total_characters
            ),
            "reflection_due": self._repository.reflection_due(),
            "disposition": outcome.disposition,
        }
        if outcome.disposition == "unchanged":
            result["guidance"] = "主动笔记已符合本次提交，无需为此原样重发或额外查询。"
        return result

    @staticmethod
    def _task_projection(task: Any) -> dict[str, Any]:
        return {
            "ledger_task_id": task.ledger_task_id,
            "ordinal": task.ordinal,
            "goal": task.goal,
            "current_activity_and_progress": task.current_activity_and_progress,
            "confirmed_evidence": list(task.confirmed_evidence),
            "operations_and_results": list(task.operations_and_results),
            "next_step": task.next_step,
            "waiting_or_blockers": list(task.waiting_or_blockers),
            "source_path_ref": task.source_path_ref,
            "visibility": task.visibility,
            "created_at": task.created_at,
            "updated_at": task.updated_at,
        }

    @staticmethod
    def _ledger_tasks_projection(tasks: tuple[Any, ...]) -> dict[str, Any]:
        return {
            "tasks": [NotebookV3CapabilityProvider._task_projection(task) for task in tasks]
        }

    @staticmethod
    def _active_note_field_projection(field: Any) -> dict[str, Any]:
        return {
            "field_key": field.field_key,
            "display_name": field.display_name,
            "guidance": field.guidance,
            "content": field.content,
            "reason": field.reason,
            "modified_at": field.modified_at,
            "modified_by": field.modified_by,
        }

    @staticmethod
    def _task_arguments(arguments: dict[str, Any]) -> dict[str, Any]:
        keys = (
            "goal",
            "current_activity_and_progress",
            "confirmed_evidence",
            "operations_and_results",
            "next_step",
            "waiting_or_blockers",
            "source_path_ref",
            "visibility",
        )
        values = {key: arguments[key] for key in keys if key in arguments}
        return values

    @staticmethod
    def _cap(
        capability_id: str,
        llm_name: str,
        description: str,
        properties: dict[str, Any],
        callback: Callable[[dict[str, Any], ToolExecutionContext], Any],
        *,
        required: tuple[str, ...] = (),
        side_effect: CapabilitySideEffect = CapabilitySideEffect.READ,
    ) -> CapabilityRegistration:
        return CapabilityRegistration(
            definition=CapabilityDefinition(
                capability_id=capability_id,
                llm_name=llm_name,
                description=description,
                input_schema={
                    "type": "object",
                    "properties": properties,
                    "required": list(required),
                    "additionalProperties": False,
                },
                output_schema={"type": "object"},
                strict=True,
                foundational=True,
                side_effect=side_effect,
                allowed_control_modes=(ControlMode.WORKSPACE, ControlMode.PROJECT),
            ),
            handler=_Handler(callback),
        )
