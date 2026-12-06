from __future__ import annotations

import hashlib
import json
import re
from typing import Any, Literal
import zlib

from pydantic import BaseModel, ConfigDict, Field, model_validator

from ..experience_journal.contracts import ExperienceReceipt
from ..information_control.contracts import (
    ChannelNormalizedInformation, FinalStandardInformation, canonical_json_bytes, canonical_json_hash,
)
from ..xingshi_graph.sqlite_database import SQLiteDatabase


MAX_PAYLOAD_BYTES = 16 * 1024 * 1024
MAX_FRAGMENT_BYTES = 64 * 1024
KINDS = ("channel", "final", "journal_receipt", "m01")
HASH = r"^[0-9a-f]{64}$"


class AuditConsumptionReceipt(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)
    receipt_schema_version: Literal[1]
    workspace_id: str = Field(min_length=1, max_length=160)
    information_id: str = Field(min_length=1, max_length=512)
    origin_m01_seq: int = Field(ge=1, le=2**63 - 1)
    final_hash: str = Field(pattern=HASH)
    journal_content_hash: str = Field(pattern=HASH)
    audit_job_id: str = Field(pattern=r"^xjob_[0-9a-f]{32}$")
    ingested_at_unix_ms: int = Field(ge=1)
    highest_contiguous_origin_m01_seq: int = Field(ge=1)
    readback_sha256: str = Field(pattern=HASH)

    @model_validator(mode="after")
    def exact_digest(self) -> AuditConsumptionReceipt:
        if self.highest_contiguous_origin_m01_seq < self.origin_m01_seq or self.readback_sha256 != canonical_json_hash(
            self.model_dump(exclude={"readback_sha256"})
        ):
            raise ValueError("audit_archive.receipt_invalid")
        return self


class AuditArchiveRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)
    schema_version: Literal[1]
    action: Literal["describe", "copy", "read"]
    current_owner_person_id: str = Field(min_length=1, max_length=160)
    current_workspace_id: str = Field(min_length=1, max_length=160)
    current_worker_generation: int = Field(ge=1)
    information_id: str = Field(min_length=1, max_length=512)
    consumption_receipt: AuditConsumptionReceipt | None = None
    completion_receipt_id: str | None = Field(default=None, min_length=1, max_length=160)
    payload_kind: Literal["channel", "final", "journal_receipt", "m01"] = "final"
    offset: int = Field(default=0, ge=0)
    max_bytes: int = Field(default=MAX_FRAGMENT_BYTES, ge=4, le=MAX_FRAGMENT_BYTES)

    @model_validator(mode="after")
    def exact_scope(self) -> AuditArchiveRequest:
        receipt = self.consumption_receipt
        if self.action == "describe":
            if receipt is not None or self.completion_receipt_id is not None:
                raise ValueError("audit_archive.request_invalid")
        elif receipt is None or self.completion_receipt_id is None or (
            receipt.workspace_id != self.current_workspace_id or receipt.information_id != self.information_id
        ):
            raise ValueError("audit_archive.scope_mismatch")
        return self


def _reject_json_constant(value: str) -> None:
    raise ValueError("audit_archive.source_corrupt")


def _decode(source: dict[str, Any]) -> tuple[bytes, Any]:
    declared, payload, codec = source["bytes"], source["payload"], source["codec"]
    if not isinstance(declared, int) or isinstance(declared, bool) or not 1 <= declared <= MAX_PAYLOAD_BYTES:
        raise ValueError("audit_archive.source_budget")
    if len(payload) > MAX_PAYLOAD_BYTES + 65536:
        raise ValueError("audit_archive.source_budget")
    if codec == "json":
        raw = payload
    elif codec == "json+zlib":
        decoder = zlib.decompressobj()
        raw = decoder.decompress(payload, declared + 1)
        if not decoder.eof or decoder.unused_data or decoder.unconsumed_tail:
            raise ValueError("audit_archive.source_corrupt")
    else:
        raise ValueError("audit_archive.source_codec")
    if len(raw) != declared or hashlib.sha256(raw).hexdigest() != source["sha256"]:
        raise ValueError("audit_archive.source_corrupt")
    return raw, json.loads(raw.decode("utf-8"), parse_constant=_reject_json_constant)


