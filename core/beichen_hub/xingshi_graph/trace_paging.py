"""Owner-bound, content-free continuation over original durable trace rows."""
from __future__ import annotations

import base64
import hashlib
import hmac
import json
import re
import time
from typing import Any

from ..business_mutation_diagnostics import journal_mutation_projection
from ..contracts import TraceRecord, canonical_json_hash
from .sqlite_database import SQLiteDatabase


PAGE_LIMIT = 32
DECODE_BUDGET = 256 * 1024
ROW_DECODE_LIMIT = 64 * 1024
CATEGORIES = {
    "tools": ("tool_call", "tool_result"),
    "model": ("llm_request", "llm_event", "model_output"),
    "prompts": ("prompt_snapshot",),
}
_HASH_VERSION = "canonical-json-sha256-v1"
_CURSOR_KEYS = frozenset({"v", "scope", "category", "watermark", "after", "seen",
    "expected", "missing", "omitted", "expires"})


def _reference(value: object) -> str | None:
    return hashlib.sha256(value.encode("utf-8")).hexdigest() if isinstance(value, str) and value else None


def _safe(value: object, *, limit: int = 160) -> str | None:
    return value if isinstance(value, str) and re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.:-]{0," + str(limit - 1) + r"}", value) else None


def _sha(value: object) -> str | None:
    return value if isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) else None


def _number(value: object) -> int | None:
    return value if type(value) is int and 0 <= value <= 9_007_199_254_740_991 else None


def _cursor_encode(value: dict, key: bytes) -> str:
    raw = json.dumps(value, sort_keys=True, separators=(",", ":")).encode("ascii")
    token = base64.urlsafe_b64encode(raw).rstrip(b"=").decode("ascii")
    return token + "." + hmac.new(key, token.encode("ascii"), hashlib.sha256).hexdigest()


def _cursor_decode(token: str, key: bytes, scope: str, category: str) -> dict:
    try:
        if len(token) > 2048 or not re.fullmatch(r"[A-Za-z0-9_-]+\.[0-9a-f]{64}", token):
            raise ValueError
        encoded, signature = token.split(".")
        if not hmac.compare_digest(signature, hmac.new(key, encoded.encode("ascii"), hashlib.sha256).hexdigest()):
            raise ValueError
        value = json.loads(base64.urlsafe_b64decode(encoded + "=" * (-len(encoded) % 4)))
        if (not isinstance(value, dict) or set(value) != _CURSOR_KEYS or value["v"] != 1
                or value["scope"] != scope or value["category"] != category
                or any(_number(value[name]) is None for name in
                    ("watermark", "after", "seen", "expected", "missing", "omitted", "expires"))
                or value["after"] > value["watermark"] or value["seen"] > value["expected"]
                or value["expires"] < time.time()):
            raise ValueError
        return value
    except (ValueError, TypeError, KeyError, UnicodeError) as exc:
        raise ValueError("beichen.conversation_trace_cursor_invalid") from exc


def _project(row: Any, payload: dict, payload_status: str) -> dict[str, Any]:
    category = row["category"]
    tool = category in CATEGORIES["tools"]
    requested = category == "tool_call"
    execution = payload.get("execution_id")
    status = payload.get("status")
    status = status if isinstance(status, str) and status in {"succeeded", "failed", "cancelled", "confirmation_required", "denied", "timed_out", "skipped", "uncertain"} else None
    digest_field = "arguments_hash" if requested else "result_sha256"
    version_field = "arguments_hash_version" if requested else "result_hash_version"
    scope_field = "arguments_hash_scope" if requested else "result_hash_scope"
    digest_scope = "tool_request.arguments" if requested else "tool_result.output"
    original_hash = _sha(payload.get(digest_field)) if tool else None
    hash_contract_known = (payload.get(version_field) == _HASH_VERSION
        and payload.get(scope_field) == digest_scope and original_hash is not None)
    journal_request = journal_result = None
    if tool and isinstance(execution, str):
        record = TraceRecord.model_validate({key: row[key] for key in (
            "trace_record_id", "category", "name", "severity", "source_component", "run_id",
            "invocation_id", "event_id", "snapshot_id", "tool_call_id", "generation",
            "occurred_at", "recorded_at") } | {"payload": payload})
        projected = journal_mutation_projection((record,), {execution: 1},
            run_id=row["run_id"], history_truncated=True)
        if projected:
            journal_request, journal_result = projected[0]["request"], projected[0]["result"]
    usage = payload.get("usage")
    usage = usage if isinstance(usage, dict) else {}
    return {
        "row_number": row["row_number"], "category": category,
        "record_ref_sha256": _reference(row["trace_record_id"]),
        "record_payload_sha256": _sha(row["payload_sha256"]),
        "payload_status": payload_status,
        "execution_ref_sha256": _reference(execution) if tool else None,
        "invocation_ref_sha256": _reference(row["invocation_id"]),
        "tool_call_ref_sha256": _reference(row["tool_call_id"]) if tool else None,
        "snapshot_ref_sha256": _reference(row["snapshot_id"]),
        "capability_id": _safe(payload.get("capability_id")) if tool else None,
        "tool_name": _safe(payload.get("llm_name"), limit=128) if tool else None,
        "tool_id": _safe(payload.get("tool_id"), limit=128) if tool else None,
        "replayed": row["name"] == "tool.execution.replayed" if requested else False,
        "result_status": status if category == "tool_result" else None,
        "error_code": _safe(payload.get("error_code")) if category == "tool_result" else None,
        "arguments_sha256": original_hash if requested else None,
        "result_sha256": original_hash if category == "tool_result" else None,
        "hash_version": _HASH_VERSION if hash_contract_known else None,
        "hash_scope": digest_scope if hash_contract_known else None,
        "result_bytes": _number(payload.get("result_bytes")) if category == "tool_result" else None,
        "journal_request": journal_request, "journal_result": journal_result,
        **{key: _number(payload.get(key)) if not tool else None for key in
            ("attempt", "sequence", "message_count", "tool_count")},
        **{key: _number(usage.get(key)) if not tool else None for key in
            ("input_tokens", "output_tokens", "total_tokens")},
    }


