"""Audit only this driver's new owner/run through a read-only SQLite adapter.

No prompt bodies, tool arguments, credentials, history text, or raw exceptions
are emitted. Production snapshot decoding restores its own flat v3 references.
"""

from __future__ import annotations

import argparse
from datetime import datetime
import hashlib
import json
from pathlib import Path
import re
import sqlite3
import sys


WORKSPACE = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(WORKSPACE))
MAX_SNAPSHOT_BYTES = 8 * 1024 * 1024
MAX_TOTAL_BYTES = 32 * 1024 * 1024
MAX_SNAPSHOTS = 32
MAX_TRACE_ROWS = 512
KIND = "isolated_live_acceptance_20261104"
MODULE_ORDER = [
    "personality", "framework", "permission", "tool_navigation",
    "memory_context", "task_context", "output_protocol",
]


def require(condition: object, code: str) -> None:
    if not condition:
        raise ValueError("isolated_prompt_audit." + code)


def digest(value: object) -> str:
    if isinstance(value, str):
        value = value.encode("utf-8")
    elif not isinstance(value, bytes):
        value = json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(value).hexdigest()


def safe_id(value: object) -> bool:
    return isinstance(value, str) and re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.:-]{0,159}", value) is not None


def ordinary(path: Path, kind: str) -> Path:
    require(path.exists() and not path.is_symlink(), "ordinary_source_required")
    require(path.resolve() == path.absolute(), "aliased_source_refused")
    require(path.is_file() if kind == "file" else path.is_dir(), "source_type_invalid")
    return path.resolve()


def load_scope(root: Path, request_id: str) -> tuple[dict, dict, Path]:
    root = ordinary(root.absolute(), "directory")
    require(root.is_relative_to(WORKSPACE / ".validation")
            and re.fullmatch(r"beichen-live-20261104-[a-z0-9-]{1,64}", root.name), "new_run_root_required")
    report_path = ordinary(root / "report.json", "file")
    require(report_path.stat().st_size <= 8 * 1024 * 1024, "report_bound_exceeded")
    report = json.loads(report_path.read_text(encoding="utf-8"))
    require(report.get("kind") == KIND and report.get("schema_version") == 1
            and report.get("initial_data_empty") is True, "driver_origin_required")
    require(Path(report["paths"]["root"]).resolve() == root
            and Path(report["paths"]["data"]).resolve() == root / "data", "new_data_root_mismatch")
    identity = report.get("identity", {})
    require(identity.get("session_kind") == "formal_device"
            and re.fullmatch(r"[a-f0-9]{64}", identity.get("person_id", ""))
            and re.fullmatch(r"[a-f0-9]{32}", identity.get("personal_workspace_id", "")), "normal_new_owner_required")
    location = report.get("native_location", {})
    native_data = location.get("data_root")
    require(isinstance(native_data, str) and bool(native_data), "native_data_binding_required")
    try:
        same_data = Path(native_data).samefile(root / "data")
    except OSError:
        same_data = False
    require(same_data, "native_data_binding_required")
    matching = [row for row in report.get("tasks", []) if row.get("request_id") == request_id]
    require(len(matching) == 1 and safe_id(matching[0].get("run_id")), "original_diagnostic_run_required")
    task = matching[0]
    require(datetime.fromisoformat(task["started_at_utc"]) >= datetime.fromisoformat(report["started_at_utc"]), "request_predates_new_driver")
    database = ordinary(root / "data" / "sidecars" / "beichen" / identity["person_id"]
                        / "runtime_state" / "beichen_hub" / "xingshi_graph" / "full_trace.sqlite3", "file")
    require(database.is_relative_to(root / "data"), "trace_outside_new_owner")
    return report, task, database


