"""Minimal stdlib client for the YiChen native control bridge.

The bridge is a localhost-only HTTP API exposed by the running desktop app.
Its random port and per-process bearer token are written to:

    <data>/system/agent-bridge/endpoint.json

Usage:
    python bridge_client.py --endpoint-file <path> status
    python bridge_client.py --endpoint-file <path> diagnostics
    python bridge_client.py --endpoint-file <path> component-instances [--instance-id <id>]
    python bridge_client.py --endpoint-file <path> tasks
    python bridge_client.py --endpoint-file <path> task --execution-ref <task_ref>
    python bridge_client.py --endpoint-file <path> workbench-task-cancel --execution-ref <task_ref> --reason <reason>
    python bridge_client.py --endpoint-file <path> beichen-workbench-delivery --execution-ref <task_ref>
    python bridge_client.py --endpoint-file <path> workbench-thread-release --execution-ref <task_ref>
    python bridge_client.py --endpoint-file <path> capability-registry-diagnostics
    python bridge_client.py --endpoint-file <path> cognition-diagnostics
    python bridge_client.py --endpoint-file <path> cognition-chain-capture --request-id <request_id> [--capture-target conversation|formal_commit|recovery_cache]
    python bridge_client.py --endpoint-file <path> cognition-chain --request-id <request_id> [--capture-target conversation|formal_commit|recovery_cache]
    python bridge_client.py --endpoint-file <path> xingshi-formal-run-once --request-id <request_id> --task-kind <kind> --period-key <key>
    python bridge_client.py --endpoint-file <path> xingshi-formal-get --run-id <run_id>
    python bridge_client.py --endpoint-file <path> xingshi-formal-failure-diagnostic --run-id <run_id>
    python bridge_client.py --endpoint-file <path> xingshi-organizer-schedule-status
    python bridge_client.py --endpoint-file <path> xingshi-m01-watermark
    python bridge_client.py --endpoint-file <path> xingshi-formal-integrity --run-id <run_id>
    python bridge_client.py --endpoint-file <path> xingshi-formal-business-query --dataset <dataset>
    python bridge_client.py --endpoint-file <path> personal-link-diagnostics --link-ref <link_ref>
    python bridge_client.py --endpoint-file <path> beichen-runtime-status
    python bridge_client.py --endpoint-file <path> beichen-conversation-sessions-list [--session-state open|closed] [--cursor <cursor>]
    python bridge_client.py --endpoint-file <path> beichen-conversation-sessions-create --mutation-id <id> --title <title>
    python bridge_client.py --endpoint-file <path> beichen-conversation-sessions-rename --mutation-id <id> --session-id <id> --source-workspace-id <id> --expected-revision <revision> --title <title>
    python bridge_client.py --endpoint-file <path> beichen-conversation-sessions-close --mutation-id <id> --session-id <id> --source-workspace-id <id> --expected-revision <revision>
    python bridge_client.py --endpoint-file <path> beichen-conversation-send --request-id conversation-<id> --session-id <id> --text-file <path>
    python bridge_client.py --endpoint-file <path> beichen-conversation-terminal-pull --request-id <id>
    python bridge_client.py --endpoint-file <path> beichen-conversation-terminal-ack --delivery-id <id>
    python bridge_client.py --endpoint-file <path> desktop-exit-plan
    python bridge_client.py --endpoint-file <path> desktop-exit-confirm --request-json '{"confirmation": {...}}'
    python bridge_client.py --endpoint-file <path> beichen-conversation-diagnostics --request-id <request_id> --flow message
    python bridge_client.py --endpoint-file <path> beichen-conversation-trace --request-id <request_id> --flow message --category tools [--cursor <cursor>]
    python bridge_client.py --endpoint-file <path> workbench-diagnostics
    python bridge_client.py --endpoint-file <path> activity
    python bridge_client.py --endpoint-file <path> control
    python bridge_client.py --endpoint-file <path> ready
    python bridge_client.py --endpoint-file <path> resource-use-list
    python bridge_client.py --endpoint-file <path> resource-use-status --use-id <use_id>
    python bridge_client.py --endpoint-file <path> resource-use-prepare --request-json '{"target": {...}, "idempotency_key": "..."}'
    python bridge_client.py --endpoint-file <path> resource-use-commit --use-id <use_id>
    python bridge_client.py --endpoint-file <path> resource-use-cancel --use-id <use_id>
    python bridge_client.py --endpoint-file <path> external-login-status --module-id netmusic_music --provider netease
    python bridge_client.py --endpoint-file <path> external-login-start --module-id netmusic_music --provider netease
    python bridge_client.py --endpoint-file <path> external-login-poll --module-id netmusic_music --provider netease --login-session-id <id>
    python bridge_client.py --endpoint-file <path> external-login-cancel --module-id netmusic_music --provider netease --login-session-id <id>
    python bridge_client.py --endpoint-file <path> start --request-json '<revision-fenced structure-only request>'
    python bridge_client.py --endpoint-file <path> cancel --batch-id <batch_id>
    python bridge_client.py --endpoint-file <path> stage3-settings
    python bridge_client.py --endpoint-file <path> stage3-targets --entry-id <entry_id>
    python bridge_client.py --endpoint-file <path> stage3-classifications
    python bridge_client.py --endpoint-file <path> stage3-bindings
    python bridge_client.py --endpoint-file <path> stage3-binding-set --entry-id <entry_id> --item-id <item_id> (--classification-id <id> | --clear-classification)
    python bridge_client.py --endpoint-file <path> stage3-ocr-capabilities

Only structure judgment starts new resource AI work (stage1_structure_only=true,
execution_mode=facts_only). Use force=true on that same request to rejudge structure.
The legacy force, fact, information, and database build entry points are inactive.
Existing Stage 3 knowledge batches use the shared ``activity`` and ``cancel --batch-id``
commands for observation and cancellation. The obsolete direct-text TEST-corpus
``stage3-start/status/cancel/review-detail/test-query`` commands are not exposed.
    python bridge_client.py --endpoint-file <path> resource-control-plane-list --request-json '{"review_states": [], "review_slots": [], "task_states": [], "task_stages": [], "page_size": 20}'
    python bridge_client.py --endpoint-file <path> resource-control-plane-detail --resource-id <resource_id>
    python bridge_client.py --endpoint-file <path> resource-control-plane-task-list --request-json '{"states": [], "stages": [], "attention": [], "page_size": 20}'
    python bridge_client.py --endpoint-file <path> stage1-review-load --entry-id <entry_id> --limit 64
    python bridge_client.py --endpoint-file <path> stage1-review-save --request-json '{"units": [], "stage1_direct_decisions": [...]}'
    python bridge_client.py --endpoint-file <path> review-list --request-json '{"stages": [], "states": [], "page_size": 20}'
    python bridge_client.py --endpoint-file <path> review-batch-plan --request-json '{"query_sha256": "...", "action": {"kind": "claim", "lease_duration_ms": 300000}, "review_ids": ["1"]}'
    python bridge_client.py --endpoint-file <path> review-batch-execute --plan-sha256 <sha256>
    python bridge_client.py --endpoint-file <path> resource-mutation-plan --request-json '{"expected_catalog_revision": 1, "targets": [...], "operation": {"kind": "split", "outputs": [...]}}'
    python bridge_client.py --endpoint-file <path> resource-mutation-execute --plan-sha256 <sha256>
    python bridge_client.py --endpoint-file <path> review-detail --review-id <review_id>
    python bridge_client.py --endpoint-file <path> review-events --request-json '{"review_id": "1", "page_size": 50}'
    python bridge_client.py --endpoint-file <path> review-claim --review-id <review_id> --expected-revision 1 --lease-duration-ms 300000
    python bridge_client.py --endpoint-file <path> review-release --review-id <review_id> --expected-revision 2
    python bridge_client.py --endpoint-file <path> review-draft-save --request-json '{"...": "..."}'
    python bridge_client.py --endpoint-file <path> workbench-request-failures [--limit 1..8]
"""