def _audit_job(final: FinalStandardInformation) -> str:
    path, proof = final.path, final.source_proof
    if (final.category.value != "beichen_thought" or final.direction.value != "internal"
            or path.ingress_domain.value != "system_internal" or path.stable_endpoint != "module:xingshi_graph"
            or (proof.adapter, proof.connector_id, proof.protocol) !=
            ("beichen.model_output_adapter", "beichen.llm_gateway", "provider-reasoning-output-v1")):
        raise ValueError("audit_archive.not_allowlisted")
    job = path.activity_scope.removeprefix("activity:")
    markers = [item for item in final.extensions if item.namespace == "beichen.xingshi" and item.type_name == "formal_audit"]
    parents = [item for item in final.relations if item.kind == "reply"]
    if (not re.fullmatch(r"activity:xjob_[0-9a-f]{32}", path.activity_scope) or len(markers) != 1
            or markers[0].version != "1" or markers[0].visibility.value != "fact_only"
            or markers[0].value != {"job_id": job} or len(parents) != 1
            or not parents[0].reference_id or not re.fullmatch(HASH, parents[0].reference_revision or "")
            or final.completeness.status.value != "complete"):
        raise ValueError("audit_archive.not_allowlisted")
    return job


def _identity(receipt: AuditConsumptionReceipt) -> dict[str, Any]:
    return receipt.model_dump(exclude={"highest_contiguous_origin_m01_seq", "readback_sha256"})