class ReadOnlySnapshotDatabase:
    """Only the repository's snapshot reads; never start a production database."""

    def __init__(self, connection: sqlite3.Connection, run_id: str, since: datetime, declared_sizes: dict[str, int]):
        self.connection = connection
        self.run_id = run_id
        self.since = since
        self.checked: set[str] = set()
        self.total_bytes = 0
        self.declared_sizes = declared_sizes

    def _check(self, row: sqlite3.Row | None) -> sqlite3.Row | None:
        if row is None:
            return None
        require(row["run_id"] == self.run_id
                and datetime.fromisoformat(row["created_at"]) >= self.since, "snapshot_reference_outside_current_run")
        require(type(row["payload_bytes"]) is int and 0 <= row["payload_bytes"] <= MAX_SNAPSHOT_BYTES
                and len(row["payload"]) <= MAX_SNAPSHOT_BYTES + 256, "snapshot_byte_bound_exceeded")
        require(self.declared_sizes.get(row["payload_sha256"], row["payload_bytes"]) == row["payload_bytes"], "payload_declared_length_conflict")
        self.declared_sizes[row["payload_sha256"]] = row["payload_bytes"]
        if row["snapshot_id"] not in self.checked:
            self.checked.add(row["snapshot_id"])
            self.total_bytes += row["payload_bytes"]
            require(len(self.checked) <= MAX_SNAPSHOTS and self.total_bytes <= MAX_TOTAL_BYTES, "snapshot_total_bound_exceeded")
        return row

    def read_one(self, statement: str, arguments: tuple) -> sqlite3.Row | None:
        require(statement == "SELECT * FROM prompt_snapshots WHERE snapshot_id = ?"
                and len(arguments) == 1, "repository_read_contract_changed")
        return self._check(self.connection.execute(statement, arguments).fetchone())

    def read_all(self, statement: str, arguments: tuple) -> list[sqlite3.Row]:
        require(1 <= len(arguments) <= MAX_SNAPSHOTS
                and statement == "SELECT * FROM prompt_snapshots WHERE snapshot_id IN ("
                + ", ".join("?" for _ in arguments) + ")", "repository_reference_contract_changed")
        return [self._check(row) for row in self.connection.execute(statement, arguments).fetchall()]