from __future__ import annotations

import argparse
import json
import re
import socket
import sys
import time
import unicodedata
from pathlib import Path
from typing import Any
from urllib.parse import quote, urlencode


MAX_RESPONSE_BYTES = 4 * 1024 * 1024
MAX_REVIEW_DRAFT_BODY_BYTES = 512 * 1024
MAX_STAGE1_REVIEW_SAVE_BODY_BYTES = 512 * 1024
MAX_RESOURCE_FILE_IMPORT_BYTES = 64 * 1024 * 1024
MAX_BEICHEN_CONVERSATION_TEXT_BYTES = 32_768
SAFE_ERROR_CODE = re.compile(r"^[a-z][a-z0-9_.-]{1,127}$")
BEICHEN_SESSION_OPTIONS = {
    "beichen-conversation-sessions-list": {"session_state", "cursor"},
    "beichen-conversation-sessions-create": {"mutation_id", "title"},
    "beichen-conversation-sessions-rename": {
        "mutation_id", "session_id", "source_workspace_id", "expected_revision", "title",
    },
    "beichen-conversation-sessions-close": {
        "mutation_id", "session_id", "source_workspace_id", "expected_revision",
    },
}
# Unicode White_Space, matching the native owner and Rust str::trim.
BEICHEN_SESSION_TITLE_TRIM = (
    "\t\n\v\f\r \u0085\u00a0\u1680\u2000\u2001\u2002\u2003\u2004\u2005"
    "\u2006\u2007\u2008\u2009\u200a\u2028\u2029\u202f\u205f\u3000"
)
XINGSHI_FORMAL_TASK_KINDS = (
    "daily_event",
    "daily_cognition_and_temporary_knowledge",
    "daily_relationship_and_organization",
    "weekly_journal",
    "monthly_journal",
    "yearly_journal",
    "monthly_backup",
)
XINGSHI_FORMAL_EVALUATION_DATASETS = (
    "formal_memory",
    "formal_memory_dialogue",
    "event_records",
    "cognition_records",
    "temporary_knowledge",
    "relationship_records",
    "relationship_person_edges",
    "social_organizations",
    "social_organization_memberships",
    "weekly_journals",
    "monthly_journals",
    "yearly_journals",
)


class BridgeRequestError(RuntimeError):
    """Safe request evidence; never includes the endpoint or response body."""

    def __init__(self, code: str, diagnostic: dict[str, Any]) -> None:
        super().__init__(code)
        self.diagnostic = diagnostic


def _safe_exception_type(error: BaseException) -> str:
    name = type(error).__name__
    return name if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]{0,95}", name) else "UnknownError"


def _safe_error_code(value: object, fallback: str) -> str:
    return value if isinstance(value, str) and SAFE_ERROR_CODE.fullmatch(value) else fallback


def _safe_os_number(error: BaseException, field: str) -> int | None:
    value = getattr(error, field, None)
    return value if isinstance(value, int) and not isinstance(value, bool) else None


def _positive_int(value: str) -> int:
    parsed = int(value)
    if parsed < 1:
        raise argparse.ArgumentTypeError("must be a positive integer")
    return parsed


def _nonnegative_int(value: str) -> int:
    parsed = int(value)
    if parsed < 0:
        raise argparse.ArgumentTypeError("must be a nonnegative integer")
    return parsed


def _conversation_request_id(value: str) -> str:
    if (
        not 1 <= len(value) <= 128
        or not value[0].isalnum()
        or not value.isascii()
        or any(not (character.isalnum() or character in "._:-") for character in value)
    ):
        raise argparse.ArgumentTypeError("must be a canonical conversation request ID")
    return value


def _network_timing_command_id(value: str) -> str:
    if (
        not 1 <= len(value) <= 128
        or not (value[0].isalnum() or value[0] == "_")
        or not value.isascii()
        or any(not (character.isalnum() or character in "._:-") for character in value)
    ):
        raise argparse.ArgumentTypeError("must be a canonical network command ID")
    return value


def _xingshi_run_id(value: str) -> str:
    if (
        not 1 <= len(value) <= 160
        or not value[0].isalnum()
        or not value.isascii()
        or any(not (character.isalnum() or character in "-_.:/") for character in value)
    ):
        raise argparse.ArgumentTypeError("must be a canonical XingShi formal run ID")
    return value


def _xingshi_period_key(value: str) -> str:
    if re.fullmatch(r"(?:[0-9]{4}-[0-9]{2}-[0-9]{2}|[0-9]{4}-W[0-9]{2}|[0-9]{4}-[0-9]{2}|[0-9]{4})", value) is None:
        raise argparse.ArgumentTypeError("must be a canonical XingShi formal period key")
    return value


def _require_control_id(parser: argparse.ArgumentParser, label: str, value: str | None) -> str:
    if value is None or not value.strip():
        parser.error(f"{label} is required")
    if len(value.encode("utf-8")) > 512 or any(
        unicodedata.category(character) == "Cc" for character in value
    ):
        parser.error(f"{label} is invalid")
    return value


def _beichen_session_request_body(
    parser: argparse.ArgumentParser, args: argparse.Namespace, action: str,
) -> dict[str, Any]:
    allowed = BEICHEN_SESSION_OPTIONS[args.operation] | {"operation", "endpoint_file"}
    for field, value in vars(args).items():
        if field not in allowed and value != parser.get_default(field):
            parser.error(f"{args.operation} does not accept --{field.replace('_', '-')}")

    if action == "list":
        return {"state": args.session_state or "open", "cursor": args.cursor}

    if args.mutation_id is None or re.fullmatch(r"[0-9a-f]{32}", args.mutation_id) is None:
        parser.error(f"{args.operation} requires --mutation-id with 32 lowercase hexadecimal digits")
    body: dict[str, Any] = {"mutation_id": args.mutation_id}

    if action in {"create", "rename"}:
        title = (args.title or "").strip(BEICHEN_SESSION_TITLE_TRIM)
        if not 1 <= len(title) <= 128 or any(
            ch == "\0" or "\ud800" <= ch <= "\udfff" for ch in title
        ):
            parser.error(f"{args.operation} requires --title with 1..128 characters and no NUL")
        body["title"] = title

    if action == "create":
        body["target"] = {"kind": "beichen"}
    else:
        for flag, value in (
            ("--session-id", args.session_id),
            ("--source-workspace-id", args.source_workspace_id),
        ):
            if value is None or re.fullmatch(r"[!-~]{1,128}", value) is None:
                parser.error(f"{args.operation} requires the returned native {flag}")
        if args.expected_revision is None or args.expected_revision >= (1 << 63):
            parser.error(f"{args.operation} requires --expected-revision in 1..9223372036854775807")
        body["session"] = {
            "authority": "native",
            "source_workspace_id": args.source_workspace_id,
            "conversation_id": args.session_id,
        }
        body["expected_revision"] = args.expected_revision
    return body


def _require_workbench_task_ref(
    parser: argparse.ArgumentParser,
    value: str | None,
) -> str:
    if (
        value is None
        or not value.startswith("task:")
        or len(value) != 69
        or any(character not in "0123456789abcdef" for character in value[5:])
    ):
        parser.error("workbench-task-cancel requires a canonical --execution-ref")
    return value


def _require_workbench_task_cancel_reason(
    parser: argparse.ArgumentParser,
    value: str | None,
) -> str:
    if (
        value is None
        or value != value.strip()
        or not 1 <= len(value) <= 2_048
        or any(ord(character) < 32 or 127 <= ord(character) <= 159 for character in value)
    ):
        parser.error("workbench-task-cancel requires a trimmed --reason of 1..2048 characters")
    return value


