from __future__ import annotations

import hashlib
import json
from datetime import datetime, timedelta
from typing import TYPE_CHECKING
from uuid import uuid4

from pydantic import TypeAdapter

from ..contracts import (
    CapabilityDefinition,
    CapabilityCatalogSnapshot,
    CapabilityDefinitionReceipt,
    CapabilityInvocationGrant,
    CapabilityGrantProjection,
    CapabilityInvocationProjection,
    CapabilityInvocationTarget,
    CapabilityProtocolInvocationProjection,
    CapabilityTargetKind,
    ControlMode,
    LogicalWorkThreadRef,
    ResolvedWorkMode,
    utc_now,
)
from ..contracts.capability import ProtocolVersionPin, build_protocol_invocation_projection
from ..errors import HubRuntimeError
if TYPE_CHECKING:
    from ..xingshi_graph.sqlite_database import SQLiteDatabase


_DISCLOSURE_INVALID = "beichen.capability_disclosure_invalid"
_DISCLOSURE_STALE = "beichen.capability_disclosure_stale"
_DISCLOSURE_CONSUMED = "beichen.capability_disclosure_consumed"
_INVOCATION_TARGET_ADAPTER = TypeAdapter(CapabilityInvocationTarget)
_PROTOCOL_PIN_ADAPTER = TypeAdapter(ProtocolVersionPin)
_INVOCATION_PROJECTION_ADAPTER = TypeAdapter(CapabilityGrantProjection)


