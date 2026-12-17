"""Checked projections over the existing native Xingshi knowledge operations."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import asdict
import json

from core.beichen_hub.errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError

from .tasks import CONVERSATION_STORE_OPERATIONS, WRITE_UNCONFIRMED, KnowledgeError, LearningPolicy, Task, TaskBook, fault_code


HostRequest = Callable[[str, dict], dict]
_DEFINITE_WRITE_REJECTIONS = frozenset({
    "beichen.governance.forbidden", "xingshi.knowledge.forbidden", "xingshi.knowledge.conflict",
    "xingshi.knowledge.invalid_request", "xingshi.knowledge.not_found", "sidecar.host_gateway_context_unavailable",
})


def json_bytes(value: object) -> int:
    return len(json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))


def checked_page(page: dict, offset: int, limit: int, *, full: bool = False) -> dict:
    try:
        rows, total, next_offset = page["records"], page["total"], page["next_offset"]
        if (not isinstance(rows, list) or type(total) is not int or total < 0
                or len(rows) > min(limit, max(0, total - offset)) or (not rows and offset < total)
                or next_offset is not None and type(next_offset) is not int
                or next_offset != (offset + len(rows) if offset + len(rows) < total else None)):
            raise ValueError
        identifiers = set()
        for row in rows:
            identifier, _ = knowledge_revision(row)
            if (identifier in identifiers or not isinstance(row["title"], str)
                    or not isinstance(row["tags"], list) or not all(isinstance(tag, str) for tag in row["tags"])
                    or type(row["pending"]) is not bool or full and not isinstance(row.get("content"), str)):
                raise ValueError
            identifiers.add(identifier)
        return {"records": rows, "total": total, "next_offset": next_offset}
    except (KeyError, TypeError, ValueError) as exc:
        raise KnowledgeError("knowledge.store_page_invalid") from exc


def knowledge_revision(row: dict) -> tuple[str, int]:
    identifier, revision = row["id"], row["revision"]
    if not isinstance(identifier, str) or not identifier or type(revision) is not int or revision < 1:
        raise ValueError("invalid native knowledge revision")
    return identifier, revision


def _entry_for_task(entry: dict, policy: LearningPolicy) -> tuple[dict, list[dict]]:
    from core.beichen_hub.xingshi_graph.knowledge_capabilities import MAX_FIELD_VALUE_BYTES, MAX_FIELD_VALUES

    if set(entry) & {"field_schema_snapshot", "related_limit"}:
        raise KnowledgeError("knowledge.field_schema_host_owned")
    if "custom_fields" not in entry:
        return entry, []
    definitions = {field.key: field for field in policy.fields}
    values = entry["custom_fields"]
    if not isinstance(values, dict) or any(key not in definitions for key in values):
        raise KnowledgeError("knowledge.custom_field_not_configured")
    feedback = []
    for key, items in values.items():
        try:
            valid = isinstance(items, list) and len(items) <= MAX_FIELD_VALUES and all(
                isinstance(item, str) and bool(item.strip()) and "\0" not in item
                and len(item.encode("utf-8")) <= MAX_FIELD_VALUE_BYTES for item in items
            )
        except UnicodeError:
            valid = False
        if not valid:
            raise KnowledgeError("knowledge.custom_field_values_invalid")
        count = definitions[key].count
        if count is not None and count != len(items):
            feedback.append({"key": key, "expected": count, "submitted": len(items)})
    return {**entry, "field_schema_snapshot": [asdict(row) for row in definitions.values() if row.key in values]}, feedback


def _field_page(result: dict, offset: int, budget: int) -> dict:
    fields = result.get("custom_fields") or {}
    schema = {row["key"]: row for row in result.get("field_schema_snapshot") or []}
    items = [(key, value) for key in sorted(fields.keys() | schema.keys()) for value in fields.get(key) or [None]]
    if type(offset) is not int or not 0 <= offset <= len(items):
        raise KnowledgeError("knowledge.field_offset_invalid")

    def page(end: int) -> dict:
        values: dict[str, list[str]] = {}
        for key, value in items[offset:end]:
            values.setdefault(key, [])
            if value is not None:
                values[key].append(value)
        return {"id": result["id"], "revision": result["revision"], "field_offset": offset,
                "custom_fields": values, "field_schema_snapshot": [schema[key] for key in values if key in schema],
                "next_field_offset": end if end < len(items) else None}

    for end in range(min(offset + 64, len(items)), offset - 1, -1):
        projected = page(end)
        if (end > offset or offset == len(items)) and json_bytes(projected) <= budget:
            return projected
    raise KnowledgeError("knowledge.field_read_budget_exceeded")


def _content_page(result: dict, budget: int) -> dict:
    content = result["content"]
    start, continuation, total = result["byte_offset"], result["next_offset"], result["total_bytes"]
    if not isinstance(content, str) or type(start) is not int or type(total) is not int:
        raise KnowledgeError("knowledge.record_read_invalid")
    end = start + len(content.encode("utf-8"))
    if (start < 0 or end > total
            or continuation != (end if end < total else None) or (end == start and end < total)):
        raise KnowledgeError("knowledge.record_read_invalid")
    fields_present = bool(result.get("custom_fields") or result.get("field_schema_snapshot"))
    base = {key: value for key, value in result.items() if key not in ("custom_fields", "field_schema_snapshot")}
    base["next_field_offset"] = 0 if fields_present else None
    if json_bytes(base) <= budget:
        return base
    low, high, best = 1, len(content), None
    while low <= high:
        middle = (low + high) // 2
        prefix = content[:middle]
        following = continuation if middle == len(content) else start + len(prefix.encode("utf-8"))
        projected = dict(base, content=prefix, next_offset=following)
        if json_bytes(projected) <= budget:
            best, low = projected, middle + 1
        else:
            high = middle - 1
    if best is None:
        raise KnowledgeError("knowledge.record_read_budget_exceeded")
    return best


def _metadata(record: dict) -> dict:
    return {key: record[key] for key in ("id", "revision", "title", "tags", "pending") if key in record}


def _write_receipt(result: dict, expected: set[tuple[str, int]] | None) -> dict:
    try:
        receipt = result["record"]
        knowledge_revision(receipt)
        if not isinstance(result["disposition"], str) or not isinstance(result["related"], list):
            raise ValueError
        response = {"disposition": result["disposition"], "record": _metadata(receipt),
                    "related": [_metadata(row) | {key: row[key] for key in ("title_match", "shared_tags") if key in row}
                                for row in result["related"]]}
        if expected is not None:
            internalized = result["internalized"]
            if len(internalized) != len(expected) or {knowledge_revision(row) for row in internalized} != expected:
                raise ValueError
            response["internalized"] = internalized
        return response
    except (KeyError, TypeError, ValueError) as exc:
        raise KnowledgeError("knowledge.knowledge_write_receipt_invalid") from exc


def _bounded_receipt(receipt: dict, feedback: list[dict], budget: int) -> dict:
    if feedback:
        receipt["custom_field_count_feedback"] = feedback
    related = receipt["related"]
    while related and json_bytes(receipt) > budget:
        related.pop()
        receipt["related_truncated"] = True
    if json_bytes(receipt) > budget:
        # Do not misreport a committed write just because its description is large.
        receipt["record"] = {key: receipt["record"][key] for key in ("id", "revision")}
    if "internalized" in receipt and json_bytes(receipt) > budget:
        receipt["internalized_count"] = len(receipt.pop("internalized"))
    return receipt


def _write_unconfirmed(cause: str) -> HubRuntimeError:
    return HubRuntimeError(
        HUB_CAPABILITY_EXECUTION_UNCERTAIN,
        "The native Xingshi knowledge write may have applied, but its receipt could not be verified. Do not replay it.",
        details={"knowledge_code": WRITE_UNCONFIRMED, "native_cause": cause},
    )


def _read_store(host: HostRequest, operation: str, arguments: dict, budget: int,
                observe_content: Callable[[tuple[str, str, int], int, int | None, int], None] | None = None) -> dict:
    field_offset = None
    if operation == "read" and "field_offset" in arguments:
        field_offset = arguments["field_offset"]
        if type(field_offset) is not int or "byte_offset" in arguments or "revision" not in arguments:
            raise KnowledgeError("knowledge.field_read_revision_required")
        arguments = {key: value for key, value in arguments.items() if key != "field_offset"}
    result = host("xingshi.knowledge." + operation, arguments)
    if operation == "read":
        identifier, revision = knowledge_revision(result)
        if identifier != arguments["id"] or revision != arguments.get("revision", revision):
            raise KnowledgeError("knowledge.record_read_invalid")
        if field_offset is not None:
            return _field_page(result, field_offset, budget)
        page = _content_page(result, budget)
        if page["byte_offset"] != arguments.get("byte_offset", 0):
            raise KnowledgeError("knowledge.record_read_invalid")
        if observe_content is not None:
            key = ("formal" if arguments["scope"] == "formal" else "temporary", identifier, revision)
            observe_content(key, page["byte_offset"], page["next_offset"], page["total_bytes"])
        return page
    offset = arguments.get("offset", 0)
    page = checked_page(result, offset, arguments.get("limit", 20))
    while len(page["records"]) > 1 and json_bytes(page) > budget:
        page["records"].pop()
        page["next_offset"] = offset + len(page["records"])
    if json_bytes(page) > budget:
        raise KnowledgeError("knowledge.list_read_budget_exceeded")
    return page


def invoke_conversation_store_tool(host: HostRequest, operation: str, arguments: dict, *, budget: int,
                                   load_policy: Callable[[], LearningPolicy] | None = None) -> dict:
    effect = False
    try:
        scope = arguments.get("scope")
        if operation not in CONVERSATION_STORE_OPERATIONS:
            raise KnowledgeError("knowledge.operation_not_allowed")
        if operation != "write":
            if scope not in ("temporary", "pending", "formal"):
                raise KnowledgeError("knowledge.operation_not_allowed")
            return _read_store(host, operation, arguments, budget)
        if scope != "temporary":
            raise KnowledgeError("knowledge.operation_not_allowed")
        if set(arguments) & {"field_schema_snapshot", "related_limit"}:
            raise KnowledgeError("knowledge.field_schema_host_owned")
        feedback = []
        if "custom_fields" in arguments:
            if load_policy is None:
                raise KnowledgeError("knowledge.settings_scope_unavailable")
            policy = load_policy()
            arguments, feedback = _entry_for_task(arguments, policy)
            arguments = {**arguments, "related_limit": policy.related_limit}
        effect = True
        receipt = _write_receipt(host("xingshi.knowledge.write", arguments), None)
        return _bounded_receipt(receipt, feedback, budget)
    except Exception as exc:
        code = fault_code(exc, "knowledge.store_unavailable")
        if effect and code not in _DEFINITE_WRITE_REJECTIONS:
            raise _write_unconfirmed(code) from exc
        return {"status": "error", "code": code}


def invoke_store_tool(book: TaskBook, task: Task, host: HostRequest, operation: str, arguments: dict,
                      *, budget: int, cancelled: Callable[[], bool] = lambda: False) -> dict:
    scope, policy, expected = arguments.get("scope"), task.policy, None
    effect, feedback = None, []
    try:
        if policy is None:
            raise KnowledgeError("knowledge.settings_unavailable")
        if operation in {"list", "read"}:
            if scope not in {"temporary", "pending"} and not (scope == "formal" and task.kind == "internalize"):
                raise KnowledgeError("knowledge.operation_not_allowed")
            return _read_store(host, operation, arguments, budget, lambda *parts: book.record_entry_read(task, *parts))
        elif operation == "write" and task.kind == "learn" and scope == "temporary":
            book.require_learning_evidence(task)
            if (target := arguments.get("target")) is not None:
                book.require_entry_reads(task, {("temporary", *knowledge_revision(target))})
            arguments, feedback = _entry_for_task(arguments, policy)
            arguments = {**arguments, "related_limit": policy.related_limit}
            effect = (operation, "target", target["id"]) if target else (operation, "new", arguments["title"])
        elif operation == "internalize" and task.kind == "internalize":
            sources = arguments["sources"]
            expected = {knowledge_revision(row) for row in sources}
            if not expected or len(expected) != len(sources) or not expected <= task.pending:
                raise KnowledgeError("knowledge.pending_revision_not_selected")
            target = arguments.get("target")
            read_keys = {("temporary", identifier, revision) for identifier, revision in expected}
            if target is not None:
                read_keys.add(("formal", *knowledge_revision(target)))
            book.require_entry_reads(task, read_keys)
            if "entry" in arguments:
                entry, feedback = _entry_for_task(arguments["entry"], policy)
                arguments = {**arguments, "entry": entry}
            arguments = {**arguments, "related_limit": policy.related_limit}
            effect = (operation, *sorted(identifier for identifier, _ in expected))
        else:
            raise KnowledgeError("knowledge.operation_not_allowed")

        assert effect is not None  # All read and denied branches have returned.
        with task.mutation_gate:
            if cancelled():
                raise KnowledgeError("knowledge.task_scope_unavailable")
            book.begin_mutation(task)
            code = None
            try:
                try:
                    receipt = _write_receipt(host("xingshi.knowledge." + operation, arguments), expected)
                    result = _bounded_receipt(receipt, feedback, budget)
                except Exception as exc:
                    code = fault_code(exc, "knowledge.store_unavailable")
                    if code not in _DEFINITE_WRITE_REJECTIONS:
                        raise
                    result = {"status": "error", "code": code}
                book.settle_mutation(task)
            except Exception as exc:
                book.note_unconfirmed_mutation(task)
                raise _write_unconfirmed(fault_code(exc, "knowledge.store_unavailable")) from exc
            book.record_mutation_result(task, effect, code)
            if code is None and expected is not None:
                book.record_internalized(task, expected)
            return result
    except HubRuntimeError as exc:
        if exc.code == HUB_CAPABILITY_EXECUTION_UNCERTAIN:
            raise
        return {"status": "error", "code": fault_code(exc, "knowledge.store_unavailable")}
    except Exception as exc:
        code = fault_code(exc, "knowledge.store_unavailable")
        if code == WRITE_UNCONFIRMED:
            return {"status": "unconfirmed", "code": WRITE_UNCONFIRMED}
        return {"status": "error", "code": code}