def _require_import_inbox_file_name(
    parser: argparse.ArgumentParser,
    value: str | None,
) -> str:
    if (
        value is None
        or not value
        or len(value.encode("utf-8")) > 255
        or value in {".", ".."}
        or any(character in value for character in "/\\:")
        or any(unicodedata.category(character) == "Cc" for character in value)
    ):
        parser.error("file-import requires a valid single-segment --inbox-file-name")
    return value


def _require_sha256_value(
    parser: argparse.ArgumentParser,
    label: str,
    value: str | None,
) -> str:
    if value is None or len(value) != 64 or any(
        character not in "0123456789abcdef" for character in value
    ):
        parser.error(f"{label} requires a lowercase 64-hex digest")
    return value


def _require_sha256(parser: argparse.ArgumentParser, value: str | None) -> str:
    return _require_sha256_value(parser, "file-import --expected-sha256", value)


def _test_directory_import_body(
    parser: argparse.ArgumentParser,
    inbox_directory_name: str | None,
    raw_manifest: str | None,
) -> dict[str, Any]:
    directory_name = _require_import_inbox_file_name(parser, inbox_directory_name)
    manifest = _parse_json_object(
        parser, "test-directory-import --request-json", raw_manifest
    )
    if set(manifest) != {"expected_file_count", "expected_total_size_bytes", "files"}:
        parser.error(
            "test-directory-import --request-json requires only "
            "expected_file_count, expected_total_size_bytes, and files"
        )
    return {"inbox_directory_name": directory_name, **manifest}


def _require_positive_numeric_id(
    parser: argparse.ArgumentParser,
    label: str,
    value: str | None,
) -> int:
    if value is None:
        parser.error(f"{label} is required")
    try:
        parsed = int(value)
    except ValueError:
        parser.error(f"{label} must be a positive integer")
    if parsed < 1:
        parser.error(f"{label} must be a positive integer")
    return parsed


def _review_lease_ms(value: str) -> int:
    parsed = _positive_int(value)
    if parsed > 86_400_000:
        raise argparse.ArgumentTypeError("must not exceed 86400000")
    return parsed


def _review_fence_body(
    parser: argparse.ArgumentParser,
    operation: str,
    args: argparse.Namespace,
) -> dict[str, Any]:
    review_id = _require_control_id(parser, "--review-id", args.review_id)
    values = {
        "expected_revision": args.expected_revision,
        "expected_draft_revision": args.expected_draft_revision,
        "expected_decision_revision": args.expected_decision_revision,
        "expected_publication_revision": args.expected_publication_revision,
    }
    missing = [name for name, value in values.items() if value is None]
    if missing:
        parser.error(f"{operation} requires " + ", ".join(f"--{name.replace('_', '-')}" for name in missing))
    return {"review_id": review_id, **values}


def _parse_json_object(
    parser: argparse.ArgumentParser,
    label: str,
    raw: str | None,
) -> dict[str, Any]:
    if raw is None:
        parser.error(f"{label} is required")
    try:
        value = json.loads(raw)
    except (TypeError, json.JSONDecodeError):
        parser.error(f"{label} must be valid JSON")
    if not isinstance(value, dict):
        parser.error(f"{label} must encode one JSON object")
    return value


def _stage2_start_body(
    parser: argparse.ArgumentParser,
    raw: str | None,
) -> dict[str, Any]:
    label = "stage2-start --request-json"
    body = _parse_json_object(parser, label, raw)
    if set(body) != {"selections"}:
        parser.error(f"{label} requires only selections")
    selections = body["selections"]
    if not isinstance(selections, list) or not 1 <= len(selections) <= 512:
        parser.error(f"{label} selections must contain between 1 and 512 packages")

    previous_entry_id: str | None = None
    for selection in selections:
        if not isinstance(selection, dict) or set(selection) != {
            "entry_id",
            "expected_revision",
            "target_item_ids",
        }:
            parser.error(
                f"{label} selections require entry_id, expected_revision, and target_item_ids"
            )
        entry_id = selection["entry_id"]
        expected_revision = selection["expected_revision"]
        target_item_ids = selection["target_item_ids"]
        if (
            not isinstance(entry_id, str)
            or not entry_id
            or len(entry_id) > 128
            or not entry_id.isascii()
            or any(character.isspace() for character in entry_id)
        ):
            parser.error(f"{label} contains an invalid entry_id")
        if previous_entry_id is not None and previous_entry_id >= entry_id:
            parser.error(f"{label} selections must be strictly sorted by entry_id")
        previous_entry_id = entry_id
        if (
            isinstance(expected_revision, bool)
            or not isinstance(expected_revision, int)
            or not 1 <= expected_revision <= (1 << 64) - 1
        ):
            parser.error(f"{label} requires a positive expected_revision")
        if not isinstance(target_item_ids, list) or len(target_item_ids) > 16_384:
            parser.error(f"{label} target_item_ids exceeds the contract limit")
        previous_item_id: str | None = None
        for item_id in target_item_ids:
            if (
                not isinstance(item_id, str)
                or not item_id
                or len(item_id) > 128
                or not item_id.isascii()
                or any(character.isspace() for character in item_id)
            ):
                parser.error(f"{label} contains an invalid target_item_id")
            if previous_item_id is not None and previous_item_id >= item_id:
                parser.error(
                    f"{label} target_item_ids must be strictly sorted and unique"
                )
            previous_item_id = item_id
    return body


def _reject_client_authority(
    parser: argparse.ArgumentParser,
    label: str,
    value: dict[str, Any],
) -> None:
    forbidden = {
        "owner_id",
        "actor_id",
        "claimed_by",
        "claimed_at_unix_ms",
        "released_at_unix_ms",
        "updated_at_unix_ms",
    }
    supplied = sorted(forbidden.intersection(value))
    if supplied:
        parser.error(f"{label} cannot set desktop-owned fields: {', '.join(supplied)}")


def _reject_control_plane_authority(
    parser: argparse.ArgumentParser,
    label: str,
    value: dict[str, Any],
) -> None:
    forbidden = {
        "owner_id",
        "actor_id",
        "person_id",
        "workspace_id",
        "now_unix_ms",
        "current_time_unix_ms",
        "requested_at_unix_ms",
    }
    supplied: set[str] = set()

    def visit(node: Any) -> None:
        if isinstance(node, dict):
            for key, child in node.items():
                if key in forbidden:
                    supplied.add(key)
                visit(child)
        elif isinstance(node, list):
            for child in node:
                visit(child)

    visit(value)
    if supplied:
        parser.error(f"{label} cannot set desktop-owned fields: {', '.join(sorted(supplied))}")


def _reject_batch_authority(
    parser: argparse.ArgumentParser,
    label: str,
    value: dict[str, Any],
) -> None:
    forbidden = {"owner_id", "actor_id", "person_id", "workspace_id"}
    supplied: set[str] = set()

    def visit(node: Any) -> None:
        if isinstance(node, dict):
            for key, child in node.items():
                if key in forbidden or key.endswith("_unix_ms"):
                    supplied.add(key)
                visit(child)
        elif isinstance(node, list):
            for child in node:
                visit(child)

    visit(value)
    if supplied:
        parser.error(f"{label} cannot set desktop-owned fields: {', '.join(sorted(supplied))}")


