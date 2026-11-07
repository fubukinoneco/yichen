#!/usr/bin/env python3
"""Fail-closed native Stage 1 -> Stage 2 -> Stage 3 acceptance harness.

The caller launches one new temporary-auth, isolated local-test candidate. This
program then uses only the authenticated Agent Bridge. It never edits a database,
manufactures a publication receipt, drives the UI, or starts/stops the desktop.
"""

from __future__ import annotations

import argparse
import hashlib
import http.client
import json
import shutil
import time
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, Callable
from urllib.parse import quote, urlencode


MAX_FILES = 64
MAX_TOTAL_BYTES = 64 * 1024 * 1024
DEFAULT_TIMEOUT_SECONDS = 1_800
DEFAULT_WORKBENCH_TIMEOUT_SECONDS = 120
MAX_BRIDGE_RESPONSE_BYTES = 4 * 1024 * 1024
FORBIDDEN_CANDIDATE_NAMES = {
    "yichen-resource-manager-test-20260813-final1",
    "yichen-resource-manager-test-20260813-final2",
    "yichen-resource-manager-test-20260813-final3",
    "yichen-resource-manager-test-20260813-final4",
}
TERMINAL_STAGE2_FAILURES = {"failed", "cancelled", "frozen"}
TERMINAL_STAGE3_FAILURES = {"unsupported", "failed", "cancelled", "stale"}
STAGE3_TEXT_EXTENSIONS = {
    ".csv", ".htm", ".html", ".json", ".jsonl", ".log", ".markdown",
    ".md", ".rst", ".toml", ".tsv", ".txt", ".xml", ".yaml", ".yml",
}


class ContractFailure(RuntimeError):
    """A stable native contract or acceptance invariant failed."""


@dataclass(frozen=True)
class FileFence:
    relative_path: str
    size_bytes: int
    sha256: str


class EvidenceLog:
    def __init__(self, path: Path) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        self.path = path
        self._stream = path.open("x", encoding="utf-8", newline="\n")
        self._ordinal = 0

    def close(self) -> None:
        self._stream.close()

    def write(self, step: str, status: str, **details: Any) -> None:
        self._ordinal += 1
        row = {
            "ordinal": self._ordinal,
            "recorded_at_unix_ms": int(time.time() * 1000),
            "step": step,
            "status": status,
            **details,
        }
        self._stream.write(json.dumps(row, ensure_ascii=False, separators=(",", ":")) + "\n")
        self._stream.flush()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def inventory(root: Path) -> list[FileFence]:
    if not root.is_dir() or root.is_symlink():
        raise ValueError("fixture root must be one real directory")
    rows: list[FileFence] = []
    for path in sorted(root.rglob("*"), key=lambda value: value.as_posix()):
        if path.is_symlink():
            raise ValueError(f"fixture contains a link: {path}")
        if path.is_dir():
            continue
        relative = path.relative_to(root).as_posix()
        if not relative or ".." in Path(relative).parts or "\\" in relative:
            raise ValueError(f"unsafe fixture relative path: {relative}")
        size = path.stat().st_size
        if size < 1:
            raise ValueError(f"fixture file is empty: {relative}")
        rows.append(FileFence(relative, size, sha256_file(path)))
    if not rows or len(rows) > MAX_FILES:
        raise ValueError("fixture file count is outside the accepted bounds")
    if sum(row.size_bytes for row in rows) > MAX_TOTAL_BYTES:
        raise ValueError("fixture exceeds the accepted total size")
    return rows


def inventory_fenced_files(root: Path, expected: list[FileFence]) -> list[FileFence]:
    """Read only contract-listed source files; managed metadata may coexist."""
    if not root.is_dir() or root.is_symlink():
        raise ValueError("managed root must be one real directory")
    rows: list[FileFence] = []
    for fence in expected:
        path = root / Path(fence.relative_path)
        if not path.is_file() or path.is_symlink():
            raise ContractFailure(f"managed source is missing or linked: {fence.relative_path}")
        rows.append(FileFence(fence.relative_path, path.stat().st_size, sha256_file(path)))
    return rows


def validate_mixed_fixture(
    fixture_root: Path, fences: list[FileFence], query_text: str
) -> None:
    if not query_text.strip():
        raise ValueError("query text must be non-empty")
    eligible = [row for row in fences if Path(row.relative_path).suffix.lower() in STAGE3_TEXT_EXTENSIONS]
    skipped = [row for row in fences if Path(row.relative_path).suffix.lower() not in STAGE3_TEXT_EXTENSIONS]
    if not eligible or not skipped:
        raise ValueError("fixture must contain Stage3-eligible text and an unsupported file")
    sentinel_found = False
    for fence in eligible:
        try:
            text = (fixture_root / Path(fence.relative_path)).read_text(encoding="utf-8")
        except UnicodeDecodeError as error:
            raise ValueError(f"eligible fixture is not valid UTF-8: {fence.relative_path}") from error
        sentinel_found = sentinel_found or query_text in text
    if not sentinel_found:
        raise ValueError("query text does not occur in an eligible UTF-8 fixture")


def result_of(response: dict[str, Any], operation: str) -> Any:
    if not isinstance(response, dict) or response.get("ok") is not True:
        raise ContractFailure(f"{operation}: agent response envelope is invalid")
    payload_keys = [key for key in ("data", "result") if key in response]
    if len(payload_keys) != 1 or "error" in response:
        raise ContractFailure(f"{operation}: agent response envelope is invalid")
    return response[payload_keys[0]]


def bridge_call(
    _client_root: Path,
    endpoint_file: Path,
    operation: str,
    *arguments: str,
) -> dict[str, Any]:
    options = _parse_bridge_arguments(arguments)
    method, path, body = _bridge_request(operation, options)
    return _agent_bridge_request(endpoint_file, method, path, body)


def _parse_bridge_arguments(arguments: tuple[str, ...]) -> dict[str, Any]:
    values: dict[str, Any] = {}
    index = 0
    while index < len(arguments):
        argument = arguments[index]
        if argument in {"--force", "--source-preview"}:
            values[argument] = True
            index += 1
            continue
        if argument in {"--no-force", "--no-source-preview"}:
            values["--" + argument.removeprefix("--no-")] = False
            index += 1
            continue
        if not argument.startswith("--") or index + 1 >= len(arguments):
            raise ContractFailure("agent bridge arguments are malformed")
        values[argument] = arguments[index + 1]
        index += 2
    return values


def _required_option(options: dict[str, Any], name: str) -> Any:
    value = options.get(name)
    if value is None or value == "":
        raise ContractFailure(f"agent bridge operation requires {name}")
    return value


