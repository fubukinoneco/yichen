from __future__ import annotations

import math
import re
import unicodedata
from datetime import datetime
from enum import StrEnum
from typing import Annotated, Any, Literal
from uuid import uuid4

from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    StringConstraints,
    field_validator,
    model_validator,
)

from ..contracts.common import ensure_utc, utc_now


EXPERIENCE_CONTRACT_VERSION: Literal["1.0"] = "1.0"
CURRENT_NORMALIZATION_VERSION = "canonical-json-v1"
CURRENT_HASH_ALGORITHM: Literal["sha256"] = "sha256"

ExperienceEntryId = Annotated[
    str,
    StringConstraints(pattern=r"^exp_[0-9a-f]{32}$"),
]
ExperienceConflictId = Annotated[
    str,
    StringConstraints(pattern=r"^xcf_[0-9a-f]{32}$"),
]

_STABLE_IDENTIFIER = re.compile(r"^[a-z][a-z0-9_]*(?:[.:-][a-z0-9_]+)+$")
_KIND_IDENTIFIER = re.compile(
    r"^(perception|attention|action|expression|waiting|assimilation|system)"
    r"\.[a-z][a-z0-9_]*(?:\.[a-z][a-z0-9_]*)*$"
)


class ExperienceContractModel(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal["1.0"] = EXPERIENCE_CONTRACT_VERSION


class ExperienceProvenance(StrEnum):
    NATIVE = "native"
    RECOVERED = "recovered"
    IMPORTED = "imported"


class ExperienceIntegrityState(StrEnum):
    NORMAL = "normal"
    LEGACY_IMPORTED = "legacy_imported"
    RECOVERED = "recovered"
    DAMAGED_MARKER = "damaged_marker"


class ExperienceCompleteness(StrEnum):
    COMPLETE = "complete"
    PARTIAL = "partial"
    EVIDENCE_NOT_DURABLE = "evidence_not_durable"


class EvidenceDurability(StrEnum):
    JOURNAL_LIFETIME = "journal_lifetime"
    POLICY_RETAINED = "policy_retained"
    MAY_EXPIRE = "may_expire"


class ExperienceAppendStatus(StrEnum):
    COMMITTED = "committed"
    DUPLICATE = "duplicate"


class ExperienceBatchStatus(StrEnum):
    COMMITTED = "committed"
    ABORTED_CONFLICT = "aborted_conflict"


class ExperienceLifecycleStatus(StrEnum):
    STOPPED = "stopped"
    STARTING = "starting"
    READY = "ready"
    STOPPING = "stopping"
    REPAIR_REQUIRED = "repair_required"
    UNSUPPORTED_SCHEMA = "unsupported_schema"


class ExperienceShutdownStatus(StrEnum):
    STOPPED = "stopped"
    CHECKPOINT_DEGRADED = "checkpoint_degraded"
    MANIFEST_DEGRADED = "manifest_degraded"


class ExperienceFailureKind(StrEnum):
    VALIDATION = "validation"
    NOT_READY = "not_ready"
    REPAIR_REQUIRED = "repair_required"
    SCHEMA_UNSUPPORTED = "schema_unsupported"
    BUSY_TIMEOUT = "busy_timeout"
    BATCH_ABORTED = "batch_aborted"
    STORAGE = "storage"


def new_experience_entry_id() -> ExperienceEntryId:
    return f"exp_{uuid4().hex}"


class ExperienceObjectReference(ExperienceContractModel):
    owner_module: str = Field(min_length=3, max_length=128)
    reference_kind: str = Field(min_length=1, max_length=128)
    reference_id: str = Field(min_length=1, max_length=2048)
    version_id: str | None = Field(default=None, min_length=1, max_length=512)

    @field_validator("owner_module")
    @classmethod
    def validate_owner_module(cls, value: str) -> str:
        return _validate_stable_identifier(value, field_name="owner_module")

    @field_validator("reference_kind")
    @classmethod
    def validate_reference_kind(cls, value: str) -> str:
        if re.fullmatch(r"[a-z][a-z0-9_.:-]*", value) is None:
            raise ValueError("reference_kind must be a stable ASCII identifier")
        return value

    @field_validator("reference_id", "version_id")
    @classmethod
    def validate_reference_value(cls, value: str | None) -> str | None:
        if value is None:
            return None
        _reject_control_characters(value, field_name="reference value")
        return value

    def identity(self) -> tuple[str, str, str, str | None]:
        return (
            self.owner_module,
            self.reference_kind,
            self.reference_id,
            self.version_id,
        )


class ExperienceEvidenceReference(ExperienceContractModel):
    owner_module: str = Field(min_length=3, max_length=128)
    evidence_id: str = Field(min_length=1, max_length=2048)
    version_id: str | None = Field(default=None, min_length=1, max_length=512)
    content_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    byte_size: int = Field(ge=0)
    media_type: str = Field(
        min_length=3,
        max_length=255,
        pattern=r"^[A-Za-z0-9!#$&^_.+-]+/[A-Za-z0-9!#$&^_.+-]+$",
    )
    durability: EvidenceDurability
    reader_capability: str = Field(min_length=3, max_length=128)
    locator: str = Field(min_length=1, max_length=4096)
    available: bool = True
    retention_note: str | None = Field(default=None, max_length=2048)

    @field_validator("owner_module", "reader_capability")
    @classmethod
    def validate_module_identifier(cls, value: str) -> str:
        return _validate_stable_identifier(value, field_name="module identifier")

    @field_validator("evidence_id", "version_id", "locator", "retention_note")
    @classmethod
    def validate_evidence_text(cls, value: str | None) -> str | None:
        if value is None:
            return None
        _reject_control_characters(value, field_name="evidence reference")
        return value

    @field_validator("locator")
    @classmethod
    def validate_opaque_locator(cls, value: str) -> str:
        folded = value.casefold()
        if (
            "://" in value
            or "\\" in value
            or value.startswith(("/", "./", "../"))
            or folded.startswith(("file:", "http:", "https:", "session:"))
        ):
            raise ValueError(
                "evidence locator must be an owner-scoped opaque locator, not a "
                "path, URL, or session handle"
            )
        return value

    @model_validator(mode="after")
    def validate_retention_declaration(self) -> "ExperienceEvidenceReference":
        if (
            self.durability != EvidenceDurability.JOURNAL_LIFETIME
            and not self.retention_note
        ):
            raise ValueError(
                "non-journal-lifetime evidence requires retention_note"
            )
        return self

    def identity(self) -> tuple[str, str, str | None]:
        return (self.owner_module, self.evidence_id, self.version_id)


class ExperienceContent(ExperienceContractModel):
    inline_snapshot: Any | None = None
    evidence_references: tuple[ExperienceEvidenceReference, ...] = ()
    completeness: ExperienceCompleteness = ExperienceCompleteness.COMPLETE

    @field_validator("inline_snapshot")
    @classmethod
    def validate_inline_snapshot(cls, value: Any | None) -> Any | None:
        if value is not None:
            _validate_json_value(value, field_name="inline_snapshot")
        return value

    @model_validator(mode="after")
    def validate_content_form(self) -> "ExperienceContent":
        if self.inline_snapshot is None and not self.evidence_references:
            raise ValueError(
                "experience content requires inline_snapshot or evidence reference"
            )
        identities = [item.identity() for item in self.evidence_references]
        if len(identities) != len(set(identities)):
            raise ValueError("experience evidence references must be unique")
        if (
            self.inline_snapshot is None
            and any(
                item.durability == EvidenceDurability.MAY_EXPIRE
                or not item.available
                for item in self.evidence_references
            )
            and self.completeness == ExperienceCompleteness.COMPLETE
        ):
            raise ValueError(
                "unavailable or expiring evidence without an inline snapshot "
                "cannot be complete"
            )
        return self


class ExperienceEnvelope(ExperienceContractModel):
    envelope_version: Literal["1.0"] = "1.0"
    kind: str = Field(min_length=3, max_length=192)
    occurred_at: datetime | None = None
    received_at: datetime | None = None
    source_references: tuple[ExperienceObjectReference, ...] = ()
    correlation_references: tuple[ExperienceObjectReference, ...] = ()
    content: ExperienceContent
    provenance: ExperienceProvenance = ExperienceProvenance.NATIVE
    integrity_state: ExperienceIntegrityState = ExperienceIntegrityState.NORMAL
    import_reference: ExperienceObjectReference | None = None
    extensions: dict[str, Any] = Field(default_factory=dict)

    @field_validator("kind")
    @classmethod
    def validate_kind(cls, value: str) -> str:
        if _KIND_IDENTIFIER.fullmatch(value) is None:
            raise ValueError(
                "experience kind must use an approved family and dotted ASCII name"
            )
        return value

    @field_validator("occurred_at", "received_at")
    @classmethod
    def validate_time(cls, value: datetime | None) -> datetime | None:
        return ensure_utc(value) if value is not None else None

    @field_validator("extensions")
    @classmethod
    def validate_extensions(cls, value: dict[str, Any]) -> dict[str, Any]:
        _validate_json_value(value, field_name="extensions")
        return value

    @model_validator(mode="after")
    def validate_references_and_provenance(self) -> "ExperienceEnvelope":
        for name, references in (
            ("source_references", self.source_references),
            ("correlation_references", self.correlation_references),
        ):
            identities = [item.identity() for item in references]
            if len(identities) != len(set(identities)):
                raise ValueError(f"{name} must not contain duplicates")
        if self.provenance == ExperienceProvenance.NATIVE:
            if self.import_reference is not None:
                raise ValueError("native experience cannot set import_reference")
            if self.integrity_state not in {
                ExperienceIntegrityState.NORMAL,
                ExperienceIntegrityState.DAMAGED_MARKER,
            }:
                raise ValueError("native experience has invalid integrity_state")
            if (
                self.integrity_state == ExperienceIntegrityState.DAMAGED_MARKER
                and not self.kind.startswith("system.recovery.")
            ):
                raise ValueError(
                    "damaged marker requires a system.recovery experience kind"
                )
        elif self.import_reference is None:
            raise ValueError("recovered/imported experience requires import_reference")
        elif (
            self.provenance == ExperienceProvenance.RECOVERED
            and self.integrity_state != ExperienceIntegrityState.RECOVERED
        ):
            raise ValueError("recovered experience requires recovered integrity_state")
        elif (
            self.provenance == ExperienceProvenance.IMPORTED
            and self.integrity_state != ExperienceIntegrityState.LEGACY_IMPORTED
        ):
            raise ValueError(
                "imported experience requires legacy_imported integrity_state"
            )
        return self


ExperienceEntryEnvelope = ExperienceEnvelope


class ExperienceAppendRequest(ExperienceContractModel):
    producer_id: str = Field(min_length=3, max_length=128)
    idempotency_key: str = Field(min_length=1, max_length=2048)
    envelope: ExperienceEnvelope
    producer_runtime_generation: int | None = Field(default=None, ge=0)
    diagnostic_reference: ExperienceObjectReference | None = None

    @field_validator("producer_id")
    @classmethod
    def validate_producer_id(cls, value: str) -> str:
        return _validate_stable_identifier(value, field_name="producer_id")

    @field_validator("idempotency_key")
    @classmethod
    def validate_idempotency_key(cls, value: str) -> str:
        _reject_control_characters(value, field_name="idempotency_key")
        return value


class ExperienceReceipt(ExperienceContractModel):
    status: ExperienceAppendStatus
    entry_id: ExperienceEntryId
    sequence: int = Field(ge=1)
    producer_id: str
    idempotency_key: str
    content_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    hash_algorithm: Literal["sha256"] = CURRENT_HASH_ALGORITHM
    normalization_version: str = CURRENT_NORMALIZATION_VERSION
    journaled_at: datetime

    @field_validator("journaled_at")
    @classmethod
    def validate_journaled_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class ExperienceEntry(ExperienceContractModel):
    entry_id: ExperienceEntryId
    sequence: int = Field(ge=1)
    producer_id: str
    idempotency_key: str
    producer_runtime_generation: int | None = Field(default=None, ge=0)
    envelope: ExperienceEnvelope
    content_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    hash_algorithm: Literal["sha256"] = CURRENT_HASH_ALGORITHM
    normalization_version: str = CURRENT_NORMALIZATION_VERSION
    journaled_at: datetime

    @field_validator("journaled_at")
    @classmethod
    def validate_entry_time(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    def receipt(
        self,
        *,
        status: ExperienceAppendStatus,
    ) -> ExperienceReceipt:
        return ExperienceReceipt(
            status=status,
            entry_id=self.entry_id,
            sequence=self.sequence,
            producer_id=self.producer_id,
            idempotency_key=self.idempotency_key,
            content_hash=self.content_hash,
            hash_algorithm=self.hash_algorithm,
            normalization_version=self.normalization_version,
            journaled_at=self.journaled_at,
        )


class ExperienceConflict(ExperienceContractModel):
    conflict_id: ExperienceConflictId
    producer_id: str
    idempotency_key: str
    original_entry_id: ExperienceEntryId
    original_content_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    attempted_content_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    hash_algorithm: Literal["sha256"] = CURRENT_HASH_ALGORITHM
    normalization_version: str = CURRENT_NORMALIZATION_VERSION
    first_observed_at: datetime
    producer_runtime_generation: int | None = Field(default=None, ge=0)
    diagnostic_reference: ExperienceObjectReference | None = None

    @field_validator("first_observed_at")
    @classmethod
    def validate_observed_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class ExperienceDamageDescriptor(ExperienceContractModel):
    entry_id: str | None = None
    sequence: int = Field(ge=1)
    kind: str | None = None
    producer_id: str | None = None
    expected_payload_hash: str | None = None
    observed_payload_hash: str
    payload_bytes: int = Field(ge=0)
    error_code: str


ExperienceReadItem = ExperienceEntry | ExperienceDamageDescriptor


class ExperiencePage(ExperienceContractModel):
    items: tuple[ExperienceReadItem, ...] = ()
    cursor: int = Field(default=0, ge=0)
    next_cursor: int = Field(default=0, ge=0)
    has_more: bool = False
    high_watermark: int = Field(default=0, ge=0)


EXPERIENCE_PAYLOAD_VERSION = "experience.envelope.canonical_json.v1"
MAX_EXPERIENCE_FRAGMENT_BYTES = 256 * 1024


class ExperiencePayloadDescriptor(ExperienceContractModel):
    item_type: Literal["payload_descriptor"] = "payload_descriptor"
    entry_id: str
    sequence: int = Field(ge=1)
    producer_id: str
    idempotency_key: str
    producer_runtime_generation: int | None = None
    content_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    hash_algorithm: Literal["sha256"] = CURRENT_HASH_ALGORITHM
    normalization_version: str = CURRENT_NORMALIZATION_VERSION
    journaled_at: datetime
    payload_version: Literal["experience.envelope.canonical_json.v1"] = EXPERIENCE_PAYLOAD_VERSION
    payload_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    total_bytes: int = Field(ge=1)
    fragment_max_bytes: int = MAX_EXPERIENCE_FRAGMENT_BYTES


class ExperienceSourcePage(ExperienceContractModel):
    items: tuple[ExperienceReadItem | ExperiencePayloadDescriptor, ...] = ()
    cursor: int = Field(default=0, ge=0)
    next_cursor: int = Field(default=0, ge=0)
    has_more: bool = False
    high_watermark: int = Field(default=0, ge=0)


class ExperiencePayloadFragment(ExperienceContractModel):
    entry_id: str
    sequence: int = Field(ge=1)
    content_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    payload_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    payload_version: Literal["experience.envelope.canonical_json.v1"] = EXPERIENCE_PAYLOAD_VERSION
    offset: int = Field(ge=0)
    next_offset: int = Field(ge=0)
    total_bytes: int = Field(ge=1)
    text: str
    fragment_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    eof: bool


class ExperienceBatchReceipt(ExperienceContractModel):
    status: ExperienceBatchStatus
    receipts: tuple[ExperienceReceipt, ...] = ()
    conflicts: tuple[ExperienceConflict, ...] = ()


class ExperienceCheckpointReceipt(ExperienceContractModel):
    status: str
    mode: str
    high_watermark: int = Field(ge=0)
    busy: int = Field(ge=0)
    log_frames: int = Field(ge=0)
    checkpointed_frames: int = Field(ge=0)
    completed_at: datetime = Field(default_factory=utc_now)

    @field_validator("completed_at")
    @classmethod
    def validate_completed_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class ExperienceSnapshotManifest(ExperienceContractModel):
    database_path: str
    schema_generation: int = Field(ge=1)
    high_watermark: int = Field(ge=0)
    database_bytes: int = Field(ge=0)
    wal_bytes: int = Field(ge=0)
    checkpoint: ExperienceCheckpointReceipt
    created_at: datetime = Field(default_factory=utc_now)

    @field_validator("created_at")
    @classmethod
    def validate_created_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class ExperienceHealth(ExperienceContractModel):
    status: ExperienceLifecycleStatus
    ready: bool
    database_path: str
    schema_generation: int = Field(ge=1)
    high_watermark: int = Field(ge=0)
    quick_check: str
    database_bytes: int = Field(ge=0)
    wal_bytes: int = Field(ge=0)
    last_full_integrity_at: datetime | None = None
    last_error_code: str | None = None
    startup_generation: int = Field(default=0, ge=0)

    @field_validator("last_full_integrity_at")
    @classmethod
    def validate_integrity_time(
        cls,
        value: datetime | None,
    ) -> datetime | None:
        return ensure_utc(value) if value is not None else None


class ExperienceShutdownReceipt(ExperienceContractModel):
    status: ExperienceShutdownStatus
    high_watermark: int = Field(ge=0)
    stopped_at: datetime
    checkpoint: ExperienceCheckpointReceipt | None = None
    manifest_path: str | None = None
    error_code: str | None = None

    @field_validator("stopped_at")
    @classmethod
    def validate_stopped_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class ExperienceAppendFailure(ExperienceContractModel):
    kind: ExperienceFailureKind
    code: str
    message: str
    retryable: bool = False


def _validate_stable_identifier(value: str, *, field_name: str) -> str:
    if _STABLE_IDENTIFIER.fullmatch(value) is None:
        raise ValueError(f"{field_name} must be a namespaced ASCII identifier")
    return value


def _reject_control_characters(value: str, *, field_name: str) -> None:
    if any(unicodedata.category(character) in {"Cc", "Cs"} for character in value):
        raise ValueError(f"{field_name} cannot contain control characters")


def _validate_json_value(value: Any, *, field_name: str) -> None:
    if value is None or isinstance(value, (str, bool, int)):
        return
    if isinstance(value, float):
        if not math.isfinite(value):
            raise ValueError(f"{field_name} contains a non-finite JSON number")
        return
    if isinstance(value, list):
        for item in value:
            _validate_json_value(item, field_name=field_name)
        return
    if isinstance(value, dict):
        for key, item in value.items():
            if not isinstance(key, str):
                raise ValueError(f"{field_name} contains a non-string JSON key")
            _validate_json_value(item, field_name=field_name)
        return
    raise ValueError(f"{field_name} contains a non-JSON value: {type(value).__name__}")