def _reject_mutation_authority(
    parser: argparse.ArgumentParser,
    label: str,
    value: dict[str, Any],
) -> None:
    exact_forbidden = {
        "plan",
        "plan_sha256",
        "owner_id",
        "actor_id",
        "person_id",
        "workspace_id",
        "identity",
        "source_identity",
        "target_identity",
        "source_authority",
        "path",
        "absolute_path",
        "container_absolute_path",
        "credential_absolute_path",
        "controlled_file_reference_id",
        "managed_ref",
        "credential_file_name",
        "expected_source_fence_sha256",
        "source_fence_sha256",
        "credential",
        "password",
        "secret",
        "token",
        "api_key",
        "authorization",
    }
    supplied: set[str] = set()

    def visit(node: Any) -> None:
        if isinstance(node, dict):
            for key, child in node.items():
                if (
                    key in exact_forbidden
                    or key.startswith("credential_")
                    or key.startswith("absolute_")
                    or key.endswith("_absolute_path")
                    or key.endswith("_at_unix_ms")
                    or key.endswith("_fence_sha256")
                ):
                    supplied.add(key)
                visit(child)
        elif isinstance(node, list):
            for child in node:
                visit(child)

    visit(value)
    if supplied:
        parser.error(f"{label} cannot set desktop-owned fields: {', '.join(sorted(supplied))}")


def _reject_stage1_review_authority(
    parser: argparse.ArgumentParser,
    label: str,
    value: dict[str, Any],
) -> None:
    exact_forbidden = {
        "owner_id", "actor_id", "person_id", "claimed_by", "reviewed_by",
        "published_by", "decided_by", "now_unix_ms", "current_time_unix_ms",
        "requested_at_unix_ms", "path", "absolute_path",
        "controlled_file_reference_id", "managed_ref", "credential", "password",
        "secret", "token", "api_key", "authorization",
    }
    supplied: set[str] = set()

    def visit(node: Any) -> None:
        if isinstance(node, dict):
            for key, child in node.items():
                if (
                    key in exact_forbidden
                    or key.startswith("credential_")
                    or key.startswith("absolute_")
                    or key.endswith("_absolute_path")
                    or key.endswith("_at_unix_ms")
                ):
                    supplied.add(key)
                visit(child)
        elif isinstance(node, list):
            for child in node:
                visit(child)

    visit(value)
    if supplied:
        parser.error(f"{label} cannot set desktop-owned fields: {', '.join(sorted(supplied))}")


def _stage3_knowledge_start_body(
    parser: argparse.ArgumentParser,
    raw: str | None,
) -> dict[str, Any]:
    label = "stage3-knowledge-start --request-json"
    body = _parse_json_object(parser, label, raw)
    if set(body) != {"selections", "reindex"}:
        parser.error(f"{label} requires exactly selections and reindex")
    selections = body["selections"]
    if (
        not isinstance(selections, list)
        or not 1 <= len(selections) <= 10_000
        or not isinstance(body["reindex"], bool)
    ):
        parser.error(f"{label} has an invalid bounded batch request")

    for index, selection in enumerate(selections):
        item_label = f"{label} selections[{index}]"
        if not isinstance(selection, dict):
            parser.error(f"{item_label} must be an object")
        source_kind = selection.get("source_kind")
        if source_kind == "local":
            if set(selection) - {"source_kind", "entry_id", "selected_item_ids"}:
                parser.error(f"{item_label} contains unknown fields")
            if "entry_id" not in selection or not isinstance(selection["entry_id"], str):
                parser.error(f"{item_label} requires entry_id")
            _require_control_id(parser, f"{item_label}.entry_id", selection["entry_id"])
            selected_item_ids = selection.get("selected_item_ids")
            if selected_item_ids is not None:
                if not isinstance(selected_item_ids, list) or not selected_item_ids:
                    parser.error(f"{item_label}.selected_item_ids must be non-empty or null")
                for item_id in selected_item_ids:
                    if not isinstance(item_id, str):
                        parser.error(f"{item_label}.selected_item_ids must contain strings")
                    _require_control_id(parser, f"{item_label}.selected_item_ids", item_id)
        elif source_kind == "external":
            if set(selection) - {
                "source_kind",
                "module_id",
                "module_resource_id",
                "selected_item_ids",
            }:
                parser.error(f"{item_label} contains unknown fields")
            if (
                "module_id" not in selection
                or not isinstance(selection["module_id"], str)
                or "module_resource_id" not in selection
            ):
                parser.error(f"{item_label} requires module_id and module_resource_id")
            _require_control_id(parser, f"{item_label}.module_id", selection["module_id"])
            module_resource_id = selection["module_resource_id"]
            if (
                not isinstance(module_resource_id, int)
                or isinstance(module_resource_id, bool)
                or module_resource_id < 1
            ):
                parser.error(f"{item_label}.module_resource_id must be positive")
            selected_item_ids = selection.get("selected_item_ids")
            if selected_item_ids is not None:
                if not isinstance(selected_item_ids, list) or not selected_item_ids:
                    parser.error(f"{item_label}.selected_item_ids must be non-empty or null")
                if any(
                    not isinstance(item_id, int)
                    or isinstance(item_id, bool)
                    or item_id < 1
                    for item_id in selected_item_ids
                ):
                    parser.error(
                        f"{item_label}.selected_item_ids must contain positive integers"
                    )
        else:
            parser.error(f"{item_label}.source_kind must be local or external")
    return body


def _read_endpoint(path: Path) -> dict[str, Any]:
    payload = json.loads(path.read_text(encoding="utf-8"))
    port = payload.get("port")
    token = payload.get("token")
    if (
        not isinstance(port, int)
        or isinstance(port, bool)
        or not 1 <= port <= 65535
        or not isinstance(token, str)
        or len(token) != 64
        or any(character not in "0123456789abcdef" for character in token)
    ):
        raise RuntimeError("agent.endpoint_invalid")
    return payload


def _request(
    endpoint: dict[str, Any],
    method: str,
    path: str,
    body: dict[str, Any] | None = None,
) -> dict[str, Any]:
    port = int(endpoint["port"])
    token = str(endpoint["token"])
    body_bytes = json.dumps(body, ensure_ascii=False).encode("utf-8") if body is not None else b""
    head = (
        f"{method} {path} HTTP/1.1\r\n"
        f"Host: 127.0.0.1:{port}\r\n"
        f"Authorization: Bearer {token}\r\n"
        f"Content-Type: application/json\r\n"
        f"Content-Length: {len(body_bytes)}\r\n"
        "Connection: close\r\n\r\n"
    )
    started = time.monotonic()
    stage = "connect"
    received_bytes = 0
    status_code = None
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=30) as stream:
            stage = "send"
            stream.sendall(head.encode("utf-8") + body_bytes)
            chunks: list[bytes] = []
            stage = "receive"
            while True:
                chunk = stream.recv(65536)
                if not chunk:
                    break
                received_bytes += len(chunk)
                if received_bytes > MAX_RESPONSE_BYTES:
                    raise RuntimeError("agent.response_too_large")
                chunks.append(chunk)
        stage = "decode"
        raw = b"".join(chunks).decode("utf-8", errors="replace")
        if "\r\n\r\n" not in raw:
            raise RuntimeError("agent.response_invalid")
        header_block, body_text = raw.split("\r\n\r\n", 1)
        status_line = header_block.splitlines()[0]
        status_code = int(status_line.split()[1])
        if not 100 <= status_code <= 599:
            raise RuntimeError("agent.response_invalid")
        value = json.loads(body_text)
        if not isinstance(value, dict):
            raise RuntimeError("agent.response_invalid")
        if status_code != 200 or not value.get("ok"):
            stage = "server_rejection"
            error = value.get("error")
            code = error.get("code") if isinstance(error, dict) else None
            raise RuntimeError(_safe_error_code(code, "agent.bridge_rejected"))
        return value
    except Exception as error:
        if isinstance(error, TimeoutError):
            code = "agent.request_timeout"
        elif isinstance(error, OSError):
            code = "agent.connection_failed" if stage == "connect" else "agent.transport_failed"
        elif isinstance(error, RuntimeError):
            code = _safe_error_code(str(error), "agent.request_failed")
        else:
            code = "agent.response_invalid" if stage == "decode" else "agent.request_failed"
        diagnostic = {
            "stage": stage,
            "elapsed_ms": round((time.monotonic() - started) * 1000),
            "socket_timeout_ms": 30000,
            "response_bytes_received": received_bytes,
            "http_status_code": status_code,
            "exception_type": _safe_exception_type(error),
            "errno": _safe_os_number(error, "errno"),
            "winerror": _safe_os_number(error, "winerror"),
        }
        raise BridgeRequestError(code, diagnostic) from error


