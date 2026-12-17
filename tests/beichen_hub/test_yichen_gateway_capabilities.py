from __future__ import annotations

import hashlib
import json
import time
from copy import deepcopy
from datetime import datetime, timedelta, timezone
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest
from jsonschema import Draft202012Validator

from core.beichen_hub import (
    CapabilitiesConfig,
    CapabilityExecutor,
    CapabilityPolicyDecision,
    CapabilityRegistry,
    ControlMode,
    JsonPersonaStateStore,
    LogicalWorkThreadRef,
    ToolCallItem,
    ToolExecutionContext,
    ToolExecutionResult,
    ToolExecutionStatus,
    work_mode_scope_key,
)
from core.beichen_hub.agent import tool_results_to_messages
from core.beichen_hub.capabilities.yichen_gateway import (
    COGNITION_GET_OPERATION,
    DESCRIBE_OPERATION,
    INVOKE_OPERATION,
    MAX_XINGSHI_LEDGER_RECORD_BYTES,
    PREPARE_OPERATION,
    SEARCH_OPERATION,
    CURRENT_CAPABILITIES_SHORTCUT,
    MODULE_COMMANDS_TOOL_ID,
    WORKBENCH_TASK_SUBMIT_TOOL_ID,
    XINGSHI_FORMAL_RESTORE_ROW_OPERATION,
    XINGSHI_FORMAL_BASIC_STORE_PROBE_OPERATION,
    XINGSHI_FORMAL_BASIC_STORE_RECOVER_OPERATION,
    XINGSHI_BUSINESS_GET_DATASETS,
    XINGSHI_BUSINESS_GET_OPERATION,
    XINGSHI_BUSINESS_MUTATE_OPERATION,
    XINGSHI_BUSINESS_MUTATION_ACTIONS,
    XINGSHI_BUSINESS_MUTATION_DATASETS,
    XINGSHI_BUSINESS_QUERY_DATASETS,
    XINGSHI_BUSINESS_QUERY_OPERATION,
    XINGSHI_COGNITION_AUDIT_OPERATION,
    XINGSHI_FORMAL_RUN_ONCE_OPERATION,
    YichenGatewayCapabilityProvider,
    _validate_xingshi_row_restore_response,
    _GatewayHandler,
)
from core.beichen_hub.contracts import (
    CapabilityAccessProfile,
    CapabilityInvocationTarget,
    CapabilitySideEffect,
    CapabilityPolicyOutcome,
    ToolExecutionRequest,
    canonical_json_hash,
)
from core.beichen_hub.errors import (
    HUB_CAPABILITY_ARGUMENTS_INVALID,
    HUB_CAPABILITY_EXECUTION_UNCERTAIN,
    HUB_CAPABILITY_HANDLER_FAILED,
    HubRuntimeError,
)
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError

from .runtime_factories import message_event


RUN_ID = "run_" + "1" * 32
INVOCATION_ID = "inv_" + "2" * 32
TOOL_CALL_ID = "call_" + "3" * 32
EXECUTION_ID = "exec_" + "4" * 32
COGNITION_MODIFIED_AT = "2026-08-31T00:00:00.000Z"
BUSINESS_MODIFIED_AT = "2026-08-31T01:00:00+08:00"
LOGICAL_WORK_THREAD = LogicalWorkThreadRef(
    thread_id="lwt_" + "5" * 32,
    generation=1,
)


class RecordingAgentTaskRegistry:
    def __init__(self) -> None:
        self.operations: list[tuple[str, str, str]] = []

    def create_waiting_task(
        self,
        *,
        owner_run_id: str,
        task_name: str,
        task_summary: str,
        feedback_correlation: str,
        logical_work_thread_ref,
        task_id: str | None = None,
        wait_seconds: int | None = 24 * 60 * 60,
        business_target_ref: str | None = None,
        task_kind: str = "local_wait",
    ):
        del owner_run_id, task_summary, logical_work_thread_ref
        assert wait_seconds is None
        assert task_kind == "workbench_task"
        assert task_id is not None
        self.operations.append(("created", task_id, feedback_correlation))
        self.created = {
            "task_id": task_id,
            "task_name": task_name,
            "business_target_ref": business_target_ref,
        }
        return SimpleNamespace(task_id=task_id)

    def mark_submission_failed(
        self,
        task_id_or_correlation: str,
        *,
        failure_summary: str,
    ):
        self.operations.append(("failed", task_id_or_correlation, failure_summary))
        return SimpleNamespace(task_id=task_id_or_correlation)


class FakeBridge:
    def __init__(self, preparation_status: str) -> None:
        self.preparation_status = preparation_status
        self.calls: list[tuple[str, str, dict[str, object]]] = []

    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        self.calls.append((run_id, operation, payload))
        if operation == SEARCH_OPERATION:
            tool_id = str(payload.get("query") or "yichen.resource.read")
            return {
                "catalog": {"generation": 1, "catalog_hash": "a" * 64},
                "packages": [
                    {
                        "package_id": "yichen.test",
                        "version": "1",
                        "display_name": "Test",
                        "summary": "Test tools",
                        "tool_ids": [tool_id],
                    }
                ],
                "tools": [
                    {
                        "tool_id": tool_id,
                        "package_id": "yichen.test",
                        "version": "1",
                        "display_name": "Test",
                        "summary": "Test tool",
                        "execution_mode": "immediate",
                        "side_effect": "read",
                        "risk": "routine",
                        "confirmation_policy": "not_required",
                    }
                ],
                "total": 1,
                "truncated": False,
                "next_cursor": None,
            }
        if operation == DESCRIBE_OPERATION:
            tool_id = str(payload["tool_id"])
            catalog = payload["catalog"]
            return {
                "receipt": {
                    "disclosure_id": "disclosure-01",
                    "tool_id": tool_id,
                    "definition_hash": "b" * 64,
                    "catalog": catalog,
                    "issued_at_unix_ms": 1,
                    "expires_at_unix_ms": int(time.time() * 1000) + 60_000,
                },
                "definition": {"tool_id": tool_id, "input_schema": {"type": "object"}},
            }
        if operation == PREPARE_OPERATION:
            confirmation = None
            if self.preparation_status == "confirmation_required":
                confirmation = {
                    "title": "Move resource",
                    "summary": "Move the selected resource container.",
                }
            return {
                "preparation_id": "preparation-01",
                "status": self.preparation_status,
                "confirmation": confirmation,
                "expires_at_unix_ms": int(time.time() * 1000) + 60_000,
            }
        if operation == INVOKE_OPERATION:
            return {"status": "succeeded", "output": {"ok": True}}
        return {"catalog": {"generation": 1, "catalog_hash": "a" * 64}}


