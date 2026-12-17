from __future__ import annotations

import hashlib
import json
import re
import sqlite3
from datetime import datetime

from pydantic import TypeAdapter

from ..contracts import (
    CapabilityGrantProjection,
    CapabilityInvocationGrant,
    CapabilityProtocolInvocationProjection,
    RunId,
    ToolCallId,
    ToolExecutionRequest,
    ToolExecutionResult,
    ToolExecutionStatus,
    canonical_json_hash,
    utc_now,
)
from ..errors import (
    HUB_CAPABILITY_EXECUTION_IN_PROGRESS,
    HUB_CAPABILITY_EXECUTION_UNCERTAIN,
    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
    HubRuntimeError,
)
from ..public_web import PUBLIC_WEB_CAPABILITY, PUBLIC_WEB_TOOL
from ..tool_failure_diagnostics import failure_output
from ..xingshi_graph.codec import PayloadCodec
from ..xingshi_graph.sqlite_database import SQLiteDatabase
from ..capabilities.execution_evidence import (
    ToolEffectReceipt,
    ToolEffectStage,
    ToolEvidenceProjection,
    ToolEvidenceTier,
    ToolExecutionCallerBinding,
    ToolExecutionOriginKind,
    ToolResultDeliveryReceipt,
    build_safe_t0,
    render_projection,
)
from ..capabilities.execution_repository import (
    _completed_effect_stage,
    _validate_delivery_receipt,
    _validate_effect_transition,
)

_INVOCATION_PROJECTION_ADAPTER = TypeAdapter(CapabilityGrantProjection)


