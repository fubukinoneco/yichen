"""Read a consistent trace snapshot and emit metadata, never prompt bodies."""
from __future__ import annotations

import argparse
from collections import Counter, defaultdict
from datetime import datetime
import hashlib
import json
from pathlib import Path
import sqlite3
import statistics
import zlib


def decode(row):
    raw = bytes(row["payload"])
    if row["payload_codec"] == "json+zlib":
        raw = zlib.decompress(raw)
    elif row["payload_codec"] != "json":
        raise ValueError("unsupported trace codec")
    if hashlib.sha256(raw).hexdigest() != row["payload_sha256"]:
        raise ValueError("trace payload integrity mismatch")
    return json.loads(raw)


def numbers_summary(values):
    values = sorted(values)
    if not values:
        return {"observations": 0}
    return {"observations": len(values), "sum": sum(values),
            "median": statistics.median(values),
            "p95": values[min(len(values) - 1, int(len(values) * .95))],
            "maximum": values[-1]}


def metadata_projection(value, key=""):
    # Only health facts and token counters are retained. Unknown strings and
    # arbitrary error text are deliberately not copied into the report.
    safe_strings = {"name", "component", "status", "provider", "error_code",
                    "exception_type", "last_error", "error", "failure", "failure_code"}
    if isinstance(value, dict):
        return {k: metadata_projection(v, k) for k, v in value.items()}
    if isinstance(value, list):
        return [metadata_projection(v, key) for v in value[:64]]
    if isinstance(value, (int, float, bool)) or value is None:
        return value
    if isinstance(value, str) and key in safe_strings and len(value) <= 160:
        if all(c.isalnum() or c in "._- :" for c in value):
            return value
    return "[omitted]"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--database", type=Path, required=True)
    parser.add_argument("--since", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--focus-run", required=True)
    parser.add_argument("--through-row", type=int, default=9223372036854775807)
    args = parser.parse_args()
    database = args.database.resolve(strict=True)
    connection = sqlite3.connect(database.as_uri() + "?mode=ro", uri=True, timeout=3)
    connection.row_factory = sqlite3.Row
    try:
        connection.execute("PRAGMA query_only=ON")
        connection.execute("BEGIN")
        rows = connection.execute(
            "SELECT * FROM trace_records WHERE occurred_at>=? AND row_number<=? ORDER BY row_number LIMIT 50001",
            (args.since, args.through_row),
        ).fetchall()
        if len(rows) > 50000:
            raise ValueError("audit bound exceeded; narrow the window")
        pending = connection.execute("SELECT COUNT(*) FROM model_result_pending").fetchone()[0]
        gap_columns = [r[1] for r in connection.execute("PRAGMA table_info(trace_record_gaps)")]
        gaps = connection.execute("SELECT COUNT(*) FROM trace_record_gaps").fetchone()[0]
    finally:
        connection.close()
    counts = Counter(r["name"] for r in rows)
    requests, terminals, model_tasks = {}, defaultdict(list), {}
    budgets, health, failures = [], [], []
    for row in rows:
        name = row["name"]
        if not (name.startswith("tool.execution.") or name in {
            "llm.task.completed", "agent.context_budget", "agent.runner_failed",
            "run.diagnostic_required", "agent.same_path_safe_boundary_handoff",
        }):
            continue
        payload = decode(row)
        base = {"row": row["row_number"], "run_id": row["run_id"],
                "at": row["occurred_at"], "name": name}
        if name.startswith("tool.execution."):
            fact = {**base, **{k: payload.get(k) for k in (
                "execution_id", "llm_name", "arguments_hash", "arguments_hash_version",
                "status", "error_code", "result_bytes")}}
            if name == "tool.execution.requested":
                requests[fact["execution_id"]] = fact
            else:
                terminals[fact["execution_id"]].append(fact)
            if payload.get("llm_name") == "beichen_health_check" and name.endswith("succeeded"):
                health.append({**base, "health": metadata_projection(payload.get("output"))})
        elif name == "llm.task.completed":
            key = (payload.get("task_id"), payload.get("attempt"))
            if key in model_tasks:
                raise ValueError("duplicate model task completion; resolve before summing")
            model_tasks[key] = {**base, "task_id": key[0], "attempt": key[1],
                "usage": metadata_projection(payload.get("usage")),
                "timing": {k: v for k, v in (payload.get("timing") or {}).items()
                           if isinstance(v, (int, float))},
                "has_error": payload.get("error") is not None}
        elif name == "agent.context_budget":
            budgets.append({**base, **{k: payload.get(k) for k in (
                "estimated_request_tokens", "input_budget_tokens", "tool_schema_tokens", "tool_call_count")}})
        else:
            failures.append({**base, "facts": metadata_projection(payload)})
    tools = []
    for execution_id, request in requests.items():
        results = terminals.get(execution_id, [])
        terminal = results[0] if len(results) == 1 else None
        duration = (datetime.fromisoformat(terminal["at"]) - datetime.fromisoformat(request["at"])).total_seconds() if terminal else None
        tools.append({**request, "terminal_count": len(results),
                      "status": terminal["status"] if terminal else "unconfirmed",
                      "error_code": terminal["error_code"] if terminal else None,
                      "seconds": duration,
                      "result_bytes": terminal["result_bytes"] if terminal else None})
    repeats = defaultdict(list)
    for fact in tools:
        repeats[(fact["run_id"], fact["llm_name"], fact["arguments_hash"])].append(fact["row"])
    provider_cache, provider_reasoning = [], []
    for model in model_tasks.values():
        provider = (model.get("usage") or {}).get("provider_usage") or {}
        cached = (provider.get("prompt_tokens_details") or {}).get("cached_tokens")
        reasoning = (provider.get("completion_tokens_details") or {}).get("reasoning_tokens")
        if type(cached) is int:
            provider_cache.append(cached)
        if type(reasoning) is int:
            provider_reasoning.append(reasoning)
    result = {
        "scope": "retained trace snapshot; not a proof that unrecorded events never occurred",
        "since": args.since, "first": rows[0]["occurred_at"] if rows else None,
        "last": rows[-1]["occurred_at"] if rows else None,
        "watermark": rows[-1]["row_number"] if rows else None,
        "record_count": len(rows), "event_counts": dict(counts),
        "trace_gap_count_all_time": gaps, "gap_columns": gap_columns,
        "pending_model_result_count_at_snapshot": pending,
        "tool_count": len(tools), "tool_counts": dict(Counter(t["llm_name"] for t in tools)),
        "tool_statuses": dict(Counter(t["status"] for t in tools)),
        "tool_latency_seconds": numbers_summary([t["seconds"] for t in tools if t["seconds"] is not None]),
        "same_run_same_arguments": [{"run_id": k[0], "tool": k[1], "rows": v} for k, v in repeats.items() if len(v) > 1],
        "focus_tools": [t for t in tools if t["run_id"] == args.focus_run],
        "failed_tools": [t for t in tools if t["status"] != "succeeded"],
        "model_task_count": len(model_tasks),
        "provider_cached_input_tokens": numbers_summary(provider_cache),
        "provider_reasoning_output_tokens": numbers_summary(provider_reasoning),
        "model_usage": {k: numbers_summary([m["usage"][k] for m in model_tasks.values()
                        if isinstance(m.get("usage"), dict) and type(m["usage"].get(k)) in (int, float)])
                        for k in ("input_tokens", "output_tokens", "total_tokens")},
        "model_latency_seconds": numbers_summary([m["timing"]["total_seconds"] for m in model_tasks.values() if "total_seconds" in m["timing"]]),
        "schema_tokens": numbers_summary([b["tool_schema_tokens"] for b in budgets if type(b["tool_schema_tokens"]) is int]),
        "focus_models": [m for m in model_tasks.values() if m["run_id"] == args.focus_run],
        "health_checks": health, "run_diagnostics": failures,
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("x", encoding="utf-8") as stream:
        json.dump(result, stream, ensure_ascii=False, indent=2)
    print(json.dumps({k: result[k] for k in ("record_count", "tool_count", "tool_statuses", "model_task_count", "model_usage", "model_latency_seconds", "schema_tokens")}, ensure_ascii=False))


if __name__ == "__main__":
    main()