class XingshiContractBridge:
    def __init__(self, *, include_legacy_hashes: bool = False) -> None:
        self.calls: list[tuple[str, str, dict[str, object]]] = []
        self.include_legacy_hashes = include_legacy_hashes
        self.cognition_record = {
            "cognition_id": "cog-1",
            "content": "认知正文" * 1200,
            "notes": "注释",
            "score": 91,
            "tags": ["认知", "测试"],
            "modified_at": COGNITION_MODIFIED_AT,
            "created_at_unix_ms": 1,
            "updated_at_unix_ms": 2,
        }
        self.business_record = {
            "record_id": "weekly-2026-W31",
            "title": "长周记",
            "content": "周记中文正文" * 1200,
            "week_start": "2026-07-27",
            "week_end": "2026-08-02",
            "source_refs": ["memory-1"],
            "origin_run_id": "formal-run-1",
            "origin_step_id": "weekly-journal-write",
            "modified_at": BUSINESS_MODIFIED_AT,
            "created_at_unix_ms": 3,
            "updated_at_unix_ms": 4,
        }
        self.audit_record = {
            "revision_id": "revision-1",
            "new_cognition_id": "cog-1",
            "new_cognition_payload": {
                "cognition_id": "cog-1",
                "content": "完整认知正文",
                "notes": "",
            },
            "all_old_refs": [],
            "model_judgment": "correct",
            "model_reasoning": "完整审计理由",
            "operations": [
                {
                    "operation_id": "operation-1",
                    "kind": "update",
                    "old_cognition_ids": [],
                    "note": "完整操作证据",
                }
            ],
            "origin_run_id": "formal-run-1",
            "origin_step_id": "cognition-revision-write",
            "origin_item_index": 0,
            "commit_id": "commit-1",
            "created_at_unix_ms": 5,
        }

    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        self.calls.append((run_id, operation, payload))
        if operation == COGNITION_GET_OPERATION:
            return self._chunk(
                self.cognition_record,
                payload,
                identifier_field="cognition_id",
            )
        if operation == XINGSHI_BUSINESS_GET_OPERATION:
            return self._chunk(
                self.business_record,
                payload,
                identifier_field="record_id",
                dataset=str(payload["dataset"]),
            )
        if operation == XINGSHI_BUSINESS_QUERY_OPERATION:
            records = [
                {
                    "record_id": "weekly-2026-W31",
                    "modified_at": BUSINESS_MODIFIED_AT,
                    "title": "长周记",
                    "summary": "周记中文正文",
                }
            ]
            return self._page(str(payload["dataset"]), records, payload)
        if operation == XINGSHI_COGNITION_AUDIT_OPERATION:
            if payload["action"] == "read":
                return self._chunk(
                    self.audit_record,
                    payload,
                    identifier_field="revision_id",
                    dataset="cognition_revision_ledger",
                )
            records = [
                {
                    "revision_id": "revision-1",
                    "new_cognition_id": "cog-1",
                    "origin_run_id": "formal-run-1",
                    "origin_step_id": "cognition-revision-write",
                    "origin_item_index": 0,
                    "commit_id": "commit-1",
                    "created_at_unix_ms": 5,
                    "model_judgment": "correct",
                    "model_reasoning_summary": "explicit audit",
                    "operation_kinds": ["update"],
                }
            ]
            return self._page(
                "cognition_revision_ledger",
                records,
                payload,
            )
        if operation == XINGSHI_BUSINESS_MUTATE_OPERATION:
            action = str(payload["action"])
            new_person = payload["dataset"] == "relationship_records" and action == "create"
            generated_person_id = "PID_" + "0" * 26
            disposition = {
                "create": "created",
                "update": "updated",
                "delete": "deleted",
                "retire": "retired",
                "membership_attach": "membership_attached",
                "membership_update": "membership_updated",
                "membership_detach": "membership_detached",
            }[action]
            return {
                "dataset": payload["dataset"],
                "action": action,
                "disposition": disposition,
                "record_id": generated_person_id if new_person else payload.get("record_id", "host-generated-record-1"),
                "person_id": generated_person_id if new_person else payload.get("person_id"),
                "modified_at": (
                    None if action in {"delete", "retire"} else BUSINESS_MODIFIED_AT
                ),
                "mutation_id": "mutation-1",
            }
        if operation == XINGSHI_FORMAL_RUN_ONCE_OPERATION:
            return {
                "task_group_id": "xingshi_graph",
                "run_id": "formal-run-1",
                "job_id": "formal-job-1",
                "duplicate": False,
            }
        raise AssertionError(f"unexpected operation: {operation}")

    def _chunk(
        self,
        record: dict[str, object],
        payload: dict[str, object],
        *,
        identifier_field: str,
        dataset: str | None = None,
    ) -> dict[str, object]:
        encoded = json.dumps(
            record,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
        offset = int(payload["byte_offset"])
        budget = int(payload["max_output_bytes"])
        end = min(offset + budget, len(encoded))
        while end < len(encoded) and encoded[end] & 0xC0 == 0x80:
            end -= 1
        chunk = encoded[offset:end]
        result: dict[str, object] = {
            identifier_field: payload[identifier_field],
            "byte_offset": offset,
            "chunk_text": chunk.decode("utf-8"),
            "chunk_bytes": len(chunk),
            "total_bytes": len(encoded),
            "next_offset": end if end < len(encoded) else None,
        }
        if "modified_at" in payload:
            result["modified_at"] = payload["modified_at"]
        if dataset is not None:
            result["dataset"] = dataset
        if self.include_legacy_hashes:
            result["chunk_sha256"] = "0" * 64
            result["record_sha256"] = "0" * 64
        return result

    @staticmethod
    def _page(
        dataset: str,
        records: list[dict[str, object]],
        payload: dict[str, object],
    ) -> dict[str, object]:
        encoded = json.dumps(
            records,
            ensure_ascii=False,
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
        return {
            "dataset": dataset,
            "records": records,
            "limit": payload["limit"],
            "offset": payload["offset"],
            "next_offset": None,
            "output_bytes": len(encoded),
            "truncated": False,
        }


def xingshi_mutation_request(dataset: str, action: str) -> dict[str, object]:
    request: dict[str, object] = {
        "dataset": dataset,
        "action": action,
        "reason": "基于已读取的来源谨慎修订。",
        "source_refs": ["m01:1"],
    }
    if action != "create":
        request.update(
            {
                ("person_id" if dataset == "relationship_records" else "record_id"): (
                    "PID_TEST" if dataset == "relationship_records" else "record-1"
                ),
                "expected_modified_at": BUSINESS_MODIFIED_AT,
            }
        )
    if action in {"delete", "retire"}:
        return request
    if dataset == "event_records":
        request["payload"] = {
            "summary": "一次可验证事件",
            "notes": "已核对来源。",
            "score": 80,
            "occurred_week": "2026-W35",
        }
    elif dataset == "cognition_records":
        request["payload"] = {
            "content": "认知正文",
            "score": 90,
            "tags": ["测试"],
            "short_summary": "认知摘要",
            "domain": "self",
            "action_hint": "后续核对",
        }
    elif dataset == "temporary_knowledge":
        request["payload"] = {
            "content": "待整理知识",
            "classification_basis": "来自明确来源",
        }
    elif dataset == "relationship_records":
        request["payload"] = {
            "objective_identity_attributes": {"real_name": "测试人物"},
            "channel_identities": [
                {
                    "action": "upsert",
                    "ingress_domain": "external_channel",
                    "stable_endpoint": "qq:30003",
                    "channel_account_id": "2317025915",
                }
            ],
            "objective_relationships": ["用户"],
            "subjective_relationships": ["朋友"],
            "subjective_affinity": 30,
            "knowledge_and_experiences": ["曾合作"],
            "long_term_summary": "稳定认识。",
            "occurred_week": "2026-W35",
        }
    elif dataset == "social_organizations":
        if action == "membership_detach":
            request["payload"] = {"person_record_id": "person-1"}
        elif action in {"membership_attach", "membership_update"}:
            request["payload"] = {
                "person_record_id": "person-1",
                "relation_label": "成员",
                "notes": "已确认",
            }
        else:
            request["payload"] = {
                "organization_kind": "family",
                "title": "家庭",
                "perception": "熟悉",
                "tags": ["家庭"],
            }
    elif dataset == "monthly_journals":
        request["payload"] = {
            "title": "月记",
            "content": "月度内容",
            "period_start": "2026-08-01",
            "period_end": "2026-08-31",
        }
    else:
        request["payload"] = {
            "title": "周期记",
            "content": "周期内容",
            "period_start": "2026-08-01",
            "period_end": "2026-08-31",
        }
    return request


XINGSHI_MUTATION_CASES = tuple(
    (dataset, action)
    for dataset, actions in XINGSHI_BUSINESS_MUTATION_ACTIONS.items()
    for action in actions
)


def xingshi_row_restore_request() -> dict[str, object]:
    return {
        "backup_id": "backup-2026-08",
        "table_name": "formal_memory_records",
        "target_key": {"memory_id": "memory-1"},
    }


def xingshi_row_restore_receipt(
    request: dict[str, object],
    disposition: str,
    *,
    table_name: str | None = None,
) -> dict[str, object]:
    target_key = deepcopy(request["target_key"])
    receipt: dict[str, object] = {
        "disposition": disposition,
        "restore_attempt_id": "host-restore-attempt-1",
        "backup_id": request["backup_id"],
        "source_run_id": "host-backup-run-1",
        "workspace_id": "host-workspace-1",
        "period_key": "2026-08",
        "backup_created_at_unix_ms": 1_700_000_000_000,
        "expected_manifest_sha256": "a" * 64,
        "manifest_sha256": "a" * 64,
        "table_name": table_name or request["table_name"],
        "target_key": target_key,
        "target_key_sha256": canonical_json_hash(target_key),
        "source_row_key": "row:memory-1",
        "source_row_sha256": "d" * 64,
        "expected_current": {"kind": "row_sha256", "row_sha256": "b" * 64},
        "restored_row_sha256": "e" * 64,
        "error_code": None,
        "restored_at_unix_ms": 1_700_000_001_000,
    }
    if disposition == "row_error":
        receipt.update(
            {
                "manifest_sha256": None,
                "source_row_sha256": None,
                "restored_row_sha256": None,
                "error_code": "xingshi.restore.row_invalid",
            }
        )
    elif disposition == "rebuild_required":
        receipt.update(
            {
                "table_name": table_name or "cognition_fast_map",
                "source_row_key": None,
                "source_row_sha256": None,
                "restored_row_sha256": None,
            }
        )
    return receipt


class XingshiRowRestoreBridge:
    def __init__(self, receipt: dict[str, object]) -> None:
        self.receipt = receipt
        self.calls: list[tuple[str, str, dict[str, object]]] = []

    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        self.calls.append((run_id, operation, payload))
        assert operation == XINGSHI_FORMAL_RESTORE_ROW_OPERATION
        return self.receipt


class XingshiBasicStoreBridge:
    def __init__(self) -> None:
        self.calls: list[tuple[str, str, dict[str, object]]] = []

    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        self.calls.append((run_id, operation, payload))
        if operation == XINGSHI_FORMAL_BASIC_STORE_PROBE_OPERATION:
            return {
                "unit_id": "xingshi_basic_store",
                "state": "quarantined",
                "diagnostic_code": "xingshi.formal.storage_client_lock_poisoned",
                "quarantine_reason": "xingshi.formal.storage_client_lock_poisoned",
                "storage_failure_confirmed": True,
                "connection_replacement_available": True,
                "observed_at_unix_ms": 1,
            }
        if operation == XINGSHI_FORMAL_BASIC_STORE_RECOVER_OPERATION:
            return {
                "accepted": True,
                "task_id": "xingshi-basic-store-recovery-gateway-1",
                "action_ref": XINGSHI_FORMAL_BASIC_STORE_RECOVER_OPERATION,
                "effect_confirmed": True,
            }
        raise AssertionError(operation)


class StalledQueryBridge(XingshiContractBridge):
    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        if operation != XINGSHI_BUSINESS_QUERY_OPERATION:
            return super().request(run_id, operation, payload)
        self.calls.append((run_id, operation, payload))
        return {
            "dataset": payload["dataset"],
            "records": [],
            "limit": payload["limit"],
            "offset": payload["offset"],
            "next_offset": payload["offset"],
            "output_bytes": 2,
            "truncated": True,
        }


class EmptyQueryBridge(XingshiContractBridge):
    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        if operation != XINGSHI_BUSINESS_QUERY_OPERATION:
            return super().request(run_id, operation, payload)
        self.calls.append((run_id, operation, payload))
        return self._page(str(payload["dataset"]), [], payload)


class EmptyFinalChunkBridge(XingshiContractBridge):
    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        if operation != COGNITION_GET_OPERATION:
            return super().request(run_id, operation, payload)
        self.calls.append((run_id, operation, payload))
        return {
            "cognition_id": payload["cognition_id"],
            "modified_at": payload["modified_at"],
            "byte_offset": payload["byte_offset"],
            "chunk_text": "",
            "chunk_bytes": 0,
            "total_bytes": payload["byte_offset"],
            "chunk_sha256": hashlib.sha256(b"").hexdigest(),
            "record_sha256": "a" * 64,
            "next_offset": None,
        }


class HighOffsetChunkBridge(XingshiContractBridge):
    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        self.calls.append((run_id, operation, payload))
        offset = int(payload["byte_offset"])
        chunk = "界".encode("utf-8")
        response: dict[str, object] = {
            "byte_offset": offset,
            "chunk_text": chunk.decode("utf-8"),
            "chunk_bytes": len(chunk),
            "total_bytes": offset + len(chunk) + 1,
            "chunk_sha256": hashlib.sha256(chunk).hexdigest(),
            "record_sha256": "a" * 64,
            "next_offset": offset + len(chunk),
        }
        if operation == COGNITION_GET_OPERATION:
            response.update(
                {
                    "cognition_id": payload["cognition_id"],
                    "modified_at": payload["modified_at"],
                }
            )
        elif operation == XINGSHI_BUSINESS_GET_OPERATION:
            response.update(
                {
                    "dataset": payload["dataset"],
                    "record_id": payload["record_id"],
                    "modified_at": payload["modified_at"],
                }
            )
        elif operation == XINGSHI_COGNITION_AUDIT_OPERATION:
            response.update(
                {
                    "dataset": "cognition_revision_ledger",
                    "revision_id": payload["revision_id"],
                }
            )
        else:
            raise AssertionError(f"unexpected operation: {operation}")
        return response


class LargeAuditBridge(XingshiContractBridge):
    def __init__(self) -> None:
        super().__init__()
        self.audit_record["model_reasoning"] = "理" * 80_000
        self.audit_record["new_cognition_payload"] = {
            "cognition_id": "cog-1",
            "content": "认" * 20_000,
            "notes": "注" * 2_000,
        }


class RawAuditQueryBridge(XingshiContractBridge):
    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        if (
            operation != XINGSHI_COGNITION_AUDIT_OPERATION
            or payload["action"] != "query"
        ):
            return super().request(run_id, operation, payload)
        self.calls.append((run_id, operation, payload))
        return self._page(
            "cognition_revision_ledger",
            [self.audit_record],
            payload,
        )


class FailingBridge:
    def __init__(self, code: str) -> None:
        self.code = code

    def request(
        self,
        run_id: str,
        operation: str,
        payload: dict[str, object],
    ) -> dict[str, object]:
        del run_id, operation, payload
        raise SidecarHostGatewayError(self.code)


class AllowPolicy:
    def evaluate(self, request, definition, context):
        del request, definition, context
        return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.ALLOW)


class DenyPolicy:
    def evaluate(self, request, definition, context):
        del request, definition, context
        return CapabilityPolicyDecision(
            outcome=CapabilityPolicyOutcome.DENY,
            code="test.policy.denied",
            message="denied by test policy",
        )


class RecordingExecutionRecorder:
    def __init__(self) -> None:
        self.requests = []
        self.results = []

    def record_tool_execution_request(
        self,
        request,
        *,
        root_event=None,
        replayed: bool = False,
    ) -> None:
        del root_event
        self.requests.append((request, replayed))

    def record_tool_execution_result(
        self,
        result,
        *,
        root_event=None,
        internal_error=None,
    ) -> None:
        del root_event
        self.results.append((result, internal_error))

    def record_tool_late_result(
        self,
        request,
        payload,
        *,
        root_event=None,
    ) -> None:
        del request, payload, root_event


def invoke_arguments() -> dict[str, Any]:
    return {
        "call": {
            "tool_id": "yichen.resource.read",
            "arguments": {},
        },
    }


def invoke_context(
    *,
    schema: dict[str, Any] | None = None,
    confirmation_grant=None,
    catalog_generation: int = 1,
    definition_hash: str = "b" * 64,
    tool_id: str = "yichen.resource.read",
):
    target = CapabilityInvocationTarget(
        tool_id=tool_id,
        definition_hash=definition_hash,
        catalog_generation=catalog_generation,
        catalog_hash="a" * 64,
        input_schema=schema or {"type": "object"},
    )
    projection = SimpleNamespace(targets=(target,))
    grant = SimpleNamespace(invocation_projection=projection)
    return SimpleNamespace(
        run_id=RUN_ID,
        confirmation_grant=confirmation_grant,
        invocation_grants={"yichen_invoke_tool": grant},
    )


def request(arguments: dict[str, Any]) -> ToolExecutionRequest:
    return ToolExecutionRequest(
        execution_id=EXECUTION_ID,
        run_id=RUN_ID,
        invocation_id=INVOCATION_ID,
        tool_call_id=TOOL_CALL_ID,
        item_index=0,
        capability_id="beichen.yichen.invoke_tool",
        llm_name="yichen_invoke_tool",
        arguments=arguments,
        arguments_hash=canonical_json_hash(arguments),
        catalog_generation=1,
        catalog_hash="c" * 64,
    )


def invoke_registration(
    bridge: FakeBridge,
    *,
    agent_task_registry: RecordingAgentTaskRegistry | None = None,
):
    tasks = agent_task_registry or RecordingAgentTaskRegistry()
    registrations = YichenGatewayCapabilityProvider(
        bridge,
        agent_task_registry_provider=lambda: tasks,
    ).load()
    assert [item.definition.llm_name for item in registrations] == [
        "yichen_current_capabilities",
        "yichen_search_tools",
        "yichen_describe_tool",
        "yichen_invoke_tool",
        "yichen_get_task",
        "xingshi_get_cognition",
        "xingshi_query",
        "xingshi_get_record",
        "xingshi_audit_cognition",
        "xingshi_mutate_business",
        "xingshi_run_formal",
        "xingshi_restore_row",
        "xingshi_basic_store_probe",
        "xingshi_basic_store_recover",
        "xingshi_reference_list",
        "xingshi_reference_describe",
        "xingshi_reference_read_page",
        "xingshi_reference_close",
        "xingshi_repair_catalog",
        "xingshi_repair_probe",
        "xingshi_repair_current_memory",
        "xingshi_repair_memory_inspect",
        "xingshi_repair_memory_restore_propose",
        "xingshi_repair_memory_restore_status",
        "xingshi_repair_current_row",
        "xingshi_repair_maintenance_propose",
        "xingshi_repair_proposal_status",
        "xingshi_repair_restore_propose",
        "xingshi_repair_restore_status",
        "xingshi_repair_inspect_structure",
        "xingshi_repair_structure_propose",
    ]
    return next(
        item
        for item in registrations
        if item.definition.capability_id == "beichen.yichen.invoke_tool"
    )


def test_foundational_entry_exposes_only_the_projected_yichen_registry() -> None:
    registrations = YichenGatewayCapabilityProvider(FakeBridge("ready")).load()
    definitions = {item.definition.llm_name: item.definition for item in registrations}

    current = definitions[CURRENT_CAPABILITIES_SHORTCUT]
    assert current.foundational is True
    assert current.input_schema["properties"] == {}
    assert "yichen_workbench_task_submit" not in definitions
    assert {
        name for name, definition in definitions.items()
        if name in {
            CURRENT_CAPABILITIES_SHORTCUT, "yichen_search_tools",
            "yichen_describe_tool", "yichen_invoke_tool",
        } and definition.foundational
    } == {CURRENT_CAPABILITIES_SHORTCUT}


@pytest.mark.parametrize("status", ["succeeded", "failed"])
def test_registry_query_issues_navigation_and_typed_receipts_only_after_host_success(
    status,
) -> None:
    class Bridge(FakeBridge):
        def request(self, run_id, operation, payload):
            response = super().request(run_id, operation, payload)
            if operation == INVOKE_OPERATION:
                response["status"] = status
            return response

    issued = []
    def issue(**values):
        issued.append(values)
        return SimpleNamespace(expires_at=values["expires_at"])

    repository = SimpleNamespace(issue_definition_receipt=issue)
    bridge = Bridge("ready")
    registrations = YichenGatewayCapabilityProvider(
        bridge, disclosure_repository_provider=lambda: repository
    ).load()
    current = next(
        item for item in registrations
        if item.definition.llm_name == CURRENT_CAPABILITIES_SHORTCUT
    )
    context = SimpleNamespace(
        run_id=RUN_ID,
        invocation_id=INVOCATION_ID,
        logical_work_thread=LOGICAL_WORK_THREAD,
        work_mode="test",
        control_mode=ControlMode.PROJECT,
        confirmation_grant=None,
        catalog_snapshot=SimpleNamespace(
            capabilities=[item.definition for item in registrations],
            generation=1,
            catalog_hash="c" * 64,
        ),
    )
    assert current.guard is not None
    current.guard.evaluate(request({}), current.definition, context)
    assert issued == []
    result = current.handler.execute({}, context)
    assert result["status"] == status
    assert [values["definition"].llm_name for values in issued] == (
        ["yichen_describe_tool", "yichen_search_tools", "yichen_invoke_tool", "yichen_invoke_tool"]
        if status == "succeeded" else []
    )
    expected_operations = [
        SEARCH_OPERATION, DESCRIBE_OPERATION, PREPARE_OPERATION, INVOKE_OPERATION,
    ]
    if status == "succeeded":
        expected_operations += [SEARCH_OPERATION, DESCRIBE_OPERATION] * 2
        assert [values["invocation_target"].tool_id for values in issued[2:]] == [
            WORKBENCH_TASK_SUBMIT_TOOL_ID, MODULE_COMMANDS_TOOL_ID,
        ]
        assert all(item["status"] == "ready" for item in result["output"]["shortcuts"])
    assert [operation for _, operation, _ in bridge.calls] == expected_operations


@pytest.mark.parametrize(
    "failure",
    ["hidden", "describe_failed", "invalid_schema", "expired", "oversized", "union_oversized", "catalog_changed"],
)
def test_registry_shortcuts_isolate_unavailable_target_without_invoke_receipt(failure) -> None:
    class Bridge(FakeBridge):
        def request(self, run_id, operation, payload):
            response = super().request(run_id, operation, payload)
            if operation == SEARCH_OPERATION and payload["query"] == MODULE_COMMANDS_TOOL_ID:
                if failure == "hidden":
                    return {**response, "tools": [], "packages": [], "total": 0}
                if failure == "catalog_changed":
                    response["catalog"]["generation"] = 2
            if operation == DESCRIBE_OPERATION:
                tool_id = payload["tool_id"]
                if tool_id == MODULE_COMMANDS_TOOL_ID:
                    if failure == "describe_failed":
                        raise SidecarHostGatewayError("yichen.tool_gateway_unavailable")
                    if failure == "invalid_schema":
                        response["definition"]["input_schema"] = {"type": "unknown"}
                    if failure == "expired":
                        response["receipt"]["expires_at_unix_ms"] = 2
                    if failure == "oversized":
                        response["definition"]["input_schema"]["description"] = "x" * (256 * 1024)
                if failure == "union_oversized" and tool_id in {
                    WORKBENCH_TASK_SUBMIT_TOOL_ID, MODULE_COMMANDS_TOOL_ID
                }:
                    response["definition"]["input_schema"]["description"] = "x" * (140 * 1024)
            return response

    issued = []

    def issue(**values):
        now = datetime.now(timezone.utc)
        expires_at = values["expires_at"] or now + timedelta(minutes=5)
        if expires_at <= now:
            raise HubRuntimeError("beichen.capability_disclosure_stale", "Expired")
        issued.append(values)
        return SimpleNamespace(expires_at=expires_at)

    bridge = Bridge("ready")
    registrations = YichenGatewayCapabilityProvider(
        bridge,
        disclosure_repository_provider=lambda: SimpleNamespace(issue_definition_receipt=issue),
    ).load()
    current = next(
        item for item in registrations
        if item.definition.llm_name == CURRENT_CAPABILITIES_SHORTCUT
    )
    context = SimpleNamespace(
        run_id=RUN_ID, invocation_id=INVOCATION_ID,
        logical_work_thread=LOGICAL_WORK_THREAD, work_mode="test",
        control_mode=ControlMode.PROJECT, confirmation_grant=None,
        catalog_snapshot=SimpleNamespace(
            capabilities=[item.definition for item in registrations],
            generation=1, catalog_hash="c" * 64,
        ),
    )
    current.guard.evaluate(request({}), current.definition, context)
    result = current.handler.execute({}, context)
    assert result["status"] == "succeeded"
    assert result["output"]["ok"] is True
    shortcuts = {item["tool_id"]: item for item in result["output"]["shortcuts"]}
    assert shortcuts[WORKBENCH_TASK_SUBMIT_TOOL_ID]["status"] == "ready"
    assert shortcuts[MODULE_COMMANDS_TOOL_ID]["status"] == "unavailable"
    assert shortcuts[MODULE_COMMANDS_TOOL_ID]["reason_code"]
    assert "不可直接执行" in result["output"]["shortcuts_guidance"]
    assert {item["definition"].llm_name for item in issued} == {
        "yichen_search_tools", "yichen_describe_tool", "yichen_invoke_tool",
    }
    assert [item["invocation_target"].tool_id for item in issued if item["invocation_target"]] == [
        WORKBENCH_TASK_SUBMIT_TOOL_ID,
    ]


def test_xingshi_row_restore_is_non_foundational_repair_only_administrative_capability() -> (
    None
):
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(
            XingshiRowRestoreBridge(
                xingshi_row_restore_receipt(xingshi_row_restore_request(), "restored")
            )
        ).load()
        if item.definition.llm_name == "xingshi_restore_row"
    )
    definition = registration.definition
    assert definition.capability_id == "beichen.xingshi.restore_row"
    assert definition.access_profile == CapabilityAccessProfile.REPAIR_ONLY
    assert definition.side_effect == CapabilitySideEffect.ADMINISTRATIVE
    assert definition.canonical_action_ref == "system.maintenance"
    assert definition.foundational is False
    assert definition.input_schema["additionalProperties"] is False
    assert set(definition.input_schema["properties"]) == {
        "source",
        "table_name",
        "target_key",
        "expected_current",
        "reason",
    }
    assert definition.output_schema == {"type": "object"}
    assert "expected_current" in definition.input_schema["required"]
    assert "不再直接写入" in definition.description