def _json_option(options: dict[str, Any], name: str) -> dict[str, Any]:
    raw = _required_option(options, name)
    try:
        value = json.loads(raw)
    except json.JSONDecodeError as error:
        raise ContractFailure(f"agent bridge {name} is invalid JSON") from error
    if not isinstance(value, dict):
        raise ContractFailure(f"agent bridge {name} must be one object")
    return value


def _review_fence(options: dict[str, Any]) -> dict[str, Any]:
    return {
        "review_id": str(_required_option(options, "--review-id")),
        "expected_revision": int(_required_option(options, "--expected-revision")),
        "expected_draft_revision": int(
            _required_option(options, "--expected-draft-revision")
        ),
        "expected_decision_revision": int(
            _required_option(options, "--expected-decision-revision")
        ),
        "expected_publication_revision": int(
            _required_option(options, "--expected-publication-revision")
        ),
    }


def _bridge_request(
    operation: str, options: dict[str, Any]
) -> tuple[str, str, dict[str, Any] | None]:
    if operation == "status":
        return "GET", "/api/agent/v1/status", None
    if operation == "workbench-diagnostics":
        return "GET", "/api/agent/v1/workbench/diagnostics", None
    if operation == "activity":
        return "GET", "/api/agent/v1/resource/index/activity", None
    if operation == "ready":
        return "GET", "/api/agent/v1/resource/index/ready", None
    if operation == "test-directory-import":
        body = _json_option(options, "--request-json")
        body = {
            "inbox_directory_name": str(
                _required_option(options, "--inbox-directory-name")
            ),
            **body,
        }
        return "POST", "/api/agent/v1/resource/test-directory/import", body
    if operation == "force":
        return "POST", "/api/agent/v1/resource/index/force", _json_option(
            options, "--request-json"
        )
    if operation == "stage1-review-load":
        return "POST", "/api/agent/v1/resource/stage1/review/load", {
            "entry_id": str(_required_option(options, "--entry-id")),
            "limit": int(_required_option(options, "--limit")),
        }
    if operation == "stage1-review-save":
        return "POST", "/api/agent/v1/resource/stage1/review/save", _json_option(
            options, "--request-json"
        )
    if operation == "stage2-start":
        return "POST", "/api/agent/v1/resource/stage2/start", _json_option(
            options, "--request-json"
        )
    if operation == "stage2-status":
        query = urlencode({"session_id": _required_option(options, "--session-id")})
        return "GET", f"/api/agent/v1/resource/stage2/status?{query}", None
    if operation == "review-list":
        return "POST", "/api/agent/v1/resource/review/list", _json_option(
            options, "--request-json"
        )
    if operation == "review-detail":
        review_id = quote(str(_required_option(options, "--review-id")), safe="")
        return "GET", f"/api/agent/v1/resource/review/detail?review_id={review_id}", None
    if operation == "review-events":
        return "POST", "/api/agent/v1/resource/review/events", _json_option(
            options, "--request-json"
        )
    if operation == "review-claim":
        return "POST", "/api/agent/v1/resource/review/claim", {
            "review_id": str(_required_option(options, "--review-id")),
            "expected_revision": int(
                _required_option(options, "--expected-revision")
            ),
            "lease_duration_ms": int(
                _required_option(options, "--lease-duration-ms")
            ),
        }
    if operation == "review-draft-save":
        return "POST", "/api/agent/v1/resource/review/draft-save", _json_option(
            options, "--request-json"
        )
    if operation == "review-publish":
        return "POST", "/api/agent/v1/resource/review/publish", _review_fence(options)
    if operation == "stage3-settings":
        return "GET", "/api/agent/v1/resource/stage3/settings", None
    if operation == "stage3-targets":
        query = urlencode({"entry_id": _required_option(options, "--entry-id")})
        return "GET", f"/api/agent/v1/resource/stage3/targets?{query}", None
    if operation == "stage3-start":
        subject: dict[str, str] = {"kind": "resource"}
        if options.get("--item-id") is not None:
            subject = {"kind": "item", "item_id": str(options["--item-id"])}
        return "POST", "/api/agent/v1/resource/stage3/start", {
            "entry_id": str(_required_option(options, "--entry-id")),
            "subject": subject,
            "selection": _json_option(options, "--selection-json"),
        }
    if operation == "stage3-status":
        query = urlencode({"session_id": _required_option(options, "--session-id")})
        return "GET", f"/api/agent/v1/resource/stage3/status?{query}", None
    if operation == "stage3-test-query":
        body: dict[str, Any] = {
            "query": str(_required_option(options, "--query")),
            "top_k": int(_required_option(options, "--top-k")),
            "include_source_preview": bool(options.get("--source-preview", False)),
        }
        if options.get("--corpus-id") is not None:
            body["corpus_id"] = str(options["--corpus-id"])
        return "POST", "/api/agent/v1/resource/stage3/test-query", body
    raise ContractFailure(f"unsupported embedded Agent Bridge operation: {operation}")


