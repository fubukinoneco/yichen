from __future__ import annotations

import hashlib
import json
import copy
import math
import os
import re
import base64
import binascii
import shutil
import sqlite3
import threading
import unicodedata
from collections import Counter, OrderedDict, defaultdict
from datetime import date, datetime, time, timedelta, timezone
from enum import StrEnum
from pathlib import Path
from typing import Any, Iterable, Literal
from uuid import uuid4
from zoneinfo import ZoneInfo

from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    PrivateAttr,
    ValidationError,
    field_validator,
    model_serializer,
    model_validator,
)

from ..contracts import (
    ActorKind,
    ActorReference,
    ControlMode,
    EventType,
    ExecutionContext,
    InboundEvent,
    ModelRoute,
    ReplyTarget,
    ScheduledTaskTriggerPayload,
    SessionContext,
    SessionScope,
    SourceContext,
    TextContentPart,
    utc_now,
)
from ..identity_channels import (
    ChannelIdentityDetails,
    validate_channel_identity_groups,
    validate_objective_attributes,
)
from ..prompting.formal_profile import (
    FORMAL_SYSTEM_PROMPT_REVISION,
    FORMAL_SYSTEM_PROMPT_SHA256,
)
from .safe_content import P0_TOOL_ACTIVITY_HINT
from .formal_material_index import (
    FormalMaterialIndex, compact_reflection_context, reflection_context_from_state,
)
from .formal_result_store import FormalResultStore


XINGSHI_FORMAL_ADAPTER = "xingshi_formal"
XINGSHI_FORMAL_INSTANCE = "formal-analysis-v1"
XINGSHI_FORMAL_CONTRACT_VERSION = "xingshi.proposal.v1"
XINGSHI_FORMAL_BINDING_PROFILE_ID = "xingshi.default.formal.v2.long_task"
XINGSHI_FORMAL_OUTPUT_CONTRACT_VERSION = 1
XINGSHI_SOURCE_MANIFEST_VERSION = "xingshi.source_manifest.v4"
XINGSHI_EVIDENCE_BATCH_VERSION = "xingshi.evidence_batch.v1"
XINGSHI_P0_POLICY_ID = "xingshi.p0.restricted_reading.v1"
XINGSHI_FORMAL_READING_VIEW_VERSION = "xingshi.reading.v1"
def _bounded_int_environment(
    name: str,
    default: int,
    minimum: int,
    maximum: int,
) -> int:
    try:
        value = int(os.environ.get(name, str(default)))
    except (TypeError, ValueError):
        value = default
    return max(minimum, min(maximum, value))


MAX_FORMAL_MEMORY_RECORDS = _bounded_int_environment(
    "YICHEN_XINGSHI_FORMAL_MAX_WEEKLY_RECORDS",
    100_000,
    10_000,
    250_000,
)
MAX_FORMAL_EXPANDED_RECORDS = 100
MAX_FORMAL_MANIFEST_RUNS = 100
MAX_FORMAL_PROMPT_BYTES = 262_144
MAX_FORMAL_PROMPT_FIXED_BYTES = 32_768
MAX_FORMAL_PROPOSAL_BYTES = 1_048_576
MAX_FORMAL_COMMIT_TEXT_BYTES = 262_144
# Business content columns use PostgreSQL char_length, not UTF-8 byte length.
MAX_FORMAL_BUSINESS_CONTENT_CHARACTERS = 65_536
MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES = 8_192
MAX_FORMAL_COMMIT_OPERATIONS = 128
MAX_FORMAL_COMMIT_TAG_BYTES = 160
MAX_FORMAL_JOURNAL_SOURCE_REFS = 1_024
MAX_FORMAL_EVIDENCE_FRAGMENT_BYTES = 24 * 1024
MAX_FORMAL_PRIMARY_RECORD_BYTES = 8 * 1024 * 1024
MAX_FORMAL_EVIDENCE_BATCH_STORED_BYTES = 48 * 1024
# Stored evidence batches may be larger than one agent tool result.  Keep the
# model-facing pages below the shared 24 KiB inline-delivery ceiling instead of
# allowing the generic transcript layer to discard their middle.
MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES = 20 * 1024
MAX_FORMAL_BATCH_REFS = 32
# The frozen PostgreSQL bundle remains the complete source of truth.  P0 is
# only the bounded model-reading projection of that source.
MAX_FORMAL_MEMORY_P0_PROJECTION_BYTES = 128 * 1024
MAX_FORMAL_MODEL_GROUP_STORED_BYTES = 96 * 1024
MAX_FORMAL_BUNDLE_BYTES = 96 * 1024
MAX_FORMAL_STAGE_BUNDLE_BYTES = 96 * 1024
MAX_FORMAL_CHECKPOINT_BYTES = 64 * 1024
MAX_RELATIONSHIP_CANDIDATE_MANIFEST_BYTES = 1_048_576
MAX_RELATIONSHIP_CANDIDATE_SOURCE_REFS = 32_768
MAX_RELATIONSHIP_CANDIDATE_VISIBLE_SOURCE_REFS = 128
MAX_RELATIONSHIP_CANDIDATE_PAGE_ENTRIES = 128
MAX_RELATIONSHIP_CANDIDATE_PAGE_BYTES = 1_048_576
MAX_RELATIONSHIP_SOURCE_REF_PAGE_REFS = 512
MAX_RELATED_RELATIONSHIP_RECORDS = 32
MAX_FORMAL_TRANSFER_CHUNK_BYTES = 24 * 1024
MAX_FORMAL_TRANSFER_ARTIFACT_BYTES = 512 * 1024 * 1024
MAX_FORMAL_CORPUS_RECORDS = 32_768
MAX_FORMAL_CORPUS_PAGE_RECORDS = 128
MAX_FORMAL_CORPUS_PAGE_BYTES = 8 * 1024 * 1024
MAX_FORMAL_CORPUS_PAGE_RECORD_BYTES = 7 * 1024 * 1024
MAX_FORMAL_WIRE_RESPONSE_BYTES = 49_152
FORMAL_TRANSFER_STAGING_TTL_SECONDS = _bounded_int_environment(
    "YICHEN_XINGSHI_TRANSFER_STAGING_TTL_SECONDS",
    7 * 24 * 60 * 60,
    60 * 60,
    30 * 24 * 60 * 60,
)
P0_TOOL_RATIO_TARGET_MICROS = 50_000
P0_TOOL_RATIO_HARD_LIMIT_MICROS = 100_000
_FORMAL_PROMPT_REVISION = 20
_SHA256_PATTERN = re.compile(r"^[0-9a-f]{64}$")
_IDENTIFIER_PATTERN = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$")
_CANONICAL_MEMORY_ID_PATTERN = re.compile(
    r"^[0-9]{8}-[0-9]{9}[+-][0-9]{4}-[0-9A-HJKMNP-TV-Z]{10}$"
)
_ISO_WEEK_PATTERN = re.compile(r"^([0-9]{4})-W([0-9]{2})$")
_NEUTRAL_FORBIDDEN_WORDS = {
    "always",
    "best",
    "clearly",
    "confirm",
    "disprove",
    "must",
    "never",
    "obviously",
    "prove",
    "refute",
    "right",
    "should",
    "worst",
    "wrong",
}
_NEUTRAL_FORBIDDEN_PHRASES = (
    "必须",
    "应该",
    "总是",
    "从不",
    "永远",
    "显然",
    "当然",
    "正确",
    "错误",
    "最好",
    "最差",
    "证明",
    "反驳",
)


def _require_utf8_text(
    value: str,
    label: str,
    *,
    max_bytes: int,
    allow_empty: bool,
) -> str:
    if (not allow_empty and not value.strip()) or len(
        value.encode("utf-8")
    ) > max_bytes:
        raise ValueError(f"{label} text is invalid")
    return value


def _require_single_sentence_summary(value: str, label: str) -> str:
    _require_utf8_text(value, label, max_bytes=1_024, allow_empty=False)
    trimmed = value.strip()
    if "\r" in trimmed or "\n" in trimmed:
        raise ValueError(f"{label} must be a single sentence")
    terminals = {".", "?", "!", "。", "？", "！"}
    terminal_count = 0
    for index, character in enumerate(trimmed):
        if character not in terminals:
            continue
        terminal_count += 1
        if index != len(trimmed) - 1:
            raise ValueError(f"{label} must be a single sentence")
    if terminal_count > 1:
        raise ValueError(f"{label} must be a single sentence")
    return value


class XingshiFormalTaskKind(StrEnum):
    DAILY_EVENT = "daily_event"
    DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE = (
        "daily_cognition_and_temporary_knowledge"
    )
    DAILY_RELATIONSHIP_AND_ORGANIZATION = (
        "daily_relationship_and_organization"
    )
    WEEKLY_JOURNAL = "weekly_journal"
    MONTHLY_JOURNAL = "monthly_journal"
    YEARLY_JOURNAL = "yearly_journal"
    MONTHLY_BACKUP = "monthly_backup"


class XingshiFormalStepKind(StrEnum):
    PREFLIGHT = "preflight"
    SOURCE_MANIFEST = "source_manifest"
    DAILY_EVENT = "daily_event"
    DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE = (
        "daily_cognition_and_temporary_knowledge"
    )
    DAILY_RELATIONSHIP_AND_ORGANIZATION = (
        "daily_relationship_and_organization"
    )
    WEEKLY_JOURNAL_WRITE = "weekly_journal_write"
    MONTHLY_JOURNAL_WRITE = "monthly_journal_write"
    YEARLY_JOURNAL_WRITE = "yearly_journal_write"
    CONTRIBUTION_COMMIT = "contribution_commit"
    BACKUP = "backup"
    FINALIZE = "finalize"


_DAILY_TASK_KINDS = {
    XingshiFormalTaskKind.DAILY_EVENT,
    XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE,
    XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION,
}
_MANIFEST_SOURCE_TASK_KINDS = {
    XingshiFormalTaskKind.WEEKLY_JOURNAL,
    *_DAILY_TASK_KINDS,
}
XINGSHI_FORMAL_DEFAULT_DESIGN_ID = "builtin_xingshi_formal_current_v1"
XINGSHI_FORMAL_RUNTIME_BINDING_ID = "xingshi_formal_current_runtime_v4"
XINGSHI_FORMAL_DEFAULT_NODE_BINDINGS: dict[str, dict[str, str | None]] = {
    "daily_event_trigger": {
        "executor": "desktop_host",
        "operation": "xingshi.formal.preflight",
        "step_kind": None,
    },
    "daily_event_source_group": {
        "executor": "python_sidecar",
        "operation": "xingshi.formal.source_manifest",
        "step_kind": None,
    },
    "daily_event_write": {
        "executor": "beichen_standard_flow",
        "operation": "xingshi.formal.daily_event",
        "step_kind": XingshiFormalStepKind.DAILY_EVENT.value,
    },
    "daily_cognition_trigger": {
        "executor": "desktop_host",
        "operation": "xingshi.formal.preflight",
        "step_kind": None,
    },
    "daily_cognition_source_group": {
        "executor": "python_sidecar",
        "operation": "xingshi.formal.source_manifest",
        "step_kind": None,
    },
    "daily_cognition_write": {
        "executor": "beichen_standard_flow",
        "operation": "xingshi.formal.daily_cognition_and_temporary_knowledge",
        "step_kind": (
            XingshiFormalStepKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE.value
        ),
    },
    "daily_relationship_trigger": {
        "executor": "desktop_host",
        "operation": "xingshi.formal.preflight",
        "step_kind": None,
    },
    "daily_relationship_source_group": {
        "executor": "python_sidecar",
        "operation": "xingshi.formal.source_manifest",
        "step_kind": None,
    },
    "daily_relationship_write": {
        "executor": "beichen_standard_flow",
        "operation": "xingshi.formal.daily_relationship_and_organization",
        "step_kind": (
            XingshiFormalStepKind.DAILY_RELATIONSHIP_AND_ORGANIZATION.value
        ),
    },
    "weekly_archive_trigger": {
        "executor": "desktop_host",
        "operation": "xingshi.formal.preflight",
        "step_kind": None,
    },
    "weekly_source_group": {
        "executor": "python_sidecar",
        "operation": "xingshi.formal.source_manifest",
        "step_kind": None,
    },
    "weekly_journal_write": {
        "executor": "beichen_standard_flow",
        "operation": "xingshi.formal.weekly_journal_write",
        "step_kind": XingshiFormalStepKind.WEEKLY_JOURNAL_WRITE.value,
    },
    "monthly_journal_trigger": {
        "executor": "desktop_host",
        "operation": "xingshi.formal.preflight",
        "step_kind": None,
    },
    "monthly_journal_write": {
        "executor": "beichen_standard_flow",
        "operation": "xingshi.formal.monthly_journal_write",
        "step_kind": XingshiFormalStepKind.MONTHLY_JOURNAL_WRITE.value,
    },
    "yearly_journal_trigger": {
        "executor": "desktop_host",
        "operation": "xingshi.formal.preflight",
        "step_kind": None,
    },
    "yearly_journal_write": {
        "executor": "beichen_standard_flow",
        "operation": "xingshi.formal.yearly_journal_write",
        "step_kind": XingshiFormalStepKind.YEARLY_JOURNAL_WRITE.value,
    },
    "monthly_backup_trigger": {
        "executor": "desktop_host",
        "operation": "xingshi.formal.preflight",
        "step_kind": None,
    },
    "monthly_backup_execute": {
        "executor": "desktop_host",
        "operation": "xingshi.formal.backup",
        "step_kind": None,
    },
}
XINGSHI_FORMAL_RUNTIME_NODE_IDS = tuple(XINGSHI_FORMAL_DEFAULT_NODE_BINDINGS)
XINGSHI_FORMAL_DEFAULT_TABLE_ENDPOINTS = frozenset(
    {
        "formal_memory_records",
        "event_records",
        "cognition_records",
        "temporary_knowledge_records",
        "relationship_records",
        "social_organizations",
        "social_organization_memberships",
        "weekly_journals",
        "monthly_journals",
        "yearly_journals",
    }
)
XingshiFormalTransferArtifactKind = Literal[
    "prepare_formal_memory_source_bundle",
    "prepare_host_business_bundle",
    "reflection_evidence_bundle",
    "reflection_result",
    "submit_business_source_bundle",
    "formal_output",
    "formal_table_rows",
    "relationship_subjects",
]