def read_trace_page(database: SQLiteDatabase, *, run_id: str, scope: list[str],
                    category: str, cursor: str | None) -> dict[str, Any]:
    if category not in CATEGORIES:
        raise ValueError("beichen.conversation_trace_category_invalid")
    scope_hash = canonical_json_hash([*scope, run_id])
    categories = CATEGORIES[category]
    placeholders = ",".join("?" for _ in categories)
    # The existing owner transaction supplies one snapshot and a lock/SQL deadline.
    with database.transaction(timeout_seconds=2.0) as connection:
        key = bytes.fromhex(connection.execute(
            "SELECT value FROM schema_meta WHERE key='trace_diagnostic_cursor_key'"
        ).fetchone()[0])
        if cursor is None:
            watermark = connection.execute(
                "SELECT coalesce((SELECT seq FROM sqlite_sequence WHERE name='trace_records'),0)"
            ).fetchone()[0]
            expected = connection.execute(
                f"SELECT count(*) FROM trace_records WHERE run_id=? AND category IN ({placeholders}) AND row_number<=?",
                (run_id, *categories, watermark),
            ).fetchone()[0]
            state = {"v": 1, "scope": scope_hash, "category": category,
                "watermark": watermark, "after": 0, "seen": 0, "expected": expected,
                "missing": 0, "omitted": 0, "expires": int(time.time()) + 3600}
        else:
            state = _cursor_decode(cursor, key, scope_hash, category)
        watermark, after = state["watermark"], state["after"]
        origin = connection.execute(
            "SELECT started_row FROM trace_diagnostic_runs WHERE run_id=?", (run_id,)
        ).fetchone()
        removed = connection.execute(
            f"SELECT count(*) FROM trace_record_gaps WHERE run_id=? AND category IN ({placeholders}) AND row_number<=?",
            (run_id, *categories, watermark),
        ).fetchone()[0]
        retained = connection.execute(
            f"SELECT count(*) FROM trace_records WHERE run_id=? AND category IN ({placeholders}) AND row_number<=?",
            (run_id, *categories, watermark),
        ).fetchone()[0]
        rows = connection.execute(
            f"""SELECT row_number, trace_record_id, category, name, severity, source_component,
                run_id, invocation_id, event_id, snapshot_id, tool_call_id, generation,
                occurred_at, recorded_at, payload_sha256, payload_bytes, length(payload) AS stored_bytes
                FROM trace_records WHERE run_id=? AND category IN ({placeholders})
                AND row_number>? AND row_number<=? ORDER BY row_number LIMIT ?""",
            (run_id, *categories, after, watermark, PAGE_LIMIT + 1),
        ).fetchall()
        records, decoded_bytes = [], 0
        for row in rows[:PAGE_LIMIT]:
            payload: dict = {}
            payload_status = "omitted_size"
            if (0 <= row["payload_bytes"] <= ROW_DECODE_LIMIT and row["stored_bytes"] <= ROW_DECODE_LIMIT + 256
                    and decoded_bytes + row["payload_bytes"] <= DECODE_BUDGET):
                stored = connection.execute("SELECT * FROM trace_records WHERE row_number=?", (row["row_number"],)).fetchone()
                # Verify the actual persisted bytes before projecting a recorded hash.
                from .trace_repository import SQLiteTraceRepository
                payload = SQLiteTraceRepository._verified_payload(stored)
                payload = payload if isinstance(payload, dict) else {}
                decoded_bytes += row["payload_bytes"]
                payload_status = "available"
            records.append(_project(row, payload, payload_status))
        exhausted = len(rows) <= PAGE_LIMIT
        seen = state["seen"] + len(records)
        missing = state["missing"] + sum(
            item["hash_version"] is None for item in records if item["category"] in CATEGORIES["tools"])
        omitted = state["omitted"] + sum(item["payload_status"] != "available" for item in records)
        gaps = []
        if origin is None or origin[0] > watermark:
            gaps.append("untracked_history")
        if removed:
            gaps.append("retained_records_removed")
        if retained != state["expected"] or (exhausted and seen != state["expected"]):
            gaps.append("count_changed")
        complete = exhausted and not gaps
        next_cursor = None if exhausted else _cursor_encode({**state,
            "after": records[-1]["row_number"], "seen": seen, "missing": missing, "omitted": omitted}, key)
    return {"schema_version": 1, "lookup_status": "found", "category": category,
        "scope_sha256": scope_hash, "watermark": watermark, "after_row_number": after,
        "record_limit": PAGE_LIMIT, "decode_byte_limit": DECODE_BUDGET,
        "decoded_bytes": decoded_bytes, "records": records, "next_cursor": next_cursor,
        "private_payloads": "not_exported", "semantic_progress": "unknown",
        "coverage": {"scope": "category_record_metadata", "exhausted": exhausted,
            "complete": complete, "records_seen_before": state["seen"], "records_seen": seen,
            "retained_records_at_start": state["expected"], "removed_records": removed,
            "gap_reasons": gaps, "missing_original_hashes": missing,
            "omitted_payload_records": omitted,
            "hashes_complete": complete and missing == 0 and omitted == 0 if category == "tools" else None}}