def _agent_bridge_request(
    endpoint_file: Path,
    method: str,
    path: str,
    body: dict[str, Any] | None,
) -> dict[str, Any]:
    try:
        endpoint = json.loads(endpoint_file.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        raise ContractFailure("agent.endpoint_invalid") from error
    port = endpoint.get("port")
    token = endpoint.get("token")
    if (
        not isinstance(port, int)
        or isinstance(port, bool)
        or not 1 <= port <= 65_535
        or not isinstance(token, str)
        or len(token) != 64
        or any(character not in "0123456789abcdef" for character in token)
    ):
        raise ContractFailure("agent.endpoint_invalid")
    payload = (
        json.dumps(body, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        if body is not None
        else b""
    )
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
    try:
        connection.request(
            method,
            path,
            body=payload,
            headers={
                "Authorization": f"Bearer {token}",
                "Content-Type": "application/json",
                "Content-Length": str(len(payload)),
            },
        )
        response = connection.getresponse()
        response_bytes = response.read(MAX_BRIDGE_RESPONSE_BYTES + 1)
    except (OSError, http.client.HTTPException) as error:
        raise ContractFailure("agent.bridge_unavailable") from error
    finally:
        connection.close()
    if len(response_bytes) > MAX_BRIDGE_RESPONSE_BYTES:
        raise ContractFailure("agent.response_too_large")
    try:
        value = json.loads(response_bytes.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ContractFailure("agent.response_invalid") from error
    if not isinstance(value, dict):
        raise ContractFailure("agent.response_invalid")
    if response.status != 200 or value.get("ok") is not True:
        error = value.get("error")
        code = error.get("code") if isinstance(error, dict) else None
        raise ContractFailure(str(code or "agent.bridge_rejected"))
    return value


def call_json(
    project_root: Path,
    endpoint_file: Path,
    operation: str,
    body: dict[str, Any],
) -> dict[str, Any]:
    return bridge_call(
        project_root,
        endpoint_file,
        operation,
        "--request-json",
        json.dumps(body, ensure_ascii=False, separators=(",", ":")),
    )


def resolve_candidate_root(candidate_root: Path) -> Path:
    requested = candidate_root.resolve(strict=True)
    if (requested / "yichen-release-manifest.json").is_file():
        return requested
    nested = [
        child
        for child in requested.iterdir()
        if child.is_dir() and (child / "yichen-release-manifest.json").is_file()
    ]
    if len(nested) == 1:
        return nested[0].resolve(strict=True)
    raise ValueError(
        "candidate root must be the extracted candidate or contain exactly one candidate directory"
    )


def require_fresh_isolated_candidate(candidate_root: Path) -> tuple[Path, Path]:
    candidate = resolve_candidate_root(candidate_root)
    if candidate.name.lower() in FORBIDDEN_CANDIDATE_NAMES:
        raise ValueError("old or reserved final candidate is forbidden")
    manifest_path = candidate / "yichen-release-manifest.json"
    marker_path = candidate / "LOCAL-TEST.txt"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8-sig"))
    if (
        manifest.get("distribution") != "portable-test-candidate"
        or manifest.get("temporary_auth_bypass_capable") is not True
        or not marker_path.is_file()
    ):
        raise ValueError("candidate is not a temporary-auth capable local-test candidate")
    data_root = candidate / "data"
    endpoint_file = data_root / "system/agent-bridge/endpoint.json"
    if not endpoint_file.is_file():
        raise ValueError("fresh isolated candidate must already be running with its own endpoint")
    return data_root, endpoint_file


def workbench_health_state(diagnostic: Any) -> tuple[bool, str | None]:
    if not isinstance(diagnostic, dict):
        return False, "llm.workbench.diagnostics_invalid"
    if diagnostic.get("active") is not True:
        return False, "llm.workbench.runtime_unavailable"
    desired = diagnostic.get("desired")
    phase = diagnostic.get("phase")
    health = diagnostic.get("health")
    pid = diagnostic.get("pid")
    if desired != "Running":
        return False, "llm.workbench.runtime_unavailable"
    if phase in {"Stopped", "Stopping", "RestartExhausted"}:
        return False, "llm.workbench.runtime_unavailable"
    if health in {"NotApplicable", "Degraded", "Unhealthy"}:
        return False, "llm.workbench.runtime_unavailable"
    if phase == "Running" and health == "Healthy":
        if not isinstance(pid, int) or isinstance(pid, bool) or pid <= 0:
            return False, "llm.workbench.diagnostics_invalid"
        return True, None
    if phase not in {"Starting", "RestartBackoff", "Running"}:
        return False, "llm.workbench.diagnostics_invalid"
    if health not in {"Pending", "Healthy"}:
        return False, "llm.workbench.diagnostics_invalid"
    return False, None


def assert_fresh_data_root(data_root: Path) -> None:
    forbidden = [
        data_root / "system/resource-manager/imports",
        data_root / "system/agent-bridge/import-inbox",
    ]
    for path in forbidden:
        if path.exists() and any(path.iterdir()):
            raise ValueError(f"isolated data root already contains resource test state: {path}")


def prepare_mixed_directory_fixture(
    data_root: Path, source_fixture: Path, directory_name: str
) -> tuple[Path, list[FileFence]]:
    if not directory_name or any(character in directory_name for character in "/\\:"):
        raise ValueError("inbox directory name must be one segment")
    fences = inventory(source_fixture)
    inbox_target = data_root / "system/agent-bridge/import-inbox" / directory_name
    if inbox_target.exists():
        raise ValueError("inbox target already exists; use a fresh fixture name")
    inbox_target.mkdir(parents=True)
    for fence in fences:
        source = source_fixture / Path(fence.relative_path)
        target = inbox_target / Path(fence.relative_path)
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target)
        if sha256_file(target) != fence.sha256:
            raise ContractFailure("fixture copy digest mismatch")
    return inbox_target, fences


def managed_import_root(data_root: Path, directory_name: str, expected: list[FileFence]) -> Path:
    imports = data_root / "system/resource-manager/imports"
    candidates: list[Path] = []
    if imports.is_dir():
        for path in imports.rglob("managed"):
            if not path.is_dir() or path.is_symlink():
                continue
            try:
                if inventory_fenced_files(path, expected) == expected:
                    candidates.append(path)
            except (ValueError, ContractFailure):
                continue
    if len(candidates) != 1:
        raise ContractFailure(
            f"{directory_name}: expected exactly one managed copy, found {len(candidates)}"
        )
    return candidates[0]


def bounded_poll(
    *,
    label: str,
    timeout_seconds: int,
    poll: Callable[[], tuple[Any, int]],
    done: Callable[[Any], bool],
    fail: Callable[[Any], str | None],
    evidence: EvidenceLog,
) -> Any:
    deadline = time.monotonic() + timeout_seconds
    attempts = 0
    while True:
        value, recommended_ms = poll()
        attempts += 1
        error = fail(value)
        if error is not None:
            evidence.write(label, "FAIL", attempt=attempts, error_code=error, response=value)
            raise ContractFailure(f"{label}: {error}")
        if done(value):
            evidence.write(label, "PASS", attempt=attempts, response=value)
            return value
        if time.monotonic() >= deadline:
            evidence.write(label, "FAIL", attempt=attempts, error_code="e2e.poll_timeout")
            raise ContractFailure(f"{label}: e2e.poll_timeout")
        delay_ms = min(max(recommended_ms, 100), 5_000)
        time.sleep(delay_ms / 1_000)


def stage1_structure_decisions(review: dict[str, Any]) -> list[dict[str, Any]]:
    decisions: list[dict[str, Any]] = []
    for projection in review.get("stage1_direct_structure_reviews", []):
        binding = projection["review_binding"]
        candidates = projection.get("candidates", [])
        if not candidates:
            raise ContractFailure("stage1 structure review has no candidates")
        decisions.append(
            {
                "entry_id": binding["entry_id"],
                "unit_id": binding["unit_id"],
                "payload_sha256": binding["payload_sha256"],
                "session_id": projection["session_id"],
                "generation": projection["generation"],
                "target_id": "package-root",
                "decision": {
                    "kind": "structure",
                    "source_draft_revision": projection["source_draft_revision"],
                    "structure_decisions": [
                        {"action": "keep", "candidate_id": candidate["candidate_id"]}
                        for candidate in candidates
                    ],
                    "operator_revision": binding["operator_revision"],
                },
            }
        )
    return decisions


def stage1_identity_decision(target: dict[str, Any], mechanical_label: str) -> dict[str, Any]:
    verified = target.get("identity_verification_candidate")
    candidate = target.get("identity_candidate")
    if target.get("identity_verification") == "needs_review" and isinstance(verified, dict):
        return {"kind": "replace", "value": verified}
    if (
        target.get("identity_state") == "confirmed"
        and isinstance(candidate, dict)
        and target.get("identity_verification_sources")
    ):
        return {"kind": "use_research"}
    if isinstance(candidate, dict):
        return {"kind": "replace", "value": candidate}
    return {
        "kind": "replace",
        "value": {
            "display_name": mechanical_label,
            "review_basis": "native_e2e_manual_identity_confirmation",
        },
    }


def stage1_classification_decision(
    target: dict[str, Any], projection: dict[str, Any]
) -> dict[str, Any]:
    verified = target.get("classification_verification_id")
    if target.get("classification_verification") == "needs_review" and verified:
        return {"kind": "replace", "classification_id": verified}
    classification_id = target.get("classification_id")
    if (
        target.get("classification_state") == "known"
        and classification_id
        and target.get("classification_verification_sources")
    ):
        return {"kind": "use_research"}
    definitions = projection.get("frozen_schema", {}).get("classification_definitions", [])
    if not classification_id:
        wanted = "resource.package" if target.get("target_kind") == "package" else None
        matching = [
            item.get("classification_id")
            for item in definitions
            if wanted is None or item.get("classification_id") == wanted
        ]
        classification_id = next((item for item in matching if item), None)
    if not classification_id:
        raise ContractFailure("stage1 target has no allowed classification")
    return {"kind": "replace", "classification_id": classification_id}


def stage1_field_decision(
    field: dict[str, Any], field_contracts: dict[str, dict[str, Any]]
) -> dict[str, Any]:
    if (
        field.get("verification_state") == "needs_review"
        and field.get("verified_value") is not None
    ):
        decision = {"kind": "use_verification"}
    elif field.get("research_state") == "known" and field.get("candidate_value") is not None:
        decision = {"kind": "use_research"}
    elif field_contracts.get(field["field_id"], {}).get("unknown_policy") != "forbidden":
        decision = {"kind": "not_available"}
    else:
        raise ContractFailure(f"stage1 field {field['field_id']} has no publishable value")
    return {"field_id": field["field_id"], "decision": decision}


def stage1_fact_decisions(
    review: dict[str, Any], *, target_kind: str | None = None
) -> list[dict[str, Any]]:
    decisions: list[dict[str, Any]] = []
    for projection in review.get("stage1_direct_reviews", []):
        field_contracts = {
            item["field_id"]: item
            for item in projection.get("frozen_schema", {}).get("field_contracts", [])
        }
        for unit in projection.get("units", []):
            binding = unit.get("review_binding")
            if not isinstance(binding, dict):
                raise ContractFailure("stage1 review unit has no native queue binding")
            target = unit["fact"]["target"]
            if target_kind is not None and target.get("target_kind") != target_kind:
                continue
            decisions.append(
                {
                    "entry_id": binding["entry_id"],
                    "unit_id": binding["unit_id"],
                    "payload_sha256": binding["payload_sha256"],
                    "session_id": projection["session_id"],
                    "generation": projection["generation"],
                    "target_id": target["target_id"],
                    "decision": {
                        "kind": "fact",
                        "confirmed_draft_revision": target["source_draft_revision"],
                        "identity_decision": stage1_identity_decision(
                            target, unit["boundary"]["mechanical_label"]
                        ),
                        "classification_decision": stage1_classification_decision(
                            target, projection
                        ),
                        "field_decisions": [
                            stage1_field_decision(field, field_contracts)
                            for field in unit["fact"].get("fields", [])
                        ],
                        "operator_revision": binding["operator_revision"],
                        "reviewed_record_sha256": None,
                    },
                }
            )
    return decisions


def review_list_body(stage: str, resource_id: int) -> dict[str, Any]:
    return {
        "stages": [stage],
        "states": ["pending", "publishing", "published", "integrity_blocked"],
        "resource_id": resource_id,
        "item_id": None,
        "classification_id": None,
        "pipeline_id": None,
        "has_anomaly": None,
        "page_size": 100,
        "before": None,
    }


def stage2_task_list_body(resource_id: int) -> dict[str, Any]:
    return {
        "resource_id": resource_id,
        "states": [],
        "stages": ["stage2"],
        "attention": [],
        "page_size": 100,
        "before": None,
    }


def stage2_tasks_for_items(
    task_page: dict[str, Any],
    resource_id: int,
    item_ids: list[str],
    excluded_task_ids: set[str] | None = None,
) -> dict[str, dict[str, Any]]:
    excluded = excluded_task_ids or set()
    expected = set(item_ids)
    if len(expected) != len(item_ids):
        raise ContractFailure("Stage2 task lookup requires unique item IDs")
    matches: dict[str, dict[str, Any]] = {}
    for task in task_page.get("entries", []):
        subject = task.get("subject", {})
        item_id = subject.get("item_id") if subject.get("kind") == "item" else None
        if (
            task.get("task_id") in excluded
            or task.get("resource_id") != resource_id
            or task.get("stage") != "stage2"
            or task.get("source_kind") != "stage2_session"
            or item_id not in expected
        ):
            continue
        if item_id in matches:
            raise ContractFailure(f"Stage2 task projection is ambiguous for item {item_id}")
        matches[item_id] = task
    return matches


def load_review_detail(
    project_root: Path, endpoint_file: Path, review_id: str
) -> dict[str, Any]:
    return result_of(
        bridge_call(project_root, endpoint_file, "review-detail", "--review-id", review_id),
        "review-detail",
    )


def load_review_publication_event(
    project_root: Path, endpoint_file: Path, review_id: str
) -> dict[str, Any]:
    page = result_of(
        call_json(
            project_root,
            endpoint_file,
            "review-events",
            {"review_id": review_id, "page_size": 100, "after": None},
        ),
        "review-events",
    )
    published = [item for item in page.get("entries", []) if item.get("kind") == "published"]
    if len(published) != 1 or not published[0].get("payload_sha256"):
        raise ContractFailure("unified review has no exact published receipt event")
    return published[0]


def save_and_publish_review(
    *,
    project_root: Path,
    endpoint_file: Path,
    detail: dict[str, Any],
    payload: dict[str, Any],
    evidence: EvidenceLog,
    label: str,
) -> dict[str, Any]:
    header = detail["header"]
    review_id = str(header["review_id"])
    claimed = result_of(
        bridge_call(
            project_root,
            endpoint_file,
            "review-claim",
            "--review-id",
            review_id,
            "--expected-revision",
            str(header["revision"]),
            "--lease-duration-ms",
            "300000",
        ),
        "review-claim",
    )
    evidence.write(f"{label}.claim", "PASS", header=claimed)
    claimed_detail = load_review_detail(project_root, endpoint_file, review_id)
    claimed_header = claimed_detail["header"]
    if claimed_header.get("claimed_by") is None:
        raise ContractFailure(f"{label}: claim was not visible on native readback")
    evidence.write(f"{label}.claim_readback", "PASS", header=claimed_header)
    draft_request = {
        "review_id": review_id,
        "candidate_sha256": claimed_header["candidate_sha256"],
        "expected_draft_revision": claimed_header["draft_revision"],
        "draft_revision": claimed_header["draft_revision"] + 1,
        "payload": payload,
    }
    saved = result_of(
        call_json(project_root, endpoint_file, "review-draft-save", draft_request),
        "review-draft-save",
    )
    evidence.write(f"{label}.draft", "PASS", header=saved)
    saved_detail = load_review_detail(project_root, endpoint_file, review_id)
    saved_header = saved_detail["header"]
    if saved_header.get("draft_revision") != draft_request["draft_revision"]:
        raise ContractFailure(f"{label}: draft revision was not visible on native readback")
    evidence.write(f"{label}.draft_readback", "PASS", header=saved_header)
    publish_arguments = [
        "--review-id",
        review_id,
        "--expected-revision",
        str(saved_header["revision"]),
        "--expected-draft-revision",
        str(saved_header["draft_revision"]),
        "--expected-decision-revision",
        str(saved_header["decision_revision"]),
        "--expected-publication-revision",
        str(saved_header["publication_revision"]),
    ]
    published = result_of(
        bridge_call(project_root, endpoint_file, "review-publish", *publish_arguments),
        "review-publish",
    )
    published_detail = load_review_detail(project_root, endpoint_file, review_id)
    published_header = published_detail["header"]
    if published_header.get("state") != "published":
        raise ContractFailure(f"{label}: publication did not reach published")
    if published_header.get("publication_revision", 0) <= saved_header.get(
        "publication_revision", 0
    ):
        raise ContractFailure(f"{label}: publication revision did not advance")
    receipt_event = load_review_publication_event(
        project_root, endpoint_file, review_id
    )
    if receipt_event.get("publication_revision") != published_header.get(
        "publication_revision"
    ):
        raise ContractFailure(f"{label}: published receipt revision mismatch")
    evidence.write(
        f"{label}.publish",
        "PASS",
        command_result=published,
        readback=published_detail,
        exact_receipt_event=receipt_event,
    )
    return published_detail


def stage2_draft_payload(detail: dict[str, Any]) -> dict[str, Any]:
    payload = detail["payload"]
    if payload.get("kind") != "stage2_information":
        raise ContractFailure("unified review is not a Stage2 information payload")
    inner = payload["payload"]
    pending = inner["pending"]
    header = detail["header"]
    decisions = []
    for field in pending.get("fields", []):
        if field.get("verification_status") == "pending":
            raise ContractFailure(f"stage2 field {field['field_id']} verification is pending")
        candidate_status = field["candidate_status"]
        if candidate_status == "present" and field.get("candidate_values"):
            decision = "accept_candidate"
            reason = "native_e2e_accept_candidate"
        elif candidate_status == "not_applicable":
            decision = "not_applicable"
            reason = "native_e2e_not_applicable"
        elif candidate_status == "unknown" and field["field_contract"].get(
            "unknown_policy"
        ) != "forbidden":
            decision = "accept_unknown"
            reason = "native_e2e_accept_unknown"
        else:
            raise ContractFailure(
                f"stage2 field {field['field_id']} has no publishable candidate"
            )
        decisions.append(
            {
                "field_id": field["field_id"],
                "decision": decision,
                "replacement_values": [],
                "replacement_source_refs": [],
                "reason": reason,
            }
        )
    draft = {
        "pending_id": pending["pending_id"],
        "expected_pending_revision": header["pending_revision"],
        "draft_revision": header["draft_revision"] + 1,
        "classification_id": pending["classification_id"],
        "classification_explanation": pending["classification_explanation"],
        "field_decisions": decisions,
    }
    return {"kind": "stage2_information", "payload": draft}


def stage3_draft_payload(detail: dict[str, Any]) -> dict[str, Any]:
    payload = detail["payload"]
    if payload.get("kind") != "stage3_corpus":
        raise ContractFailure("unified review is not a Stage3 corpus payload")
    inner = payload["payload"]
    pending = inner["pending"]
    candidate = inner["candidate"]
    if candidate.get("state") != "ready":
        raise ContractFailure("Stage3 candidate is not ready")
    if candidate.get("manifest_sha256") != pending.get("candidate_manifest_sha256"):
        raise ContractFailure("Stage3 candidate manifest fence changed")
    draft = {
        "pending_id": pending["pending_id"],
        "candidate_manifest_sha256": candidate["manifest_sha256"],
        "decision": "publish_test_corpus",
        "reason_code": "native_e2e_accept",
        "note": "accepted by native Stage1-to-Stage3 acceptance harness",
    }
    return {"kind": "stage3_corpus", "payload": draft}


def parser_arguments() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-root", required=True, type=Path)
    parser.add_argument("--fixture-root", required=True, type=Path)
    parser.add_argument("--evidence-jsonl", required=True, type=Path)
    parser.add_argument("--inbox-directory-name", default="native-e2e-mixed-fixture")
    parser.add_argument("--timeout-seconds", type=int, default=DEFAULT_TIMEOUT_SECONDS)
    parser.add_argument(
        "--workbench-timeout-seconds",
        type=int,
        default=DEFAULT_WORKBENCH_TIMEOUT_SECONDS,
    )
    parser.add_argument(
        "--query-text",
        default="YICHEN_NATIVE_E2E_TEST_CORPUS_SENTINEL",
        help="unique text which must occur in the eligible UTF-8 fixture",
    )
    parser.add_argument("--prepare-only", action="store_true")
    return parser


def run(args: argparse.Namespace, evidence: EvidenceLog) -> dict[str, Any]:
    if args.timeout_seconds < 30 or args.timeout_seconds > 7_200:
        raise ValueError("timeout must be between 30 and 7200 seconds")
    if args.workbench_timeout_seconds < 10 or args.workbench_timeout_seconds > 600:
        raise ValueError("workbench timeout must be between 10 and 600 seconds")
    data_root, endpoint_file = require_fresh_isolated_candidate(args.candidate_root)
    project_root = data_root.parent
    assert_fresh_data_root(data_root)
    status = result_of(bridge_call(project_root, endpoint_file, "status"), "status")
    actual_root = Path(status["data_root"]).resolve(strict=True)
    if actual_root != data_root.resolve(strict=True):
        raise ValueError("Agent Bridge data root is not the exact candidate-local data root")
    evidence.write("identity", "PASS", candidate_root=str(project_root), status=status)

    def poll_workbench() -> tuple[dict[str, Any], int]:
        diagnostic = result_of(
            bridge_call(project_root, endpoint_file, "workbench-diagnostics"),
            "workbench-diagnostics",
        )
        return diagnostic, 500

    bounded_poll(
        label="workbench.preflight",
        timeout_seconds=args.workbench_timeout_seconds,
        poll=poll_workbench,
        done=lambda diagnostic: workbench_health_state(diagnostic)[0],
        fail=lambda diagnostic: workbench_health_state(diagnostic)[1],
        evidence=evidence,
    )

    fixture_root = args.fixture_root.resolve(strict=True)
    initial_fixture_fences = inventory(fixture_root)
    validate_mixed_fixture(fixture_root, initial_fixture_fences, args.query_text)
    inbox, source_fences = prepare_mixed_directory_fixture(
        data_root, fixture_root, args.inbox_directory_name
    )
    request = {
        "expected_file_count": len(source_fences),
        "expected_total_size_bytes": sum(item.size_bytes for item in source_fences),
        "files": [
            {
                "relative_path": item.relative_path,
                "expected_size_bytes": item.size_bytes,
                "expected_sha256": item.sha256,
            }
            for item in source_fences
        ],
    }
    imported = result_of(
        bridge_call(
            project_root,
            endpoint_file,
            "test-directory-import",
            "--inbox-directory-name",
            args.inbox_directory_name,
            "--request-json",
            json.dumps(request, separators=(",", ":")),
        ),
        "test-directory-import",
    )
    if inventory(inbox) != source_fences:
        raise ContractFailure("ingress mutated the private inbox source")
    expected_manifest = [asdict(item) for item in source_fences]
    if imported.get("managed_copy_manifest") != expected_manifest:
        raise ContractFailure("managed-copy proof does not match the source manifest")
    managed_root = managed_import_root(data_root, args.inbox_directory_name, source_fences)
    managed_fences = inventory_fenced_files(managed_root, source_fences)
    evidence.write("ingress", "PASS", result=imported, source_manifest=expected_manifest)
    if args.prepare_only:
        return {"ingress": "PASS", "stage1_to_stage3": "NOT_RUN"}

    entry_id = imported["entry_id"]
    resource_id = imported["resource_id"]
    ready = result_of(bridge_call(project_root, endpoint_file, "ready"), "ready")
    resource = next(
        (item for item in ready.get("resources", []) if item.get("entry_id") == entry_id),
        None,
    )
    if resource is None or resource.get("record_revision") != imported.get("record_revision"):
        raise ContractFailure("imported resource is absent from the native ready snapshot")
    force_request = {
        "selections": [
            {"entry_id": entry_id, "expected_revision": resource["record_revision"]}
        ],
        "prompt": "",
        "execution_mode": "automatic",
        "force": True,
        "expected_scheme_revision": ready["scheme_revision"],
        "expected_binding_revision": ready["binding_revision"],
    }
    forced = result_of(call_json(project_root, endpoint_file, "force", force_request), "force")
    batch_id = forced["batch"]["batch_id"]
    evidence.write("stage1.start", "PASS", batch_id=batch_id, result=forced)

    def poll_stage1() -> tuple[dict[str, Any], int]:
        activity = result_of(
            bridge_call(project_root, endpoint_file, "activity"), "activity"
        )
        batch_activity = next(
            (
                item
                for item in activity.get("activities", [])
                if item.get("batch", {}).get("batch_id") == batch_id
            ),
            None,
        )
        review = result_of(
            bridge_call(
                project_root,
                endpoint_file,
                "stage1-review-load",
                "--entry-id",
                entry_id,
                "--limit",
                "256",
            ),
            "stage1-review-load",
        )
        if review.get("invalid_entries"):
            review["_fatal_error"] = "resource.review.record_schema_invalid"
        if batch_activity is not None:
            batch_status = batch_activity.get("batch", {}).get("status")
            if batch_status in {"failed", "cancelled"}:
                stable_code = next(
                    (
                        run.get("last_feedback_code")
                        for run in batch_activity.get("run_progress", [])
                        if run.get("last_feedback_code")
                    ),
                    None,
                )
                review["_fatal_error"] = stable_code or f"resource.index.{batch_status}"
            review["_batch_activity"] = batch_activity
        return review, int(activity.get("recommended_poll_after_ms", 500))

    stage1_review = bounded_poll(
        label="stage1.review_ready",
        timeout_seconds=args.timeout_seconds,
        poll=poll_stage1,
        done=lambda value: bool(
            value.get("stage1_direct_reviews")
            or value.get("stage1_direct_structure_reviews")
        ),
        fail=lambda value: value.get("_fatal_error"),
        evidence=evidence,
    )
    structure = stage1_structure_decisions(stage1_review)
    if structure:
        structure_result = result_of(
            call_json(
                project_root,
                endpoint_file,
                "stage1-review-save",
                {"units": [], "stage1_direct_decisions": structure},
            ),
            "stage1-review-save",
        )
        evidence.write("stage1.structure_publish", "PASS", result=structure_result)
        stage1_review = bounded_poll(
            label="stage1.fact_review_ready",
            timeout_seconds=args.timeout_seconds,
            poll=poll_stage1,
            done=lambda value: bool(value.get("stage1_direct_reviews")),
            fail=lambda value: value.get("_fatal_error"),
            evidence=evidence,
        )

    stage1_publish_deadline = time.monotonic() + args.timeout_seconds
    seen_stage1_fences: set[tuple[tuple[str, str, int], ...]] = set()
    while True:
        item_decisions = stage1_fact_decisions(stage1_review, target_kind="item")
        decisions = item_decisions or stage1_fact_decisions(
            stage1_review, target_kind="package"
        )
        if not decisions:
            break
        if time.monotonic() >= stage1_publish_deadline:
            raise ContractFailure("stage1.publish: e2e.poll_timeout")
        queue_fence = tuple(
            sorted(
                (
                    str(item["unit_id"]),
                    str(item["payload_sha256"]),
                    int(item["decision"]["operator_revision"]),
                )
                for item in decisions
            )
        )
        if queue_fence in seen_stage1_fences:
            raise ContractFailure("stage1.publish: resource.review.no_progress")
        seen_stage1_fences.add(queue_fence)
        save_result = result_of(
            call_json(
                project_root,
                endpoint_file,
                "stage1-review-save",
                {"units": [], "stage1_direct_decisions": decisions},
            ),
            "stage1-review-save",
        )
        outcomes = save_result.get("stage1_direct_outcomes", [])
        if any(item.get("status") in {"conflict", "failed"} for item in outcomes):
            raise ContractFailure("Stage1 formal publication returned conflict or failed")
        evidence.write(
            "stage1.fact_publish",
            "PASS",
            target_kind="item" if item_decisions else "package",
            result=save_result,
        )
        stage1_review = result_of(
            bridge_call(
                project_root,
                endpoint_file,
                "stage1-review-load",
                "--entry-id",
                entry_id,
                "--limit",
                "256",
            ),
            "stage1-review-load",
        )
        if not stage1_review.get("review_required"):
            break
    if stage1_review.get("review_required"):
        raise ContractFailure("Stage1 review queue did not drain after formal publication")
    ready_after_stage1 = result_of(bridge_call(project_root, endpoint_file, "ready"), "ready")
    published_resource = next(
        item for item in ready_after_stage1["resources"] if item["entry_id"] == entry_id
    )
    items = published_resource.get("items", [])
    if not items:
        raise ContractFailure("Stage1 publication produced no durable item roster")
    evidence.write("stage1.complete", "PASS", resource=published_resource)

    stage2_item = next(
        (
            item
            for item in items
            if item.get("stage1_classification_id")
            and item["stage1_classification_id"] != "resource.package"
        ),
        None,
    )
    if stage2_item is None:
        raise ContractFailure("published roster has no Stage2-routable item")
    stage2_task_request = stage2_task_list_body(resource_id)
    stage2_tasks_before = result_of(
        call_json(
            project_root,
            endpoint_file,
            "resource-control-plane-task-list",
            stage2_task_request,
        ),
        "resource-control-plane-task-list",
    )
    prior_stage2_task_ids = {
        str(task["task_id"])
        for task in stage2_tasks_before.get("entries", [])
        if task.get("task_id") is not None
    }
    stage2_started = result_of(
        bridge_call(
            project_root,
            endpoint_file,
            "stage2-start",
            "--request-json",
            json.dumps(
                {
                    "selections": [
                        {
                            "entry_id": entry_id,
                            "expected_revision": published_resource["record_revision"],
                            "target_item_ids": [stage2_item["item_id"]],
                        }
                    ]
                },
                separators=(",", ":"),
            ),
        ),
        "stage2-start",
    )
    expected_start_counts = {
        "started_item_count": 1,
        "skipped_completed_item_count": 0,
        "skipped_stage1_required_item_count": 0,
        "skipped_unsupported_item_count": 0,
    }
    if any(stage2_started.get(key) != value for key, value in expected_start_counts.items()):
        raise ContractFailure(f"Stage2 batch start counts are unexpected: {stage2_started}")
    evidence.write("stage2.start", "PASS", result=stage2_started)

    def poll_stage2_task() -> tuple[dict[str, Any], int]:
        page = result_of(
            call_json(
                project_root,
                endpoint_file,
                "resource-control-plane-task-list",
                stage2_task_request,
            ),
            "resource-control-plane-task-list",
        )
        matches = stage2_tasks_for_items(
            page,
            resource_id,
            [stage2_item["item_id"]],
            prior_stage2_task_ids,
        )
        return {"page": page, "task": matches.get(stage2_item["item_id"])}, 250

    stage2_task_projection = bounded_poll(
        label="stage2.session_projected",
        timeout_seconds=args.timeout_seconds,
        poll=poll_stage2_task,
        done=lambda value: value.get("task") is not None,
        fail=lambda _value: None,
        evidence=evidence,
    )["task"]
    session_id = stage2_task_projection.get("source_id")
    if not isinstance(session_id, str) or not session_id.isdecimal() or int(session_id) < 1:
        raise ContractFailure("Stage2 task projection omitted its canonical session ID")

    def poll_stage2() -> tuple[dict[str, Any], int]:
        value = result_of(
            bridge_call(
                project_root, endpoint_file, "stage2-status", "--session-id", str(session_id)
            ),
            "stage2-status",
        )
        return value, 750

    bounded_poll(
        label="stage2.review_ready",
        timeout_seconds=args.timeout_seconds,
        poll=poll_stage2,
        done=lambda value: value.get("review") is not None
        and value.get("session", {}).get("state") == "ready_for_review",
        fail=lambda value: (
            value.get("session", {}).get("state")
            if value.get("session", {}).get("state") in TERMINAL_STAGE2_FAILURES
            else None
        ),
        evidence=evidence,
    )
    review_page = result_of(
        call_json(project_root, endpoint_file, "review-list", review_list_body("stage2", resource_id)),
        "review-list",
    )
    stage2_header = next(
        (
            header
            for header in review_page.get("entries", [])
            if header.get("item_id") == stage2_item["item_id"] and header.get("state") == "pending"
        ),
        None,
    )
    if stage2_header is None:
        raise ContractFailure("Stage2 unified review row is missing")
    stage2_detail = load_review_detail(project_root, endpoint_file, stage2_header["review_id"])
    save_and_publish_review(
        project_root=project_root,
        endpoint_file=endpoint_file,
        detail=stage2_detail,
        payload=stage2_draft_payload(stage2_detail),
        evidence=evidence,
        label="stage2.review",
    )
    stage2_published_status = result_of(
        bridge_call(
            project_root, endpoint_file, "stage2-status", "--session-id", str(session_id)
        ),
        "stage2-status",
    )
    stage2_receipt = stage2_published_status.get("review", {}).get("receipt")
    if stage2_receipt is None:
        raise ContractFailure("Stage2 published state omitted its exact stage receipt")
    evidence.write(
        "stage2.complete",
        "PASS",
        session=stage2_published_status.get("session"),
        exact_stage_receipt=stage2_receipt,
    )

    targets = result_of(
        bridge_call(project_root, endpoint_file, "stage3-targets", "--entry-id", entry_id),
        "stage3-targets",
    )
    eligible = [item for item in targets.get("targets", []) if item.get("eligible") is True]
    skipped = [item for item in targets.get("targets", []) if item.get("eligible") is False]
    if not eligible or not skipped:
        raise ContractFailure("Stage3 target projection must contain eligible and skipped items")
    if any(item.get("reason_code") != "resource.stage3.unsupported_file_type" for item in skipped):
        raise ContractFailure("Stage3 skipped item has an unstable reason code")
    if any(item.get("subject", {}).get("kind") != "item" for item in eligible + skipped):
        raise ContractFailure("directory Stage3 targets must be explicit item subjects")
    eligible_ids = {item["subject"]["item_id"] for item in eligible}
    evidence.write("stage3.targets", "PASS", targets=targets)
    settings = result_of(bridge_call(project_root, endpoint_file, "stage3-settings"), "stage3-settings")
    selection = settings.get("default_selection")
    if not isinstance(selection, dict):
        raise ContractFailure("Stage3 settings omitted default_selection")
    query_corpora: list[str] = []
    published_stage3_fences: list[tuple[str, str, str]] = []
    for ordinal, target in enumerate(eligible, start=1):
        subject = target.get("subject", {})
        arguments = [
            "--entry-id",
            entry_id,
            "--selection-json",
            json.dumps(selection, separators=(",", ":")),
        ]
        if subject.get("kind") == "item":
            arguments.extend(["--item-id", subject["item_id"]])
        elif subject.get("kind") != "resource":
            raise ContractFailure("Stage3 target subject is invalid")
        started = result_of(
            bridge_call(project_root, endpoint_file, "stage3-start", *arguments), "stage3-start"
        )
        stage3_session_id = started["session"]["session_id"]
        evidence.write(f"stage3.{ordinal}.start", "PASS", result=started)

        def poll_stage3(session: str = stage3_session_id) -> tuple[dict[str, Any], int]:
            value = result_of(
                bridge_call(
                    project_root, endpoint_file, "stage3-status", "--session-id", session
                ),
                "stage3-status",
            )
            return value, 750

        terminal = bounded_poll(
            label=f"stage3.{ordinal}.review_ready",
            timeout_seconds=args.timeout_seconds,
            poll=poll_stage3,
            done=lambda value: value.get("session", {}).get("state") == "ready_for_review",
            fail=lambda value: (
                value.get("session", {}).get("last_error_code")
                or value.get("session", {}).get("state")
                if value.get("session", {}).get("state") in TERMINAL_STAGE3_FAILURES
                else None
            ),
            evidence=evidence,
        )
        pending_id = started["expected_pending_id"]
        review_page = result_of(
            call_json(
                project_root, endpoint_file, "review-list", review_list_body("stage3", resource_id)
            ),
            "review-list",
        )
        header = next(
            (
                item
                for item in review_page.get("entries", [])
                if item.get("payload_ref") == pending_id and item.get("state") == "pending"
            ),
            None,
        )
        if header is None:
            raise ContractFailure("Stage3 unified review row is missing")
        detail = load_review_detail(project_root, endpoint_file, header["review_id"])
        published = save_and_publish_review(
            project_root=project_root,
            endpoint_file=endpoint_file,
            detail=detail,
            payload=stage3_draft_payload(detail),
            evidence=evidence,
            label=f"stage3.{ordinal}.review",
        )
        if published.get("header", {}).get("payload_ref") != pending_id:
            raise ContractFailure("Stage3 publication readback changed the pending fence")
        published_stage3_fences.append(
            (
                pending_id,
                str(detail["payload"]["payload"]["candidate"]["manifest_sha256"]),
                str(subject.get("item_id", "resource")),
            )
        )
        evidence.write(f"stage3.{ordinal}.complete", "PASS", session=terminal["session"])

    query = result_of(
        bridge_call(
            project_root,
            endpoint_file,
            "stage3-test-query",
            "--query",
            args.query_text,
            "--top-k",
            "10",
            "--no-source-preview",
        ),
        "stage3-test-query",
    )
    hits = query.get("result", {}).get("hits", [])
    if not hits:
        raise ContractFailure("explicit TEST namespace query returned no hit")
    query_corpora.extend(hit["corpus_id"] for hit in hits if isinstance(hit.get("corpus_id"), str))
    if not query_corpora:
        raise ContractFailure("TEST query hits omitted durable corpus identities")
    hit_item_ids = {
        item_id
        for hit in hits
        for item_id in [hit.get("source_locator", {}).get("item_id")]
        if isinstance(item_id, str)
    }
    if hit_item_ids and hit_item_ids.isdisjoint(eligible_ids):
        raise ContractFailure("TEST query hit is outside this run's eligible item subjects")
    evidence.write("stage3.test_query", "PASS", result=query)
    evidence.write(
        "stage3.default_query_isolation",
        "INTERFACE_GAP",
        verified_invariant="Stage3 native publication decision is publish_test_corpus and explicit TEST namespace query returned durable hits",
        missing_operation="the Agent Bridge exposes no ordinary/default namespace query operation for a behavioral empty-result probe",
        corpus_ids=sorted(set(query_corpora)),
        publication_fences=published_stage3_fences,
    )

    if inventory(fixture_root) != source_fences:
        raise ContractFailure("original fixture source changed")
    if inventory(inbox) != source_fences:
        raise ContractFailure("private ingress source changed")
    if inventory_fenced_files(managed_root, source_fences) != managed_fences:
        raise ContractFailure("managed resource source changed")
    evidence.write("source_immutability", "PASS", manifest=expected_manifest)
    evidence.write(
        "restart_recovery",
        "INTERFACE_GAP",
        reason="no verified native graceful desktop shutdown endpoint",
    )
    return {
        "ingress": "PASS",
        "stage1": "PASS",
        "stage2": "PASS",
        "stage3": "PASS",
        "test_query": "PASS",
        "default_query_isolation": "INTERFACE_GAP",
        "source_immutability": "PASS",
        "restart_recovery": "INTERFACE_GAP",
        "entry_id": entry_id,
        "resource_id": resource_id,
        "evidence_jsonl": str(evidence.path.resolve()),
    }


def main() -> int:
    args = parser_arguments().parse_args()
    evidence = EvidenceLog(args.evidence_jsonl.resolve())
    try:
        report = run(args, evidence)
    except Exception as error:
        evidence.write("harness", "FAIL", error_type=type(error).__name__, detail=str(error))
        print(json.dumps({"status": "FAIL", "error": str(error)}, ensure_ascii=False, indent=2))
        return 1
    finally:
        evidence.close()
    print(json.dumps(report, ensure_ascii=False, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