def test_xingshi_basic_store_recovery_is_probe_then_confirmed_async_repair() -> None:
    bridge = XingshiBasicStoreBridge()
    registrations = YichenGatewayCapabilityProvider(bridge).load()
    by_name = {item.definition.llm_name: item for item in registrations}

    probe = by_name["xingshi_basic_store_probe"]
    assert probe.definition.side_effect == CapabilitySideEffect.READ
    assert probe.definition.foundational is False
    probe_result = probe.handler.execute({}, SimpleNamespace(run_id=RUN_ID))
    assert probe_result["state"] == "quarantined"
    assert probe_result["storage_failure_confirmed"] is True

    recover = by_name["xingshi_basic_store_recover"]
    assert recover.definition.access_profile == CapabilityAccessProfile.REPAIR_ONLY
    assert recover.definition.side_effect == CapabilitySideEffect.ADMINISTRATIVE
    assert recover.definition.canonical_action_ref == "system.maintenance"
    assert "accepted 只表示已受理" in recover.definition.description
    assert "result.outcome.data" in recover.definition.description
    assert "task_queue_settled" in recover.definition.description
    assert "automatic_resume" in recover.definition.description
    assert "model_cancellation_gap_count" in recover.definition.description
    assert "不强制" in recover.definition.description
    assert "任意模块热重载" in recover.definition.description
    assert set(recover.definition.output_schema["properties"]) == {
        "accepted",
        "task_id",
        "action_ref",
        "effect_confirmed",
    }
    accepted = recover.handler.execute(
        {"effect_confirmed": True}, SimpleNamespace(run_id=RUN_ID)
    )
    assert accepted == {
        "accepted": True,
        "task_id": "xingshi-basic-store-recovery-gateway-1",
        "action_ref": XINGSHI_FORMAL_BASIC_STORE_RECOVER_OPERATION,
        "effect_confirmed": True,
    }
    assert bridge.calls == [
        (RUN_ID, XINGSHI_FORMAL_BASIC_STORE_PROBE_OPERATION, {}),
        (
            RUN_ID,
            XINGSHI_FORMAL_BASIC_STORE_RECOVER_OPERATION,
            {"effect_confirmed": True},
        ),
    ]


def test_xingshi_basic_store_recovery_rejects_unconfirmed_or_extra_fields() -> None:
    bridge = XingshiBasicStoreBridge()
    recover = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_basic_store_recover"
    )
    for arguments in (
        {},
        {"effect_confirmed": False},
        {"effect_confirmed": True, "sql": "select 1"},
        {"effect_confirmed": True, "path": "C:/data"},
    ):
        with pytest.raises(HubRuntimeError) as captured:
            recover.handler.execute(arguments, SimpleNamespace(run_id=RUN_ID))
        assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
    assert bridge.calls == []


def test_xingshi_basic_store_recovery_preserves_healthy_no_cache_disposition() -> None:
    recover = next(
        item
        for item in YichenGatewayCapabilityProvider(
            FailingBridge("xingshi.formal.basic_store.recovery_not_required")
        ).load()
        if item.definition.llm_name == "xingshi_basic_store_recover"
    )

    with pytest.raises(HubRuntimeError) as captured:
        recover.handler.execute(
            {"effect_confirmed": True}, SimpleNamespace(run_id=RUN_ID)
        )

    assert captured.value.code == HUB_CAPABILITY_HANDLER_FAILED
    assert captured.value.retryable is False
    assert captured.value.details == {
        "dependency_code": "xingshi.formal.basic_store.recovery_not_required"
    }


def test_xingshi_row_restore_rejects_unknown_executable_fields_before_bridge() -> None:
    bridge = XingshiRowRestoreBridge(
        xingshi_row_restore_receipt(xingshi_row_restore_request(), "restored")
    )
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_restore_row"
    )
    invalid_requests = []
    for field in ("path", "sql", "script"):
        invalid = xingshi_row_restore_request()
        invalid[field] = "must-not-be-forwarded"
        invalid_requests.append(invalid)
    invalid = xingshi_row_restore_request()
    invalid["target_key"] = []
    invalid_requests.append(invalid)
    invalid = xingshi_row_restore_request()
    invalid["table_name"] = "../../outside"
    invalid_requests.append(invalid)

    for arguments in invalid_requests:
        with pytest.raises(HubRuntimeError) as captured:
            registration.handler.execute(arguments, SimpleNamespace(run_id=RUN_ID))
        assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
    assert bridge.calls == []


def test_xingshi_gateway_schemas_start_in_real_capability_registry(
    tmp_path,
) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(YichenGatewayCapabilityProvider(XingshiContractBridge()),),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    try:
        snapshot = registry.snapshot(
            persona.resolve_work_mode("xingshi-gateway"),
            ControlMode.PROJECT,
        )
        llm_names = {item.llm_name for item in snapshot.capabilities}
        assert {
            "xingshi_get_cognition",
            "xingshi_query",
            "xingshi_get_record",
            "xingshi_audit_cognition",
            "xingshi_mutate_business",
            "xingshi_run_formal",
        } <= llm_names
    finally:
        registry.stop()


def test_all_five_xingshi_tools_execute_through_registry_and_executor(
    tmp_path,
) -> None:
    bridge = XingshiContractBridge()
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(YichenGatewayCapabilityProvider(bridge),),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    recorder = RecordingExecutionRecorder()
    executor = CapabilityExecutor(
        registry=registry,
        recorder=recorder,
        policy=AllowPolicy(),
    )
    registry.start()
    executor.start()
    try:
        event = message_event("xingshi:five-tools")
        assert event.execution is not None
        mode_scope = work_mode_scope_key(event)
        mode = persona.resolve_work_mode(mode_scope)
        catalog = registry.snapshot(
            mode,
            event.execution.control_mode,
        )
        context = ToolExecutionContext(
            run_id=RUN_ID,
            invocation_id=INVOCATION_ID,
            event_id=event.event_id,
            source=event.source,
            actor=event.actor,
            session=event.session,
            control_mode=event.execution.control_mode,
            work_mode=mode,
            work_mode_scope_key=mode_scope,
            catalog_snapshot=catalog,
            reply_target=event.reply_target,
            cancellation_check=lambda: False,
        )
        batch = executor.execute_ordered(
            [
                ToolCallItem(
                    tool_name="xingshi_get_cognition",
                    arguments={
                        "cognition_id": "cog-1",
                        "modified_at": COGNITION_MODIFIED_AT,
                    },
                ),
                ToolCallItem(
                    tool_name="xingshi_query",
                    arguments={"dataset": "event_records"},
                ),
                ToolCallItem(
                    tool_name="xingshi_get_record",
                    arguments={
                        "dataset": "weekly_journals",
                        "record_id": "weekly-2026-W31",
                        "modified_at": BUSINESS_MODIFIED_AT,
                    },
                ),
                ToolCallItem(
                    tool_name="xingshi_audit_cognition",
                    arguments={
                        "action": "query",
                        "audit_reason": "执行链验证",
                        "revision_id": "revision-1",
                    },
                ),
                ToolCallItem(
                    tool_name="xingshi_run_formal",
                    arguments={
                        "task_kind": "weekly_journal",
                        "period_key": "2026-W31",
                    },
                ),
            ],
            catalog=catalog,
            context=context,
        )
        assert [item.status for item in batch.results] == [
            ToolExecutionStatus.SUCCEEDED
        ] * 5
        assert [call[1] for call in bridge.calls] == [
            COGNITION_GET_OPERATION,
            XINGSHI_BUSINESS_QUERY_OPERATION,
            XINGSHI_BUSINESS_GET_OPERATION,
            XINGSHI_COGNITION_AUDIT_OPERATION,
            XINGSHI_FORMAL_RUN_ONCE_OPERATION,
        ]
        assert len(recorder.requests) == 5
        assert len(recorder.results) == 5
    finally:
        executor.stop()
        registry.stop()


def test_all_five_xingshi_tools_respect_policy_deny_without_bridge_call(
    tmp_path,
) -> None:
    bridge = XingshiContractBridge()
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(YichenGatewayCapabilityProvider(bridge),),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    recorder = RecordingExecutionRecorder()
    executor = CapabilityExecutor(
        registry=registry,
        recorder=recorder,
        policy=DenyPolicy(),
    )
    calls = [
        ToolCallItem(
            tool_name="xingshi_get_cognition",
            arguments={"cognition_id": "cog-1", "modified_at": COGNITION_MODIFIED_AT},
        ),
        ToolCallItem(
            tool_name="xingshi_query",
            arguments={"dataset": "event_records"},
        ),
        ToolCallItem(
            tool_name="xingshi_get_record",
            arguments={
                "dataset": "weekly_journals",
                "record_id": "weekly-2026-W31",
                "modified_at": BUSINESS_MODIFIED_AT,
            },
        ),
        ToolCallItem(
            tool_name="xingshi_audit_cognition",
            arguments={
                "action": "query",
                "audit_reason": "拒绝边界验证",
                "revision_id": "revision-1",
            },
        ),
        ToolCallItem(
            tool_name="xingshi_run_formal",
            arguments={
                "task_kind": "weekly_journal",
                "period_key": "2026-W31",
            },
        ),
    ]
    registry.start()
    executor.start()
    try:
        event = message_event("xingshi:five-tools-denied")
        assert event.execution is not None
        mode_scope = work_mode_scope_key(event)
        mode = persona.resolve_work_mode(mode_scope)
        catalog = registry.snapshot(
            mode,
            event.execution.control_mode,
        )
        context = ToolExecutionContext(
            run_id=RUN_ID,
            invocation_id=INVOCATION_ID,
            event_id=event.event_id,
            source=event.source,
            actor=event.actor,
            session=event.session,
            control_mode=event.execution.control_mode,
            work_mode=mode,
            work_mode_scope_key=mode_scope,
            catalog_snapshot=catalog,
            reply_target=event.reply_target,
            cancellation_check=lambda: False,
        )

        for call in calls:
            batch = executor.execute_ordered(
                [call],
                catalog=catalog,
                context=context,
            )
            assert len(batch.results) == 1
            assert batch.results[0].status == ToolExecutionStatus.DENIED
            assert batch.results[0].error_code == "test.policy.denied"
        assert bridge.calls == []
        assert len(recorder.requests) == 5
        assert len(recorder.results) == 5
    finally:
        executor.stop()
        registry.stop()


def test_gateway_prompt_surface_is_bounded_tools_not_a_yichen_catalog() -> None:
    registration = invoke_registration(FakeBridge("ready"))
    properties = registration.definition.input_schema["properties"]
    assert set(properties) == {"call"}
    assert "preparation_id" not in properties
    assert "user_confirmed" not in properties
    assert "approved_confirmation" not in properties
    assert list(
        Draft202012Validator(registration.definition.input_schema).iter_errors(
            {
                "tool_id": "yichen.resource.read",
                "arguments": {},
            }
        )
    )


def test_gateway_integrity_bindings_are_host_owned() -> None:
    registrations = YichenGatewayCapabilityProvider(FakeBridge("ready")).load()
    definitions = {item.definition.llm_name: item.definition for item in registrations}
    describe_properties = definitions["yichen_describe_tool"].input_schema["properties"]
    invoke_properties = definitions["yichen_invoke_tool"].input_schema["properties"]
    assert set(describe_properties) == {"tool_id"}
    assert set(invoke_properties) == {"call"}


def test_current_search_describe_invoke_keeps_bindings_inside_host_gateway() -> None:
    class LegacyBridge(FakeBridge):
        def request(self, run_id, operation, payload):
            self.calls.append((run_id, operation, payload))
            catalog = {"generation": 3, "catalog_hash": "a" * 64}
            if operation == SEARCH_OPERATION:
                return {
                    "catalog": catalog,
                    "packages": [
                        {
                            "package_id": "yichen.resource",
                            "version": "0.1.0",
                            "display_name": "Resource",
                            "summary": "Resource tools.",
                            "tool_ids": ["yichen.resource.read"],
                        }
                    ],
                    "tools": [
                        {
                            "tool_id": "yichen.resource.read",
                            "package_id": "yichen.resource",
                            "version": "0.1.0",
                            "display_name": "Read resource",
                            "summary": "Read one resource.",
                            "execution_mode": "immediate",
                            "side_effect": "read",
                            "risk": "routine",
                            "confirmation_policy": "not_required",
                        }
                    ],
                    "total": 1,
                    "truncated": False,
                    "next_cursor": None,
                }
            if operation == DESCRIBE_OPERATION:
                return {
                    "receipt": {
                        "disclosure_id": "disclosure-resource-01",
                        "tool_id": "yichen.resource.read",
                        "definition_hash": "b" * 64,
                        "catalog": catalog,
                        "issued_at_unix_ms": 1,
                        "expires_at_unix_ms": int(time.time() * 1000) + 60_000,
                    },
                    "definition": {
                        "tool_id": "yichen.resource.read",
                        "input_schema": {"type": "object"},
                    },
                }
            if operation == PREPARE_OPERATION:
                return {
                    "preparation_id": "preparation-01",
                    "status": "ready",
                    "confirmation": None,
                    "expires_at_unix_ms": int(time.time() * 1000) + 60_000,
                }
            if operation == INVOKE_OPERATION:
                return {"status": "succeeded", "output": {"ok": True}}
            raise AssertionError(f"unexpected operation: {operation}")

    bridge = LegacyBridge("ready")
    registrations = {
        item.definition.llm_name: item
        for item in YichenGatewayCapabilityProvider(bridge).load()
    }
    context = SimpleNamespace(run_id=RUN_ID, confirmation_grant=None)
    search = registrations["yichen_search_tools"].handler.execute(
        {"query": "resource read"}, context
    )
    assert "catalog" not in search
    disclosure = registrations["yichen_describe_tool"].handler.execute(
        {"tool_id": "yichen.resource.read"}, context
    )
    assert "receipt" not in disclosure
    bridge.calls.clear()
    arguments = invoke_arguments()
    context = invoke_context(catalog_generation=3)
    invoke = registrations["yichen_invoke_tool"]
    decision = invoke.guard.evaluate(request(arguments), invoke.definition, context)
    assert decision.outcome == CapabilityPolicyOutcome.ALLOW
    result = invoke.handler.execute(arguments, context)

    assert result == {"status": "succeeded", "output": {"ok": True}}
    assert [call[1] for call in bridge.calls] == [
        SEARCH_OPERATION,
        DESCRIBE_OPERATION,
        PREPARE_OPERATION,
        INVOKE_OPERATION,
    ]
    assert bridge.calls[0][2] == {
        "query": "yichen.resource.read",
        "limit": 100,
        "cursor": None,
    }


def test_malformed_gateway_receipt_is_rejected_before_bridge_call(tmp_path) -> None:
    bridge = FakeBridge("ready")
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(YichenGatewayCapabilityProvider(bridge),),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    executor = CapabilityExecutor(
        registry=registry,
        recorder=RecordingExecutionRecorder(),
        policy=AllowPolicy(),
    )
    registry.start()
    executor.start()
    try:
        event = message_event("gateway:typed-receipt")
        assert event.execution is not None
        scope = work_mode_scope_key(event)
        mode = persona.resolve_work_mode(scope)
        catalog = registry.snapshot(mode, event.execution.control_mode)
        context = ToolExecutionContext(
            run_id=RUN_ID,
            invocation_id=INVOCATION_ID,
            event_id=event.event_id,
            source=event.source,
            actor=event.actor,
            session=event.session,
            control_mode=event.execution.control_mode,
            work_mode=mode,
            work_mode_scope_key=scope,
            catalog_snapshot=catalog,
            reply_target=event.reply_target,
            cancellation_check=lambda: False,
        )
        malformed = invoke_arguments()
        malformed["catalog"] = {"generation": "1", "catalog_hash": "a" * 64}
        batch = executor.execute_ordered(
            [ToolCallItem(tool_name="yichen_invoke_tool", arguments=malformed)],
            catalog=catalog,
            context=context,
        )
        assert batch.results[0].status == ToolExecutionStatus.FAILED
        assert batch.results[0].error_code == HUB_CAPABILITY_ARGUMENTS_INVALID
        assert bridge.calls == []
    finally:
        executor.stop()
        registry.stop()


def test_malformed_invoke_wrapper_exposes_only_fixed_safe_schema_hint() -> None:
    bridge = FakeBridge("ready")
    registration = invoke_registration(bridge)
    malformed = {
        "call": {
            "tool_id": "yichen.resource.read",
            "goal": "PRIVATE-GOAL",
            "arguments": {},
        }
    }

    with pytest.raises(HubRuntimeError) as captured:
        registration.guard.evaluate(  # type: ignore[union-attr]
            request(malformed),
            registration.definition,
            invoke_context(),
        )

    assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
    assert captured.value.details == {
        "invocation_schema_hint": {"path": "/call"},
    }
    assert "PRIVATE-GOAL" not in str(captured.value.details)
    assert bridge.calls == []