class SQLiteToolExecutionRepository:
    def __init__(
        self,
        database: SQLiteDatabase,
        codec: PayloadCodec,
    ) -> None:
        self._database = database
        self._codec = codec

    def recover_incomplete(self) -> int:
        with self._database.transaction() as connection:
            rows = connection.execute(
                "SELECT * FROM tool_executions WHERE status = 'reserved'"
            ).fetchall()
            for row in rows:
                request = self._decode_request(row)
                result = ToolExecutionResult(
                    execution_id=request.execution_id,
                    run_id=request.run_id,
                    invocation_id=request.invocation_id,
                    tool_call_id=request.tool_call_id,
                    provider_call_id=request.provider_call_id,
                    item_index=request.item_index,
                    capability_id=request.capability_id,
                    llm_name=request.llm_name,
                    status=ToolExecutionStatus.UNCERTAIN,
                    error_code=HUB_CAPABILITY_EXECUTION_UNCERTAIN,
                    error_message=(
                        "The process stopped while this capability execution "
                        "was reserved; it will not be replayed."
                    ),
                    catalog_generation=request.catalog_generation,
                    catalog_hash=request.catalog_hash,
                    started_at=utc_now(),
                    finished_at=utc_now(),
                )
                self._store_result(connection, request, result)
            return len(rows)

    def release_blockers_for_runs(self, run_ids: tuple[str, ...]) -> tuple[str, ...]:
        """Return conservative blockers before a logical work thread is released."""

        if not run_ids:
            return ()
        placeholders = ", ".join("?" for _ in run_ids)
        rows = self._database.read_all(
            self._release_blocker_query(placeholders),
            run_ids,
        )
        return self._decode_release_blockers(rows)

    def release_blockers_for_runs_in_transaction(
        self,
        connection: sqlite3.Connection,
        run_ids: tuple[str, ...],
    ) -> tuple[str, ...]:
        """Return blockers using the caller's M01 transaction."""

        if not run_ids:
            return ()
        placeholders = ", ".join("?" for _ in run_ids)
        rows = connection.execute(
            self._release_blocker_query(placeholders),
            run_ids,
        ).fetchall()
        return self._decode_release_blockers(rows)

    @staticmethod
    def _release_blocker_query(placeholders: str) -> str:
        return f"""
            SELECT * FROM tool_executions
            WHERE run_id IN ({placeholders})
              AND (thread_bound = 1 OR thread_bound IS NULL)
            ORDER BY run_id, tool_call_id
            """

    def _decode_release_blockers(
        self,
        rows: list[sqlite3.Row],
    ) -> tuple[str, ...]:
        blockers: list[str] = []
        unsafe_results = {
            ToolExecutionStatus.UNCERTAIN,
            ToolExecutionStatus.TIMED_OUT,
            ToolExecutionStatus.CONFIRMATION_REQUIRED,
        }
        for row in rows:
            identifier = f"{row['run_id']}:{row['tool_call_id']}"
            if str(row["status"]) == "reserved":
                blockers.append(f"reserved_tool_execution:{identifier}")
                continue
            try:
                result = self._decode_result(row)
            except Exception:
                blockers.append(f"unreadable_tool_execution:{identifier}")
                continue
            if result.status in unsafe_results:
                blockers.append(f"{result.status.value}_tool_execution:{identifier}")
            elif row["effect_stage"] == ToolEffectStage.UNCERTAIN.value:
                blockers.append(f"uncertain_tool_effect:{identifier}")
        return tuple(blockers)

    def lookup(
        self,
        request: ToolExecutionRequest,
    ) -> ToolExecutionResult | None:
        row = self._database.read_one(
            """
            SELECT * FROM tool_executions
            WHERE run_id = ? AND tool_call_id = ?
            """,
            (request.run_id, request.tool_call_id),
        )
        if row is None:
            return None
        self._validate_fingerprint(row, request)
        if row["result_payload"] is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_EXECUTION_IN_PROGRESS,
                "The idempotent tool execution is still in progress.",
                retryable=True,
            )
        return self._decode_result(row)

    def lookup_by_identity(
        self,
        run_id: RunId,
        tool_call_id: ToolCallId,
    ) -> ToolExecutionResult | None:
        """Read durable historical fact without applying a current catalog hash."""

        row = self._database.read_one(
            """
            SELECT * FROM tool_executions
            WHERE run_id = ? AND tool_call_id = ?
            """,
            (run_id, tool_call_id),
        )
        if row is None:
            return None
        if row["result_payload"] is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_EXECUTION_IN_PROGRESS,
                "The idempotent tool execution is still in progress.",
                retryable=True,
            )
        return self._decode_result(row)

    def owns_active_granted_execution(
        self, request: ToolExecutionRequest, grant: CapabilityInvocationGrant,
        binding: ToolExecutionCallerBinding,
    ) -> bool:
        """Prove the original provider admission still owns this in-flight handler."""
        row = self._database.read_one(
            """SELECT * FROM tool_executions WHERE execution_id = ? AND run_id = ?
               AND tool_call_id = ? AND status = 'reserved' AND result_payload IS NULL""",
            (request.execution_id, request.run_id, request.tool_call_id),
        )
        if row is None or self._decode_request(row) != request or self._decode_binding(row) != binding:
            return False
        consumed = self._decode_invocation_grant(row)
        return (consumed is not None and consumed.used_count > grant.used_count
                and self._same_invocation_grant_scope(consumed, grant))

    def reserve(
        self,
        request: ToolExecutionRequest,
        *,
        binding: ToolExecutionCallerBinding | None = None,
    ) -> None:
        encoded = self._codec.encode(request.model_dump(mode="json"))
        encoded_binding = (
            self._codec.encode(binding.model_dump(mode="json"))
            if binding is not None
            else None
        )
        try:
            with self._database.transaction() as connection:
                connection.execute(
                    """
                    INSERT INTO tool_executions(
                        run_id, tool_call_id, fingerprint, execution_id,
                        reservation_generation, status, request_codec,
                        request_payload, request_sha256, request_bytes,
                        origin_kind, caller_binding_codec,
                        caller_binding_payload, caller_binding_sha256,
                        caller_binding_bytes, thread_bound,
                        logical_thread_id, logical_thread_generation,
                        effect_stage,
                        updated_at
                    ) VALUES(
                        ?, ?, ?, ?, ?, 'reserved', ?, ?, ?, ?,
                        ?, ?, ?, ?, ?, ?, ?, ?, 'reserved', ?
                    )
                    """,
                    (
                        request.run_id,
                        request.tool_call_id,
                        request.idempotency_fingerprint(),
                        request.execution_id,
                        request.runtime_generation,
                        encoded.codec,
                        encoded.payload,
                        encoded.sha256,
                        encoded.uncompressed_bytes,
                        binding.origin_kind.value if binding is not None else None,
                        encoded_binding.codec if encoded_binding is not None else None,
                        encoded_binding.payload
                        if encoded_binding is not None
                        else None,
                        encoded_binding.sha256 if encoded_binding is not None else None,
                        (
                            encoded_binding.uncompressed_bytes
                            if encoded_binding is not None
                            else None
                        ),
                        int(binding.thread_bound) if binding is not None else None,
                        binding.logical_thread_id if binding is not None else None,
                        (
                            binding.logical_thread_generation
                            if binding is not None
                            else None
                        ),
                        utc_now().isoformat(),
                    ),
                )
        except Exception as exc:
            existing = self._database.read_one(
                """
                SELECT * FROM tool_executions
                WHERE run_id = ? AND tool_call_id = ?
                """,
                (request.run_id, request.tool_call_id),
            )
            if existing is not None:
                self._validate_fingerprint(existing, request)
                raise HubRuntimeError(
                    HUB_CAPABILITY_EXECUTION_IN_PROGRESS,
                    "The idempotent tool execution is already reserved.",
                    retryable=True,
                ) from exc
            raise

    def reserve_granted(
        self,
        request: ToolExecutionRequest,
        *,
        binding: ToolExecutionCallerBinding,
        grant: CapabilityInvocationGrant,
        admitted_at: datetime,
    ) -> CapabilityInvocationGrant:
        if request.provider_call_id is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                "A granted execution requires a provider call ID.",
            )
        encoded_request = self._codec.encode(request.model_dump(mode="json"))
        encoded_binding = self._codec.encode(binding.model_dump(mode="json"))
        consumed_at = utc_now()
        with self._database.transaction() as connection:
            grant_row = connection.execute(
                "SELECT * FROM capability_invocation_grants WHERE grant_id = ?",
                (grant.grant_id,),
            ).fetchone()
            if grant_row is None:
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The invocation grant has no durable record.",
                )
            durable_grant = self._grant_from_row(grant_row)
            if (
                not self._same_invocation_grant_scope(durable_grant, grant)
                or grant.used_count > durable_grant.used_count
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The invocation grant no longer matches its durable scope.",
                )
            self._validate_grant_definition_receipt(
                connection, request, grant, admitted_at=admitted_at
            )
            if (
                str(grant_row["status"]) != "issued"
                or durable_grant.used_count >= durable_grant.max_uses
                or not (
                    durable_grant.issued_at <= admitted_at < durable_grant.expires_at
                )
            ):
                reason = "unknown"
                if durable_grant.expires_at <= admitted_at:
                    reason = "grant_expired"
                elif durable_grant.used_count >= durable_grant.max_uses:
                    reason = "grant_use_limit"
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The invocation grant is not eligible for another bounded use.",
                    details=failure_output("invocation_grant", reason),
                )
            consumed = durable_grant.model_copy(
                update={"used_count": durable_grant.used_count + 1}
            )
            encoded_grant = self._codec.encode(consumed.model_dump(mode="json"))
            connection.execute(
                """
                INSERT INTO tool_executions(
                    run_id, tool_call_id, fingerprint, execution_id,
                    reservation_generation, status, request_codec,
                    request_payload, request_sha256, request_bytes,
                    origin_kind, caller_binding_codec,
                    caller_binding_payload, caller_binding_sha256,
                    caller_binding_bytes, thread_bound,
                    logical_thread_id, logical_thread_generation,
                    invocation_grant_codec, invocation_grant_payload,
                    invocation_grant_sha256, invocation_grant_bytes,
                    effect_stage, updated_at
                ) VALUES(
                    ?, ?, ?, ?, ?, 'reserved', ?, ?, ?, ?,
                    ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'reserved', ?
                )
                """,
                (
                    request.run_id,
                    request.tool_call_id,
                    request.idempotency_fingerprint(),
                    request.execution_id,
                    request.runtime_generation,
                    encoded_request.codec,
                    encoded_request.payload,
                    encoded_request.sha256,
                    encoded_request.uncompressed_bytes,
                    binding.origin_kind.value,
                    encoded_binding.codec,
                    encoded_binding.payload,
                    encoded_binding.sha256,
                    encoded_binding.uncompressed_bytes,
                    int(binding.thread_bound),
                    binding.logical_thread_id,
                    binding.logical_thread_generation,
                    encoded_grant.codec,
                    encoded_grant.payload,
                    encoded_grant.sha256,
                    encoded_grant.uncompressed_bytes,
                    consumed_at.isoformat(),
                ),
            )
            cursor = connection.execute(
                """
                UPDATE capability_invocation_grants SET
                    used_count = used_count + 1,
                    status = CASE WHEN used_count + 1 >= max_uses
                                  THEN 'consumed' ELSE 'issued' END,
                    revision = revision + 1,
                    consume_execution_id = CASE
                        WHEN used_count + 1 >= max_uses THEN ? ELSE NULL END,
                    consume_provider_call_id = CASE
                        WHEN used_count + 1 >= max_uses THEN ? ELSE NULL END,
                    consumed_at = CASE
                        WHEN used_count + 1 >= max_uses THEN ? ELSE NULL END
                WHERE grant_id = ? AND status = 'issued' AND used_count = ?
                  AND used_count < max_uses
                """,
                (
                    request.execution_id,
                    request.provider_call_id,
                    consumed_at.isoformat(),
                    grant.grant_id,
                    durable_grant.used_count,
                ),
            )
            if cursor.rowcount != 1:
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The invocation grant changed before atomic reservation.",
                )
        return consumed

    def validate_confirmation_disclosure(
        self,
        request: ToolExecutionRequest,
        *,
        grant: CapabilityInvocationGrant,
        admitted_at: datetime,
        require_consumed: bool = False,
    ) -> None:
        """One-shot consent does not restore revoked or altered D2 authority."""

        with self._database.transaction() as connection:
            if require_consumed:
                execution = connection.execute(
                    "SELECT * FROM tool_executions WHERE run_id = ? AND tool_call_id = ?",
                    (request.run_id, request.tool_call_id),
                ).fetchone()
                consumed = self._decode_invocation_grant(execution) if execution is not None else None
                if (execution is None or execution["execution_id"] != request.execution_id
                        or execution["fingerprint"] != request.idempotency_fingerprint()
                        or consumed is None or consumed.used_count < 1
                        or not self._same_invocation_grant_scope(consumed, grant)):
                    raise HubRuntimeError(HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                        "The confirmed command has no original provider admission.",
                        details=failure_output("invocation_grant", "grant_missing"))
            row = connection.execute(
                "SELECT * FROM capability_invocation_grants WHERE grant_id = ?",
                (grant.grant_id,),
            ).fetchone()
            if (
                row is None
                or not self._same_invocation_grant_scope(self._grant_from_row(row), grant)
                or not (grant.issued_at <= admitted_at < grant.expires_at)
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The confirmation lost its original disclosure authority. "
                    "Describe the protocol again and start a new tool call.",
                )
            # D3 is normally revoked when the original batch pauses. The
            # exact one-shot confirmation, not a revived D3, authorizes it.
            self._validate_grant_definition_receipt(
                connection, request, grant, admitted_at=admitted_at
            )

    @staticmethod
    def _validate_grant_definition_receipt(
        connection,
        request: ToolExecutionRequest,
        grant: CapabilityInvocationGrant,
        *,
        admitted_at: datetime,
    ) -> None:
        definition_receipt_id = grant.definition_receipt_id
        protocol_projection = isinstance(
            grant.invocation_projection, CapabilityProtocolInvocationProjection
        )
        if protocol_projection:
            targets = [
                target
                for target in grant.invocation_projection.protocol_targets
                if target.protocol_id == request.arguments.get("protocol_id")
            ]
            if len(targets) != 1:
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The provider call did not select one frozen protocol target.",
                )
            definition_receipt_id = targets[0].definition_receipt_id
        definition_row = connection.execute(
            "SELECT * FROM capability_definition_receipts WHERE receipt_id = ?",
            (definition_receipt_id,),
        ).fetchone()
        if definition_row is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                "The invocation grant definition receipt is missing. "
                "Describe the protocol again and start a new tool call."
                if protocol_projection else "The invocation grant definition receipt is missing.",
            )
        target_kind = str(definition_row["target_kind"])
        target_matches = (
            not protocol_projection
            and target_kind == "tool"
            and str(definition_row["target_id"]) == grant.capability_id
            and str(definition_row["definition_hash"]) == grant.definition_hash
        ) or (
            target_kind == "ability_protocol"
            and request.capability_id == "beichen.sequence.run_protocol"
            and request.arguments.get("protocol_id") == str(definition_row["target_id"])
        )
        definition_matches_scope = (
            str(definition_row["origin_run_id"]) == grant.run_id
            and str(definition_row["origin_invocation_id"]) != grant.invocation_id
            and definition_row["logical_work_thread_id"] == grant.logical_work_thread_id
            and definition_row["logical_work_thread_generation"]
            == grant.logical_work_thread_generation
            and int(definition_row["work_mode_id"]) == grant.work_mode_id
            and int(definition_row["catalog_generation"]) == grant.catalog_generation
            and str(definition_row["catalog_hash"]) == grant.catalog_hash
            and str(definition_row["control_mode"]) == grant.control_mode.value
        )
        admitted_iso = admitted_at.isoformat()
        if (
            not target_matches or not definition_matches_scope
            or str(definition_row["status"]) != "promoted"
            or not str(definition_row["issued_at"]) <= admitted_iso < str(definition_row["expires_at"])
        ):
            reason = "unknown"
            if not definition_matches_scope:
                reason = "scope_mismatch"
            elif not target_matches:
                reason = "definition_invalid"
            elif str(definition_row["expires_at"]) <= admitted_iso:
                reason = "definition_expired"
            raise HubRuntimeError(
                HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                "The invocation grant definition receipt is not eligible. "
                "Describe the protocol again and start a new tool call."
                if protocol_projection else "The invocation grant definition receipt is not eligible.",
                details=failure_output("invocation_grant", reason),
            )

    @staticmethod
    def _same_invocation_grant_scope(
        left: CapabilityInvocationGrant,
        right: CapabilityInvocationGrant,
    ) -> bool:
        return left.model_copy(update={"used_count": 0}) == right.model_copy(
            update={"used_count": 0}
        )

    def record_effect_stage(
        self,
        request: ToolExecutionRequest,
        stage: ToolEffectStage,
        *,
        receipt: ToolEffectReceipt | None = None,
    ) -> None:
        encoded_receipt = (
            self._codec.encode(receipt.model_dump(mode="json"))
            if receipt is not None
            else None
        )
        with self._database.transaction() as connection:
            row = connection.execute(
                """
                SELECT * FROM tool_executions
                WHERE run_id = ? AND tool_call_id = ?
                """,
                (request.run_id, request.tool_call_id),
            ).fetchone()
            if row is None or row["execution_id"] != request.execution_id:
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The effect stage does not match its execution reservation.",
                )
            self._validate_fingerprint(row, request)
            current = ToolEffectStage(str(row["effect_stage"]))
            _validate_effect_transition(current, stage, receipt)
            cursor = connection.execute(
                """
                UPDATE tool_executions SET
                    effect_stage = ?, effect_receipt_codec = ?,
                    effect_receipt_payload = ?, effect_receipt_sha256 = ?,
                    effect_receipt_bytes = ?, updated_at = ?
                WHERE run_id = ? AND tool_call_id = ? AND execution_id = ?
                  AND effect_stage = ?
                """,
                (
                    stage.value,
                    encoded_receipt.codec if encoded_receipt is not None else None,
                    encoded_receipt.payload if encoded_receipt is not None else None,
                    encoded_receipt.sha256 if encoded_receipt is not None else None,
                    (
                        encoded_receipt.uncompressed_bytes
                        if encoded_receipt is not None
                        else None
                    ),
                    utc_now().isoformat(),
                    request.run_id,
                    request.tool_call_id,
                    request.execution_id,
                    current.value,
                ),
            )
            if cursor.rowcount != 1:
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The effect stage changed concurrently.",
                )

    def complete(
        self,
        request: ToolExecutionRequest,
        result: ToolExecutionResult,
    ) -> None:
        with self._database.transaction() as connection:
            row = connection.execute(
                """
                SELECT * FROM tool_executions
                WHERE run_id = ? AND tool_call_id = ?
                """,
                (request.run_id, request.tool_call_id),
            ).fetchone()
            if row is None:
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The tool execution reservation no longer exists.",
                )
            self._validate_fingerprint(row, request)
            if row["execution_id"] != request.execution_id:
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "Only the original execution may complete its reservation.",
                )
            self._store_result(connection, request, result)

    def resolve_confirmation(
        self,
        expected: ToolExecutionResult,
        resolved: ToolExecutionResult,
    ) -> tuple[ToolExecutionResult, bool]:
        if (
            expected.status != ToolExecutionStatus.CONFIRMATION_REQUIRED
            or resolved.status == ToolExecutionStatus.CONFIRMATION_REQUIRED
            or resolved.execution_id != expected.execution_id
            or resolved.run_id != expected.run_id
            or resolved.tool_call_id != expected.tool_call_id
        ):
            raise HubRuntimeError(
                HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                "The confirmation resolution does not match its pending result.",
            )
        expected_encoded = self._codec.encode(expected.model_dump(mode="json"))
        resolved_encoded = self._codec.encode(resolved.model_dump(mode="json"))
        with self._database.transaction() as connection:
            cursor = connection.execute(
                """
                UPDATE tool_executions SET
                    result_codec = ?, result_payload = ?, result_sha256 = ?,
                    result_bytes = ?, updated_at = ?
                WHERE run_id = ? AND tool_call_id = ? AND execution_id = ?
                  AND status = 'completed' AND result_sha256 = ?
                """,
                (
                    resolved_encoded.codec,
                    resolved_encoded.payload,
                    resolved_encoded.sha256,
                    resolved_encoded.uncompressed_bytes,
                    utc_now().isoformat(),
                    expected.run_id,
                    expected.tool_call_id,
                    expected.execution_id,
                    expected_encoded.sha256,
                ),
            )
            if cursor.rowcount != 1:
                row = connection.execute(
                    """
                    SELECT * FROM tool_executions
                    WHERE run_id = ? AND tool_call_id = ?
                    """,
                    (expected.run_id, expected.tool_call_id),
                ).fetchone()
                if row is not None:
                    existing = self._decode_result(row)
                    if _same_confirmation_resolution(existing, resolved):
                        return existing, False
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The durable confirmation result changed before resolution.",
                )
            request = self._decode_request(
                connection.execute(
                    """
                    SELECT * FROM tool_executions
                    WHERE run_id = ? AND tool_call_id = ?
                    """,
                    (expected.run_id, expected.tool_call_id),
                ).fetchone()
            )
            self._refresh_evidence(connection, request, resolved)
            return resolved, True

    def reopen_confirmation_batch(
        self,
        requests: list[ToolExecutionRequest],
        *,
        confirmation_index: int,
    ) -> None:
        if not requests or not 0 <= confirmation_index < len(requests):
            raise ValueError("invalid confirmation batch")
        with self._database.transaction() as connection:
            rows = []
            for request in requests[confirmation_index:]:
                row = connection.execute(
                    """
                    SELECT * FROM tool_executions
                    WHERE run_id = ? AND tool_call_id = ?
                    """,
                    (request.run_id, request.tool_call_id),
                ).fetchone()
                if row is None:
                    raise HubRuntimeError(
                        HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                        "The confirmation execution record is missing.",
                    )
                self._validate_fingerprint(row, request)
                rows.append((request, row, self._decode_result(row)))
            if rows[0][2].status != ToolExecutionStatus.CONFIRMATION_REQUIRED:
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The confirmation target is no longer pending.",
                )
            if any(
                result.status != ToolExecutionStatus.SKIPPED
                for _, _, result in rows[1:]
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The skipped confirmation tail no longer matches.",
                )
            for request, row, result in rows:
                encoded = self._codec.encode(request.model_dump(mode="json"))
                cursor = connection.execute(
                    """
                    UPDATE tool_executions SET
                        execution_id = ?, reservation_generation = ?,
                        status = 'reserved', request_codec = ?,
                        request_payload = ?, request_sha256 = ?,
                        request_bytes = ?, result_codec = NULL,
                        result_payload = NULL, result_sha256 = NULL,
                        result_bytes = NULL, effect_stage = 'reserved',
                        effect_receipt_codec = NULL,
                        effect_receipt_payload = NULL,
                        effect_receipt_sha256 = NULL,
                        effect_receipt_bytes = NULL,
                        late_result_codec = NULL, late_result_payload = NULL,
                        late_result_sha256 = NULL, late_result_bytes = NULL,
                        delivery_receipt_codec = NULL,
                        delivery_receipt_payload = NULL,
                        delivery_receipt_sha256 = NULL,
                        delivery_receipt_bytes = NULL,
                        evidence_codec = NULL, evidence_payload = NULL,
                        evidence_sha256 = NULL, evidence_bytes = NULL,
                        updated_at = ?
                    WHERE run_id = ? AND tool_call_id = ?
                      AND execution_id = ? AND status = 'completed'
                      AND result_sha256 = ?
                    """,
                    (
                        request.execution_id,
                        request.runtime_generation,
                        encoded.codec,
                        encoded.payload,
                        encoded.sha256,
                        encoded.uncompressed_bytes,
                        utc_now().isoformat(),
                        request.run_id,
                        request.tool_call_id,
                        row["execution_id"],
                        row["result_sha256"],
                    ),
                )
                if cursor.rowcount != 1 or result.execution_id != row["execution_id"]:
                    raise HubRuntimeError(
                        HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                        "The confirmation reservation changed before it was rearmed.",
                    )

    def _refresh_evidence(
        self,
        connection,
        request: ToolExecutionRequest,
        result: ToolExecutionResult,
    ) -> None:
        row = connection.execute(
            """
            SELECT * FROM tool_executions
            WHERE run_id = ? AND tool_call_id = ? AND execution_id = ?
            """,
            (request.run_id, request.tool_call_id, request.execution_id),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                "The execution disappeared while refreshing evidence.",
            )
        # T0 is a deterministic projection of the canonical request/result and
        # their receipts. Persisting it duplicated the largest tool payloads.
        connection.execute(
            """
            UPDATE tool_executions SET
                evidence_codec = NULL, evidence_payload = NULL,
                evidence_sha256 = NULL, evidence_bytes = NULL, updated_at = ?
            WHERE run_id = ? AND tool_call_id = ? AND execution_id = ?
            """,
            (
                utc_now().isoformat(),
                request.run_id,
                request.tool_call_id,
                request.execution_id,
            ),
        )

    def _store_result(
        self,
        connection,
        request: ToolExecutionRequest,
        result: ToolExecutionResult,
    ) -> None:
        encoded = self._codec.encode(result.model_dump(mode="json"))
        row = connection.execute(
            """
            SELECT * FROM tool_executions
            WHERE run_id = ? AND tool_call_id = ? AND execution_id = ?
            """,
            (request.run_id, request.tool_call_id, request.execution_id),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                "The original tool execution reservation was not found.",
            )
        current_stage = ToolEffectStage(str(row["effect_stage"]))
        final_stage = _completed_effect_stage(request, result, current_stage)
        cursor = connection.execute(
            """
            UPDATE tool_executions SET
                status = 'completed', result_codec = ?,
                result_payload = ?, result_sha256 = ?, result_bytes = ?,
                effect_stage = ?, evidence_codec = NULL, evidence_payload = NULL,
                evidence_sha256 = NULL, evidence_bytes = NULL,
                updated_at = ?
            WHERE run_id = ? AND tool_call_id = ? AND execution_id = ?
            """,
            (
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                final_stage.value,
                utc_now().isoformat(),
                request.run_id,
                request.tool_call_id,
                request.execution_id,
            ),
        )
        if cursor.rowcount != 1:
            raise HubRuntimeError(
                HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                "The original tool execution reservation was not updated.",
            )

    def record_late_result(
        self,
        request: ToolExecutionRequest,
        payload: dict[str, object],
    ) -> None:
        encoded_late = self._codec.encode(payload)
        request_hash = canonical_json_hash(request.model_dump(mode="json"))
        with self._database.transaction() as connection:
            row = connection.execute(
                """
                SELECT execution_id, request_sha256, late_result_sha256 FROM tool_executions
                WHERE run_id = ? AND tool_call_id = ?
                """,
                (request.run_id, request.tool_call_id),
            ).fetchone()
            if (
                row is None or row["execution_id"] != request.execution_id
                or row["request_sha256"] != request_hash
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The late result does not match its execution reservation.",
                )
            if row["late_result_sha256"] is not None:
                if row["late_result_sha256"] == encoded_late.sha256:
                    return
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The execution already has different late evidence.",
                )
            # A done callback can run before the waiter commits its result.
            # Terminalization updates this same row without replacing late evidence.
            connection.execute(
                """
                UPDATE tool_executions SET
                    late_result_codec = ?, late_result_payload = ?,
                    late_result_sha256 = ?, late_result_bytes = ?,
                    evidence_codec = NULL, evidence_payload = NULL,
                    evidence_sha256 = NULL, evidence_bytes = NULL, updated_at = ?
                WHERE run_id = ? AND tool_call_id = ? AND execution_id = ?
                """,
                (
                    encoded_late.codec,
                    encoded_late.payload,
                    encoded_late.sha256,
                    encoded_late.uncompressed_bytes,
                    utc_now().isoformat(),
                    request.run_id,
                    request.tool_call_id,
                    request.execution_id,
                ),
            )

    def mark_provider_delivery(
        self,
        receipt: ToolResultDeliveryReceipt,
    ) -> None:
        encoded_delivery = self._codec.encode(receipt.model_dump(mode="json"))
        with self._database.transaction() as connection:
            row = connection.execute(
                "SELECT * FROM tool_executions WHERE execution_id = ?",
                (receipt.execution_id,),
            ).fetchone()
            if row is None or row["result_payload"] is None:
                raise KeyError(receipt.execution_id)
            request = self._decode_request(row)
            _validate_delivery_receipt(request, receipt)
            existing = self._decode_delivery_receipt(row)
            if existing is not None:
                if existing != receipt:
                    raise HubRuntimeError(
                        HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                        "The execution already has a different delivery receipt.",
                    )
                return
            connection.execute(
                """
                UPDATE tool_executions SET
                    delivery_receipt_codec = ?, delivery_receipt_payload = ?,
                    delivery_receipt_sha256 = ?, delivery_receipt_bytes = ?,
                    evidence_codec = NULL, evidence_payload = NULL,
                    evidence_sha256 = NULL, evidence_bytes = NULL, updated_at = ?
                WHERE execution_id = ? AND delivery_receipt_payload IS NULL
                """,
                (
                    encoded_delivery.codec,
                    encoded_delivery.payload,
                    encoded_delivery.sha256,
                    encoded_delivery.uncompressed_bytes,
                    utc_now().isoformat(),
                    receipt.execution_id,
                ),
            )

    def project_evidence(
        self,
        execution_id: str,
        tier: ToolEvidenceTier,
        *,
        max_bytes: int = 8_192,
        offset: int = 0,
    ) -> ToolEvidenceProjection:
        row = self._database.read_one(
            "SELECT * FROM tool_executions WHERE execution_id = ?",
            (execution_id,),
        )
        if row is None:
            raise KeyError(execution_id)
        evidence = None
        if row["result_payload"] is not None:
            request = self._decode_request(row)
            result = self._decode_result(row)
            evidence = build_safe_t0(
                request,
                result,
                binding=self._decode_binding(row),
                effect_stage=ToolEffectStage(str(row["effect_stage"])),
                effect_receipt=self._decode_effect_receipt(row),
                invocation_grant=self._decode_invocation_grant(row),
                delivery_receipt=self._decode_delivery_receipt(row),
                late_result=self._decode_optional_payload(row, "late_result"),
            )
        if not isinstance(evidence, dict):
            raise KeyError(execution_id)
        return render_projection(
            evidence,
            tier,
            max_bytes=max_bytes,
            offset=offset,
        )

    def read_saved_execution_status(self, execution_id: str) -> ToolExecutionStatus | None:
        """Passive status for an already-admitted monitoring identity, not a tool lookup."""
        row = self._database.read_one(
            "SELECT * FROM tool_executions WHERE execution_id = ?", (execution_id,),
        )
        if row is None or row["result_payload"] is None:
            return None
        saved = self._decode_result(row)
        return saved.status if str(saved.execution_id) == execution_id else None

    def delivered_public_web_results(
        self, run_id: RunId,
    ) -> list[tuple[ToolExecutionRequest, ToolExecutionResult, ToolResultDeliveryReceipt]]:
        """Bounded, internal same-Run evidence; never a conversation projection."""
        rows = self._database.read_all(
            """SELECT request_codec, request_payload, request_sha256,
                      result_codec, result_payload, result_sha256,
                      caller_binding_codec, caller_binding_payload, caller_binding_sha256,
                      delivery_receipt_codec, delivery_receipt_payload, delivery_receipt_sha256
               FROM tool_executions
               WHERE run_id = ? AND status = 'completed' AND origin_kind = 'model'
                 AND request_bytes BETWEEN 1 AND 8192 AND length(request_payload) <= 8192
                 AND result_bytes BETWEEN 1 AND 32768 AND length(result_payload) <= 32768
                 AND caller_binding_bytes BETWEEN 1 AND 16384 AND length(caller_binding_payload) <= 16384
                 AND delivery_receipt_bytes BETWEEN 1 AND 4096 AND length(delivery_receipt_payload) <= 4096
               ORDER BY updated_at DESC, tool_call_id LIMIT 160""",
            (run_id,),
        )
        delivered = []
        for row in rows:
            request = self._decode_request(row)
            if (request.run_id != run_id or request.capability_id != PUBLIC_WEB_CAPABILITY
                    or request.llm_name != PUBLIC_WEB_TOOL or not request.provider_call_id):
                continue
            binding = self._decode_binding(row)
            if (binding is None or binding.origin_kind != ToolExecutionOriginKind.MODEL
                    or (binding.run_id, binding.invocation_id) != (run_id, request.invocation_id)
                    or (binding.source_adapter, binding.source_instance_id) != ("native_frontend", "native-default")
                    or binding.origin_operation_id is not None or binding.parent_operation_id is not None
                    or binding.protocol_invocation_id is not None):
                continue
            result, receipt = self._decode_result(row), self._decode_delivery_receipt(row)
            if (receipt is not None and receipt.delivered_run_id == run_id and result.status == ToolExecutionStatus.SUCCEEDED
                    and (result.execution_id, result.run_id, result.invocation_id, result.tool_call_id,
                         result.provider_call_id, result.capability_id, result.llm_name)
                    == (request.execution_id, run_id, request.invocation_id, request.tool_call_id,
                        request.provider_call_id, PUBLIC_WEB_CAPABILITY, PUBLIC_WEB_TOOL)):
                _validate_delivery_receipt(request, receipt)
                delivered.append((request, result, receipt))
        return delivered

    def read_tool_flow_request(
        self, *, run_id: RunId, tool_call_id: ToolCallId, execution_id: str,
    ) -> tuple[ToolExecutionRequest, str | None] | None:
        """Bounded diagnostic read of the original request and any verified parent."""
        request_limit, binding_limit = 2 * 1024 * 1024, 16 * 1024
        row = self._database.read_one(
            """SELECT request_codec, request_payload, request_sha256, request_bytes,
                      caller_binding_codec, caller_binding_payload, caller_binding_sha256, caller_binding_bytes
               FROM tool_executions WHERE run_id = ? AND tool_call_id = ? AND execution_id = ?
                 AND request_bytes BETWEEN 0 AND ? AND length(request_payload) <= ?
                 AND (caller_binding_payload IS NULL OR
                      (caller_binding_bytes BETWEEN 0 AND ? AND length(caller_binding_payload) <= ?))""",
            (run_id, tool_call_id, execution_id, request_limit, request_limit, binding_limit, binding_limit),
        )
        if row is None:
            return None

        def decode(prefix: str):
            return self._codec.decode(
                codec=row[f"{prefix}_codec"], payload=bytes(row[f"{prefix}_payload"]),
                sha256=row[f"{prefix}_sha256"], declared_bytes=row[f"{prefix}_bytes"],
            )

        request = ToolExecutionRequest.model_validate(decode("request"))
        if (request.run_id, request.tool_call_id, request.execution_id) != (run_id, tool_call_id, execution_id):
            return None
        parent = None
        if row["caller_binding_payload"] is not None:
            binding = ToolExecutionCallerBinding.model_validate(decode("caller_binding"))
            candidate = binding.parent_operation_id
            if (binding.origin_kind == ToolExecutionOriginKind.ABILITY_PROTOCOL
                    and (binding.run_id, binding.invocation_id) == (request.run_id, request.invocation_id)
                    and candidate is not None and candidate != execution_id
                    and re.fullmatch(r"exec_[0-9a-f]{32}", candidate)
                    and self._database.read_one("SELECT 1 FROM tool_executions WHERE run_id = ? AND execution_id = ?",
                                                (run_id, candidate)) is not None):
                parent = candidate
        return request, parent

    def _decode_request(self, row) -> ToolExecutionRequest:
        return ToolExecutionRequest.model_validate(
            self._codec.decode(
                codec=str(row["request_codec"]),
                payload=bytes(row["request_payload"]),
                sha256=str(row["request_sha256"]),
            )
        )

    def _decode_result(self, row) -> ToolExecutionResult:
        if row["result_payload"] is None:
            raise HubRuntimeError(
                HUB_CAPABILITY_EXECUTION_IN_PROGRESS,
                "The tool execution has no result.",
            )
        return ToolExecutionResult.model_validate(
            self._codec.decode(
                codec=str(row["result_codec"]),
                payload=bytes(row["result_payload"]),
                sha256=str(row["result_sha256"]),
            )
        )

    def _decode_binding(self, row) -> ToolExecutionCallerBinding | None:
        payload = self._decode_optional_payload(row, "caller_binding")
        return (
            ToolExecutionCallerBinding.model_validate(payload)
            if payload is not None
            else None
        )

    def _decode_effect_receipt(self, row) -> ToolEffectReceipt | None:
        payload = self._decode_optional_payload(row, "effect_receipt")
        return (
            ToolEffectReceipt.model_validate(payload) if payload is not None else None
        )

    def _decode_invocation_grant(self, row) -> CapabilityInvocationGrant | None:
        payload = self._decode_optional_payload(row, "invocation_grant")
        return (
            CapabilityInvocationGrant.model_validate(payload)
            if payload is not None
            else None
        )

    @staticmethod
    def _grant_from_row(row) -> CapabilityInvocationGrant:
        projection_payload = row["invocation_projection_json"]
        projection_sha256 = row["invocation_projection_sha256"]
        if (projection_payload is None) != (projection_sha256 is None):
            raise HubRuntimeError(
                HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                "The invocation grant projection is incomplete.",
            )
        projection = None
        if projection_payload is not None:
            if not isinstance(projection_payload, str) or not isinstance(
                projection_sha256, str
            ):
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The invocation grant projection is invalid.",
                )
            try:
                if hashlib.sha256(projection_payload.encode("utf-8")).hexdigest() != (
                    projection_sha256
                ):
                    raise ValueError("invocation grant projection checksum mismatch")
                projection = _INVOCATION_PROJECTION_ADAPTER.validate_python(
                    json.loads(projection_payload)
                )
            except Exception as exc:
                raise HubRuntimeError(
                    HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                    "The invocation grant projection is invalid.",
                ) from exc
        return CapabilityInvocationGrant(
            grant_id=str(row["grant_id"]),
            definition_receipt_id=str(row["definition_receipt_id"]),
            capability_id=str(row["capability_id"]),
            llm_name=str(row["llm_name"]),
            definition_hash=str(row["definition_hash"]),
            invocation_projection=projection,
            catalog_generation=int(row["catalog_generation"]),
            catalog_hash=str(row["catalog_hash"]),
            work_mode_id=int(row["work_mode_id"]),
            control_mode=str(row["control_mode"]),
            run_id=str(row["run_id"]),
            invocation_id=str(row["invocation_id"]),
            logical_work_thread_id=row["logical_work_thread_id"],
            logical_work_thread_generation=row["logical_work_thread_generation"],
            provider_id=str(row["provider_id"]),
            model_id=str(row["model_id"]),
            model_generation=int(row["model_generation"]),
            configuration_revision=int(row["configuration_revision"]),
            issued_at=str(row["issued_at"]),
            expires_at=str(row["expires_at"]),
            max_uses=int(row["max_uses"]),
            used_count=int(row["used_count"]),
        )

    def _decode_delivery_receipt(self, row) -> ToolResultDeliveryReceipt | None:
        payload = self._decode_optional_payload(row, "delivery_receipt")
        return (
            ToolResultDeliveryReceipt.model_validate(payload)
            if payload is not None
            else None
        )

    def _decode_optional_payload(self, row, prefix: str):
        payload = row[f"{prefix}_payload"]
        if payload is None:
            return None
        return self._codec.decode(
            codec=str(row[f"{prefix}_codec"]),
            payload=bytes(payload),
            sha256=str(row[f"{prefix}_sha256"]),
        )

    @staticmethod
    def _validate_fingerprint(row, request: ToolExecutionRequest) -> None:
        if row["fingerprint"] != request.idempotency_fingerprint():
            raise HubRuntimeError(
                HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
                "The tool call ID was reused with different arguments.",
            )


def _same_confirmation_resolution(
    left: ToolExecutionResult,
    right: ToolExecutionResult,
) -> bool:
    left_payload = left.model_dump(mode="json")
    right_payload = right.model_dump(mode="json")
    left_payload.pop("finished_at", None)
    right_payload.pop("finished_at", None)
    return left_payload == right_payload