class CapabilityDisclosureRepository:
    """Durable D2/D3 lifecycle owned by the local capability registry."""

    def __init__(self, database: SQLiteDatabase) -> None:
        self._database = database

    def issue_definition_receipt(
        self,
        *,
        definition: CapabilityDefinition,
        catalog_generation: int,
        catalog_hash: str,
        work_mode: ResolvedWorkMode,
        control_mode: ControlMode,
        run_id: str,
        invocation_id: str,
        logical_work_thread: LogicalWorkThreadRef | None,
        invocation_target: CapabilityInvocationTarget | None = None,
        ttl: timedelta = timedelta(minutes=5),
        expires_at: datetime | None = None,
    ) -> CapabilityDefinitionReceipt:
        now = utc_now()
        deadline = min(now + ttl, expires_at) if expires_at is not None else now + ttl
        if deadline <= now:
            raise HubRuntimeError(_DISCLOSURE_STALE, "The D2 receipt has expired.")
        receipt = CapabilityDefinitionReceipt(
            receipt_id=f"capd2_{uuid4().hex}",
            target_kind=CapabilityTargetKind.TOOL,
            target_id=definition.capability_id,
            llm_name=definition.llm_name,
            definition_hash=definition.definition_hash,
            invocation_target=invocation_target,
            catalog_generation=catalog_generation,
            catalog_hash=catalog_hash,
            work_mode_id=work_mode.definition.mode_id,
            control_mode=control_mode,
            origin_run_id=run_id,
            origin_invocation_id=invocation_id,
            logical_work_thread_id=(
                logical_work_thread.thread_id
                if logical_work_thread is not None
                else None
            ),
            logical_work_thread_generation=(
                logical_work_thread.generation
                if logical_work_thread is not None
                else None
            ),
            issued_at=now,
            expires_at=deadline,
        )
        with self._database.transaction() as connection:
            connection.execute(
                """
                INSERT INTO capability_definition_receipts(
                    receipt_id, target_kind, target_id, llm_name,
                    definition_hash, invocation_target_json,
                    invocation_target_sha256, catalog_generation, catalog_hash,
                    work_mode_id, control_mode, origin_run_id,
                    origin_invocation_id, logical_work_thread_id,
                    logical_work_thread_generation, issued_at, expires_at,
                    status, revision, pinned_refs
                ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                         'issued', 1, 0)
                """,
                self._d2_values(receipt),
            )
        return receipt

    def issue_protocol_receipt(
        self,
        *,
        protocol_id: str,
        protocol_pin: ProtocolVersionPin | None = None,
        catalog_generation: int,
        catalog_hash: str,
        work_mode: ResolvedWorkMode,
        control_mode: ControlMode,
        run_id: str,
        invocation_id: str,
        logical_work_thread: LogicalWorkThreadRef | None,
        ttl: timedelta = timedelta(minutes=5),
    ) -> CapabilityDefinitionReceipt:
        now = utc_now()
        receipt = CapabilityDefinitionReceipt(
            receipt_id=f"capd2_{uuid4().hex}",
            target_kind=CapabilityTargetKind.ABILITY_PROTOCOL,
            target_id=protocol_id,
            llm_name=None,
            protocol_pin=protocol_pin,
            catalog_generation=catalog_generation,
            catalog_hash=catalog_hash,
            work_mode_id=work_mode.definition.mode_id,
            control_mode=control_mode,
            origin_run_id=run_id,
            origin_invocation_id=invocation_id,
            logical_work_thread_id=(
                logical_work_thread.thread_id
                if logical_work_thread is not None
                else None
            ),
            logical_work_thread_generation=(
                logical_work_thread.generation
                if logical_work_thread is not None
                else None
            ),
            issued_at=now,
            expires_at=now + ttl,
        )
        with self._database.transaction() as connection:
            connection.execute(
                """
                INSERT INTO capability_definition_receipts(
                    receipt_id, target_kind, target_id, llm_name,
                    definition_hash, invocation_target_json,
                    invocation_target_sha256, catalog_generation, catalog_hash,
                    work_mode_id, control_mode, origin_run_id,
                    origin_invocation_id, logical_work_thread_id,
                    logical_work_thread_generation, issued_at, expires_at,
                    status, revision, pinned_refs
                ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                         'issued', 1, 0)
                """,
                self._d2_values(receipt),
            )
        return receipt

    def list_eligible_definition_receipts(
        self,
        *,
        run_id: str,
        logical_work_thread: LogicalWorkThreadRef | None,
        work_mode_id: int,
        control_mode: ControlMode,
        catalog_generation: int,
        catalog_hash: str,
        now: datetime | None = None,
    ) -> tuple[CapabilityDefinitionReceipt, ...]:
        instant = now or utc_now()
        thread_id = (
            logical_work_thread.thread_id if logical_work_thread is not None else None
        )
        thread_generation = (
            logical_work_thread.generation if logical_work_thread is not None else None
        )
        rows = self._database.read_all(
            """
            SELECT * FROM capability_definition_receipts
            WHERE origin_run_id = ?
              AND logical_work_thread_id IS ?
              AND logical_work_thread_generation IS ?
              AND work_mode_id = ? AND control_mode = ?
              AND catalog_generation = ? AND catalog_hash = ?
              AND status IN ('issued', 'promoted') AND expires_at > ?
            ORDER BY CASE status WHEN 'issued' THEN 0 ELSE 1 END,
                     issued_at, receipt_id
            """,
            (
                run_id,
                thread_id,
                thread_generation,
                work_mode_id,
                control_mode.value,
                catalog_generation,
                catalog_hash,
                instant.isoformat(),
            ),
        )
        return tuple(self._decode_d2(row) for row in rows)

    def list_handoff_definition_receipt_ids(
        self,
        *,
        run_id: str,
        logical_work_thread: LogicalWorkThreadRef,
        catalog: CapabilityCatalogSnapshot,
        now: datetime | None = None,
    ) -> tuple[str, ...]:
        """Capture D2 authority before normal handoff revokes the source D3."""

        instant = now or utc_now()
        receipts = self.list_eligible_definition_receipts(
            run_id=run_id,
            logical_work_thread=logical_work_thread,
            work_mode_id=catalog.work_mode_id,
            control_mode=catalog.control_mode,
            catalog_generation=catalog.generation,
            catalog_hash=catalog.catalog_hash,
            now=instant,
        )
        grants = tuple(
            (row, self._decode_d3(row))
            for row in self._database.read_all(
                """
                SELECT * FROM capability_invocation_grants
                WHERE run_id = ? ORDER BY issued_at DESC, grant_id DESC
                """,
                (run_id,),
            )
        )
        selected: list[str] = []
        for receipt in receipts:
            if not self._handoff_definition_matches(receipt, catalog):
                continue
            latest = next(
                (
                    (row, grant)
                    for row, grant in grants
                    if grant.definition_receipt_id == receipt.receipt_id
                    or (
                        receipt.invocation_target is not None
                        and grant.capability_id == receipt.target_id
                        and grant.issued_at >= receipt.issued_at
                        and isinstance(grant.invocation_projection, CapabilityInvocationProjection)
                        and receipt.invocation_target in grant.invocation_projection.targets
                    )
                ),
                None,
            )
            if latest is not None:
                row, grant = latest
                if (
                    str(row["status"]) != "issued"
                    or grant.expires_at <= instant
                    or grant.used_count >= grant.max_uses
                ):
                    continue
            selected.append(receipt.receipt_id)
        return tuple(selected)

    def reissue_handoff_definition_receipts(
        self,
        *,
        source_run_id: str,
        run_id: str,
        receipt_ids: tuple[str, ...],
        logical_work_thread: LogicalWorkThreadRef,
        catalog: CapabilityCatalogSnapshot,
        now: datetime | None = None,
    ) -> tuple[CapabilityDefinitionReceipt, ...]:
        """Revalidate a trusted host handoff, without copying any invocation grant.

        The runner proves caller/path/workspace identity using its durable seed.
        This transaction retains the original D2 deadline and exact typed target;
        YiChen obtains and validates a new native disclosure during evaluation.
        """

        if source_run_id == run_id:
            raise HubRuntimeError(_DISCLOSURE_INVALID, "Handoff requires a new Run.")
        instant = now or utc_now()
        restored: list[CapabilityDefinitionReceipt] = []
        with self._database.transaction() as connection:
            for receipt_id in dict.fromkeys(receipt_ids):
                row = connection.execute(
                    """
                    SELECT * FROM capability_definition_receipts
                    WHERE receipt_id = ? AND origin_run_id = ?
                      AND logical_work_thread_id = ?
                      AND logical_work_thread_generation = ?
                      AND work_mode_id = ? AND control_mode = ?
                      AND catalog_generation = ? AND catalog_hash = ?
                      AND status IN ('issued', 'promoted') AND expires_at > ?
                    """,
                    (
                        receipt_id, source_run_id,
                        logical_work_thread.thread_id, logical_work_thread.generation,
                        catalog.work_mode_id, catalog.control_mode.value,
                        catalog.generation, catalog.catalog_hash, instant.isoformat(),
                    ),
                ).fetchone()
                if row is None:
                    continue
                source = self._decode_d2(row)
                if not self._handoff_definition_matches(source, catalog):
                    continue
                digest = hashlib.sha256(
                    f"d2-handoff:{source.receipt_id}:{run_id}".encode("utf-8")
                ).hexdigest()[:32]
                renewed = CapabilityDefinitionReceipt.model_validate(
                    source.model_copy(
                        update={
                            "receipt_id": f"capd2_{digest}",
                            "origin_run_id": run_id,
                            "origin_invocation_id": f"inv_{digest}",
                            "issued_at": instant,
                        }
                    )
                )
                existing = connection.execute(
                    "SELECT * FROM capability_definition_receipts WHERE receipt_id = ?",
                    (renewed.receipt_id,),
                ).fetchone()
                if existing is not None:
                    decoded = self._decode_d2(existing)
                    excluded = {"issued_at"}
                    if (
                        decoded.model_dump(mode="python", exclude=excluded)
                        != renewed.model_dump(mode="python", exclude=excluded)
                    ):
                        raise HubRuntimeError(
                            _DISCLOSURE_INVALID, "The handoff D2 authority changed."
                        )
                    if str(existing["status"]) in {"issued", "promoted"}:
                        restored.append(decoded)
                    continue
                connection.execute(
                    """
                    INSERT INTO capability_definition_receipts(
                        receipt_id, target_kind, target_id, llm_name,
                        definition_hash, invocation_target_json,
                        invocation_target_sha256, catalog_generation, catalog_hash,
                        work_mode_id, control_mode, origin_run_id,
                        origin_invocation_id, logical_work_thread_id,
                        logical_work_thread_generation, issued_at, expires_at,
                        status, revision, pinned_refs
                    ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                             'issued', 1, 0)
                    """,
                    self._d2_values(renewed),
                )
                restored.append(renewed)
        return tuple(restored)

    @staticmethod
    def _handoff_definition_matches(
        receipt: CapabilityDefinitionReceipt,
        catalog: CapabilityCatalogSnapshot,
    ) -> bool:
        # Protocol handoff still requires fresh disclosure; this tool-only
        # authority cannot validate the current protocol owner's content pin.
        if receipt.target_kind != CapabilityTargetKind.TOOL:
            return False
        definition = next(
            (item for item in catalog.capabilities if item.capability_id == receipt.target_id),
            None,
        )
        if (
            definition is None
            or definition.definition_hash != receipt.definition_hash
            or definition.llm_name != receipt.llm_name
        ):
            return False
        if receipt.target_id == "beichen.yichen.invoke_tool":
            return receipt.invocation_target is not None
        return receipt.invocation_target is None

    def issue_invocation_grant(
        self,
        *,
        receipt_id: str,
        invocation_id: str,
        provider_id: str,
        model_id: str,
        model_generation: int,
        configuration_revision: int,
        invocation_definition: CapabilityDefinition | None = None,
        invocation_projection: CapabilityGrantProjection | None = None,
        ttl: timedelta = timedelta(hours=2),
    ) -> CapabilityInvocationGrant:
        now = utc_now()
        with self._database.transaction() as connection:
            row = connection.execute(
                "SELECT * FROM capability_definition_receipts WHERE receipt_id = ?",
                (receipt_id,),
            ).fetchone()
            if row is None:
                raise HubRuntimeError(_DISCLOSURE_INVALID, "Unknown D2 receipt.")
            receipt = self._decode_d2(row)
            if (
                str(row["status"]) not in {"issued", "promoted"}
                or receipt.expires_at <= now
            ):
                raise HubRuntimeError(
                    _DISCLOSURE_STALE, "The D2 receipt is not active."
                )
            if receipt.target_kind == CapabilityTargetKind.TOOL:
                if receipt.llm_name is None:
                    raise HubRuntimeError(
                        _DISCLOSURE_INVALID, "Tool receipt is incomplete."
                    )
                capability_id = receipt.target_id
                llm_name = receipt.llm_name
                definition_hash = receipt.definition_hash
            elif invocation_definition is not None:
                capability_id = invocation_definition.capability_id
                llm_name = invocation_definition.llm_name
                definition_hash = invocation_definition.definition_hash
            else:
                raise HubRuntimeError(
                    _DISCLOSURE_INVALID,
                    "Protocol D3 requires its canonical invocation adapter.",
                )
            promoted_receipt_ids = (receipt.receipt_id,)
            if isinstance(invocation_projection, CapabilityProtocolInvocationProjection):
                if (
                    receipt.target_kind != CapabilityTargetKind.ABILITY_PROTOCOL
                    or invocation_definition is None
                    or invocation_definition.capability_id
                    != "beichen.sequence.run_protocol"
                    or build_protocol_invocation_projection(
                        definition=invocation_definition,
                        targets=invocation_projection.protocol_targets,
                    )
                    != invocation_projection
                    or receipt.receipt_id not in {
                        target.definition_receipt_id
                        for target in invocation_projection.protocol_targets
                    }
                ):
                    raise HubRuntimeError(
                        _DISCLOSURE_INVALID,
                        "Protocol D3 projection does not match its canonical adapter.",
                    )
                promoted_receipt_ids = self._validate_protocol_projection_receipts(
                    connection,
                    invocation_projection,
                    receipt=receipt,
                    invocation_id=invocation_id,
                    instant=now,
                    allowed_statuses={"issued", "promoted"},
                )
            elif receipt.target_kind == CapabilityTargetKind.ABILITY_PROTOCOL:
                raise HubRuntimeError(
                    _DISCLOSURE_INVALID,
                    "Protocol D3 requires an exact content-pinned D2 projection; disclose the protocol again.",
                )
            elif receipt.invocation_target is not None:
                if (
                    not isinstance(invocation_projection, CapabilityInvocationProjection)
                    or receipt.invocation_target not in invocation_projection.targets
                ):
                    raise HubRuntimeError(
                        _DISCLOSURE_INVALID,
                        "Typed D2 target is not included in its D3 projection.",
                    )
            elif invocation_projection is not None:
                raise HubRuntimeError(
                    _DISCLOSURE_INVALID,
                    "Typed D3 projection requires a typed D2 receipt.",
                )
            expires_at = now + ttl
            grant = CapabilityInvocationGrant(
                grant_id=f"capd3_{uuid4().hex}",
                definition_receipt_id=receipt.receipt_id,
                capability_id=capability_id,
                llm_name=llm_name,
                definition_hash=definition_hash,
                invocation_projection=invocation_projection,
                catalog_generation=receipt.catalog_generation,
                catalog_hash=receipt.catalog_hash,
                work_mode_id=receipt.work_mode_id,
                control_mode=receipt.control_mode,
                run_id=receipt.origin_run_id,
                invocation_id=invocation_id,
                logical_work_thread_id=receipt.logical_work_thread_id,
                logical_work_thread_generation=(receipt.logical_work_thread_generation),
                provider_id=provider_id,
                model_id=model_id,
                model_generation=model_generation,
                configuration_revision=configuration_revision,
                issued_at=now,
                expires_at=expires_at,
                # This bounds replay inside one provider invocation. It is not
                # a Run, logical-thread ledger, or lifecycle-budget limit.
                max_uses=16,
            )
            try:
                connection.execute(
                    """
                    INSERT INTO capability_invocation_grants(
                        grant_id, definition_receipt_id, capability_id,
                        llm_name, definition_hash, invocation_projection_json,
                        invocation_projection_sha256, catalog_generation,
                        catalog_hash, work_mode_id, control_mode, run_id,
                        invocation_id, logical_work_thread_id,
                        logical_work_thread_generation, provider_id, model_id,
                        model_generation, configuration_revision, issued_at, expires_at, max_uses,
                        used_count, status, revision, pinned_refs
                    ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                             ?, ?, ?, ?, ?, ?, 'issued', 1, 0)
                    """,
                    self._d3_values(grant),
                )
            except Exception as exc:
                existing = connection.execute(
                    """
                    SELECT * FROM capability_invocation_grants
                    WHERE invocation_id = ? AND capability_id = ?
                    """,
                    (invocation_id, capability_id),
                ).fetchone()
                if existing is not None:
                    decoded = self._decode_d3(existing)
                    if (
                        str(existing["status"]) == "issued"
                        and decoded.expires_at > now
                        and self._same_grant_authority(decoded, grant)
                    ):
                        return decoded
                raise HubRuntimeError(
                    _DISCLOSURE_INVALID,
                    "A different D3 grant already occupies this invocation.",
                ) from exc
            for promoted_receipt_id in promoted_receipt_ids:
                connection.execute(
                    """
                    UPDATE capability_definition_receipts
                    SET status = 'promoted', revision = revision + 1
                    WHERE receipt_id = ? AND status = 'issued'
                    """,
                    (promoted_receipt_id,),
                )
            return grant

    def protocol_invocation_grant_is_active(
        self,
        grant: CapabilityInvocationGrant,
        *,
        now: datetime | None = None,
    ) -> bool:
        """Re-freezing may reuse only the exact, still-active protocol projection."""

        projection = grant.invocation_projection
        if not isinstance(projection, CapabilityProtocolInvocationProjection):
            return False
        instant = now or utc_now()
        with self._database.transaction() as connection:
            row = connection.execute(
                "SELECT * FROM capability_invocation_grants WHERE grant_id = ?",
                (grant.grant_id,),
            ).fetchone()
            if (
                row is None
                or str(row["status"]) != "issued"
                or grant.expires_at <= instant
                or grant.used_count >= grant.max_uses
                or not self._same_grant_authority(self._decode_d3(row), grant)
            ):
                return False
            source_row = connection.execute(
                "SELECT * FROM capability_definition_receipts WHERE receipt_id = ?",
                (grant.definition_receipt_id,),
            ).fetchone()
            if source_row is None:
                return False
            source = self._decode_d2(source_row)
            if (
                source.origin_run_id != grant.run_id
                or source.logical_work_thread_id != grant.logical_work_thread_id
                or source.logical_work_thread_generation != grant.logical_work_thread_generation
                or source.work_mode_id != grant.work_mode_id
                or source.control_mode != grant.control_mode
                or source.catalog_generation != grant.catalog_generation
                or source.catalog_hash != grant.catalog_hash
            ):
                return False
            try:
                self._validate_protocol_projection_receipts(
                    connection,
                    projection,
                    receipt=source,
                    invocation_id=grant.invocation_id,
                    instant=instant,
                    allowed_statuses={"promoted"},
                )
            except HubRuntimeError:
                return False
        return True

    def _validate_protocol_projection_receipts(
        self,
        connection,
        projection: CapabilityProtocolInvocationProjection,
        *,
        receipt: CapabilityDefinitionReceipt,
        invocation_id: str,
        instant: datetime,
        allowed_statuses: set[str],
    ) -> tuple[str, ...]:
        selected: list[str] = []
        scope_fields = (
            "origin_run_id", "logical_work_thread_id", "logical_work_thread_generation",
            "work_mode_id", "control_mode", "catalog_generation", "catalog_hash",
        )
        for target in projection.protocol_targets:
            row = connection.execute(
                "SELECT * FROM capability_definition_receipts WHERE receipt_id = ?",
                (target.definition_receipt_id,),
            ).fetchone()
            if row is None:
                raise HubRuntimeError(_DISCLOSURE_INVALID, "Unknown protocol D2 target.")
            candidate = self._decode_d2(row)
            if (
                candidate.target_kind != CapabilityTargetKind.ABILITY_PROTOCOL
                or candidate.target_id != target.protocol_id
                or candidate.protocol_pin is None
                or candidate.protocol_pin != target.protocol_pin
                or candidate.origin_invocation_id == invocation_id
                or not (candidate.issued_at <= instant < candidate.expires_at)
                or str(row["status"]) not in allowed_statuses
                or any(
                    getattr(candidate, field) != getattr(receipt, field)
                    for field in scope_fields
                )
            ):
                raise HubRuntimeError(
                    _DISCLOSURE_INVALID,
                    "The protocol D2 target is not eligible for this projection.",
                )
            selected.append(candidate.receipt_id)
        return tuple(selected)

    def lookup_invocation_grant(
        self,
        *,
        invocation_id: str,
        llm_name: str,
    ) -> CapabilityInvocationGrant | None:
        row = self._database.read_one(
            """
            SELECT * FROM capability_invocation_grants
            WHERE invocation_id = ? AND llm_name = ?
            """,
            (invocation_id, llm_name),
        )
        return self._decode_d3(row) if row is not None else None

    def inspection_summary(self) -> dict[str, object]:
        """Return aggregate D2/D3 state without exposing run or thread data."""
        d2_rows = self._database.read_all(
            """
            SELECT status, COUNT(*) AS count
            FROM capability_definition_receipts
            GROUP BY status ORDER BY status
            """
        )
        d3_rows = self._database.read_all(
            """
            SELECT status, COUNT(*) AS count
            FROM capability_invocation_grants
            GROUP BY status ORDER BY status
            """
        )
        return {
            "d2": {str(row["status"]): int(row["count"]) for row in d2_rows},
            "d3": {str(row["status"]): int(row["count"]) for row in d3_rows},
        }

    def consume_invocation_grant(
        self,
        *,
        grant_id: str,
        execution_id: str,
        provider_call_id: str,
        now: datetime | None = None,
    ) -> CapabilityInvocationGrant:
        instant = now or utc_now()
        with self._database.transaction() as connection:
            row = connection.execute(
                "SELECT * FROM capability_invocation_grants WHERE grant_id = ?",
                (grant_id,),
            ).fetchone()
            if row is None:
                raise HubRuntimeError(_DISCLOSURE_INVALID, "Unknown D3 grant.")
            grant = self._decode_d3(row)
            if str(row["status"]) == "consumed":
                if (
                    row["consume_execution_id"] == execution_id
                    and row["consume_provider_call_id"] == provider_call_id
                ):
                    return grant
                raise HubRuntimeError(
                    _DISCLOSURE_CONSUMED,
                    "The D3 grant was consumed by a different provider call.",
                )
            if str(row["status"]) != "issued" or grant.expires_at <= instant:
                raise HubRuntimeError(_DISCLOSURE_STALE, "The D3 grant is not active.")
            if grant.used_count >= grant.max_uses:
                raise HubRuntimeError(
                    _DISCLOSURE_CONSUMED, "The D3 grant is exhausted."
                )
            next_used_count = grant.used_count + 1
            exhausted = next_used_count >= grant.max_uses
            connection.execute(
                """
                UPDATE capability_invocation_grants
                SET used_count = used_count + 1,
                    status = CASE WHEN used_count + 1 >= max_uses
                                  THEN 'consumed' ELSE 'issued' END,
                    consume_execution_id = CASE WHEN used_count + 1 >= max_uses
                                                THEN ? ELSE NULL END,
                    consume_provider_call_id = CASE WHEN used_count + 1 >= max_uses
                                                    THEN ? ELSE NULL END,
                    consumed_at = CASE WHEN used_count + 1 >= max_uses
                                       THEN ? ELSE NULL END,
                    revision = revision + 1
                WHERE grant_id = ? AND status = 'issued'
                  AND used_count = ? AND used_count < max_uses
                """,
                (
                    execution_id,
                    provider_call_id,
                    instant.isoformat(),
                    grant_id,
                    grant.used_count,
                ),
            )
            updated = connection.execute(
                "SELECT * FROM capability_invocation_grants WHERE grant_id = ?",
                (grant_id,),
            ).fetchone()
            if updated is None:
                raise AssertionError("consumed D3 grant disappeared")
            consumed = self._decode_d3(updated)
            if consumed.used_count != next_used_count:
                raise HubRuntimeError(
                    _DISCLOSURE_CONSUMED,
                    "The D3 grant changed before it could be consumed.",
                )
            if exhausted != (str(updated["status"]) == "consumed"):
                raise AssertionError("D3 exhaustion state disagrees with its use count")
            return consumed

    def revoke_scope(
        self,
        *,
        run_id: str | None = None,
        invocation_id: str | None = None,
        logical_work_thread_id: str | None = None,
        catalog_generation: int | None = None,
    ) -> int:
        clauses: list[str] = []
        values: list[object] = []
        for column, value in (
            ("run_id", run_id),
            ("invocation_id", invocation_id),
            ("logical_work_thread_id", logical_work_thread_id),
            ("catalog_generation", catalog_generation),
        ):
            if value is not None:
                clauses.append(f"{column} = ?")
                values.append(value)
        if not clauses:
            raise ValueError("revoke_scope requires a scope")
        where = " AND ".join(clauses)
        with self._database.transaction() as connection:
            cursor = connection.execute(
                f"""
                UPDATE capability_invocation_grants
                SET status = 'revoked', revision = revision + 1
                WHERE {where} AND status = 'issued'
                """,
                tuple(values),
            )
            return int(cursor.rowcount)

    def revoke_invocation(self, invocation_id: str) -> int:
        """Revoke only unconsumed D3 grants for one provider invocation."""

        return self.revoke_scope(invocation_id=invocation_id)

    @staticmethod
    def _d2_values(receipt: CapabilityDefinitionReceipt) -> tuple[object, ...]:
        target_json, target_sha256 = _encode_optional_contract(
            receipt.protocol_pin
            if receipt.target_kind == CapabilityTargetKind.ABILITY_PROTOCOL
            else receipt.invocation_target
        )
        return (
            receipt.receipt_id,
            receipt.target_kind.value,
            receipt.target_id,
            receipt.llm_name,
            receipt.definition_hash or "",
            target_json,
            target_sha256,
            receipt.catalog_generation,
            receipt.catalog_hash,
            receipt.work_mode_id,
            receipt.control_mode.value,
            receipt.origin_run_id,
            receipt.origin_invocation_id,
            receipt.logical_work_thread_id,
            receipt.logical_work_thread_generation,
            receipt.issued_at.isoformat(),
            receipt.expires_at.isoformat(),
        )

    @staticmethod
    def _d3_values(grant: CapabilityInvocationGrant) -> tuple[object, ...]:
        projection_json, projection_sha256 = _encode_optional_contract(
            grant.invocation_projection
        )
        return (
            grant.grant_id,
            grant.definition_receipt_id,
            grant.capability_id,
            grant.llm_name,
            grant.definition_hash,
            projection_json,
            projection_sha256,
            grant.catalog_generation,
            grant.catalog_hash,
            grant.work_mode_id,
            grant.control_mode.value,
            grant.run_id,
            grant.invocation_id,
            grant.logical_work_thread_id,
            grant.logical_work_thread_generation,
            grant.provider_id,
            grant.model_id,
            grant.model_generation,
            grant.configuration_revision,
            grant.issued_at.isoformat(),
            grant.expires_at.isoformat(),
            grant.max_uses,
            grant.used_count,
        )

    @staticmethod
    def _same_grant_authority(
        left: CapabilityInvocationGrant,
        right: CapabilityInvocationGrant,
    ) -> bool:
        """Match a unique invocation/capability grant without mutable identity."""

        excluded = {"grant_id", "issued_at", "expires_at", "used_count"}
        left_payload = left.model_dump(mode="python", exclude=excluded)
        right_payload = right.model_dump(mode="python", exclude=excluded)
        return left_payload == right_payload

    @staticmethod
    def _decode_d2(row) -> CapabilityDefinitionReceipt:
        target_kind = CapabilityTargetKind(row["target_kind"])
        stored_target = _decode_optional_contract(
            row,
            json_column="invocation_target_json",
            hash_column="invocation_target_sha256",
            contract=(
                _PROTOCOL_PIN_ADAPTER
                if target_kind == CapabilityTargetKind.ABILITY_PROTOCOL
                else _INVOCATION_TARGET_ADAPTER
            ),
        )
        return CapabilityDefinitionReceipt(
            receipt_id=row["receipt_id"],
            target_kind=target_kind,
            target_id=row["target_id"],
            llm_name=row["llm_name"],
            definition_hash=(
                None
                if target_kind == CapabilityTargetKind.ABILITY_PROTOCOL
                else str(row["definition_hash"])
            ),
            invocation_target=(
                stored_target if target_kind == CapabilityTargetKind.TOOL else None
            ),
            protocol_pin=(
                stored_target if target_kind == CapabilityTargetKind.ABILITY_PROTOCOL else None
            ),
            catalog_generation=row["catalog_generation"],
            catalog_hash=row["catalog_hash"],
            work_mode_id=row["work_mode_id"],
            control_mode=row["control_mode"],
            origin_run_id=row["origin_run_id"],
            origin_invocation_id=row["origin_invocation_id"],
            logical_work_thread_id=row["logical_work_thread_id"],
            logical_work_thread_generation=row["logical_work_thread_generation"],
            issued_at=datetime.fromisoformat(row["issued_at"]),
            expires_at=datetime.fromisoformat(row["expires_at"]),
        )

    @staticmethod
    def _decode_d3(row) -> CapabilityInvocationGrant:
        return CapabilityInvocationGrant(
            grant_id=row["grant_id"],
            definition_receipt_id=row["definition_receipt_id"],
            capability_id=row["capability_id"],
            llm_name=row["llm_name"],
            definition_hash=row["definition_hash"],
            invocation_projection=_decode_optional_contract(
                row,
                json_column="invocation_projection_json",
                hash_column="invocation_projection_sha256",
                contract=_INVOCATION_PROJECTION_ADAPTER,
            ),
            catalog_generation=row["catalog_generation"],
            catalog_hash=row["catalog_hash"],
            work_mode_id=row["work_mode_id"],
            control_mode=row["control_mode"],
            run_id=row["run_id"],
            invocation_id=row["invocation_id"],
            logical_work_thread_id=row["logical_work_thread_id"],
            logical_work_thread_generation=row["logical_work_thread_generation"],
            provider_id=row["provider_id"],
            model_id=row["model_id"],
            model_generation=row["model_generation"],
            configuration_revision=row["configuration_revision"],
            issued_at=datetime.fromisoformat(row["issued_at"]),
            expires_at=datetime.fromisoformat(row["expires_at"]),
            max_uses=row["max_uses"],
            used_count=row["used_count"],
        )


def _encode_optional_contract(value) -> tuple[str | None, str | None]:
    if value is None:
        return None, None
    payload = json.dumps(
        value.model_dump(mode="json"),
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    )
    return payload, hashlib.sha256(payload.encode("utf-8")).hexdigest()


def _decode_optional_contract(
    row,
    *,
    json_column: str,
    hash_column: str,
    contract,
):
    payload = row[json_column]
    digest = row[hash_column]
    if payload is None and digest is None:
        return None
    if not isinstance(payload, str) or not isinstance(digest, str):
        raise HubRuntimeError(_DISCLOSURE_INVALID, "Disclosure metadata is incomplete.")
    actual = hashlib.sha256(payload.encode("utf-8")).hexdigest()
    if actual != digest:
        raise HubRuntimeError(_DISCLOSURE_INVALID, "Disclosure metadata is corrupt.")
    try:
        decoded = json.loads(payload)
        return contract.validate_python(decoded)
    except HubRuntimeError:
        raise
    except Exception as exc:
        raise HubRuntimeError(
            _DISCLOSURE_INVALID,
            "Disclosure metadata is invalid.",
        ) from exc