def test_xingshi_surface_exposes_formal_data_but_not_system_log_or_ledger() -> None:
    registrations = YichenGatewayCapabilityProvider(XingshiContractBridge()).load()
    definitions = {item.definition.llm_name: item.definition for item in registrations}

    query_datasets = set(
        definitions["xingshi_query"].input_schema["properties"]["dataset"]["enum"]
    )
    get_datasets = set(
        definitions["xingshi_get_record"].input_schema["properties"]["dataset"]["enum"]
    )
    assert query_datasets == set(XINGSHI_BUSINESS_QUERY_DATASETS)
    assert get_datasets == set(XINGSHI_BUSINESS_GET_DATASETS)
    assert "formal_memory_dialogue" in query_datasets
    assert "formal_memory_dialogue" in get_datasets
    assert "formal_memory_dialogue" not in XINGSHI_BUSINESS_MUTATION_DATASETS
    assert {
        "formal_memory",
        "temporary_knowledge",
        "social_organizations",
    } <= query_datasets
    assert {
        "formal_memory",
        "temporary_knowledge",
        "social_organizations",
    } <= get_datasets
    assert "system_log" not in query_datasets
    assert "system_log" not in get_datasets
    for forbidden in (
        "knowledge_base",
        "pending_knowledge",
        "cognition_revision_ledger",
    ):
        assert (
            forbidden
            not in definitions["xingshi_query"].input_schema["properties"]["dataset"][
                "enum"
            ]
        )
        assert (
            forbidden
            not in definitions["xingshi_get_record"].input_schema["properties"][
                "dataset"
            ]["enum"]
        )
    query_description = definitions["xingshi_query"].description
    get_description = definitions["xingshi_get_record"].description
    assert "临时知识" in query_description
    assert "系统日志" in query_description
    assert "xsy.system_events.latest/read" in query_description
    assert "正式记忆" in get_description
    assert "xsy.system_events.latest/read" in get_description


def test_xingshi_content_tools_use_modified_at_contract() -> None:
    registrations = YichenGatewayCapabilityProvider(XingshiContractBridge()).load()
    definitions = {item.definition.llm_name: item.definition for item in registrations}

    cognition = definitions["xingshi_get_cognition"]
    cognition_input = cognition.input_schema
    cognition_properties = cognition_input["properties"]
    assert "modified_at" in cognition_properties
    assert "revision" not in cognition_properties
    assert cognition_properties["modified_at"]["format"] == "date-time"
    assert cognition_input["required"] == ["cognition_id", "modified_at"]
    cognition_output = cognition.output_schema
    assert "modified_at" in cognition_output["properties"]
    assert "revision" not in cognition_output["properties"]

    business = definitions["xingshi_get_record"]
    business_input = business.input_schema
    business_properties = business_input["properties"]
    assert "modified_at" in business_properties
    assert "revision" not in business_properties
    assert business_properties["modified_at"]["format"] == "date-time"
    assert business_input["required"] == ["dataset", "record_id", "modified_at"]
    business_output = business.output_schema
    assert "modified_at" in business_output["properties"]
    assert "revision" not in business_output["properties"]

    mutation = definitions["xingshi_mutate_business"]
    for branch in mutation.input_schema["oneOf"]:
        properties = branch["properties"]
        if branch["properties"]["action"].get("const") != "create":
            assert "expected_modified_at" in properties
            assert "expected_revision" not in properties
            assert properties["expected_modified_at"]["format"] == "date-time"
    assert "modified_at" in mutation.output_schema["properties"]
    assert "revision" not in mutation.output_schema["properties"]


@pytest.mark.parametrize(("dataset", "action"), XINGSHI_MUTATION_CASES)
@pytest.mark.parametrize("source_ref", [
    "20260827-010203004+0800-000000001A",
    "20260827-010203004-0800-000000001A",
    "m01:1",
    "_source/alias",
])
def test_xingshi_business_mutation_accepts_runtime_source_ids(
    dataset: str, action: str, source_ref: str,
) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    arguments = xingshi_mutation_request(dataset, action)
    arguments["source_refs"] = [source_ref]
    assert not list(Draft202012Validator(registration.definition.input_schema).iter_errors(arguments))
    registration.handler.execute(arguments, SimpleNamespace(run_id=RUN_ID))
    assert bridge.calls[-1][2]["source_refs"] == [source_ref]


@pytest.mark.parametrize(("dataset", "action"), XINGSHI_MUTATION_CASES)
@pytest.mark.parametrize("omitted", [False, True])
def test_xingshi_business_mutation_empty_sources_are_explicit_and_journal_only(
    dataset: str, action: str, omitted: bool,
) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    arguments = xingshi_mutation_request(dataset, action)
    if omitted:
        arguments.pop("source_refs")
    else:
        arguments["source_refs"] = []
    accepted = not omitted and dataset in {
        "weekly_journals", "monthly_journals", "yearly_journals",
    }
    errors = list(Draft202012Validator(registration.definition.input_schema).iter_errors(arguments))
    assert bool(errors) is not accepted
    if accepted:
        result = registration.handler.execute(arguments, SimpleNamespace(run_id=RUN_ID))
        assert result["dataset"] == dataset
        assert bridge.calls[-1] == (RUN_ID, XINGSHI_BUSINESS_MUTATE_OPERATION, arguments)
    else:
        with pytest.raises(HubRuntimeError) as captured:
            registration.handler.execute(arguments, SimpleNamespace(run_id=RUN_ID))
        assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
        assert bridge.calls == []


@pytest.mark.parametrize("dataset", ["weekly_journals", "monthly_journals", "yearly_journals"])
@pytest.mark.parametrize("action", ["create", "update", "delete"])
@pytest.mark.parametrize("source_refs", [None, ["m01:1", "m01:1"], ["source with spaces"]])
def test_xingshi_business_mutation_journals_still_reject_invalid_supplied_sources(
    dataset: str, action: str, source_refs: object,
) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    arguments = xingshi_mutation_request(dataset, action)
    arguments["source_refs"] = source_refs
    assert list(Draft202012Validator(registration.definition.input_schema).iter_errors(arguments))
    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(arguments, SimpleNamespace(run_id=RUN_ID))
    assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
    assert bridge.calls == []


@pytest.mark.parametrize("dataset", ["weekly_journals", "monthly_journals", "yearly_journals"])
def test_xingshi_business_mutation_journal_sources_remain_bounded(dataset: str) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    arguments = xingshi_mutation_request(dataset, "create")
    arguments["source_refs"] = [f"m01:{index}" for index in range(128)]
    registration.handler.execute(arguments, SimpleNamespace(run_id=RUN_ID))
    assert bridge.calls[-1][2]["source_refs"] == arguments["source_refs"]
    arguments["source_refs"] = [f"m01:{index}" for index in range(129)]
    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(arguments, SimpleNamespace(run_id=RUN_ID))
    assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
    assert len(bridge.calls) == 1


@pytest.mark.parametrize("action", ["create", "update"])
def test_xingshi_business_mutation_relationship_edges_still_require_sources(action: str) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    arguments = xingshi_mutation_request("relationship_records", action)
    arguments["payload"]["person_relationships"] = [{
        "target_person_id": "PID_TARGET", "relation_labels": ["friend"], "source_refs": [],
    }]
    assert list(Draft202012Validator(registration.definition.input_schema).iter_errors(arguments))
    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(arguments, SimpleNamespace(run_id=RUN_ID))
    assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
    assert bridge.calls == []


@pytest.mark.parametrize("dataset", ["weekly_journals", "monthly_journals", "yearly_journals"])
def test_xingshi_business_mutation_journals_do_not_add_replace_action(dataset: str) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    arguments = {**xingshi_mutation_request(dataset, "update"), "action": "replace", "source_refs": []}
    assert list(Draft202012Validator(registration.definition.input_schema).iter_errors(arguments))
    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(arguments, SimpleNamespace(run_id=RUN_ID))
    assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
    assert bridge.calls == []


@pytest.mark.parametrize("nested", [False, True])
@pytest.mark.parametrize("source_ref", [
    "20260827-010203004+0800-000000001A",
    "20260230-010203004+0800-000000001A",
    "20260827-250203004+0800-000000001A",
    "20260827-010203004+0860-000000001A",
    "20260827-010203004+0800-0000000000",
    "20260827-010203004+0800-000000001I",
    "arbitrary+text", "source with spaces", "alias\n", "a" * 161,
])
def test_xingshi_business_mutation_checks_top_level_and_edge_sources(
    nested: bool, source_ref: str,
) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    arguments = xingshi_mutation_request("relationship_records", "update")
    if nested:
        arguments["payload"] = {"person_relationships": [{
            "target_person_id": "PID_TARGET", "relation_labels": ["朋友"],
            "source_refs": [source_ref],
        }]}
    else:
        arguments["source_refs"] = [source_ref]
    if source_ref == "20260827-010203004+0800-000000001A":
        registration.handler.execute(arguments, SimpleNamespace(run_id=RUN_ID))
        assert bridge.calls[-1][2] == arguments
    else:
        with pytest.raises(HubRuntimeError) as captured:
            registration.handler.execute(arguments, SimpleNamespace(run_id=RUN_ID))
        assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
        assert bridge.calls == []


@pytest.mark.parametrize("action", ["create", "update"])
def test_cognition_mutation_classification_basis_matches_runtime_limit(action: str) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    arguments = xingshi_mutation_request("cognition_records", action)
    arguments["payload"]["classification_basis"] = "据" * 8192
    registration.handler.execute(arguments, SimpleNamespace(run_id=RUN_ID))
    assert bridge.calls[-1][2] == arguments
    for invalid in ("", "据" * 8193):
        arguments["payload"]["classification_basis"] = invalid
        with pytest.raises(HubRuntimeError) as captured:
            registration.handler.execute(arguments, SimpleNamespace(run_id=RUN_ID))
        assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
    assert len(bridge.calls) == 1


@pytest.mark.parametrize(("dataset", "action"), XINGSHI_MUTATION_CASES)
def test_xingshi_business_mutation_has_one_strict_legal_branch_per_dataset_action(
    dataset: str,
    action: str,
) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    arguments = xingshi_mutation_request(dataset, action)
    validator = Draft202012Validator(registration.definition.input_schema)
    assert list(validator.iter_errors(arguments)) == []

    result = registration.handler.execute(arguments, SimpleNamespace(run_id=RUN_ID))

    assert result["dataset"] == dataset
    assert result["action"] == action
    assert bridge.calls[-1] == (
        RUN_ID,
        XINGSHI_BUSINESS_MUTATE_OPERATION,
        arguments,
    )


def test_xingshi_business_mutation_excludes_formal_and_internal_tables() -> None:
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(XingshiContractBridge()).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    schema = registration.definition.input_schema
    create_event = xingshi_mutation_request("event_records", "create")
    for forbidden in (
        "formal_memory",
        "formal_memory_records",
        "system_log_entries",
        "cognition_fast_map",
        "cognition_revision_ledger",
        "relationship_account_bindings",
        "relationship_person_edges",
        "governance_groups",
    ):
        invalid = {**create_event, "dataset": forbidden}
        assert list(Draft202012Validator(schema).iter_errors(invalid))
        with pytest.raises(HubRuntimeError) as captured:
            registration.handler.execute(invalid, SimpleNamespace(run_id=RUN_ID))
        assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID


@pytest.mark.parametrize(
    ("dataset", "action"),
    (
        ("event_records", "update"),
        ("event_records", "delete"),
        ("cognition_records", "retire"),
        ("social_organizations", "membership_detach"),
        ("weekly_journals", "update"),
        ("weekly_journals", "delete"),
        ("monthly_journals", "update"),
        ("monthly_journals", "delete"),
        ("yearly_journals", "update"),
        ("yearly_journals", "delete"),
    ),
)
def test_xingshi_business_mutation_requires_exact_current_target_modified_at(
    dataset: str,
    action: str,
) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    invalid = xingshi_mutation_request(dataset, action)
    if dataset in {"weekly_journals", "monthly_journals", "yearly_journals"}:
        invalid["source_refs"] = []
    invalid.pop("expected_modified_at")

    assert list(
        Draft202012Validator(registration.definition.input_schema).iter_errors(invalid)
    )
    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(invalid, SimpleNamespace(run_id=RUN_ID))
    assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
    assert bridge.calls == []


def test_xingshi_business_mutation_rejects_blank_reason_before_host() -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    invalid = xingshi_mutation_request("event_records", "create")
    invalid["reason"] = "   "

    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(invalid, SimpleNamespace(run_id=RUN_ID))
    assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
    assert bridge.calls == []


def test_xingshi_business_mutation_rejects_unknown_relationship_fields() -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    invalid = xingshi_mutation_request("relationship_records", "update")
    payload = dict(invalid["payload"])
    payload["qq_number"] = "123"
    invalid["payload"] = payload
    invalid["actor"] = "must-not-be-forwarded"

    assert list(
        Draft202012Validator(registration.definition.input_schema).iter_errors(invalid)
    )
    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(invalid, SimpleNamespace(run_id=RUN_ID))
    assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
    assert bridge.calls == []


def test_xingshi_relationship_mutation_schema_accepts_only_a_nonempty_partial_patch() -> (
    None
):
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(XingshiContractBridge()).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    schema = registration.definition.input_schema
    partial = xingshi_mutation_request("relationship_records", "update")
    partial["payload"] = {"temporary_notes": "仅修改本字段"}
    assert list(Draft202012Validator(schema).iter_errors(partial)) == []

    empty = dict(partial)
    empty["payload"] = {}
    assert list(Draft202012Validator(schema).iter_errors(empty))

    empty_identity = dict(partial)
    empty_identity["payload"] = {"objective_identity_attributes": {}}
    assert list(Draft202012Validator(schema).iter_errors(empty_identity)) == []


