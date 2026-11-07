#!/usr/bin/env python3
"""Bounded native acceptance for one explicitly named, isolated planning candidate.

Launch the candidate externally, then run:
  python tools/verify/planning-native-e2e.py prepare \
    --data-root build/planning-runtime-20261002/data \
    --state .var/planning-native-20261002/state.json \
    --report .var/planning-native-20261002/prepare.json
After the mainline operator exits and relaunches THAT candidate, run the same
arguments with verify-persistence and a different --report file.

This script does not launch/exit software, switch identities, run models, contact
QQ, perform payments, read databases, or search for an installed application.
All business evidence comes from the real native planning command endpoint.
Protocol unit tests are separate and do not establish candidate acceptance.

The default isolated-bypass mode retains the original planning-* fence. The
explicit normal-auth mode accepts only the R5 synthetic candidate, its approved
seed receipt, and the current native normal identity. It never logs in for you.
"""

from __future__ import annotations

import argparse
import copy
import importlib.util
import json
import os
import re
import sys
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path
from typing import Any


PROJECT_ROOT = Path(__file__).resolve().parents[2]
COMMAND_PATH = "/api/agent/v1/planning/command"
STATUS_PATH = "/api/agent/v1/status"
IDENTITY_PATH = "/api/agent/v1/beichen/runtime-status"
NORMAL_CANDIDATE = "yichen-r5-20261013-a01-native-assets"
NORMAL_CANDIDATES = frozenset({NORMAL_CANDIDATE, "yichen-r5-20261013-a02-native-assets"})
NORMAL_EVIDENCE_ROOT = (".validation", "r5-20261013")
TIME_ZONE = "Etc/UTC"
TEST_RANGE = {
    "start_date": "2096-02-01", "end_date": "2096-04-01", "time_zone": TIME_ZONE,
}
MAX_JSON_BYTES = 4 * 1024 * 1024
MAX_RELEASE_MANIFEST_BYTES = 32 * 1024 * 1024
SAFE_ID = re.compile(r"^[A-Za-z0-9_][A-Za-z0-9_.:-]{0,159}$")
SAFE_ASSERTION = re.compile(r"^[a-z][a-z0-9_.-]{0,159}$")
SAFE_HEX32 = re.compile(r"^[0-9a-f]{32}$")
SAFE_HEX16 = re.compile(r"^[0-9a-f]{16}$")
SAFE_PERSON = re.compile(r"^[0-9a-f]{64}$")
SAFE_SERVER_CODES = {
    "planning.request_invalid", "planning.item_not_found", "planning.revision_conflict",
    "planning.mutation_conflict", "planning.item_kind_mismatch", "planning.item_archived",
    "planning.item_not_archived",
    "planning.reference_not_found", "planning.reference_archived",
    "planning.state_conflict", "planning.cursor_expired", "planning.storage_unavailable",
    "planning.storage_integrity", "planning.effect_uncertain", "planning.scope_mismatch",
    "identity.authentication_required", "remote.request_context_changed",
    "agent.endpoint_invalid", "agent.request_timeout", "agent.connection_failed",
    "agent.transport_failed", "agent.response_invalid", "agent.response_too_large",
    "agent.bridge_rejected", "agent.request_failed", "agent.planning_request_invalid",
    "agent.unauthorized", "desktop.invalid_command_name", "desktop.invalid_command_envelope",
}
READ_COMMANDS = {
    "planning.inspect", "planning.calendar.list", "planning.items.list", "planning.item.get",
    "planning.task.tree.get",
    "planning.operation.get", "planning.local_time.resolve", "planning.recurrence.list",
    "planning.recurrence.preview", "planning.schedule.operation.get",
    "planning.finance.settings.get", "planning.finance.records.list", "planning.finance.get",
    "planning.finance.budgets.list", "planning.finance.projection", "planning.finance.categories",
    "planning.finance.statistics", "planning.finance.operation.get",
}
WRITE_COMMANDS = {
    "planning.event.create", "planning.event.update", "planning.task.create", "planning.task.update",
    "planning.task.complete", "planning.item.delete",
    "planning.archive", "planning.restore", "planning.recurrence.set", "planning.recurrence.state",
    "planning.occurrence.change",
    "planning.finance.settings.update", "planning.finance.record.create",
    "planning.finance.record.update", "planning.finance.archive", "planning.finance.restore",
    "planning.finance.budget.create", "planning.finance.budget.update",
}
SNAPSHOT_KEYS = {
    "planning.item.get": {"item", "task_progress"},
    "planning.task.tree.get": {"root_task_id", "items", "task_progress"},
    "planning.finance.get": {"entity"},
    "planning.finance.settings.get": {"settings"},
    "planning.recurrence.list": {"series", "occurrences", "has_more"},
    "planning.finance.statistics": {"range", "totals", "days"},
    "planning.finance.projection": {"filter", "totals", "days", "categories", "budget_totals", "budget_categories", "budget_periods", "record_count", "budget_count"},
    "planning.finance.categories": {"categories", "has_more"},
    "planning.finance.budgets.list": {"budgets", "next_cursor"},
    "planning.operation.get": {"receipt"},
    "planning.schedule.operation.get": {"receipt"},
    "planning.finance.operation.get": {"receipt"},
}
LIMITATIONS = [
    {"ids": ["C02"], "reason": "The candidate path/profile and bounded empty baseline are checked. These reads do not prove absence of every historical record, identity, credential or log; the clean-package/deployment gate must prove that independently."},
    {"ids": ["B01", "T04", "G05"], "reason": "Owner claims are rejected, but no identity/workspace switch or prepared-tool-ticket test is performed."},
    {"ids": ["R01", "R06"], "reason": "Native stored daily recurrence is tested; the complete recurrence/DST rule matrix belongs to domain tests."},
    {"ids": ["T01", "T02"], "reason": "Same-key replay and stale CAS are real native tests, not concurrent-connection or crash fault injection."},
    {"ids": ["F05", "P03"], "reason": "Separated native totals and bounded queries are tested; network/model non-use is not proven by result values alone."},
    {"ids": ["G01", "G02", "G03", "G04", "A01", "A02", "A03"], "reason": "The native host entry is not the framework tool gateway; no model or protected automatic task is invoked."},
    {"ids": ["C01", "C02", "C03", "C04", "C05", "U01", "U02", "U03", "U04", "U05", "U06", "P01"], "reason": "Packaging, GUI readiness/rendering, subscriptions, graceful exit and human review remain mainline gates. A changed PID only proves the persistence phase used another process."},
    {"ids": ["B04", "B05", "T03"], "reason": "Manual archive/restore/delete and immediate completion/reopen are exercised. There is no clock injection or natural 24-hour auto-archive wait; source/PG fixtures do not replace normal-App maintenance evidence."},
    {"ids": ["T04"], "reason": "Normal-auth identity is checked before each mutation using the existing native current-person endpoint. This is not an atomic identity-selection API; the operator must not switch identities concurrently."},
]


class ContractFailure(RuntimeError):
    def __init__(self, code: str) -> None:
        self.code = code
        super().__init__(code)


def require(condition: bool, code: str) -> None:
    if not condition:
        raise ContractFailure(code)


def positive_int(value: Any, allow_zero: bool = False) -> bool:
    return isinstance(value, int) and not isinstance(value, bool) and value >= (0 if allow_zero else 1)




def phase_state_mode(phase: str) -> str:
    return {
        "prepare": "persistence", "verify-persistence": "persistence",
    }[phase]


def safe_code(value: Any) -> str:
    return value if isinstance(value, str) and value in SAFE_SERVER_CODES else "planning_native.server_error_unclassified"


def safe_diagnostic(error: BaseException) -> dict[str, Any]:
    exception_type = type(error).__name__
    if exception_type not in {"ContractFailure", "BridgeRequestError", "RuntimeError", "ValueError", "KeyError", "TypeError", "OSError", "FileExistsError", "FileNotFoundError", "PermissionError", "JSONDecodeError", "UnicodeDecodeError"}:
        exception_type = "OtherError"
    raw = getattr(error, "diagnostic", None)
    if not isinstance(raw, dict):
        return {"exception_type": exception_type}
    result = {"exception_type": exception_type}
    if raw.get("stage") in {"connect", "send", "receive", "decode", "server_rejection"}:
        result["stage"] = raw["stage"]
    for key in ("elapsed_ms", "socket_timeout_ms", "response_bytes_received", "http_status_code", "errno", "winerror"):
        value = raw.get(key)
        if isinstance(value, int) and not isinstance(value, bool):
            result[key] = value
    return result