class XingshiFormalTransferArtifactRef(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    artifact_ref: str
    artifact_kind: XingshiFormalTransferArtifactKind
    artifact_sha256: str
    total_bytes: int = Field(ge=2, le=MAX_FORMAL_TRANSFER_ARTIFACT_BYTES)
    content_type: Literal["application/json"]

    @field_validator("artifact_sha256")
    @classmethod
    def validate_sha256(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("formal transfer sha256 is invalid")
        return value

    @model_validator(mode="after")
    def validate_ref(self) -> "XingshiFormalTransferArtifactRef":
        expected_ref = (
            f"xingshi-formal-transfer:{self.artifact_kind}:{self.artifact_sha256}"
        )
        if self.artifact_ref != expected_ref:
            raise ValueError("formal transfer ref is invalid")
        return self


class XingshiReflectionEvidenceBatch(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    batch_ref: str = Field(min_length=1, max_length=512)
    record_refs: list[str] = Field(max_length=100_000)
    content: str = Field(max_length=4_194_304)
    batch_sha256: str

    @field_validator("batch_sha256")
    @classmethod
    def validate_batch_sha256(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("reflection evidence batch hash is invalid")
        return value

    @model_validator(mode="after")
    def validate_batch(self) -> "XingshiReflectionEvidenceBatch":
        if (
            len(self.record_refs) != len(set(self.record_refs))
            or any(not item or len(item) > 512 for item in self.record_refs)
        ):
            raise ValueError("reflection evidence batch is invalid")
        return self


class XingshiReflectionEvidenceBundle(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    field_key: Literal["self_reflection_reference"]
    target_revision: int = Field(ge=0)
    window_start: str
    window_end_exclusive: str
    record_count: int = Field(ge=0)
    source_fingerprint_sha256: str
    p0_batch_refs: list[str] = Field(max_length=100_000)
    p0_batches: list[XingshiReflectionEvidenceBatch] = Field(max_length=100_000)
    coverage_complete: Literal[True]
    coverage_sha256: str

    @field_validator("source_fingerprint_sha256", "coverage_sha256")
    @classmethod
    def validate_hash(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("reflection evidence hash is invalid")
        return value

    @field_validator("window_start", "window_end_exclusive")
    @classmethod
    def validate_time(cls, value: str) -> str:
        parsed = datetime.fromisoformat(value)
        if parsed.tzinfo is None:
            raise ValueError("reflection evidence timestamp is invalid")
        return value

    @field_validator("p0_batch_refs")
    @classmethod
    def validate_refs(cls, value: list[str]) -> list[str]:
        if len(value) != len(set(value)) or any(not item or len(item) > 512 for item in value):
            raise ValueError("reflection evidence refs are invalid")
        return value

    @model_validator(mode="after")
    def validate_integrity(self) -> "XingshiReflectionEvidenceBundle":
        record_refs = [
            record_ref
            for batch in self.p0_batches
            for record_ref in batch.record_refs
        ]
        if datetime.fromisoformat(self.window_end_exclusive) <= datetime.fromisoformat(
            self.window_start
        ) or (
            self.p0_batch_refs != [item.batch_ref for item in self.p0_batches]
            or len(record_refs) != len(set(record_refs))
            or self.record_count != len(record_refs)
        ):
            raise ValueError("reflection evidence window is invalid")
        return self


class XingshiReflectionTaskPreviewRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    formal_run_id: str
    formal_step_id: str
    daily_source_manifest_sha256: str
    checked_at: str
    daily_cutoff: str

    @field_validator("formal_run_id", "formal_step_id")
    @classmethod
    def validate_id(cls, value: str) -> str:
        if not _IDENTIFIER_PATTERN.fullmatch(value):
            raise ValueError("reflection identifier is invalid")
        return value

    @field_validator("daily_source_manifest_sha256")
    @classmethod
    def validate_hash(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("reflection hash is invalid")
        return value

    @field_validator("checked_at", "daily_cutoff")
    @classmethod
    def validate_time(cls, value: str) -> str:
        parsed = datetime.fromisoformat(value)
        if parsed.tzinfo is None:
            raise ValueError("reflection timestamp is invalid")
        return value

    @model_validator(mode="after")
    def validate_binding(self) -> "XingshiReflectionTaskPreviewRequest":
        if datetime.fromisoformat(self.daily_cutoff) > datetime.fromisoformat(
            self.checked_at
        ):
            raise ValueError("reflection cutoff is after checked_at")
        return self


class XingshiReflectionTaskPreviewReceipt(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    formal_run_id: str
    formal_step_id: str
    daily_source_manifest_sha256: str
    checked_at: str
    daily_cutoff: str
    target: "XingshiReflectionTargetSnapshot"
    blank: bool
    mature_strictly_over_7d: bool
    already_reviewed: bool
    input_sha256: str
    preview_receipt_sha256: str

    @field_validator("input_sha256", "preview_receipt_sha256")
    @classmethod
    def validate_receipt_hash(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("reflection task preview receipt hash is invalid")
        return value

    @model_validator(mode="after")
    def validate_receipt(self) -> "XingshiReflectionTaskPreviewReceipt":
        if self.blank != (not self.target.content.strip()) or (
            self.blank and self.mature_strictly_over_7d
        ):
            raise ValueError("reflection task preview receipt is invalid")
        return self


class XingshiReflectionTaskContext(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    eligibility: Literal[
        "empty", "not_mature", "already_reviewed", "evidence_unavailable", "due"
    ]
    preview: XingshiReflectionTaskPreviewReceipt
    evidence_available: bool
    evidence_coverage_sha256: str | None = None

    @field_validator("evidence_coverage_sha256")
    @classmethod
    def validate_evidence_hash(cls, value: str | None) -> str | None:
        if value is not None and not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("reflection evidence hash is invalid")
        return value

    @model_validator(mode="after")
    def validate_state(self) -> "XingshiReflectionTaskContext":
        expected = (
            "empty"
            if self.preview.blank
            else "not_mature"
            if not self.preview.mature_strictly_over_7d
            else "already_reviewed"
            if self.preview.already_reviewed
            else "due"
            if self.evidence_available
            else "evidence_unavailable"
        )
        if (
            self.eligibility != expected
            or self.evidence_available != (self.evidence_coverage_sha256 is not None)
            or (self.eligibility != "due" and self.evidence_available)
        ):
            raise ValueError("reflection task context is invalid")
        return self


class XingshiTaskBoundReflectionDraft(BaseModel):
    """A model-authored decision bound by the task tool to frozen host context."""

    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    preview_receipt_sha256: str
    evidence_coverage_sha256: str | None = None
    disposition: Literal[
        "no_change",
        "update_reference",
        "replace_persona_prompt",
        "replace_work_mode_prompt",
    ]
    score: int | None = Field(default=None, ge=1, le=10)
    rationale: str = Field(min_length=1, max_length=16_384)
    thought: str | None = Field(default=None, max_length=16_384)
    reference_content: str | None = Field(default=None, max_length=16_384)
    reference_reason: str | None = Field(default=None, max_length=4_096)
    work_mode_id: int | None = Field(default=None, ge=1, le=65_535)
    replacement_utf8: str | None = Field(default=None, min_length=1, max_length=262_144)

    @field_validator("preview_receipt_sha256", "evidence_coverage_sha256")
    @classmethod
    def validate_binding_hash(cls, value: str | None) -> str | None:
        if value is not None and not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("reflection draft binding hash is invalid")
        return value

    @field_validator("thought")
    @classmethod
    def validate_thought(cls, value: str | None) -> str | None:
        if value is not None and not value.strip():
            raise ValueError("reflection empty thought is forbidden")
        return value

    @model_validator(mode="after")
    def validate_disposition(self) -> "XingshiTaskBoundReflectionDraft":
        has_reference = self.reference_content is not None
        has_reason = self.reference_reason is not None
        has_work_mode = self.work_mode_id is not None
        has_replacement = self.replacement_utf8 is not None
        if self.disposition == "no_change":
            valid = not (has_reference or has_reason or has_work_mode or has_replacement)
        elif self.disposition == "update_reference":
            valid = has_reference and not (has_work_mode or has_replacement)
        elif self.disposition == "replace_persona_prompt":
            valid = has_replacement and not (has_reference or has_reason or has_work_mode)
        else:
            valid = has_work_mode and has_replacement and not (has_reference or has_reason)
        if not valid:
            raise ValueError("reflection draft disposition is invalid")
        return self


class XingshiReflectionTargetRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    formal_run_id: str
    formal_step_id: str
    daily_commit_receipt_sha256: str
    daily_source_manifest_sha256: str
    checked_at: str
    daily_cutoff: str

    @field_validator("formal_run_id", "formal_step_id")
    @classmethod
    def validate_id(cls, value: str) -> str:
        if not _IDENTIFIER_PATTERN.fullmatch(value):
            raise ValueError("reflection identifier is invalid")
        return value

    @field_validator("daily_commit_receipt_sha256", "daily_source_manifest_sha256")
    @classmethod
    def validate_hash(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("reflection hash is invalid")
        return value

    @field_validator("checked_at", "daily_cutoff")
    @classmethod
    def validate_time(cls, value: str) -> str:
        parsed = datetime.fromisoformat(value)
        if parsed.tzinfo is None:
            raise ValueError("reflection timestamp is invalid")
        return value

    @model_validator(mode="after")
    def validate_binding(self) -> "XingshiReflectionTargetRequest":
        if datetime.fromisoformat(self.daily_cutoff) > datetime.fromisoformat(self.checked_at):
            raise ValueError("reflection cutoff is after checked_at")
        return self


class XingshiReflectionTargetSnapshot(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    field_key: Literal["self_reflection_reference"]
    revision: int = Field(ge=0)
    content: str = Field(max_length=16_384)
    modified_at: str | None
    content_sha256: str


class XingshiReflectionTargetReceipt(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    formal_run_id: str
    formal_step_id: str
    daily_commit_receipt_sha256: str
    daily_source_manifest_sha256: str
    checked_at: str
    daily_cutoff: str
    target: XingshiReflectionTargetSnapshot
    blank: bool
    mature_strictly_over_7d: bool
    input_sha256: str
    target_receipt_sha256: str

    @field_validator("input_sha256", "target_receipt_sha256")
    @classmethod
    def validate_receipt_hash(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("reflection target receipt hash is invalid")
        return value

    @model_validator(mode="after")
    def validate_receipt(self) -> "XingshiReflectionTargetReceipt":
        if self.blank != (not self.target.content.strip()) or (
            self.blank and self.mature_strictly_over_7d
        ):
            raise ValueError("reflection target receipt is invalid")
        return self


class XingshiReflectionPrepareRequest(XingshiReflectionTargetRequest):
    model_config = ConfigDict(extra="forbid", frozen=True)

    target_receipt: XingshiReflectionTargetReceipt
    evidence_artifact: XingshiFormalTransferArtifactRef | None = None

    @model_validator(mode="after")
    def validate_prepare_binding(self) -> "XingshiReflectionPrepareRequest":
        request_binding = self.model_dump(
            mode="json", exclude={"target_receipt", "evidence_artifact"}
        )
        receipt_binding = self.target_receipt.model_dump(
            mode="json",
            include=set(request_binding),
        )
        if request_binding != receipt_binding:
            raise ValueError("reflection target receipt binding is invalid")
        if self.evidence_artifact is not None and (
            self.evidence_artifact.artifact_kind != "reflection_evidence_bundle"
        ):
            raise ValueError("reflection evidence artifact kind is invalid")
        return self


class XingshiReflectionEvidenceWindow(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    window_start: str | None
    window_end_exclusive: str | None
    record_count: int | None = Field(default=None, ge=0)
    source_fingerprint_sha256: str | None
    p0_batch_refs: list[str] | None
    coverage_sha256: str | None


class XingshiReflectionPrepareReceipt(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    execution_id: str
    formal_run_id: str
    formal_step_id: str
    daily_commit_receipt_sha256: str
    daily_source_manifest_sha256: str
    checked_at: str
    daily_cutoff: str
    eligibility: Literal[
        "empty", "not_mature", "already_reviewed", "evidence_unavailable", "due"
    ]
    score_allowed: bool
    target: XingshiReflectionTargetSnapshot
    evidence_window: XingshiReflectionEvidenceWindow | None
    review_id: str | None
    input_sha256: str
    receipt_sha256: str

    @field_validator("input_sha256", "receipt_sha256")
    @classmethod
    def validate_receipt_hash(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("reflection prepare receipt hash is invalid")
        return value

    @model_validator(mode="after")
    def validate_receipt(self) -> "XingshiReflectionPrepareReceipt":
        if (
            self.score_allowed != (self.eligibility == "due")
            or (self.score_allowed and self.review_id is None)
            or (not self.score_allowed and self.review_id is not None)
        ):
            raise ValueError("reflection prepare receipt is invalid")
        return self


class XingshiReflectionActiveNoteUpdate(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    expected_revision: int = Field(ge=0)
    content: str = Field(max_length=16_384)
    reason: str | None = Field(default=None, max_length=4_096)


class ImmutablePromptChangeDocumentV1(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    document_kind: Literal["immutable_prompt_change"]
    operation: Literal["replace"]
    target_kind: Literal["persona_prompt", "work_mode_prompt"]
    target_id: str
    expected_prompt_sha256: str
    replacement_utf8: str = Field(min_length=1, max_length=262_144)
    document_sha256: str

    @field_validator("target_id")
    @classmethod
    def validate_id(cls, value: str) -> str:
        if not _IDENTIFIER_PATTERN.fullmatch(value):
            raise ValueError("reflection prompt target id is invalid")
        return value

    @field_validator("expected_prompt_sha256", "document_sha256")
    @classmethod
    def validate_hash(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("reflection prompt hash is invalid")
        return value

class XingshiReflectionResult(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    execution_id: str
    prepare_receipt_sha256: str
    score: int | None = Field(default=None, ge=1, le=10)
    rationale: str = Field(min_length=1, max_length=16_384)
    thought: str | None = Field(default=None, max_length=16_384)
    active_note_update: XingshiReflectionActiveNoteUpdate | None = None
    prompt_change_document: ImmutablePromptChangeDocumentV1 | None = None

    @field_validator("execution_id")
    @classmethod
    def validate_id(cls, value: str) -> str:
        if not _IDENTIFIER_PATTERN.fullmatch(value):
            raise ValueError("reflection execution id is invalid")
        return value

    @field_validator("prepare_receipt_sha256")
    @classmethod
    def validate_hash(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("reflection receipt hash is invalid")
        return value

    @field_validator("thought")
    @classmethod
    def validate_thought(cls, value: str | None) -> str | None:
        if value is not None and not value.strip():
            raise ValueError("reflection empty thought is forbidden")
        return value




class XingshiReflectionDraftSubmitRequest(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    beichen_run_id: str
    prepare_receipt: XingshiReflectionPrepareReceipt
    draft: XingshiTaskBoundReflectionDraft

    @field_validator("beichen_run_id")
    @classmethod
    def validate_run_id(cls, value: str) -> str:
        if not _IDENTIFIER_PATTERN.fullmatch(value):
            raise ValueError("reflection task run identifier is invalid")
        return value








class XingshiFormalTransferChunk(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    _decoded_chunk: bytes = PrivateAttr(default=b"")

    schema_version: Literal[1]
    artifact_kind: XingshiFormalTransferArtifactKind
    artifact_sha256: str
    total_bytes: int = Field(ge=2, le=MAX_FORMAL_TRANSFER_ARTIFACT_BYTES)
    chunk_index: int = Field(ge=0)
    chunk_count: int = Field(ge=1)
    chunk_start_byte: int = Field(ge=0)
    chunk_sha256: str | None = Field(default=None, exclude=True)
    chunk_base64: str = Field(min_length=4, max_length=32_768)

    @field_validator("artifact_sha256")
    @classmethod
    def validate_sha256(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("formal transfer sha256 is invalid")
        return value

    @model_validator(mode="after")
    def validate_layout(self) -> "XingshiFormalTransferChunk":
        expected_count = (
            self.total_bytes + MAX_FORMAL_TRANSFER_CHUNK_BYTES - 1
        ) // MAX_FORMAL_TRANSFER_CHUNK_BYTES
        if (
            self.chunk_count != expected_count
            or self.chunk_index >= self.chunk_count
            or self.chunk_start_byte
            != self.chunk_index * MAX_FORMAL_TRANSFER_CHUNK_BYTES
        ):
            raise ValueError("formal transfer chunk layout is invalid")
        try:
            raw = base64.b64decode(self.chunk_base64, validate=True)
        except (ValueError, binascii.Error):
            raise ValueError("formal transfer chunk encoding is invalid") from None
        expected_bytes = min(
            MAX_FORMAL_TRANSFER_CHUNK_BYTES,
            self.total_bytes - self.chunk_start_byte,
        )
        if len(raw) != expected_bytes:
            raise ValueError("formal transfer chunk size mismatch")
        self._decoded_chunk = raw
        return self

    def decoded_bytes(self) -> bytes:
        return self._decoded_chunk


class XingshiFormalTransferSeal(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    artifact_kind: XingshiFormalTransferArtifactKind
    artifact_sha256: str
    total_bytes: int = Field(ge=2, le=MAX_FORMAL_TRANSFER_ARTIFACT_BYTES)
    chunk_count: int = Field(ge=1)

    @field_validator("artifact_sha256")
    @classmethod
    def validate_sha256(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("formal transfer sha256 is invalid")
        return value

    @model_validator(mode="after")
    def validate_layout(self) -> "XingshiFormalTransferSeal":
        expected_count = (
            self.total_bytes + MAX_FORMAL_TRANSFER_CHUNK_BYTES - 1
        ) // MAX_FORMAL_TRANSFER_CHUNK_BYTES
        if self.chunk_count != expected_count:
            raise ValueError("formal transfer chunk count is invalid")
        return self


class XingshiFormalTransferRead(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    artifact_ref: str
    artifact_kind: XingshiFormalTransferArtifactKind
    artifact_sha256: str
    total_bytes: int = Field(ge=2, le=MAX_FORMAL_TRANSFER_ARTIFACT_BYTES)
    content_type: Literal["application/json"]
    chunk_start_byte: int = Field(ge=0)
    max_chunk_bytes: int = Field(
        ge=1,
        le=MAX_FORMAL_TRANSFER_CHUNK_BYTES,
    )

    @model_validator(mode="after")
    def validate_descriptor(self) -> "XingshiFormalTransferRead":
        XingshiFormalTransferArtifactRef.model_validate(
            {
                "schema_version": self.schema_version,
                "artifact_ref": self.artifact_ref,
                "artifact_kind": self.artifact_kind,
                "artifact_sha256": self.artifact_sha256,
                "total_bytes": self.total_bytes,
                "content_type": self.content_type,
            }
        )
        if self.chunk_start_byte >= self.total_bytes:
            raise ValueError("formal transfer read offset is invalid")
        return self


def formal_binding_snapshot(graph: Any) -> dict[str, Any]:
    if graph is None:
        raise ValueError("xingshi.formal.default_binding_unavailable")
    graph_id = str(getattr(graph, "graph_id", ""))
    graph_hash = str(getattr(graph, "graph_hash", ""))
    binding_version = getattr(graph, "version", 0)
    if (
        not _IDENTIFIER_PATTERN.fullmatch(graph_id)
        or not _SHA256_PATTERN.fullmatch(graph_hash)
        or not isinstance(binding_version, int)
        or isinstance(binding_version, bool)
        or binding_version < 1
        or not _formal_graph_binding_is_exact(graph)
    ):
        raise ValueError("xingshi.formal.default_binding_unavailable")
    prompt_bundle_hash = _sha256_json(
        {
            "profile_id": XINGSHI_FORMAL_BINDING_PROFILE_ID,
            "graph_hash": graph_hash,
            "binding_version": binding_version,
            "prompt_revision": _FORMAL_PROMPT_REVISION,
            "formal_system_prompt_revision": FORMAL_SYSTEM_PROMPT_REVISION,
            "formal_system_prompt_sha256": FORMAL_SYSTEM_PROMPT_SHA256,
            "proposal_contract": XINGSHI_FORMAL_CONTRACT_VERSION,
            "p0_policy_id": XINGSHI_P0_POLICY_ID,
        }
    )
    node_bindings = [
        {
            "node_id": node_id,
            **binding,
            "runtime_ready": bool(getattr(graph, "enabled", False)),
        }
        for node_id, binding in XINGSHI_FORMAL_DEFAULT_NODE_BINDINGS.items()
    ]
    bindings_by_node = {item["node_id"]: item for item in node_bindings}
    snapshot = graph.draft_snapshot
    return {
        "profile_id": XINGSHI_FORMAL_BINDING_PROFILE_ID,
        "graph_id": graph_id,
        "graph_hash": graph_hash,
        "binding_version": binding_version,
        "prompt_bundle_hash": prompt_bundle_hash,
        "formal_system_prompt_revision": FORMAL_SYSTEM_PROMPT_REVISION,
        "formal_system_prompt_sha256": FORMAL_SYSTEM_PROMPT_SHA256,
        "output_contract_version": XINGSHI_FORMAL_OUTPUT_CONTRACT_VERSION,
        "runtime_ready": bool(getattr(graph, "enabled", False)),
        "node_bindings": node_bindings,
        # This is a deliberately narrow rendering projection of the exact
        # published graph validated above. It excludes prompts, executable
        # code, parameters, conditions, caches, tools, and design metadata.
        "display_graph": {
            "title": graph.title,
            "published_at": graph.published_at.isoformat(),
            "nodes": [
                {
                    "node_id": node.node_id,
                    "node_type": node.node_type.value,
                    "title": node.title,
                    "description": node.description,
                    "position": {"x": node.position.x, "y": node.position.y},
                    "size": {"width": node.size.width, "height": node.size.height},
                    "executor": bindings_by_node[node.node_id]["executor"],
                    "operation": bindings_by_node[node.node_id]["operation"],
                    "step_kind": bindings_by_node[node.node_id]["step_kind"],
                    "runtime_ready": bindings_by_node[node.node_id]["runtime_ready"],
                }
                for node in snapshot.nodes
            ],
            "edges": [
                {
                    "edge_id": edge.edge_id,
                    "from_node": edge.from_node,
                    "from_port": edge.from_port,
                    "to_node": edge.to_node,
                    "to_port": edge.to_port,
                    "data_type": edge.data_type.value,
                    "label": edge.label,
                }
                for edge in snapshot.edges
            ],
        },
    }


def _formal_graph_binding_is_exact(graph: Any) -> bool:
    snapshot = getattr(graph, "draft_snapshot", None)
    nodes = getattr(snapshot, "nodes", None)
    edges = getattr(snapshot, "edges", None)
    if not isinstance(nodes, list) or not isinstance(edges, list):
        return False
    if len(nodes) != len(XINGSHI_FORMAL_DEFAULT_NODE_BINDINGS):
        return False
    nodes_by_id = {str(getattr(node, "node_id", "")): node for node in nodes}
    if set(nodes_by_id) != set(XINGSHI_FORMAL_DEFAULT_NODE_BINDINGS):
        return False
    for node_id, binding in XINGSHI_FORMAL_DEFAULT_NODE_BINDINGS.items():
        metadata = getattr(nodes_by_id[node_id], "metadata", None)
        if not isinstance(metadata, dict):
            return False
        if metadata.get("builtin_design") != XINGSHI_FORMAL_DEFAULT_DESIGN_ID:
            return False
        if (
            metadata.get("runtime_executor") != binding["executor"]
            or metadata.get("runtime_operation") != binding["operation"]
            or metadata.get("runtime_step_kind") != binding["step_kind"]
        ):
            return False
    allowed_endpoints = set(nodes_by_id) | {
        f"table:{table_name}" for table_name in XINGSHI_FORMAL_DEFAULT_TABLE_ENDPOINTS
    }
    return all(
        str(getattr(edge, "from_node", "")) in allowed_endpoints
        and str(getattr(edge, "to_node", "")) in allowed_endpoints
        for edge in edges
    )


class XingshiTargetJournalSnapshot(BaseModel):
    """Frozen current value of the journal row targeted by a formal run."""

    model_config = ConfigDict(extra="forbid", frozen=True)

    journal_id: str
    title: str = Field(min_length=1, max_length=262_144)
    content: str = Field(min_length=1, max_length=1_048_576)
    period_start: str
    period_end: str
    last_month_plan_review: str | None = Field(
        default=None,
        max_length=1_048_576,
    )
    new_month_plan: str | None = Field(
        default=None,
        max_length=1_048_576,
    )
    source_refs: list[str] = Field(max_length=MAX_FORMAL_JOURNAL_SOURCE_REFS)
    origin_run_id: str
    revision: int = Field(ge=1)

    @field_validator(
        "journal_id",
        "period_start",
        "period_end",
        "origin_run_id",
    )
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        if not _IDENTIFIER_PATTERN.fullmatch(value):
            raise ValueError("target journal identifier is invalid")
        return value

    @field_validator("source_refs")
    @classmethod
    def validate_source_refs(cls, value: list[str]) -> list[str]:
        _validate_source_refs(
            value,
            allow_empty=True,
            max_refs=MAX_FORMAL_JOURNAL_SOURCE_REFS,
        )
        return value

    @field_validator("last_month_plan_review", "new_month_plan")
    @classmethod
    def validate_optional_plan(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_utf8_text(
            value,
            "target journal plan",
            max_bytes=1_048_576,
            allow_empty=False,
        )


class XingshiTargetJournalBinding(BaseModel):
    """Journal target and revision frozen and bound entirely by the host."""

    model_config = ConfigDict(extra="forbid", frozen=True)

    journal_id: str
    expected_revision: int | None = Field(default=None, ge=1)
    snapshot_sha256: str
    snapshot: XingshiTargetJournalSnapshot | None = None
    absence_proof_sha256: str | None = None

    @field_validator("journal_id")
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        if not _IDENTIFIER_PATTERN.fullmatch(value):
            raise ValueError("target journal identifier is invalid")
        return value

    @field_validator("snapshot_sha256", "absence_proof_sha256")
    @classmethod
    def validate_sha256(cls, value: str | None) -> str | None:
        if value is not None and not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("target journal sha256 is invalid")
        return value

    @model_validator(mode="after")
    def validate_integrity(self) -> "XingshiTargetJournalBinding":
        if self.snapshot is None:
            if (
                self.expected_revision is not None
                or self.absence_proof_sha256 is None
            ):
                raise ValueError("target journal absence binding is invalid")
        elif (
            self.expected_revision != self.snapshot.revision
            or self.journal_id != self.snapshot.journal_id
            or self.absence_proof_sha256 is not None
        ):
            raise ValueError("target journal snapshot binding is invalid")
        return self


def target_journal_binding_sha256(
    binding: XingshiTargetJournalBinding,
) -> str:
    """Hash the exact canonical JSON binding used by prepare, submit, and poll."""

    return _sha256_json(binding.model_dump(mode="json"))




class XingshiFormalSourceSelection(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    start_at: str | None = Field(default=None, min_length=10, max_length=64)
    end_before: str | None = Field(default=None, min_length=10, max_length=64)
    source_ids: list[str] = Field(default_factory=list, max_length=10_000)

    @field_validator("source_ids")
    @classmethod
    def validate_source_ids(cls, value: list[str]) -> list[str]:
        if any(not item or len(item) > 160 for item in value):
            raise ValueError("manual source identifiers are invalid")
        return value

    @model_serializer(mode="wrap")
    def serialize_selection(self, handler: Any) -> dict[str, Any]:
        value = handler(self)
        for field in ("start_at", "end_before"):
            if value.get(field) is None:
                value.pop(field, None)
        return value


def host_business_source_fingerprint_sha256(
    bundle_value: dict[str, Any],
) -> str:
    """Hash stable month/year sources while excluding target-run identity."""

    normalized = dict(bundle_value)
    return _sha256_json(
        {
            key: value
            for key, value in normalized.items()
            if key
            not in {
                "bundle_id",
                "run_id",
                "source_fingerprint_sha256",
                "target_journal_binding",
                "bundle_sha256",
                "formal_memory_source_bundle",
            }
            and not (
                key
                in {
                    "source_weekly_period_keys",
                    "source_monthly_period_keys",
                }
                and not value
            )
        }
    )


def host_business_source_coverage_sha256(
    *,
    schema_version: int = 1,
    task_kind: XingshiFormalTaskKind | str,
    period_key: str,
    source_period_keys: list[str],
    source_weekly_period_keys: list[str],
    source_monthly_period_keys: list[str],
) -> str:
    """Bind a host bundle to the complete, ordered period set it claims."""

    normalized_task_kind = XingshiFormalTaskKind(task_kind)
    if schema_version not in {1, 2} or (
        schema_version == 2 and normalized_task_kind != XingshiFormalTaskKind.YEARLY_JOURNAL
    ):
        raise ValueError("host business source coverage version is invalid")
    if normalized_task_kind == XingshiFormalTaskKind.MONTHLY_JOURNAL:
        valid_shape = (
            len(source_period_keys) <= 6
            and not source_weekly_period_keys
            and not source_monthly_period_keys
        )
    elif normalized_task_kind == XingshiFormalTaskKind.YEARLY_JOURNAL:
        valid_shape = (
            not source_period_keys
            and not source_weekly_period_keys
            and _valid_yearly_source_periods(
                _yearly_source_year_key(period_key, schema_version == 2),
                source_monthly_period_keys,
            )
        )
    else:
        valid_shape = False
    if not valid_shape:
        raise ValueError("host business source coverage is invalid")
    return _sha256_json(
        {
            "schema_version": schema_version,
            "task_kind": normalized_task_kind.value,
            "period_key": period_key,
            "source_period_keys": source_period_keys,
            "source_weekly_period_keys": source_weekly_period_keys,
            "source_monthly_period_keys": source_monthly_period_keys,
        }
    )


class XingshiHostBusinessJournalSnapshot(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    kind: Literal["weekly", "monthly"]
    journal_id: str
    title: str = Field(min_length=1, max_length=262_144)
    content: str = Field(min_length=1, max_length=1_048_576)
    period_start: str
    period_end: str
    last_month_plan_review: str | None = Field(
        default=None,
        max_length=1_048_576,
    )
    new_month_plan: str | None = Field(
        default=None,
        max_length=1_048_576,
    )
    source_refs: list[str] = Field(max_length=MAX_FORMAL_JOURNAL_SOURCE_REFS)
    origin_run_id: str
    revision: int = Field(ge=1)

    @field_validator(
        "journal_id",
        "period_start",
        "period_end",
        "origin_run_id",
    )
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        if not _IDENTIFIER_PATTERN.fullmatch(value):
            raise ValueError("host journal identifier is invalid")
        return value

    @field_validator("source_refs")
    @classmethod
    def validate_source_refs(cls, value: list[str]) -> list[str]:
        _validate_source_refs(
            value,
            allow_empty=True,
            max_refs=MAX_FORMAL_JOURNAL_SOURCE_REFS,
        )
        return value

    @field_validator("last_month_plan_review", "new_month_plan")
    @classmethod
    def validate_optional_plan(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_utf8_text(
            value,
            "host journal plan",
            max_bytes=1_048_576,
            allow_empty=False,
        )

    @model_validator(mode="after")
    def validate_kind_fields(self) -> "XingshiHostBusinessJournalSnapshot":
        if self.kind == "weekly":
            if (
                self.last_month_plan_review is not None
                or self.new_month_plan is not None
            ):
                raise ValueError("weekly host journal plan fields are invalid")
        return self


class XingshiHostCommitReceiptRef(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    commit_id: str
    run_id: str
    step_id: str
    output_sha256: str
    commit_sha256: str

    @field_validator("commit_id", "run_id", "step_id")
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        if not _IDENTIFIER_PATTERN.fullmatch(value):
            raise ValueError("host commit identifier is invalid")
        return value

    @field_validator("output_sha256", "commit_sha256")
    @classmethod
    def validate_sha256(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("host commit sha256 is invalid")
        return value


class XingshiHostRunReceiptRef(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    receipt_id: str
    run_id: str
    task_kind: XingshiFormalTaskKind
    period_key: str
    status: Literal["completed", "completed_noop"]
    result_sha256: str
    completed_at_unix_ms: int = Field(ge=1)

    @field_validator("receipt_id", "run_id", "period_key")
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        if not _IDENTIFIER_PATTERN.fullmatch(value):
            raise ValueError("host run receipt identifier is invalid")
        return value

    @field_validator("result_sha256")
    @classmethod
    def validate_sha256(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("host run receipt sha256 is invalid")
        return value


class XingshiHostBusinessBundleReceipt(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1, 2, 3]
    bundle_id: str
    run_id: str
    workspace_id: str
    task_kind: Literal["monthly_journal", "yearly_journal"]
    period_key: str
    source_fingerprint_sha256: str
    formal_memory_source_fingerprint_sha256: str | None = None
    formal_memory_source_bundle: XingshiFormalMemorySourceBundle | None = None
    source_period_keys: list[str] = Field(max_length=12)
    source_weekly_period_keys: list[str] = Field(
        default_factory=list,
        max_length=54,
    )
    source_monthly_period_keys: list[str] = Field(
        default_factory=list,
        max_length=12,
    )
    coverage_sha256: str
    trigger_run_id: str | None = None
    prior_month_period_key: str | None = None
    prior_month_journal: XingshiHostBusinessJournalSnapshot | None = None
    target_journal_binding: XingshiTargetJournalBinding
    journals: list[XingshiHostBusinessJournalSnapshot] = Field(max_length=10_000)
    commit_receipts: list[XingshiHostCommitReceiptRef] = Field(max_length=100_000)
    run_receipts: list[XingshiHostRunReceiptRef] = Field(max_length=100_000)
    bundle_sha256: str
    source_selection: XingshiFormalSourceSelection | None = None

    @model_serializer(mode="wrap")
    def serialize_bundle(self, handler: Any) -> dict[str, Any]:
        value = handler(self)
        if self.source_selection is None:
            value.pop("source_selection", None)
        if self.formal_memory_source_fingerprint_sha256 is None:
            value.pop("formal_memory_source_fingerprint_sha256", None)
        if self.formal_memory_source_bundle is None:
            value.pop("formal_memory_source_bundle", None)
        return value

    @field_validator(
        "bundle_id",
        "run_id",
        "workspace_id",
        "period_key",
        "trigger_run_id",
        "prior_month_period_key",
    )
    @classmethod
    def validate_identifier(cls, value: str | None) -> str | None:
        if value is not None and not _IDENTIFIER_PATTERN.fullmatch(value):
            raise ValueError("host business identifier is invalid")
        return value

    @field_validator(
        "bundle_sha256",
        "source_fingerprint_sha256",
        "formal_memory_source_fingerprint_sha256",
        "coverage_sha256",
    )
    @classmethod
    def validate_sha256(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("host business sha256 is invalid")
        return value

    @model_validator(mode="after")
    def validate_integrity(self) -> "XingshiHostBusinessBundleReceipt":
        if self.schema_version == 3 and self.task_kind != "yearly_journal":
            raise ValueError("current-year source version is yearly-only")
        _validate_target_journal_binding(
            self.target_journal_binding,
            workspace_id=self.workspace_id,
            task_kind=XingshiFormalTaskKind(self.task_kind),
            period_key=self.period_key,
        )
        if self.schema_version == 1:
            if (
                self.formal_memory_source_fingerprint_sha256 is not None
                or self.formal_memory_source_bundle is not None
            ):
                raise ValueError("legacy host business memory source is invalid")
        else:
            memory_bundle = self.formal_memory_source_bundle
            if (
                memory_bundle is None
                or self.formal_memory_source_fingerprint_sha256
                != memory_bundle.source_fingerprint_sha256
                or memory_bundle.run_id != self.run_id
                or memory_bundle.workspace_id != self.workspace_id
                or memory_bundle.task_kind != self.task_kind
                or memory_bundle.period_key != self.period_key
                or memory_bundle.target_journal_binding
                != self.target_journal_binding
                or memory_bundle.schema_version != (4 if self.schema_version == 3 else 3)
            ):
                raise ValueError("host business memory source is invalid")
        if self.source_period_keys != sorted(set(self.source_period_keys)):
            raise ValueError("host business periods must be unique and sorted")
        if self.source_weekly_period_keys != sorted(
            set(self.source_weekly_period_keys)
        ) or self.source_monthly_period_keys != sorted(
            set(self.source_monthly_period_keys)
        ):
            raise ValueError("host business source periods must be sorted")
        expected_coverage_sha256 = host_business_source_coverage_sha256(
            schema_version=2 if self.schema_version == 3 else 1,
            task_kind=self.task_kind,
            period_key=self.period_key,
            source_period_keys=self.source_period_keys,
            source_weekly_period_keys=self.source_weekly_period_keys,
            source_monthly_period_keys=self.source_monthly_period_keys,
        )
        if self.coverage_sha256 != expected_coverage_sha256:
            raise ValueError("host business source coverage is invalid")
        if self.journals != sorted(
            self.journals,
            key=lambda item: (item.kind, item.period_start, item.journal_id),
        ):
            raise ValueError("host business journals must be stably sorted")
        if self.commit_receipts != sorted(
            self.commit_receipts,
            key=lambda item: item.commit_id,
        ):
            raise ValueError("host commit receipts must be stably sorted")
        if self.run_receipts != sorted(
            self.run_receipts,
            key=lambda item: item.run_id,
        ):
            raise ValueError("host run receipts must be stably sorted")
        if len({item.journal_id for item in self.journals}) != len(self.journals):
            raise ValueError("host business journals contain duplicates")
        if len({item.commit_id for item in self.commit_receipts}) != len(
            self.commit_receipts
        ):
            raise ValueError("host commit receipts contain duplicates")
        if len({item.run_id for item in self.run_receipts}) != len(self.run_receipts):
            raise ValueError("host run receipts contain duplicates")
        if self.task_kind == "monthly_journal":
            if (
                len(self.source_period_keys) > 6
                or self.source_weekly_period_keys
                or self.source_monthly_period_keys
                or self.trigger_run_id is not None
                or any(item.kind != "weekly" for item in self.journals)
                or (
                    self.prior_month_journal is not None
                    and self.prior_month_period_key is None
                )
            ):
                raise ValueError("monthly host business bundle is invalid")
            expected_sources = {
                ("weekly_journal", period) for period in self.source_period_keys
            }
            prior_source = (
                {("monthly_journal", self.prior_month_period_key)}
                if self.prior_month_period_key is not None
                else set()
            )
        else:
            monthly_source_valid = (
                not self.source_period_keys
                and not self.source_weekly_period_keys
                and _valid_yearly_source_periods(
                    _yearly_source_year_key(self.period_key, self.schema_version == 3),
                    self.source_monthly_period_keys,
                )
                and {item.kind for item in self.journals} <= {"monthly"}
                and {
                    (item.task_kind.value, item.period_key)
                    for item in self.run_receipts
                }
                == {
                    ("monthly_journal", period)
                    for period in self.source_monthly_period_keys
                }
            )
            if (
                not monthly_source_valid
                or self.trigger_run_id is not None
                or self.prior_month_period_key is not None
                or self.prior_month_journal is not None
            ):
                raise ValueError("yearly host business bundle is invalid")
            expected_sources = {
                ("monthly_journal", period)
                for period in self.source_monthly_period_keys
            }
            prior_source = set()
        receipt_sources = {
            (item.task_kind.value, item.period_key) for item in self.run_receipts
        }
        all_receipt_sources = expected_sources | prior_source
        if receipt_sources != all_receipt_sources or len(self.run_receipts) != len(
            all_receipt_sources
        ):
            raise ValueError("host business source receipt coverage is invalid")
        receipt_by_run_id = {item.run_id: item for item in self.run_receipts}
        source_run_ids = set(receipt_by_run_id)
        if any(item.run_id not in source_run_ids for item in self.commit_receipts):
            raise ValueError("host commit receipt source is invalid")
        primary_journal_origins = {item.origin_run_id for item in self.journals}
        if not primary_journal_origins <= source_run_ids:
            raise ValueError("host journal source is invalid")
        for receipt in self.run_receipts:
            is_prior = (
                self.prior_month_period_key is not None
                and receipt.task_kind == XingshiFormalTaskKind.MONTHLY_JOURNAL
                and receipt.period_key == self.prior_month_period_key
            )
            matching_journals = (
                [
                    self.prior_month_journal
                    if self.prior_month_journal is not None
                    and self.prior_month_journal.origin_run_id == receipt.run_id
                    else None
                ]
                if is_prior
                else [
                    item
                    for item in self.journals
                    if item.origin_run_id == receipt.run_id
                ]
            )
            matching_journals = [item for item in matching_journals if item is not None]
            expected_journal_kind = (
                "weekly"
                if receipt.task_kind == XingshiFormalTaskKind.WEEKLY_JOURNAL
                else "monthly"
            )
            if (
                any(item.kind != expected_journal_kind for item in matching_journals)
                or (receipt.status == "completed" and len(matching_journals) != 1)
                or (receipt.status == "completed_noop" and matching_journals)
            ):
                raise ValueError("host business source journal coverage is invalid")
        expected_id = "xbundle_" + _sha256_parts(
            self.run_id,
            self.period_key,
            self.bundle_sha256,
        )
        if self.bundle_id != expected_id:
            raise ValueError("host business bundle id mismatch")
        return self


def formal_memory_source_fingerprint_sha256(bundle_value: dict[str, Any]) -> str:
    """Hash the complete frozen formal-memory source, excluding run/CAS identity."""

    return _sha256_json(
        {
            key: value
            for key, value in bundle_value.items()
            if key
            not in {
                "bundle_id",
                "run_id",
                "source_fingerprint_sha256",
                "target_journal_binding",
                "bundle_sha256",
            }
        }
    )


class XingshiFormalMemoryPathZone(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    ingress_domain: str
    stable_endpoint: str
    activity_scope: str

    @model_validator(mode="after")
    def validate_text(self) -> "XingshiFormalMemoryPathZone":
        for value in (
            self.ingress_domain,
            self.stable_endpoint,
            self.activity_scope,
        ):
            _require_utf8_text(
                value,
                "formal-memory path",
                max_bytes=1_024,
                allow_empty=False,
            )
        return self


class XingshiFormalMemorySourceIdentityZone(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    actor: dict[str, Any]
    source: dict[str, Any]
    identity_snapshot: Any


class XingshiFormalMemoryStatusZone(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    state: Literal["complete", "partial", "conflict", "damaged"]
    objective_report: dict[str, Any] | None

    @model_validator(mode="after")
    def validate_report(self) -> "XingshiFormalMemoryStatusZone":
        if (self.state == "complete") != (self.objective_report is None):
            raise ValueError("formal-memory objective report is invalid")
        return self


class XingshiFormalMemoryZones(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    zone_schema_version: Literal[1]
    canonical_memory_id: str
    path: XingshiFormalMemoryPathZone
    memory_type: str
    source_identity: XingshiFormalMemorySourceIdentityZone
    body_parts: list[dict[str, Any]] = Field(min_length=1)
    relations: list[dict[str, Any]]
    memory_status: XingshiFormalMemoryStatusZone

    @field_validator("canonical_memory_id")
    @classmethod
    def validate_memory_id(cls, value: str) -> str:
        if not _CANONICAL_MEMORY_ID_PATTERN.fullmatch(value):
            raise ValueError("formal-memory canonical identity is invalid")
        return value

    @field_validator("memory_type")
    @classmethod
    def validate_memory_type(cls, value: str) -> str:
        _require_utf8_text(
            value,
            "formal-memory type",
            max_bytes=1_024,
            allow_empty=False,
        )
        if value.count(".") != 1 or any(not part for part in value.split(".")):
            raise ValueError("formal-memory type is invalid")
        return value


class XingshiFormalMemoryOrganizerInput(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    input_schema_version: Literal[1]
    input_revision: int = Field(ge=1)
    canonical_memory_id: str
    origin_m01_seq: int = Field(ge=1)
    information_id: str = Field(min_length=1, max_length=512)
    final_hash: str
    journal_content_hash: str
    final_standard_information: dict[str, Any]
    zones: XingshiFormalMemoryZones
    renderer_version: str = Field(min_length=1, max_length=512)
    projection_version: str = Field(min_length=1, max_length=512)
    input_sha256: str

    @field_validator("canonical_memory_id")
    @classmethod
    def validate_memory_id(cls, value: str) -> str:
        if not _CANONICAL_MEMORY_ID_PATTERN.fullmatch(value):
            raise ValueError("formal-memory canonical identity is invalid")
        return value

    @field_validator("final_hash", "journal_content_hash", "input_sha256")
    @classmethod
    def validate_hash(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("formal-memory organizer hash is invalid")
        return value

    @model_validator(mode="after")
    def validate_integrity(self) -> "XingshiFormalMemoryOrganizerInput":
        final_path = self.final_standard_information.get("path")
        final_actor = self.final_standard_information.get("actor")
        if (
            self.zones.canonical_memory_id != self.canonical_memory_id
            or self.final_standard_information.get("schema_name")
            != "beichen.final_standard_information"
            or self.final_standard_information.get("content")
            != self.zones.body_parts
            or not isinstance(final_path, dict)
            or final_path != self.zones.path.model_dump(mode="json")
            or not isinstance(final_actor, dict)
            or final_actor
            != self.zones.source_identity.actor
        ):
            raise ValueError("formal-memory organizer input is invalid")
        return self


class XingshiFormalOrganizerInputManifestMember(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    organizer_input_seq: int = Field(ge=1)
    canonical_memory_id: str
    memory_revision: int = Field(ge=1)
    origin_kind: Literal[
        "initial",
        "human_revision",
        "recovery",
        "error_replacement",
    ]
    origin_m01_seq: int | None = Field(default=None, ge=1)
    organizer_input_sha256: str
    organizer_input: XingshiFormalMemoryOrganizerInput
    member_sha256: str

    @field_validator("canonical_memory_id")
    @classmethod
    def validate_memory_id(cls, value: str) -> str:
        if not _CANONICAL_MEMORY_ID_PATTERN.fullmatch(value):
            _require_identifier(value, "formal-memory manifest member")
        return value

    @field_validator("organizer_input_sha256", "member_sha256")
    @classmethod
    def validate_hash(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("formal-memory manifest hash is invalid")
        return value

    @model_validator(mode="after")
    def validate_integrity(self) -> "XingshiFormalOrganizerInputManifestMember":
        if (
            (self.origin_kind == "initial") != (self.origin_m01_seq is not None)
            or self.organizer_input.canonical_memory_id != self.canonical_memory_id
            or self.organizer_input.input_sha256 != self.organizer_input_sha256
        ):
            raise ValueError("formal-memory manifest member is invalid")
        return self


class XingshiFormalOrganizerInputManifest(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    m01_cutoff_seq: int = Field(ge=0)
    organizer_input_cutoff_seq: int = Field(ge=0)
    selection_rule_version: Literal[1]
    members: list[XingshiFormalOrganizerInputManifestMember] = Field(
        max_length=100_000
    )
    manifest_sha256: str

    @field_validator("manifest_sha256")
    @classmethod
    def validate_hash(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("formal-memory manifest hash is invalid")
        return value

    @model_validator(mode="after")
    def validate_integrity(self) -> "XingshiFormalOrganizerInputManifest":
        sequences = [member.organizer_input_seq for member in self.members]
        if sequences != sorted(set(sequences)):
            raise ValueError("formal-memory manifest members must be ordered")
        if any(
            member.organizer_input_seq > self.organizer_input_cutoff_seq
            or (
                member.origin_m01_seq is not None
                and member.origin_m01_seq > self.m01_cutoff_seq
            )
            for member in self.members
        ):
            raise ValueError("formal-memory manifest cutoff is invalid")
        return self


class XingshiFormalMemorySourceBundle(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[3, 4]
    bundle_id: str
    run_id: str
    workspace_id: str
    task_kind: Literal[
        "weekly_journal",
        "monthly_journal",
        "yearly_journal",
        "daily_event",
        "daily_cognition_and_temporary_knowledge",
        "daily_relationship_and_organization",
    ]
    period_key: str
    timezone_name: str
    window_start_unix_ms: int = Field(ge=1)
    window_end_exclusive_unix_ms: int = Field(ge=1)
    source_fingerprint_sha256: str
    target_journal_binding: XingshiTargetJournalBinding
    organizer_input_manifest: XingshiFormalOrganizerInputManifest
    bundle_sha256: str
    source_selection: XingshiFormalSourceSelection | None = None

    @model_serializer(mode="wrap")
    def serialize_bundle(self, handler: Any) -> dict[str, Any]:
        value = handler(self)
        if self.source_selection is None:
            value.pop("source_selection", None)
        return value

    @field_validator("bundle_id", "run_id", "workspace_id")
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        _require_identifier(value, "daily source bundle")
        return value

    @field_validator("source_fingerprint_sha256", "bundle_sha256")
    @classmethod
    def validate_hash(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("daily source bundle hash is invalid")
        return value

    @model_validator(mode="after")
    def validate_integrity(self) -> "XingshiFormalMemorySourceBundle":
        task_kind = XingshiFormalTaskKind(self.task_kind)
        if self.schema_version == 4 and task_kind != XingshiFormalTaskKind.YEARLY_JOURNAL:
            raise ValueError("current-year memory version is yearly-only")
        _validate_period_key(task_kind, self.period_key)
        expected_start, expected_end = _formal_period_window_for_timezone(
            task_kind,
            self.period_key,
            self.timezone_name,
            yearly_target_year=self.schema_version == 4,
        )
        if (
            self.window_start_unix_ms != expected_start
            or self.window_end_exclusive_unix_ms != expected_end
        ):
            raise ValueError("daily source window does not match its timezone")
        _validate_target_journal_binding(
            self.target_journal_binding,
            workspace_id=self.workspace_id,
            task_kind=task_kind,
            period_key=self.period_key,
        )
        expected_bundle_id = "xmbundle_" + _sha256_parts(
            self.run_id,
            self.period_key,
            self.bundle_sha256,
        )
        if self.bundle_id != expected_bundle_id:
            raise ValueError("daily source bundle id mismatch")
        return self


class XingshiFormalPrepareMemoryBundle(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    bundle_id: str
    bundle_sha256: str
    frozen_bundle: XingshiFormalMemorySourceBundle

    @model_validator(mode="after")
    def validate_binding(self) -> "XingshiFormalPrepareMemoryBundle":
        if (
            self.bundle_id != self.frozen_bundle.bundle_id
            or self.bundle_sha256 != self.frozen_bundle.bundle_sha256
        ):
            raise ValueError("formal-memory source wrapper mismatch")
        return self


XingshiHostBusinessBundleReceipt.model_rebuild()


class XingshiFormalPrepareHostBundle(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    bundle_id: str
    bundle_sha256: str
    frozen_bundle: XingshiHostBusinessBundleReceipt

    @model_validator(mode="after")
    def validate_binding(self) -> "XingshiFormalPrepareHostBundle":
        if (
            self.bundle_id != self.frozen_bundle.bundle_id
            or self.bundle_sha256 != self.frozen_bundle.bundle_sha256
        ):
            raise ValueError("formal host business wrapper mismatch")
        return self




class XingshiFormalPreparePayload(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    run_id: str
    workspace_id: str
    task_kind: XingshiFormalTaskKind
    period_key: str
    generation: int | None = Field(default=None, ge=1)
    supersedes_run_id: str | None = None
    supersession_kind: (
        Literal[
            "cancelled_rerun",
            "late_amendment",
            "manual_rerun",
        ]
        | None
    ) = None
    source_fingerprint_sha256: str | None = None
    timezone_name: str
    window_start_unix_ms: int = Field(ge=1)
    window_end_exclusive_unix_ms: int = Field(ge=1)
    graph_id: str
    graph_hash: str
    binding_version: int = Field(ge=1)
    prompt_bundle_hash: str
    output_contract_version: int = Field(ge=1)
    route: dict[str, Any]
    target_journal_binding: XingshiTargetJournalBinding
    host_business_bundle: XingshiFormalPrepareHostBundle | None = None
    formal_memory_source_bundle: XingshiFormalPrepareMemoryBundle | None = None

    @field_validator(
        "run_id",
        "workspace_id",
        "graph_id",
        "supersedes_run_id",
    )
    @classmethod
    def validate_identifier(cls, value: str | None) -> str | None:
        if value is None:
            return None
        if not _IDENTIFIER_PATTERN.fullmatch(value):
            raise ValueError("formal identifier is invalid")
        return value

    @field_validator("timezone_name")
    @classmethod
    def validate_timezone_name(cls, value: str) -> str:
        if (
            not value
            or len(value) > 128
            or not re.fullmatch(r"[A-Za-z0-9_+\-/]+", value)
        ):
            raise ValueError("formal timezone name is invalid")
        try:
            ZoneInfo(value)
        except (KeyError, ValueError) as exc:
            raise ValueError("formal timezone name is invalid") from exc
        return value

    @field_validator(
        "graph_hash",
        "prompt_bundle_hash",
        "source_fingerprint_sha256",
    )
    @classmethod
    def validate_sha256(cls, value: str | None) -> str | None:
        if value is None:
            return None
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("formal sha256 is invalid")
        return value

    @field_validator("route")
    @classmethod
    def validate_route(cls, value: dict[str, Any]) -> dict[str, Any]:
        if set(value) != {"channel_id", "model_id", "generation"}:
            raise ValueError("formal frozen route is invalid")
        if (
            not _IDENTIFIER_PATTERN.fullmatch(str(value.get("channel_id") or ""))
            or not _IDENTIFIER_PATTERN.fullmatch(str(value.get("model_id") or ""))
            or not isinstance(value.get("generation"), int)
            or isinstance(value.get("generation"), bool)
            or int(value["generation"]) < 1
        ):
            raise ValueError("formal frozen route is invalid")
        return value

    @model_validator(mode="after")
    def validate_window(self) -> "XingshiFormalPreparePayload":
        if self.window_end_exclusive_unix_ms <= self.window_start_unix_ms:
            raise ValueError("formal prepare window is invalid")
        _validate_period_key(self.task_kind, self.period_key)
        _validate_target_journal_binding(
            self.target_journal_binding,
            workspace_id=self.workspace_id,
            task_kind=self.task_kind,
            period_key=self.period_key,
        )
        if self.task_kind in _MANIFEST_SOURCE_TASK_KINDS:
            wrapper = self.formal_memory_source_bundle
            if (
                wrapper is None
                or self.host_business_bundle is not None
                or self.generation is None
                or self.source_fingerprint_sha256 is None
                or wrapper.frozen_bundle.run_id != self.run_id
                or wrapper.frozen_bundle.workspace_id != self.workspace_id
                or wrapper.frozen_bundle.task_kind != self.task_kind.value
                or wrapper.frozen_bundle.period_key != self.period_key
                or wrapper.frozen_bundle.timezone_name != self.timezone_name
                or wrapper.frozen_bundle.window_start_unix_ms
                != self.window_start_unix_ms
                or wrapper.frozen_bundle.window_end_exclusive_unix_ms
                != self.window_end_exclusive_unix_ms
                or wrapper.frozen_bundle.target_journal_binding
                != self.target_journal_binding
                or wrapper.frozen_bundle.source_fingerprint_sha256
                != self.source_fingerprint_sha256
            ):
                raise ValueError("formal-memory source binding mismatch")
            if self.supersedes_run_id is None:
                if self.supersession_kind is not None or self.generation != 1:
                    raise ValueError("formal source generation binding is invalid")
            elif (
                self.supersedes_run_id == self.run_id
                or self.supersession_kind is None
                or self.generation < 2
            ):
                raise ValueError("formal supersession binding is invalid")
        elif self.task_kind in {
            XingshiFormalTaskKind.MONTHLY_JOURNAL,
            XingshiFormalTaskKind.YEARLY_JOURNAL,
        }:
            wrapper = self.host_business_bundle
            if (
                wrapper is None
                or self.formal_memory_source_bundle is not None
                or self.generation is None
                or self.source_fingerprint_sha256 is None
                or wrapper.frozen_bundle.run_id != self.run_id
                or wrapper.frozen_bundle.workspace_id != self.workspace_id
                or wrapper.frozen_bundle.task_kind != self.task_kind.value
                or wrapper.frozen_bundle.period_key != self.period_key
                or wrapper.frozen_bundle.target_journal_binding
                != self.target_journal_binding
                or wrapper.frozen_bundle.source_fingerprint_sha256
                != self.source_fingerprint_sha256
            ):
                raise ValueError("formal host business binding mismatch")
            if self.task_kind == XingshiFormalTaskKind.YEARLY_JOURNAL:
                bundle = wrapper.frozen_bundle
                expected = _formal_period_window_for_timezone(self.task_kind, self.period_key,
                    self.timezone_name, yearly_target_year=bundle.schema_version == 3)
                memory = bundle.formal_memory_source_bundle
                if (self.window_start_unix_ms, self.window_end_exclusive_unix_ms) != expected or (
                    memory is not None and (
                        memory.timezone_name != self.timezone_name
                        or memory.window_start_unix_ms != self.window_start_unix_ms
                        or memory.window_end_exclusive_unix_ms != self.window_end_exclusive_unix_ms
                    )
                ):
                    raise ValueError("formal yearly prepare source window mismatch")
            if self.supersedes_run_id is None:
                if self.supersession_kind is not None or self.generation != 1:
                    raise ValueError("formal source generation binding is invalid")
            elif (
                self.supersedes_run_id == self.run_id
                or self.supersession_kind is None
                or self.generation < 2
            ):
                raise ValueError("formal supersession binding is invalid")
        else:
            raise ValueError("monthly backup does not require model preparation")
        return self




class XingshiRelatedCognitionSnapshot(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    cognition_id: str
    content: str = Field(min_length=1, max_length=262_144)
    notes: str | None = Field(default=None, max_length=262_144)
    score: int | None = Field(default=None, ge=1, le=100)
    tags: list[str] | None = Field(default=None, max_length=32)
    revision: int = Field(ge=1)

    @field_validator("cognition_id")
    @classmethod
    def validate_cognition_id(cls, value: str) -> str:
        if not _IDENTIFIER_PATTERN.fullmatch(value):
            raise ValueError("related cognition id is invalid")
        return value

    @field_validator("tags")
    @classmethod
    def validate_tags(cls, value: list[str] | None) -> list[str] | None:
        if value is None:
            return None
        _validate_query_terms(value, require_neutral=False)
        return value










































class XingshiChannelIdentitySelector(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    key: str
    value: str = Field(min_length=1, max_length=2_048)

    @field_validator("key")
    @classmethod
    def validate_key(cls, value: str) -> str:
        _require_identifier(value, "person relationship channel identity")
        return value

    @field_validator("value")
    @classmethod
    def validate_value(cls, value: str) -> str:
        return _require_utf8_text(
            value,
            "person relationship channel identity",
            max_bytes=2_048,
            allow_empty=False,
        )




class XingshiFormalSubmitPayload(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    run_id: str
    job_id: str
    step_id: str
    attempt: int = Field(ge=1, le=100)
    continuation_source_beichen_run_id: str | None = Field(
        default=None,
        pattern=r"^run_[0-9a-f]{32}$",
    )
    workspace_id: str
    actor_id: str
    task_kind: XingshiFormalTaskKind
    period_key: str
    timezone_name: str
    window_start_unix_ms: int = Field(ge=1)
    window_end_exclusive_unix_ms: int = Field(ge=1)
    generation: int = Field(default=1, ge=1)
    supersedes_run_id: str | None = None
    supersession_kind: (
        Literal[
            "cancelled_rerun",
            "late_amendment",
            "manual_rerun",
        ]
        | None
    ) = None
    source_fingerprint_sha256: str
    target_journal_binding: XingshiTargetJournalBinding
    step_kind: XingshiFormalStepKind
    graph_hash: str
    binding_version: int = Field(ge=1)
    prompt_bundle_hash: str
    output_contract_version: Literal["xingshi.proposal.v1"]
    source_manifest_sha256: str
    p0_policy_id: Literal["xingshi.p0.restricted_reading.v1"]
    p0_receipt_sha256: str
    source_manifest_ref: str | None = None
    source_batch_refs: list[str] = Field(
        default_factory=list,
        max_length=MAX_FORMAL_BATCH_REFS,
    )
    business_source_bundle: XingshiHostBusinessBundleReceipt | None = None
    formal_table_rows: dict[str, Any] | None = None
    relationship_subjects: dict[str, Any] | None = None
    reflection_task_context: XingshiReflectionTaskContext | None = None
    reflection_evidence_bundle: XingshiReflectionEvidenceBundle | None = None
    channel_id: str
    model_id: str
    route_generation: int = Field(ge=1)

    @field_validator("formal_table_rows", "relationship_subjects")
    @classmethod
    def validate_target_artifact_size(cls, value: dict[str, Any] | None) -> dict[str, Any] | None:
        if value is not None and len(_canonical_json(value).encode("utf-8")) > MAX_FORMAL_TRANSFER_ARTIFACT_BYTES:
            raise ValueError("formal target artifact size is invalid")
        return value

    @field_validator(
        "run_id",
        "job_id",
        "step_id",
        "workspace_id",
        "actor_id",
        "period_key",
        "supersedes_run_id",
        "channel_id",
        "model_id",
    )
    @classmethod
    def validate_identifier(cls, value: str | None) -> str | None:
        if value is None:
            return None
        if not _IDENTIFIER_PATTERN.fullmatch(value):
            raise ValueError("formal identifier is invalid")
        return value

    @field_validator("timezone_name")
    @classmethod
    def validate_timezone_name(cls, value: str) -> str:
        if (
            not value
            or len(value) > 128
            or not re.fullmatch(r"[A-Za-z0-9_+\-/]+", value)
        ):
            raise ValueError("formal timezone name is invalid")
        try:
            ZoneInfo(value)
        except (KeyError, ValueError) as exc:
            raise ValueError("formal timezone name is invalid") from exc
        return value

    @field_validator(
        "graph_hash",
        "prompt_bundle_hash",
        "source_manifest_sha256",
        "p0_receipt_sha256",
        "source_fingerprint_sha256",
    )
    @classmethod
    def validate_sha256(cls, value: str | None) -> str | None:
        if value is None:
            return None
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("formal sha256 is invalid")
        return value

    @field_validator(
        "source_batch_refs",
    )
    @classmethod
    def validate_unique_values(cls, value: list[str]) -> list[str]:
        if len(value) != len(set(value)):
            raise ValueError("formal reference list contains duplicates")
        if any(not item.strip() or len(item) > 512 for item in value):
            raise ValueError("formal reference is invalid")
        return value

    @model_validator(mode="after")
    def validate_sources(self) -> "XingshiFormalSubmitPayload":
        _validate_period_key(self.task_kind, self.period_key)
        expected_start, expected_end = _formal_period_window_for_timezone(
            self.task_kind,
            self.period_key,
            self.timezone_name,
            yearly_target_year=(self.business_source_bundle is not None
                and self.business_source_bundle.schema_version == 3),
        )
        if (
            self.window_end_exclusive_unix_ms <= self.window_start_unix_ms
            or self.window_start_unix_ms != expected_start
            or self.window_end_exclusive_unix_ms != expected_end
        ):
            raise ValueError("formal submit window does not match its timezone")
        if self.supersedes_run_id is None:
            if self.supersession_kind is not None or self.generation != 1:
                raise ValueError("formal source generation binding is invalid")
        elif (
            self.supersedes_run_id == self.run_id
            or self.supersession_kind is None
            or self.generation < 2
        ):
            raise ValueError("formal supersession binding is invalid")
        _validate_target_journal_binding(
            self.target_journal_binding,
            workspace_id=self.workspace_id,
            task_kind=self.task_kind,
            period_key=self.period_key,
        )
        expected_task = {
            XingshiFormalStepKind.DAILY_EVENT: XingshiFormalTaskKind.DAILY_EVENT,
            XingshiFormalStepKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE: (
                XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE
            ),
            XingshiFormalStepKind.DAILY_RELATIONSHIP_AND_ORGANIZATION: (
                XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION
            ),
            XingshiFormalStepKind.WEEKLY_JOURNAL_WRITE: (
                XingshiFormalTaskKind.WEEKLY_JOURNAL
            ),
            XingshiFormalStepKind.MONTHLY_JOURNAL_WRITE: (
                XingshiFormalTaskKind.MONTHLY_JOURNAL
            ),
            XingshiFormalStepKind.YEARLY_JOURNAL_WRITE: (
                XingshiFormalTaskKind.YEARLY_JOURNAL
            ),
        }.get(self.step_kind)
        if expected_task is None or self.task_kind != expected_task:
            raise ValueError("formal model step task binding is invalid")

        uses_manifest_source = self.task_kind in _MANIFEST_SOURCE_TASK_KINDS
        if uses_manifest_source:
            if (
                self.source_manifest_ref is None
                or not self.source_manifest_ref.startswith(
                    "xingshi-formal-manifest:"
                )
                or self.business_source_bundle is not None
            ):
                raise ValueError(
                    "manifest submit requires only prepared frozen evidence"
                )
        elif (
            self.source_manifest_ref is not None
            or self.business_source_bundle is None
        ):
            raise ValueError(
                "journal submit requires only a frozen business source bundle"
            )
        if self.business_source_bundle is not None and (
            self.business_source_bundle.run_id != self.run_id
            or self.business_source_bundle.workspace_id != self.workspace_id
            or self.business_source_bundle.task_kind != self.task_kind.value
            or self.business_source_bundle.period_key != self.period_key
            or self.business_source_bundle.source_fingerprint_sha256
            != self.source_fingerprint_sha256
            or self.business_source_bundle.target_journal_binding
            != self.target_journal_binding
        ):
            raise ValueError("business source bundle binding mismatch")
        if self.task_kind == XingshiFormalTaskKind.YEARLY_JOURNAL and self.business_source_bundle is not None:
            memory = self.business_source_bundle.formal_memory_source_bundle
            if memory is not None and (
                memory.timezone_name != self.timezone_name
                or memory.window_start_unix_ms != self.window_start_unix_ms
                or memory.window_end_exclusive_unix_ms != self.window_end_exclusive_unix_ms
            ):
                raise ValueError("formal yearly submit source window mismatch")

        is_cognition_task = (
            self.task_kind
            == XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE
        )
        context = self.reflection_task_context
        evidence = self.reflection_evidence_bundle
        if is_cognition_task:
            if (
                context is None
                or context.preview.formal_run_id != self.run_id
                or context.preview.formal_step_id != self.step_id
                or context.preview.daily_source_manifest_sha256
                != self.source_manifest_sha256
                or (context.eligibility == "due") != (evidence is not None)
            ):
                raise ValueError("self-reflection task source contract is invalid")
            if evidence is not None and (
                evidence.field_key != context.preview.target.field_key
                or evidence.target_revision != context.preview.target.revision
                or evidence.window_start != context.preview.target.modified_at
                or evidence.window_end_exclusive != context.preview.daily_cutoff
                or evidence.coverage_sha256
                != context.evidence_coverage_sha256
            ):
                raise ValueError("self-reflection task evidence binding is invalid")
        elif context is not None or evidence is not None:
            raise ValueError("self-reflection input is invalid for this step")
        return self

class XingshiFormalJobRef(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    run_id: str
    job_id: str
    step_id: str
    attempt: int = Field(ge=1, le=100)
    timezone_name: str
    window_start_unix_ms: int = Field(ge=1)
    window_end_exclusive_unix_ms: int = Field(ge=1)
    generation: int = Field(default=1, ge=1)
    supersedes_run_id: str | None = None
    supersession_kind: (
        Literal[
            "cancelled_rerun",
            "late_amendment",
            "manual_rerun",
        ]
        | None
    ) = None
    source_fingerprint_sha256: str = "0" * 64
    target_journal_binding_sha256: str = "0" * 64
    beichen_run_id: str = Field(pattern=r"^run_[0-9a-f]{32}$")
    input_sha256: str

    @field_validator(
        "run_id",
        "job_id",
        "step_id",
        "supersedes_run_id",
    )
    @classmethod
    def validate_identifier(cls, value: str | None) -> str | None:
        if value is None:
            return None
        if not _IDENTIFIER_PATTERN.fullmatch(value):
            raise ValueError("formal identifier is invalid")
        return value

    @field_validator("timezone_name")
    @classmethod
    def validate_timezone_name(cls, value: str) -> str:
        if (
            not value
            or len(value) > 128
            or not re.fullmatch(r"[A-Za-z0-9_+\-/]+", value)
        ):
            raise ValueError("formal timezone name is invalid")
        try:
            ZoneInfo(value)
        except (KeyError, ValueError) as exc:
            raise ValueError("formal timezone name is invalid") from exc
        return value

    @field_validator(
        "input_sha256",
        "source_fingerprint_sha256",
        "target_journal_binding_sha256",
    )
    @classmethod
    def validate_sha256(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("formal sha256 is invalid")
        return value

    @model_validator(mode="after")
    def validate_generation(self) -> "XingshiFormalJobRef":
        if self.window_end_exclusive_unix_ms <= self.window_start_unix_ms:
            raise ValueError("formal job window is invalid")
        if self.supersedes_run_id is None:
            if self.supersession_kind is not None or self.generation != 1:
                raise ValueError("formal job generation binding is invalid")
        elif (
            self.supersedes_run_id == self.run_id
            or self.supersession_kind is None
            or self.generation < 2
        ):
            raise ValueError("formal job supersession binding is invalid")
        return self


class XingshiEventProposal(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    existing_event_id: str | None = None
    summary: str = Field(
        min_length=1,
        max_length=MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES,
    )
    notes: str | None = Field(default=None, max_length=MAX_FORMAL_COMMIT_TEXT_BYTES)
    score: int | None = Field(default=None, ge=1, le=100)
    source_refs: list[str] = Field(min_length=1, max_length=128)
    expected_revision: int | None = Field(default=None, ge=1)

    @field_validator("existing_event_id")
    @classmethod
    def validate_identifier(cls, value: str | None) -> str | None:
        if value is not None:
            _require_identifier(value, "event")
        return value

    @field_validator("summary")
    @classmethod
    def validate_summary(cls, value: str) -> str:
        return _require_utf8_text(
            value,
            "event summary",
            max_bytes=MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES,
            allow_empty=False,
        )

    @field_validator("notes")
    @classmethod
    def validate_notes(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_utf8_text(
            value,
            "event notes",
            max_bytes=MAX_FORMAL_COMMIT_TEXT_BYTES,
            allow_empty=False,
        )

    @field_validator("source_refs")
    @classmethod
    def validate_source_refs(cls, value: list[str]) -> list[str]:
        _validate_source_refs(value, allow_empty=False)
        return value

    @model_validator(mode="after")
    def validate_existing_binding(self) -> "XingshiEventProposal":
        if (self.existing_event_id is None) != (self.expected_revision is None):
            raise ValueError("event existing identity and revision must be paired")
        return self


class XingshiCognitionPayload(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    cognition_id: str
    content: str = Field(min_length=1, max_length=MAX_FORMAL_BUSINESS_CONTENT_CHARACTERS)
    notes: str | None = Field(default=None, max_length=MAX_FORMAL_COMMIT_TEXT_BYTES)
    score: int | None = Field(default=None, ge=1, le=100)
    tags: list[str] | None = Field(default=None, max_length=32)
    short_summary: str | None = Field(
        default=None,
        min_length=1,
        max_length=MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES,
    )
    domain: str | None = Field(default=None, min_length=1, max_length=512)
    action_hint: str | None = Field(
        default=None,
        min_length=1,
        max_length=MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES,
    )

    @field_validator("cognition_id")
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        _require_identifier(value, "cognition")
        return value

    @field_validator("content")
    @classmethod
    def validate_content(cls, value: str) -> str:
        return _require_utf8_text(
            value,
            "cognition content",
            max_bytes=MAX_FORMAL_COMMIT_TEXT_BYTES,
            allow_empty=False,
        )

    @field_validator("notes")
    @classmethod
    def validate_notes(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_utf8_text(
            value,
            "cognition notes",
            max_bytes=MAX_FORMAL_COMMIT_TEXT_BYTES,
            allow_empty=False,
        )

    @field_validator("tags")
    @classmethod
    def validate_tags(cls, value: list[str] | None) -> list[str] | None:
        if value is None:
            return None
        if not value:
            raise ValueError("cognition tags are invalid")
        _validate_tags(value)
        return value

    @field_validator("short_summary")
    @classmethod
    def validate_short_summary(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_utf8_text(
            value,
            "cognition short summary",
            max_bytes=MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES,
            allow_empty=False,
        )

    @field_validator("domain")
    @classmethod
    def validate_domain(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_utf8_text(
            value,
            "cognition domain",
            max_bytes=512,
            allow_empty=False,
        )

    @field_validator("action_hint")
    @classmethod
    def validate_action_hint(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_utf8_text(
            value,
            "cognition action hint",
            max_bytes=MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES,
            allow_empty=False,
        )


class XingshiCognitionProposal(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    expected_revision: int | None = Field(default=None, ge=1)
    payload: XingshiCognitionPayload
    classification_basis: str | None = Field(
        default=None,
        max_length=MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES,
    )
    source_refs: list[str] = Field(default_factory=list, max_length=128)

    @field_validator("classification_basis")
    @classmethod
    def validate_classification_basis(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_utf8_text(
            value,
            "cognition classification basis",
            max_bytes=MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES,
            allow_empty=False,
        )

    @field_validator("source_refs")
    @classmethod
    def validate_source_refs(cls, value: list[str]) -> list[str]:
        _validate_source_refs(value, allow_empty=True)
        return value


class XingshiCognitionOldRef(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    cognition_id: str
    revision: int = Field(ge=1)

    @field_validator("cognition_id")
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        _require_identifier(value, "old cognition")
        return value


class XingshiCognitionOperation(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    operation_id: str
    kind: Literal[
        "create",
        "replace",
        "merge",
        "split",
        "retag",
        "reweight",
        "retire",
        "no_change",
    ]
    old_cognition_ids: list[str] = Field(max_length=MAX_FORMAL_CORPUS_RECORDS)
    note: str = Field(
        min_length=1,
        max_length=MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES,
    )

    @field_validator("operation_id")
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        _require_identifier(value, "cognition operation")
        return value

    @field_validator("note")
    @classmethod
    def validate_note(cls, value: str) -> str:
        return _require_utf8_text(
            value,
            "cognition operation note",
            max_bytes=MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES,
            allow_empty=False,
        )

    @field_validator("old_cognition_ids")
    @classmethod
    def validate_old_ids(cls, value: list[str]) -> list[str]:
        if value != sorted(set(value)):
            raise ValueError("cognition operation old ids must be unique and sorted")
        for item in value:
            _require_identifier(item, "old cognition")
        return value


class XingshiCognitionRevisionProposal(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    revision_id: str
    candidate_id: str | None = None
    person_id: str | None = None
    new_cognition: XingshiCognitionPayload | None = None
    all_old_refs: list[XingshiCognitionOldRef] = Field(
        max_length=MAX_FORMAL_CORPUS_RECORDS
    )
    model_judgment: str = Field(
        min_length=1,
        max_length=MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES,
    )
    model_reasoning: str | None = Field(
        default=None,
        max_length=MAX_FORMAL_COMMIT_TEXT_BYTES,
    )
    operations: list[XingshiCognitionOperation] = Field(
        min_length=1,
        max_length=MAX_FORMAL_COMMIT_OPERATIONS,
    )

    @field_validator("revision_id", "candidate_id")
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        _require_identifier(value, "cognition revision")
        return value

    @field_validator("model_judgment")
    @classmethod
    def validate_model_judgment(cls, value: str) -> str:
        return _require_utf8_text(
            value,
            "cognition model judgment",
            max_bytes=MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES,
            allow_empty=False,
        )

    @field_validator("model_reasoning")
    @classmethod
    def validate_model_reasoning(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_utf8_text(
            value,
            "cognition model reasoning",
            max_bytes=MAX_FORMAL_COMMIT_TEXT_BYTES,
            allow_empty=False,
        )

    @field_validator("all_old_refs")
    @classmethod
    def validate_old_refs(
        cls,
        value: list[XingshiCognitionOldRef],
    ) -> list[XingshiCognitionOldRef]:
        ids = [item.cognition_id for item in value]
        if ids != sorted(set(ids)):
            raise ValueError("cognition revision old refs must be unique and sorted")
        return value

    @model_validator(mode="after")
    def validate_operation_shape(self) -> "XingshiCognitionRevisionProposal":
        operation_ids = [item.operation_id for item in self.operations]
        if len(operation_ids) != len(set(operation_ids)):
            raise ValueError("cognition operations contain duplicates")
        old_ids = {item.cognition_id for item in self.all_old_refs}
        if any(
            not set(operation.old_cognition_ids) <= old_ids
            for operation in self.operations
        ):
            raise ValueError("cognition operation references unknown old id")
        if self.new_cognition is None:
            if (
                len(self.operations) != 1
                or self.operations[0].kind not in {"retire", "no_change"}
                or len(self.operations[0].old_cognition_ids) != 1
            ):
                raise ValueError(
                    "ledger-only cognition revision must retire or keep one item"
                )
        elif any(item.kind == "no_change" for item in self.operations):
            raise ValueError(
                "no_change cognition revision must not contain new cognition"
            )
        return self




def _relationship_identity_digest(
    *,
    source_adapter: str,
    source_instance_id: str,
    actor_external_id: str,
) -> str:
    if not _IDENTIFIER_PATTERN.fullmatch(source_adapter):
        raise ValueError("relationship source adapter is invalid")
    for label, value in (
        ("source instance", source_instance_id),
        ("external actor", actor_external_id),
    ):
        if (
            not value
            or len(value.encode("utf-8")) > 2_048
            or any(unicodedata.category(character) == "Cc" for character in value)
        ):
            raise ValueError(f"relationship {label} is invalid")
    return hashlib.sha256(
        (f"{source_adapter}\0{source_instance_id}\0{actor_external_id}").encode("utf-8")
    ).hexdigest()






class XingshiPersonRelationshipEdgeProposal(BaseModel):
    """One directed edge from the proposal subject to one permanent target."""

    model_config = ConfigDict(extra="forbid", frozen=True)

    target_person_id: str | None = None
    target_candidate_id: str | None = None
    target_channel_identity: XingshiChannelIdentitySelector | None = None
    relation_labels: list[str] = Field(min_length=1, max_length=32)
    source_refs: list[str] = Field(default_factory=list, max_length=128)

    @field_validator("target_person_id")
    @classmethod
    def validate_target_person_id(cls, value: str | None) -> str | None:
        if value is not None:
            if not value.startswith("PID_"):
                raise ValueError("person relationship target must use a PID_ identifier")
            _require_identifier(value, "person relationship edge")
        return value

    @field_validator("relation_labels")
    @classmethod
    def validate_relation_labels(cls, value: list[str]) -> list[str]:
        normalized: set[str] = set()
        for label in value:
            _require_utf8_text(
                label,
                "person relationship label",
                max_bytes=2_048,
                allow_empty=False,
            )
            key = unicodedata.normalize("NFKC", label).strip().casefold()
            if key in normalized:
                raise ValueError("person relationship labels contain duplicates")
            normalized.add(key)
        return value

    @field_validator("source_refs")
    @classmethod
    def validate_source_refs(cls, value: list[str]) -> list[str]:
        _validate_source_refs(value, allow_empty=True)
        return value

    @model_validator(mode="after")
    def validate_selector(self) -> "XingshiPersonRelationshipEdgeProposal":
        if sum(value is not None for value in (
            self.target_person_id, self.target_candidate_id, self.target_channel_identity,
        )) != 1:
            raise ValueError("person relationship edge requires exactly one target")
        if self.target_candidate_id is not None:
            _require_identifier(self.target_candidate_id, "person relationship candidate")
        return self














class XingshiPersonRelationshipEdgePatchProposal(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    operation: Literal["upsert", "remove"]
    target_person_id: str | None = None
    target_candidate_id: str | None = None
    target_channel_identity: XingshiChannelIdentitySelector | None = None
    relation_labels: list[str] | None = Field(default=None, min_length=1, max_length=32)
    source_refs: list[str] | None = Field(default=None, max_length=128)

    @field_validator("target_person_id")
    @classmethod
    def validate_target_person_id(cls, value: str | None) -> str | None:
        if value is not None:
            if not value.startswith("PID_"):
                raise ValueError("person relationship target must use a PID_ identifier")
            _require_identifier(value, "person relationship edge patch")
        return value

    @field_validator("relation_labels")
    @classmethod
    def validate_relation_labels(cls, value: list[str] | None) -> list[str] | None:
        if value is None:
            return None
        XingshiPersonRelationshipEdgeProposal.validate_relation_labels(value)
        return value

    @field_validator("source_refs")
    @classmethod
    def validate_source_refs(cls, value: list[str] | None) -> list[str] | None:
        if value is None:
            return None
        _validate_source_refs(value, allow_empty=True)
        return value

    @model_validator(mode="after")
    def validate_shape(self) -> "XingshiPersonRelationshipEdgePatchProposal":
        if sum(value is not None for value in (
            self.target_person_id, self.target_candidate_id, self.target_channel_identity,
        )) != 1:
            raise ValueError("person relationship edge patch requires exactly one target")
        if self.target_candidate_id is not None:
            _require_identifier(self.target_candidate_id, "person relationship candidate")
        if self.operation == "upsert":
            if self.relation_labels is None:
                raise ValueError("relationship upsert requires labels")
        elif self.relation_labels is not None or self.source_refs is not None:
            raise ValueError("relationship remove accepts only its target")
        return self


class XingshiChannelIdentityPatchProposal(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    operation: Literal["upsert", "remove"]
    channel_identity: XingshiChannelIdentitySelector


class XingshiRelationshipProposal(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    candidate_id: str | None = None
    person_id: str | None = None
    objective_identity_attributes: dict[str, str] | None = Field(
        default=None, max_length=64
    )
    channel_identity_index: dict[str, str] | None = Field(
        default=None, max_length=64
    )
    channel_identities: dict[str, ChannelIdentityDetails] | None = None
    channel_identity_patches: list[XingshiChannelIdentityPatchProposal] | None = Field(
        default=None, min_length=1, max_length=64
    )
    objective_relationships: list[str] | None = Field(default=None, max_length=256)
    subjective_relationships: list[str] | None = Field(default=None, max_length=256)
    subjective_affinity: int | None = Field(default=None, ge=-100, le=200)
    knowledge_and_experiences: list[str] | None = Field(
        default=None, max_length=256
    )
    long_term_summary: str | None = Field(default=None, max_length=1_024)
    temporary_notes: str | None = Field(
        default=None, max_length=MAX_FORMAL_COMMIT_TEXT_BYTES
    )
    clear_temporary_notes: Literal[True] | None = None
    occurred_week: str
    source_refs: list[str] = Field(default_factory=list, max_length=128)
    person_relationships: list[XingshiPersonRelationshipEdgeProposal] | None = Field(
        default=None,
        max_length=1_024,
    )
    person_relationship_patches: list[
        XingshiPersonRelationshipEdgePatchProposal
    ] | None = Field(default=None, min_length=1, max_length=1_024)
    expected_revision: int | None = Field(default=None, ge=1)

    @field_validator("candidate_id", "person_id", "occurred_week")
    @classmethod
    def validate_identifier(cls, value: str | None) -> str | None:
        if value is None:
            return None
        _require_identifier(value, "relationship")
        return value

    @field_validator("channel_identity_index")
    @classmethod
    def validate_identity_maps(
        cls, value: dict[str, str] | None
    ) -> dict[str, str] | None:
        if value is None:
            return None
        for key, attribute in value.items():
            _require_identifier(key, "relationship account")
            _require_utf8_text(
                attribute,
                "relationship identity value",
                max_bytes=2_048,
                allow_empty=False,
            )
        return value

    @field_validator("objective_identity_attributes")
    @classmethod
    def validate_objective_identity(cls, value: dict[str, str] | None) -> dict[str, str] | None:
        if value is None:
            return None
        for key, attribute in value.items():
            _require_utf8_text(
                key, "objective identity label", max_bytes=160, allow_empty=False
            )
            if any(unicodedata.category(character) == "Cc" for character in key):
                raise ValueError("objective identity label contains a control character")
            _require_utf8_text(
                attribute,
                "relationship identity value",
                max_bytes=2_048,
                allow_empty=False,
            )
        return validate_objective_attributes(value)

    @field_validator(
        "objective_relationships",
        "subjective_relationships",
        "knowledge_and_experiences",
    )
    @classmethod
    def validate_authoritative_lists(
        cls, value: list[str] | None
    ) -> list[str] | None:
        if value is None:
            return None
        for item in value:
            _require_utf8_text(
                item,
                "relationship value",
                max_bytes=MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES,
                allow_empty=False,
            )
        return value

    @field_validator("long_term_summary")
    @classmethod
    def validate_long_term_summary(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_single_sentence_summary(
            value,
            "relationship long-term summary",
        )

    @field_validator("temporary_notes")
    @classmethod
    def validate_temporary_notes(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_utf8_text(
            value,
            "relationship temporary notes",
            max_bytes=MAX_FORMAL_COMMIT_TEXT_BYTES,
            allow_empty=False,
        )

    @field_validator("source_refs")
    @classmethod
    def validate_source_refs(cls, value: list[str]) -> list[str]:
        _validate_source_refs(value, allow_empty=True)
        return value

    @model_validator(mode="after")
    def validate_directed_edges(self) -> "XingshiRelationshipProposal":
        if self.channel_identities is not None:
            index = self.channel_identity_index or {
                account.account_key: account.account_id
                for group in self.channel_identities.values() for account in group.account_ids
            }
            validate_channel_identity_groups(self.channel_identities, index)
        if self.expected_revision is None:
            if self.candidate_id is None or self.person_id is not None:
                raise ValueError("new relationship requires candidate identity only")
            if self.channel_identity_patches is not None:
                raise ValueError("new relationship uses its complete confirmed channels")
            required_create_values = (
                self.objective_identity_attributes,
                self.channel_identity_index,
                self.objective_relationships,
                self.subjective_relationships,
                self.subjective_affinity,
                self.knowledge_and_experiences,
                self.long_term_summary,
            )
            if any(value is None for value in required_create_values):
                raise ValueError(
                    "new relationship requires every core person field"
                )
            if self.clear_temporary_notes is not None:
                raise ValueError("new relationship cannot clear absent temporary notes")
        elif (
            self.person_id is None
            or self.candidate_id is not None
            or self.channel_identity_index is not None
        ):
            raise ValueError("relationship update requires person identity only")
        if self.channel_identity_patches is not None:
            keys = [patch.channel_identity.key for patch in self.channel_identity_patches]
            if len(keys) != len(set(keys)):
                raise ValueError("relationship channel patches are duplicated")
        if self.temporary_notes is not None and self.clear_temporary_notes is not None:
            raise ValueError("relationship temporary notes set and clear are exclusive")
        if self.person_relationships is not None and (
            self.person_relationship_patches is not None or self.person_relationships
        ):
            raise ValueError(
                "person relationship full form only supports explicit empty clear"
            )
        selectors: set[tuple[str, str, str]] = set()
        for edge in self.person_relationship_patches or []:
            if edge.target_candidate_id is not None and edge.target_candidate_id == self.candidate_id:
                raise ValueError("person relationship cannot target itself")
            selector = (
                ("person", edge.target_person_id or "", "")
                if edge.target_person_id is not None
                else ("candidate", edge.target_candidate_id, "")
                if edge.target_candidate_id is not None
                else (
                    "channel",
                    edge.target_channel_identity.key,
                    edge.target_channel_identity.value,
                )
            )
            if selector in selectors:
                raise ValueError("person relationship edges are duplicated")
            selectors.add(selector)
        return self


class XingshiTemporaryKnowledgeProposal(BaseModel):
    """Task-staged knowledge changes with host-bound update/delete versions."""

    model_config = ConfigDict(extra="forbid", frozen=True)

    operation: Literal["create", "update", "delete"] = "create"
    knowledge_id: str
    expected_revision: int | None = Field(default=None, ge=1)
    content: str | None = Field(default=None, min_length=1, max_length=MAX_FORMAL_BUSINESS_CONTENT_CHARACTERS)
    classification_basis: str | None = Field(
        default=None,
        max_length=MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES,
    )
    notes: str | None = Field(default=None, max_length=MAX_FORMAL_COMMIT_TEXT_BYTES)
    tags: list[str] | None = Field(default=None, max_length=32)
    source_refs: list[str] = Field(default_factory=list, max_length=128)

    @model_serializer(mode="wrap")
    def serialize_operation(self, handler: Any) -> dict[str, Any]:
        value = handler(self)
        if self.operation == "create":
            value.pop("operation", None)
        return value

    @model_validator(mode="after")
    def validate_operation(self) -> "XingshiTemporaryKnowledgeProposal":
        if self.operation == "create":
            if self.expected_revision is not None:
                raise ValueError("temporary knowledge create must not bind an existing revision")
        elif self.expected_revision is None:
            raise ValueError("temporary knowledge change requires a trusted target revision")
        if self.operation == "delete":
            if any(value is not None for value in (
                self.content, self.classification_basis, self.notes, self.tags,
            )):
                raise ValueError("temporary knowledge delete accepts only its target and sources")
        elif self.content is None:
            raise ValueError("temporary knowledge create/update requires content")
        return self

    @field_validator("knowledge_id")
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        _require_identifier(value, "temporary knowledge")
        return value

    @field_validator("content")
    @classmethod
    def validate_content(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_utf8_text(
            value,
            "temporary knowledge content",
            max_bytes=MAX_FORMAL_COMMIT_TEXT_BYTES,
            allow_empty=False,
        )

    @field_validator("classification_basis")
    @classmethod
    def validate_classification_basis(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_utf8_text(
            value,
            "temporary knowledge classification basis",
            max_bytes=MAX_FORMAL_COMMIT_SHORT_TEXT_BYTES,
            allow_empty=False,
        )

    @field_validator("notes")
    @classmethod
    def validate_notes(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_utf8_text(
            value,
            "temporary knowledge notes",
            max_bytes=MAX_FORMAL_COMMIT_TEXT_BYTES,
            allow_empty=False,
        )

    @field_validator("tags")
    @classmethod
    def validate_tags(cls, value: list[str] | None) -> list[str] | None:
        if value is None:
            return None
        if not value:
            raise ValueError("temporary knowledge tags are invalid")
        _validate_tags(value)
        return value

    @field_validator("source_refs")
    @classmethod
    def validate_source_refs(cls, value: list[str]) -> list[str]:
        _validate_source_refs(value, allow_empty=True)
        return value


class XingshiOrganizationProposal(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    organization_id: str
    expected_revision: int | None = Field(default=None, ge=1)
    organization_kind: str = Field(min_length=1, max_length=160)
    title: str = Field(min_length=1, max_length=2_048)
    perception: str | None = Field(default=None, max_length=MAX_FORMAL_COMMIT_TEXT_BYTES)
    member_notes: str | None = Field(default=None, max_length=MAX_FORMAL_COMMIT_TEXT_BYTES)
    acquaintance_notes: str | None = Field(
        default=None, max_length=MAX_FORMAL_COMMIT_TEXT_BYTES
    )
    memo: str | None = Field(default=None, max_length=MAX_FORMAL_COMMIT_TEXT_BYTES)
    tags: list[str] | None = Field(default=None, max_length=32)
    source_refs: list[str] = Field(default_factory=list, max_length=128)

    @field_validator("organization_id")
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        _require_identifier(value, "organization")
        return value

    @field_validator("organization_kind")
    @classmethod
    def validate_kind(cls, value: str) -> str:
        return _require_utf8_text(
            value,
            "organization kind",
            max_bytes=160,
            allow_empty=False,
        )

    @field_validator("title")
    @classmethod
    def validate_title(cls, value: str) -> str:
        return _require_utf8_text(
            value,
            "organization title",
            max_bytes=2_048,
            allow_empty=False,
        )

    @field_validator("perception", "member_notes", "acquaintance_notes", "memo")
    @classmethod
    def validate_optional_text(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_utf8_text(
            value,
            "organization text",
            max_bytes=MAX_FORMAL_COMMIT_TEXT_BYTES,
            allow_empty=False,
        )

    @field_validator("tags")
    @classmethod
    def validate_tags(cls, value: list[str] | None) -> list[str] | None:
        if value is None:
            return None
        if not value:
            raise ValueError("organization tags are invalid")
        _validate_tags(value)
        return value

    @field_validator("source_refs")
    @classmethod
    def validate_source_refs(cls, value: list[str]) -> list[str]:
        _validate_source_refs(value, allow_empty=True)
        return value


class XingshiOrganizationMembershipProposal(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    organization_id: str
    operation: Literal["upsert", "remove"]
    person_channel_identity: XingshiChannelIdentitySelector | None = None
    person_id: str | None = None
    person_candidate_id: str | None = None
    relation_label: str | None = Field(default=None, min_length=1, max_length=2_048)
    notes: str | None = Field(default=None, max_length=MAX_FORMAL_COMMIT_TEXT_BYTES)
    source_refs: list[str] = Field(default_factory=list, max_length=128)

    @field_validator("organization_id")
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        _require_identifier(value, "organization membership")
        return value

    @field_validator("relation_label")
    @classmethod
    def validate_relation_label(cls, value: str) -> str:
        return _require_utf8_text(
            value,
            "organization membership relation",
            max_bytes=2_048,
            allow_empty=False,
        )

    @field_validator("notes")
    @classmethod
    def validate_notes(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_utf8_text(
            value,
            "organization membership notes",
            max_bytes=MAX_FORMAL_COMMIT_TEXT_BYTES,
            allow_empty=False,
        )

    @model_validator(mode="after")
    def validate_operation(self) -> "XingshiOrganizationMembershipProposal":
        if sum(value is not None for value in (
            self.person_id, self.person_candidate_id, self.person_channel_identity,
        )) != 1:
            raise ValueError("membership requires exactly one person selector")
        if self.person_id is not None:
            if not self.person_id.startswith("PID_"):
                raise ValueError("membership person must use a PID_ identifier")
            _require_identifier(self.person_id, "membership person")
        if self.person_candidate_id is not None:
            _require_identifier(self.person_candidate_id, "membership candidate")
        if self.operation == "upsert":
            if self.relation_label is None:
                raise ValueError("membership upsert requires relation")
        elif self.relation_label is not None or self.notes is not None:
            raise ValueError("membership remove accepts only its selector")
        return self

    @field_validator("source_refs")
    @classmethod
    def validate_source_refs(cls, value: list[str]) -> list[str]:
        _validate_source_refs(value, allow_empty=True)
        return value


class XingshiJournalProposal(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    kind: Literal["weekly", "monthly", "yearly"]
    journal_id: str
    title: str = Field(min_length=1, max_length=2_048)
    content: str = Field(min_length=1, max_length=MAX_FORMAL_BUSINESS_CONTENT_CHARACTERS)
    period_start: str
    period_end: str
    expected_revision: int | None = Field(default=None, ge=1)
    last_month_plan_review: str | None = Field(
        default=None,
        max_length=MAX_FORMAL_COMMIT_TEXT_BYTES,
    )
    new_month_plan: str | None = Field(
        default=None,
        max_length=MAX_FORMAL_COMMIT_TEXT_BYTES,
    )
    source_refs: list[str] = Field(default_factory=list, max_length=MAX_FORMAL_JOURNAL_SOURCE_REFS)

    @field_validator("journal_id", "period_start", "period_end")
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        _require_identifier(value, "journal")
        return value

    @field_validator("title")
    @classmethod
    def validate_title(cls, value: str) -> str:
        return _require_utf8_text(
            value,
            "journal title",
            max_bytes=2_048,
            allow_empty=False,
        )

    @field_validator("content")
    @classmethod
    def validate_content(cls, value: str) -> str:
        return _require_utf8_text(
            value,
            "journal content",
            max_bytes=MAX_FORMAL_COMMIT_TEXT_BYTES,
            allow_empty=False,
        )

    @field_validator("last_month_plan_review", "new_month_plan")
    @classmethod
    def validate_plan_text(cls, value: str | None) -> str | None:
        if value is None:
            return None
        return _require_utf8_text(
            value,
            "monthly journal plan",
            max_bytes=MAX_FORMAL_COMMIT_TEXT_BYTES,
            allow_empty=False,
        )

    @field_validator("source_refs")
    @classmethod
    def validate_source_refs(cls, value: list[str]) -> list[str]:
        _validate_source_refs(
            value,
            allow_empty=True,
            max_refs=MAX_FORMAL_JOURNAL_SOURCE_REFS,
        )
        return value

    @model_validator(mode="after")
    def validate_plan_fields(self) -> "XingshiJournalProposal":
        if self.kind != "monthly" and (
            self.last_month_plan_review is not None or self.new_month_plan is not None
        ):
            raise ValueError("non-monthly journal plan fields are invalid")
        return self


class XingshiFormalProposalEnvelope(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)

    schema_version: Literal[1]
    proposal_mode: Literal["task_bound_direct"]
    run_id: str
    step_id: str
    source_manifest_sha256: str
    events: list[XingshiEventProposal] = Field(max_length=10_000)
    cognitions: list[XingshiCognitionProposal] = Field(max_length=10_000)
    cognition_revisions: list[XingshiCognitionRevisionProposal] = Field(
        max_length=10_000
    )
    relationships: list[XingshiRelationshipProposal] = Field(max_length=10_000)
    temporary_knowledge: list[XingshiTemporaryKnowledgeProposal] = Field(
        default_factory=list, max_length=10_000
    )
    organizations: list[XingshiOrganizationProposal] = Field(
        default_factory=list, max_length=10_000
    )
    organization_memberships: list[XingshiOrganizationMembershipProposal] = Field(
        default_factory=list, max_length=10_000
    )
    journals: list[XingshiJournalProposal] = Field(max_length=10_000)
    self_reflection: XingshiTaskBoundReflectionDraft | None

    @field_validator("run_id", "step_id")
    @classmethod
    def validate_identifier(cls, value: str) -> str:
        _require_identifier(value, "proposal")
        return value

    @field_validator("source_manifest_sha256")
    @classmethod
    def validate_sha256(cls, value: str) -> str:
        if not _SHA256_PATTERN.fullmatch(value):
            raise ValueError("proposal source sha256 is invalid")
        return value

    @model_validator(mode="after")
    def validate_transaction(self) -> "XingshiFormalProposalEnvelope":
        total = sum(
            len(values)
            for values in (
                self.events,
                self.cognitions,
                self.cognition_revisions,
                self.relationships,
                self.temporary_knowledge,
                self.organizations,
                self.organization_memberships,
                self.journals,
            )
        )
        if total > 10_000:
            raise ValueError("proposal envelope is too large")
        _validate_unique_model_ids(
            [item for item in self.events if item.existing_event_id is None],
            lambda item: _canonical_json(item.model_dump(mode="json")),
            "event create candidate",
        )
        _validate_unique_model_ids(
            [item for item in self.events if item.existing_event_id is not None],
            lambda item: str(item.existing_event_id),
            "existing event update",
        )
        _validate_unique_model_ids(
            [item for item in self.relationships if item.expected_revision is None],
            lambda item: item.candidate_id,
            "relationship candidate",
        )
        _validate_unique_model_ids(
            [item for item in self.relationships if item.expected_revision is not None],
            lambda item: item.person_id,
            "existing relationship update",
        )
        _validate_unique_model_ids(
            self.temporary_knowledge,
            lambda item: item.knowledge_id,
            "temporary knowledge",
        )
        _validate_unique_model_ids(
            self.organizations,
            lambda item: item.organization_id,
            "organization",
        )
        _validate_unique_model_ids(
            self.organization_memberships,
            lambda item: (
                f"{item.organization_id}\0person\0{item.person_id}"
                if item.person_id is not None else
                f"{item.organization_id}\0candidate\0{item.person_candidate_id}"
                if item.person_candidate_id is not None else
                f"{item.organization_id}\0channel\0{item.person_channel_identity.key}"
                f"\0{item.person_channel_identity.value}"
            ),
            "organization membership",
        )
        candidates = {item.candidate_id for item in self.relationships if item.expected_revision is None}
        if any(
            patch.target_candidate_id is not None and patch.target_candidate_id not in candidates
            for item in self.relationships for patch in item.person_relationship_patches or []
        ) or any(
            item.person_candidate_id is not None and item.person_candidate_id not in candidates
            for item in self.organization_memberships
        ):
            raise ValueError("person candidate must be created in this task proposal")
        _validate_cognition_transaction(self)
        return self






















def prepare_host_business_projection(
    artifact_store: "XingshiFormalArtifactStore",
    payload: XingshiFormalPreparePayload,
) -> dict[str, Any]:
    wrapper = payload.host_business_bundle
    if wrapper is None:
        raise ValueError("xingshi.formal.host_business_bundle_missing")
    bundle = wrapper.frozen_bundle
    items: list[dict[str, Any]] = []
    memory_bundle = bundle.formal_memory_source_bundle
    primary_memory_members: list[XingshiFormalOrganizerInputManifestMember] = []
    system_memory_members: list[XingshiFormalOrganizerInputManifestMember] = []
    tool_memory_members: list[XingshiFormalOrganizerInputManifestMember] = []
    if memory_bundle is not None:
        for member in memory_bundle.organizer_input_manifest.members:
            projection_class = _formal_memory_v3_projection_class(member)
            if projection_class == "tool":
                tool_memory_members.append(member)
            elif projection_class == "system":
                system_memory_members.append(member)
            else:
                primary_memory_members.append(member)

    upstream_kind = "周记" if bundle.task_kind == "monthly_journal" else "月记"
    upstream_notice = None
    if not bundle.journals:
        upstream_notice = f"没有{upstream_kind}，可根据具体记忆书写"
    empty_record_notice = None
    if not bundle.journals and not primary_memory_members:
        empty_record_notice = (
            "本周期没有可用记录；仍须填写本期日记，可围绕当前认识和未来展望自选少量"
            "主题，但过去部分必须明确记录为空，不得编造经历、事实或来源，也不得声称"
            "已经读过不存在的周记、月记或具体记忆。"
        )

    header = {
        "task_kind": bundle.task_kind,
        "period_key": bundle.period_key,
        "source_fingerprint_sha256": payload.source_fingerprint_sha256,
        "target_journal_binding": payload.target_journal_binding.model_dump(
            mode="json"
        ),
        "source_period_keys": bundle.source_period_keys,
        "source_weekly_period_keys": bundle.source_weekly_period_keys,
        "source_monthly_period_keys": bundle.source_monthly_period_keys,
        "prior_month_period_key": bundle.prior_month_period_key,
        "upstream_journal_kind": upstream_kind,
        "upstream_journal_count": len(bundle.journals),
        "upstream_journal_notice": upstream_notice,
        "concrete_memory_record_count": len(primary_memory_members),
        "empty_record_notice": empty_record_notice,
    }
    if bundle.schema_version == 3:
        header["journal_target_year"] = bundle.period_key
        header["review_year"] = _yearly_source_year_key(bundle.period_key, True)
    items.append(
        {
            "section": "business_header",
            "record_id": f"business-header-{bundle.bundle_id}",
            "memory_refs": [],
            "evidence_refs": [],
            "value": header,
        }
    )
    journals = [
        *(
            [bundle.prior_month_journal]
            if bundle.prior_month_journal is not None
            else []
        ),
        *bundle.journals,
    ]
    for journal in journals:
        direct_source_ref = journal.origin_run_id
        items.append(
            {
                "section": "business_journal",
                "record_id": direct_source_ref,
                "memory_refs": [direct_source_ref],
                "evidence_refs": [],
                "value": journal.model_dump(mode="json"),
            }
        )
    for receipt in bundle.commit_receipts:
        items.append(
            {
                "section": "commit_receipt",
                "record_id": receipt.commit_id,
                "memory_refs": [],
                "evidence_refs": [],
                "value": receipt.model_dump(mode="json"),
            }
        )
    for receipt in bundle.run_receipts:
        items.append(
            {
                "section": "run_receipt",
                "record_id": receipt.receipt_id,
                "memory_refs": [],
                "evidence_refs": [],
                "value": receipt.model_dump(mode="json"),
            }
        )

    items.extend(_formal_memory_v3_primary_p0_items(primary_memory_members))
    if system_memory_members:
        items.append(
            {
                "section": "system_activity",
                "record_id": "p0system_activity",
                "memory_refs": [],
                "evidence_refs": [],
                "value": {
                    "summary": "系统活动已记录；正文和大载荷未展开。",
                    "record_count": len(system_memory_members),
                },
            }
        )
    items, p0_projection = _bounded_p0_projection(
        items,
        _formal_memory_v3_tool_chains(tool_memory_members),
        activity_hint_is_metadata=True,
    )
    batches = _build_evidence_batches(items, tier="p0")
    _require_whole_record_evidence_batches(batches)
    descriptors = [artifact_store.save_evidence_batch(batch) for batch in batches]
    allowed_source_refs = sorted(
        {
            ref
            for descriptor in descriptors
            for ref in descriptor["memory_refs"]
        }
    )
    projection = {
        "version": XINGSHI_FORMAL_READING_VIEW_VERSION,
        "projection_policy_id": XINGSHI_P0_POLICY_ID,
        "input_ref": bundle.bundle_id,
        "input_sha256": bundle.bundle_sha256,
        "generation": payload.generation,
        "supersedes_run_id": payload.supersedes_run_id,
        "supersession_kind": payload.supersession_kind,
        "source_fingerprint_sha256": payload.source_fingerprint_sha256,
        "target_journal_binding_sha256": target_journal_binding_sha256(
            payload.target_journal_binding
        ),
        "batch_refs": [item["batch_ref"] for item in descriptors],
        "allowed_source_refs": allowed_source_refs,
    }
    projection_sha256 = _sha256_json(projection)
    body = {
        "schema_version": 2,
        "projection_policy_id": XINGSHI_P0_POLICY_ID,
        "input_ref": bundle.bundle_id,
        "input_sha256": bundle.bundle_sha256,
        "projection_ref": (f"xingshi-formal-p0:{projection_sha256}"),
        "projection_sha256": projection_sha256,
        "fragment_max_bytes": MAX_FORMAL_EVIDENCE_FRAGMENT_BYTES,
        "batches": [
            {
                "ordinal": index,
                "batch_ref": descriptor["batch_ref"],
                "batch_sha256": descriptor["batch_sha256"],
                "record_count": descriptor["record_count"],
                "char_count": descriptor["char_count"],
                "stored_bytes": descriptor["stored_bytes"],
                "tier": "p0",
                "fragments": descriptor["fragments"],
            }
            for index, descriptor in enumerate(descriptors, start=1)
        ],
        "allowed_source_refs": allowed_source_refs,
        "total_chars": p0_projection["total_chars"],
        "non_tool_chars": p0_projection["non_tool_chars"],
        "tool_chars": p0_projection["tool_chars"],
        "tool_activity_present": p0_projection["tool_activity_present"],
        "tool_chain_count": p0_projection["tool_chain_count"],
        "suppressed_chain_count": p0_projection["suppressed_chain_count"],
        "tool_record_count": p0_projection["tool_record_count"],
        "suppressed_tool_record_count": p0_projection[
            "suppressed_tool_record_count"
        ],
        "tool_ratio_micros": p0_projection["tool_ratio_micros"],
        "target_ratio_micros": P0_TOOL_RATIO_TARGET_MICROS,
        "hard_limit_ratio_micros": P0_TOOL_RATIO_HARD_LIMIT_MICROS,
    }
    return {
        "receipt_kind": "host_business_projection",
        "receipt": {
            **body,
            "receipt_sha256": _sha256_json(body),
        },
    }




def _formal_memory_p0_item_bytes(item: dict[str, Any]) -> int:
    return len(_canonical_json(item).encode("utf-8"))


def _formal_memory_v3_locator(
    member: XingshiFormalOrganizerInputManifestMember,
) -> dict[str, Any]:
    organizer_input = member.organizer_input
    return {
        "canonical_memory_id": member.canonical_memory_id,
        "organizer_input_seq": member.organizer_input_seq,
        "memory_revision": member.memory_revision,
        "origin_kind": member.origin_kind,
        "member_origin_m01_seq": member.origin_m01_seq,
        "organizer_input_sha256": member.organizer_input_sha256,
        "member_sha256": member.member_sha256,
        "origin_m01_seq": organizer_input.origin_m01_seq,
        "origin_m01_information_id": organizer_input.information_id,
        "origin_m01_final_hash": organizer_input.final_hash,
        "origin_m01_journal_content_hash": organizer_input.journal_content_hash,
        "path": organizer_input.zones.path.model_dump(mode="json"),
    }


def _formal_memory_v3_actor(
    member: XingshiFormalOrganizerInputManifestMember,
) -> dict[str, Any]:
    return member.organizer_input.zones.source_identity.actor


def _formal_memory_v3_projection_class(
    member: XingshiFormalOrganizerInputManifestMember,
) -> Literal["primary", "system", "tool"]:
    zones = member.organizer_input.zones
    actor_kind = str(_formal_memory_v3_actor(member).get("kind") or "").casefold()
    memory_type = zones.memory_type.casefold()
    category = memory_type.split(".", 1)[-1]
    if _formal_memory_v3_thought_kind(member) == "tool":
        return "tool"
    if (
        actor_kind == "tool"
        or memory_type == "action.tool_event"
        or category
        in {
            "tool_call",
            "tool_call_summary",
            "tool_execution_result",
            "tool_feedback",
            "tool_event",
        }
    ):
        return "tool"
    if (
        actor_kind in {"system", "system_component"}
        or memory_type.startswith(("system.", "attention."))
        or category in {"system_event_log", "system_notification"}
    ):
        return "system"
    return "primary"


def _formal_memory_v3_is_thought(
    member: XingshiFormalOrganizerInputManifestMember,
) -> bool:
    memory_type = member.organizer_input.zones.memory_type.casefold()
    category = memory_type.split(".", 1)[-1]
    return category in {
        "beichen_thought",
        "internal_thought",
        "thought",
        "chain_of_thought",
        "cot",
    }


def _formal_memory_v3_thought_kind(member: XingshiFormalOrganizerInputManifestMember) -> str:
    if not _formal_memory_v3_is_thought(member):
        return "unknown"
    final = member.organizer_input.final_standard_information
    proof, runtime = final.get("source_proof"), final.get("runtime")
    if not isinstance(proof, dict) or not isinstance(runtime, dict) or (
        proof.get("connector_id") != "beichen.llm_gateway"
        or proof.get("adapter") != "beichen.model_output_adapter"
        or proof.get("protocol") != "provider-reasoning-output-v1"
        or proof.get("normalization_version") != "beichen-thought-v1"
    ):
        return "unknown"
    for part in member.organizer_input.zones.body_parts:
        data = part.get("data")
        binding = data.get("host_output_binding") if isinstance(data, dict) else None
        if isinstance(binding, dict) and (
            binding.get("schema_version") == 1
            and binding.get("owner") == "beichen.agent.runner"
            and binding.get("run_id") == runtime.get("run_id")
            and binding.get("invocation_id") == runtime.get("step_id")
            and isinstance(runtime.get("step_id"), str)
            and binding.get("output_kind") in {"tool", "reply"}
        ):
            return str(binding["output_kind"])
    return "unknown"


def _safe_complete_primary_value(value: Any, *, depth: int = 0) -> Any:
    """Sanitize without truncating or suppressing any primary source value."""

    if depth > 32:
        raise ValueError("xingshi.formal.memory_source_requires_staged_reduction")
    if value is None or isinstance(value, bool | int):
        return value
    if isinstance(value, float):
        if not math.isfinite(value):
            raise ValueError("xingshi.formal.memory_source_requires_staged_reduction")
        return value
    if isinstance(value, str):
        if not value:
            return value
        # Primary memory is complete business evidence, not an optional
        # preview. Preserve arbitrary text (including base64-looking prose)
        # after local-path sanitization; the whole-record byte gate below is
        # responsible for rejecting a genuinely oversized record.
        return _sanitize_local_paths(value)
    if isinstance(value, list):
        return [
            _safe_complete_primary_value(item, depth=depth + 1) for item in value
        ]
    if isinstance(value, dict):
        result: dict[str, Any] = {}
        for key in sorted(value):
            if not isinstance(key, str) or not key:
                raise ValueError(
                    "xingshi.formal.memory_source_requires_staged_reduction"
                )
            result[key] = _safe_complete_primary_value(
                value[key],
                depth=depth + 1,
            )
        return result
    raise ValueError("xingshi.formal.memory_source_requires_staged_reduction")


def _formal_memory_v3_thought_has_content(body_parts: list[dict[str, Any]]) -> bool:
    content_fields = {"content", "cot", "reasoning", "text", "thought"}
    for part in body_parts:
        data = part.get("data")
        values = [part, data] if isinstance(data, dict) else [part]
        for key, value in (item for fields in values for item in fields.items()):
            if key.casefold() not in content_fields:
                continue
            if isinstance(value, str) and value.strip():
                return True
            if isinstance(value, (list, dict)) and value:
                return True
    return False


def _formal_memory_v3_subject_projection(
    member: XingshiFormalOrganizerInputManifestMember,
) -> dict[str, Any] | None:
    actor = _formal_memory_v3_actor(member)
    subject: dict[str, Any] = {}
    for key, max_bytes in (
        ("kind", 64),
        ("channel_account_id", 2_048),
        ("display_name_snapshot", 2_048),
    ):
        safe_value = _safe_external_text(actor.get(key), max_bytes=max_bytes)
        if safe_value is not None:
            subject[key] = safe_value
    return subject or None


def _formal_memory_v3_model_record(
    member: XingshiFormalOrganizerInputManifestMember,
) -> dict[str, Any]:
    """Project one complete memory without exposing its integrity envelope.

    Hashes, receipts, renderer versions, and the full locator remain bound by
    the source manifest.  The model only receives the stable memory reference
    needed for citations and the business fields needed for interpretation.
    """

    organizer_input = member.organizer_input
    zones = organizer_input.zones
    final = organizer_input.final_standard_information
    value: dict[str, Any] = {
        "sequence": member.organizer_input_seq,
        "revision": member.memory_revision,
        "time": _safe_external_text(
            final.get("external_time")
            or final.get("received_at")
            or final.get("observed_at"),
            max_bytes=128,
        ),
        "channel": {
            "ingress_domain": zones.path.ingress_domain,
            "stable_endpoint": zones.path.stable_endpoint,
            "activity_scope": zones.path.activity_scope,
        },
        "memory_type": zones.memory_type,
        "status": {"state": zones.memory_status.state},
    }
    subject = _formal_memory_v3_subject_projection(member)
    if subject is not None:
        value["subject"] = subject
    relations = [
        _safe_complete_primary_value(relation)
        for relation in zones.relations
        if str(relation.get("relation_type") or "").casefold()
        != "runtime_correlation"
    ]
    if relations:
        value["relations"] = relations
    return value


def _formal_memory_v3_p0_item(
    member: XingshiFormalOrganizerInputManifestMember,
) -> dict[str, Any]:
    zones = member.organizer_input.zones
    value = _formal_memory_v3_model_record(member)
    safe_body_parts = _safe_complete_primary_value(zones.body_parts)
    if _formal_memory_v3_is_thought(member):
        value["model_output_kind"] = _formal_memory_v3_thought_kind(member)
        if _formal_memory_v3_thought_has_content(zones.body_parts):
            value["thought"] = safe_body_parts
    else:
        value["content"] = safe_body_parts
    return {
        "section": "formal_memory_organizer_input",
        "record_id": member.canonical_memory_id,
        "memory_refs": [member.canonical_memory_id],
        "evidence_refs": [],
        "value": value,
    }


def _formal_memory_v3_primary_p0_items(
    members: list[XingshiFormalOrganizerInputManifestMember],
) -> list[dict[str, Any]]:
    return [_formal_memory_v3_p0_item(member) for member in members]


def _require_whole_record_evidence_batches(
    batches: list[dict[str, Any]],
) -> None:
    """Verify a logical record is complete across its bounded physical batches."""

    records: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for batch in batches:
        for fragment in batch["fragments"]:
            records[str(fragment["record_id"])].append(fragment)
    for fragments in records.values():
        count = len(fragments)
        offset = 0
        for index, fragment in enumerate(fragments, start=1):
            text = fragment.get("text")
            if (
                not isinstance(text, str)
                or fragment.get("fragment_index") != index
                or fragment.get("fragment_count") != count
                or fragment.get("char_start") != offset
                or fragment.get("char_end_exclusive") != offset + len(text)
                or fragment.get("utf8_bytes") != len(text.encode("utf-8"))
            ):
                raise ValueError("xingshi.formal.evidence_record_incomplete")
            offset += len(text)
        if not isinstance(json.loads("".join(item["text"] for item in fragments)), dict):
            raise ValueError("xingshi.formal.evidence_record_invalid")


def _formal_memory_v3_locator_index(
    members: list[XingshiFormalOrganizerInputManifestMember],
    *,
    category: str,
    source_bundle_ref: str,
) -> dict[str, Any]:
    locators = [_formal_memory_v3_locator(member) for member in members]
    locator_sha256 = _sha256_json(locators)
    return {
        "index_ref": f"xingshi-formal-{category}-index:{locator_sha256}",
        "source_bundle_ref": source_bundle_ref,
        "record_count": len(locators),
        "record_locator_sha256": locator_sha256,
        "record_locators": locators,
    }


def _formal_memory_v3_tool_chains(
    members: list[XingshiFormalOrganizerInputManifestMember],
) -> list[dict[str, Any]]:
    chains: dict[str, int] = defaultdict(int)
    for member in members:
        runtime = member.organizer_input.final_standard_information.get("runtime")
        run_id = runtime.get("run_id") if isinstance(runtime, dict) else None
        chain_id = _safe_external_text(run_id, max_bytes=512)
        chains[chain_id or member.canonical_memory_id] += 1
    return [
        {"chain_id": chain_id, "record_count": count}
        for chain_id, count in sorted(chains.items())
    ]




def _prepare_formal_memory_v3_projection(
    artifact_store: "XingshiFormalArtifactStore",
    payload: XingshiFormalPreparePayload,
    bundle: XingshiFormalMemorySourceBundle,
    *,
    source_bundle_ref: str,
) -> dict[str, Any]:
    organizer_manifest = bundle.organizer_input_manifest
    if organizer_manifest is None:
        raise ValueError("xingshi.formal.memory_source_bundle_invalid")
    primary_members: list[XingshiFormalOrganizerInputManifestMember] = []
    system_members: list[XingshiFormalOrganizerInputManifestMember] = []
    tool_members: list[XingshiFormalOrganizerInputManifestMember] = []
    for member in organizer_manifest.members:
        projection_class = _formal_memory_v3_projection_class(member)
        if projection_class == "tool":
            tool_members.append(member)
        elif projection_class == "system":
            system_members.append(member)
        else:
            primary_members.append(member)

    system_index = _formal_memory_v3_locator_index(
        system_members,
        category="system",
        source_bundle_ref=source_bundle_ref,
    )
    tool_index = _formal_memory_v3_locator_index(
        tool_members,
        category="tool",
        source_bundle_ref=source_bundle_ref,
    )
    system_item: dict[str, Any] | None = None
    if system_members:
        system_item = {
            "section": "system_activity",
            "record_id": "p0system_activity",
            "memory_refs": [],
            "evidence_refs": [system_index["index_ref"]],
            "value": {
                "summary": "系统活动已记录；正文和大载荷未展开。",
                "record_count": len(system_members),
                "exact_locator_ref": system_index["index_ref"],
            },
        }
    primary_items = _formal_memory_v3_primary_p0_items(primary_members)
    # Keep exact tool-thought material frozen once; the ordinary view exposes
    # its metadata only. Its existing canonical memory remains the read alias.
    primary_items.extend(_formal_memory_v3_p0_item(member) for member in tool_members if _formal_memory_v3_is_thought(member))
    if system_item is not None:
        primary_items.append(system_item)
    items, p0_projection = _bounded_p0_projection(
        primary_items,
        _formal_memory_v3_tool_chains(tool_members),
        activity_hint_is_metadata=True,
    )
    for item in items:
        if item["section"] == "tool_activity":
            item["evidence_refs"] = [tool_index["index_ref"]]
    batches = _build_evidence_batches(items, tier="p0")
    _require_whole_record_evidence_batches(batches)
    # No evidence or manifest is persisted until every primary record has
    # proved complete and every staged batch fits the frozen transport limits.
    descriptors = [artifact_store.save_evidence_batch(batch) for batch in batches]
    primary_index = _formal_memory_v3_locator_index(
        primary_members,
        category="primary",
        source_bundle_ref=source_bundle_ref,
    )
    coverage = [
        {
            "organizer_input_seq": member.organizer_input_seq,
            "canonical_memory_id": member.canonical_memory_id,
            "memory_revision": member.memory_revision,
            "member_sha256": member.member_sha256,
        }
        for member in organizer_manifest.members
    ]
    manifest_body = {
        "version": XINGSHI_SOURCE_MANIFEST_VERSION,
        "run_id": payload.run_id,
        "workspace_id": payload.workspace_id,
        "task_kind": payload.task_kind.value,
        "period_key": payload.period_key,
        "source_fingerprint_sha256": payload.source_fingerprint_sha256,
        "target_journal_binding": payload.target_journal_binding.model_dump(mode="json"),
        "timezone_name": payload.timezone_name,
        "window_start_unix_ms": payload.window_start_unix_ms,
        "window_end_exclusive_unix_ms": payload.window_end_exclusive_unix_ms,
        "graph_id": payload.graph_id,
        "graph_hash": payload.graph_hash,
        "binding_version": payload.binding_version,
        "prompt_bundle_hash": payload.prompt_bundle_hash,
        "output_contract_version": payload.output_contract_version,
        "route": payload.route,
        "formal_memory_source_bundle_id": bundle.bundle_id,
        "formal_memory_source_bundle_sha256": bundle.bundle_sha256,
        "organizer_input_manifest_sha256": organizer_manifest.manifest_sha256,
        "organizer_input_cutoffs": {
            "m01_cutoff_seq": organizer_manifest.m01_cutoff_seq,
            "organizer_input_cutoff_seq": (
                organizer_manifest.organizer_input_cutoff_seq
            ),
            "selection_rule_version": organizer_manifest.selection_rule_version,
        },
        "record_coverage_count": len(coverage),
        "record_coverage_sha256": _sha256_json(coverage),
        "source_record_locators": {
            "source_bundle_ref": source_bundle_ref,
            "primary": primary_index,
            "system": system_index,
            "tool": tool_index,
            "suppressed_primary_record_count": 0,
        },
        "batches": sorted(
            descriptors,
            key=lambda item: (str(item["tier"]), int(item["ordinal"])),
        ),
        "p0_projection": p0_projection,
    }
    if bundle.source_selection is not None:
        manifest_body["source_selection"] = bundle.source_selection.model_dump(mode="json")
    manifest_sha256 = _sha256_json(manifest_body)
    manifest = {**manifest_body, "source_manifest_sha256": manifest_sha256}
    manifest_ref, _ = artifact_store.save_source_manifest(manifest)
    reading_receipt = _restricted_reading_view_receipt(
        manifest_ref=manifest_ref,
        manifest_sha256=manifest_sha256,
        manifest=manifest,
    )
    receipt_body = {
        "schema_version": 1,
        "run_id": payload.run_id,
        "period_key": payload.period_key,
        "source_fingerprint_sha256": payload.source_fingerprint_sha256,
        "target_journal_binding": payload.target_journal_binding.model_dump(mode="json"),
        "manifest_ref": manifest_ref,
        "manifest_sha256": manifest_sha256,
        "reading_view": reading_receipt,
    }
    receipt_hash_values = [
        receipt_body["schema_version"],
        receipt_body["run_id"],
        receipt_body["period_key"],
        receipt_body["source_fingerprint_sha256"],
        receipt_body["target_journal_binding"],
        receipt_body["manifest_ref"],
        receipt_body["manifest_sha256"],
        receipt_body["reading_view"],
    ]
    return {
        "receipt_kind": "sidecar_manifest",
        "receipt": {
            **receipt_body,
            "receipt_sha256": _sha256_json(receipt_hash_values),
        },
    }


def prepare_formal_memory_source_projection(
    artifact_store: "XingshiFormalArtifactStore",
    payload: XingshiFormalPreparePayload,
) -> dict[str, Any]:
    wrapper = payload.formal_memory_source_bundle
    if wrapper is None:
        raise ValueError("xingshi.formal.memory_source_bundle_missing")
    bundle = wrapper.frozen_bundle
    source_bundle_ref = (
        f"xingshi-formal-memory-source:{bundle.bundle_id}:{bundle.bundle_sha256}"
    )
    return _prepare_formal_memory_v3_projection(
        artifact_store,
        payload,
        bundle,
        source_bundle_ref=source_bundle_ref,
    )

def prepare_formal_source(
    repository: Any,
    artifact_store: "XingshiFormalArtifactStore",
    payload: XingshiFormalPreparePayload,
) -> dict[str, Any]:
    del repository
    if payload.task_kind in _MANIFEST_SOURCE_TASK_KINDS:
        return prepare_formal_memory_source_projection(artifact_store, payload)
    return prepare_host_business_projection(artifact_store, payload)




def build_frozen_reading_view(
    payload: XingshiFormalSubmitPayload,
    artifact_store: "XingshiFormalArtifactStore",
    *,
    reflection_prompt_state: dict[str, Any] | None = None,
) -> tuple[dict[str, Any], set[str], set[str]]:
    allowed_refs: set[str] = set()
    evidence_refs: set[str] = set()
    if payload.task_kind in _MANIFEST_SOURCE_TASK_KINDS:
        if payload.source_manifest_ref is None:
            raise ValueError("xingshi.formal.source_manifest_ref_missing")
        manifest_sha256 = payload.source_manifest_ref.rsplit(":", 1)[-1]
        if not _SHA256_PATTERN.fullmatch(manifest_sha256):
            raise ValueError("xingshi.formal.source_manifest_ref_invalid")
        manifest = artifact_store.load_source_manifest(
            payload.source_manifest_ref,
            manifest_sha256,
        )
        _validate_manifest_binding(manifest, payload)
        reading_receipt = _restricted_reading_view_receipt(
            manifest_ref=payload.source_manifest_ref,
            manifest_sha256=manifest_sha256,
            manifest=manifest,
        )
        if (
            reading_receipt["projection_policy_id"] != payload.p0_policy_id
            or reading_receipt["receipt_sha256"] != payload.p0_receipt_sha256
            or reading_receipt["projection_sha256"] != payload.source_manifest_sha256
            or int(reading_receipt["tool_ratio_micros"])
            > P0_TOOL_RATIO_HARD_LIMIT_MICROS
        ):
            raise ValueError("xingshi.formal.p0_receipt_mismatch")
        descriptors = {str(item["batch_ref"]): item for item in manifest["batches"]}
        complete_refs = [
            str(item["batch_ref"])
            for item in sorted(
                manifest["batches"],
                key=lambda item: (str(item["tier"]), int(item["ordinal"])),
            )
        ]
        if payload.source_batch_refs != complete_refs:
            raise ValueError("xingshi.formal.memory_source_coverage_incomplete")
        selected: list[dict[str, Any]] = []
        selected_tiers: set[str] = set()
        for batch_ref in payload.source_batch_refs:
            descriptor = descriptors.get(batch_ref)
            if descriptor is None:
                raise ValueError("xingshi.formal.source_batch_unknown")
            batch = artifact_store.load_evidence_batch(batch_ref)
            if (
                batch["batch_sha256"] != descriptor["batch_sha256"]
                or batch["tier"] != descriptor["tier"]
                or _stored_evidence_batch_bytes(batch) != descriptor["stored_bytes"]
            ):
                raise ValueError("xingshi.formal.source_batch_mismatch")
            selected.append(_model_visible_evidence_batch(batch))
            selected_tiers.add(str(batch["tier"]))
            allowed_refs.update(str(value) for value in batch["memory_refs"])
            evidence_refs.update(str(value) for value in batch["evidence_refs"])
        if selected_tiers - {"p0"}:
            raise ValueError("xingshi.formal.expanded_tool_evidence_forbidden")
        reading_view: dict[str, Any] = {
            "version": XINGSHI_FORMAL_READING_VIEW_VERSION,
            "source_kind": "prepared_formal_memory",
            "source_manifest_ref": payload.source_manifest_ref,
            "source_manifest_sha256": payload.source_manifest_sha256,
            "p0_projection_ref": reading_receipt["projection_ref"],
            "p0_projection_sha256": (reading_receipt["projection_sha256"]),
            "p0_receipt_sha256": reading_receipt["receipt_sha256"],
            "period_key": payload.period_key,
            "selected_evidence_batches": selected,
        }
        if manifest.get("source_selection") is not None:
            reading_view["source_selection"] = manifest["source_selection"]
    else:
        bundle = payload.business_source_bundle
        if bundle is None:
            raise ValueError("xingshi.formal.business_source_missing")
        bundle_value = bundle.model_dump(mode="json")
        prepare_payload = XingshiFormalPreparePayload(
            schema_version=1,
            run_id=payload.run_id,
            workspace_id=payload.workspace_id,
            task_kind=payload.task_kind,
            period_key=payload.period_key,
            generation=payload.generation,
            supersedes_run_id=payload.supersedes_run_id,
            supersession_kind=payload.supersession_kind,
            source_fingerprint_sha256=payload.source_fingerprint_sha256,
            timezone_name=payload.timezone_name,
            window_start_unix_ms=payload.window_start_unix_ms,
            window_end_exclusive_unix_ms=payload.window_end_exclusive_unix_ms,
            graph_id="formal-submit-recheck",
            graph_hash=payload.graph_hash,
            binding_version=payload.binding_version,
            prompt_bundle_hash=payload.prompt_bundle_hash,
            output_contract_version=1,
            target_journal_binding=payload.target_journal_binding,
            route={
                "channel_id": payload.channel_id,
                "model_id": payload.model_id,
                "generation": payload.route_generation,
            },
            host_business_bundle={
                "bundle_id": bundle.bundle_id,
                "bundle_sha256": bundle.bundle_sha256,
                "frozen_bundle": bundle_value,
            },
        )
        prepared = prepare_host_business_projection(
            artifact_store,
            prepare_payload,
        )
        reading_receipt = prepared["receipt"]
        if (
            reading_receipt["projection_policy_id"] != payload.p0_policy_id
            or reading_receipt["receipt_sha256"] != payload.p0_receipt_sha256
            or reading_receipt["projection_sha256"] != payload.source_manifest_sha256
        ):
            raise ValueError("xingshi.formal.p0_receipt_mismatch")
        descriptors = {
            str(item["batch_ref"]): item for item in reading_receipt["batches"]
        }
        selected = []
        for batch_ref in payload.source_batch_refs:
            descriptor = descriptors.get(batch_ref)
            if descriptor is None:
                raise ValueError("xingshi.formal.source_batch_unknown")
            batch = artifact_store.load_evidence_batch(batch_ref)
            if (
                batch["batch_sha256"] != descriptor["batch_sha256"]
                or batch["tier"] != "p0"
                or _stored_evidence_batch_bytes(batch) != descriptor["stored_bytes"]
            ):
                raise ValueError("xingshi.formal.source_batch_mismatch")
            selected.append(_model_visible_evidence_batch(batch))
            allowed_refs.update(str(value) for value in batch["memory_refs"])
        reading_view = {
            "version": XINGSHI_FORMAL_READING_VIEW_VERSION,
            "source_kind": "business_source_bundle",
            "source_manifest_sha256": payload.source_manifest_sha256,
            "business_bundle_id": bundle.bundle_id,
            "business_bundle_sha256": bundle.bundle_sha256,
            "p0_projection_ref": reading_receipt["projection_ref"],
            "p0_projection_sha256": reading_receipt["projection_sha256"],
            "p0_receipt_sha256": reading_receipt["receipt_sha256"],
            "selected_evidence_batches": selected,
        }
        if bundle.source_selection is not None:
            reading_view["source_selection"] = bundle.source_selection.model_dump(mode="json")

    reading_view["formal_generation_binding"] = {
        "generation": payload.generation,
        "supersedes_run_id": payload.supersedes_run_id,
        "supersession_kind": payload.supersession_kind,
        "source_fingerprint_sha256": payload.source_fingerprint_sha256,
    }
    reading_view["target_journal_binding"] = payload.target_journal_binding.model_dump(
        mode="json"
    )
    if payload.reflection_task_context is not None:
        reading_view["reflection_task_context"] = (
            payload.reflection_task_context.model_dump(mode="json")
        )
    if payload.reflection_evidence_bundle is not None:
        reflection_evidence = payload.reflection_evidence_bundle.model_dump(mode="json")
        reading_view["reflection_evidence_bundle"] = reflection_evidence
        # Reflection evidence is a separate task-bound input and never widens
        # the business proposal's source authority.
    if payload.relationship_subjects is not None:
        if payload.task_kind != XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION:
            raise ValueError("xingshi.formal.relationship_subjects_not_allowed")
        visible, bindings = _freeze_relationship_subjects(
            payload.relationship_subjects
        )
        reading_view.setdefault("formal_table_views", {})["relationships"] = visible
        reading_view["relationship_subject_bindings"] = bindings
    if payload.formal_table_rows is not None:
        relationship_rows = (
            reading_view.get("formal_table_views", {}).get("relationships")
            if isinstance(reading_view.get("formal_table_views"), dict)
            else None
        )
        visible_tables, table_bindings = _freeze_formal_table_rows(
            payload.formal_table_rows,
            relationship_subject_bindings=reading_view.get(
                "relationship_subject_bindings"
            ),
            relationship_rows=relationship_rows,
        )
        reading_view.setdefault("formal_table_views", {}).update(visible_tables)
        reading_view["formal_table_bindings"] = table_bindings
    reading_view["allowed_source_refs"] = sorted(allowed_refs)
    reading_view["available_evidence_refs"] = sorted(evidence_refs)
    if reflection_prompt_state is not None:
        reading_view["reflection_prompt_state"] = reflection_prompt_state
    reading_view["view_sha256"] = _sha256_json(reading_view)
    return reading_view, allowed_refs, evidence_refs


def _freeze_formal_table_rows(
    value: dict[str, Any],
    *,
    relationship_subject_bindings: Any = None,
    relationship_rows: Any = None,
) -> tuple[dict[str, list[dict[str, Any]]], dict[str, dict[str, int]]]:
    if set(value) - {"events", "organizations", "organization_memberships", "temporary_knowledge"}:
        raise ValueError("xingshi.formal.table_rows_invalid")
    visible: dict[str, list[dict[str, Any]]] = {}
    bindings: dict[str, dict[str, int]] = {}
    definitions = {
        "events": ("event_id", {"summary", "score", "occurred_week"}),
        "organizations": (
            "organization_id",
            {"organization_kind", "title", "perception", "member_count"},
        ),
        "temporary_knowledge": (
            "knowledge_id",
            {"content", "classification_basis", "notes", "tags", "source_refs", "modified_at", "restore_error"},
        ),
    }
    for collection, (id_field, business_fields) in definitions.items():
        rows = value.get(collection, [])
        if not isinstance(rows, list):
            raise ValueError("xingshi.formal.table_rows_invalid")
        visible_rows: list[dict[str, Any]] = []
        private: dict[str, int] = {}
        for raw in rows:
            if not isinstance(raw, dict):
                raise ValueError("xingshi.formal.table_rows_invalid")
            identifier = raw.get("record_id")
            revision = raw.get("revision")
            if (
                not isinstance(identifier, str)
                or not identifier
                or not isinstance(revision, int)
                or isinstance(revision, bool)
                or revision < 1
                or identifier in private
                or (collection == "temporary_knowledge" and raw.get("knowledge_id", identifier) != identifier)
            ):
                raise ValueError("xingshi.formal.table_rows_invalid")
            row = {id_field: identifier}
            row.update(
                {
                    key: raw[key]
                    for key in business_fields
                    if key in raw and raw[key] is not None
                }
            )
            visible_rows.append(row)
            private[identifier] = revision
        visible[collection] = visible_rows
        bindings[collection] = private

    if "organization_memberships" in value:
        rows = value["organization_memberships"]
        if not isinstance(rows, list):
            raise ValueError("xingshi.formal.table_rows_invalid")
        if not isinstance(relationship_subject_bindings, dict) or not isinstance(
            relationship_rows, list
        ):
            raise ValueError("xingshi.formal.membership_subject_binding_invalid")
        aliases_by_person_id: dict[str, list[str]] = defaultdict(list)
        names_by_alias: dict[str, list[str]] = {}
        for alias, binding in relationship_subject_bindings.items():
            if not isinstance(alias, str) or not isinstance(binding, dict):
                raise ValueError("xingshi.formal.membership_subject_binding_invalid")
            person_id = binding.get("person_id")
            if isinstance(person_id, str) and person_id:
                aliases_by_person_id[person_id].append(alias)
        for row in relationship_rows:
            if not isinstance(row, dict):
                raise ValueError("xingshi.formal.membership_subject_binding_invalid")
            alias = row.get("subject_alias")
            names = row.get("names")
            if (
                not isinstance(alias, str)
                or alias not in relationship_subject_bindings
                or not isinstance(names, list)
                or any(not isinstance(name, str) or not name for name in names)
            ):
                raise ValueError("xingshi.formal.membership_subject_binding_invalid")
            names_by_alias[alias] = sorted(set(names))
        if set(names_by_alias) != set(relationship_subject_bindings):
            raise ValueError("xingshi.formal.membership_subject_binding_invalid")

        membership_fields = {
            "record_id",
            "organization_id",
            "organization_title",
            "person_record_id",
            "person_id",
            "objective_identity_attributes",
            "relation_label",
            "notes",
            "other_organizations",
            "updated_at_unix_ms",
        }
        visible_memberships: list[dict[str, Any]] = []
        for raw in rows:
            if not isinstance(raw, dict) or set(raw) != membership_fields:
                raise ValueError("xingshi.formal.table_rows_invalid")
            person_id = raw.get("person_id")
            aliases = (
                aliases_by_person_id.get(person_id, [])
                if isinstance(person_id, str)
                else []
            )
            if len(aliases) != 1:
                raise ValueError("xingshi.formal.membership_subject_binding_invalid")
            alias = aliases[0]
            organization_id = raw.get("organization_id")
            organization_title = raw.get("organization_title")
            relation_label = raw.get("relation_label")
            notes = raw.get("notes")
            other_organizations = raw.get("other_organizations")
            if (
                not isinstance(organization_id, str)
                or not organization_id
                or not isinstance(organization_title, str)
                or not organization_title
                or not isinstance(relation_label, str)
                or not relation_label
                or (notes is not None and (not isinstance(notes, str) or not notes))
                or not isinstance(other_organizations, list)
            ):
                raise ValueError("xingshi.formal.table_rows_invalid")
            safe_other_organizations: list[dict[str, str]] = []
            for other in other_organizations:
                if (
                    not isinstance(other, dict)
                    or set(other) != {"organization_id", "title", "relation_label"}
                    or any(
                        not isinstance(other.get(field), str) or not other[field]
                        for field in ("organization_id", "title", "relation_label")
                    )
                ):
                    raise ValueError("xingshi.formal.table_rows_invalid")
                safe_other_organizations.append(
                    {
                        "organization_id": other["organization_id"],
                        "title": other["title"],
                        "relation_label": other["relation_label"],
                    }
                )
            visible_row: dict[str, Any] = {
                "organization_id": organization_id,
                "organization_title": organization_title,
                "person_subject_alias": alias,
                "person_names": names_by_alias[alias],
                "relation_label": relation_label,
                "other_organizations": safe_other_organizations,
            }
            if notes is not None:
                visible_row["notes"] = notes
            visible_memberships.append(visible_row)
        visible["organization_memberships"] = visible_memberships
    return visible, bindings


def _freeze_relationship_subjects(
    value: dict[str, Any],
) -> tuple[list[dict[str, Any]], dict[str, dict[str, Any]]]:
    if set(value) != {"subjects"} or not isinstance(value["subjects"], list):
        raise ValueError("xingshi.formal.relationship_subjects_invalid")
    subjects = sorted(
        (dict(item) for item in value["subjects"] if isinstance(item, dict)),
        key=lambda item: str(item.get("sort_key", "")),
    )
    if len(subjects) != len(value["subjects"]):
        raise ValueError("xingshi.formal.relationship_subjects_invalid")
    visible: list[dict[str, Any]] = []
    bindings: dict[str, dict[str, Any]] = {}
    channel_ordinal = 0
    for ordinal, subject in enumerate(subjects, start=1):
        expected = {
            "sort_key",
            "candidate_id",
            "person_id",
            "revision",
            "channel_identity_index",
            "current_channel_identity_index",
            "names",
            "current_values",
        }
        if set(subject) != expected:
            raise ValueError("xingshi.formal.relationship_subjects_invalid")
        candidate_id = subject["candidate_id"]
        person_id = subject["person_id"]
        revision = subject["revision"]
        channels = subject["channel_identity_index"]
        current_channels = subject["current_channel_identity_index"]
        names = subject["names"]
        current_values = subject["current_values"]
        if (
            not isinstance(candidate_id, str)
            or not candidate_id
            or (person_id is not None and (not isinstance(person_id, str) or not person_id))
            or ((person_id is None) != (revision is None))
            or (revision is not None and (not isinstance(revision, int) or revision < 1))
            or not isinstance(channels, dict)
            or not isinstance(current_channels, dict)
            or not isinstance(names, list)
            or any(not isinstance(name, str) or not name for name in names)
            or not isinstance(current_values, dict)
        ):
            raise ValueError("xingshi.formal.relationship_subjects_invalid")
        if "channel_identities" in current_values:
            raw_details = current_values["channel_identities"]
            if not isinstance(raw_details, dict):
                raise ValueError("xingshi.formal.relationship_subjects_invalid")
            details = {key: ChannelIdentityDetails.model_validate(group) for key, group in raw_details.items()}
            if details:
                validate_channel_identity_groups(details, current_channels if person_id is not None else channels)
        alias = f"P{ordinal:06d}"
        visible_channels: list[dict[str, Any]] = []
        channel_aliases: dict[str, dict[str, Any]] = {}
        for key, channel_value in sorted(channels.items()):
            if not isinstance(key, str) or not key or not isinstance(channel_value, str) or not channel_value:
                raise ValueError("xingshi.formal.relationship_subjects_invalid")
            channel_ordinal += 1
            channel_alias = f"C{channel_ordinal:06d}"
            attached = current_channels.get(key) == channel_value
            visible_channels.append(
                {
                    "channel_alias": channel_alias,
                    "identity_hint": channel_value,
                    "attached": attached,
                }
            )
            channel_aliases[channel_alias] = {
                "key": key,
                "value": channel_value,
                "attached": attached,
            }
        visible.append(
            {
                "subject_alias": alias,
                "names": sorted(set(names)),
                "channel_identities": visible_channels,
                "existing_person": person_id is not None,
                "can_stage_relationship": True,
                "current_values": _model_visible_formal_value(current_values),
            }
        )
        bindings[alias] = {
            "candidate_id": candidate_id,
            "person_id": person_id,
            "expected_revision": revision,
            "channel_identity_index": channels,
            "current_channel_identity_index": current_channels,
            "channel_identity_aliases": channel_aliases,
            "channel_identities": current_values.get("channel_identities", {}),
        }
    return visible, bindings


def _model_visible_evidence_batch(batch: dict[str, Any]) -> dict[str, Any]:
    """Remove transport-integrity fields after the host has verified them."""

    records: list[dict[str, Any]] = []
    for fragment in batch["fragments"]:
        allowed_source_refs = sorted(
            {str(value) for value in fragment["memory_refs"]}
        )
        record = {
            "fragment_index": fragment["fragment_index"],
            "fragment_count": fragment["fragment_count"],
            "text": fragment["text"],
            "allowed_source_refs": allowed_source_refs,
        }
        record_id = str(fragment["record_id"])
        if record_id in allowed_source_refs:
            record["memory_ref"] = record_id
        else:
            # System/tool activity summaries are structural context, not
            # persisted memories that may back an organizing proposal.
            record["metadata_id"] = record_id
        records.append(record)
    return {
        "version": batch["version"],
        "tier": batch["tier"],
        "ordinal": batch["ordinal"],
        "records": records,
    }

_MODEL_HIDDEN_FORMAL_KEYS = {
    "account_key",
    "artifact_ref",
    "binding_version",
    "formal_memory_source_bundle_id",
    "graph_id",
    "input_ref",
    "job_id",
    "output_contract_version",
    "origin_run_id",
    "p0_policy_id",
    "route",
    "relationship_subject_bindings",
    "formal_table_bindings",
    "revision",
    "expected_revision",
    "run_id",
    "source_manifest_ref",
    "source_record_locators",
    "step_id",
    "workspace_id",
}
_MODEL_SOURCE_REF_SCALAR_KEYS = {"memory_ref"}
_MODEL_SOURCE_REF_LIST_KEYS = {
    "allowed_source_refs",
    "memory_refs",
    "source_refs",
}


def _model_visible_formal_value(value: Any) -> Any:
    if isinstance(value, list):
        return [_model_visible_formal_value(item) for item in value]
    if not isinstance(value, dict):
        return value
    projected: dict[str, Any] = {}
    for key, item in value.items():
        normalized = key.casefold()
        if (
            key.startswith("_validation_")
            or key in _MODEL_HIDDEN_FORMAL_KEYS
            or "hash" in normalized
            or "sha256" in normalized
        ):
            continue
        projected[key] = _model_visible_formal_value(item)
    return projected


def _model_visible_source_selection(
    selection: Any,
    *,
    selected_page_count: int,
) -> dict[str, Any]:
    """Expose only bounded selection metadata to the model-facing view."""

    if not isinstance(selection, dict):
        return {}
    source_ids = selection.get("source_ids")
    requested_source_count = len(source_ids) if isinstance(source_ids, list) else 0
    has_explicit_selection = bool(
        requested_source_count
        or selection.get("start_at") is not None
        or selection.get("end_before") is not None
    )
    summary: dict[str, Any] = {
        "requested_source_count": requested_source_count,
        "selection_applied": bool(has_explicit_selection and selected_page_count),
    }
    for field in ("start_at", "end_before"):
        value = selection.get(field)
        if value is not None:
            summary[field] = value
    return summary


def _source_ref_alias_maps(
    allowed_source_refs: Iterable[str],
) -> tuple[dict[str, str], dict[str, str]]:
    """Build the stable, model-facing names for one frozen source set."""

    canonical_refs = sorted({str(value) for value in allowed_source_refs})
    canonical_ref_set = set(canonical_refs)
    long_refs = [
        value for value in canonical_refs if len(value.encode("utf-8")) > 24
    ]
    long_ref_set = set(long_refs)
    prefix = "source_"
    while any(
        f"{prefix}{index:06d}" in canonical_ref_set
        for index in range(1, len(long_refs) + 1)
    ):
        prefix = f"source_{prefix}"
    canonical_to_alias = {
        value: value for value in canonical_refs if value not in long_ref_set
    }
    canonical_to_alias.update(
        {
            canonical_ref: f"{prefix}{index:06d}"
            for index, canonical_ref in enumerate(long_refs, start=1)
        }
    )
    return canonical_to_alias, {
        alias: canonical_ref for canonical_ref, alias in canonical_to_alias.items()
    }


def _replace_model_source_refs(
    value: Any,
    canonical_to_alias: dict[str, str],
    *,
    field_name: str | None = None,
) -> Any:
    if isinstance(value, str) and (
        field_name in _MODEL_SOURCE_REF_SCALAR_KEYS
        or field_name in _MODEL_SOURCE_REF_LIST_KEYS
    ):
        return canonical_to_alias.get(value, value)
    if isinstance(value, list):
        if field_name in _MODEL_SOURCE_REF_LIST_KEYS:
            return [
                canonical_to_alias[item]
                for item in value
                if isinstance(item, str) and item in canonical_to_alias
            ]
        return [
            _replace_model_source_refs(
                item,
                canonical_to_alias,
                field_name=field_name,
            )
            for item in value
        ]
    if not isinstance(value, dict):
        return value
    return {
        key: _replace_model_source_refs(
            item,
            canonical_to_alias,
            field_name=key,
        )
        for key, item in value.items()
    }




def _structure_model_visible_evidence_text(
    projected: dict[str, Any],
    canonical_to_alias: dict[str, str],
) -> None:
    """Reassemble host JSON fragments before projecting their reference fields."""

    batches = projected.get("selected_evidence_batches")
    if not isinstance(batches, list):
        return
    groups: dict[tuple[str, str], list[tuple[int, int, dict[str, Any]]]] = (
        defaultdict(list)
    )
    for batch_index, batch in enumerate(batches):
        if not isinstance(batch, dict) or not isinstance(batch.get("records"), list):
            continue
        for record_index, record in enumerate(batch["records"]):
            if not isinstance(record, dict):
                continue
            if isinstance(record.get("memory_ref"), str):
                key = ("memory_ref", record["memory_ref"])
            elif isinstance(record.get("metadata_id"), str):
                key = ("metadata_id", record["metadata_id"])
            else:
                continue
            groups[key].append((batch_index, record_index, record))

    replacements: dict[tuple[int, int], dict[str, Any]] = {}
    removals: set[tuple[int, int]] = set()
    for locations in groups.values():
        ordered = sorted(
            locations,
            key=lambda item: int(item[2].get("fragment_index") or 0),
        )
        fragment_count = int(ordered[0][2].get("fragment_count") or 0)
        if (
            fragment_count != len(ordered)
            or [int(item[2].get("fragment_index") or 0) for item in ordered]
            != list(range(1, fragment_count + 1))
            or any(
                int(item[2].get("fragment_count") or 0) != fragment_count
                or not isinstance(item[2].get("text"), str)
                for item in ordered
            )
        ):
            raise ValueError("xingshi.formal.evidence_record_incomplete")
        try:
            structured = json.loads("".join(str(item[2]["text"]) for item in ordered))
        except (TypeError, ValueError, json.JSONDecodeError):
            # Older frozen views may contain plain text instead of host JSON.
            continue
        if not isinstance(structured, dict):
            continue
        first_location = (ordered[0][0], ordered[0][1])
        first = {
            key: value
            for key, value in ordered[0][2].items()
            if key not in {"fragment_index", "fragment_count", "text"}
        }
        # The enclosing projection performs source-alias replacement once after
        # reassembly.  Project only hidden fields here; replacing aliases twice
        # would discard already-shortened refs from list-valued source fields.
        first["content"] = _model_visible_formal_value(structured)
        replacements[first_location] = first
        removals.update((item[0], item[1]) for item in ordered[1:])

    for batch_index, batch in enumerate(batches):
        if not isinstance(batch, dict) or not isinstance(batch.get("records"), list):
            continue
        batch["records"] = [
            replacements.get((batch_index, record_index), record)
            for record_index, record in enumerate(batch["records"])
            if (batch_index, record_index) not in removals
        ]


def _split_model_visible_source_record(record: dict[str, Any], *, page_budget_bytes: int = MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES) -> list[dict[str, Any]]:
    record_budget = page_budget_bytes - 2 * 1024
    content_serialized = "content" in record
    if content_serialized:
        record = {
            key: value
            for key, value in record.items()
            if key not in {"source_fragment_index", "source_fragment_count"}
        }
    if len(_canonical_json(record).encode("utf-8")) <= record_budget:
        return [record]

    split_record = dict(record)
    if content_serialized:
        text = _canonical_json(split_record.pop("content"))
    else:
        text = split_record.pop("text", None)
    if not isinstance(text, str):
        raise ValueError("xingshi.formal.model_source_record_too_large")

    source_fragment_index = split_record.pop("fragment_index", None)
    source_fragment_count = split_record.pop("fragment_count", None)
    # Reassembled content has no remaining one-to-one original-fragment order.
    if content_serialized:
        source_fragment_index = None
        source_fragment_count = None
    sizing_record = {
        **split_record,
        "fragment_index": 999999,
        "fragment_count": 999999,
        "text": "",
    }
    if source_fragment_index is not None:
        sizing_record["source_fragment_index"] = source_fragment_index
    if source_fragment_count is not None:
        sizing_record["source_fragment_count"] = source_fragment_count
    if content_serialized:
        sizing_record["content_serialized_json"] = True
    text_budget = record_budget - len(
        _canonical_json(sizing_record).encode("utf-8")
    )
    if text_budget < 256:
        raise ValueError("xingshi.formal.model_source_record_too_large")
    while text_budget >= 256:
        chunks = _utf8_chunks(text, text_budget)
        result = []
        for index, chunk in enumerate(chunks, start=1):
            item = {
                **split_record,
                "fragment_index": index,
                "fragment_count": len(chunks),
                "text": chunk,
            }
            if source_fragment_index is not None:
                item["source_fragment_index"] = source_fragment_index
            if source_fragment_count is not None:
                item["source_fragment_count"] = source_fragment_count
            if content_serialized:
                item["content_serialized_json"] = True
            result.append(item)
        if all(len(_canonical_json(item).encode("utf-8")) <= record_budget for item in result):
            return result
        text_budget //= 2
    raise ValueError("xingshi.formal.model_source_record_too_large")


def _paginate_model_visible_evidence_batches(projected: dict[str, Any], *, page_budget_bytes: int = MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES) -> None:
    batches = projected.get("selected_evidence_batches")
    if not isinstance(batches, list):
        return

    pages: list[dict[str, Any]] = []
    for batch in batches:
        if not isinstance(batch, dict) or not isinstance(batch.get("records"), list):
            continue
        metadata = {key: value for key, value in batch.items() if key != "records"}
        records = [
            part
            for record in batch["records"]
            if isinstance(record, dict)
            for part in _split_model_visible_source_record(record, page_budget_bytes=page_budget_bytes)
        ]
        if not records:
            pages.append({**metadata, "ordinal": len(pages) + 1, "records": []})
            continue
        current: list[dict[str, Any]] = []
        for record in records:
            candidate = {
                **metadata,
                "ordinal": len(pages) + 1,
                "records": [*current, record],
            }
            if (
                current
                and len(_canonical_json(candidate).encode("utf-8"))
                > page_budget_bytes
            ):
                completed_page = {
                    **metadata,
                    "ordinal": len(pages) + 1,
                    "records": current,
                }
                if (
                    len(_canonical_json(completed_page).encode("utf-8"))
                    > page_budget_bytes
                ):
                    raise ValueError("xingshi.formal.model_source_page_too_large")
                pages.append(completed_page)
                current = [record]
            else:
                current.append(record)
        page = {**metadata, "ordinal": len(pages) + 1, "records": current}
        if len(_canonical_json(page).encode("utf-8")) > page_budget_bytes:
            raise ValueError("xingshi.formal.model_source_page_too_large")
        pages.append(page)

    projected["selected_evidence_batches"] = pages


def _source_head_tail_value(text: str, aliases: list[str]) -> dict[str, Any]:
    raw = text.encode("utf-8")
    head = raw[:2048].decode("utf-8", errors="ignore")
    tail = raw[-2048:].decode("utf-8", errors="ignore")
    return {
        "projection_kind": "head_tail", "complete": False,
        "total_utf8_bytes": len(raw), "head": head, "tail": tail,
        "head_end_offset": len(head.encode("utf-8")),
        "tail_start_offset": len(raw) - len(tail.encode("utf-8")),
        "omitted_utf8_bytes": len(raw) - len(head.encode("utf-8")) - len(tail.encode("utf-8")),
        "exact_read": {"action": "read", "source_alias": aliases[0], "page": 0} if aliases else None,
    }


def _head_tail_model_sources(projected: dict[str, Any]) -> None:
    legacy: dict[tuple[str, str], list[dict[str, Any]]] = defaultdict(list)
    for batch in projected.get("selected_evidence_batches") or []:
        for record in batch.get("records") or []:
            if "content" not in record and isinstance(record.get("text"), str):
                key = (str(record.get("memory_ref") or ""), str(record.get("metadata_id") or ""))
                if any(key):
                    legacy[key].append(record)
    removed: set[int] = set()
    for records in legacy.values():
        ordered = sorted(records, key=lambda item: int(item["fragment_index"]))
        text = "".join(item["text"] for item in ordered)
        if len(text.encode("utf-8")) > MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES // 2:
            ordered[0]["content"] = _source_head_tail_value(text, ordered[0].get("allowed_source_refs") or [])
            for field in ("text", "fragment_index", "fragment_count"):
                ordered[0].pop(field, None)
            removed.update(id(item) for item in ordered[1:])
    for batch in projected.get("selected_evidence_batches") or []:
        batch["records"] = [record for record in batch.get("records") or [] if id(record) not in removed]
        for record in batch.get("records") or []:
            content = record.get("content")
            if not isinstance(content, dict):
                continue
            text = _canonical_json(content)
            raw = text.encode("utf-8")
            value = content.get("value")
            if isinstance(value, dict) and value.get("model_output_kind") == "tool":
                record["content"] = {
                    "section": content.get("section"),
                    "value": {key: item for key, item in value.items() if key != "thought"},
                    "projection_kind": "tool_metadata_index",
                    "complete": False,
                    "total_utf8_bytes": len(raw),
                    "exact_read": {"action": "read", "source_alias": (record.get("allowed_source_refs") or [None])[0], "page": 0},
                }
                continue
            if len(raw) <= MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES // 2:
                continue
            aliases = record.get("allowed_source_refs") or []
            record["content"] = _source_head_tail_value(text, aliases)


def _model_visible_formal_reading_view(
    reading_view: dict[str, Any], *, compact: bool = True,
    page_budget_bytes: int = MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES,
) -> dict[str, Any]:
    projected = _model_visible_formal_value(reading_view)
    target = reading_view.get("target_journal_binding")
    if isinstance(target, dict):
        snapshot = target.get("snapshot")
        if isinstance(snapshot, dict):
            projected["target_journal_binding"] = {
                "snapshot": {
                    key: _model_visible_formal_value(item)
                    for key, item in snapshot.items()
                    if key not in {"journal_id", "origin_run_id", "revision"}
                }
            }
        else:
            projected["target_journal_binding"] = {"snapshot": None}
    canonical_to_alias, _ = _source_ref_alias_maps(
        reading_view.get("allowed_source_refs") or []
    )
    _structure_model_visible_evidence_text(projected, canonical_to_alias)
    projected = _replace_model_source_refs(projected, canonical_to_alias)
    if compact:
        _head_tail_model_sources(projected)
    _paginate_model_visible_evidence_batches(projected, page_budget_bytes=page_budget_bytes)
    if "source_selection" in reading_view:
        projected["source_selection"] = _model_visible_source_selection(
            reading_view.get("source_selection"),
            selected_page_count=len(projected.get("selected_evidence_batches") or []),
        )
    return projected


_FORMAL_LONG_TASK_STEP_KINDS = {
    XingshiFormalStepKind.DAILY_EVENT,
    XingshiFormalStepKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE,
    XingshiFormalStepKind.DAILY_RELATIONSHIP_AND_ORGANIZATION,
    XingshiFormalStepKind.WEEKLY_JOURNAL_WRITE,
    XingshiFormalStepKind.MONTHLY_JOURNAL_WRITE,
    XingshiFormalStepKind.YEARLY_JOURNAL_WRITE,
}


def _formal_long_task_rules(task_kind: XingshiFormalTaskKind) -> str:
    from .formal_task_guidance import formal_task_goal

    return formal_task_goal(task_kind.value)


FORMAL_TASK_BOUNDARY_REQUIREMENTS_VERSION = "2026-10-15.autonomous.v2"


def _formal_source_end_notice(*, whole_source: bool, no_content: bool = False) -> str:
    if whole_source:
        prefix = "没有更多来源内容，无需继续请求后续页。" if no_content else "本次来源已到末尾。"
        return prefix + "需要的工作完成后，可清理当前任务账本并调用 xingshi_formal_finish 结束整理；来源到末尾本身不是业务完成回执。"
    prefix = "这条记忆没有更多内容，无需继续请求后续片段。" if no_content else "这条记忆无后续片段。"
    return prefix + "这不代表本任务全部来源结束；整体工作完成后，可清理当前任务账本并调用 xingshi_formal_finish。"


def formal_task_boundary_requirements(task_kind: str) -> str:
    from .formal_task_guidance import FORMAL_TASK_COMMON_GUIDANCE

    kind = XingshiFormalTaskKind(task_kind)
    return FORMAL_TASK_COMMON_GUIDANCE + "\n本任务目标：" + _formal_long_task_rules(kind)


def _build_formal_long_task_prompt(
    payload: XingshiFormalSubmitPayload,
    reading_view: dict[str, Any],
) -> str:
    from .formal_task_guidance import (
        FORMAL_JOURNAL_GUIDANCE,
        FORMAL_TASK_COMMON_GUIDANCE,
    )

    projected = _model_visible_formal_reading_view(reading_view)
    batches = list(projected.get("selected_evidence_batches") or [])
    source_overview = {
        "source_kind": projected.get("source_kind"),
        "page_count": len(batches),
        "initial_pages": [0] if batches else [],
        "record_fragment_count": sum(
            len(batch.get("records") or [])
            for batch in batches
            if isinstance(batch, dict)
        ),
        "source_selection": projected.get("source_selection"),
        "target_journal": projected.get("target_journal_binding"),
    }
    fillable_tables = {
        XingshiFormalTaskKind.DAILY_EVENT: ["events"],
        XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE: [
            "cognitions", "temporary_knowledge",
        ],
        XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION: [
            "relationships", "organizations", "organization_memberships",
        ],
        XingshiFormalTaskKind.WEEKLY_JOURNAL: ["journals"],
        XingshiFormalTaskKind.MONTHLY_JOURNAL: ["journals"],
        XingshiFormalTaskKind.YEARLY_JOURNAL: ["journals"],
    }[payload.task_kind]
    reflection_reference = None
    if payload.task_kind == XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE:
        context = projected.get("reflection_task_context")
        evidence = projected.get("reflection_evidence_bundle")
        if isinstance(context, dict):
            preview = context.get("preview")
            target = preview.get("target") if isinstance(preview, dict) else None
            reflection_reference = {
                "eligibility": context.get("eligibility"),
                "target_blank": preview.get("blank") if isinstance(preview, dict) else None,
                "target_modified_at": target.get("modified_at") if isinstance(target, dict) else None,
                "score_available": context.get("eligibility") == "due",
                "evidence_record_count": evidence.get("record_count") if isinstance(evidence, dict) else 0,
                "evidence_page_count": len(evidence.get("p0_batches") or []) if isinstance(evidence, dict) else 0,
                "task_tool": "xingshi_formal_reflection",
            }
    sections = [
        FORMAL_TASK_COMMON_GUIDANCE,
        "这是无人值守任务，不请求用户补充信息或等待用户交互。三类日整理不为每张表凑结果，"
        "没有应写变化时可用 xingshi_formal_finish 形成合法无变更结果；周期日记则必须填写一条"
        "诚实的日记，空材料也不是无变更或失败。确实无法完成时如实结束，不猜造内容。"
        "续跑可用 review 查看草案；finished=true 表示已封存，不重新填写。",
        "本任务工具：xingshi_formal_source 读取来源、表单与现有记录；xingshi_formal_stage "
        "填写或撤回草案；xingshi_formal_review 按需查看草案；xingshi_formal_finish 封存成果。"
        "stage 的 action、collection 与表单业务字段处于同一层，不创建 item 包装对象；"
        "数组直接用 JSON 数组。action=remove 只撤回当前草案行，不删除已保存的业务记录。",
        "有来源时第 0 页已直接提供；page_count=N 时有效页是 0 到 N-1，不必请求第 N 页。"
        "初始页 allowed_source_refs 与 page/read 返回的 source_alias 都能用于后续 read/stage，"
        "来源选择摘要不是别名。材料标记 head_tail、complete=false、too_long、"
        "context_budget_exceeded 或 truncated 时，只表示部分原文未展示。需要其中省略的内容时，"
        "使用更细分页或来源精读取得原文，不把缺失内容当作事实；不必为舍弃的低价值候选"
        "补齐所有细节。继续精读时保留 read_request 或 next_read_request 给出的 page_bytes "
        "和位置，避免把分页片段错接。",
        f"任务范围：{_canonical_json({'task_kind': payload.task_kind.value, 'period_key': payload.period_key, 'fillable_tables': fillable_tables})}",
        f"本任务目标：{_formal_long_task_rules(payload.task_kind)}",
    ]
    if fillable_tables == ["journals"]:
        sections.append(FORMAL_JOURNAL_GUIDANCE)
    if payload.task_kind == XingshiFormalTaskKind.YEARLY_JOURNAL:
        sections.append(
            f"本期年记归属{payload.period_key}年，回顾{_yearly_source_year_key(payload.period_key, True)}年，"
            f"展望{payload.period_key}年。成果期间是所属年份，不是回顾材料的年份。"
        )
    if reflection_reference is not None:
        sections.append(
            "本次认知任务的 self_reflection_reference："
            + _canonical_json(reflection_reference)
            + "。正文与分页材料通过 xingshi_formal_reflection 获取，由你自行安排处理。"
        )
    sections.extend([
        f"来源概览：{_canonical_json(source_overview)}",
        f"初始来源页：{_canonical_json(batches[:1])}",
    ])
    if len(batches) <= 1:
        sections.append(_formal_source_end_notice(whole_source=True, no_content=not batches))
    prompt = "\n\n".join(sections)
    if len(prompt.encode("utf-8")) > MAX_FORMAL_PROMPT_BYTES:
        raise ValueError("xingshi.formal.prompt_too_large")
    return prompt


def build_formal_prompt(
    payload: XingshiFormalSubmitPayload,
    reading_view: dict[str, Any],
) -> str:
    return _build_formal_long_task_prompt(payload, reading_view)

def formal_input_sha256(
    payload: XingshiFormalSubmitPayload,
    reading_view: dict[str, Any],
) -> str:
    value = {
        "job_id": payload.job_id,
        "run_id": payload.run_id,
        "step_id": payload.step_id,
        "attempt": payload.attempt,
        "workspace_id": payload.workspace_id,
        "actor_id": payload.actor_id,
        "task_kind": payload.task_kind.value,
        "period_key": payload.period_key,
        "timezone_name": payload.timezone_name,
        "window_start_unix_ms": payload.window_start_unix_ms,
        "window_end_exclusive_unix_ms": (payload.window_end_exclusive_unix_ms),
        "step_kind": payload.step_kind.value,
        "graph_hash": payload.graph_hash,
        "binding_version": payload.binding_version,
        "prompt_bundle_hash": payload.prompt_bundle_hash,
        "output_contract_version": payload.output_contract_version,
        "source_manifest_sha256": payload.source_manifest_sha256,
        "p0_policy_id": payload.p0_policy_id,
        "p0_receipt_sha256": payload.p0_receipt_sha256,
        "channel_id": payload.channel_id,
        "model_id": payload.model_id,
        "route_generation": payload.route_generation,
        "source_manifest_ref": payload.source_manifest_ref,
        "source_batch_refs": payload.source_batch_refs,
        "reading_view_sha256": reading_view["view_sha256"],
    }
    return _sha256_json(value)


def formal_continuation_binding_sha256(
    payload: XingshiFormalSubmitPayload,
    reading_view: dict[str, Any],
) -> str:
    """Bind retries to identical model input while excluding physical attempts."""

    value = payload.model_dump(mode="json", exclude={"attempt", "continuation_source_beichen_run_id"})
    value["reading_view_sha256"] = reading_view["view_sha256"]
    return _sha256_json(value)


def formal_deduplication_key(
    payload: XingshiFormalSubmitPayload,
    input_sha256: str,
) -> str:
    return f"xsf:{payload.job_id}:{payload.step_id}:a{payload.attempt}:{input_sha256}"


def build_formal_inbound_event(
    payload: XingshiFormalSubmitPayload,
    *,
    prompt: str,
    input_sha256: str,
    reading_view_sha256: str,
    continuation_source_beichen_run_id: str | None = None,
    occurred_at: datetime | None = None,
) -> InboundEvent:
    timestamp = occurred_at or utc_now()
    deduplication_key = formal_deduplication_key(payload, input_sha256)
    schedule_digest = hashlib.sha256(deduplication_key.encode("utf-8")).hexdigest()[:32]
    session_digest = hashlib.sha256(
        f"{payload.workspace_id}\0{payload.job_id}".encode("utf-8")
    ).hexdigest()[:32]
    formal_long_task = payload.step_kind in _FORMAL_LONG_TASK_STEP_KINDS
    continuation_binding_sha256 = formal_continuation_binding_sha256(
        payload,
        {"view_sha256": reading_view_sha256},
    )
    metadata = {
        "memory_policy": "audit_only",
        "context_policy": "formal_input_only",
        "tool_policy": "formal_long_task" if formal_long_task else "formal_no_tools",
        "workspace_id": payload.workspace_id,
        "formal_artifact_owner_id": payload.actor_id,
        "model_route_frozen": True,
        "reply_policy": "formal_outbox_only",
        "formal_job_id": payload.job_id,
        "formal_run_id": payload.run_id,
        "formal_step_id": payload.step_id,
        "formal_step_kind": payload.step_kind.value,
        "formal_task_kind": payload.task_kind.value,
        "formal_period_key": payload.period_key,
        "formal_timezone_name": payload.timezone_name,
        "formal_window_start_unix_ms": payload.window_start_unix_ms,
        "formal_window_end_exclusive_unix_ms": (payload.window_end_exclusive_unix_ms),
        "formal_generation": payload.generation,
        "formal_supersedes_run_id": payload.supersedes_run_id,
        "formal_supersession_kind": payload.supersession_kind,
        "formal_source_fingerprint_sha256": (payload.source_fingerprint_sha256),
        "formal_target_journal_binding_sha256": (
            target_journal_binding_sha256(payload.target_journal_binding)
        ),
        "formal_attempt": payload.attempt,
        "formal_input_sha256": input_sha256,
        "formal_continuation_binding_sha256": continuation_binding_sha256,
        "formal_reading_view_sha256": reading_view_sha256,
        "formal_source_manifest_sha256": payload.source_manifest_sha256,
        "formal_p0_policy_id": payload.p0_policy_id,
        "formal_p0_receipt_sha256": payload.p0_receipt_sha256,
        "formal_source_manifest_ref": payload.source_manifest_ref,
        "formal_source_batch_refs": payload.source_batch_refs,
        "formal_output_contract_version": payload.output_contract_version,
        "formal_route_generation": payload.route_generation,
    }
    if continuation_source_beichen_run_id is not None:
        metadata["formal_continuation_source_beichen_run_id"] = (
            continuation_source_beichen_run_id
        )
    return InboundEvent(
        deduplication_key=deduplication_key,
        event_type=EventType.SCHEDULED_TASK_TRIGGER,
        occurred_at=timestamp,
        source=SourceContext(
            adapter=XINGSHI_FORMAL_ADAPTER,
            instance_id=XINGSHI_FORMAL_INSTANCE,
            module_id="xingshi_graph",
            external_event_id=deduplication_key,
            metadata=metadata,
        ),
        actor=ActorReference(
            kind=ActorKind.SERVICE,
            external_id=payload.actor_id,
            display_name="Xingshi Formal Analysis",
            metadata={"workspace_id": payload.workspace_id},
        ),
        session=SessionContext(
            session_id=f"xsf_{session_digest}",
            scope=SessionScope.INTERNAL,
            external_id=payload.job_id,
            thread_id=payload.step_id,
            metadata={
                "workspace_id": payload.workspace_id,
                "period_key": payload.period_key,
                "timezone_name": payload.timezone_name,
                "window_start_unix_ms": payload.window_start_unix_ms,
                "window_end_exclusive_unix_ms": (payload.window_end_exclusive_unix_ms),
            },
        ),
        reply_target=ReplyTarget(
            adapter=XINGSHI_FORMAL_ADAPTER,
            instance_id=XINGSHI_FORMAL_INSTANCE,
            address={
                "job_id": payload.job_id,
                "run_id": payload.run_id,
                "step_id": payload.step_id,
                "attempt": payload.attempt,
                "input_sha256": input_sha256,
                "generation": payload.generation,
                "source_fingerprint_sha256": (payload.source_fingerprint_sha256),
                "timezone_name": payload.timezone_name,
                "window_start_unix_ms": payload.window_start_unix_ms,
                "window_end_exclusive_unix_ms": (payload.window_end_exclusive_unix_ms),
            },
            metadata={"output_contract_version": payload.output_contract_version},
        ),
        execution=ExecutionContext(
            control_mode=ControlMode.PROJECT,
            model_route=ModelRoute(
                channel_id=payload.channel_id,
                model_id=payload.model_id,
                route_name="xingshi_formal_frozen",
            ),
        ),
        payload=ScheduledTaskTriggerPayload(
            schedule_id=f"sched_{schedule_digest}",
            scheduled_for=timestamp,
            content=[TextContentPart(text=prompt)],
            metadata={
                "task_kind": payload.task_kind.value,
                "period_key": payload.period_key,
                "timezone_name": payload.timezone_name,
                "window_start_unix_ms": payload.window_start_unix_ms,
                "window_end_exclusive_unix_ms": (payload.window_end_exclusive_unix_ms),
                "step_kind": payload.step_kind.value,
                "graph_hash": payload.graph_hash,
                "binding_version": payload.binding_version,
                "prompt_bundle_hash": payload.prompt_bundle_hash,
            },
        ),
        metadata={
            "formal_analysis": True,
            "formal_run_id": payload.run_id,
            "formal_input_sha256": input_sha256,
            "formal_timezone_name": payload.timezone_name,
            "formal_window_start_unix_ms": payload.window_start_unix_ms,
            "formal_window_end_exclusive_unix_ms": (
                payload.window_end_exclusive_unix_ms
            ),
        },
    )


def validate_formal_run_record(
    record: Any,
    job_ref: XingshiFormalJobRef,
) -> None:
    event = record.root_event
    metadata = event.source.metadata
    expected = {
        "adapter": XINGSHI_FORMAL_ADAPTER,
        "instance_id": XINGSHI_FORMAL_INSTANCE,
        "job_id": job_ref.job_id,
        "run_id": job_ref.run_id,
        "step_id": job_ref.step_id,
        "attempt": job_ref.attempt,
        "timezone_name": job_ref.timezone_name,
        "window_start_unix_ms": job_ref.window_start_unix_ms,
        "window_end_exclusive_unix_ms": (job_ref.window_end_exclusive_unix_ms),
        "generation": job_ref.generation,
        "supersedes_run_id": job_ref.supersedes_run_id,
        "supersession_kind": job_ref.supersession_kind,
        "source_fingerprint_sha256": job_ref.source_fingerprint_sha256,
        "target_journal_binding_sha256": (job_ref.target_journal_binding_sha256),
        "input_sha256": job_ref.input_sha256,
    }
    actual = {
        "adapter": event.source.adapter,
        "instance_id": event.source.instance_id,
        "job_id": metadata.get("formal_job_id"),
        "run_id": metadata.get("formal_run_id"),
        "step_id": metadata.get("formal_step_id"),
        "attempt": metadata.get("formal_attempt"),
        "timezone_name": metadata.get("formal_timezone_name"),
        "window_start_unix_ms": metadata.get("formal_window_start_unix_ms"),
        "window_end_exclusive_unix_ms": metadata.get(
            "formal_window_end_exclusive_unix_ms"
        ),
        "generation": metadata.get("formal_generation"),
        "supersedes_run_id": metadata.get("formal_supersedes_run_id"),
        "supersession_kind": metadata.get("formal_supersession_kind"),
        "source_fingerprint_sha256": metadata.get("formal_source_fingerprint_sha256"),
        "target_journal_binding_sha256": metadata.get(
            "formal_target_journal_binding_sha256"
        ),
        "input_sha256": metadata.get("formal_input_sha256"),
    }
    if actual != expected:
        raise ValueError("xingshi.formal.job_mismatch")


def validate_task_bound_reflection_draft(
    draft: XingshiTaskBoundReflectionDraft | dict[str, Any],
    *,
    context: XingshiReflectionTaskContext | dict[str, Any],
) -> XingshiTaskBoundReflectionDraft:
    bound = (
        XingshiTaskBoundReflectionDraft.model_validate(draft)
        if isinstance(draft, dict)
        else draft
    )
    frozen = (
        XingshiReflectionTaskContext.model_validate(context)
        if isinstance(context, dict)
        else context
    )
    if (
        bound.preview_receipt_sha256
        != frozen.preview.preview_receipt_sha256
        or bound.evidence_coverage_sha256
        != frozen.evidence_coverage_sha256
    ):
        raise ValueError("xingshi.formal.self_reflection_binding_mismatch")
    return bound


def materialize_task_bound_reflection_result(
    draft: XingshiTaskBoundReflectionDraft | dict[str, Any],
    *,
    context: XingshiReflectionTaskContext | dict[str, Any],
    prepare_receipt: XingshiReflectionPrepareReceipt | dict[str, Any],
    prompt_state: dict[str, Any] | None,
) -> XingshiReflectionResult:
    """Bind a semantic task-form decision to the current reflection receipt."""
    bound = validate_task_bound_reflection_draft(draft, context=context)
    receipt = (
        XingshiReflectionPrepareReceipt.model_validate(prepare_receipt)
        if isinstance(prepare_receipt, dict)
        else prepare_receipt
    )
    value: dict[str, Any] = {
        "schema_version": 1,
        "execution_id": receipt.execution_id,
        "prepare_receipt_sha256": receipt.receipt_sha256,
        "score": bound.score,
        "rationale": bound.rationale,
    }
    if bound.thought is not None:
        value["thought"] = bound.thought
    if bound.disposition == "update_reference":
        value["active_note_update"] = {
            "expected_revision": receipt.target.revision,
            "content": bound.reference_content,
            "reason": bound.reference_reason,
        }
    elif bound.disposition in {
        "replace_persona_prompt",
        "replace_work_mode_prompt",
    }:
        if not isinstance(prompt_state, dict):
            raise ValueError("xingshi.formal.self_reflection_prompt_state_missing")
        target_kind = (
            "persona_prompt"
            if bound.disposition == "replace_persona_prompt"
            else "work_mode_prompt"
        )
        target_id = "persona" if bound.work_mode_id is None else str(bound.work_mode_id)
        if target_kind == "persona_prompt":
            current_prompt = prompt_state.get("personality")
        else:
            current_prompt = next(
                (
                    item.get("prompt")
                    for item in prompt_state.get("work_modes", [])
                    if isinstance(item, dict) and item.get("mode_id") == bound.work_mode_id
                ),
                None,
            )
        if not isinstance(current_prompt, str):
            raise ValueError("xingshi.formal.self_reflection_prompt_target_missing")
        document = {
            "schema_version": 1,
            "document_kind": "immutable_prompt_change",
            "operation": "replace",
            "target_kind": target_kind,
            "target_id": target_id,
            "expected_prompt_sha256": hashlib.sha256(
                current_prompt.encode("utf-8")
            ).hexdigest(),
            "replacement_utf8": bound.replacement_utf8,
        }
        document["document_sha256"] = _sha256_json(document)
        value["prompt_change_document"] = document
    return XingshiReflectionResult.model_validate(value)


class XingshiFormalArtifactStore:
    _READING_VIEW_CACHE_LIMIT = 8
    _SOURCE_MANIFEST_CACHE_LIMIT = 16
    _FORMAL_TASK_STATE_CACHE_LIMIT = 64
    _FORMAL_TASK_STATE_CACHE_ENTRY_BYTES = 512 * 1024
    _FORMAL_TASK_STATE_CACHE_TOTAL_BYTES = 4 * 1024 * 1024
    _FORMAL_REFLECTION_CACHE_LIMIT = 64
    _FORMAL_REFLECTION_CACHE_ENTRY_BYTES = 1024 * 1024
    _FORMAL_REFLECTION_CACHE_TOTAL_BYTES = 4 * 1024 * 1024
    _TERMINAL_ARTIFACT_CACHE_LIMIT = 128

    def __init__(self, directory: Path, *, artifact_lifecycle: Any = None) -> None:
        self.directory = directory.resolve()
        self.directory.mkdir(parents=True, exist_ok=True)
        self._formal_task_lock = threading.RLock()
        self._artifact_lock = threading.RLock()
        self._reading_views: OrderedDict[str, dict[str, Any]] = OrderedDict()
        self._source_manifests: OrderedDict[str, dict[str, Any]] = OrderedDict()
        self._formal_task_states: OrderedDict[str, dict[str, Any]] = OrderedDict()
        self._formal_reflection_states: OrderedDict[str, dict[str, Any]] = OrderedDict()
        self._cache_sizes: dict[int, OrderedDict[Any, int]] = {}
        self._formal_task_bindings: OrderedDict[str, tuple[dict[str, Any], dict[str, Any]]] = OrderedDict()
        self._material_indexes: OrderedDict[tuple[str, str], FormalMaterialIndex] = OrderedDict()
        if artifact_lifecycle is None:
            from .formal_artifact_lifecycle import FormalArtifactLifecycle
            artifact_lifecycle = FormalArtifactLifecycle(self.directory)
        self.artifact_lifecycle = artifact_lifecycle
        self._formal_results = FormalResultStore(self.directory, artifact_lifecycle, self._write_bytes_once)
        self._outcomes: OrderedDict[
            XingshiFormalJobRef, dict[str, Any] | None
        ] = OrderedDict()
        self._prepared_outcomes: OrderedDict[
            XingshiFormalJobRef, dict[str, Any] | None
        ] = OrderedDict()
        self._ack_receipts: OrderedDict[
            XingshiFormalJobRef, dict[str, Any] | None
        ] = OrderedDict()
        self.transfer_maintenance_error: str | None = None
        self.maintain_transfer_staging(max_directories=64)

    @staticmethod
    def _copy_artifact(value: dict[str, Any]) -> dict[str, Any]:
        return copy.deepcopy(value)

    def _cache_put(
        self,
        cache: OrderedDict[Any, dict[str, Any]],
        key: Any,
        value: dict[str, Any],
        *,
        limit: int,
        max_entry_bytes: int | None = None,
    ) -> None:
        total_bytes_limit = None
        if cache is self._formal_task_states:
            snapshot = self._formal_reflection_snapshot(value)
            self._cache_put(self._formal_reflection_states, key, snapshot, limit=self._FORMAL_REFLECTION_CACHE_LIMIT)
            max_entry_bytes = self._FORMAL_TASK_STATE_CACHE_ENTRY_BYTES
            total_bytes_limit = self._FORMAL_TASK_STATE_CACHE_TOTAL_BYTES
        elif cache is self._formal_reflection_states:
            max_entry_bytes = self._FORMAL_REFLECTION_CACHE_ENTRY_BYTES
            total_bytes_limit = self._FORMAL_REFLECTION_CACHE_TOTAL_BYTES
        sizes = self._cache_sizes.setdefault(id(cache), OrderedDict())
        for stale_key in tuple(sizes):
            if stale_key not in cache:
                sizes.pop(stale_key, None)
        size = len(_canonical_json(value).encode("utf-8"))
        if max_entry_bytes is not None and size > max_entry_bytes:
            cache.pop(key, None)
            sizes.pop(key, None)
            return
        cache[key] = self._copy_artifact(value)
        sizes[key] = size
        cache.move_to_end(key)
        while len(cache) > limit or (total_bytes_limit is not None and sum(sizes.values()) > total_bytes_limit):
            removed, _ = cache.popitem(last=False)
            sizes.pop(removed, None)

    def ensure_formal_task_binding(self, beichen_run_id: str, source_metadata: dict[str, Any]) -> dict[str, Any]:
        binding = self._formal_task_binding(beichen_run_id, source_metadata)
        lineage = {key: source_metadata.get(key) for key in (
            "formal_continuation_source_beichen_run_id", "formal_continuation_binding_sha256",
            "formal_artifact_owner_id", "workspace_id", "formal_generation",
        )}
        with self._formal_task_lock:
            cached = self._formal_task_bindings.get(beichen_run_id)
            if cached is not None:
                if cached != (binding, lineage):
                    raise ValueError("xingshi.formal.task_binding_mismatch")
                self._formal_task_bindings.move_to_end(beichen_run_id)
                return dict(binding)
            state = self.ensure_formal_task_state(beichen_run_id, source_metadata)
            if state["binding"] != binding:
                raise ValueError("xingshi.formal.task_binding_mismatch")
            self.artifact_lifecycle.register_binding(binding, source_metadata)
            self._formal_task_bindings[beichen_run_id] = (dict(binding), lineage)
            while len(self._formal_task_bindings) > 256:
                self._formal_task_bindings.popitem(last=False)
            self._seed_legacy_reflection_material(state, binding)
        return dict(binding)

    def register_admitted_formal_task_binding(self, beichen_run_id: str, source_metadata: dict[str, Any]) -> dict[str, Any]:
        """Internal host admission after the frozen inbound binding was validated."""
        binding = self._formal_task_binding(beichen_run_id, source_metadata)
        lineage = {key: source_metadata.get(key) for key in (
            "formal_continuation_source_beichen_run_id", "formal_continuation_binding_sha256",
            "formal_artifact_owner_id", "workspace_id", "formal_generation",
        )}
        with self._formal_task_lock:
            cached = self._formal_task_bindings.get(beichen_run_id)
            if cached is not None:
                if cached != (binding, lineage):
                    raise ValueError("xingshi.formal.task_binding_mismatch")
                self._formal_task_bindings.move_to_end(beichen_run_id)
                return dict(binding)
            path = self._formal_task_state_path(beichen_run_id)
            state = None
            if path.is_file() or source_metadata.get("formal_continuation_source_beichen_run_id") is not None:
                state = self.ensure_formal_task_state(beichen_run_id, source_metadata)
                if state["binding"] != binding:
                    raise ValueError("xingshi.formal.task_binding_mismatch")
            self.artifact_lifecycle.register_binding(binding, source_metadata)
            self._formal_task_bindings[beichen_run_id] = (dict(binding), lineage)
            while len(self._formal_task_bindings) > 256:
                self._formal_task_bindings.popitem(last=False)
            if state is not None:
                self._seed_legacy_reflection_material(state, binding)
        return dict(binding)

    @staticmethod
    def _formal_reflection_snapshot(state: dict[str, Any]) -> dict[str, Any]:
        return {
            "binding": state["binding"], "revision": state.get("revision"),
            "reflection_context": compact_reflection_context(reflection_context_from_state(state)),
            "reflection_draft": state.get("reflection_draft"),
        }

    def _seed_legacy_reflection_material(self, state: dict[str, Any], binding: dict[str, Any]) -> None:
        context = reflection_context_from_state(state)
        if context is not None and not context.get("reflection_material_indexed"):
            if state.get("binding") != binding:
                raise ValueError("xingshi.formal.task_binding_mismatch")
            index = self.material_resolver(binding)
            run_id = str(binding["beichen_run_id"])
            if index.has_reflection_materials(run_id):
                return
            material = state
            lineage = state.get("continuation_lineage")
            origin = lineage.get("origin_beichen_run_id") if isinstance(lineage, dict) else None
            if isinstance(origin, str) and origin != run_id:
                material = self._read_formal_task_state(self._formal_task_state_path(origin))
                source_binding = material["binding"]
                shared = ("formal_job_id", "formal_run_id", "formal_step_id", "formal_step_kind",
                          "formal_task_kind", "formal_period_key", "formal_reading_view_sha256",
                          "formal_source_manifest_sha256")
                if (source_binding.get("beichen_run_id") != origin
                        or any(source_binding.get(key) != binding.get(key) for key in shared)
                        or not isinstance(source_binding.get("formal_attempt"), int)
                        or isinstance(source_binding.get("formal_attempt"), bool)
                        or not isinstance(binding.get("formal_attempt"), int)
                        or isinstance(binding.get("formal_attempt"), bool)
                        or source_binding["formal_attempt"] >= binding["formal_attempt"]):
                    raise ValueError("xingshi.formal.continuation_task_state_mismatch")
            index.save_legacy_reflection(run_id, material)

    def _compact_reflection_for_write(self, state: dict[str, Any]) -> None:
        context = reflection_context_from_state(state)
        if context is None:
            return
        indexed = bool(context.get("reflection_material_indexed"))
        binding = state["binding"]
        if not indexed and binding["beichen_run_id"] in self._formal_task_bindings:
            self._seed_legacy_reflection_material(state, binding)
            materials = self.material_resolver(binding)
            indexed = bool(
                materials.header("reflection_context_indexed", False)
                and materials.header("reflection_evidence_indexed", False)
            )
        if indexed:
            state["reflection_context"] = compact_reflection_context(context, indexed=True)
            for key in ("reflection_task_context", "reflection", "reflection_evidence_pages", "reflection_pages"):
                state.pop(key, None)

    def load_formal_reflection_state(self, binding: dict[str, Any]) -> dict[str, Any]:
        run_id = str(binding["beichen_run_id"])
        with self._formal_task_lock:
            snapshot = self._cache_get(self._formal_reflection_states, run_id)
            state = None
            if snapshot is None:
                state = self._cache_get(self._formal_task_states, run_id)
                path = self._formal_task_state_path(run_id)
                if state is None and path.is_file():
                    state = self._read_formal_task_state(path)
                if state is None:
                    snapshot = {"binding": dict(binding), "revision": None, "reflection_context": None, "reflection_draft": None}
                    self._cache_put(self._formal_reflection_states, run_id, snapshot, limit=self._FORMAL_REFLECTION_CACHE_LIMIT)
                else:
                    if state.get("binding") != binding:
                        raise ValueError("xingshi.formal.task_binding_mismatch")
                    self._cache_put(self._formal_task_states, run_id, state, limit=self._FORMAL_TASK_STATE_CACHE_LIMIT)
                    snapshot = self._formal_reflection_snapshot(state)
            if snapshot.get("binding") != binding:
                raise ValueError("xingshi.formal.task_binding_mismatch")
            context = snapshot.get("reflection_context")
            if isinstance(context, dict) and not context.get("reflection_material_indexed"):
                index = self.material_resolver(binding)
                if not index.has_reflection_materials(run_id):
                    if state is None:
                        state = self._cache_get(self._formal_task_states, run_id)
                    if state is None:
                        state = self._read_formal_task_state(self._formal_task_state_path(run_id))
                    self._seed_legacy_reflection_material(state, binding)
            return self._copy_artifact(snapshot)

    def _registered_binding(self, beichen_run_id: str) -> dict[str, Any]:
        with self._formal_task_lock:
            cached = self._formal_task_bindings.get(beichen_run_id)
            if cached is None:
                # Legacy results remain readable, but new spills require a trusted registration.
                raise ValueError("xingshi.formal.task_binding_not_registered")
            self._formal_task_bindings.move_to_end(beichen_run_id)
            return dict(cached[0])

    def material_resolver(self, binding: dict[str, Any]) -> FormalMaterialIndex:
        view_sha256 = str(binding["formal_reading_view_sha256"])
        key = (str(binding["beichen_run_id"]), view_sha256)
        with self._artifact_lock:
            cached = self._material_indexes.get(key)
            if cached is not None:
                self._material_indexes.move_to_end(key)
                return cached
            path = self.directory / "reading_indexes" / f"{view_sha256}.sqlite3"
            artifact_key = f"view:{view_sha256}"
            try:
                FormalMaterialIndex.validate(path, view_sha256)
                rebuild = False
            except (OSError, ValueError, sqlite3.Error):
                rebuild = True
            if rebuild:
                view = self.load_reading_view(view_sha256)
                projected = _model_visible_formal_reading_view(view)
                ref_to_alias, _ = _source_ref_alias_maps(view.get("allowed_source_refs") or [])
                reservation = len(_canonical_json(view).encode("utf-8")) * 4 + 1024 * 1024
            else:
                reservation = path.stat().st_size
            with self.artifact_lifecycle.publish(binding, artifact_key, "reading_index", (path,), reservation, True,
                sqlite_write=rebuild) as publication:
                if rebuild:
                    FormalMaterialIndex.build(path, view, projected, ref_to_alias, staging_path=publication.staging_path)
            resolver = FormalMaterialIndex(
                path, view_sha256, lambda: self.artifact_lifecycle.pin(binding, artifact_key),
                repair=lambda: self._rebuild_material_index(binding),
                publish_growth=lambda size: self.artifact_lifecycle.publish(binding, artifact_key, "reading_index", (path,), size, True, sqlite_write=True),
            )
            self._material_indexes[key] = resolver
            while len(self._material_indexes) > 64:
                self._material_indexes.popitem(last=False)
            return resolver

    def material_resolver_from_verified_state(self, state: dict[str, Any]) -> FormalMaterialIndex:
        """Read a sealed legacy task whose immutable registry predates this store."""
        self._validate_formal_task_state(state)
        binding = state["binding"]
        run_id = binding.get("beichen_run_id")
        if not isinstance(run_id, str) or binding != self._formal_task_binding(run_id, binding):
            raise ValueError("xingshi.formal.task_binding_invalid")
        try:
            index = self.material_resolver(binding)
        except ValueError as error:
            if str(error) != "xingshi.formal.artifact_binding_unregistered":
                raise
            # Missing old owner/generation evidence stays unknown and noncollectible.
            self.artifact_lifecycle.register_binding(binding, binding)
            index = self.material_resolver(binding)
        self._seed_legacy_reflection_material(state, binding)
        return index

    def _rebuild_material_index(self, binding: dict[str, Any]) -> None:
        with self._artifact_lock:
            view_sha256 = str(binding["formal_reading_view_sha256"])
            path = self.directory / "reading_indexes" / f"{view_sha256}.sqlite3"
            view = self.load_reading_view(view_sha256)
            projected = _model_visible_formal_reading_view(view)
            ref_to_alias, _ = _source_ref_alias_maps(view.get("allowed_source_refs") or [])
            reservation = len(_canonical_json(view).encode("utf-8")) * 4 + 1024 * 1024
            with self.artifact_lifecycle.publish(binding, f"view:{view_sha256}", "reading_index", (path,), reservation, True,
                sqlite_write=True) as publication:
                FormalMaterialIndex.build(path, view, projected, ref_to_alias, staging_path=publication.staging_path)

    def close(self) -> None:
        self.artifact_lifecycle.close()

    @staticmethod
    def _cache_get(
        cache: OrderedDict[Any, dict[str, Any]],
        key: Any,
    ) -> dict[str, Any] | None:
        value = cache.get(key)
        if value is not None:
            cache.move_to_end(key)
        return value

    @classmethod
    def _terminal_cache_put(
        cls,
        cache: OrderedDict[XingshiFormalJobRef, dict[str, Any] | None],
        job_ref: XingshiFormalJobRef,
        value: dict[str, Any] | None,
    ) -> None:
        cache[job_ref] = None if value is None else cls._copy_artifact(value)
        cache.move_to_end(job_ref)
        while len(cache) > cls._TERMINAL_ARTIFACT_CACHE_LIMIT:
            cache.popitem(last=False)

    @staticmethod
    def _terminal_cache_get(
        cache: OrderedDict[XingshiFormalJobRef, dict[str, Any] | None],
        job_ref: XingshiFormalJobRef,
    ) -> tuple[bool, dict[str, Any] | None]:
        if job_ref not in cache:
            return False, None
        cache.move_to_end(job_ref)
        return True, cache[job_ref]

    @staticmethod
    def _formal_task_binding(
        beichen_run_id: str,
        source_metadata: dict[str, Any],
    ) -> dict[str, Any]:
        required = (
            "formal_job_id",
            "formal_run_id",
            "formal_step_id",
            "formal_step_kind",
            "formal_task_kind",
            "formal_period_key",
            "formal_attempt",
            "formal_input_sha256",
            "formal_reading_view_sha256",
            "formal_source_manifest_sha256",
        )
        binding = {key: source_metadata.get(key) for key in required}
        if (
            not beichen_run_id.strip()
            or any(value is None or value == "" for value in binding.values())
            or not _SHA256_PATTERN.fullmatch(str(binding["formal_input_sha256"]))
            or not _SHA256_PATTERN.fullmatch(
                str(binding["formal_reading_view_sha256"])
            )
            or not _SHA256_PATTERN.fullmatch(
                str(binding["formal_source_manifest_sha256"])
            )
        ):
            raise ValueError("xingshi.formal.task_binding_invalid")
        return {"beichen_run_id": beichen_run_id, **binding}

    def ensure_formal_task_state(
        self,
        beichen_run_id: str,
        source_metadata: dict[str, Any],
    ) -> dict[str, Any]:
        binding = self._formal_task_binding(beichen_run_id, source_metadata)
        path = self._formal_task_state_path(beichen_run_id)
        with self._formal_task_lock:
            state = self._cache_get(self._formal_task_states, beichen_run_id)
            if state is None and path.is_file():
                state = self._read_formal_task_state(path)
                self._cache_put(
                    self._formal_task_states,
                    beichen_run_id,
                    state,
                    limit=self._FORMAL_TASK_STATE_CACHE_LIMIT,
                )
            if state is not None:
                if state.get("binding") != binding:
                    raise ValueError("xingshi.formal.task_binding_mismatch")
                continuation_source = source_metadata.get(
                    "formal_continuation_source_beichen_run_id"
                )
                if continuation_source is not None:
                    lineage = state.get("continuation_lineage")
                    if (
                        not isinstance(lineage, dict)
                        or lineage.get("parent_beichen_run_id")
                        != continuation_source
                        or lineage.get("continuation_binding_sha256")
                        != source_metadata.get(
                            "formal_continuation_binding_sha256"
                        )
                    ):
                        raise ValueError(
                            "xingshi.formal.continuation_task_state_mismatch"
                        )
                return self._copy_artifact(state)
            continuation_source = source_metadata.get(
                "formal_continuation_source_beichen_run_id"
            )
            if continuation_source is not None:
                return self._continue_formal_task_state(
                    path=path,
                    binding=binding,
                    source_beichen_run_id=continuation_source,
                    continuation_binding_sha256=source_metadata.get(
                        "formal_continuation_binding_sha256"
                    ),
                )
            reading_view = self.load_reading_view(
                str(binding["formal_reading_view_sha256"])
            )
            reflection_context = compact_reflection_context(
                reading_view.get("reflection_task_context"), indexed=True,
            )
            state = {
                "schema_version": 1,
                "revision": 1,
                "binding": binding,
                "staged": {
                    "events": {},
                    "cognitions": {},
                    "relationships": {},
                    "temporary_knowledge": {},
                    "organizations": {},
                    "organization_memberships": {},
                    "journals": {},
                },
                "cognition_candidates": {},
                "local_person_subjects": {},
                "reflection_context": reflection_context,
                "reflection_draft": None,
                "finish": None,
            }
            self._write_mutable_json(path, state)
            self._cache_put(
                self._formal_task_states,
                beichen_run_id,
                state,
                limit=self._FORMAL_TASK_STATE_CACHE_LIMIT,
            )
            return self._copy_artifact(state)

    def _continue_formal_task_state(
        self,
        *,
        path: Path,
        binding: dict[str, Any],
        source_beichen_run_id: Any,
        continuation_binding_sha256: Any,
    ) -> dict[str, Any]:
        if (
            not isinstance(source_beichen_run_id, str)
            or not source_beichen_run_id.strip()
            or source_beichen_run_id == binding["beichen_run_id"]
            or not isinstance(continuation_binding_sha256, str)
            or not _SHA256_PATTERN.fullmatch(continuation_binding_sha256)
        ):
            raise ValueError("xingshi.formal.continuation_task_state_invalid")
        source_path = self._formal_task_state_path(source_beichen_run_id)
        source_state = self._cache_get(
            self._formal_task_states, source_beichen_run_id
        )
        if source_state is None and source_path.is_file():
            source_state = self._read_formal_task_state(source_path)
            self._cache_put(
                self._formal_task_states,
                source_beichen_run_id,
                source_state,
                limit=self._FORMAL_TASK_STATE_CACHE_LIMIT,
            )
        source_revision = None
        origin_beichen_run_id = source_beichen_run_id
        if source_state is not None:
            source_binding = source_state["binding"]
            source_lineage = source_state.get("continuation_lineage")
            shared_binding_keys = (
                "formal_job_id",
                "formal_run_id",
                "formal_step_id",
                "formal_step_kind",
                "formal_task_kind",
                "formal_period_key",
                "formal_reading_view_sha256",
                "formal_source_manifest_sha256",
            )
            source_attempt = source_binding.get("formal_attempt")
            target_attempt = binding.get("formal_attempt")
            if (
                source_binding.get("beichen_run_id") != source_beichen_run_id
                or not isinstance(source_attempt, int)
                or isinstance(source_attempt, bool)
                or not isinstance(target_attempt, int)
                or isinstance(target_attempt, bool)
                or source_attempt >= target_attempt
                or any(
                    source_binding.get(key) != binding.get(key)
                    for key in shared_binding_keys
                )
            ):
                raise ValueError("xingshi.formal.continuation_task_state_mismatch")
            if source_lineage is not None:
                if (
                    source_lineage.get("continuation_binding_sha256")
                    != continuation_binding_sha256
                ):
                    raise ValueError(
                        "xingshi.formal.continuation_task_state_mismatch"
                    )
                origin_beichen_run_id = source_lineage["origin_beichen_run_id"]
            source_revision = int(source_state["revision"])
            state = {
                "schema_version": 1,
                "revision": source_revision + 1,
                "binding": binding,
                "staged": json.loads(
                    json.dumps(source_state["staged"], ensure_ascii=False)
                ),
                "cognition_candidates": json.loads(
                    json.dumps(
                        source_state["cognition_candidates"],
                        ensure_ascii=False,
                    )
                ),
                "local_person_subjects": json.loads(json.dumps(
                    source_state.get("local_person_subjects", {}), ensure_ascii=False,
                )),
                "reflection_context": compact_reflection_context(reflection_context_from_state(source_state)),
                "reflection_draft": json.loads(json.dumps(source_state.get("reflection_draft"), ensure_ascii=False)),
                "finish": json.loads(
                    json.dumps(source_state["finish"], ensure_ascii=False)
                ),
            }
        else:
            reading_view = self.load_reading_view(
                str(binding["formal_reading_view_sha256"])
            )
            reflection_context = compact_reflection_context(
                reading_view.get("reflection_task_context"), indexed=True,
            )
            state = {
                "schema_version": 1,
                "revision": 1,
                "binding": binding,
                "staged": {
                    "events": {},
                    "cognitions": {},
                    "relationships": {},
                    "temporary_knowledge": {},
                    "organizations": {},
                    "organization_memberships": {},
                    "journals": {},
                },
                "cognition_candidates": {},
                "local_person_subjects": {},
                "reflection_context": reflection_context,
                "reflection_draft": None,
                "finish": None,
            }
        state["continuation_lineage"] = {
            "origin_beichen_run_id": origin_beichen_run_id,
            "parent_beichen_run_id": source_beichen_run_id,
            "continuation_binding_sha256": continuation_binding_sha256,
            "source_state_revision": source_revision,
            "source_state_present": source_state is not None,
        }
        self._write_mutable_json(path, state)
        self._cache_put(
            self._formal_task_states,
            str(binding["beichen_run_id"]),
            state,
            limit=self._FORMAL_TASK_STATE_CACHE_LIMIT,
        )
        return self._copy_artifact(state)

    def load_formal_task_state(
        self,
        beichen_run_id: str,
    ) -> dict[str, Any] | None:
        path = self._formal_task_state_path(beichen_run_id)
        with self._formal_task_lock:
            state = self._cache_get(self._formal_task_states, beichen_run_id)
            if state is None:
                if not path.is_file():
                    return None
                state = self._read_formal_task_state(path)
                self._cache_put(
                    self._formal_task_states,
                    beichen_run_id,
                    state,
                    limit=self._FORMAL_TASK_STATE_CACHE_LIMIT,
                )
            return self._copy_artifact(state)

    def mutate_formal_task_state(
        self,
        beichen_run_id: str,
        source_metadata: dict[str, Any],
        mutate: Any,
    ) -> dict[str, Any]:
        path = self._formal_task_state_path(beichen_run_id)
        with self._formal_task_lock:
            state = self.ensure_formal_task_state(beichen_run_id, source_metadata)
            if state.get("finish") is not None:
                raise ValueError("xingshi.formal.task_already_finished")
            next_state = mutate(state)
            if not isinstance(next_state, dict):
                raise ValueError("xingshi.formal.task_state_invalid")
            next_state["revision"] = int(state["revision"]) + 1
            next_state["binding"] = state["binding"]
            next_state["schema_version"] = 1
            self._validate_formal_task_state(next_state)
            self._compact_reflection_for_write(next_state)
            self._write_mutable_json(path, next_state)
            self._cache_put(
                self._formal_task_states,
                beichen_run_id,
                next_state,
                limit=self._FORMAL_TASK_STATE_CACHE_LIMIT,
            )
            return self._copy_artifact(next_state)

    def finish_formal_task_state(
        self,
        beichen_run_id: str,
        source_metadata: dict[str, Any],
        mutate: Any,
    ) -> dict[str, Any]:
        path = self._formal_task_state_path(beichen_run_id)
        with self._formal_task_lock:
            state = self.ensure_formal_task_state(beichen_run_id, source_metadata)
            if state.get("finish") is not None:
                return state
            next_state = mutate(state)
            if not isinstance(next_state, dict) or next_state.get("finish") is None:
                raise ValueError("xingshi.formal.task_state_invalid")
            next_state["revision"] = int(state["revision"]) + 1
            next_state["binding"] = state["binding"]
            next_state["schema_version"] = 1
            self._validate_formal_task_state(next_state)
            self._compact_reflection_for_write(next_state)
            self._write_mutable_json(path, next_state)
            self._cache_put(
                self._formal_task_states,
                beichen_run_id,
                next_state,
                limit=self._FORMAL_TASK_STATE_CACHE_LIMIT,
            )
            return self._copy_artifact(next_state)

    def save_reading_view(
        self,
        reading_view: dict[str, Any],
    ) -> str:
        view_sha256 = str(reading_view["view_sha256"])
        self._validate_reading_view(reading_view, view_sha256)
        path = self.directory / "inputs" / f"{view_sha256}.json"
        self._write_once(path, reading_view, content_addressed=True)
        with self._artifact_lock:
            self._cache_put(
                self._reading_views,
                view_sha256,
                reading_view,
                limit=self._READING_VIEW_CACHE_LIMIT,
                max_entry_bytes=1024 * 1024,
            )
        return f"xingshi-formal-input:{view_sha256}"

    def save_source_manifest(
        self,
        manifest: dict[str, Any],
    ) -> tuple[str, bool]:
        source_manifest_sha256 = str(manifest["source_manifest_sha256"])
        if not _SHA256_PATTERN.fullmatch(source_manifest_sha256):
            raise ValueError("xingshi.formal.source_manifest_invalid")
        path = self.directory / "source_manifests" / f"{source_manifest_sha256}.json"
        duplicate = path.is_file()
        self._write_once(path, manifest, content_addressed=True)
        with self._artifact_lock:
            self._cache_put(
                self._source_manifests,
                source_manifest_sha256,
                manifest,
                limit=self._SOURCE_MANIFEST_CACHE_LIMIT,
            )
        return (
            f"xingshi-formal-manifest:{source_manifest_sha256}",
            duplicate,
        )

    def put_transfer_chunk(
        self,
        chunk: XingshiFormalTransferChunk,
    ) -> dict[str, Any]:
        raw = chunk.decoded_bytes()
        transfer_dir = self._transfer_staging_directory(
            chunk.artifact_kind,
            chunk.artifact_sha256,
        )
        metadata = {
            "schema_version": 1,
            "artifact_kind": chunk.artifact_kind,
            "artifact_sha256": chunk.artifact_sha256,
            "total_bytes": chunk.total_bytes,
            "chunk_count": chunk.chunk_count,
        }
        self._write_once(transfer_dir / "metadata.json", metadata)
        chunk_path = transfer_dir / f"{chunk.chunk_index:08d}.chunk"
        duplicate = chunk_path.is_file()
        self._write_bytes_once(chunk_path, raw)
        return {
            **metadata,
            "chunk_index": chunk.chunk_index,
            "chunk_start_byte": chunk.chunk_start_byte,
            "chunk_end_byte_exclusive": chunk.chunk_start_byte + len(raw),
            "duplicate": duplicate,
            "state": "accepted",
        }

    def maintain_transfer_staging(
        self,
        *,
        max_directories: int,
        now_unix_seconds: float | None = None,
    ) -> dict[str, int]:
        checked = 0
        removed = 0
        staging_root = self.directory / "transfers" / "staging"
        if not staging_root.is_dir():
            self.transfer_maintenance_error = None
            return {"checked": 0, "removed": 0}
        now = (
            datetime.now(timezone.utc).timestamp()
            if now_unix_seconds is None
            else now_unix_seconds
        )
        try:
            candidates = sorted(
                (
                    path
                    for kind_dir in staging_root.iterdir()
                    if kind_dir.is_dir()
                    for path in kind_dir.iterdir()
                    if path.is_dir()
                ),
                key=lambda path: path.stat().st_mtime,
            )
            staging_resolved = staging_root.resolve()
            for path in candidates[:max_directories]:
                checked += 1
                resolved = path.resolve()
                if staging_resolved not in resolved.parents:
                    raise ValueError("xingshi.formal.transfer_staging_path_invalid")
                age = now - path.stat().st_mtime
                if age < FORMAL_TRANSFER_STAGING_TTL_SECONDS:
                    continue
                kind = path.parent.name
                artifact_sha256 = path.name
                if (
                    kind not in XingshiFormalTransferArtifactKind.__args__
                    or not _SHA256_PATTERN.fullmatch(artifact_sha256)
                ):
                    continue
                sealed_path = self._transfer_sealed_path(
                    kind,
                    artifact_sha256,
                )
                if sealed_path.is_file():
                    continue
                shutil.rmtree(resolved)
                removed += 1
            self.transfer_maintenance_error = None
        except Exception as error:
            self.transfer_maintenance_error = type(error).__name__
        return {"checked": checked, "removed": removed}

    def seal_transfer_artifact(
        self,
        seal: XingshiFormalTransferSeal,
    ) -> XingshiFormalTransferArtifactRef:
        descriptor = self._transfer_descriptor(
            seal.artifact_kind,
            seal.artifact_sha256,
            seal.total_bytes,
        )
        sealed_path = self._transfer_sealed_path(
            seal.artifact_kind,
            seal.artifact_sha256,
        )
        if sealed_path.is_file():
            self._validate_sealed_transfer(descriptor, sealed_path)
            self._remove_transfer_staging(
                seal.artifact_kind,
                seal.artifact_sha256,
            )
            return descriptor

        transfer_dir = self._transfer_staging_directory(
            seal.artifact_kind,
            seal.artifact_sha256,
        )
        metadata_path = transfer_dir / "metadata.json"
        if not metadata_path.is_file():
            raise ValueError("xingshi.formal.transfer_missing_chunks")
        try:
            metadata = json.loads(metadata_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            raise ValueError("xingshi.formal.transfer_staging_invalid") from None
        if metadata != seal.model_dump(mode="json"):
            raise ValueError("xingshi.formal.transfer_staging_invalid")

        chunks: list[bytes] = []
        for index in range(seal.chunk_count):
            chunk_path = transfer_dir / f"{index:08d}.chunk"
            if not chunk_path.is_file():
                raise ValueError("xingshi.formal.transfer_missing_chunks")
            raw_chunk = chunk_path.read_bytes()
            expected_size = min(
                MAX_FORMAL_TRANSFER_CHUNK_BYTES,
                seal.total_bytes - index * MAX_FORMAL_TRANSFER_CHUNK_BYTES,
            )
            if len(raw_chunk) != expected_size:
                raise ValueError("xingshi.formal.transfer_chunk_invalid")
            chunks.append(raw_chunk)
        raw = b"".join(chunks)
        if (
            len(raw) != seal.total_bytes
            or hashlib.sha256(raw).hexdigest() != seal.artifact_sha256
        ):
            raise ValueError("xingshi.formal.transfer_hash_mismatch")
        value = self._decode_canonical_transfer_json(raw)
        if not isinstance(value, dict):
            raise ValueError("xingshi.formal.transfer_json_invalid")
        self._write_bytes_once(sealed_path, raw, content_addressed=True)
        self._remove_transfer_staging(
            seal.artifact_kind,
            seal.artifact_sha256,
        )
        return descriptor

    def save_transfer_json(
        self,
        artifact_kind: XingshiFormalTransferArtifactKind,
        value: dict[str, Any] | list[Any],
    ) -> XingshiFormalTransferArtifactRef:
        raw = _canonical_json(value).encode("utf-8")
        if not 2 <= len(raw) <= MAX_FORMAL_TRANSFER_ARTIFACT_BYTES:
            raise ValueError("xingshi.formal.transfer_size_invalid")
        artifact_sha256 = hashlib.sha256(raw).hexdigest()
        descriptor = self._transfer_descriptor(
            artifact_kind,
            artifact_sha256,
            len(raw),
        )
        sealed_path = self._transfer_sealed_path(
            artifact_kind,
            artifact_sha256,
        )
        self._write_bytes_once(sealed_path, raw, content_addressed=True)
        return descriptor

    def load_transfer_json(
        self,
        descriptor: XingshiFormalTransferArtifactRef,
        *,
        expected_kind: XingshiFormalTransferArtifactKind | None = None,
    ) -> dict[str, Any] | list[Any]:
        if expected_kind is not None and descriptor.artifact_kind != expected_kind:
            raise ValueError("xingshi.formal.transfer_kind_mismatch")
        path = self._transfer_sealed_path(
            descriptor.artifact_kind,
            descriptor.artifact_sha256,
        )
        if not path.is_file():
            raise ValueError("xingshi.formal.transfer_artifact_not_found")
        raw = path.read_bytes()
        if len(raw) != descriptor.total_bytes:
            raise ValueError("xingshi.formal.transfer_artifact_invalid")
        try:
            value = json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError):
            raise ValueError("xingshi.formal.transfer_json_invalid") from None
        if not isinstance(value, dict):
            raise ValueError("xingshi.formal.transfer_json_invalid")
        return value

    def read_transfer_chunk(
        self,
        request: XingshiFormalTransferRead,
    ) -> dict[str, Any]:
        descriptor = XingshiFormalTransferArtifactRef.model_validate(
            request.model_dump(
                mode="json",
                exclude={"chunk_start_byte", "max_chunk_bytes"},
            )
        )
        path = self._transfer_sealed_path(
            descriptor.artifact_kind,
            descriptor.artifact_sha256,
        )
        if not path.is_file() or path.stat().st_size != descriptor.total_bytes:
            raise ValueError("xingshi.formal.transfer_artifact_not_found")
        with path.open("rb") as handle:
            handle.seek(request.chunk_start_byte)
            raw = handle.read(request.max_chunk_bytes)
        if not raw:
            raise ValueError("xingshi.formal.transfer_read_invalid")
        end = request.chunk_start_byte + len(raw)
        return {
            **descriptor.model_dump(mode="json"),
            "chunk_start_byte": request.chunk_start_byte,
            "chunk_end_byte_exclusive": end,
            "chunk_base64": base64.b64encode(raw).decode("ascii"),
            "next_start_byte": end if end < descriptor.total_bytes else None,
        }

    def load_source_manifest(
        self,
        manifest_ref: str,
        expected_sha256: str,
    ) -> dict[str, Any]:
        prefix = "xingshi-formal-manifest:"
        if (
            not manifest_ref.startswith(prefix)
            or manifest_ref[len(prefix) :] != expected_sha256
            or not _SHA256_PATTERN.fullmatch(expected_sha256)
        ):
            raise ValueError("xingshi.formal.source_manifest_ref_invalid")
        with self._artifact_lock:
            cached = self._cache_get(self._source_manifests, expected_sha256)
            if cached is not None:
                return self._copy_artifact(cached)
        path = self.directory / "source_manifests" / f"{expected_sha256}.json"
        if not path.is_file():
            raise ValueError("xingshi.formal.source_manifest_not_found")
        value = json.loads(path.read_text(encoding="utf-8"))
        if not isinstance(value, dict):
            raise ValueError("xingshi.formal.source_manifest_invalid")
        if value.get("source_manifest_sha256") != expected_sha256:
            raise ValueError("xingshi.formal.source_manifest_invalid")
        if _sha256_json({key: item for key, item in value.items() if key != "source_manifest_sha256"}) != expected_sha256:
            raise ValueError("xingshi.formal.source_manifest_invalid")
        with self._artifact_lock:
            self._cache_put(
                self._source_manifests,
                expected_sha256,
                value,
                limit=self._SOURCE_MANIFEST_CACHE_LIMIT,
            )
            return self._copy_artifact(value)

    def save_evidence_batch(
        self,
        batch: dict[str, Any],
    ) -> dict[str, Any]:
        serialized = _canonical_json(batch)
        serialized_bytes = serialized.encode("utf-8")
        stored_bytes = len(serialized_bytes)
        if stored_bytes > MAX_FORMAL_EVIDENCE_BATCH_STORED_BYTES:
            raise ValueError("xingshi.formal.evidence_batch_too_large")
        batch_sha256 = hashlib.sha256(serialized_bytes).hexdigest()
        path = self.directory / "evidence_batches" / f"{batch_sha256}.json"
        self._write_once(
            path,
            batch,
            content_addressed=True,
            serialized_body=serialized,
        )
        return {
            "batch_ref": f"xingshi-formal-batch:{batch_sha256}",
            "batch_sha256": batch_sha256,
            "tier": batch["tier"],
            "ordinal": batch["ordinal"],
            "stored_bytes": stored_bytes,
            "record_count": batch["record_count"],
            "char_count": batch["char_count"],
            "fragments": [
                {
                    key: fragment[key]
                    for key in (
                        "record_id",
                        "fragment_index",
                        "fragment_count",
                        "char_start",
                        "char_end_exclusive",
                        "utf8_bytes",
                    )
                }
                for fragment in batch["fragments"]
            ],
            "memory_refs": list(batch["memory_refs"]),
            "evidence_refs": list(batch["evidence_refs"]),
        }

    def load_evidence_batch(
        self,
        batch_ref: str,
    ) -> dict[str, Any]:
        prefix = "xingshi-formal-batch:"
        if not batch_ref.startswith(prefix):
            raise ValueError("xingshi.formal.evidence_batch_ref_invalid")
        batch_sha256 = batch_ref[len(prefix) :]
        if not _SHA256_PATTERN.fullmatch(batch_sha256):
            raise ValueError("xingshi.formal.evidence_batch_ref_invalid")
        path = self.directory / "evidence_batches" / f"{batch_sha256}.json"
        if not path.is_file():
            raise ValueError("xingshi.formal.evidence_batch_not_found")
        raw = path.read_bytes()
        stored_bytes = len(raw) - int(raw.endswith(b"\n"))
        value = json.loads(raw.decode("utf-8"))
        if (
            not isinstance(value, dict)
            or stored_bytes > MAX_FORMAL_EVIDENCE_BATCH_STORED_BYTES
            or hashlib.sha256(raw[:stored_bytes]).hexdigest() != batch_sha256
        ):
            raise ValueError("xingshi.formal.evidence_batch_invalid")
        value["batch_sha256"] = batch_sha256
        return value

    def save_formal_tool_result(self, beichen_run_id: str, value: dict[str, Any]) -> dict[str, Any]:
        return self._formal_results.put(self._registered_binding(beichen_run_id), value)

    def read_formal_tool_result(
        self, beichen_run_id: str, result_ref: str, page: int | None = None,
        *, byte_start: int | None = None, maximum_payload_bytes: int = MAX_FORMAL_MODEL_SOURCE_PAGE_BYTES,
    ) -> dict[str, Any]:
        manifest, digest = self._formal_results.manifest(beichen_run_id, result_ref)
        if manifest.get("schema_version") == 2:
            if page not in (None, 0) or (byte_start is not None and page is not None):
                raise ValueError("xingshi.formal.tool_result_range_invalid")
            return self._formal_results.read_range(
                self._registered_binding(beichen_run_id), result_ref, manifest, digest,
                byte_start=byte_start or 0, maximum_payload_bytes=maximum_payload_bytes,
            )
        entries = manifest.get("pages") if isinstance(manifest, dict) else None
        if (byte_start is not None or not isinstance(entries, list) or page is None
                or page < 0 or page >= len(entries)):
            raise ValueError("xingshi.formal.tool_result_page_invalid")
        with self.artifact_lifecycle.admit_read(self._registered_binding(beichen_run_id)):
            batch = self.load_evidence_batch(entries[page]["batch_ref"])
        if batch.get("tier") != "formal_tool_result" or batch.get("ordinal") != page:
            raise ValueError("xingshi.formal.tool_result_page_invalid")
        return {"result_ref": result_ref, "result_sha256": manifest["result_sha256"],
                "total_bytes": manifest["total_bytes"], "page": page,
                "page_count": len(entries), "byte_start": batch["byte_start"],
                "byte_end_exclusive": batch["byte_end_exclusive"], "chunk_text": batch["text"],
                "complete": True, "content_type": "application/json; charset=utf-8",
                "next_read_request": {"action": "result", "result_ref": result_ref, "page": page + 1}
                if page + 1 < len(entries) else None}

    def load_outcome(
        self,
        job_ref: XingshiFormalJobRef,
    ) -> dict[str, Any] | None:
        with self._artifact_lock:
            known, cached = self._terminal_cache_get(self._outcomes, job_ref)
            if known:
                return None if cached is None else self._copy_artifact(cached)
        path = self._outcome_path(job_ref)
        if not path.is_file():
            with self._artifact_lock:
                known, cached = self._terminal_cache_get(self._outcomes, job_ref)
                if known:
                    return None if cached is None else self._copy_artifact(cached)
                self._terminal_cache_put(self._outcomes, job_ref, None)
            return None
        value = json.loads(path.read_text(encoding="utf-8"))
        if not isinstance(value, dict):
            raise ValueError("xingshi.formal.artifact_invalid")
        with self._artifact_lock:
            self._terminal_cache_put(self._outcomes, job_ref, value)
            return self._copy_artifact(value)

    def load_prepared_outcome(
        self,
        job_ref: XingshiFormalJobRef,
    ) -> dict[str, Any] | None:
        with self._artifact_lock:
            known, cached = self._terminal_cache_get(
                self._prepared_outcomes, job_ref
            )
            if known:
                return None if cached is None else self._copy_artifact(cached)
        path = self._prepared_outcome_path(job_ref)
        if not path.is_file():
            with self._artifact_lock:
                known, cached = self._terminal_cache_get(
                    self._prepared_outcomes, job_ref
                )
                if known:
                    return None if cached is None else self._copy_artifact(cached)
                self._terminal_cache_put(self._prepared_outcomes, job_ref, None)
            return None
        value = json.loads(path.read_text(encoding="utf-8"))
        if not isinstance(value, dict) or value.get("phase") != "prepared":
            raise ValueError("xingshi.formal.artifact_invalid")
        with self._artifact_lock:
            self._terminal_cache_put(self._prepared_outcomes, job_ref, value)
            return self._copy_artifact(value)

    def save_prepared_outcome(
        self,
        job_ref: XingshiFormalJobRef,
        *,
        result: dict[str, Any],
        response_id: str,
        consumer_id: str,
        lease_id: str,
    ) -> dict[str, Any]:
        if result.get("response_id") != response_id:
            raise ValueError("xingshi.formal.prepared_outcome_invalid")
        payload = {
            "phase": "prepared",
            "job_ref": job_ref.model_dump(mode="json"),
            "result": result,
            "ack_intent": {
                "response_id": response_id,
                "consumer_id": consumer_id,
                "lease_id": lease_id,
            },
        }
        path = self._prepared_outcome_path(job_ref)
        self._write_once(path, payload)
        with self._artifact_lock:
            self._terminal_cache_put(self._prepared_outcomes, job_ref, payload)
        return self._copy_artifact(payload)

    def load_ack_receipt(
        self,
        job_ref: XingshiFormalJobRef,
    ) -> dict[str, Any] | None:
        with self._artifact_lock:
            known, cached = self._terminal_cache_get(self._ack_receipts, job_ref)
            if known:
                return None if cached is None else self._copy_artifact(cached)
        path = self._ack_receipt_path(job_ref)
        if not path.is_file():
            with self._artifact_lock:
                known, cached = self._terminal_cache_get(
                    self._ack_receipts, job_ref
                )
                if known:
                    return None if cached is None else self._copy_artifact(cached)
                self._terminal_cache_put(self._ack_receipts, job_ref, None)
            return None
        value = json.loads(path.read_text(encoding="utf-8"))
        if not isinstance(value, dict):
            raise ValueError("xingshi.formal.artifact_invalid")
        with self._artifact_lock:
            self._terminal_cache_put(self._ack_receipts, job_ref, value)
            return self._copy_artifact(value)

    def save_ack_receipt(
        self,
        job_ref: XingshiFormalJobRef,
        receipt: dict[str, Any],
    ) -> dict[str, Any]:
        response_id = receipt.get("response_id")
        if not isinstance(response_id, str) or not response_id:
            raise ValueError("xingshi.formal.ack_receipt_invalid")
        prepared = self.load_prepared_outcome(job_ref)
        if prepared is None or prepared["ack_intent"]["response_id"] != response_id:
            raise ValueError("xingshi.formal.ack_receipt_invalid")
        path = self._ack_receipt_path(job_ref)
        self._write_once(path, receipt)
        with self._artifact_lock:
            self._terminal_cache_put(self._ack_receipts, job_ref, receipt)
        return self._copy_artifact(receipt)

    def finalize_prepared_outcome(
        self,
        job_ref: XingshiFormalJobRef,
    ) -> dict[str, Any]:
        prepared = self.load_prepared_outcome(job_ref)
        ack = self.load_ack_receipt(job_ref)
        if prepared is None or ack is None:
            raise ValueError("xingshi.formal.outcome_not_acknowledged")
        result = dict(prepared["result"])
        result["response_outbox"] = ack
        return self.save_outcome(job_ref, result)

    def load_reading_view(self, view_sha256: str) -> dict[str, Any]:
        if not _SHA256_PATTERN.fullmatch(view_sha256):
            raise ValueError("xingshi.formal.reading_view_ref_invalid")
        with self._artifact_lock:
            cached = self._cache_get(self._reading_views, view_sha256)
            if cached is not None:
                return self._copy_artifact(cached)
        path = self.directory / "inputs" / f"{view_sha256}.json"
        if not path.is_file():
            raise ValueError("xingshi.formal.reading_view_not_found")
        value = json.loads(path.read_text(encoding="utf-8"))
        self._validate_reading_view(value, view_sha256)
        with self._artifact_lock:
            self._cache_put(
                self._reading_views,
                view_sha256,
                value,
                limit=self._READING_VIEW_CACHE_LIMIT,
                max_entry_bytes=1024 * 1024,
            )
            return self._copy_artifact(value)

    @staticmethod
    def _validate_reading_view(value: Any, view_sha256: str) -> None:
        if (
            not _SHA256_PATTERN.fullmatch(view_sha256)
            or not isinstance(value, dict)
            or value.get("view_sha256") != view_sha256
            or _sha256_json({key: item for key, item in value.items() if key != "view_sha256"}) != view_sha256
        ):
            raise ValueError("xingshi.formal.reading_view_invalid")

    def save_proposal_artifact(
        self,
        job_ref: XingshiFormalJobRef,
        proposal: dict[str, Any],
    ) -> tuple[str, str]:
        serialized = _canonical_json(proposal)
        proposal_sha256 = hashlib.sha256(serialized.encode("utf-8")).hexdigest()
        path = self.directory / "proposals" / f"{proposal_sha256}.json"
        self._write_once(
            path,
            proposal,
            content_addressed=True,
            serialized_body=serialized,
        )
        ticket_sha256 = _sha256_json(job_ref.model_dump(mode="json"))
        binding = {
            "ticket_sha256": ticket_sha256,
            "proposal_sha256": proposal_sha256,
        }
        self._write_once(
            self.directory / "proposal_bindings" / f"{ticket_sha256}.json",
            binding,
        )
        return (
            f"xingshi-formal-proposal:{proposal_sha256}",
            proposal_sha256,
        )

    def load_proposal_artifact(
        self,
        proposal_ref: str,
        expected_sha256: str,
    ) -> dict[str, Any]:
        prefix = "xingshi-formal-proposal:"
        if (
            not proposal_ref.startswith(prefix)
            or proposal_ref[len(prefix) :] != expected_sha256
            or not _SHA256_PATTERN.fullmatch(expected_sha256)
        ):
            raise ValueError("xingshi.formal.proposal_ref_invalid")
        path = self.directory / "proposals" / f"{expected_sha256}.json"
        if not path.is_file():
            raise ValueError("xingshi.formal.proposal_not_found")
        try:
            value = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            raise ValueError("xingshi.formal.proposal_invalid") from None
        if not isinstance(value, dict):
            raise ValueError("xingshi.formal.proposal_invalid")
        return value

    def save_outcome(
        self,
        job_ref: XingshiFormalJobRef,
        outcome: dict[str, Any],
    ) -> dict[str, Any]:
        payload = {
            "job_id": job_ref.job_id,
            "step_id": job_ref.step_id,
            "attempt": job_ref.attempt,
            "beichen_run_id": job_ref.beichen_run_id,
            "input_sha256": job_ref.input_sha256,
            **outcome,
        }
        path = self._outcome_path(job_ref)
        self._write_once(path, payload)
        try:
            self.artifact_lifecycle.record_finalized_outcome(job_ref.model_dump(mode="json"), payload, path)
            self.lifecycle_outcome_error = None
        except Exception as error:
            # Maintenance bookkeeping must not undo or delay a durable outcome.
            self.lifecycle_outcome_error = type(error).__name__
        with self._artifact_lock:
            self._terminal_cache_put(self._outcomes, job_ref, payload)
            self._prepared_outcomes.pop(job_ref, None)
            self._ack_receipts.pop(job_ref, None)
        with self._formal_task_lock:
            self._formal_task_states.pop(job_ref.beichen_run_id, None)
        return self._copy_artifact(payload)

    def _outcome_path(self, job_ref: XingshiFormalJobRef) -> Path:
        key = _sha256_json(job_ref.model_dump(mode="json"))
        return self.directory / "outcomes" / f"{key}.json"

    def _prepared_outcome_path(
        self,
        job_ref: XingshiFormalJobRef,
    ) -> Path:
        key = _sha256_json(job_ref.model_dump(mode="json"))
        return self.directory / "prepared_outcomes" / f"{key}.json"

    def _ack_receipt_path(
        self,
        job_ref: XingshiFormalJobRef,
    ) -> Path:
        key = _sha256_json(job_ref.model_dump(mode="json"))
        return self.directory / "ack_receipts" / f"{key}.json"

    def _formal_task_state_path(self, beichen_run_id: str) -> Path:
        if not beichen_run_id.strip():
            raise ValueError("xingshi.formal.task_binding_invalid")
        key = hashlib.sha256(beichen_run_id.encode("utf-8")).hexdigest()
        return self.directory / "formal_tasks" / f"{key}.json"

    @staticmethod
    def _read_formal_task_state(path: Path) -> dict[str, Any]:
        try:
            value = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, UnicodeDecodeError, json.JSONDecodeError):
            raise ValueError("xingshi.formal.task_state_invalid") from None
        state = XingshiFormalArtifactStore._validate_formal_task_state(value)
        finish = state.get("finish")
        if (isinstance(finish, dict) and "proposal_sha256" in finish
                and finish["proposal_sha256"] != _sha256_json(finish["proposal"])):
            raise ValueError("xingshi.formal.task_state_invalid")
        return state

    @staticmethod
    def _validate_formal_task_state(value: Any) -> dict[str, Any]:
        required_staged = {
            "events",
            "cognitions",
            "relationships",
            "temporary_knowledge",
            "organizations",
            "organization_memberships",
            "journals",
        }
        staged = value.get("staged") if isinstance(value, dict) else None
        binding = value.get("binding") if isinstance(value, dict) else None
        finish = value.get("finish") if isinstance(value, dict) else None
        finish_invalid = False
        if isinstance(finish, dict):
            try:
                proposal = XingshiFormalProposalEnvelope.model_validate(
                    finish.get("proposal")
                )
            except ValidationError:
                finish_invalid = True
            else:
                finish_invalid = (
                    set(finish) not in (
                        {"decision", "proposal"},
                        {"decision", "proposal", "proposal_sha256"},
                    )
                    or ("proposal_sha256" in finish and (
                        not isinstance(finish["proposal_sha256"], str)
                        or not _SHA256_PATTERN.fullmatch(finish["proposal_sha256"])
                    ))
                    or finish.get("decision") not in {"completed", "noop"}
                    or not isinstance(binding, dict)
                    or proposal.run_id != binding.get("formal_run_id")
                    or proposal.step_id != binding.get("formal_step_id")
                    or proposal.source_manifest_sha256
                    != binding.get("formal_source_manifest_sha256")
                )
        lineage = (
            value.get("continuation_lineage") if isinstance(value, dict) else None
        )
        lineage_invalid = lineage is not None and (
            not isinstance(lineage, dict)
            or set(lineage)
            != {
                "origin_beichen_run_id",
                "parent_beichen_run_id",
                "continuation_binding_sha256",
                "source_state_revision",
                "source_state_present",
            }
            or not isinstance(lineage.get("origin_beichen_run_id"), str)
            or not lineage["origin_beichen_run_id"].strip()
            or not isinstance(lineage.get("parent_beichen_run_id"), str)
            or not lineage["parent_beichen_run_id"].strip()
            or not isinstance(lineage.get("continuation_binding_sha256"), str)
            or not _SHA256_PATTERN.fullmatch(
                lineage["continuation_binding_sha256"]
            )
            or not isinstance(lineage.get("source_state_present"), bool)
            or (
                lineage["source_state_present"]
                and (
                    not isinstance(lineage.get("source_state_revision"), int)
                    or isinstance(lineage.get("source_state_revision"), bool)
                    or lineage["source_state_revision"] < 1
                )
            )
            or (
                not lineage["source_state_present"]
                and lineage.get("source_state_revision") is not None
            )
        )
        if (
            not isinstance(value, dict)
            or value.get("schema_version") != 1
            or not isinstance(value.get("revision"), int)
            or isinstance(value.get("revision"), bool)
            or value["revision"] < 1
            or not isinstance(value.get("binding"), dict)
            or not isinstance(staged, dict)
            or set(staged) != required_staged
            or any(not isinstance(staged[name], dict) for name in required_staged)
            or not isinstance(value.get("cognition_candidates"), dict)
            or not isinstance(value.get("local_person_subjects", {}), dict)
            or "reflection_context" not in value
            or value["reflection_context"] is not None
            and not isinstance(value["reflection_context"], dict)
            or "finish" not in value
            or value["finish"] is not None
            and not isinstance(value["finish"], dict)
            or finish_invalid
            or lineage_invalid
        ):
            raise ValueError("xingshi.formal.task_state_invalid")
        local_subjects = value.get("local_person_subjects", {})
        if any(
            not isinstance(alias, str) or not re.fullmatch(r"P[0-9]{6}", alias)
            or not isinstance(candidate_id, str)
            or not re.fullmatch(r"candidate_local_[0-9a-f]{32}", candidate_id)
            for alias, candidate_id in local_subjects.items()
        ) or len(set(local_subjects.values())) != len(local_subjects):
            raise ValueError("xingshi.formal.task_state_invalid")
        return value

    @staticmethod
    def _write_mutable_json(path: Path, payload: dict[str, Any]) -> None:
        serialized = (
            json.dumps(
                payload,
                ensure_ascii=False,
                sort_keys=True,
                separators=(",", ":"),
            )
            + "\n"
        )
        path.parent.mkdir(parents=True, exist_ok=True)
        temporary = path.with_name(f".{path.name}.{os.getpid()}.{uuid4().hex}.tmp")
        try:
            with temporary.open("x", encoding="utf-8", newline="\n") as handle:
                handle.write(serialized)
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(temporary, path)
        finally:
            temporary.unlink(missing_ok=True)

    def _transfer_staging_directory(
        self,
        artifact_kind: XingshiFormalTransferArtifactKind,
        artifact_sha256: str,
    ) -> Path:
        return (
            self.directory / "transfers" / "staging" / artifact_kind / artifact_sha256
        )

    def _transfer_sealed_path(
        self,
        artifact_kind: XingshiFormalTransferArtifactKind,
        artifact_sha256: str,
    ) -> Path:
        return (
            self.directory
            / "transfers"
            / "sealed"
            / artifact_kind
            / f"{artifact_sha256}.json"
        )

    @staticmethod
    def _transfer_descriptor(
        artifact_kind: XingshiFormalTransferArtifactKind,
        artifact_sha256: str,
        total_bytes: int,
    ) -> XingshiFormalTransferArtifactRef:
        return XingshiFormalTransferArtifactRef.model_validate(
            {
                "schema_version": 1,
                "artifact_ref": (
                    f"xingshi-formal-transfer:{artifact_kind}:{artifact_sha256}"
                ),
                "artifact_kind": artifact_kind,
                "artifact_sha256": artifact_sha256,
                "total_bytes": total_bytes,
                "content_type": "application/json",
            }
        )

    @staticmethod
    def _decode_canonical_transfer_json(raw: bytes) -> Any:
        try:
            value = json.loads(raw.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError):
            raise ValueError("xingshi.formal.transfer_json_invalid") from None
        if _canonical_json(value).encode("utf-8") != raw:
            raise ValueError("xingshi.formal.transfer_json_not_canonical")
        return value

    @staticmethod
    def _validate_sealed_transfer(
        descriptor: XingshiFormalTransferArtifactRef,
        path: Path,
    ) -> None:
        if not path.is_file():
            raise ValueError("xingshi.formal.transfer_artifact_not_found")
        if path.stat().st_size != descriptor.total_bytes:
            raise ValueError("xingshi.formal.transfer_artifact_invalid")

    @staticmethod
    def _write_once(
        path: Path,
        payload: dict[str, Any],
        *,
        content_addressed: bool = False,
        serialized_body: str | None = None,
    ) -> None:
        serialized = serialized_body
        if serialized is None:
            serialized = json.dumps(
                payload,
                ensure_ascii=False,
                sort_keys=True,
                separators=(",", ":"),
            )
        serialized += "\n"
        path.parent.mkdir(parents=True, exist_ok=True)
        if path.exists():
            if content_addressed:
                return
            existing = path.read_text(encoding="utf-8")
            if existing != serialized:
                raise ValueError("xingshi.formal.artifact_conflict")
            return
        temporary = path.with_name(f".{path.name}.{os.getpid()}.{uuid4().hex}.tmp")
        try:
            with temporary.open("x", encoding="utf-8", newline="\n") as handle:
                handle.write(serialized)
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(temporary, path)
        except FileExistsError:
            if (
                not content_addressed
                and path.read_text(encoding="utf-8") != serialized
            ):
                raise ValueError("xingshi.formal.artifact_conflict")
        finally:
            temporary.unlink(missing_ok=True)

    @staticmethod
    def _write_bytes_once(
        path: Path,
        payload: bytes,
        *,
        content_addressed: bool = False,
        staging_path: Path | None = None,
    ) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        if path.exists():
            if not content_addressed and path.read_bytes() != payload:
                raise ValueError("xingshi.formal.artifact_conflict")
            return
        temporary = staging_path if staging_path is not None else path.with_name(f".{path.name}.{os.getpid()}.{uuid4().hex}.tmp")
        if staging_path is not None and (temporary.parent.resolve() != path.parent.resolve()
                or not re.fullmatch(rf"\.{re.escape(path.name)}\.[0-9a-f]{{32}}\.tmp", temporary.name)):
            raise ValueError("xingshi.formal.artifact_staging_path_invalid")
        created = False
        try:
            with temporary.open("xb") as handle:
                created = True
                handle.write(payload)
                handle.flush()
                os.fsync(handle.fileno())
            if path.exists():
                if not content_addressed and path.read_bytes() != payload:
                    raise ValueError("xingshi.formal.artifact_conflict")
            else:
                os.replace(temporary, path)
        finally:
            if created:
                temporary.unlink(missing_ok=True)

    def _remove_transfer_staging(
        self,
        artifact_kind: XingshiFormalTransferArtifactKind,
        artifact_sha256: str,
    ) -> None:
        artifact_root = self.directory.resolve()
        staging_root = (self.directory / "transfers" / "staging").resolve()
        try:
            staging_root_relative = staging_root.relative_to(artifact_root)
        except ValueError:
            raise ValueError("xingshi.formal.transfer_staging_path_invalid") from None
        if staging_root_relative.parts != ("transfers", "staging"):
            raise ValueError("xingshi.formal.transfer_staging_path_invalid")

        transfer_dir = self._transfer_staging_directory(
            artifact_kind,
            artifact_sha256,
        ).resolve()
        try:
            transfer_relative = transfer_dir.relative_to(staging_root)
        except ValueError:
            raise ValueError("xingshi.formal.transfer_staging_path_invalid") from None
        if transfer_relative.parts != (artifact_kind, artifact_sha256):
            raise ValueError("xingshi.formal.transfer_staging_path_invalid")
        if transfer_dir.is_dir():
            shutil.rmtree(transfer_dir)


_FORMAL_SUBMIT_TRANSFER_FIELDS: dict[
    str,
    XingshiFormalTransferArtifactKind,
] = {
    "business_source_bundle": "submit_business_source_bundle",
    "formal_table_rows": "formal_table_rows",
    "relationship_subjects": "relationship_subjects",
    "reflection_evidence_bundle": "reflection_evidence_bundle",
}


def materialize_formal_prepare_wire_payload(
    raw_payload: dict[str, Any],
    artifact_store: XingshiFormalArtifactStore,
) -> XingshiFormalPreparePayload:
    value = dict(raw_payload)
    inline = value.pop("host_business_bundle", None)
    if inline is not None:
        raise ValueError("xingshi.formal.inline_transfer_forbidden")
    memory_inline = value.pop("formal_memory_source_bundle", None)
    if memory_inline is not None:
        raise ValueError("xingshi.formal.inline_transfer_forbidden")
    descriptor_value = value.pop("host_business_bundle_artifact", None)
    if descriptor_value is not None:
        descriptor = XingshiFormalTransferArtifactRef.model_validate(descriptor_value)
        value["host_business_bundle"] = artifact_store.load_transfer_json(
            descriptor,
            expected_kind="prepare_host_business_bundle",
        )
    memory_descriptor_value = value.pop(
        "formal_memory_source_bundle_artifact", None
    )
    if memory_descriptor_value is not None:
        descriptor = XingshiFormalTransferArtifactRef.model_validate(
            memory_descriptor_value
        )
        value["formal_memory_source_bundle"] = artifact_store.load_transfer_json(
            descriptor,
            expected_kind="prepare_formal_memory_source_bundle",
        )
    return XingshiFormalPreparePayload.model_validate(value)


def materialize_formal_submit_wire_payload(
    raw_payload: dict[str, Any],
    artifact_store: XingshiFormalArtifactStore,
) -> XingshiFormalSubmitPayload:
    value = dict(raw_payload)
    for field_name, artifact_kind in _FORMAL_SUBMIT_TRANSFER_FIELDS.items():
        inline = value.pop(field_name, None)
        if inline is not None and field_name not in {"formal_table_rows", "relationship_subjects"}:
            raise ValueError("xingshi.formal.inline_transfer_forbidden")
        descriptor_value = value.pop(f"{field_name}_artifact", None)
        if inline is not None and descriptor_value is not None:
            raise ValueError("xingshi.formal.transfer_representation_conflict")
        if descriptor_value is None:
            value[field_name] = inline
            continue
        descriptor = XingshiFormalTransferArtifactRef.model_validate(descriptor_value)
        value[field_name] = artifact_store.load_transfer_json(
            descriptor,
            expected_kind=artifact_kind,
        )
    return XingshiFormalSubmitPayload.model_validate(value)


def compact_formal_outcome_for_wire(
    artifact_store: XingshiFormalArtifactStore,
    outcome: dict[str, Any],
) -> dict[str, Any]:
    encoded = _canonical_json(outcome).encode("utf-8")
    if len(encoded) <= MAX_FORMAL_WIRE_RESPONSE_BYTES:
        return outcome
    output = outcome.get("output")
    if not isinstance(output, dict):
        raise ValueError("xingshi.formal.outcome_too_large")
    descriptor = artifact_store.save_transfer_json("formal_output", output)
    compact = {
        **outcome,
        "output": None,
        "output_artifact": descriptor.model_dump(mode="json"),
    }
    if len(_canonical_json(compact).encode("utf-8")) > (MAX_FORMAL_WIRE_RESPONSE_BYTES):
        raise ValueError("xingshi.formal.outcome_too_large")
    return compact


def proposal_payload(
    envelope: BaseModel,
) -> tuple[dict[str, Any], str]:
    if isinstance(envelope, XingshiFormalProposalEnvelope):
        # Match the Rust proposal wire form: optional business fields are
        # omitted, while the current envelope contract keeps reflection null
        # explicit so an older envelope cannot be mistaken for this version.
        payload = envelope.model_dump(mode="json", exclude_none=True)
        if envelope.self_reflection is None:
            payload["self_reflection"] = None
    else:
        payload = envelope.model_dump(mode="json")
    if isinstance(envelope, XingshiReflectionResult) and envelope.thought is None:
        payload.pop("thought", None)
    return payload, _sha256_json(payload)






def _sanitize_p0_text(value: str) -> str:
    sanitized = re.sub(
        r"(?i)\bdata:[^\s\"'<>]+",
        "[data URL omitted]",
        value,
    )
    sanitized = re.sub(
        r"(?<![A-Za-z0-9+/=])[A-Za-z0-9+/]{256,}={0,2}"
        r"(?![A-Za-z0-9+/=])",
        "[binary value omitted]",
        sanitized,
    )
    return sanitized


def _sanitize_external_text(value: str) -> str:
    return _sanitize_local_paths(_sanitize_p0_text(value))


def _sanitize_local_paths(value: str) -> str:
    sanitized = value
    for pattern in (
        r"(?i)\bfile://[^\s\"'<>]+",
        r"(?i)(?<![A-Za-z0-9_])[A-Z]:[\\/][^\s\"'<>|]+",
        r"(?<![A-Za-z0-9_])\\\\[^\\\s\"'<>]+\\[^\s\"'<>|]+",
        (
            r"(?i)(?<![:/A-Za-z0-9_])"
            r"/(?:Users|etc|home|mnt|opt|private|root|tmp|usr|var)"
            r"/[^\s\"'<>]+"
        ),
    ):
        sanitized = re.sub(
            pattern,
            "[local path omitted]",
            sanitized,
        )
    return sanitized


def _safe_external_text(value: Any, *, max_bytes: int) -> str | None:
    if not isinstance(value, str) or not value:
        return None
    lower = value[:64].lower()
    if lower.startswith("data:") or lower.startswith("file:"):
        return None
    if (
        value.startswith(("/", "\\\\", "//"))
        or re.match(r"^[A-Za-z]:[\\/]", value)
        or re.match(r"^\\\\[?.]\\", value)
    ):
        return None
    if (
        len(value) > 256
        and len(value) % 4 == 0
        and re.fullmatch(r"[A-Za-z0-9+/=]+", value)
    ):
        return None
    value = _sanitize_external_text(value)
    raw = value.encode("utf-8")
    if len(raw) <= max_bytes:
        return value
    chunks = _utf8_chunks(value, max_bytes)
    return chunks[0] if chunks else None












def _build_evidence_batches(
    items: list[dict[str, Any]],
    *,
    tier: str,
) -> list[dict[str, Any]]:
    fragments: list[dict[str, Any]] = []
    for item in items:
        display = {
            "section": item["section"],
            "value": item["value"],
        }
        text = _canonical_json(display)
        record_id = str(item["record_id"])
        chunk_bytes = MAX_FORMAL_EVIDENCE_FRAGMENT_BYTES
        while True:
            texts = _utf8_chunks(text, chunk_bytes)
            char_start = 0
            candidate_fragments: list[dict[str, Any]] = []
            for index, chunk in enumerate(texts):
                char_end_exclusive = char_start + len(chunk)
                chunk_raw = chunk.encode("utf-8")
                candidate_fragments.append(
                    {
                        "record_id": record_id,
                        "fragment_index": index + 1,
                        "fragment_count": len(texts),
                        "char_start": char_start,
                        "char_end_exclusive": char_end_exclusive,
                        "utf8_bytes": len(chunk_raw),
                        "text": chunk,
                        "memory_refs": sorted(
                            set(str(value) for value in item["memory_refs"])
                        ),
                        "evidence_refs": sorted(
                            set(str(value) for value in item["evidence_refs"])
                        ),
                    }
                )
                char_start = char_end_exclusive
            if all(
                len(
                    _canonical_json(
                        _evidence_batch(
                            tier=tier,
                            ordinal=1,
                            fragments=[fragment],
                        )
                    ).encode("utf-8")
                )
                <= MAX_FORMAL_EVIDENCE_BATCH_STORED_BYTES
                for fragment in candidate_fragments
            ):
                fragments.extend(candidate_fragments)
                break
            chunk_bytes //= 2
            if chunk_bytes < 256:
                raise ValueError("xingshi.formal.evidence_item_unbatchable")

    if not fragments:
        return []

    batches: list[dict[str, Any]] = []
    current: list[dict[str, Any]] = []
    for fragment in fragments:
        candidate = _evidence_batch(
            tier=tier,
            ordinal=len(batches) + 1,
            fragments=[*current, fragment],
        )
        if (
            current
            and len(_canonical_json(candidate).encode("utf-8"))
            > MAX_FORMAL_EVIDENCE_BATCH_STORED_BYTES
        ):
            batches.append(
                _evidence_batch(
                    tier=tier,
                    ordinal=len(batches) + 1,
                    fragments=current,
                )
            )
            current = [fragment]
        else:
            current.append(fragment)
    if current:
        batches.append(
            _evidence_batch(
                tier=tier,
                ordinal=len(batches) + 1,
                fragments=current,
            )
        )
    if any(
        len(_canonical_json(batch).encode("utf-8"))
        > MAX_FORMAL_EVIDENCE_BATCH_STORED_BYTES
        for batch in batches
    ):
        raise ValueError("xingshi.formal.evidence_batch_too_large")
    return batches


def _restricted_reading_view_receipt(
    *,
    manifest_ref: str,
    manifest_sha256: str,
    manifest: dict[str, Any],
) -> dict[str, Any]:
    p0_descriptors = sorted(
        (item for item in manifest["batches"] if item["tier"] == "p0"),
        key=lambda item: int(item["ordinal"]),
    )
    batches = [
        {
            "ordinal": index,
            "batch_ref": descriptor["batch_ref"],
            "batch_sha256": descriptor["batch_sha256"],
            "record_count": descriptor["record_count"],
            "char_count": descriptor["char_count"],
            "stored_bytes": descriptor["stored_bytes"],
            "tier": "p0",
            "fragments": descriptor["fragments"],
        }
        for index, descriptor in enumerate(p0_descriptors, start=1)
    ]
    allowed_source_refs = sorted(
        {
            str(value)
            for descriptor in p0_descriptors
            for value in descriptor["memory_refs"]
        }
    )
    projection = {
        "version": XINGSHI_FORMAL_READING_VIEW_VERSION,
        "projection_policy_id": XINGSHI_P0_POLICY_ID,
        "input_ref": manifest_ref,
        "input_sha256": manifest_sha256,
        "batch_refs": [item["batch_ref"] for item in batches],
        "allowed_source_refs": allowed_source_refs,
    }
    projection_sha256 = _sha256_json(projection)
    projection_ref = f"xingshi-formal-p0:{projection_sha256}"
    stats = manifest["p0_projection"]
    body = {
        "schema_version": 2,
        "projection_policy_id": XINGSHI_P0_POLICY_ID,
        "input_ref": manifest_ref,
        "input_sha256": manifest_sha256,
        "projection_ref": projection_ref,
        "projection_sha256": projection_sha256,
        "fragment_max_bytes": MAX_FORMAL_EVIDENCE_FRAGMENT_BYTES,
        "batches": batches,
        "allowed_source_refs": allowed_source_refs,
        "total_chars": stats["total_chars"],
        "non_tool_chars": stats["non_tool_chars"],
        "tool_chars": stats["tool_chars"],
        "tool_activity_present": stats["tool_activity_present"],
        "tool_chain_count": stats["tool_chain_count"],
        "suppressed_chain_count": stats["suppressed_chain_count"],
        "tool_record_count": stats["tool_record_count"],
        "suppressed_tool_record_count": (stats["suppressed_tool_record_count"]),
        "tool_ratio_micros": stats["tool_ratio_micros"],
        "target_ratio_micros": stats["target_ratio_micros"],
        "hard_limit_ratio_micros": (stats["hard_limit_ratio_micros"]),
    }
    return {
        **body,
        "receipt_sha256": _sha256_json(body),
    }


def _bounded_p0_projection(
    primary_items: list[dict[str, Any]],
    tool_chains: list[dict[str, Any]],
    *,
    activity_hint_is_metadata: bool = False,
) -> tuple[list[dict[str, Any]], dict[str, Any]]:
    non_tool_chars = sum(
        len(
            _canonical_json(
                {
                    "section": item["section"],
                    "value": item["value"],
                }
            )
        )
        for item in primary_items
    )
    target_tool_chars = (
        non_tool_chars
        * P0_TOOL_RATIO_TARGET_MICROS
        // (1_000_000 - P0_TOOL_RATIO_TARGET_MICROS)
    )
    tool_record_count = sum(int(item["record_count"]) for item in tool_chains)
    selected_tool_items: list[dict[str, Any]] = []
    if tool_chains:
        global_summary = P0_TOOL_ACTIVITY_HINT
        global_item = {
            "section": "tool_activity",
            "record_id": "p0tool_activity",
            "memory_refs": [],
            "evidence_refs": [],
            "value": global_summary,
        }
        global_chars = len(
            _canonical_json(
                {
                    "section": global_item["section"],
                    "value": global_item["value"],
                }
            )
        )
        if activity_hint_is_metadata or global_chars <= target_tool_chars:
            selected_tool_items.append(global_item)

    rendered_tool_chars = sum(
        len(
            _canonical_json(
                {
                    "section": item["section"],
                    "value": item["value"],
                }
            )
        )
        for item in selected_tool_items
    )
    # A generic activity marker has no tool payload.  Count it as structural
    # metadata for the ratio contract so a source containing only tool records
    # still communicates that activity occurred without consuming the payload
    # allowance reserved for ordinary dialogue and subject information.
    tool_projection_chars = 0 if activity_hint_is_metadata else rendered_tool_chars
    if activity_hint_is_metadata:
        non_tool_chars += rendered_tool_chars
    total_reading_chars = non_tool_chars + tool_projection_chars
    tool_ratio_micros = (
        tool_projection_chars * 1_000_000 // total_reading_chars
        if total_reading_chars
        else 0
    )
    if tool_ratio_micros > P0_TOOL_RATIO_HARD_LIMIT_MICROS:
        raise ValueError("xingshi.formal.p0_tool_ratio_exceeded")
    receipt_body = {
        "projection_policy_id": XINGSHI_P0_POLICY_ID,
        "non_tool_chars": non_tool_chars,
        "tool_chars": tool_projection_chars,
        "total_chars": total_reading_chars,
        "tool_ratio_micros": tool_ratio_micros,
        "target_ratio_micros": (P0_TOOL_RATIO_TARGET_MICROS),
        "hard_limit_ratio_micros": (P0_TOOL_RATIO_HARD_LIMIT_MICROS),
        "tool_activity_present": bool(tool_chains),
        "tool_chain_count": len(tool_chains),
        "tool_record_count": tool_record_count,
        "suppressed_chain_count": len(tool_chains),
        "suppressed_tool_record_count": tool_record_count,
    }
    return [
        *primary_items,
        *selected_tool_items,
    ], receipt_body


def _evidence_batch(
    *,
    tier: str,
    ordinal: int,
    fragments: list[dict[str, Any]],
) -> dict[str, Any]:
    memory_refs = sorted(
        {str(value) for fragment in fragments for value in fragment["memory_refs"]}
    )
    evidence_refs = sorted(
        {str(value) for fragment in fragments for value in fragment["evidence_refs"]}
    )
    return {
        "version": XINGSHI_EVIDENCE_BATCH_VERSION,
        "tier": tier,
        "ordinal": ordinal,
        "fragment_count": len(fragments),
        "record_count": len({str(fragment["record_id"]) for fragment in fragments}),
        "char_count": (
            sum(len(str(fragment["text"])) for fragment in fragments)
            + max(0, len(fragments) - 1)
        ),
        "memory_refs": memory_refs,
        "evidence_refs": evidence_refs,
        "fragments": fragments,
    }


def _stored_evidence_batch_bytes(batch: dict[str, Any]) -> int:
    stored = {key: value for key, value in batch.items() if key != "batch_sha256"}
    return len(_canonical_json(stored).encode("utf-8"))


def _utf8_chunks(value: str, max_bytes: int) -> list[str]:
    encoded = value.encode("utf-8")
    if len(encoded) <= max_bytes:
        return [value]
    chunks: list[str] = []
    start = 0
    while start < len(encoded):
        end = min(start + max_bytes, len(encoded))
        while end > start:
            try:
                chunk = encoded[start:end].decode("utf-8")
                break
            except UnicodeDecodeError:
                end -= 1
        if end == start:
            raise ValueError("xingshi.formal.evidence_utf8_invalid")
        chunks.append(chunk)
        start = end
    return chunks


def _validate_manifest_binding(
    manifest: dict[str, Any],
    payload: XingshiFormalSubmitPayload,
) -> None:
    expected = {
        "workspace_id": payload.workspace_id,
        "task_kind": payload.task_kind.value,
        "period_key": payload.period_key,
        "source_fingerprint_sha256": payload.source_fingerprint_sha256,
        "target_journal_binding": payload.target_journal_binding.model_dump(
            mode="json"
        ),
        "graph_hash": payload.graph_hash,
        "binding_version": payload.binding_version,
        "prompt_bundle_hash": payload.prompt_bundle_hash,
        "route": {
            "channel_id": payload.channel_id,
            "model_id": payload.model_id,
            "generation": payload.route_generation,
        },
    }
    actual = {key: manifest.get(key) for key in expected}
    manifest_run_id = manifest.get("run_id")
    if actual != expected or (
        manifest_run_id is not None and manifest_run_id != payload.run_id
    ):
        raise ValueError("xingshi.formal.source_manifest_binding_mismatch")


def _iso_week_dates(period_key: str) -> list[str]:
    match = _ISO_WEEK_PATTERN.fullmatch(period_key)
    if match is None:
        raise ValueError("formal weekly period key is invalid")
    year = int(match.group(1))
    week = int(match.group(2))
    try:
        monday = date.fromisocalendar(year, week, 1)
    except ValueError as exc:
        raise ValueError("formal weekly period key is invalid") from exc
    return [(monday + timedelta(days=offset)).isoformat() for offset in range(7)]


def _daily_period_iso_week(period_key: str) -> str:
    """Render the ISO week used by daily event and relationship proposals."""

    _validate_period_key(XingshiFormalTaskKind.DAILY_EVENT, period_key)
    iso_year, iso_week, _ = date.fromisoformat(period_key).isocalendar()
    return f"{iso_year:04d}-W{iso_week:02d}"


def _weekly_window_for_timezone(
    period_key: str,
    timezone_name: str,
) -> tuple[int, int]:
    dates = _iso_week_dates(period_key)
    try:
        local_zone = ZoneInfo(timezone_name)
    except (KeyError, ValueError) as exc:
        raise ValueError("formal timezone name is invalid") from exc
    monday = date.fromisoformat(dates[0])
    local_start = datetime.combine(monday, time.min, tzinfo=local_zone)
    local_end = datetime.combine(
        monday + timedelta(days=7),
        time.min,
        tzinfo=local_zone,
    )
    return (
        int(local_start.timestamp() * 1000),
        int(local_end.timestamp() * 1000),
    )


def _formal_period_window_for_timezone(
    task_kind: XingshiFormalTaskKind,
    period_key: str,
    timezone_name: str,
    *,
    yearly_target_year: bool = False,
) -> tuple[int, int]:
    if task_kind in {
        XingshiFormalTaskKind.DAILY_EVENT,
        XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE,
        XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION,
    }:
        _validate_period_key(task_kind, period_key)
        try:
            local_zone = ZoneInfo(timezone_name)
        except (KeyError, ValueError) as exc:
            raise ValueError("formal timezone name is invalid") from exc
        start = date.fromisoformat(period_key)
        end = start + timedelta(days=1)
        return (
            int(datetime.combine(start, time.min, tzinfo=local_zone).timestamp() * 1000),
            int(datetime.combine(end, time.min, tzinfo=local_zone).timestamp() * 1000),
        )
    if task_kind == XingshiFormalTaskKind.WEEKLY_JOURNAL:
        return _weekly_window_for_timezone(period_key, timezone_name)
    _validate_period_key(task_kind, period_key)
    try:
        local_zone = ZoneInfo(timezone_name)
    except (KeyError, ValueError) as exc:
        raise ValueError("formal timezone name is invalid") from exc
    if task_kind in {
        XingshiFormalTaskKind.MONTHLY_JOURNAL,
        XingshiFormalTaskKind.MONTHLY_BACKUP,
    }:
        year, month = (int(value) for value in period_key.split("-"))
        start = date(year, month, 1)
        end = date(year + 1, 1, 1) if month == 12 else date(year, month + 1, 1)
    else:
        year = int(_yearly_source_year_key(period_key, yearly_target_year))
        start = date(year, 1, 1)
        end = date(year + 1, 1, 1)
    local_start = datetime.combine(start, time.min, tzinfo=local_zone)
    local_end = datetime.combine(end, time.min, tzinfo=local_zone)
    return (
        int(local_start.timestamp() * 1000),
        int(local_end.timestamp() * 1000),
    )




def _validate_period_key(
    task_kind: XingshiFormalTaskKind,
    period_key: str,
) -> None:
    if task_kind in {
        XingshiFormalTaskKind.DAILY_EVENT,
        XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE,
        XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION,
    }:
        if not re.fullmatch(r"[0-9]{4}-(0[1-9]|1[0-2])-(0[1-9]|[12][0-9]|3[01])", period_key):
            raise ValueError("formal daily period key is invalid")
        try:
            date.fromisoformat(period_key)
        except ValueError as exc:
            raise ValueError("formal daily period key is invalid") from exc
        return
    if task_kind == XingshiFormalTaskKind.WEEKLY_JOURNAL:
        _iso_week_dates(period_key)
        return
    if task_kind in {
        XingshiFormalTaskKind.MONTHLY_JOURNAL,
        XingshiFormalTaskKind.MONTHLY_BACKUP,
    }:
        if not re.fullmatch(
            r"[0-9]{4}-(0[1-9]|1[0-2])",
            period_key,
        ) or period_key.startswith("0000-"):
            raise ValueError("formal monthly period key is invalid")
        return
    if not re.fullmatch(r"[0-9]{4}", period_key) or period_key == "0000":
        raise ValueError("formal yearly period key is invalid")


def _expected_journal_binding(
    task_kind: XingshiFormalTaskKind,
    period_key: str,
) -> tuple[str, str, str, str]:
    _validate_period_key(task_kind, period_key)
    if task_kind == XingshiFormalTaskKind.WEEKLY_JOURNAL:
        values = _iso_week_dates(period_key)
        return "weekly", period_key, values[0], values[-1]
    if task_kind == XingshiFormalTaskKind.MONTHLY_JOURNAL:
        year, month = (int(value) for value in period_key.split("-"))
        start = date(year, month, 1)
        if month == 12:
            next_month = date(year + 1, 1, 1)
        else:
            next_month = date(year, month + 1, 1)
        return (
            "monthly",
            period_key,
            start.isoformat(),
            (next_month - timedelta(days=1)).isoformat(),
        )
    if task_kind == XingshiFormalTaskKind.YEARLY_JOURNAL:
        return (
            "yearly",
            period_key,
            f"{period_key}-01-01",
            f"{period_key}-12-31",
        )
    raise ValueError("monthly backup has no journal binding")


def _target_journal_absence_proof_sha256(
    *,
    workspace_id: str,
    task_kind: XingshiFormalTaskKind,
    period_key: str,
    journal_id: str,
) -> str:
    """Canonical absence proof frozen by the trusted host source reader."""

    return _sha256_json(
        {
            "proof_kind": "xingshi.journal_absent_at_freeze.v1",
            "workspace_id": workspace_id,
            "task_kind": task_kind.value,
            "period_key": period_key,
            "journal_id": journal_id,
        }
    )


def _validate_target_journal_binding(
    binding: XingshiTargetJournalBinding,
    *,
    workspace_id: str,
    task_kind: XingshiFormalTaskKind,
    period_key: str,
) -> None:
    if task_kind in {
        XingshiFormalTaskKind.DAILY_EVENT,
        XingshiFormalTaskKind.DAILY_COGNITION_AND_TEMPORARY_KNOWLEDGE,
        XingshiFormalTaskKind.DAILY_RELATIONSHIP_AND_ORGANIZATION,
    }:
        expected_id = f"daily:{task_kind.value}:{period_key}"
        if (
            binding.journal_id != expected_id
            or binding.snapshot is not None
            or binding.expected_revision is not None
            or binding.absence_proof_sha256 is None
        ):
            raise ValueError("daily target absence binding is invalid")
        return
    (
        journal_kind,
        expected_journal_id,
        expected_period_start,
        expected_period_end,
    ) = _expected_journal_binding(task_kind, period_key)
    if binding.journal_id != expected_journal_id:
        raise ValueError("target journal period binding is invalid")
    snapshot = binding.snapshot
    if snapshot is None:
        if binding.absence_proof_sha256 is None:
            raise ValueError("target journal absence proof is invalid")
        return
    if (
        snapshot.period_start != expected_period_start
        or snapshot.period_end != expected_period_end
        or (
            journal_kind != "monthly"
            and (
                snapshot.last_month_plan_review is not None
                or snapshot.new_month_plan is not None
            )
        )
    ):
        raise ValueError("target journal snapshot period is invalid")


def _yearly_source_year_key(period_key: str, target_year: bool) -> str:
    _validate_period_key(XingshiFormalTaskKind.YEARLY_JOURNAL, period_key)
    year = int(period_key) - int(target_year)
    if not 1 <= year <= 9999:
        raise ValueError("formal yearly source year is invalid")
    return f"{year:04}"


def _valid_yearly_source_periods(
    target_year: str,
    periods: list[str],
) -> bool:
    if not periods:
        return True
    expected_year = f"{target_year}-"
    if any(
        not re.fullmatch(r"\d{4}-(0[1-9]|1[0-2])", value)
        or not value.startswith(expected_year)
        for value in periods
    ):
        return False
    months = [int(value[-2:]) for value in periods]
    # Schedule completeness is checked by the host; a manual yearly journal can
    # select only some completed months without changing the hash contract.
    return months == sorted(set(months))




def _validate_query_terms(
    values: list[str],
    *,
    require_neutral: bool,
) -> None:
    normalized: set[str] = set()
    for value in values:
        if (
            not value
            or len(value.encode("utf-8")) > 256
            or len(value) > 160
            or value.strip() != value
            or value.lower() in normalized
        ):
            raise ValueError("cognition query term is invalid")
        normalized.add(value.lower())
        if not require_neutral:
            continue
        lower = value.lower()
        words = {item for item in re.split(r"[^a-zA-Z0-9]+", lower) if item}
        if words & _NEUTRAL_FORBIDDEN_WORDS or any(
            phrase in lower for phrase in _NEUTRAL_FORBIDDEN_PHRASES
        ):
            raise ValueError("cognition query term is directional")






def _require_identifier(value: str, label: str) -> None:
    if not _IDENTIFIER_PATTERN.fullmatch(value):
        raise ValueError(f"{label} identifier is invalid")


def _validate_source_refs(
    values: list[str],
    *,
    allow_empty: bool,
    max_refs: int = 128,
) -> None:
    if (not allow_empty and not values) or len(values) > max_refs:
        raise ValueError("proposal source refs are invalid")
    if len(values) != len(set(values)):
        raise ValueError("proposal source refs contain duplicates")
    for value in values:
        if not (
            _IDENTIFIER_PATTERN.fullmatch(value)
            or _CANONICAL_MEMORY_ID_PATTERN.fullmatch(value)
        ):
            raise ValueError("source ref identifier is invalid")


def _validate_tags(values: list[str]) -> None:
    normalized: set[str] = set()
    if len(values) > 32:
        raise ValueError("cognition tags are invalid")
    for value in values:
        key = value.lower()
        if (
            not value
            or value.strip() != value
            or len(value.encode("utf-8")) > MAX_FORMAL_COMMIT_TAG_BYTES
            or key in normalized
        ):
            raise ValueError("cognition tag is invalid")
        normalized.add(key)


def _validate_unique_model_ids(
    values: list[Any],
    identifier: Any,
    label: str,
) -> None:
    identifiers = [identifier(item) for item in values]
    if len(identifiers) != len(set(identifiers)):
        raise ValueError(f"{label} proposals contain duplicates")


def _validate_cognition_transaction(
    envelope: XingshiFormalProposalEnvelope,
) -> None:
    current = {item.payload.cognition_id: item for item in envelope.cognitions}
    if len(current) != len(envelope.cognitions):
        raise ValueError("current cognition proposals contain duplicates")
    revision_ids = [item.revision_id for item in envelope.cognition_revisions]
    if len(revision_ids) != len(set(revision_ids)):
        raise ValueError("cognition revisions contain duplicates")
    revisions = {
        item.new_cognition.cognition_id: item
        for item in envelope.cognition_revisions
        if item.new_cognition is not None
    }
    if len(revisions) != sum(
        item.new_cognition is not None for item in envelope.cognition_revisions
    ):
        raise ValueError("cognition revisions target duplicates")
    if set(current) != set(revisions):
        raise ValueError("cognition current and revision must be synchronized")

    split_sources: Counter[str] = Counter()
    for cognition_id, cognition in current.items():
        revision = revisions[cognition_id]
        if (
            revision.new_cognition != cognition.payload
        ):
            raise ValueError("cognition transaction payload mismatch")
        primary = [item for item in revision.operations if item.kind != "retire"]
        if len(primary) != 1:
            raise ValueError("cognition revision requires one primary operation")
        operation = primary[0]
        affected = set(operation.old_cognition_ids)
        old_revisions = {
            item.cognition_id: item.revision for item in revision.all_old_refs
        }
        expected = cognition.expected_revision
        if operation.kind == "create":
            valid = expected is None and not affected
        elif operation.kind in {"replace", "retag", "reweight"}:
            valid = (
                len(affected) == 1
                and cognition_id in affected
                and expected is not None
                and old_revisions.get(cognition_id) == expected
            )
        elif operation.kind == "merge":
            valid = len(affected) >= 2 and (
                (
                    expected is not None
                    and cognition_id in affected
                    and old_revisions.get(cognition_id) == expected
                )
                or (
                    expected is None
                    and cognition_id not in affected
                    and cognition_id not in old_revisions
                )
            )
        elif operation.kind == "split":
            valid = len(affected) == 1 and (
                (
                    expected is not None
                    and cognition_id in affected
                    and old_revisions.get(cognition_id) == expected
                )
                or (
                    expected is None
                    and cognition_id not in affected
                    and cognition_id not in old_revisions
                )
            )
            if valid:
                split_sources[next(iter(affected))] += 1
        else:
            valid = False
        if not valid:
            raise ValueError("cognition operation transition is invalid")
    if any(count < 2 for count in split_sources.values()):
        raise ValueError("cognition split requires multiple outputs")








































def _canonical_json(value: Any) -> str:
    return json.dumps(
        value,
        allow_nan=False,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    )












def _sha256_json(value: Any) -> str:
    return hashlib.sha256(_canonical_json(value).encode("utf-8")).hexdigest()


def _sha256_parts(*parts: str) -> str:
    digest = hashlib.sha256()
    for part in parts:
        encoded = part.encode("utf-8")
        digest.update(len(encoded).to_bytes(8, byteorder="big"))
        digest.update(encoded)
    return digest.hexdigest()