def test_xingshi_relationship_mutation_description_explains_identity_merge_contract() -> (
    None
):
    definition = next(
        item.definition
        for item in YichenGatewayCapabilityProvider(XingshiContractBridge()).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    assert "局部字段 patch" in definition.description
    assert "按键合并" in definition.description
    assert "xingshi_get_record" in definition.description
    assert "remove_objective_identity_attribute_keys" in definition.description
    assert "disposition=unchanged" in definition.description
    assert "未知时保持空对象" in definition.description
    assert "真实 PID_" in definition.description
    assert "支持 create 和 update" in definition.description
    assert "领域宿主分配真实 PID_" in definition.description
    assert "自动整理不排斥直接修订" in definition.description
    assert "不能用 QQ 号或渠道账号代替" in definition.description
    assert "person_id、expected_modified_at" in definition.description
    assert "按来源语义而非标签词名" in definition.description
    assert "通用简称、外号、字号" in definition.description
    assert "仅见QQ平台昵称" in definition.description
    assert "服务器owner或administrator角色不等于本机原生主人" in definition.description
    assert "不退回客观身份字段存账号" in definition.description
    assert "objective_identity_attributes.qq" not in definition.description
    schema_text = json.dumps(definition.input_schema, ensure_ascii=False)
    assert "标签可自定义，不要求real_name" in schema_text
    relationship_fields = next(
        branch["properties"]["payload"]["properties"]
        for branch in definition.input_schema["oneOf"]
        if branch["properties"]["dataset"]["const"] == "relationship_records"
        and branch["properties"]["action"]["const"] == "update"
    )
    guidance = relationship_fields["objective_identity_attributes"]["description"]
    assert "相对稳定、用于辨认" in guidance
    assert "爱好、身体情况、经历" in guidance
    assert "协会会员" in guidance and "social_organizations" in guidance
    assert all(field in guidance for field in (
        "temporary_notes", "knowledge_and_experiences", "long_term_summary",
    ))
    assert "渠道身份的增删及平台参考资料" in schema_text
    assert "可自定义的多值平台参考属性" in schema_text
    assert "stable_endpoint=qq" in definition.description
    assert "不要求先连接机器人或知道机器人QQ号" in definition.description
    assert "前导零" in definition.description
    assert "不同人物命中明确冲突" in definition.description
    assert "填写的source字符串不能替代宿主可信来源" in definition.description
    assert "QQ 的静态平台端点填 qq" in schema_text
    assert "不要求端点在线" in schema_text


@pytest.mark.parametrize(
    ("action", "keys", "same_key", "valid"),
    [
        ("update", ["obsolete"], False, True),
        ("create", ["obsolete"], False, False),
        ("update", ["obsolete"], True, False),
        ("update", ["obsolete", "obsolete"], False, False),
        ("update", ["person_id"], False, False),
        ("update", [" "], False, False),
        ("update", ["\x00"], False, False),
        ("update", ["x" * 161], False, False),
        ("update", [f"key-{i}" for i in range(129)], False, False),
        ("update", [], False, False),
        ("update", [1], False, False),
        ("update", "obsolete", False, False),
        ("update", None, False, False),
    ],
)
def test_xingshi_relationship_mutation_removes_only_explicit_objective_keys(
    action: str, keys: object, same_key: bool, valid: bool
) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    arguments = xingshi_mutation_request("relationship_records", action)
    if action == "update":
        arguments["payload"] = {
            "objective_identity_attributes": {
                "obsolete" if same_key else "retained": "new value",
            },
        }
    arguments["payload"]["remove_objective_identity_attribute_keys"] = keys
    context = SimpleNamespace(run_id=RUN_ID)
    if valid:
        result = registration.handler.execute(arguments, context)
        assert result["disposition"] == "updated"
        assert len(bridge.calls) == 1
        assert bridge.calls[0][2]["payload"] == arguments["payload"]
    else:
        with pytest.raises(HubRuntimeError) as captured:
            registration.handler.execute(arguments, context)
        assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
        assert bridge.calls == []


@pytest.mark.parametrize(
    ("dataset", "action", "keys", "set_same", "valid"),
    [
        ("event_records", "update", ["notes", "score"], False, True),
        ("temporary_knowledge", "update", ["classification_basis", "tags"], False, True),
        ("cognition_records", "update", ["short_summary", "action_hint"], False, True),
        ("social_organizations", "update", ["tags", "memo"], False, True),
        ("social_organizations", "membership_update", ["notes"], False, True),
        ("monthly_journals", "update", ["last_month_plan_review"], False, True),
        ("event_records", "create", ["notes"], False, False),
        ("event_records", "update", ["notes"], True, False),
        ("event_records", "update", ["summary"], False, False),
        ("event_records", "update", ["source_refs_json"], False, False),
        ("event_records", "update", ["notes", "notes"], False, False),
        ("event_records", "update", [], False, False),
        ("event_records", "update", [1], False, False),
        ("event_records", "update", None, False, False),
        ("social_organizations", "membership_update", ["relation_label"], False, False),
        ("social_organizations", "membership_attach", ["notes"], False, False),
        ("weekly_journals", "update", ["last_month_plan_review"], False, False),
        ("relationship_records", "update", ["temporary_notes"], False, False),
    ],
)
def test_xingshi_business_mutation_clear_fields_are_typed_and_owner_scoped(
    dataset: str, action: str, keys: object, set_same: bool, valid: bool
) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    arguments = xingshi_mutation_request(dataset, action)
    patch = arguments["payload"]
    if isinstance(keys, list) and not set_same:
        for key in keys:
            patch.pop(key, None)
    if dataset == "social_organizations" and action == "membership_update" and valid:
        patch.pop("relation_label")
    patch["clear_fields"] = keys
    context = SimpleNamespace(run_id=RUN_ID)
    if valid:
        result = registration.handler.execute(arguments, context)
        assert result["disposition"] in {"updated", "membership_updated"}
        assert len(bridge.calls) == 1
        assert bridge.calls[0][2]["payload"] == patch
    else:
        with pytest.raises(HubRuntimeError) as captured:
            registration.handler.execute(arguments, context)
        assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
        assert bridge.calls == []


@pytest.mark.parametrize(
    ("dataset", "action", "modified_at", "valid"),
    [
        ("relationship_records", "update", "2026-08-30T17:00:00.000Z", True),
        ("relationship_records", "update", "2026-08-30T17:00:00.001Z", False),
        ("relationship_records", "create", BUSINESS_MODIFIED_AT, False),
        ("event_records", "update", BUSINESS_MODIFIED_AT, True),
        ("temporary_knowledge", "update", BUSINESS_MODIFIED_AT, True),
        ("cognition_records", "update", BUSINESS_MODIFIED_AT, True),
        ("social_organizations", "update", BUSINESS_MODIFIED_AT, True),
        ("social_organizations", "membership_update", BUSINESS_MODIFIED_AT, True),
        ("social_organizations", "membership_attach", BUSINESS_MODIFIED_AT, False),
        ("social_organizations", "membership_detach", BUSINESS_MODIFIED_AT, False),
        ("weekly_journals", "update", BUSINESS_MODIFIED_AT, True),
        ("monthly_journals", "update", BUSINESS_MODIFIED_AT, True),
        ("yearly_journals", "update", BUSINESS_MODIFIED_AT, True),
    ],
)
def test_xingshi_business_mutation_unchanged_requires_matching_update_cas(
    dataset: str, action: str, modified_at: str, valid: bool
) -> None:
    class NoEffectBridge(XingshiContractBridge):
        def request(
            self,
            run_id: str,
            operation: str,
            payload: dict[str, object],
        ) -> dict[str, object]:
            response = super().request(run_id, operation, payload)
            if operation == XINGSHI_BUSINESS_MUTATE_OPERATION:
                response.update(disposition="unchanged", modified_at=modified_at)
            return response

    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(NoEffectBridge()).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    arguments = xingshi_mutation_request(dataset, action)
    context = SimpleNamespace(run_id=RUN_ID)
    if valid:
        result = registration.handler.execute(arguments, context)
        assert result["disposition"] == "unchanged"
        assert result["modified_at"] == modified_at
        assert result["mutation_id"] == "mutation-1"
    else:
        with pytest.raises(HubRuntimeError) as captured:
            registration.handler.execute(arguments, context)
        assert captured.value.code == HUB_CAPABILITY_HANDLER_FAILED


def test_xingshi_relationship_mutation_schema_accepts_static_qq_without_bot_metadata() -> None:
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(XingshiContractBridge()).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    arguments = xingshi_mutation_request("relationship_records", "update")
    arguments["payload"] = {
        "channel_identities": [{
            "action": "upsert",
            "ingress_domain": "external_channel",
            "stable_endpoint": "qq",
            "channel_account_id": " 00020002 ",
            "nicknames": ["platform-reference"],
            "attributes": {"custom_reference": ["known-value"]},
        }],
    }
    assert list(
        Draft202012Validator(registration.definition.input_schema).iter_errors(arguments)
    ) == []


def test_xingshi_business_mutation_relationship_delete_requires_pid_cas_and_no_payload() -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    context = SimpleNamespace(run_id=RUN_ID)
    request = xingshi_mutation_request("relationship_records", "delete")
    for invalid in [
        {**request, "payload": {}},
        {**request, "source_refs": []},
        {key: value for key, value in request.items() if key != "expected_modified_at"},
        {**{key: value for key, value in request.items() if key != "person_id"},
         "record_id": "wrong-target-kind"},
    ]:
        assert list(Draft202012Validator(registration.definition.input_schema).iter_errors(invalid))
        with pytest.raises(HubRuntimeError) as captured:
            registration.handler.execute(invalid, context)
        assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
    assert bridge.calls == []
    receipt = registration.handler.execute(request, context)
    assert receipt["disposition"] == "deleted"
    assert receipt["person_id"] == request["person_id"]
    assert receipt["modified_at"] is None
    assert len(bridge.calls) == 1 and "payload" not in bridge.calls[0][2]


@pytest.mark.parametrize("code", [
    "self_identity_restricted",
    "person_delete_protected",
    "person_delete_governance_reference",
    "person_delete_native_identity",
    "person_delete_organization_membership",
    "person_delete_incoming_relationship",
    "person_delete_outgoing_relationship",
    "person_delete_projection_mismatch",
    "restore_error_requires_recovery",
])
def test_xingshi_business_mutation_protected_targets_return_specific_nonretryable_feedback(code: str) -> None:
    code = f"xingshi.business.{code}"
    registration = next(
        item for item in YichenGatewayCapabilityProvider(FailingBridge(code)).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    action = "update" if code.endswith("self_identity_restricted") else "delete"
    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(xingshi_mutation_request("relationship_records", action),
            SimpleNamespace(run_id=RUN_ID))
    error = captured.value
    assert error.code == HUB_CAPABILITY_HANDLER_FAILED
    assert error.retryable is False
    assert error.details["dependency_code"] == code
    assert "host gateway request failed" not in str(error)


def test_xingshi_business_mutation_rejects_mismatched_host_receipt() -> None:
    class WrongReceiptBridge(XingshiContractBridge):
        def request(
            self,
            run_id: str,
            operation: str,
            payload: dict[str, object],
        ) -> dict[str, object]:
            response = super().request(run_id, operation, payload)
            if operation == XINGSHI_BUSINESS_MUTATE_OPERATION:
                response["disposition"] = "updated"
            return response

    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(WrongReceiptBridge()).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )

    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(
            xingshi_mutation_request("event_records", "create"),
            SimpleNamespace(run_id=RUN_ID),
        )
    assert captured.value.code == HUB_CAPABILITY_HANDLER_FAILED


@pytest.mark.parametrize(
    "bridge_code",
    (
        "xingshi.business.state_changed",
        "xingshi.business.forbidden",
        "beichen.governance.context_scope_unavailable",
        "beichen.governance.context_scope_mismatch",
        "beichen.governance.identity_unresolved",
        "beichen.governance.invalid_request",
        "beichen.governance.invalid_permission",
        "beichen.governance.not_found",
        "beichen.governance.state_changed",
        "beichen.governance.forbidden",
        "beichen.governance.integrity_unavailable",
        "beichen.governance.unavailable",
    ),
)
def test_xingshi_business_mutation_preserves_safe_nonretryable_host_errors(
    bridge_code: str,
) -> None:
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(FailingBridge(bridge_code)).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )

    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(
            xingshi_mutation_request("event_records", "create"),
            SimpleNamespace(run_id=RUN_ID),
        )

    assert captured.value.code == HUB_CAPABILITY_HANDLER_FAILED
    assert captured.value.retryable is False
    assert captured.value.details == {"dependency_code": bridge_code}


@pytest.mark.parametrize("code", [
    "beichen.governance.invalid_request: private SQL and identity details",
    "beichen.governance.unknown_internal_failure",
    "xingshi.business.invalid_content: private SQL and identity details",
    "xingshi.business.unknown_internal_failure",
])
def test_xingshi_mutation_does_not_expose_arbitrary_governance_error_text(code: str) -> None:
    registration = next(
        item for item in YichenGatewayCapabilityProvider(FailingBridge(code)).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(
            xingshi_mutation_request("relationship_records", "update"),
            SimpleNamespace(run_id=RUN_ID),
        )
    assert captured.value.details == {"dependency_code": "yichen.tool_gateway_failed"}
    assert code not in str(captured.value)


@pytest.mark.parametrize("field", [
    "payload", "source_refs", "content", "occurred_week", "period",
    "identity_attributes", "channel_identities", "person_relationships",
    "notes", "title", "summary", "classification_basis", "temporary_notes",
    "long_term_summary", "short_summary", "objective_attribute_removals", "clear_fields", "request",
])
def test_xingshi_mutation_host_validation_errors_use_static_safe_feedback(field: str) -> None:
    code = f"xingshi.business.invalid_{field}"
    registration = next(
        item for item in YichenGatewayCapabilityProvider(FailingBridge(code)).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(
            xingshi_mutation_request("event_records", "create"),
            SimpleNamespace(run_id=RUN_ID),
        )
    error = captured.value
    assert error.code == HUB_CAPABILITY_HANDLER_FAILED
    assert error.retryable is False
    assert error.details["dependency_code"] == code
    assert "host gateway request failed" not in str(error)
    if field == "request":
        assert error.details == {"dependency_code": code}
    else:
        path = {
            "payload": "payload", "source_refs": "source_refs",
            "identity_attributes": "payload.objective_identity_attributes",
            "objective_attribute_removals": "payload.remove_objective_identity_attribute_keys",
            "period": "payload.period_start/period_end",
        }.get(field, f"payload.{field}")
        assert error.details == {"dependency_code": code, "field_path": path}


def test_relationship_create_rejects_model_supplied_existing_identity() -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    invalid = xingshi_mutation_request("relationship_records", "update")
    invalid["action"] = "create"
    assert list(Draft202012Validator(registration.definition.input_schema).iter_errors(invalid))
    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(invalid, SimpleNamespace(run_id=RUN_ID))
    assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
    assert bridge.calls == []


def test_xingshi_business_mutation_is_low_frequency_write_not_foundational() -> None:
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(XingshiContractBridge()).load()
        if item.definition.llm_name == "xingshi_mutate_business"
    )
    definition = registration.definition
    assert definition.capability_id == "beichen.xingshi.mutate_business"
    assert definition.foundational is False
    assert definition.side_effect == CapabilitySideEffect.WRITE
    assert "不得修改正式记忆" in definition.description
    assert "person_id、expected_modified_at" in definition.description
    assert "modified_at 原样填入 expected_modified_at" in definition.description
    assert "query" in definition.description
    assert set(XINGSHI_BUSINESS_MUTATION_DATASETS) == {
        "event_records",
        "cognition_records",
        "temporary_knowledge",
        "relationship_records",
        "social_organizations",
        "weekly_journals",
        "monthly_journals",
        "yearly_journals",
    }
    assert XINGSHI_BUSINESS_MUTATION_ACTIONS["relationship_records"] == ("create", "update", "delete")


def test_cognition_chunks_reassemble_exact_long_chinese_record() -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_get_cognition"
    )
    chunks: list[str] = []
    offset = 0

    while True:
        result = registration.handler.execute(
            {
                "cognition_id": "cog-1",
                "modified_at": COGNITION_MODIFIED_AT,
                "byte_offset": offset,
                "max_output_bytes": 1024,
            },
            SimpleNamespace(run_id=RUN_ID),
        )
        chunks.append(str(result["chunk_text"]))
        assert "chunk_sha256" not in result
        assert "record_sha256" not in result
        next_offset = result["next_offset"]
        if next_offset is None:
            break
        assert next_offset > offset
        offset = int(next_offset)

    reassembled = "".join(chunks).encode("utf-8")
    expected = json.dumps(
        bridge.cognition_record,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")
    assert len(chunks) > 1
    assert reassembled == expected
    assert bridge.calls[0] == (
        RUN_ID,
        COGNITION_GET_OPERATION,
        {
            "cognition_id": "cog-1",
            "modified_at": COGNITION_MODIFIED_AT,
            "byte_offset": 0,
            "max_output_bytes": 1024,
        },
    )


def test_business_chunks_reassemble_without_internal_hash_checks(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_get_record"
    )
    chunks: list[str] = []
    offset = 0
    while True:
        result = registration.handler.execute(
            {
                "dataset": "weekly_journals",
                "record_id": "weekly-2026-W31",
                "modified_at": BUSINESS_MODIFIED_AT,
                "byte_offset": offset,
                "max_output_bytes": 1024,
            },
            SimpleNamespace(run_id=RUN_ID),
        )
        chunks.append(str(result["chunk_text"]))
        assert "chunk_sha256" not in result
        assert "record_sha256" not in result
        if result["next_offset"] is None:
            break
        offset = int(result["next_offset"])

    expected = json.dumps(
        bridge.business_record,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    )
    assert len(chunks) > 1
    assert "".join(chunks) == expected

    legacy = next(
        item
        for item in YichenGatewayCapabilityProvider(
            XingshiContractBridge(include_legacy_hashes=True)
        ).load()
        if item.definition.llm_name == "xingshi_get_record"
    )

    def unexpected_hash(*_args, **_kwargs):
        raise AssertionError("ordinary record reads must not hash each chunk")

    monkeypatch.setattr(hashlib, "sha256", unexpected_hash)
    legacy_result = legacy.handler.execute(
        {
            "dataset": "weekly_journals",
            "record_id": "weekly-2026-W31",
            "modified_at": BUSINESS_MODIFIED_AT,
            "byte_offset": 0,
            "max_output_bytes": 1024,
        },
        SimpleNamespace(run_id=RUN_ID),
    )
    assert legacy_result["chunk_text"] == chunks[0]
    assert "chunk_sha256" not in legacy_result
    assert "record_sha256" not in legacy_result


def test_chunk_read_rejects_empty_final_page_at_total_offset() -> None:
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(EmptyFinalChunkBridge()).load()
        if item.definition.llm_name == "xingshi_get_cognition"
    )
    with pytest.raises(ValueError, match="byte receipt"):
        registration.handler.execute(
            {
                "cognition_id": "cog-1",
                "modified_at": COGNITION_MODIFIED_AT,
                "byte_offset": 10,
            },
            SimpleNamespace(run_id=RUN_ID),
        )


@pytest.mark.parametrize(
    "modified_at",
    ("2026-08-31T00:00:00", "2026-02-30T00:00:00Z"),
)
def test_xingshi_content_reads_reject_invalid_modified_at(modified_at: str) -> None:
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(XingshiContractBridge()).load()
        if item.definition.llm_name == "xingshi_get_cognition"
    )
    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(
            {"cognition_id": "cog-1", "modified_at": modified_at},
            SimpleNamespace(run_id=RUN_ID),
        )
    assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID


@pytest.mark.parametrize(
    ("tool_name", "arguments"),
    [
        (
            "xingshi_get_cognition",
            {
                "cognition_id": "cog-1",
                "modified_at": COGNITION_MODIFIED_AT,
            },
        ),
        (
            "xingshi_get_record",
            {
                "dataset": "weekly_journals",
                "record_id": "weekly-2026-W31",
                "modified_at": BUSINESS_MODIFIED_AT,
            },
        ),
        (
            "xingshi_audit_cognition",
            {
                "action": "read",
                "revision_id": "revision-1",
                "audit_reason": "验证跨16MiB账本读取",
            },
        ),
    ],
)
def test_ledger_chunk_offsets_cross_sixteen_mib_and_stop_at_512_mib(
    tool_name: str,
    arguments: dict[str, object],
) -> None:
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(HighOffsetChunkBridge()).load()
        if item.definition.llm_name == tool_name
    )
    schema = registration.definition.input_schema["properties"]["byte_offset"]
    assert schema["maximum"] == MAX_XINGSHI_LEDGER_RECORD_BYTES
    high_offset = 16 * 1024 * 1024 + 1
    result = registration.handler.execute(
        {
            **arguments,
            "byte_offset": high_offset,
            "max_output_bytes": 1024,
        },
        SimpleNamespace(run_id=RUN_ID),
    )
    assert result["byte_offset"] == high_offset
    assert result["next_offset"] == high_offset + len("界".encode("utf-8"))
    assert result["total_bytes"] > 16 * 1024 * 1024

    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(
            {
                **arguments,
                "byte_offset": MAX_XINGSHI_LEDGER_RECORD_BYTES + 1,
                "max_output_bytes": 1024,
            },
            SimpleNamespace(run_id=RUN_ID),
        )
    assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID


@pytest.mark.parametrize("dataset", XINGSHI_BUSINESS_QUERY_DATASETS)
def test_each_allowlisted_business_dataset_uses_bounded_query_defaults(
    dataset: str,
) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_query"
    )
    result = registration.handler.execute(
        {"dataset": dataset},
        SimpleNamespace(run_id=RUN_ID),
    )
    assert result["records"][0]["record_id"] == "weekly-2026-W31"
    assert "已返回候选记录" in result["search_guidance"]
    assert "next_cursor" in result["search_guidance"]
    assert bridge.calls[-1] == (
        RUN_ID,
        XINGSHI_BUSINESS_QUERY_OPERATION,
        {
            "dataset": dataset,
            "query_text": None,
            "limit": 20,
            "offset": 0,
            "max_output_bytes": 24576,
        },
    )


@pytest.mark.parametrize("dataset", XINGSHI_BUSINESS_QUERY_DATASETS)
def test_xingshi_query_projects_system_fields_without_rewriting_content(
    dataset: str,
) -> None:
    digest = "a" * 64
    content = {
        "origin_m01_seq": 17,
        "origin_m01_final_hash": digest,
        "text": f"正文仍保留哈希文本 {digest}",
    }
    business_record = {
        "record_id": "business-record-1",
        "modified_at": BUSINESS_MODIFIED_AT,
        "source_path_ref": "opaque-path-digest",
        "origin_m01_seq": 17,
        "origin_m01_information_id": "internal-information-id",
        "origin_m01_final_hash": digest,
        "origin_m01_journal_content_hash": digest,
        "target_key_sha256": digest,
        "error_record_id": f"restore_error:{digest}",
        "source_thread_id": "thread-1",
        "path": "真实业务路径",
        "person_id": "person-1",
        "objective_identity_attributes": {"name": "业务身份"},
        "content": content,
        "sender_label": "历史发言者",
        "source_channel": "external_channel / qq:bot",
        "source_activity_scope": "group:demo",
        "memory_type": "inbound.human_message",
        "memory_status": "conflict",
        "content_preview": "真实对话预览",
        "content_preview_truncated": True,
    }
    restore_preview = json.dumps(
        business_record,
        ensure_ascii=False,
        sort_keys=True,
    )
    records = [
        business_record,
        {
            "record_id": f"restore_error:{digest}",
            "record_kind": "restore_error",
            "error_record_id": f"restore_error:{digest}",
            "restore_error": {
                "target_key": {"record_id": "business-record-2"},
                "target_key_sha256": digest,
                "source_row_key": "legacy-row-2",
                "source_kind": "legacy",
                "source_id": "migration-1",
                "operation": "insert",
                "error_code": "malformed_row",
                "source_row_preview": restore_preview,
                "created_at_unix_ms": 1_788_000_000_000,
                "updated_at_unix_ms": 1_788_000_000_123,
            },
        },
    ]
    expected_records = [
        {
            "record_id": "business-record-1",
            "modified_at": BUSINESS_MODIFIED_AT,
            "source_thread_id": "thread-1",
            "path": "真实业务路径",
            "person_id": "person-1",
            "objective_identity_attributes": {"name": "业务身份"},
            "content": content,
            "sender_label": "历史发言者",
            "source_channel": "external_channel / qq:bot",
            "source_activity_scope": "group:demo",
            "memory_type": "inbound.human_message",
            "memory_status": "conflict",
            "content_preview": "真实对话预览",
            "content_preview_truncated": True,
        },
        {
            "record_id": f"restore_error:{digest}",
            "record_kind": "restore_error",
            "restore_error": {
                "target_key": {"record_id": "business-record-2"},
                "operation": "insert",
                "error_code": "malformed_row",
                "created_at_unix_ms": 1_788_000_000_000,
                "updated_at_unix_ms": 1_788_000_000_123,
            },
        },
    ]

    class QueryProjectionBridge(XingshiContractBridge):
        def __init__(self) -> None:
            super().__init__()
            self.query_response: dict[str, object] | None = None

        def request(
            self,
            run_id: str,
            operation: str,
            payload: dict[str, object],
        ) -> dict[str, object]:
            if operation != XINGSHI_BUSINESS_QUERY_OPERATION:
                return super().request(run_id, operation, payload)
            self.calls.append((run_id, operation, payload))
            self.query_response = self._page(str(payload["dataset"]), records, payload)
            return self.query_response

    bridge = QueryProjectionBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_query"
    )
    raw_records = deepcopy(records)
    offset = 0 if dataset in {"formal_memory", "formal_memory_dialogue"} else 7
    result = registration.handler.execute(
        {"dataset": dataset, "limit": 2, "offset": offset},
        SimpleNamespace(run_id=RUN_ID),
    )

    assert result["offset"] == offset
    assert result["records"] == expected_records
    assert restore_preview not in json.dumps(result["records"], ensure_ascii=False)
    assert bridge.query_response is not None
    assert bridge.query_response["records"] == raw_records
    assert bridge.query_response["output_bytes"] != result["output_bytes"]
    expected_output_bytes = len(
        json.dumps(
            result["records"], ensure_ascii=False, sort_keys=True, separators=(",", ":")
        ).encode("utf-8")
    )
    assert result["output_bytes"] == expected_output_bytes


def test_empty_business_query_guides_progressive_full_dataset_search() -> None:
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(EmptyQueryBridge()).load()
        if item.definition.llm_name == "xingshi_query"
    )
    result = registration.handler.execute(
        {"dataset": "formal_memory", "query_text": "uncertain memory"},
        SimpleNamespace(run_id=RUN_ID),
    )
    assert result["records"] == []
    assert "本次检索未命中" in result["search_guidance"]
    assert "整串子串匹配" in result["search_guidance"]
    assert "普通回忆不要改翻系统日志" in result["search_guidance"]


def test_formal_recall_cursor_and_dialogue_read_are_round_trippable() -> None:
    class CursorBridge(XingshiContractBridge):
        def request(self, run_id, operation, payload):
            response = super().request(run_id, operation, payload)
            if operation == XINGSHI_BUSINESS_QUERY_OPERATION:
                response.update(next_cursor=None, snapshot_high_watermark=42, restore_error_count=1)
            return response

    bridge = CursorBridge()
    registrations = {item.definition.llm_name: item for item in YichenGatewayCapabilityProvider(bridge).load()}
    query = registrations["xingshi_query"]
    result = query.handler.execute({"dataset": "formal_memory_dialogue", "cursor": "opaque-cursor"}, SimpleNamespace(run_id=RUN_ID))
    assert bridge.calls[-1][2]["cursor"] == "opaque-cursor"
    assert result["snapshot_high_watermark"] == 42
    assert result["next_cursor"] is None
    assert "不代表完整记忆库" in result["search_guidance"]
    assert not list(Draft202012Validator(query.definition.output_schema).iter_errors(result))
    read = registrations["xingshi_get_record"]
    result = read.handler.execute({"dataset": "formal_memory_dialogue", "record_id": "memory-1", "modified_at": BUSINESS_MODIFIED_AT, "byte_offset": 0}, SimpleNamespace(run_id=RUN_ID))
    assert bridge.calls[-1][2]["dataset"] == "formal_memory"
    assert result["dataset"] == "formal_memory"
    for arguments in ({"dataset": "formal_memory", "offset": 2}, {"dataset": "event_records", "cursor": "opaque-cursor"}):
        with pytest.raises(HubRuntimeError):
            query.handler.execute(arguments, SimpleNamespace(run_id=RUN_ID))


_RECALL_PATH = {
    "ingress_domain": "external_channel",
    "stable_endpoint": "qq:source-bot",
    "activity_scope": "group:source-session",
}


class _RecallSourcePathBridge(XingshiContractBridge):
    def __init__(self, source_path):
        super().__init__()
        self.source_path = source_path

    def request(self, run_id, operation, payload):
        self.calls.append((run_id, operation, payload))
        row = {"record_id": "memory-1", "content_preview": "Historical text"}
        if self.source_path is not None:
            row["source_path"] = self.source_path
        response = self._page(str(payload["dataset"]), [row], payload)
        response.update(next_cursor=None, snapshot_high_watermark=42, restore_error_count=0)
        return response


@pytest.mark.parametrize("origin", ["native", "qq.direct", "qq.group"])
def test_explicit_recall_is_read_only_with_no_trigger_identity_in_the_request(origin) -> None:
    bridge = _RecallSourcePathBridge(_RECALL_PATH)
    query = next(item for item in YichenGatewayCapabilityProvider(bridge).load()
                 if item.definition.llm_name == "xingshi_query")
    args = {"dataset": "formal_memory_dialogue", "source_path": _RECALL_PATH, "cursor": "existing-snapshot"}
    Draft202012Validator(query.definition.input_schema).validate(args)
    result = query.handler.execute(args, SimpleNamespace(run_id=RUN_ID, source=origin, actor="unprivileged"))
    assert isinstance(result, dict)
    assert result["records"][0]["source_path"] == _RECALL_PATH
    assert len(bridge.calls) == 1
    run, operation, payload = bridge.calls[0]
    assert (run, operation) == (RUN_ID, XINGSHI_BUSINESS_QUERY_OPERATION)
    assert set(payload) == {"dataset", "query_text", "limit", "offset", "max_output_bytes", "source_path", "cursor"}
    assert payload["source_path"] == _RECALL_PATH
    assert payload["cursor"] == "existing-snapshot"
    assert query.definition.side_effect.value == "read"


@pytest.mark.parametrize("path", [None, {**_RECALL_PATH, "stable_endpoint": "qq:other"}])
def test_scoped_recall_refuses_a_host_result_without_matching_provenance(path) -> None:
    query = next(item for item in YichenGatewayCapabilityProvider(_RecallSourcePathBridge(path)).load()
                 if item.definition.llm_name == "xingshi_query")
    with pytest.raises(ValueError):
        query.handler.execute({"dataset": "formal_memory", "source_path": _RECALL_PATH}, SimpleNamespace(run_id=RUN_ID))


@pytest.mark.parametrize("args", [
    {"dataset": "event_records", "source_path": _RECALL_PATH},
    {"dataset": "formal_memory", "source_path": None},
    {"dataset": "formal_memory", "source_path": {"ingress_domain": "external_channel", "activity_scope": "group:source"}},
    {"dataset": "formal_memory", "source_path": {**_RECALL_PATH, "workspace_id": "other-workspace"}},
    {"dataset": "formal_memory", "source_path": {**_RECALL_PATH, "stable_endpoint": " qq:ambiguous"}},
])
def test_invalid_formal_memory_path_never_reaches_host(args) -> None:
    bridge = _RecallSourcePathBridge(_RECALL_PATH)
    query = next(item for item in YichenGatewayCapabilityProvider(bridge).load()
                 if item.definition.llm_name == "xingshi_query")
    with pytest.raises(HubRuntimeError):
        query.handler.execute(args, SimpleNamespace(run_id=RUN_ID))
    assert bridge.calls == []


def test_formal_recall_cursor_cannot_silently_fall_back_to_live_offsets() -> None:
    query = next(item for item in YichenGatewayCapabilityProvider(XingshiContractBridge()).load()
                 if item.definition.llm_name == "xingshi_query")
    with pytest.raises((ValueError, HubRuntimeError)):
        query.handler.execute({"dataset": "formal_memory", "cursor": "old-snapshot"}, SimpleNamespace(run_id=RUN_ID))


def test_formal_recall_complete_response_budget_includes_cursor_and_guidance() -> None:
    class BudgetBridge(XingshiContractBridge):
        def request(self, run_id, operation, payload):
            response = self._page(str(payload["dataset"]), [{"record_id": "memory-1", "content_preview": "x" * 380}], payload)
            response.update(next_cursor="opaque-cursor", next_offset=None, truncated=True,
                            snapshot_high_watermark=42, restore_error_count=1)
            return response

    query = next(item for item in YichenGatewayCapabilityProvider(BudgetBridge()).load()
                 if item.definition.llm_name == "xingshi_query")
    result = query.handler.execute({"dataset": "formal_memory", "max_output_bytes": 1024}, SimpleNamespace(run_id=RUN_ID))
    assert result["next_offset"] is None
    assert result["next_cursor"] == "opaque-cursor"
    assert result["truncated"] is True
    assert len(json.dumps(result, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode("utf-8")) <= 1024
    assert "结果不完整" in result["search_guidance"]


def test_cognition_audit_query_does_not_advertise_business_search_guidance() -> None:
    registrations = YichenGatewayCapabilityProvider(XingshiContractBridge()).load()
    definitions = {item.definition.llm_name: item.definition for item in registrations}

    query_schema = definitions["xingshi_query"].output_schema
    audit_schema = definitions["xingshi_audit_cognition"].output_schema
    assert query_schema is not None
    assert audit_schema is not None
    assert "search_guidance" in query_schema["properties"]
    assert "search_guidance" in query_schema["required"]
    assert "search_guidance" not in audit_schema["properties"]
    assert all("search_guidance" not in required for required in audit_schema["anyOf"])

    audit_result = next(
        item
        for item in registrations
        if item.definition.llm_name == "xingshi_audit_cognition"
    ).handler.execute(
        {
            "action": "query",
            "audit_reason": "验证审计查询契约",
            "revision_id": "revision-1",
        },
        SimpleNamespace(run_id=RUN_ID),
    )
    assert "search_guidance" not in audit_result
    assert not list(Draft202012Validator(audit_schema).iter_errors(audit_result))


def test_query_rejects_stalled_pagination_receipt() -> None:
    stalled = next(
        item
        for item in YichenGatewayCapabilityProvider(StalledQueryBridge()).load()
        if item.definition.llm_name == "xingshi_query"
    )
    with pytest.raises(ValueError, match="next offset"):
        stalled.handler.execute(
            {"dataset": "event_records"},
            SimpleNamespace(run_id=RUN_ID),
        )


def test_cognition_audit_requires_reason_and_concrete_filter() -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_audit_cognition"
    )

    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(
            {"action": "query", "audit_reason": "核对冲突"},
            SimpleNamespace(run_id=RUN_ID),
        )
    assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID

    result = registration.handler.execute(
        {
            "action": "query",
            "audit_reason": "核对认知修订来源",
            "commit_id": "commit-1",
        },
        SimpleNamespace(run_id=RUN_ID),
    )
    assert result["dataset"] == "cognition_revision_ledger"
    assert bridge.calls[-1] == (
        RUN_ID,
        XINGSHI_COGNITION_AUDIT_OPERATION,
        {
            "action": "query",
            "cognition_id": None,
            "revision_id": None,
            "origin_run_id": None,
            "commit_id": "commit-1",
            "audit_reason": "核对认知修订来源",
            "limit": 20,
            "offset": 0,
            "max_output_bytes": 24576,
        },
    )


def test_cognition_audit_schema_and_runtime_share_action_specific_budgets() -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_audit_cognition"
    )
    schema = registration.definition.input_schema
    read_rule = schema["allOf"][0]["then"]
    assert read_rule["properties"]["max_output_bytes"]["maximum"] == 32768
    assert read_rule["required"] == ["revision_id"]
    assert schema["properties"]["max_output_bytes"]["maximum"] == 40960

    registration.handler.execute(
        {
            "action": "query",
            "audit_reason": "验证查询输出预算",
            "revision_id": "revision-1",
            "max_output_bytes": 40000,
        },
        SimpleNamespace(run_id=RUN_ID),
    )
    assert bridge.calls[-1][2]["max_output_bytes"] == 40000

    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(
            {
                "action": "read",
                "audit_reason": "验证精确读取输出预算",
                "revision_id": "revision-1",
                "max_output_bytes": 40000,
            },
            SimpleNamespace(run_id=RUN_ID),
        )
    assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID


def test_cognition_audit_exact_read_reassembles_large_ledger_row() -> None:
    bridge = LargeAuditBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_audit_cognition"
    )
    offset = 0
    chunks: list[bytes] = []
    seen_offsets: set[int] = set()

    while True:
        assert offset not in seen_offsets
        seen_offsets.add(offset)
        result = registration.handler.execute(
            {
                "action": "read",
                "audit_reason": "复核超大认知修订的完整证据",
                "revision_id": "revision-1",
                "byte_offset": offset,
                "max_output_bytes": 32768,
            },
            SimpleNamespace(run_id=RUN_ID),
        )
        assert result["dataset"] == "cognition_revision_ledger"
        chunk = str(result["chunk_text"]).encode("utf-8")
        assert result["chunk_bytes"] == len(chunk)
        assert "chunk_sha256" not in result
        assert "record_sha256" not in result
        chunks.append(chunk)
        next_offset = result["next_offset"]
        if next_offset is None:
            total_bytes = int(result["total_bytes"])
            break
        assert int(next_offset) > offset
        offset = int(next_offset)

    assembled = b"".join(chunks)
    assert len(assembled) == total_bytes
    assert len(assembled) > 262_144
    assert json.loads(assembled.decode("utf-8")) == bridge.audit_record
    assert bridge.calls[0] == (
        RUN_ID,
        XINGSHI_COGNITION_AUDIT_OPERATION,
        {
            "action": "read",
            "revision_id": "revision-1",
            "audit_reason": "复核超大认知修订的完整证据",
            "byte_offset": 0,
            "max_output_bytes": 32768,
        },
    )


def test_cognition_audit_query_rejects_full_ledger_payload() -> None:
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(RawAuditQueryBridge()).load()
        if item.definition.llm_name == "xingshi_audit_cognition"
    )
    with pytest.raises(ValueError, match="summary fields"):
        registration.handler.execute(
            {
                "action": "query",
                "audit_reason": "仅查看摘要",
                "revision_id": "revision-1",
            },
            SimpleNamespace(run_id=RUN_ID),
        )


@pytest.mark.parametrize(
    ("task_kind", "period_key"),
    [
        ("daily_event", "2026-08-29"),
        ("daily_cognition_and_temporary_knowledge", "2024-02-29"),
        ("daily_relationship_and_organization", "2026-01-01"),
        ("weekly_journal", "2026-W31"),
        ("weekly_journal", "2020-W53"),
        ("monthly_journal", "2026-07"),
        ("monthly_journal", "2026-01"),
        ("yearly_journal", "2026"),
        ("monthly_backup", "2026-07"),
        ("monthly_backup", "2026-12"),
    ],
)
def test_formal_run_tool_calls_only_the_trusted_host_operation(
    task_kind: str,
    period_key: str,
) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_run_formal"
    )

    result = registration.handler.execute(
        {"task_kind": task_kind, "period_key": period_key},
        SimpleNamespace(run_id=RUN_ID),
    )

    assert registration.definition.side_effect == "administrative"
    assert result == {
        "task_group_id": "xingshi_graph",
        "run_id": "formal-run-1",
        "job_id": "formal-job-1",
        "duplicate": False,
    }
    assert bridge.calls[-1] == (
        RUN_ID,
        XINGSHI_FORMAL_RUN_ONCE_OPERATION,
        {"task_kind": task_kind, "period_key": period_key},
    )


def test_formal_run_tool_preserves_manual_selection_and_discloses_guide() -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_run_formal"
    )
    selection = {
        "start_at": "2026-08-26T00:00:00+08:00",
        "end_before": "2026-08-29T12:00:00+08:00",
        "source_ids": ["memory-2", "memory-5"],
    }
    registration.handler.execute(
        {
            "action": "run",
            "task_kind": "weekly_journal",
            "period_key": "2026-W35",
            "source_selection": selection,
        },
        SimpleNamespace(run_id=RUN_ID),
    )
    assert bridge.calls[-1][2] == {
        "task_kind": "weekly_journal",
        "period_key": "2026-W35",
        "source_selection": selection,
    }
    description = registration.definition.description
    assert "source_selection" in description
    assert "status" in description
    assert "水位" in description


def test_formal_run_status_uses_same_host_without_starting_another_run() -> None:
    class StatusBridge:
        def __init__(self):
            self.calls = []

        def request(self, run_id, operation, payload):
            self.calls.append((run_id, operation, payload))
            return {
                "action": "status",
                "observed_at": "2026-09-01T08:00:00+08:00",
                "timezone_name": "Asia/Hong_Kong",
                "tasks": [],
                "rules": [],
                "run": {
                    "run_id": payload["run_id"],
                    "state": "blocked",
                },
            }

    bridge = StatusBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_run_formal"
    )
    payload = {"action": "status", "run_id": "formal-run-1"}
    result = registration.handler.execute(payload, SimpleNamespace(run_id=RUN_ID))
    assert result["run"]["run_id"] == "formal-run-1"
    assert "reviews" not in result
    assert bridge.calls == [(RUN_ID, XINGSHI_FORMAL_RUN_ONCE_OPERATION, payload)]


def test_formal_run_status_rejects_removed_review_projection() -> None:
    class StatusBridge:
        def request(self, run_id, operation, payload):
            return {
                "action": "status",
                "observed_at": "2026-09-01T08:00:00+08:00",
                "timezone_name": "Asia/Hong_Kong",
                "tasks": [],
                "rules": [],
                "reviews": [],
                "run": None,
            }

    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(StatusBridge()).load()
        if item.definition.llm_name == "xingshi_run_formal"
    )
    with pytest.raises(ValueError, match="organizer status response is invalid"):
        registration.handler.execute(
            {"action": "status"},
            SimpleNamespace(run_id=RUN_ID),
        )


@pytest.mark.parametrize(
    "payload",
    [
        {"action": "status", "task_kind": "weekly_journal"},
        {"action": "status", "source_selection": {}},
        {
            "action": "run",
            "task_kind": "weekly_journal",
            "period_key": "2026-W35",
            "run_id": "old",
        },
        {
            "task_kind": "weekly_journal",
            "period_key": "2026-W35",
            "source_selection": {"watermark": 99},
        },
        {
            "task_kind": "monthly_backup",
            "period_key": "2026-08",
            "source_selection": {"source_ids": ["id"]},
        },
    ],
)
def test_formal_run_rejects_mixed_status_or_untrusted_watermark(payload) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_run_formal"
    )
    with pytest.raises(HubRuntimeError):
        registration.handler.execute(payload, SimpleNamespace(run_id=RUN_ID))
    assert bridge.calls == []


@pytest.mark.parametrize(
    ("task_kind", "period_key"),
    [
        ("daily_event", "2026-02-29"),
        ("daily_event", "2026-08"),
        ("daily_cognition_and_temporary_knowledge", "2026-13-01"),
        ("daily_relationship_and_organization", "2026-04-31"),
        ("weekly_journal", "2026-07"),
        ("weekly_journal", "2021-W53"),
        ("weekly_journal", "2026-W00"),
        ("monthly_journal", "2026-W31"),
        ("monthly_journal", "2026-00"),
        ("monthly_backup", "2026-13"),
        ("yearly_journal", "2026-01"),
        ("yearly_journal", "02026"),
        ("yearly_journal", "０００１"),
        ("yearly_journal", "0000"),
    ],
)
def test_formal_run_tool_rejects_invalid_task_period_pairs_before_host(
    task_kind: str,
    period_key: str,
) -> None:
    bridge = XingshiContractBridge()
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "xingshi_run_formal"
    )

    with pytest.raises(
        HubRuntimeError,
        match="task_kind and period_key",
    ):
        registration.handler.execute(
            {"task_kind": task_kind, "period_key": period_key},
            SimpleNamespace(run_id=RUN_ID),
        )

    assert bridge.calls == []


@pytest.mark.parametrize(
    ("disposition", "table_name"),
    [
        ("restored", "formal_memory_records"),
        ("existing", "formal_memory_records"),
        ("row_error", "formal_memory_records"),
        ("rebuild_required", "cognition_fast_map"),
    ],
)
def test_historical_xingshi_row_restore_receipt_accepts_each_typed_disposition(
    disposition: str,
    table_name: str,
) -> None:
    request_payload = xingshi_row_restore_request()
    if disposition == "rebuild_required":
        request_payload["table_name"] = table_name
    receipt = xingshi_row_restore_receipt(
        request_payload,
        disposition,
        table_name=table_name,
    )
    result = _validate_xingshi_row_restore_response(receipt, request_payload)

    assert result == {
        "disposition": disposition,
        "backup_id": request_payload["backup_id"],
        "table_name": table_name,
        "target_key": request_payload["target_key"],
        "source_row_key": (
            None if disposition == "rebuild_required" else "row:memory-1"
        ),
        "error_code": (
            "xingshi.restore.row_invalid" if disposition == "row_error" else None
        ),
    }
    assert "sha" not in json.dumps(result).lower()


@pytest.mark.parametrize(
    "mutation",
    [
        lambda receipt: receipt.update({"backup_id": "other-backup"}),
        lambda receipt: receipt.update({"error_code": "unexpected"}),
        lambda receipt: receipt.update({"source_row_key": None}),
        lambda receipt: receipt.update(
            {
                "disposition": "rebuild_required",
                "source_row_key": "row:memory-1",
            }
        ),
    ],
)
def test_historical_xingshi_row_restore_receipt_rejects_anchor_drift_and_invalid_dispositions(
    mutation,
) -> None:
    request_payload = xingshi_row_restore_request()
    receipt = xingshi_row_restore_receipt(request_payload, "restored")
    mutation(receipt)
    with pytest.raises(ValueError, match="Xingshi row restore"):
        _validate_xingshi_row_restore_response(receipt, request_payload)


@pytest.mark.parametrize(
    ("bridge_code", "dependency_code", "retryable"),
    [
        (
            "xingshi.formal.row_restore_unavailable",
            "xingshi.formal.row_restore_unavailable",
            True,
        ),
        (
            "xingshi.formal.row_restore_busy",
            "xingshi.formal.row_restore_busy",
            True,
        ),
        (
            "xingshi.formal.row_restore_offline_recovery_active",
            "xingshi.formal.row_restore_offline_recovery_active",
            True,
        ),
        (
            "sidecar.host_gateway_busy",
            "sidecar.host_gateway_busy",
            True,
        ),
        (
            "sidecar.host_gateway_context_unavailable",
            "sidecar.host_gateway_context_unavailable",
            True,
        ),
        (
            "xingshi.formal.row_restore_conflict",
            "xingshi.formal.row_restore_conflict",
            False,
        ),
        (
            "xingshi.formal.row_restore_permission_denied",
            "xingshi.formal.row_restore_permission_denied",
            False,
        ),
        (
            "xingshi.formal.row_restore_integrity_failed",
            "xingshi.formal.row_restore_integrity_failed",
            False,
        ),
        (
            "xingshi.formal.row_restore_invalid_request",
            "xingshi.formal.row_restore_invalid_request",
            False,
        ),
        (
            "https://private.invalid/?api_key=secret",
            "yichen.tool_gateway_failed",
            False,
        ),
    ],
)
def test_historical_row_restore_gateway_preserves_safe_errors_and_retry_classification(
    bridge_code: str,
    dependency_code: str,
    retryable: bool,
) -> None:
    handler = _GatewayHandler(FailingBridge(bridge_code), XINGSHI_FORMAL_RESTORE_ROW_OPERATION,
                              _validate_xingshi_row_restore_response)
    with pytest.raises(HubRuntimeError) as captured:
        handler.execute(
            xingshi_row_restore_request(),
            SimpleNamespace(run_id=RUN_ID),
        )
    assert captured.value.code == HUB_CAPABILITY_HANDLER_FAILED
    assert captured.value.retryable is retryable
    assert captured.value.details == {"dependency_code": dependency_code}
    assert "secret" not in captured.value.message


@pytest.mark.parametrize(
    ("bridge_code", "dependency_code", "retryable"),
    [
        (
            "sidecar.host_request_timed_out",
            "sidecar.host_request_timed_out",
            True,
        ),
        (
            "yichen.tool_gateway_registry_rejected",
            "yichen.tool_gateway_registry_rejected",
            False,
        ),
        (
            "yichen.tool_gateway_schema_rejected",
            "yichen.tool_gateway_schema_rejected",
            False,
        ),
        (
            "llm.workbench.task_request_invalid",
            "llm.workbench.task_request_invalid",
            False,
        ),
        (
            "xingshi.cognition.unavailable",
            "xingshi.cognition.unavailable",
            True,
        ),
        (
            "xingshi.cognition.invalid_request",
            "xingshi.cognition.invalid_request",
            False,
        ),
        (
            "https://private.invalid/?api_key=secret",
            "yichen.tool_gateway_failed",
            False,
        ),
    ],
)
def test_search_gateway_preserves_only_safe_dependency_codes(
    bridge_code: str,
    dependency_code: str,
    retryable: bool,
) -> None:
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(FailingBridge(bridge_code)).load()
        if item.definition.llm_name == "yichen_search_tools"
    )

    with pytest.raises(HubRuntimeError) as captured:
        registration.handler.execute(
            {"query": "llm"},
            SimpleNamespace(run_id=RUN_ID),
        )

    assert captured.value.code == HUB_CAPABILITY_HANDLER_FAILED
    assert captured.value.retryable is retryable
    assert captured.value.details == {"dependency_code": dependency_code}
    assert "secret" not in captured.value.message


@pytest.mark.parametrize("automatic", [False, True])
def test_routine_tool_is_prepared_then_invoked_without_model_confirmation_fields(automatic) -> (
    None
):
    bridge = FakeBridge("ready")
    registration = invoke_registration(bridge)
    arguments = invoke_arguments()
    context = invoke_context()
    context.automatic_confirmation_approved = automatic
    decision = registration.guard.evaluate(  # type: ignore[union-attr]
        request(arguments), registration.definition, context
    )
    assert decision.outcome == CapabilityPolicyOutcome.ALLOW
    result = registration.handler.execute(arguments, context)
    assert result["status"] == "succeeded"
    assert bridge.calls[-1][2] == {
        "preparation_id": "preparation-01",
        "user_confirmed": False,
    }


@pytest.mark.parametrize(
    ("tool_id", "failed_operation", "outcome_uncertain"),
    [
        ("browser.service.browser_navigate", INVOKE_OPERATION, True),
        ("browser.service.browser_navigate", PREPARE_OPERATION, False),
        ("yichen.computer_use.pointer_click", INVOKE_OPERATION, True),
        ("yichen.computer_use.pointer_move", INVOKE_OPERATION, True),
        ("yichen.computer_use.scroll", INVOKE_OPERATION, True),
        ("yichen.computer_use.text_input", INVOKE_OPERATION, True),
        ("yichen.computer_use.hotkey", INVOKE_OPERATION, True),
        ("yichen.computer_use.pointer_click", PREPARE_OPERATION, False),
        ("yichen.computer_use.request_access", INVOKE_OPERATION, True),
        ("yichen.computer_use.enter", INVOKE_OPERATION, True),
        ("yichen.computer_use.stop", INVOKE_OPERATION, True),
        ("yichen.computer_use.status", INVOKE_OPERATION, False),
        ("yichen.computer_use.capture", INVOKE_OPERATION, False),
        ("yichen.vision_control.pointer_click", INVOKE_OPERATION, False),
        ("yichen.resource.read", INVOKE_OPERATION, False),
    ],
)
def test_dispatched_browser_or_computer_use_mutation_timeout_requires_reconciliation(
    tool_id, failed_operation, outcome_uncertain,
) -> None:
    class TimedOutBridge(FakeBridge):
        def request(self, run_id, operation, payload):
            result = super().request(run_id, operation, payload)
            if operation == failed_operation:
                raise SidecarHostGatewayError("sidecar.host_request_timed_out")
            return result

    bridge = TimedOutBridge("ready")
    registration = next(
        item for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "yichen_invoke_tool"
    )
    arguments = {"call": {"tool_id": tool_id, "arguments": {}}}
    context = invoke_context(tool_id=tool_id)
    with pytest.raises(HubRuntimeError) as captured:
        assert registration.guard.evaluate(  # type: ignore[union-attr]
            request(arguments), registration.definition, context,
        ).outcome == CapabilityPolicyOutcome.ALLOW
        registration.handler.execute(arguments, context)
    error = captured.value
    expected = {"dependency_code": "sidecar.host_request_timed_out"}
    if outcome_uncertain:
        expected["operation_ref"] = hashlib.sha256(TOOL_CALL_ID.encode()).hexdigest()[:32]
        if tool_id.startswith("yichen.computer_use."):
            expected["call_id"] = TOOL_CALL_ID
        assert error.code == HUB_CAPABILITY_EXECUTION_UNCERTAIN
        with pytest.raises(HubRuntimeError) as replay:
            registration.handler.execute(arguments, context)
        assert replay.value.details == {"dependency_code": "yichen.tool_gateway_preparation_unavailable"}
    else:
        assert error.code == HUB_CAPABILITY_HANDLER_FAILED
    assert error.retryable is not outcome_uncertain
    assert error.details == expected
    assert sum(operation == INVOKE_OPERATION for _, operation, _ in bridge.calls) == int(
        failed_operation == INVOKE_OPERATION
    )