def audit(root: Path, request_id: str, expected_input: str | None) -> dict:
    from core.beichen_hub.prompting.modules.framework import FRAMEWORK_PROMPT
    from core.beichen_hub.prompting.modules.permission import PERMISSION_PROMPT
    from core.beichen_hub.xingshi_graph.codec import PayloadCodec
    from core.beichen_hub.xingshi_graph.prompt_snapshot_repository import SQLitePromptSnapshotRepository

    report, task, database = load_scope(root, request_id)
    if expected_input is not None:
        require(isinstance(expected_input, str) and len(expected_input.encode("utf-8")) <= 16_384
                and digest(expected_input) == task["input_sha256"], "synthetic_input_digest_mismatch")
    since = datetime.fromisoformat(task["started_at_utc"])
    declared_sizes: dict[str, int] = {}

    class BoundedCodec(PayloadCodec):
        def decode(self, *, codec, payload, sha256, declared_bytes=None):
            require(sha256 in declared_sizes, "payload_declared_length_missing")
            return super().decode(codec=codec, payload=payload, sha256=sha256, declared_bytes=declared_sizes[sha256])

    codec = BoundedCodec()
    with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True, timeout=3) as connection:
        connection.row_factory = sqlite3.Row
        connection.execute("PRAGMA query_only=ON")
        connection.execute("BEGIN")
        rows = connection.execute(
            "SELECT snapshot_id FROM prompt_snapshots WHERE run_id=? ORDER BY created_at, snapshot_id LIMIT ?",
            (task["run_id"], MAX_SNAPSHOTS + 1),
        ).fetchall()
        require(0 < len(rows) <= MAX_SNAPSHOTS, "original_snapshot_absent_or_bound_exceeded")
        readonly = ReadOnlySnapshotDatabase(connection, task["run_id"], since, declared_sizes)
        repository = SQLitePromptSnapshotRepository(readonly, codec, None)
        snapshots = [repository.get(row["snapshot_id"]) for row in rows]
        trace_rows = connection.execute(
            "SELECT * FROM trace_records WHERE run_id=? AND name IN ('llm.request.submitting', 'llm.task.completed') "
            "ORDER BY row_number LIMIT ?", (task["run_id"], MAX_TRACE_ROWS + 1),
        ).fetchall()
        require(len(trace_rows) <= MAX_TRACE_ROWS, "model_trace_bound_exceeded")
        requests: dict[str, list[dict]] = {}
        completions = []
        seen_tasks = set()
        for row in trace_rows:
            require(row["payload_bytes"] <= 512 * 1024 and len(row["payload"]) <= 512 * 1024 + 256,
                    "model_trace_payload_bound_exceeded")
            declared_sizes[row["payload_sha256"]] = row["payload_bytes"]
            payload = codec.decode(codec=row["payload_codec"], payload=bytes(row["payload"]), sha256=row["payload_sha256"])
            if row["name"] == "llm.request.submitting":
                requests.setdefault(row["invocation_id"], []).append(payload)
            else:
                key = (payload.get("task_id"), payload.get("attempt"))
                require(key not in seen_tasks, "duplicate_model_completion")
                seen_tasks.add(key)
                usage = payload.get("usage") or {}
                completions.append({"invocation_ref_sha256": digest(row["invocation_id"]), "attempt": payload.get("attempt"),
                    "usage": {field: usage.get(field) if type(usage.get(field)) is int and usage[field] >= 0 else None
                              for field in ("input_tokens", "output_tokens", "total_tokens")},
                    "provider_usage_present": isinstance(usage.get("provider_usage"), dict), "has_error": payload.get("error") is not None})
        projections = task.get("native_prompt_projections", [])
        results = []
        for snapshot in snapshots:
            modules = {module.module_id.value: module for module in snapshot.modules}
            messages = [message.model_dump(mode="json") for message in snapshot.messages]
            names = [tool.name for tool in snapshot.capability_catalog.tools]
            submitted = requests.get(str(snapshot.invocation_id), [])
            matching_request = len(submitted) == 1 and all((
                submitted[0].get("message_count") == len(messages),
                submitted[0].get("tool_count") == len(names),
                submitted[0].get("tool_names") == names,
                submitted[0].get("route", {}).get("channel_id") == report.get("configuration", {}).get("channel_id"),
                submitted[0].get("route", {}).get("model_id") == report.get("configuration", {}).get("model_id"),
            ))
            checks = {
                "canonical_module_order": list(modules) == MODULE_ORDER,
                "system_hash_valid": digest(snapshot.system_prompt) == snapshot.system_prompt_hash,
                "messages_hash_valid": digest(messages) == snapshot.messages_hash == snapshot.prompt_bundle_hash,
                "all_module_content_hashes_valid": all(digest(module.rendered_content) == module.content_hash for module in snapshot.modules),
                "framework_matches_source_template": modules.get("framework") is not None and modules["framework"].rendered_content == FRAMEWORK_PROMPT,
                "permission_matches_source_template": modules.get("permission") is not None and modules["permission"].rendered_content == PERMISSION_PROMPT,
                "host_tool_registry_navigation_present": "yichen_current_capabilities" in modules.get("tool_navigation").rendered_content if modules.get("tool_navigation") else False,
                "current_input_in_separate_user_message": any(message.role == "user" and any(
                    part.type == "text" and expected_input in (part.text or "") for part in message.content
                ) for message in snapshot.messages) if expected_input is not None else None,
                "first_message_is_system": snapshot.messages[0].role == "system",
                "no_later_system_message": all(message.role != "system" for message in snapshot.messages[1:]),
                "recorded_llm_request_matches_snapshot_route_messages_and_tools": matching_request,
                "model_binding_matches_configured_channel": snapshot.model_binding is not None
                    and snapshot.model_binding.channel_id == report.get("configuration", {}).get("channel_id")
                    and snapshot.model_binding.model_id == report.get("configuration", {}).get("model_id"),
            }
            compared = []
            for projection in projections:
                if projection.get("snapshot_id") != str(snapshot.snapshot_id):
                    continue
                module = modules.get(projection.get("section"))
                if module is not None:
                    compared.append({"section": projection["section"], "same_snapshot_id": True,
                                     "native_projection_equals_stored_module": projection.get("content_sha256") == digest(module.rendered_content)})
                elif projection.get("section") == "notebook" and snapshot.context is not None:
                    content = "\n\n".join(selected.fragment.content for selected in snapshot.context.selected
                                          if selected.fragment.category == "notebook"
                                          and selected.fragment.provenance == "notebook:v3:frozen"
                                          and selected.fragment.content.startswith("[\u4e3b\u52a8\u7b14\u8bb0]\n"))
                    compared.append({"section": "notebook", "same_snapshot_id": True,
                                     "native_projection_equals_stored_module": projection.get("content_sha256") == digest(content)})
            results.append({"snapshot_id": str(snapshot.snapshot_id), "created_at": snapshot.created_at.isoformat(),
                "invocation_ref_sha256": digest(str(snapshot.invocation_id)), "work_mode_id": snapshot.work_mode_id,
                "system_prompt_sha256": snapshot.system_prompt_hash, "messages_sha256": snapshot.messages_hash,
                "checks": checks, "native_projection_comparisons": compared,
                "modules": [{"module_id": module.module_id.value, "order": module.order,
                    "characters": len(module.rendered_content), "content_sha256": module.content_hash,
                    "source_count": len(module.sources)} for module in snapshot.modules],
                "message_roles": [message.role for message in snapshot.messages], "tool_names": names,
                "tool_schemas_sha256": digest([tool.model_dump(mode="json") for tool in snapshot.capability_catalog.tools]),
                "context_capture_status": snapshot.context_capture_status,
                "context_fragment_count": len(snapshot.context.selected) if snapshot.context is not None else None})
        comparisons = [item for row in results for item in row["native_projection_comparisons"]]
        projection_checks = {
            "three_native_fragments_belong_to_selected_run": len(projections) == 3 and len(comparisons) == 3,
            "all_native_fragments_equal_stored_content": len(comparisons) == 3
                and all(item["native_projection_equals_stored_module"] is True for item in comparisons),
        }
        all_valid = all(all(value is True for value in row["checks"].values()) for row in results) and all(projection_checks.values())
        return {"schema_version": 1, "kind": "isolated_prompt_audit_20261104", "request_id": request_id,
            "status": "structural_injection_verified" if all_valid else "explicit_check_gaps",
            "source": {"database_relative_to_new_root": str(database.relative_to(root.resolve())), "table": "prompt_snapshots",
                "selector": "exact_same_owner_run_from_original_native_diagnostics", "sqlite_mode": "ro", "query_only": True,
                "decoding": "production_snapshot_repository_with_readonly_database_adapter", "payload_integrity_verified": True,
                "private_bodies_exported": False, "source_code": "core/beichen_hub/xingshi_graph/prompt_snapshot_repository.py"},
            "snapshots": results, "native_projection_checks": projection_checks, "model_completions": completions,
            "limits": {"snapshot_count": MAX_SNAPSHOTS, "uncompressed_snapshot_bytes": MAX_TOTAL_BYTES,
                       "model_trace_rows": MAX_TRACE_ROWS},
            "gaps": ["Template consistency and request binding are evidence, not a general judgment of prompt quality.",
                     "Model-visible schemas are derived from the captured catalog and matched to original llm.request.submitting tool names/counts; trace does not persist provider wire bodies."]}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run-root", type=Path, required=True)
    parser.add_argument("--request-id", required=True)
    args = parser.parse_args()
    try:
        require(safe_id(args.request_id) and args.request_id.startswith("conversation-isolated-20261104-"), "own_request_id_required")
        raw = sys.stdin.read(32_769)
        require(len(raw.encode("utf-8")) <= 32_768, "audit_input_bound_exceeded")
        body = json.loads(raw or "{}")
        require(isinstance(body, dict) and set(body) <= {"expected_input"}, "audit_input_fields_invalid")
        result = audit(args.run_root, args.request_id, body.get("expected_input"))
        print(json.dumps(result, ensure_ascii=True))
        return 0
    except Exception as error:
        message = str(error)
        code = message if re.fullmatch(r"isolated_prompt_audit\.[a-z_]+", message) else "isolated_prompt_audit.read_or_contract_failed"
        print(json.dumps({"ok": False, "code": code, "exception_type": type(error).__name__}, ensure_ascii=True))
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