def _main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--endpoint-file", required=True, type=Path)
    parser.add_argument("operation", choices=[
        *BEICHEN_SESSION_OPTIONS,
        "status", "diagnostics", "component-instances", "tasks", "task", "workbench-task-cancel", "beichen-workbench-delivery", "workbench-thread-release", "capability-registry-diagnostics", "cognition-diagnostics", "cognition-chain-capture", "cognition-chain", "xingshi-formal-run-once", "xingshi-formal-get", "xingshi-formal-failure-diagnostic", "xingshi-organizer-schedule-status", "xingshi-formal-integrity", "personal-link-diagnostics", "beichen-runtime-status", "beichen-conversation-send", "beichen-conversation-terminal-pull", "beichen-conversation-terminal-ack", "desktop-exit-plan", "desktop-exit-confirm", "beichen-conversation-diagnostics", "beichen-conversation-trace", "workbench-diagnostics",
        "workbench-timing-capture", "workbench-timing", "workbench-request-failures",
        "network-timing-capture", "network-timing",
        "workbench-transcript-diagnostics", "workbench-task-failures", "workbench-process-capture",
        "activity", "control", "ready", "file-import", "test-directory-import", "external-login-status",
        "xingshi-formal-business-query", "xingshi-m01-watermark",
        "external-login-start", "external-login-poll", "external-login-cancel",
        "resource-use-list", "resource-use-status", "resource-use-prepare", "resource-use-commit",
        "resource-use-cancel", "start", "force", "cancel",
        "resource-control-plane-detail", "resource-control-plane-list",
        "resource-control-plane-task-list",
        "stage1-review-load", "stage1-review-save",
        "stage2-start", "stage2-status", "stage2-cancel", "stage2-pause",
        "stage2-resume", "stage2-retry",
        "stage3-settings", "stage3-targets", "stage3-classifications", "stage3-bindings",
        "stage3-binding-set", "stage3-knowledge-start", "stage3-ocr-capabilities",
        "review-list", "review-batch-plan", "review-batch-execute",
        "resource-mutation-plan", "resource-mutation-execute",
        "review-detail", "review-events", "review-claim", "review-release",
        "review-draft-save", "review-return", "review-reject", "review-publish",
        "review-reconcile", "review-quarantine",
    ])
    parser.add_argument("--execution-ref")
    parser.add_argument("--link-ref")
    parser.add_argument(
        "--request-id",
        type=_conversation_request_id,
        help="canonical request ID; beichen-conversation-send requires the conversation- prefix",
    )
    parser.add_argument("--text-file", type=Path)
    parser.add_argument("--delivery-id", type=_conversation_request_id)
    parser.add_argument("--capture-target", choices=["conversation", "formal_commit", "recovery_cache"])
    parser.add_argument("--task-kind", choices=XINGSHI_FORMAL_TASK_KINDS)
    parser.add_argument("--period-key", type=_xingshi_period_key)
    parser.add_argument("--run-id", type=_xingshi_run_id)
    parser.add_argument("--dataset", choices=XINGSHI_FORMAL_EVALUATION_DATASETS)
    parser.add_argument("--query-text")
    parser.add_argument("--offset", type=_nonnegative_int, default=0)
    parser.add_argument("--max-output-bytes", type=_positive_int, default=40_960)
    parser.add_argument("--command-id", type=_network_timing_command_id)
    parser.add_argument("--flow", choices=["message", "interaction"])
    parser.add_argument("--category", choices=["tools", "model", "prompts"])
    parser.add_argument("--reason")
    parser.add_argument("--window-ms", type=_positive_int)
    parser.add_argument("--profile-mode", choices=["timing", "first-party-stacks"])
    parser.add_argument("--instance-id")
    parser.add_argument("--limit", type=int)
    parser.add_argument("--cursor")
    parser.add_argument("--code")
    parser.add_argument("--severity", choices=["info", "warning", "error"])
    parser.add_argument("--request-json")
    parser.add_argument("--batch-id")
    parser.add_argument("--inbox-file-name")
    parser.add_argument("--inbox-directory-name")
    parser.add_argument("--expected-size-bytes", type=_positive_int)
    parser.add_argument("--expected-sha256")
    parser.add_argument("--module-id")
    parser.add_argument("--provider")
    parser.add_argument("--login-session-id")
    parser.add_argument("--use-id")
    parser.add_argument("--entry-id")
    parser.add_argument("--unit-id")
    parser.add_argument("--resource-id", type=_positive_int)
    parser.add_argument("--item-id")
    parser.add_argument("--session-id")
    parser.add_argument("--session-state", choices=["open", "closed"], help="native session list filter (default: open)")
    parser.add_argument("--mutation-id", help="native session mutation ID (32 lowercase hexadecimal digits)")
    parser.add_argument("--source-workspace-id", help="source workspace from the returned native session reference")
    parser.add_argument("--title", help="display title for native session create or rename")
    parser.add_argument("--target-id")
    parser.add_argument("--node-id")
    parser.add_argument("--expected-revision", type=_positive_int)
    parser.add_argument("--expected-draft-revision", type=_nonnegative_int)
    parser.add_argument("--expected-decision-revision", type=_nonnegative_int)
    parser.add_argument("--expected-publication-revision", type=_nonnegative_int)
    parser.add_argument("--classification-id")
    parser.add_argument(
        "--clear-classification",
        action="store_true",
    )
    parser.add_argument("--review-id")
    parser.add_argument("--plan-sha256")
    parser.add_argument("--lease-duration-ms", type=_review_lease_ms)
    parser.add_argument("--reason-code")
    parser.add_argument("--note")
    parser.add_argument(
        "--force",
        action=argparse.BooleanOptionalAction,
        default=None,
    )
    args = parser.parse_args()
    if (
        args.operation == "beichen-conversation-send"
        and args.request_id is not None
        and not args.request_id.startswith("conversation-")
    ):
        parser.error("beichen-conversation-send --request-id must start with conversation-")
    session_action = None
    session_body = None
    if args.operation in BEICHEN_SESSION_OPTIONS:
        session_action = args.operation.rsplit("-", 1)[-1]
        session_body = _beichen_session_request_body(parser, args, session_action)
    elif any(value is not None for value in (args.session_state, args.mutation_id, args.source_workspace_id, args.title)):
        parser.error("native session directory options require a beichen-conversation-sessions operation")
    endpoint = _read_endpoint(args.endpoint_file)
    if session_action is not None:
        result = _request(
            endpoint, "POST", f"/api/agent/v1/beichen/conversation/sessions/{session_action}", session_body,
        )
    elif args.operation == "status":
        result = _request(endpoint, "GET", "/api/agent/v1/status")
    elif args.operation == "component-instances":
        query = urlencode({
            "instance_id": args.instance_id
        } if args.instance_id is not None else {})
        path = "/api/agent/v1/components/instances" + (f"?{query}" if query else "")
        result = _request(endpoint, "GET", path)
    elif args.operation == "diagnostics":
        query = urlencode({
            key: value for key, value in {
                "limit": args.limit,
                "cursor": args.cursor,
                "code": args.code,
                "severity": args.severity,
            }.items() if value is not None
        })
        path = "/api/agent/v1/diagnostics" + (f"?{query}" if query else "")
        result = _request(endpoint, "GET", path)
    elif args.operation == "tasks":
        query = urlencode({
            key: value for key, value in {
                "limit": args.limit,
                "cursor": args.cursor,
            }.items() if value is not None
        })
        path = "/api/agent/v1/workbench/tasks" + (f"?{query}" if query else "")
        result = _request(endpoint, "GET", path)
    elif args.operation == "task":
        if not args.execution_ref:
            parser.error("task requires --execution-ref")
        result = _request(
            endpoint,
            "GET",
            f"/api/agent/v1/workbench/task?execution_ref={quote(args.execution_ref, safe='')}",
        )
    elif args.operation == "workbench-task-cancel":
        execution_ref = _require_workbench_task_ref(parser, args.execution_ref)
        reason = _require_workbench_task_cancel_reason(parser, args.reason)
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/workbench/task-cancel",
            {"execution_ref": execution_ref, "reason": reason},
        )
    elif args.operation == "beichen-workbench-delivery":
        if not args.execution_ref:
            parser.error("beichen-workbench-delivery requires --execution-ref")
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/beichen/workbench-delivery?"
            f"execution_ref={quote(args.execution_ref, safe='')}",
        )
    elif args.operation == "workbench-thread-release":
        execution_ref = _require_workbench_task_ref(parser, args.execution_ref)
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/workbench/thread-release?"
            f"execution_ref={quote(execution_ref, safe='')}",
        )
    elif args.operation == "cognition-diagnostics":
        result = _request(endpoint, "GET", "/api/agent/v1/cognition/diagnostics")
    elif args.operation in {"cognition-chain-capture", "cognition-chain"}:
        request_id = args.request_id
        if not (request_id and len(request_id) <= 128 and request_id.isascii()
                and request_id[0].isalnum()
                and all(character.isalnum() or character in "._:-" for character in request_id)):
            parser.error("cognition-chain operations require a bounded --request-id")
        scope = {"request_id": request_id}
        if args.capture_target is not None:
            scope["target"] = args.capture_target
        if args.operation == "cognition-chain-capture":
            result = _request(endpoint, "POST", "/api/agent/v1/cognition/chain-capture",
                              scope)
        else:
            result = _request(endpoint, "GET", "/api/agent/v1/cognition/chain?"
                              + urlencode(scope))
    elif args.operation == "xingshi-formal-run-once":
        if args.request_id is None or args.task_kind is None or args.period_key is None:
            parser.error(
                "xingshi-formal-run-once requires --request-id, --task-kind and --period-key"
            )
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/xingshi/formal/run-once",
            {
                "request_id": args.request_id,
                "task_kind": args.task_kind,
                "period_key": args.period_key,
            },
        )
    elif args.operation in {
        "xingshi-formal-get",
        "xingshi-formal-failure-diagnostic",
        "xingshi-formal-integrity",
    }:
        if args.run_id is None:
            parser.error(f"{args.operation} requires --run-id")
        endpoint_path = {
            "xingshi-formal-get": "/api/agent/v1/xingshi/formal/run",
            "xingshi-formal-failure-diagnostic": (
                "/api/agent/v1/xingshi/formal/failure-diagnostic"
            ),
            "xingshi-formal-integrity": "/api/agent/v1/xingshi/formal/integrity",
        }[args.operation]
        result = _request(
            endpoint,
            "GET",
            endpoint_path + "?" + urlencode({"run_id": args.run_id}),
        )
    elif args.operation == "xingshi-organizer-schedule-status":
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/xingshi/organizer/schedule-status",
        )
    elif args.operation == "xingshi-m01-watermark":
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/xingshi/formal/m01-watermark",
        )
    elif args.operation == "xingshi-formal-business-query":
        limit = args.limit if args.limit is not None else 20
        if (
            args.dataset is None
            or not 1 <= limit <= 20
            or args.offset > 9_007_199_254_740_991
            or args.offset % limit != 0
            or not 1_024 <= args.max_output_bytes <= 40_960
            or (
                args.query_text is not None
                and len(args.query_text.encode("utf-8")) > 4_096
            )
        ):
            parser.error(
                "xingshi-formal-business-query requires a bounded dataset page"
            )
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/xingshi/formal/business-query",
            {
                "dataset": args.dataset,
                "query_text": args.query_text,
                "limit": limit,
                "offset": args.offset,
                "max_output_bytes": args.max_output_bytes,
            },
        )
    elif args.operation == "personal-link-diagnostics":
        ref = args.link_ref
        if not (ref and len(ref) <= 128 and ref.isascii() and ref[0].isalnum()
                and all(character.isalnum() or character in "._:-" for character in ref)):
            parser.error("personal-link-diagnostics requires a bounded --link-ref")
        result = _request(endpoint, "GET", "/api/agent/v1/interconnect/personal-link-diagnostics?"
                          + urlencode({"link_ref": ref}))
    elif args.operation == "capability-registry-diagnostics":
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/capability-registry/diagnostics",
        )
    elif args.operation == "workbench-process-capture":
        result = _request(endpoint, "GET", "/api/agent/v1/workbench/process-capture")
    elif args.operation == "workbench-diagnostics":
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/workbench/diagnostics",
        )
    elif args.operation == "network-timing-capture":
        result = _request(endpoint, "POST", "/api/agent/v1/interconnect/network-timing-capture", {})
    elif args.operation == "network-timing":
        if not args.command_id:
            parser.error("network-timing requires --command-id")
        result = _request(endpoint, "GET", "/api/agent/v1/interconnect/network-timing?"
                          + urlencode({"command_id": args.command_id}))
    elif args.operation == "workbench-timing-capture":
        maximum = 900_000 if args.profile_mode == "first-party-stacks" else 1_800_000
        if args.window_ms is None or not 1 <= args.window_ms <= maximum:
            parser.error(f"workbench-timing-capture requires --window-ms in 1..{maximum}")
        capture = {
            "action": "arm-task" if args.execution_ref else "arm-next-task",
            "window_ms": args.window_ms,
        }
        if args.execution_ref:
            capture["execution_ref"] = args.execution_ref
        if args.profile_mode is not None:
            capture["profile_mode"] = args.profile_mode
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/workbench/timing-capture",
            capture,
        )
    elif args.operation == "workbench-timing":
        if not args.execution_ref:
            parser.error("workbench-timing requires --execution-ref")
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/workbench/timing?"
            f"execution_ref={quote(args.execution_ref, safe='')}",
        )
    elif args.operation == "workbench-task-failures":
        if not args.execution_ref:
            parser.error("workbench-task-failures requires --execution-ref")
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/workbench/task-failures?"
            + urlencode({"execution_ref": args.execution_ref}),
        )
    elif args.operation == "workbench-transcript-diagnostics":
        if not args.execution_ref:
            parser.error("workbench-transcript-diagnostics requires --execution-ref")
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/workbench/transcript-diagnostics?"
            + urlencode({"execution_ref": args.execution_ref}),
        )
    elif args.operation == "workbench-request-failures":
        limit = args.limit if args.limit is not None else 8
        if not 1 <= limit <= 8:
            parser.error("workbench-request-failures --limit must be between 1 and 8")
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/workbench/request-failures?"
            + urlencode({"limit": limit}),
        )
    elif args.operation == "beichen-runtime-status":
        result = _request(endpoint, "GET", "/api/agent/v1/beichen/runtime-status")
    elif args.operation == "beichen-conversation-send":
        if args.request_id is None or args.session_id is None or args.text_file is None:
            parser.error(
                "beichen-conversation-send requires --request-id, --session-id and --text-file"
            )
        text = args.text_file.read_text(encoding="utf-8")
        if len(text.encode("utf-8")) > MAX_BEICHEN_CONVERSATION_TEXT_BYTES:
            parser.error("--text-file exceeds the native conversation text limit")
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/beichen/conversation/send",
            {
                "request_id": args.request_id,
                "session_id": args.session_id,
                "text": text,
            },
        )
    elif args.operation == "beichen-conversation-terminal-pull":
        if args.request_id is None:
            parser.error("beichen-conversation-terminal-pull requires --request-id")
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/beichen/conversation/terminal-pull",
            {"request_id": args.request_id},
        )
    elif args.operation == "beichen-conversation-terminal-ack":
        if args.delivery_id is None:
            parser.error("beichen-conversation-terminal-ack requires --delivery-id")
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/beichen/conversation/terminal-ack",
            {"delivery_id": args.delivery_id},
        )
    elif args.operation == "desktop-exit-plan":
        result = _request(endpoint, "POST", "/api/agent/v1/desktop/exit-plan")
    elif args.operation == "desktop-exit-confirm":
        body = _parse_json_object(
            parser,
            "desktop-exit-confirm --request-json",
            args.request_json,
        )
        confirmation_fields = {
            "plan_id",
            "plan_version",
            "target_type",
            "target_id",
            "expected_revision",
        }
        confirmation = body.get("confirmation")
        if (
            set(body) != {"confirmation"}
            or not isinstance(confirmation, dict)
            or set(confirmation) != confirmation_fields
        ):
            parser.error(
                "desktop-exit-confirm requires only the original confirmation binding"
            )
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/desktop/exit-confirm",
            body,
        )
    elif args.operation == "beichen-conversation-trace":
        if args.request_id is None or args.flow is None or args.category is None:
            parser.error("beichen-conversation-trace requires --request-id, --flow and --category")
        query = {"request_id": args.request_id, "flow": args.flow, "category": args.category}
        if args.cursor is not None:
            query["cursor"] = args.cursor
        result = _request(endpoint, "GET", "/api/agent/v1/beichen/conversation-trace?" + urlencode(query))
    elif args.operation == "beichen-conversation-diagnostics":
        if args.request_id is None or args.flow is None:
            parser.error(
                "beichen-conversation-diagnostics requires --request-id and --flow"
            )
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/beichen/conversation-diagnostics?"
            + urlencode({"request_id": args.request_id, "flow": args.flow}),
        )
    elif args.operation == "activity":
        result = _request(endpoint, "GET", "/api/agent/v1/resource/index/activity")
    elif args.operation == "control":
        result = _request(endpoint, "GET", "/api/agent/v1/control")
    elif args.operation == "ready":
        result = _request(endpoint, "GET", "/api/agent/v1/resource/index/ready")
    elif args.operation == "resource-control-plane-detail":
        if args.resource_id is None:
            parser.error("resource-control-plane-detail requires --resource-id")
        result = _request(
            endpoint,
            "GET",
            f"/api/agent/v1/resource/control-plane/detail?resource_id={args.resource_id}",
        )
    elif args.operation == "resource-control-plane-list":
        body = _parse_json_object(
            parser,
            "resource-control-plane-list --request-json",
            args.request_json,
        )
        _reject_control_plane_authority(
            parser,
            "resource-control-plane-list --request-json",
            body,
        )
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/control-plane/list",
            body,
        )
    elif args.operation == "resource-control-plane-task-list":
        body = _parse_json_object(
            parser,
            "resource-control-plane-task-list --request-json",
            args.request_json,
        )
        _reject_control_plane_authority(
            parser,
            "resource-control-plane-task-list --request-json",
            body,
        )
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/control-plane/tasks",
            body,
        )
    elif args.operation == "stage1-review-load":
        if args.limit is not None and not 1 <= args.limit <= 256:
            parser.error("stage1-review-load --limit must be between 1 and 256")
        body = {
            key: value for key, value in {
                "entry_id": args.entry_id,
                "unit_id": args.unit_id,
                "session_id": args.session_id,
                "target_id": args.target_id,
                "limit": args.limit if args.limit is not None else 64,
            }.items() if value is not None
        }
        for key in ("entry_id", "unit_id", "session_id", "target_id"):
            if key in body:
                body[key] = _require_control_id(parser, f"--{key.replace('_', '-')}", body[key])
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/stage1/review/load",
            body,
        )
    elif args.operation == "stage1-review-save":
        body = _parse_json_object(
            parser,
            "stage1-review-save --request-json",
            args.request_json,
        )
        _reject_stage1_review_authority(parser, "stage1-review-save --request-json", body)
        if len(json.dumps(body, ensure_ascii=False).encode("utf-8")) > MAX_STAGE1_REVIEW_SAVE_BODY_BYTES:
            parser.error("stage1-review-save body exceeds 524288 bytes")
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/stage1/review/save",
            body,
        )
    elif args.operation == "file-import":
        inbox_file_name = _require_import_inbox_file_name(parser, args.inbox_file_name)
        if args.expected_size_bytes is None:
            parser.error("file-import requires --expected-size-bytes")
        if args.expected_size_bytes > MAX_RESOURCE_FILE_IMPORT_BYTES:
            parser.error("--expected-size-bytes exceeds 67108864")
        expected_sha256 = _require_sha256(parser, args.expected_sha256)
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/file/import",
            {
                "inbox_file_name": inbox_file_name,
                "expected_size_bytes": args.expected_size_bytes,
                "expected_sha256": expected_sha256,
            },
        )
    elif args.operation == "test-directory-import":
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/test-directory/import",
            _test_directory_import_body(
                parser, args.inbox_directory_name, args.request_json
            ),
        )
    elif args.operation == "resource-use-list":
        result = _request(endpoint, "GET", "/api/agent/v1/resource/use")
    elif args.operation == "resource-use-status":
        if not args.use_id:
            parser.error("resource-use-status requires --use-id")
        result = _request(
            endpoint,
            "GET",
            f"/api/agent/v1/resource/use/{quote(args.use_id, safe='')}",
        )
    elif args.operation == "resource-use-prepare":
        if not args.request_json:
            parser.error("resource-use-prepare requires --request-json")
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/use/prepare",
            json.loads(args.request_json),
        )
    elif args.operation in {"resource-use-commit", "resource-use-cancel"}:
        if not args.use_id:
            parser.error(f"{args.operation} requires --use-id")
        action = "commit" if args.operation == "resource-use-commit" else "cancel"
        result = _request(
            endpoint,
            "POST",
            f"/api/agent/v1/resource/use/{action}",
            {"use_id": args.use_id},
        )
    elif args.operation == "external-login-status":
        if not args.module_id:
            parser.error("external-login-status requires --module-id")
        query = urlencode({
            key: value for key, value in {
                "module_id": args.module_id,
                "provider": args.provider,
            }.items() if value is not None
        })
        result = _request(
            endpoint,
            "GET",
            f"/api/agent/v1/resource/external/login/status?{query}",
        )
    elif args.operation == "external-login-start":
        if not args.module_id:
            parser.error("external-login-start requires --module-id")
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/external/login/start",
            {
                "module_id": args.module_id,
                "provider": args.provider,
                "login_method": "qr",
            },
        )
    elif args.operation == "external-login-poll":
        if not args.module_id or not args.login_session_id:
            parser.error(
                "external-login-poll requires --module-id and --login-session-id"
            )
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/external/login/poll",
            {
                "module_id": args.module_id,
                "provider": args.provider,
                "login_session_id": args.login_session_id,
            },
        )
    elif args.operation == "external-login-cancel":
        if not args.module_id or not args.login_session_id:
            parser.error(
                "external-login-cancel requires --module-id and --login-session-id"
            )
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/external/login/cancel",
            {
                "module_id": args.module_id,
                "provider": args.provider,
                "login_session_id": args.login_session_id,
            },
        )
    elif args.operation == "review-list":
        body = _parse_json_object(parser, "review-list --request-json", args.request_json)
        _reject_client_authority(parser, "review-list --request-json", body)
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/review/list",
            body,
        )
    elif args.operation == "review-batch-plan":
        body = _parse_json_object(
            parser,
            "review-batch-plan --request-json",
            args.request_json,
        )
        _reject_batch_authority(parser, "review-batch-plan --request-json", body)
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/review/batch/plan",
            body,
        )
    elif args.operation == "review-batch-execute":
        plan_sha256 = _require_sha256_value(
            parser,
            "review-batch-execute --plan-sha256",
            args.plan_sha256,
        )
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/review/batch/execute",
            {"plan_sha256": plan_sha256},
        )
    elif args.operation == "resource-mutation-plan":
        body = _parse_json_object(
            parser,
            "resource-mutation-plan --request-json",
            args.request_json,
        )
        _reject_mutation_authority(parser, "resource-mutation-plan --request-json", body)
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/mutation/plan",
            body,
        )
    elif args.operation == "resource-mutation-execute":
        plan_sha256 = _require_sha256_value(
            parser,
            "resource-mutation-execute --plan-sha256",
            args.plan_sha256,
        )
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/mutation/execute",
            {"plan_sha256": plan_sha256},
        )
    elif args.operation == "review-detail":
        review_id = _require_control_id(parser, "--review-id", args.review_id)
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/resource/review/detail?"
            + urlencode({"review_id": review_id}),
        )
    elif args.operation == "review-events":
        body = _parse_json_object(parser, "review-events --request-json", args.request_json)
        _reject_client_authority(parser, "review-events --request-json", body)
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/review/events",
            body,
        )
    elif args.operation == "review-claim":
        review_id = _require_control_id(parser, "--review-id", args.review_id)
        if args.expected_revision is None or args.lease_duration_ms is None:
            parser.error(
                "review-claim requires --expected-revision and --lease-duration-ms"
            )
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/review/claim",
            {
                "review_id": review_id,
                "expected_revision": args.expected_revision,
                "lease_duration_ms": args.lease_duration_ms,
            },
        )
    elif args.operation == "review-release":
        review_id = _require_control_id(parser, "--review-id", args.review_id)
        if args.expected_revision is None:
            parser.error("review-release requires --expected-revision")
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/review/release",
            {
                "review_id": review_id,
                "expected_revision": args.expected_revision,
            },
        )
    elif args.operation == "review-draft-save":
        body = _parse_json_object(
            parser,
            "review-draft-save --request-json",
            args.request_json,
        )
        _reject_client_authority(parser, "review-draft-save --request-json", body)
        if len(json.dumps(body, ensure_ascii=False).encode("utf-8")) > MAX_REVIEW_DRAFT_BODY_BYTES:
            parser.error("review-draft-save body exceeds 524288 bytes")
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/review/draft-save",
            body,
        )
    elif args.operation in {"review-return", "review-reject"}:
        body = _review_fence_body(parser, args.operation, args)
        reason_code = _require_control_id(parser, "--reason-code", args.reason_code)
        if args.note is None:
            parser.error(f"{args.operation} requires --note")
        if len(args.note) > 8192:
            parser.error("--note must not exceed 8192 characters")
        body.update({"reason_code": reason_code, "note": args.note})
        action = "return" if args.operation == "review-return" else "reject"
        result = _request(
            endpoint,
            "POST",
            f"/api/agent/v1/resource/review/{action}",
            body,
        )
    elif args.operation in {"review-publish", "review-reconcile"}:
        body = _review_fence_body(parser, args.operation, args)
        action = "publish" if args.operation == "review-publish" else "reconcile"
        result = _request(
            endpoint,
            "POST",
            f"/api/agent/v1/resource/review/{action}",
            body,
        )
    elif args.operation == "review-quarantine":
        body = _parse_json_object(
            parser,
            "review-quarantine --request-json",
            args.request_json,
        )
        _reject_client_authority(parser, "review-quarantine --request-json", body)
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/review/quarantine",
            body,
        )
    elif args.operation == "stage2-start":
        body = _stage2_start_body(parser, args.request_json)
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/stage2/start",
            body,
        )
    elif args.operation == "stage2-status":
        session_id = _require_positive_numeric_id(parser, "--session-id", args.session_id)
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/resource/stage2/status?"
            + urlencode({"session_id": session_id}),
        )
    elif args.operation == "stage2-cancel":
        session_id = _require_positive_numeric_id(parser, "--session-id", args.session_id)
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/stage2/cancel",
            {"session_id": session_id},
        )
    elif args.operation in {"stage2-pause", "stage2-resume"}:
        session_id = _require_positive_numeric_id(parser, "--session-id", args.session_id)
        if args.expected_revision is None:
            parser.error(f"{args.operation} requires --expected-revision")
        action = "pause" if args.operation == "stage2-pause" else "resume"
        result = _request(
            endpoint,
            "POST",
            f"/api/agent/v1/resource/stage2/{action}",
            {
                "session_id": session_id,
                "expected_revision": args.expected_revision,
            },
        )
    elif args.operation == "stage2-retry":
        session_id = _require_positive_numeric_id(parser, "--session-id", args.session_id)
        if args.expected_revision is None:
            parser.error("stage2-retry requires --expected-revision")
        node_id = _require_control_id(parser, "--node-id", args.node_id)
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/stage2/retry",
            {
                "session_id": session_id,
                "expected_revision": args.expected_revision,
                "node_id": node_id,
            },
        )
    elif args.operation == "stage3-settings":
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/resource/stage3/settings",
        )
    elif args.operation == "stage3-targets":
        entry_id = _require_control_id(parser, "--entry-id", args.entry_id)
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/resource/stage3/targets?"
            + urlencode({"entry_id": entry_id}),
        )
    elif args.operation == "stage3-classifications":
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/resource/stage3/classifications",
        )
    elif args.operation == "stage3-bindings":
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/resource/stage3/classification-bindings",
        )
    elif args.operation == "stage3-binding-set":
        entry_id = _require_control_id(parser, "--entry-id", args.entry_id)
        item_id = _require_control_id(parser, "--item-id", args.item_id)
        if (args.classification_id is None) == (not args.clear_classification):
            parser.error(
                "stage3-binding-set requires exactly one of --classification-id "
                "or --clear-classification"
            )
        classification_id = (
            _require_control_id(parser, "--classification-id", args.classification_id)
            if args.classification_id is not None
            else None
        )
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/stage3/classification-bindings",
            {
                "entry_id": entry_id,
                "item_id": item_id,
                "classification_id": classification_id,
            },
        )
    elif args.operation == "stage3-knowledge-start":
        body = _stage3_knowledge_start_body(parser, args.request_json)
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/stage3/knowledge-batch/start",
            body,
        )
    elif args.operation == "stage3-ocr-capabilities":
        result = _request(
            endpoint,
            "GET",
            "/api/agent/v1/resource/stage3/ocr-capabilities",
        )
    elif args.operation == "start":
        if not args.request_json:
            parser.error("start requires --request-json")
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/index/start",
            {"request": json.loads(args.request_json)},
        )
    elif args.operation == "force":
        if not args.request_json:
            parser.error("force requires --request-json")
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/index/force",
            json.loads(args.request_json),
        )
    else:
        if not args.batch_id:
            parser.error("cancel requires --batch-id")
        result = _request(
            endpoint,
            "POST",
            "/api/agent/v1/resource/index/cancel",
            {"batch_id": args.batch_id},
        )
    print(json.dumps(result, ensure_ascii=False, indent=2))
    return 0


def main() -> int:
    try:
        return _main()
    except Exception as error:
        code = _safe_error_code(str(error), "agent.client_failed")
        diagnostic = (
            error.diagnostic if isinstance(error, BridgeRequestError)
            else {
                "stage": "client_setup",
                "exception_type": _safe_exception_type(error),
                "errno": _safe_os_number(error, "errno"),
                "winerror": _safe_os_number(error, "winerror"),
            }
        )
        print(json.dumps({"ok": False, "error": {"code": code, "diagnostic": diagnostic}}, ensure_ascii=True))
        return 1


if __name__ == "__main__":
    sys.exit(main())