@pytest.mark.parametrize("defect", ["uncertain", "timed_out", "wrong_tool", "wrong_call", "empty_success"])
def test_computer_use_unconfirmed_result_is_not_replayed_or_reported_as_success(defect):
    tool = "yichen.computer_use.pointer_click"

    class Unconfirmed(FakeBridge):
        def request(self, run_id, operation, payload):
            result = super().request(run_id, operation, payload)
            if operation == INVOKE_OPERATION:
                result.update(tool_id=tool, call_id=TOOL_CALL_ID)
                if defect in ("uncertain", "timed_out"):
                    result.update(status=defect, error={"safe_params": {"call_id": "untrusted"}})
                elif defect == "wrong_call":
                    result["call_id"] = "call_" + "f" * 32
                elif defect == "empty_success":
                    result["output"] = None
                else:
                    result["tool_id"] = "yichen.computer_use.stop"
            return result

    bridge = Unconfirmed("ready")
    registration = next(item for item in YichenGatewayCapabilityProvider(bridge).load()
                        if item.definition.llm_name == "yichen_invoke_tool")
    args = {"call": {"tool_id": tool, "arguments": {}}}
    context = invoke_context(tool_id=tool)
    assert registration.guard.evaluate(request(args), registration.definition, context).outcome == CapabilityPolicyOutcome.ALLOW
    with pytest.raises(HubRuntimeError) as error:
        registration.handler.execute(args, context)
    assert error.value.code == HUB_CAPABILITY_EXECUTION_UNCERTAIN and not error.value.retryable
    assert error.value.details["call_id"] == TOOL_CALL_ID
    assert error.value.details["dependency_code"] == "computer_use.outcome_unconfirmed"
    with pytest.raises(HubRuntimeError):
        registration.handler.execute(args, context)
    assert sum(operation == INVOKE_OPERATION for _, operation, _ in bridge.calls) == 1


class NestedArgumentSchemaBridge(FakeBridge):
    def request(self, run_id, operation, payload):
        response = super().request(run_id, operation, payload)
        if operation == DESCRIBE_OPERATION:
            response["definition"]["input_schema"] = {
                "type": "object",
                "required": ["lease"],
                "properties": {"lease": {"$ref": "#/$defs/lease"}},
                "$defs": {
                    "lease": {
                        "type": "object",
                        "required": ["generation"],
                        "properties": {"generation": {"type": "integer", "minimum": 1}},
                    },
                },
            }
        return response


@pytest.mark.parametrize("generation", ["private-value-not-to-echo", True, None])
def test_disclosed_nested_argument_type_failure_is_actionable_before_prepare(
    generation,
) -> None:
    bridge = NestedArgumentSchemaBridge("ready")
    registration = invoke_registration(bridge)
    schema = NestedArgumentSchemaBridge("ready").request(
        RUN_ID,
        DESCRIBE_OPERATION,
        {
            "tool_id": "yichen.resource.read",
            "catalog": {"generation": 1, "catalog_hash": "a" * 64},
        },
    )["definition"]["input_schema"]
    arguments = {
        "call": {
            "tool_id": "yichen.resource.read",
            "arguments": {"lease": {"generation": generation}},
        }
    }
    original = deepcopy(arguments)
    with pytest.raises(HubRuntimeError) as captured:
        registration.guard.evaluate(
            request(arguments),
            registration.definition,
            invoke_context(schema=schema),
        )
    assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
    assert "/lease/generation" in captured.value.message
    assert "Expected JSON type: integer" in captured.value.message
    assert "private-value-not-to-echo" not in captured.value.message
    assert captured.value.details["disclosed_schema_hint"]["schema"] == {
        "type": "integer",
        "minimum": 1,
    }
    assert "private-value-not-to-echo" not in str(captured.value.details)
    assert all(operation != PREPARE_OPERATION for _, operation, _ in bridge.calls)
    assert arguments == original


def test_disclosed_numeric_argument_still_reaches_host_confirmation() -> None:
    bridge = NestedArgumentSchemaBridge("confirmation_required")
    registration = invoke_registration(bridge)
    schema = NestedArgumentSchemaBridge("ready").request(
        RUN_ID,
        DESCRIBE_OPERATION,
        {
            "tool_id": "yichen.resource.read",
            "catalog": {"generation": 1, "catalog_hash": "a" * 64},
        },
    )["definition"]["input_schema"]
    arguments = {
        "call": {
            "tool_id": "yichen.resource.read",
            "arguments": {"lease": {"generation": 2}},
        }
    }
    decision = registration.guard.evaluate(
        request(arguments),
        registration.definition,
        invoke_context(schema=schema),
    )
    assert decision.outcome == CapabilityPolicyOutcome.REQUIRE_CONFIRMATION
    assert bridge.calls[-1][1] == PREPARE_OPERATION
    assert bridge.calls[-1][2]["arguments"] == arguments["call"]["arguments"]


def browser_release_argument_schema() -> dict[str, Any]:
    manifest_path = (
        Path(__file__).resolve().parents[2]
        / "tool_packages"
        / "browser.service"
        / "manifest.json"
    )
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    releases = [
        tool
        for tool in manifest["tools"]
        if isinstance(tool, dict) and tool.get("name") == "browser_release"
    ]
    assert len(releases) == 1
    schema = releases[0].get("argument_schema")
    assert isinstance(schema, dict)
    Draft202012Validator.check_schema(schema)
    return schema


class BrowserReleaseBridge(FakeBridge):
    def __init__(self, schema: dict[str, Any]) -> None:
        super().__init__("confirmation_required")
        self.schema = schema

    def request(self, run_id, operation, payload):
        response = super().request(run_id, operation, payload)
        if operation == DESCRIBE_OPERATION:
            response["definition"]["input_schema"] = deepcopy(self.schema)
        return response


@pytest.mark.parametrize("generation", [1, 9_007_199_254_740_991])
def test_browser_release_preserves_manifest_integer_from_tool_result_to_confirmed_invoke(
    generation: int,
) -> None:
    lease_ref = "browser-lease-type-fidelity"
    acquire_call = ToolCallItem(
        tool_name="browser_acquire",
        provider_call_id="provider-browser-acquire",
        arguments={"intent": "structured_reading"},
    )
    timestamp = datetime.now(timezone.utc)
    acquire_result = ToolExecutionResult(
        execution_id=EXECUTION_ID,
        run_id=RUN_ID,
        invocation_id=INVOCATION_ID,
        tool_call_id=acquire_call.tool_call_id,
        provider_call_id=acquire_call.provider_call_id,
        item_index=0,
        capability_id="beichen.yichen.invoke_tool",
        llm_name="yichen_invoke_tool",
        status=ToolExecutionStatus.SUCCEEDED,
        output={"lease": {"lease_ref": lease_ref, "generation": generation}},
        result_bytes=None,
        catalog_generation=1,
        catalog_hash="c" * 64,
        started_at=timestamp,
        finished_at=timestamp,
    )
    message = tool_results_to_messages([acquire_call], [acquire_result])[0]
    assert len(message.content) == 1
    assert message.content[0].text is not None
    assert len(message.content[0].text.encode("utf-8")) < 24 * 1024
    model_visible_result = json.loads(message.content[0].text)
    lease = model_visible_result["output"]["lease"]
    assert lease == {"lease_ref": lease_ref, "generation": generation}
    assert type(lease["generation"]) is int

    schema = browser_release_argument_schema()
    arguments = {
        "call": {
            "tool_id": "browser_release",
            "arguments": {"lease": lease, "reason": "caller_finished"},
        }
    }
    original = deepcopy(arguments)
    bridge = BrowserReleaseBridge(schema)
    registration = invoke_registration(bridge)
    guard_context = invoke_context(schema=schema, tool_id="browser_release")
    decision = registration.guard.evaluate(
        request(arguments), registration.definition, guard_context
    )
    assert decision.outcome == CapabilityPolicyOutcome.REQUIRE_CONFIRMATION

    prepare_calls = [call for call in bridge.calls if call[1] == PREPARE_OPERATION]
    assert len(prepare_calls) == 1
    assert prepare_calls[0][2]["tool_id"] == "browser_release"
    assert prepare_calls[0][2]["arguments"] == arguments["call"]["arguments"]
    prepared_generation = prepare_calls[0][2]["arguments"]["lease"]["generation"]
    assert type(prepared_generation) is int
    assert prepared_generation == generation
    assert prepare_calls[0][2]["arguments"]["lease"]["lease_ref"] == lease_ref

    confirmed_context = invoke_context(
        schema=schema,
        confirmation_grant=object(),
        tool_id="browser_release",
    )
    result = registration.handler.execute(arguments, confirmed_context)
    assert result == {"status": "succeeded", "output": {"ok": True}}
    assert arguments == original
    assert [call[1] for call in bridge.calls].count(PREPARE_OPERATION) == 1
    invoke_calls = [call for call in bridge.calls if call[1] == INVOKE_OPERATION]
    assert len(invoke_calls) == 1
    assert invoke_calls[0][2] == {
        "preparation_id": "preparation-01",
        "user_confirmed": True,
    }


@pytest.mark.parametrize("generation", ["1", True])
def test_browser_release_manifest_rejects_non_integer_generation_before_prepare(
    generation: object,
) -> None:
    schema = browser_release_argument_schema()
    arguments = {
        "call": {
            "tool_id": "browser_release",
            "arguments": {
                "lease": {
                    "lease_ref": "browser-lease-invalid-generation",
                    "generation": generation,
                },
                "reason": "caller_finished",
            },
        }
    }
    bridge = BrowserReleaseBridge(schema)
    registration = invoke_registration(bridge)

    with pytest.raises(HubRuntimeError) as captured:
        registration.guard.evaluate(
            request(arguments),
            registration.definition,
            invoke_context(schema=schema, tool_id="browser_release"),
        )

    assert captured.value.code == HUB_CAPABILITY_ARGUMENTS_INVALID
    assert "/lease/generation" in captured.value.message
    assert all(operation != PREPARE_OPERATION for _, operation, _ in bridge.calls)


def test_frozen_target_change_is_stale_before_prepare() -> None:
    bridge = FakeBridge("ready")
    registration = invoke_registration(bridge)
    arguments = invoke_arguments()

    with pytest.raises(HubRuntimeError) as captured:
        registration.guard.evaluate(
            request(arguments),
            registration.definition,
            invoke_context(definition_hash="c" * 64),
        )

    assert captured.value.code == "beichen.capability_disclosure_stale"
    assert [operation for _, operation, _ in bridge.calls] == [
        SEARCH_OPERATION,
        DESCRIBE_OPERATION,
    ]
    assert all(operation != PREPARE_OPERATION for _, operation, _ in bridge.calls)


@pytest.mark.parametrize(
    "dynamic_schema",
    [
        {"additionalProperties": {"type": "integer"}},
        {"patternProperties": {"^private": {"type": "integer"}}},
    ],
)
def test_disclosed_argument_error_redacts_dynamic_property_names(
    dynamic_schema,
) -> None:
    class DynamicArgumentSchemaBridge(FakeBridge):
        def request(self, run_id, operation, payload):
            response = super().request(run_id, operation, payload)
            if operation == DESCRIBE_OPERATION:
                response["definition"]["input_schema"] = {
                    "type": "object",
                    "properties": {
                        "parameters": {"type": "object", **dynamic_schema},
                    },
                }
            return response

    bridge = DynamicArgumentSchemaBridge("ready")
    registration = invoke_registration(bridge)
    input_schema = {
        "type": "object",
        "properties": {"parameters": {"type": "object", **dynamic_schema}},
    }
    arguments = {
        "call": {
            "tool_id": "yichen.resource.read",
            "arguments": {"parameters": {"private-key-not-to-echo": "private-value"}},
        }
    }
    with pytest.raises(HubRuntimeError) as captured:
        registration.guard.evaluate(
            request(arguments),
            registration.definition,
            invoke_context(schema=input_schema),
        )
    assert "/parameters/*" in captured.value.message
    assert "Expected JSON type: integer" in captured.value.message
    assert "private" not in captured.value.message
    assert "private" not in str(captured.value.details)
    assert all(operation != PREPARE_OPERATION for _, operation, _ in bridge.calls)


def test_disclosed_array_hint_preserves_element_types_without_argument_values() -> None:
    from core.beichen_hub.capabilities.yichen_gateway import (
        _validate_disclosed_tool_arguments,
    )

    schema = {
        "type": "object",
        "properties": {
            "criteria": {
                "type": "array",
                "items": {"type": "string"},
                "minItems": 1,
                "maxItems": 256,
            }
        },
    }
    with pytest.raises(HubRuntimeError) as captured:
        _validate_disclosed_tool_arguments(
            {"input_schema": schema},
            {"criteria": {"item": ["private-value"]}},
        )
    hint = captured.value.details["disclosed_schema_hint"]
    assert hint["path"] == "/criteria"
    assert hint["schema"] == schema["properties"]["criteria"]
    assert "private-value" not in str(captured.value.details)


def test_description_does_not_require_arguments_for_the_disclosed_schema() -> None:
    bridge = NestedArgumentSchemaBridge("ready")
    registration = next(
        item
        for item in YichenGatewayCapabilityProvider(bridge).load()
        if item.definition.llm_name == "yichen_describe_tool"
    )
    response = registration.handler.execute(
        {"tool_id": "yichen.resource.read"}, SimpleNamespace(run_id=RUN_ID)
    )
    assert response["definition"]["input_schema"]["required"] == ["lease"]
    assert all(operation != PREPARE_OPERATION for _, operation, _ in bridge.calls)


@pytest.mark.parametrize("automatic", [False, True])
def test_consequential_tool_requires_beichen_confirmation_grant_to_invoke(automatic) -> None:
    bridge = FakeBridge("confirmation_required")
    registration = invoke_registration(bridge)
    arguments = invoke_arguments()
    guard_context = invoke_context()
    decision = registration.guard.evaluate(  # type: ignore[union-attr]
        request(arguments), registration.definition, guard_context
    )
    assert decision.outcome == CapabilityPolicyOutcome.REQUIRE_CONFIRMATION
    confirmed_context = invoke_context(confirmation_grant=None if automatic else object())
    confirmed_context.automatic_confirmation_approved = automatic
    result = registration.handler.execute(arguments, confirmed_context)
    assert result["status"] == "succeeded"
    assert bridge.calls[-1][2] == {
        "preparation_id": "preparation-01",
        "user_confirmed": True,
    }


@pytest.mark.parametrize("original", ["available", "expired", "missing", "replaced"])
def test_annotated_gateway_confirmation_cannot_inherit_a_different_preparation(monkeypatch, original) -> None:
    from core.beichen_hub.capabilities import yichen_gateway
    from core.beichen_hub.contracts import new_tool_call_id

    bridge = FakeBridge("confirmation_required")
    registration = invoke_registration(bridge)
    arguments = invoke_arguments()
    initial = request(arguments)
    followup = initial.model_copy(update={"tool_call_id": new_tool_call_id()})
    guard = registration.guard
    assert guard.evaluate(initial, registration.definition, invoke_context()).outcome == CapabilityPolicyOutcome.REQUIRE_CONFIRMATION

    if original == "expired":
        after_expiry = time.time() + 120
        monkeypatch.setattr(yichen_gateway, "time", SimpleNamespace(time=lambda: after_expiry))
    elif original in {"missing", "replaced"}:
        guard._prepared.clear()
        if original == "replaced":
            assert guard.evaluate(followup, registration.definition, invoke_context()).outcome == CapabilityPolicyOutcome.REQUIRE_CONFIRMATION

    observed = list(bridge.calls)
    consumed = []
    context = invoke_context(confirmation_grant=object())
    context.confirmation_followup_call_id = initial.tool_call_id
    context.authorize_confirmation = lambda proposal: consumed.append(proposal) or True
    if original == "available":
        assert guard.evaluate(followup, registration.definition, context).outcome == CapabilityPolicyOutcome.REQUIRE_CONFIRMATION
        assert bridge.calls == observed
        assert registration.handler.execute(arguments, context)["status"] == "succeeded"
        assert bridge.calls[-1][1:] == (INVOKE_OPERATION, {"preparation_id": "preparation-01", "user_confirmed": True})
        assert not consumed
    else:
        with pytest.raises(HubRuntimeError, match="original YiChen preparation is no longer available"):
            guard.evaluate(followup, registration.definition, context)
        assert consumed == [followup]
        assert bridge.calls == observed