def safe_evidence(values: dict[str, Any]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in values.items():
        if isinstance(value, (int, bool)) or value is None:
            result[key] = value
        elif key == "error_code":
            result[key] = safe_code(value)
        elif key == "mutation_id" and isinstance(value, str) and value.startswith("pn_") and SAFE_ID.fullmatch(value):
            result[key] = value
        elif key == "field" and isinstance(value, str) and SAFE_ASSERTION.fullmatch(value):
            result[key] = value
        elif key == "currencies" and isinstance(value, list):
            result[key] = [entry for entry in value if isinstance(entry, str) and re.fullmatch(r"[A-Z]{3}", entry)]
        else:
            result[key] = None
    return result


def reject_sensitive_keys(value: Any) -> None:
    if isinstance(value, dict):
        for key, child in value.items():
            require(key.lower() not in {"key", "token", "bearer_token", "access_token", "refresh_token", "api_key", "private_key", "password", "secret", "passphrase"}, "planning_native.response_sensitive_field")
            reject_sensitive_keys(child)
    elif isinstance(value, list):
        for child in value:
            reject_sensitive_keys(child)


def read_json(path: Path, *, maximum: int = MAX_JSON_BYTES) -> dict[str, Any]:
    require(path.is_file() and path.stat().st_size <= maximum, "planning_native.json_file_invalid")
    try:
        value = json.loads(path.read_text(encoding="utf-8-sig"))
    except (OSError, UnicodeError, json.JSONDecodeError) as error:
        raise ContractFailure("planning_native.json_file_invalid") from error
    require(isinstance(value, dict), "planning_native.json_object_required")
    return value


def is_link(path: Path) -> bool:
    return path.is_symlink() or (hasattr(path, "is_junction") and path.is_junction())


def normalized_path(path: Path) -> str:
    return os.path.normcase(os.path.abspath(path))


def same_directory_identity(actual: Path, expected: Path) -> bool:
    # Rust canonical Windows paths may use \\?\; compare filesystem identity, not spelling.
    try:
        return actual.is_dir() and expected.is_dir() and expected.samefile(actual)
    except (OSError, ValueError):
        return False


def require_candidate(
    data_root: Path, project_root: Path = PROJECT_ROOT, *,
    authentication_mode: str = "isolated-bypass", approval: dict[str, Any] | None = None,
) -> tuple[Path, Path]:
    # Check the lexical destination before reading any candidate metadata.
    root = Path(os.path.abspath(data_root))
    build = Path(os.path.abspath(project_root / "build"))
    candidate = root.parent
    require(
        root.name == "data" and normalized_path(candidate.parent) == normalized_path(build)
        and (
            authentication_mode == "isolated-bypass"
            and re.fullmatch(r"planning-[A-Za-z0-9_.-]+", candidate.name) is not None
            or authentication_mode == "normal-auth" and candidate.name in NORMAL_CANDIDATES
        ),
        "planning_native.candidate_path_forbidden",
    )
    for path in (build, candidate, root):
        require(path.is_dir() and not is_link(path), "planning_native.candidate_link_or_missing")
    require(normalized_path(root.resolve()) == normalized_path(root), "planning_native.candidate_path_redirected")
    manifest_path = candidate / "yichen-release-manifest.json"
    if authentication_mode == "isolated-bypass":
        marker = candidate / "LOCAL-TEST.txt"
        require(not is_link(manifest_path) and marker.is_file() and not is_link(marker), "planning_native.local_test_marker_missing")
    else:
        require(not is_link(manifest_path), "planning_native.candidate_manifest_redirected")
    manifest = read_json(manifest_path, maximum=MAX_RELEASE_MANIFEST_BYTES)
    if authentication_mode == "isolated-bypass":
        require(
            manifest.get("distribution") == "portable-test-candidate"
            and manifest.get("temporary_auth_bypass_capable") is True,
            "planning_native.candidate_profile_forbidden",
        )
    else:
        require(
            isinstance(approval, dict) and approval.get("authentication_mode") == "normal-auth"
            and isinstance(approval.get("data_root"), str)
            and same_directory_identity(Path(approval["data_root"]), root),
            "planning_native.normal_auth_approval_required",
        )
        require(
            manifest.get("distribution") == "portable-test-candidate"
            and manifest.get("package_profile") == "test"
            and manifest.get("temporary_auth_bypass_capable") is False
            and manifest.get("executable") == "yichen.exe" and manifest.get("data_directory") == "data",
            "planning_native.candidate_profile_forbidden",
        )
    endpoint = root / "system" / "agent-bridge" / "endpoint.json"
    for path in (endpoint.parent.parent, endpoint.parent, endpoint):
        require(path.exists() and not is_link(path), "planning_native.endpoint_link_or_missing")
    require(normalized_path(endpoint.resolve()) == normalized_path(endpoint), "planning_native.endpoint_path_redirected")
    require(endpoint.is_file() and endpoint.stat().st_size <= MAX_JSON_BYTES, "planning_native.endpoint_file_invalid")
    return root, endpoint


def require_evidence_path(path: Path, project_root: Path = PROJECT_ROOT) -> Path:
    root = Path(os.path.abspath(project_root))
    destination = Path(os.path.abspath(path))
    try:
        relative = destination.relative_to(root)
    except ValueError as error:
        raise ContractFailure("planning_native.evidence_path_forbidden") from error
    require(
        len(relative.parts) >= 2 and relative.parts[0] in {".var", ".tmp"}
        or len(relative.parts) >= 3 and relative.parts[:2] == NORMAL_EVIDENCE_ROOT,
        "planning_native.evidence_path_forbidden",
    )
    require(destination.suffix == ".json", "planning_native.evidence_json_required")
    current = root
    for part in relative.parts:
        current /= part
        require(not is_link(current), "planning_native.evidence_path_redirected")
    require(normalized_path(destination.resolve()) == normalized_path(destination), "planning_native.evidence_path_redirected")
    return destination


def require_normal_auth_approval(
    marker_path: Path, data_root: Path, project_root: Path = PROJECT_ROOT,
) -> dict[str, Any]:
    requested = Path(os.path.abspath(data_root))
    require(requested.parent.name in NORMAL_CANDIDATES, "planning_native.candidate_path_forbidden")
    expected = Path(os.path.abspath(project_root / "build" / requested.parent.name / "data"))
    require(normalized_path(data_root) == normalized_path(expected), "planning_native.candidate_path_forbidden")
    marker_path = require_evidence_path(marker_path, project_root)
    require(marker_path.relative_to(Path(os.path.abspath(project_root))).parts[:2] == NORMAL_EVIDENCE_ROOT,
            "planning_native.normal_auth_marker_path_forbidden")
    marker = read_json(marker_path)
    reject_sensitive_keys(marker)
    require(set(marker) == {"schema_version", "purpose", "user_approved", "synthetic_identity", "data_root", "person_id", "seed_receipt"}
            and marker.get("schema_version") == 1 and not isinstance(marker.get("schema_version"), bool)
            and marker.get("purpose") == "planning_native_normal_auth"
            and marker.get("user_approved") is True and marker.get("synthetic_identity") is True,
            "planning_native.normal_auth_approval_invalid")
    require(isinstance(marker.get("person_id"), str) and SAFE_PERSON.fullmatch(marker["person_id"]) is not None,
            "planning_native.normal_auth_person_invalid")
    require(isinstance(marker.get("data_root"), str) and same_directory_identity(Path(marker["data_root"]), expected),
            "planning_native.normal_auth_data_root_mismatch")
    require(isinstance(marker.get("seed_receipt"), str) and Path(marker["seed_receipt"]).is_absolute(),
            "planning_native.normal_auth_seed_path_invalid")
    seed_path = require_evidence_path(Path(marker["seed_receipt"]), project_root)
    require(seed_path.relative_to(Path(os.path.abspath(project_root))).parts[:2] == NORMAL_EVIDENCE_ROOT
            and seed_path.name == "identity-seed.json" and seed_path != marker_path,
            "planning_native.normal_auth_seed_path_invalid")
    seed = read_json(seed_path)
    reject_sensitive_keys(seed)
    require(seed.get("schema_version") == 1 and not isinstance(seed.get("schema_version"), bool)
            and seed.get("auth_mode") == "normal" and seed.get("synthetic_identity") is True
            and seed.get("person_id") == marker["person_id"]
            and isinstance(seed.get("data_root"), str) and same_directory_identity(Path(seed["data_root"]), expected),
            "planning_native.normal_auth_seed_mismatch")
    return {"authentication_mode": "normal-auth", "data_root": str(expected), "person_id": marker["person_id"],
            "approval_marker": str(marker_path), "seed_receipt": str(seed_path)}


def write_json(path: Path, value: dict[str, Any], *, exclusive: bool = False) -> None:
    require_evidence_path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    if exclusive:
        with path.open("x", encoding="utf-8", newline="\n") as stream:
            json.dump(value, stream, ensure_ascii=True, indent=2)
            stream.write("\n")
        return
    temporary = path.with_name(path.name + ".writing.json")
    require_evidence_path(temporary)
    require(not temporary.exists(), "planning_native.evidence_write_already_pending")
    with temporary.open("x", encoding="utf-8", newline="\n") as stream:
        json.dump(value, stream, ensure_ascii=True, indent=2)
        stream.write("\n")
    os.replace(temporary, path)


def load_bridge() -> Any:
    path = PROJECT_ROOT / "core" / "beichen_hub" / "tools" / "agent_control" / "bridge_client.py"
    spec = importlib.util.spec_from_file_location("planning_native_bridge_client", path)
    require(spec is not None and spec.loader is not None, "planning_native.bridge_client_unavailable")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    require(callable(getattr(module, "_read_endpoint", None)) and callable(getattr(module, "_request", None)), "planning_native.bridge_interface_unavailable")
    return module


def command_envelope(command: str, payload: dict[str, Any]) -> dict[str, Any]:
    require(command in READ_COMMANDS | WRITE_COMMANDS, "planning_native.command_forbidden")
    require(isinstance(payload, dict), "planning_native.payload_object_required")
    return {
        "protocol_version": {"major": 0, "minor": 1},
        "trace": {"trace_id": uuid.uuid4().hex, "span_id": uuid.uuid4().hex[:16]},
        "command_id": "cmd_" + uuid.uuid4().hex,
        "command": command,
        "payload": copy.deepcopy(payload),
    }


def unwrap_response(outer: Any, request: dict[str, Any]) -> dict[str, Any]:
    require(isinstance(outer, dict) and outer.get("ok") is True and "data" in outer and "result" not in outer and "error" not in outer, "planning_native.http_wrapper_invalid")
    response = outer["data"]
    require(isinstance(response, dict), "planning_native.response_envelope_invalid")
    version = response.get("protocol_version")
    require(isinstance(version, dict) and set(version) == {"major", "minor"} and positive_int(version.get("major"), True) and positive_int(version.get("minor")) and version == {"major": 0, "minor": 1}, "planning_native.response_version_mismatch")
    require(response.get("command_id") == request["command_id"], "planning_native.response_command_mismatch")
    trace = response.get("trace")
    require(isinstance(trace, dict) and isinstance(trace.get("trace_id"), str) and isinstance(trace.get("span_id"), str), "planning_native.response_trace_invalid")
    require(
        SAFE_HEX32.fullmatch(trace["trace_id"]) is not None and trace["trace_id"] != "0" * 32
        and SAFE_HEX16.fullmatch(trace["span_id"]) is not None and trace["span_id"] != "0" * 16,
        "planning_native.response_trace_invalid",
    )
    require(trace["trace_id"] == request["trace"]["trace_id"] and trace.get("parent_span_id") == request["trace"]["span_id"], "planning_native.response_trace_mismatch")
    outcome = response.get("outcome")
    require(isinstance(outcome, dict), "planning_native.response_outcome_invalid")
    if outcome.get("status") == "succeeded":
        require(set(outcome) == {"status", "data"} and isinstance(outcome["data"], dict), "planning_native.response_data_invalid")
    elif outcome.get("status") == "failed":
        require(set(outcome) == {"status", "error"} and isinstance(outcome["error"], dict), "planning_native.response_error_invalid")
        error = outcome["error"]
        require(error.get("trace_id") == trace["trace_id"], "planning_native.error_trace_mismatch")
        require(isinstance(error.get("code"), str) and re.fullmatch(r"[a-z][a-z0-9_.-]{1,127}", error["code"]) is not None, "planning_native.error_code_invalid")
        require(error.get("category") in {"validation", "authentication", "authorization", "not_found", "conflict", "rate_limited", "temporarily_unavailable", "dependency_unavailable", "integrity", "internal"} and error.get("retryability") in {"never", "manual", "automatic", "after_condition"} and error.get("severity") in {"info", "warning", "error", "fatal"} and isinstance(error.get("message_key"), str), "planning_native.error_envelope_invalid")
        require(error.get("current_revision") is None or positive_int(error["current_revision"], True), "planning_native.error_revision_invalid")
        fields = error.get("field_errors", [])
        require(isinstance(fields, list) and len(fields) <= 16 and all(isinstance(field, dict) and isinstance(field.get("path"), str) and bool(field["path"]) and isinstance(field.get("code"), str) and isinstance(field.get("message_key"), str) for field in fields), "planning_native.error_fields_invalid")
    else:
        raise ContractFailure("planning_native.response_outcome_invalid")
    return outcome


class NativeClient:
    def __init__(self, bridge: Any, endpoint_file: Path, requests: list[dict[str, Any]], *, read_only: bool = False) -> None:
        self.bridge = bridge
        try:
            self.endpoint = bridge._read_endpoint(endpoint_file)
        except Exception as error:
            raise ContractFailure("planning_native.endpoint_invalid") from error
        self.requests = requests
        self.read_only = read_only
        self.identity_binding: dict[str, Any] | None = None

    def status(self) -> dict[str, Any]:
        return self.public_read(STATUS_PATH, "agent.status")

    def public_read(self, path: str, operation: str) -> dict[str, Any]:
        require((path, operation) in {(STATUS_PATH, "agent.status"), (IDENTITY_PATH, "beichen.runtime_status")},
                "planning_native.public_read_forbidden")
        evidence: dict[str, Any] = {"operation": operation}
        self.requests.append(evidence)
        try:
            outer = self.bridge._request(self.endpoint, "GET", path)
        except Exception as error:
            evidence.update(status="transport_failed", error_code=safe_code(str(error)), diagnostic=safe_diagnostic(error))
            raise ContractFailure(safe_code(str(error))) from error
        require(isinstance(outer, dict) and outer.get("ok") is True and isinstance(outer.get("data"), dict) and "result" not in outer and "error" not in outer, "planning_native.status_invalid")
        reject_sensitive_keys(outer["data"])
        evidence["status"] = "succeeded"
        return outer["data"]

    def require_current_identity(self) -> dict[str, Any]:
        require(self.identity_binding is not None, "planning_native.normal_auth_approval_required")
        identity = self.public_read(IDENTITY_PATH, "beichen.runtime_status")
        require(identity.get("person_id") == self.identity_binding["person_id"]
                and positive_int(identity.get("identity_epoch"))
                and identity.get("phase") == "normal_ready" and identity.get("worker_mode") == "normal",
                "planning_native.normal_auth_native_identity_mismatch")
        return {key: identity[key] for key in ("person_id", "identity_epoch", "phase", "worker_mode")}

    def bind_normal_identity(self, approval: dict[str, Any], status: dict[str, Any]) -> dict[str, Any]:
        require(positive_int(self.endpoint.get("pid")) and self.endpoint["pid"] == status.get("pid"),
                "planning_native.endpoint_pid_mismatch")
        self.identity_binding = approval
        return self.require_current_identity()

    def call(self, command: str, payload: dict[str, Any], *, expected_error: str | None = None) -> dict[str, Any]:
        require(not self.read_only or command in READ_COMMANDS, "planning_native.persistence_write_forbidden")
        request = command_envelope(command, payload)
        if self.identity_binding is not None and command in WRITE_COMMANDS:
            self.require_current_identity()
        require(len(json.dumps(request).encode("utf-8")) <= 65_536, "planning_native.request_too_large")
        evidence = {
            "operation": command, "command_id": request["command_id"],
            "trace_id": request["trace"]["trace_id"],
        }
        self.requests.append(evidence)
        started = time.monotonic()
        try:
            outer = self.bridge._request(self.endpoint, "POST", COMMAND_PATH, request)
        except Exception as error:
            evidence.update(status="transport_failed", error_code=safe_code(str(error)), diagnostic=safe_diagnostic(error))
            raise ContractFailure(safe_code(str(error))) from error
        finally:
            evidence["elapsed_ms"] = round((time.monotonic() - started) * 1000)
        outcome = unwrap_response(outer, request)
        evidence["status"] = outcome["status"]
        if outcome["status"] == "failed":
            evidence["error_code"] = safe_code(outcome["error"].get("code"))
            require(expected_error is not None and outcome["error"]["code"] == expected_error, evidence["error_code"])
            return outcome["error"]
        require(expected_error is None, "planning_native.expected_rejection_missing")
        reject_sensitive_keys(outcome["data"])
        return outcome["data"]


def precondition(entity: dict[str, Any], target_type: str = "planning.item") -> dict[str, Any]:
    id_key = {"planning.item": "item_id", "planning.finance.record": "record_id", "planning.finance.budget": "budget_id"}[target_type]
    require(isinstance(entity.get(id_key), str) and SAFE_ID.fullmatch(entity[id_key]) is not None and positive_int(entity.get("revision")), "planning_native.entity_revision_invalid")
    return {"target_type": target_type, "target_id": entity[id_key], "expected_revision": entity["revision"]}


def operation_get(command: str) -> str:
    if command.startswith("planning.finance."):
        return "planning.finance.operation.get"
    if command.startswith(("planning.recurrence.", "planning.occurrence.")):
        return "planning.schedule.operation.get"
    return "planning.operation.get"


class Acceptance:
    def __init__(self, client: NativeClient, state_path: Path, state: dict[str, Any], report: dict[str, Any]) -> None:
        self.client = client
        self.state_path = state_path
        self.state = state
        self.report = report
        self.items: set[str] = set()
        self.finance: set[tuple[str, str]] = set()

    def check(self, condition: bool, name: str, ids: list[str], **evidence: Any) -> None:
        require(SAFE_ASSERTION.fullmatch(name) is not None, "planning_native.assertion_name_invalid")
        self.report["assertions"].append({"assertion": name, "acceptance_ids": ids, "status": "pass" if condition else "fail", "evidence": safe_evidence(evidence)})
        require(condition, "planning_native.assertion_failed." + name)

    def checkpoint(self) -> None:
        write_json(self.state_path, self.state)

    def mutation(self, name: str) -> str:
        require(SAFE_ASSERTION.fullmatch(name) is not None, "planning_native.mutation_name_invalid")
        return "pn_" + self.state["run_id"] + "_" + name.replace(".", "_")

    def write(self, command: str, payload: dict[str, Any], name: str, ids: list[str]) -> dict[str, Any]:
        request = {"mutation_id": self.mutation(name), **payload}
        self.state["attempts"].append({"command": command, "payload": request, "status": "sending"})
        self.checkpoint()
        try:
            result = self.client.call(command, request)
            receipt = result.get("receipt")
            self.check(isinstance(receipt, dict) and result.get("replayed") is False, name + ".committed", ids)
            self.check(receipt.get("mutation_id") == request["mutation_id"] and positive_int(receipt.get("change_cursor")) and positive_int(receipt.get("committed_at_unix_ms")), name + ".receipt", ids, mutation_id=request["mutation_id"], change_cursor=receipt.get("change_cursor"))
        except ContractFailure:
            # Unknown effects get one read-only recovery query, never a new key or retry.
            self.state["attempts"][-1]["status"] = "failed_or_uncertain"
            try:
                lookup = self.client.call(operation_get(command), {"mutation_id": request["mutation_id"]})
                recovered = lookup.get("receipt")
                self.state["attempts"][-1]["recovery_receipt"] = recovered
                self.report["recovery"] = {"mutation_id": request["mutation_id"], "operation": operation_get(command), "receipt_found": isinstance(recovered, dict)}
            except ContractFailure:
                self.report["recovery"] = {"mutation_id": request["mutation_id"], "operation": operation_get(command), "receipt_found": None}
            self.checkpoint()
            raise
        self.state["attempts"][-1]["status"] = "committed"
        self.state["receipts"].append({"command": operation_get(command), "mutation_id": request["mutation_id"], "receipt": receipt})
        self.track(receipt)
        self.checkpoint()
        return receipt

    def track(self, receipt: dict[str, Any]) -> None:
        if isinstance(receipt.get("item"), dict):
            self.items.add(receipt["item"]["item_id"])
        for kind, key in (("record", "record_id"), ("budget", "budget_id")):
            if isinstance(receipt.get(kind), dict):
                self.finance.add((kind, receipt[kind][key]))

    def reject(self, command: str, payload: dict[str, Any], name: str, code: str, ids: list[str], *, current_revision: int | None = None, field: str | None = None) -> None:
        request = {"mutation_id": self.mutation(name), **payload}
        self.state["attempts"].append({"command": command, "payload": request, "status": "expected_rejection"})
        self.checkpoint()
        error = self.client.call(command, request, expected_error=code)
        self.check(error.get("code") == code, name + ".rejected", ids, error_code=code)
        if current_revision is not None:
            self.check(error.get("current_revision") == current_revision, name + ".current_revision", ids, current_revision=error.get("current_revision"))
        if field is not None:
            fields = error.get("field_errors", [])
            self.check(isinstance(fields, list) and any(isinstance(value, dict) and value.get("path") == field for value in fields), name + ".field_path", ids, field=field)
        # Reusing a successful mutation with changed parameters must leave its old receipt intact.
        if not any(value["mutation_id"] == request["mutation_id"] for value in self.state["receipts"]):
            lookup = self.client.call(operation_get(command), {"mutation_id": request["mutation_id"]})
            self.check(lookup.get("receipt") is None, name + ".no_receipt", ids)

    def replay(self, command: str, name: str, ids: list[str]) -> dict[str, Any]:
        mutation_id = self.mutation(name)
        attempt = next(value for value in self.state["attempts"] if value["payload"]["mutation_id"] == mutation_id and value["status"] == "committed")
        receipt = next(value["receipt"] for value in self.state["receipts"] if value["mutation_id"] == mutation_id)
        result = self.client.call(command, attempt["payload"])
        self.check(result.get("replayed") is True and result.get("receipt") == receipt, name + ".same_key_replay", ids, mutation_id=mutation_id)
        return result["receipt"]

    def get_item(self, entity: dict[str, Any]) -> dict[str, Any]:
        return self.client.call("planning.item.get", {"item_id": entity["item_id"]})["item"]

    def get_finance(self, kind: str, entity: dict[str, Any]) -> dict[str, Any]:
        result = self.client.call("planning.finance.get", {"kind": kind, "entity_id": entity[kind + "_id"]})
        self.check(result["entity"].get("kind") == kind, "finance.get." + kind, ["F03"])
        return result["entity"]["value"]

    def item_write(self, command: str, payload: dict[str, Any], name: str, ids: list[str]) -> dict[str, Any]:
        return self.write(command, payload, name, ids)["item"]

    def task_update(self, task: dict[str, Any], name: str, **changes: Any) -> dict[str, Any]:
        payload = {key: task[key] for key in ("title", "body", "notes", "parent_task_id", "task_date")}
        payload.update(changes)
        return self.item_write("planning.task.update", {"precondition": precondition(task), **payload}, name, ["B04", "B07"])

    def record_update(self, record: dict[str, Any], name: str, **changes: Any) -> dict[str, Any]:
        payload = {key: record[key] for key in ("money", "manual_conversion", "date", "direction", "title", "notes", "category")}
        payload.update(changes)
        return self.write("planning.finance.record.update", {"precondition": precondition(record, "planning.finance.record"), **payload}, name, ["F03", "F06"])["record"]

    def resolved_time(self, value: str) -> int:
        result = self.client.call("planning.local_time.resolve", {"local_date_time": value, "time_zone": TIME_ZONE})
        self.check(result.get("status") == "unique" and positive_int(result.get("candidate", {}).get("unix_ms")), "time.resolve." + value[-5:].replace(":", "_"), ["B06"])
        return result["candidate"]["unix_ms"]


    def baseline(self) -> None:
        listing = self.client.call("planning.items.list", {"page": {"limit": 100}, "filters": {"archive": "all"}})
        self.check(listing.get("items") == [] and listing.get("next_cursor") is None, "baseline.items_empty", ["C02"])
        repeats = self.client.call("planning.recurrence.list", {"range": TEST_RANGE, "limit": 100})
        self.check(repeats.get("series") == [] and repeats.get("occurrences") == [] and repeats.get("has_more") is False, "baseline.schedule_empty", ["C02"])
        settings = self.client.call("planning.finance.settings.get", {})["settings"]
        self.check(settings.get("revision") == 0 and settings.get("default_currency") == "CNY", "baseline.finance_defaults", ["F01", "C02"])
        for command, key, payload in (
            ("planning.finance.records.list", "records", {"range": TEST_RANGE}),
            ("planning.finance.budgets.list", "budgets", {"range": TEST_RANGE}),
        ):
            result = self.client.call(command, {**payload, "page": {"limit": 100}, "archive": "all"})
            self.check(result.get(key) == [] and result.get("next_cursor") is None, "baseline." + key + "_bounded_empty", ["C02"])
        self.state["baseline_settings"] = settings
        self.checkpoint()

    def basic(self) -> None:
        notes = "native planning complete notes " + "preserve-full-body " * 35
        body = "native task body " + "preserve-full-content " * 35
        all_day = {"kind": "all_day", "start_date": "2096-02-27", "end_date": "2096-03-02"}
        event = self.item_write("planning.event.create", {"title": "Native multi-day event", "notes": notes, "schedule": all_day}, "event.create", ["B03", "B06", "B07", "T01"])
        self.replay("planning.event.create", "event.create", ["T01"])
        self.reject("planning.event.create", {"title": "Changed parameters", "schedule": all_day}, "event.create", "planning.mutation_conflict", ["T01"])
        for field in ("owner_id", "owner_person_id", "workspace_id", "actor_id", "native_principal_id", "actor_external_id"):
            self.reject("planning.event.create", {"title": "Rejected owner claim", "schedule": all_day, field: "forged-scope"}, "owner." + field, "planning.request_invalid", ["B01", "T04", "G05"], field=field)
        self.reject("planning.event.create", {"title": "Rejected unknown field", "schedule": all_day, "unexpected_field": True}, "unknown.field", "planning.request_invalid", ["B01"])
        self.reject("planning.event.create", {"title": "Rejected end", "schedule": {"kind": "all_day", "start_date": "2096-02-27", "end_date": "2096-02-27"}}, "invalid.schedule", "planning.request_invalid", ["B01", "B03"], field="schedule")
        self.check(self.get_item(event) == event and event["notes"] == notes, "event.full_readback", ["B03", "B07"])
        time_09 = self.resolved_time("2096-02-27T09:00")
        time_10 = self.resolved_time("2096-02-27T10:00")
        schedule = {"kind": "timed", "start_unix_ms": time_09, "end_unix_ms": time_10, "time_zone": TIME_ZONE}
        event = self.item_write("planning.event.update", {"precondition": precondition(event), "title": "Native timed event", "notes": notes, "schedule": schedule}, "event.update", ["B03", "B07"])
        stale = precondition(event)
        stale["expected_revision"] -= 1
        self.reject("planning.event.update", {"precondition": stale, "title": "CAS must not overwrite", "notes": "", "schedule": schedule}, "event.stale", "planning.revision_conflict", ["T02"], current_revision=event["revision"])
        self.check(self.get_item(event) == event, "event.cas_no_overwrite", ["T02"])
        event = self.item_write("planning.archive", {"precondition": precondition(event)}, "event.archive", ["B03"])
        self.check(positive_int(event.get("archived_at_unix_ms")), "event.archive_fact", ["B03"])
        event = self.item_write("planning.restore", {"precondition": precondition(event)}, "event.restore", ["B03"])
        self.check(event.get("archived_at_unix_ms") is None and event["notes"] == notes, "event.restore_fact", ["B03", "B07"])
        boundary = self.item_write("planning.event.create", {"title": "Native half-open boundary", "schedule": {"kind": "all_day", "start_date": TEST_RANGE["end_date"], "end_date": "2096-04-02"}}, "event.boundary", ["B06"])

        root = self.item_write("planning.task.create", {"title": "Native root task", "body": body, "notes": notes}, "task.root", ["B04", "B05", "B07"])
        self.check(root["task_date"] is None and root["parent_task_id"] is None and root["schedule"] is None and root["task_status"] == "todo", "task.undated_root", ["B04"])
        child = self.item_write("planning.task.create", {"title": "Native dated child", "body": body, "notes": notes, "parent_task_id": root["item_id"], "task_date": "2096-03-05"}, "task.child", ["B04", "B05"])
        first = self.item_write("planning.task.create", {"title": "Native first leaf", "parent_task_id": child["item_id"]}, "task.first_leaf", ["B05"])
        second = self.item_write("planning.task.create", {"title": "Native second leaf", "parent_task_id": child["item_id"], "task_date": "2096-03-06"}, "task.second_leaf", ["B05"])
        root_view = self.client.call("planning.item.get", {"item_id": root["item_id"]})
        root = root_view["item"]
        self.check(root["task_has_children"] and root_view["task_progress"] == {"task_id": root["item_id"], "total_leaf_tasks": 2, "completed_leaf_tasks": 0}, "task.progress_counts_only_leaves", ["B05"])
        self.reject("planning.task.complete", {"precondition": precondition(root), "completed": True}, "task.parent_not_directly_checkable", "planning.state_conflict", ["B05"])

        first = self.item_write("planning.task.complete", {"precondition": precondition(first), "completed": True}, "task.first_complete", ["B04", "B05"])
        progress = self.client.call("planning.item.get", {"item_id": root["item_id"]})
        self.check(first["task_status"] == "completed" and progress["item"]["task_status"] == "in_progress" and progress["task_progress"]["total_leaf_tasks"] == 2 and progress["task_progress"]["completed_leaf_tasks"] == 1, "task.leaf_completion_derives_parent_progress", ["B04", "B05"])
        old_first_revision = first["revision"]
        first = self.item_write("planning.task.complete", {"precondition": precondition(first), "completed": False}, "task.first_reopen", ["B04", "B05"])
        self.check(first["completed_at_unix_ms"] is None and first["task_status"] == "todo", "task.reopen_fact", ["B04"])
        stale_first = precondition(first)
        stale_first["expected_revision"] = old_first_revision
        self.reject("planning.task.update", {"precondition": stale_first, "title": "CAS must not overwrite", "body": "", "notes": "", "parent_task_id": child["item_id"], "task_date": None}, "task.stale", "planning.revision_conflict", ["T02"], current_revision=first["revision"])

        child = self.task_update(self.get_item(child), "task.change_date", task_date="2096-03-07")
        self.check(child["task_date"] == "2096-03-07" and self.get_item(first)["task_date"] is None and child["schedule"] is None and not any(key in child for key in ("plan_id", "deadline_date", "estimated_minutes")), "task.date_not_inherited_or_scheduled", ["B04", "B05"])
        root = self.get_item(root)
        self.reject("planning.task.update", {"precondition": precondition(root), "title": root["title"], "body": root["body"], "notes": root["notes"], "parent_task_id": first["item_id"], "task_date": None}, "task.cycle_rejected", "planning.request_invalid", ["B05"])
        second = self.task_update(second, "task.reparent_leaf", parent_task_id=root["item_id"])
        self.check(self.get_item(child)["parent_task_id"] == root["item_id"] and second["parent_task_id"] == root["item_id"], "task.reparent_preserves_remaining_tree", ["B05"])

        child = self.item_write("planning.archive", {"precondition": precondition(child)}, "task.archive_branch", ["B04", "B05"])
        archived_first = self.get_item(first)
        self.check(archived_first["effectively_archived"] and archived_first["archived_at_unix_ms"] is None and not self.get_item(second)["effectively_archived"], "task.archive_is_inherited_without_rewriting_child", ["B05"])
        child = self.item_write("planning.restore", {"precondition": precondition(child)}, "task.restore_branch", ["B04", "B05"])
        self.check(child["notes"] == notes and child["task_date"] == "2096-03-07" and not self.get_item(first)["effectively_archived"], "task.restore_full_tree_metadata", ["B04", "B07"])

        calendar = self.client.call("planning.calendar.list", {"range": TEST_RANGE, "page": {"limit": 100}})
        by_id = {item["item_id"]: item for item in calendar["items"]}
        self.check(event["item_id"] in by_id and child["item_id"] in by_id and second["item_id"] in by_id and root["item_id"] not in by_id and first["item_id"] not in by_id and boundary["item_id"] not in by_id and calendar.get("next_cursor") is None, "calendar.maps_only_dated_tasks_and_event_half_open_range", ["B04", "B06", "P03"])
        self.check("notes" not in by_id[event["item_id"]] and len(by_id[event["item_id"]]["notes_preview"]) < len(notes) and self.get_item(event)["notes"] == notes, "calendar.summary_not_full_body", ["B07"])
        roots = self.client.call("planning.items.list", {"page": {"limit": 100}, "filters": {"kinds": ["task"], "archive": "active", "roots_only": True}})
        self.check([value["item_id"] for value in roots["items"]] == [root["item_id"]] and roots.get("next_cursor") is None, "task.list_root_filter", ["B05"])
        tree = self.client.call("planning.task.tree.get", {"task_id": first["item_id"]})
        by_id = {item["item_id"]: item for item in tree["items"]}
        self.check(tree["root_task_id"] == root["item_id"]
                   and set(by_id) == {root["item_id"], child["item_id"], first["item_id"], second["item_id"]}
                   and by_id[root["item_id"]]["body"] == body and by_id[child["item_id"]]["body"] == body
                   and by_id[child["item_id"]]["notes"] == notes,
                   "task.full_tree_from_leaf_preserves_body", ["B04", "B05", "B07"])
        self.state["task_tree_query"] = {"task_id": root["item_id"]}

    def deletion(self) -> None:
        # Delete only this runner's new branch, never pre-existing workspace data.
        root = self.item_write("planning.task.create", {"title": "Native disposable archived branch", "body": "Delete only this new synthetic branch"}, "delete.root", ["B04", "T01"])
        child = self.item_write("planning.task.create", {"title": "Native disposable child", "parent_task_id": root["item_id"]}, "delete.child", ["B05"])
        self.reject("planning.item.delete", {"precondition": precondition(root)}, "delete.active_rejected", "planning.item_not_archived", ["B04"])
        root = self.item_write("planning.archive", {"precondition": precondition(self.get_item(root))}, "delete.archive_branch", ["B04", "B05"])
        deleted = self.item_write("planning.item.delete", {"precondition": precondition(root)}, "delete.archived_branch", ["B04", "B05", "T01"])
        self.check(deleted["item_id"] == root["item_id"], "delete.original_branch_receipt", ["T01"])
        self.replay("planning.item.delete", "delete.archived_branch", ["T01"])
        self.state["deleted_item_ids"] = [root["item_id"], child["item_id"]]
        for item_id in self.state["deleted_item_ids"]:
            self.client.call("planning.item.get", {"item_id": item_id}, expected_error="planning.item_not_found")
            self.items.discard(item_id)
        self.check(True, "delete.branch_not_readable", ["B04", "B05"])
        self.checkpoint()

    def recurrence(self) -> None:
        schedule = {"kind": "all_day", "start_date": "2096-02-27", "end_date": "2096-02-28"}
        task = self.item_write("planning.event.create", {"title": "Native recurring event", "schedule": schedule}, "repeat.event", ["R01"])
        rule = {"kind": "interval", "frequency": "daily", "interval": 1, "weekdays": [], "month_days": [], "count": 3, "until_date": None}
        preview = self.client.call("planning.recurrence.preview", {"rule": rule, "anchor_schedule": schedule, "time_zone": TIME_ZONE, "range": TEST_RANGE, "limit": 20})
        series = self.write("planning.recurrence.set", {"item_id": task["item_id"], "expected_series_revision": None, "rule": rule, "anchor_schedule": schedule, "time_zone": TIME_ZONE}, "repeat.set", ["R01", "R02", "T01"])["result"]["series"]
        self.replay("planning.recurrence.set", "repeat.set", ["T01"])
        query = {"range": TEST_RANGE, "limit": 20, "item_id": task["item_id"]}
        initial = self.client.call("planning.recurrence.list", query)
        self.check(initial.get("has_more") is False and len(initial["occurrences"]) == 3 and [value["schedule"] for value in initial["occurrences"]] == preview["schedules"], "repeat.preview_equals_projection", ["R01", "R02", "R07"])
        first, second, third = initial["occurrences"]
        self.check(all(value["revision"] == 0 and value["status"] == "pending" for value in initial["occurrences"]), "repeat.virtual_occurrences", ["R07"])

        def change(value: dict[str, Any], action: str, name: str, moved: Any = None) -> dict[str, Any]:
            payload = {key: value[key] for key in ("series_id", "occurrence_id", "original_schedule")}
            return self.write("planning.occurrence.change", {**payload, "expected_revision": value["revision"], "action": action, "schedule": moved}, name, ["R03", "R04"])["result"]["occurrence"]

        done = change(first, "skip", "occurrence.first_skip")
        after = self.client.call("planning.recurrence.list", query)
        self.check(done["status"] == "skipped" and after["occurrences"][1]["status"] == "pending" and self.get_item(task)["kind"] == "event" and self.get_item(task)["schedule"] == schedule, "repeat.this_skip_only", ["R03"])
        self.reject("planning.task.complete", {"precondition": precondition(task), "completed": True}, "repeat.event_not_checkable", "planning.item_kind_mismatch", ["R03"])
        self.reject("planning.occurrence.change", {"series_id": first["series_id"], "occurrence_id": first["occurrence_id"], "original_schedule": first["original_schedule"], "expected_revision": 0, "action": "skip", "schedule": None}, "occurrence.stale", "planning.revision_conflict", ["T02", "R03"], current_revision=done["revision"])
        skipped = change(second, "skip", "occurrence.skip")
        reopened = change(skipped, "reopen", "occurrence.reopen")
        self.check(reopened["status"] == "pending" and reopened["original_schedule"] == second["original_schedule"], "repeat.restore_this_only", ["R04"])
        skipped = change(reopened, "skip", "occurrence.skip_again")
        moved = change(third, "reschedule", "occurrence.reschedule", {"kind": "all_day", "start_date": "2096-03-03", "end_date": "2096-03-04"})
        self.check(moved["occurrence_id"] == third["occurrence_id"] and moved["original_schedule"] == third["original_schedule"], "repeat.stable_id_reschedule", ["R04", "R07"])
        projected = self.client.call("planning.recurrence.list", query)
        self.check(projected["series"][0]["rule"] == series["rule"] and any(value == moved for value in projected["occurrences"]), "repeat.rules_unchanged", ["R04"])
        paused = self.write("planning.recurrence.state", {"series_id": series["series_id"], "expected_revision": series["revision"], "state": "paused"}, "repeat.pause", ["R05"])["result"]["series"]
        paused_view = self.client.call("planning.recurrence.list", query)
        by_id = {value["occurrence_id"]: value for value in paused_view["occurrences"]}
        self.check(paused["state"] == "paused" and paused_view["series"][0] == paused and by_id.get(done["occurrence_id"]) == done and by_id.get(skipped["occurrence_id"]) == skipped and moved["occurrence_id"] not in by_id, "repeat.pause_retains_actions_silences_future", ["R03", "R04", "R05"])
        self.state["recurrence_query"] = query


    def statistics(self) -> dict[str, Any]:
        return self.client.call("planning.finance.statistics", {"range": TEST_RANGE})

    def check_totals(self, name: str, expected: dict[str, tuple[str, str, str]]) -> None:
        result = self.statistics()
        self.check("planned" not in result, "finance.statistics_has_no_retired_plans", ["F07"])
        totals = {value["currency"]: (value["income"], value["expense"], value["net"]) for value in result["totals"]}
        self.check(totals == expected, name, ["F04", "F05", "F06", "F07"], currencies=sorted(totals))

    def money(self) -> None:
        quick = self.write("planning.finance.record.create", {"amount": "0.01", "time_zone": TIME_ZONE}, "finance.quick_cny", ["F01"])["record"]
        actual_day = datetime.fromtimestamp(quick["created_at_unix_ms"] / 1000, tz=timezone.utc).date().isoformat()
        self.check(quick["money"] == {"currency": "CNY", "amount": "0.01"} and quick["date"] == actual_day and quick["category"] is None and quick["direction"] == "expense" and quick["title"] == "" and quick["notes"] == "", "finance.amount_only_defaults", ["F01"])
        settings = self.write("planning.finance.settings.update", {"expected_revision": 0, "default_currency": "USD"}, "finance.default_usd", ["F02", "T02"])["settings"]
        self.reject("planning.finance.settings.update", {"expected_revision": 0, "default_currency": "CNY"}, "finance.settings_stale", "planning.revision_conflict", ["T02"], current_revision=settings["revision"])
        next_quick = self.write("planning.finance.record.create", {"amount": "0.02", "time_zone": TIME_ZONE}, "finance.quick_usd", ["F01", "F02"])["record"]
        self.check(next_quick["money"]["currency"] == "USD" and self.get_finance("record", quick) == quick, "finance.default_only_new_records", ["F02"])

        def record(name: str, amount: str, currency: str, **extra: Any) -> dict[str, Any]:
            return self.write("planning.finance.record.create", {"amount": amount, "currency": currency, "date": "2096-02-27", "time_zone": TIME_ZONE, **extra}, name, ["F03", "F04", "F05"])["record"]

        record("finance.decimal_a", "0.1", "CNY")
        record("finance.decimal_b", "0.2", "CNY")
        original = record("finance.original_usd", "2", "USD", notes="Native ledger full notes " * 20)
        record("finance.jpy", "12", "JPY")
        record("finance.bhd", "1.001", "BHD")
        record("finance.income", "0.50", "USD", direction="income")
        converted = record("finance.manual", "1", "USD", manual_conversion={"currency": "CNY", "amount": "7.12"}, category="food")
        base_totals = {"CNY": ("0.00", "7.42", "-7.42"), "USD": ("0.50", "2.00", "-1.50"), "JPY": ("0", "12", "-12"), "BHD": ("0.000", "1.001", "-1.001")}
        self.check_totals("finance.exact_separate_effective_totals", base_totals)
        self.reject("planning.finance.record.create", {"amount": "1.1", "currency": "JPY", "time_zone": TIME_ZONE}, "finance.invalid_precision", "planning.request_invalid", ["F04"])
        self.reject("planning.finance.record.create", {"amount": "not-money", "currency": "USD", "time_zone": TIME_ZONE}, "finance.invalid_format", "planning.request_invalid", ["F04"])
        budget = self.write("planning.finance.budget.create", {"title": "Native food budget", "period_start_date": TEST_RANGE["start_date"], "period_end_date": TEST_RANGE["end_date"], "limit": {"currency": "CNY", "amount": "7"}, "category": "food"}, "finance.budget", ["F08"])["budget"]
        budgets = self.client.call("planning.finance.budgets.list", {"range": TEST_RANGE, "page": {"limit": 100}})
        status = next(value for value in budgets["budgets"] if value["budget"]["budget_id"] == budget["budget_id"])
        self.check(status["expense"] == "7.12" and status["remaining"] == "-0.12" and status["exceeded"] is True, "finance.budget_effective_currency_exceeded", ["F08"])
        budget = self.write("planning.finance.budget.update", {"precondition": precondition(budget, "planning.finance.budget"), "title": budget["title"], "period_start_date": budget["period_start_date"], "period_end_date": budget["period_end_date"], "limit": {"currency": "CNY", "amount": "8"}, "category": "food"}, "finance.budget_update", ["F08", "T02"])["budget"]
        converted = self.record_update(converted, "finance.manual_clear", manual_conversion=None)
        self.check(converted["money"] == {"currency": "USD", "amount": "1.00"} and converted["manual_conversion"] is None, "finance.manual_clear_preserves_original", ["F06"])
        cleared_totals = {**base_totals, "CNY": ("0.00", "0.30", "-0.30"), "USD": ("0.50", "3.00", "-2.50")}
        self.check_totals("finance.cancel_conversion_reverts_statistics", cleared_totals)
        stale_payload = {key: converted[key] for key in ("money", "manual_conversion", "date", "direction", "title", "notes", "category")}
        stale_precondition = precondition(converted, "planning.finance.record")
        stale_precondition["expected_revision"] -= 1
        self.reject("planning.finance.record.update", {"precondition": stale_precondition, **stale_payload}, "finance.record_stale", "planning.revision_conflict", ["T02"], current_revision=converted["revision"])
        self.check(self.get_finance("record", converted) == converted, "finance.cas_preserves_record", ["T02"])
        converted = self.record_update(converted, "finance.manual_restore", manual_conversion={"currency": "CNY", "amount": "7.12"}, notes="Native conversion evidence")
        original = self.record_update(original, "finance.record_edit", title="Native ledger edited")
        self.check(self.get_finance("record", original) == original and original["notes"] == "Native ledger full notes " * 20, "finance.record_edit_readback", ["F03"])
        archived = self.write("planning.finance.archive", {"kind": "record", "precondition": precondition(original, "planning.finance.record")}, "finance.record_archive", ["F03"])["record"]
        self.check(positive_int(archived["archived_at_unix_ms"]), "finance.record_archived", ["F03"])
        restored = self.write("planning.finance.restore", {"kind": "record", "precondition": precondition(archived, "planning.finance.record")}, "finance.record_restore", ["F03"])["record"]
        self.check(restored["archived_at_unix_ms"] is None and self.get_finance("record", restored) == restored, "finance.record_restore_readback", ["F03"])
        self.check_totals("finance.archive_restore_totals", base_totals)
        budgets = self.client.call("planning.finance.budgets.list", {"range": TEST_RANGE, "page": {"limit": 100}})
        status = next(value for value in budgets["budgets"] if value["budget"]["budget_id"] == budget["budget_id"])
        self.check(status["expense"] == "7.12" and status["remaining"] == "0.88" and status["exceeded"] is False, "finance.budget_edit_readback", ["F08"])
        projection_query = {"filter": {"range": TEST_RANGE}, "records_page": {"limit": 100}, "budgets_page": {"limit": 100}}
        projection = self.client.call("planning.finance.projection", projection_query)
        statistics = self.statistics()
        self.check(projection["totals"] == statistics["totals"] and projection["days"] == statistics["days"]
                   and projection["record_count"] == 7 and projection["budget_count"] == 1
                   and projection["records"]["next_cursor"] is None and projection["budgets"]["next_cursor"] is None
                   and all("purchase_id" not in value for value in projection["records"]["records"]),
                   "finance.projection_matches_current_statistics", ["F03", "F07", "F08"])
        filtered = self.client.call("planning.finance.projection", {**projection_query, "filter": {"range": TEST_RANGE, "category": "food", "effective_currency": "CNY"}})
        self.check(filtered["record_count"] == 1 and filtered["budget_count"] == 1
                   and [value["record_id"] for value in filtered["records"]["records"]] == [converted["record_id"]]
                   and filtered["totals"] == [{"currency": "CNY", "income": "0.00", "expense": "7.12", "net": "-7.12"}]
                   and filtered["budget_totals"] == [{"currency": "CNY", "budget_count": 1, "total_limits": "8.00"}],
                   "finance.filter_scopes_pages_and_chart_together", ["F07", "F08"])
        categories = self.client.call("planning.finance.categories", {"limit": 100})
        self.check(categories["categories"] == ["food"] and categories["has_more"] is False,
                   "finance.current_categories", ["F03", "F08"])
        self.state["finance_projection_query"] = projection_query

    def snapshot(self, command: str, payload: dict[str, Any], keys: set[str], name: str, ids: list[str]) -> None:
        require(command in SNAPSHOT_KEYS and keys <= SNAPSHOT_KEYS[command], "planning_native.snapshot_command_forbidden")
        result = self.client.call(command, payload)
        expected = {key: result[key] for key in sorted(keys)}
        self.state["snapshots"].append({"command": command, "payload": payload, "expected": expected, "name": name, "acceptance_ids": ids})
        self.check(True, "persist.prepare." + name, ids)

    def prepare_snapshots(self) -> None:
        for index, item_id in enumerate(sorted(self.items)):
            self.snapshot("planning.item.get", {"item_id": item_id}, {"item", "task_progress"}, "item_" + str(index), ["T03"])
        for index, (kind, entity_id) in enumerate(sorted(self.finance)):
            self.snapshot("planning.finance.get", {"kind": kind, "entity_id": entity_id}, {"entity"}, "finance_" + str(index), ["T03"])
        self.snapshot("planning.finance.settings.get", {}, {"settings"}, "settings", ["T03", "F02"])
        self.snapshot("planning.recurrence.list", self.state["recurrence_query"], {"series", "occurrences", "has_more"}, "recurrence", ["T03", "R05"])
        self.snapshot("planning.task.tree.get", self.state["task_tree_query"], {"root_task_id", "items", "task_progress"}, "task_tree", ["T03", "B05", "B07"])
        self.snapshot("planning.finance.statistics", {"range": TEST_RANGE}, {"range", "totals", "days"}, "statistics", ["T03", "F07"])
        self.snapshot("planning.finance.projection", self.state["finance_projection_query"], SNAPSHOT_KEYS["planning.finance.projection"], "finance_projection", ["T03", "F07", "F08"])
        self.snapshot("planning.finance.categories", {"limit": 100}, {"categories", "has_more"}, "finance_categories", ["T03", "F03"])
        self.snapshot("planning.finance.budgets.list", {"range": TEST_RANGE, "page": {"limit": 100}}, {"budgets", "next_cursor"}, "budgets", ["T03", "F08"])
        for index, value in enumerate(self.state["receipts"]):
            lookup = self.client.call(value["command"], {"mutation_id": value["mutation_id"]})
            self.check(lookup.get("receipt") == value["receipt"], "receipt.stored_" + str(index), ["T01", "T03"], mutation_id=value["mutation_id"])
            self.state["snapshots"].append({"command": value["command"], "payload": {"mutation_id": value["mutation_id"]}, "expected": {"receipt": value["receipt"]}, "name": "receipt_" + str(index), "acceptance_ids": ["T01", "T03"]})
        self.state["status"] = "prepared"
        self.state["prepared_at_unix_ms"] = int(time.time() * 1000)
        self.checkpoint()

    def verify_persistence(self, status: dict[str, Any]) -> None:
        self.check(self.state.get("status") == "prepared", "persist.prepared_state", ["T03"])
        self.check(positive_int(status.get("pid")) and status["pid"] != self.state.get("prepare_pid"), "persist.new_native_process", ["T03", "C04"], prepare_pid=self.state.get("prepare_pid"), verify_pid=status.get("pid"))
        snapshots = self.state.get("snapshots")
        require(isinstance(snapshots, list) and 1 <= len(snapshots) <= 200, "planning_native.persistence_snapshots_invalid")
        for snapshot in snapshots:
            require(isinstance(snapshot, dict), "planning_native.persistence_snapshot_invalid")
            command, expected = snapshot.get("command"), snapshot.get("expected")
            require(command in SNAPSHOT_KEYS and isinstance(expected, dict) and bool(expected) and set(expected) <= SNAPSHOT_KEYS[command], "planning_native.persistence_snapshot_forbidden")
            result = self.client.call(command, snapshot["payload"])
            actual = {key: result.get(key) for key in expected}
            self.check(actual == expected, "persist.verify." + snapshot["name"], snapshot["acceptance_ids"])
        deleted = self.state.get("deleted_item_ids", [])
        require(isinstance(deleted, list) and len(deleted) <= 2 and all(isinstance(value, str) and SAFE_ID.fullmatch(value) for value in deleted),
                "planning_native.persistence_deleted_items_invalid")
        for index, item_id in enumerate(deleted):
            self.client.call("planning.item.get", {"item_id": item_id}, expected_error="planning.item_not_found")
            self.check(True, "persist.verify.deleted_item_" + str(index), ["T03", "B05"])
        self.report["persistence"] = {"native_readbacks": len(snapshots) + len(deleted), "prepare_pid": self.state["prepare_pid"], "verify_pid": status["pid"]}


def report_summary(report: dict[str, Any]) -> dict[str, Any]:
    assertions = report["assertions"]
    ids = sorted({identifier for value in assertions for identifier in value["acceptance_ids"]})
    report["acceptance_coverage"] = {
        identifier: {
            "status": "partial_native_evidence" if all(value["status"] == "pass" for value in assertions if identifier in value["acceptance_ids"]) else "failed_native_assertion",
            "assertions": sum(identifier in value["acceptance_ids"] for value in assertions),
        } for identifier in ids
    }
    return {
        "status": report["status"], "phase": report["phase"],
        "assertions_passed": sum(value["status"] == "pass" for value in assertions),
        "assertions_failed": sum(value["status"] == "fail" for value in assertions),
        "native_requests": len(report["requests"]), "report": report["report_path"],
        **({"error_code": report["error_code"]} if "error_code" in report else {}),
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("phase", choices=("prepare", "verify-persistence"))
    parser.add_argument("--data-root", required=True, type=Path)
    parser.add_argument("--state", required=True, type=Path)
    parser.add_argument("--report", required=True, type=Path)
    parser.add_argument("--authentication-mode", choices=("isolated-bypass", "normal-auth"), default="isolated-bypass")
    parser.add_argument("--normal-auth-marker", type=Path)
    args = parser.parse_args(argv)
    report: dict[str, Any] = {
        "schema_version": 1, "evidence_layer": "real_candidate_native_host", "phase": args.phase,
        "status": "running", "started_at_unix_ms": int(time.time() * 1000),
        "assertions": [], "requests": [], "limitations": LIMITATIONS,
    }
    report_path: Path | None = None
    acceptance: Acceptance | None = None
    try:
        report_path = require_evidence_path(args.report)
        state_path = require_evidence_path(args.state)
        require(report_path != state_path and not report_path.exists(), "planning_native.evidence_already_exists")
        report["report_path"] = str(report_path)
        creating_state = args.phase == "prepare"
        if creating_state:
            require(not state_path.exists(), "planning_native.prepare_state_already_exists")
            if args.phase == "prepare":
                require(datetime.now(timezone.utc).date().isoformat() < "2095-01-01", "planning_native.future_test_dates_expired")
        else:
            require(state_path.is_file(), "planning_native.persistence_state_missing")
        require((args.authentication_mode == "normal-auth") == (args.normal_auth_marker is not None),
                "planning_native.normal_auth_marker_mode_mismatch")
        approval = (require_normal_auth_approval(args.normal_auth_marker, args.data_root)
                    if args.authentication_mode == "normal-auth" else None)
        data_root, endpoint = require_candidate(args.data_root, authentication_mode=args.authentication_mode, approval=approval)
        report["data_root"] = str(data_root)
        authentication = approval if approval is not None else {"authentication_mode": "isolated-bypass"}
        report["authentication"] = authentication
        client = NativeClient(load_bridge(), endpoint, report["requests"], read_only=args.phase == "verify-persistence")
        status = client.status()
        require(isinstance(status.get("data_root"), str) and same_directory_identity(Path(status["data_root"]), data_root), "planning_native.status_data_root_mismatch")
        require(positive_int(status.get("pid")), "planning_native.status_pid_invalid")
        report["native_pid"] = status["pid"]
        if approval is not None:
            report["native_identity"] = client.bind_normal_identity(approval, status)
        if creating_state:
            state = {
                "schema_version": 1, "run_id": uuid.uuid4().hex, "data_root": str(data_root),
                "authentication": authentication,
                "mode": phase_state_mode(args.phase), "prepare_pid": status["pid"], "status": "running", "attempts": [], "receipts": [], "snapshots": [],
            }
            write_json(state_path, state, exclusive=True)
        else:
            state = read_json(state_path)
            require(state.get("schema_version") == 1 and isinstance(state.get("run_id"), str) and SAFE_HEX32.fullmatch(state["run_id"]) is not None, "planning_native.persistence_state_invalid")
            require(isinstance(state.get("data_root"), str) and same_directory_identity(Path(state["data_root"]), data_root), "planning_native.persistence_scope_mismatch")
            require(state.get("mode") == phase_state_mode(args.phase), "planning_native.state_mode_mismatch")
            require(state.get("authentication", {"authentication_mode": "isolated-bypass"}) == authentication,
                    "planning_native.persistence_authentication_mismatch")
        report["run_id"] = state["run_id"]
        acceptance = Acceptance(client, state_path, state, report)
        acceptance.check(True, "candidate.native_data_root_bound", ["C03", "T04"], pid=status["pid"])
        if args.phase == "prepare":
            acceptance.baseline()
            acceptance.basic()
            acceptance.deletion()
            acceptance.recurrence()
            acceptance.money()
            acceptance.prepare_snapshots()
            report["status"] = "prepared_awaiting_external_restart"
        elif args.phase == "verify-persistence":
            acceptance.verify_persistence(status)
            report["status"] = "native_persistence_verified"
    except Exception as error:
        code = error.code if isinstance(error, ContractFailure) else "planning_native.client_failed"
        report.update(status="failed", error_code=code, diagnostic=safe_diagnostic(error))
        if acceptance is not None and args.phase != "verify-persistence" and acceptance.state.get("status") != "prepared":
            acceptance.state["status"] = "failed_no_automatic_retry"
            try:
                acceptance.checkpoint()
            except Exception:
                report["state_checkpoint_failed"] = True
    report["finished_at_unix_ms"] = int(time.time() * 1000)
    if report_path is not None and "report_path" in report and not report_path.exists():
        try:
            summary = report_summary(report)
            write_json(report_path, report, exclusive=True)
        except Exception:
            print(json.dumps({"status": "failed", "error_code": "planning_native.report_write_failed"}, ensure_ascii=True))
            return 1
    else:
        summary = {"status": "failed", "error_code": report.get("error_code", "planning_native.preflight_failed")}
    print(json.dumps(summary, ensure_ascii=True))
    return 0 if report["status"] != "failed" else 1


if __name__ == "__main__":
    sys.exit(main())