class AuditArchiveService:
    """Uses existing live owners; neither callers nor archive IDs select a path."""

    def __init__(self, database: SQLiteDatabase, information: Any, journal: Any, *, owner_id: str, workspace_id: str):
        self.database, self.information, self.journal = database, information, journal
        self.owner_id, self.workspace_id = owner_id, workspace_id

    def _source(self, information_id: str) -> tuple[dict[str, Any], dict[str, Any], dict[str, bytes]]:
        source = self.information.audit_archive_source(information_id)
        if source is None or source["status"] != "journaled" or source["direction"] != "internal" or source["error_code"]:
            raise ValueError("audit_archive.source_unavailable")
        decoded = {kind: _decode(payload) for kind, payload in source["payloads"].items()}
        channel = ChannelNormalizedInformation.model_validate(decoded["channel"][1])
        final = FinalStandardInformation.model_validate(decoded["final"][1])
        receipt = ExperienceReceipt.model_validate(decoded["journal_receipt"][1])
        job = _audit_job(final)
        if (final.information_id != information_id or source["final_hash"] != final.final_hash
                or channel.information_id != information_id or channel.direction != final.direction
                or channel.idempotency_key != final.idempotency_key or source["run_id"] != final.runtime.run_id
                or canonical_json_hash(final.model_dump(mode="python", exclude={"final_hash"})) != final.final_hash
                or receipt.producer_id != "beichen.information_control"
                or receipt.idempotency_key != f"final-information:{information_id}:{final.final_hash}"):
            raise ValueError("audit_archive.source_binding")
        final_values = final.model_dump(mode="python")
        if any(value != final_values[key] for key, value in channel.model_dump(mode="python").items() if key != "schema_name"):
            raise ValueError("audit_archive.source_binding")
        journal = self.journal.audit_archive_source(entry_id=receipt.entry_id, sequence=receipt.sequence, content_hash=receipt.content_hash)
        if journal is None:
            raise ValueError("audit_archive.source_unavailable")
        envelope = journal["envelope"]
        if (any(journal[field] != getattr(receipt, field) for field in
                ("producer_id", "idempotency_key", "normalization_version", "hash_algorithm"))
                or envelope.provenance.value != "native" or envelope.integrity_state.value != "normal"
                or envelope.content.completeness.value != "complete" or envelope.content.evidence_references
                or FinalStandardInformation.model_validate(envelope.content.inline_snapshot) != final):
            raise ValueError("audit_archive.source_binding")
        snapshot = final.model_dump(mode="json")
        # This projection is only input to the host's exact-origin readback, not
        # a substitute final hash or a publicly exposed reasoning payload.
        snapshot["content"] = []
        entry = {"origin_m01_seq": receipt.sequence, "information_id": information_id,
                 "final_hash": final.final_hash, "journal_content_hash": receipt.content_hash, "inline_snapshot": snapshot}
        payloads = {kind: value[0] for kind, value in decoded.items()}
        payloads["m01"] = journal["payload"]
        metadata = {kind: {"source_codec": payload["codec"], "sha256": payload["sha256"], "bytes": payload["bytes"]}
                    for kind, payload in source["payloads"].items()}
        metadata["m01"] = {"source_codec": journal["codec"], "sha256": journal["sha256"], "bytes": journal["bytes"]}
        return entry, {"audit_job_id": job, "payloads": metadata}, payloads

    def describe(self, information_id: str) -> dict[str, Any]:
        entry, _, _ = self._source(information_id)
        return {"schema_version": 1, "entry": entry, "copy_only": True, "delete_permission": False}

    def _header(self, information_id: str, receipt: AuditConsumptionReceipt) -> tuple[dict[str, Any], str] | None:
        row = self.database.read_one(
            """SELECT archive_id, manifest_json, archive_sha256 FROM audit_archive_copies
               WHERE owner_person_id=? AND workspace_id=? AND information_id=? AND origin_m01_seq=?""",
            (self.owner_id, self.workspace_id, information_id, receipt.origin_m01_seq),
        )
        if row is None:
            return None
        raw = str(row["manifest_json"]).encode("utf-8")
        if len(raw) > 65536 or hashlib.sha256(raw).hexdigest() != row["archive_sha256"]:
            raise ValueError("audit_archive.copy_corrupt")
        manifest = json.loads(raw)
        stored = AuditConsumptionReceipt.model_validate(manifest["consumption_receipt"])
        if (manifest["owner_person_id"] != self.owner_id or manifest["workspace_id"] != self.workspace_id
                or _identity(stored) != _identity(receipt) or manifest["delete_permission"] is not False
                or manifest["copy_only"] is not True or set(manifest["payloads"]) != set(KINDS)):
            raise ValueError("audit_archive.scope_mismatch")
        return manifest, str(row["archive_id"])

    def _payload(self, archive_id: str, kind: str, metadata: dict[str, Any]) -> bytes:
        row = self.database.read_one(
            """SELECT payload FROM audit_archive_payloads WHERE archive_id=? AND source_kind=?
               AND length(payload) BETWEEN 1 AND 16777216""", (archive_id, kind),
        )
        if row is None:
            raise ValueError("audit_archive.copy_corrupt")
        raw = bytes(row["payload"])
        if len(raw) != metadata["bytes"] or hashlib.sha256(raw).hexdigest() != metadata["sha256"]:
            raise ValueError("audit_archive.copy_corrupt")
        raw.decode("utf-8")
        return raw

    def _scope(self, request: AuditArchiveRequest, action: str) -> None:
        receipt = request.consumption_receipt
        if (request.action != action or request.current_owner_person_id != self.owner_id
                or request.current_workspace_id != self.workspace_id or receipt is None
                or receipt.workspace_id != self.workspace_id or receipt.information_id != request.information_id
                or request.completion_receipt_id is None):
            raise ValueError("audit_archive.scope_mismatch")

    def copy(self, request: AuditArchiveRequest) -> dict[str, Any]:
        self._scope(request, "copy")
        receipt = request.consumption_receipt
        assert receipt is not None
        entry, metadata, payloads = self._source(request.information_id)
        if (any(entry[field] != getattr(receipt, field) for field in
                ("origin_m01_seq", "information_id", "final_hash", "journal_content_hash"))
                or metadata["audit_job_id"] != receipt.audit_job_id):
            raise ValueError("audit_archive.receipt_binding")
        archive_id = canonical_json_hash({"owner_person_id": self.owner_id, **_identity(receipt)})
        manifest = {"schema_version": 1, "owner_person_id": self.owner_id, "workspace_id": self.workspace_id,
                    "consumption_receipt": receipt.model_dump(), "completion_receipt_id": request.completion_receipt_id,
                    "payloads": metadata["payloads"], "copy_only": True, "delete_permission": False}
        raw = canonical_json_bytes(manifest)
        with self.database.transaction(timeout_seconds=2) as connection:
            existing = connection.execute("SELECT 1 FROM audit_archive_copies WHERE archive_id=?", (archive_id,)).fetchone()
            if existing is None:
                connection.execute("""INSERT INTO audit_archive_copies
                    (archive_id, owner_person_id, workspace_id, information_id, origin_m01_seq, final_hash,
                     journal_content_hash, receipt_json, manifest_json, archive_sha256) VALUES(?,?,?,?,?,?,?,?,?,?)""",
                    (archive_id, self.owner_id, self.workspace_id, request.information_id, receipt.origin_m01_seq,
                     receipt.final_hash, receipt.journal_content_hash, canonical_json_bytes(receipt.model_dump()).decode("utf-8"),
                     raw.decode("utf-8"), hashlib.sha256(raw).hexdigest()))
                connection.executemany("INSERT INTO audit_archive_payloads(archive_id, source_kind, payload) VALUES(?,?,?)",
                                       [(archive_id, kind, value) for kind, value in payloads.items()])
            # Validate both a replay and a new complete copy before commit. Any
            # conflict or incomplete payload rolls back the entire append.
            stored = self._header(request.information_id, receipt)
            if stored is None or stored[0]["payloads"] != manifest["payloads"] or stored[0]["completion_receipt_id"] != request.completion_receipt_id:
                raise ValueError("audit_archive.copy_conflict")
            for kind, values in stored[0]["payloads"].items():
                self._payload(stored[1], kind, values)
        return {"schema_version": 1, "archive_id": stored[1], "information_id": request.information_id,
                "copy_only": True, "delete_permission": False, "duplicate": existing is not None,
                "readback_verified": True, "payloads": stored[0]["payloads"]}

    def read(self, request: AuditArchiveRequest) -> dict[str, Any]:
        self._scope(request, "read")
        assert request.consumption_receipt is not None
        stored = self._header(request.information_id, request.consumption_receipt)
        if stored is None or stored[0]["completion_receipt_id"] != request.completion_receipt_id:
            raise ValueError("audit_archive.not_found")
        metadata = stored[0]["payloads"][request.payload_kind]
        raw = self._payload(stored[1], request.payload_kind, metadata)
        offset = request.offset
        if offset > len(raw) or offset < len(raw) and raw[offset] & 0xC0 == 0x80:
            raise ValueError("audit_archive.offset_invalid")
        end = min(len(raw), offset + request.max_bytes)
        while end < len(raw) and raw[end] & 0xC0 == 0x80:
            end -= 1
        fragment = raw[offset:end]
        return {"schema_version": 1, "archive_id": stored[1], "information_id": request.information_id,
                "payload_kind": request.payload_kind, "offset": offset, "next_offset": end,
                "total_bytes": len(raw), "payload_sha256": metadata["sha256"],
                "fragment_sha256": hashlib.sha256(fragment).hexdigest(), "text": fragment.decode("utf-8"),
                "eof": end == len(raw), "copy_only": True, "delete_permission": False}

    def handle(self, request: AuditArchiveRequest) -> dict[str, Any]:
        if request.current_owner_person_id != self.owner_id or request.current_workspace_id != self.workspace_id:
            raise ValueError("audit_archive.scope_mismatch")
        return getattr(self, request.action)(request.information_id if request.action == "describe" else request)
