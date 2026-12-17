from __future__ import annotations

from collections.abc import Callable
from typing import Any

from core.beichen_hub.capabilities.provider import CapabilityRegistration, ToolExecutionContext
from core.beichen_hub.contracts import CapabilityDefinition, CapabilitySideEffect

from .tasks import CAPABILITY_PREFIX, KnowledgeError, TaskBook, fault_code

_SOURCE = {"type": "string", "minLength": 1}


class KnowledgeTaskCapabilities:
    provider_id = "beichen.resource_knowledge"

    def __init__(self, book: TaskBook | Callable[[ToolExecutionContext], TaskBook]):
        self._book = book if callable(book) else lambda context: book

    def load(self) -> tuple[CapabilityRegistration, ...]:
        return (
            self._registration("read_source", "Read the next text block of the selected original or standardized source. "
                               "Use next_offset until finished; selected videos expose actual subtitles or transcripts. "
                               "A preparing status is not an empty page or a failure; retry the same source and offset.",
                               {"source_id": _SOURCE, "offset": {"type": "integer", "minimum": 0}},
                               ["source_id"], CapabilitySideEffect.READ, self._read, 620),
            self._registration("report_source", "Record the outcome of an actually read and studied source. "
                               "Choose failed and give a concise reason when it could not be completed.",
                               {"source_id": _SOURCE, "status": {"enum": ["learned", "failed"]},
                                "reason": {"type": "string", "maxLength": 300}},
                               ["source_id", "status"], CapabilitySideEffect.WRITE, self._report),
            self._registration("list_pending", "List the temporary knowledge IDs and revisions in this internalization task. "
                               "Then read full entries with xingshi_knowledge_read.",
                               {"offset": {"type": "integer", "minimum": 0}}, [],
                               CapabilitySideEffect.READ, self._pending),
        )

    @staticmethod
    def _registration(name: str, description: str, properties: dict, required: list[str],
                      side_effect: CapabilitySideEffect, run: Callable,
                      timeout: float = 30) -> CapabilityRegistration:
        return CapabilityRegistration(
            definition=CapabilityDefinition(
                capability_id=CAPABILITY_PREFIX + name, llm_name="resource_knowledge_" + name,
                description=description, side_effect=side_effect, timeout_seconds=timeout,
                input_schema={"type": "object", "properties": properties,
                              "required": required, "additionalProperties": False},
            ),
            handler=_Handler(run),
        )

    def _read(self, args: dict, context: ToolExecutionContext) -> dict:
        book = self._book(context)
        task = book.for_tools(context)
        if task.kind != "learn":
            raise KnowledgeError("knowledge.task_operation_denied")
        return book.read_source(task, args["source_id"], args.get("offset", 0), context)

    def _report(self, args: dict, context: ToolExecutionContext) -> dict:
        book = self._book(context)
        task = book.for_tools(context)
        if task.kind != "learn":
            raise KnowledgeError("knowledge.task_operation_denied")
        return book.report_source(task, args["source_id"], args["status"], args.get("reason", "").strip())

    def _pending(self, args: dict, context: ToolExecutionContext) -> dict:
        book = self._book(context)
        task = book.for_tools(context)
        if task.kind != "internalize":
            raise KnowledgeError("knowledge.task_operation_denied")
        return book.pending_page(task, args.get("offset", 0))


class _Handler:
    def __init__(self, execute: Callable):
        self._execute = execute

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> dict:
        try:
            return self._execute(arguments, context)
        except Exception as exc:
            return {"status": "error", "code": fault_code(exc, "knowledge.source_read_failed")}
