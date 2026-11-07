from __future__ import annotations

from collections.abc import Callable
from enum import StrEnum
from typing import Literal, Protocol, Self

from pydantic import Field, JsonValue, field_validator, model_serializer, model_validator

from .artifacts import (
    ArtifactSourceKind,
    ProjectedArtifactBundle,
    ProjectionSurface,
    validate_model_projection_payload,
)
from .contracts import (
    ArtifactRef,
    ProvenanceRef,
    WorkbenchV2Contract,
    canonical_json_bytes,
)
from .context_contracts import ContextLimitSnapshot
from .store.records import CheckpointRecord, LedgerHead
from .tool_artifacts import (
    CanonicalArtifactCommitReadback,
    canonical_tool_attachment_lineage,
    unique_tool_artifact_refs,
)


COMPACTION_SCHEMA_VERSION: Literal["1.0"] = "1.0"
SEMANTIC_CHECKPOINT_KIND = "semantic_context"

_SHA256_PATTERN = r"^[0-9a-f]{64}$"
_REFERENCE_PATTERN = r"^[A-Za-z0-9][A-Za-z0-9._:@/-]{0,191}$"


class CompactionError(RuntimeError):
    pass


class ContextCompactionProviderError(CompactionError):
    """A provider failure while asking the model to write a rolling note."""

    def __init__(
        self,
        code: str,
        message: str,
        *,
        retryable: bool = False,
    ) -> None:
        self.code = code
        self.message = message
        self.retryable = retryable
        super().__init__(message)


class ContextCompactionResult(WorkbenchV2Contract):
    """The model note plus the exact retained transport that produced it."""

    rolling_note: str = Field(min_length=1)
    transport_step_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=_REFERENCE_PATTERN,
    )

    @field_validator("rolling_note")
    @classmethod
    def normalize_rolling_note(cls, value: str) -> str:
        note = value.strip()
        if not note:
            raise ValueError("rolling note must be non-blank")
        return note


class SemanticCheckpointCorruptionError(CompactionError):
    pass


def calculate_effective_context_target(
    *,
    configured_target_tokens: int,
) -> ContextLimitSnapshot:
    selected = configured_target_tokens
    return ContextLimitSnapshot(
        configured_target_tokens=configured_target_tokens,
        selected_context_limit_tokens=selected,
        effective_input_limit_tokens=selected,
        compaction_trigger_tokens=selected,
    )


class AtomicExchangeKind(StrEnum):
    TOOL = "tool"
    WEB = "web"
    PROVIDER = "provider"
    CHILD = "child"


class AtomicExchangeTerminalState(StrEnum):
    SUCCEEDED = "succeeded"
    FAILED = "failed"
    CANCELLED = "cancelled"
    OUTCOME_UNKNOWN = "outcome_unknown"
    REPORT_MISSING = "report_missing"


class AtomicContextExchange(WorkbenchV2Contract):
    """A closed call/result unit. Neither side is independently selectable."""

    schema_version: Literal["1.0"] = COMPACTION_SCHEMA_VERSION
    exchange_id: str = Field(min_length=1, max_length=192, pattern=_REFERENCE_PATTERN)
    exchange_kind: AtomicExchangeKind
    call_ref: str = Field(min_length=1, max_length=192, pattern=_REFERENCE_PATTERN)
    call_sha256: str = Field(pattern=_SHA256_PATTERN)
    result_ref: str = Field(min_length=1, max_length=192, pattern=_REFERENCE_PATTERN)
    result_sha256: str = Field(pattern=_SHA256_PATTERN)
    terminal_state: AtomicExchangeTerminalState
    raw_content_sha256: str = Field(pattern=_SHA256_PATTERN)
    projection_bundle: ProjectedArtifactBundle
    tool_feedback: dict[str, JsonValue] | None = None
    canonical_artifact_commits: tuple[CanonicalArtifactCommitReadback, ...] = Field(
        default=(), max_length=16
    )
    artifact_refs: tuple[ArtifactRef, ...] = Field(min_length=1, max_length=512)
    provenance_refs: tuple[ProvenanceRef, ...] = Field(default=(), max_length=512)
    receipt_ref: str | None = Field(
        default=None, min_length=1, max_length=192, pattern=_REFERENCE_PATTERN
    )
    closed_sequence: int = Field(ge=1)

    @model_serializer(mode="wrap")
    def omit_empty_attachment_commits(self, handler):
        payload = handler(self)
        if not self.canonical_artifact_commits:
            payload.pop("canonical_artifact_commits", None)
        if self.tool_feedback is None:
            payload.pop("tool_feedback", None)
        return payload

    @model_validator(mode="after")
    def validate_atomic_exchange(self) -> Self:
        bundle = self.projection_bundle
        descriptor = bundle.descriptor
        if self.tool_feedback is not None:
            if self.exchange_kind not in {AtomicExchangeKind.TOOL, AtomicExchangeKind.WEB}:
                raise ValueError("tool feedback belongs only to tool exchanges")
            validate_model_projection_payload(self.tool_feedback)
        allowed_source_kinds = {
            AtomicExchangeKind.TOOL: {ArtifactSourceKind.TOOL_RESULT},
            AtomicExchangeKind.WEB: {ArtifactSourceKind.WEB_RESULT},
            AtomicExchangeKind.PROVIDER: {ArtifactSourceKind.PROVIDER_RESULT},
            AtomicExchangeKind.CHILD: {ArtifactSourceKind.CHILD_RESULT},
        }[self.exchange_kind]
        if bundle.model.surface is not ProjectionSurface.MODEL:
            raise ValueError("atomic exchange is not bound to a MODEL projection")
        if descriptor.source_kind not in allowed_source_kinds:
            raise ValueError("atomic exchange kind disagrees with its artifact descriptor")
        if (
            descriptor.call_ref != self.call_ref
            or descriptor.result_ref != self.result_ref
            or descriptor.terminal_state.value != self.terminal_state.value
            or descriptor.artifact.sha256 != self.raw_content_sha256
            or descriptor.receipt_ref != self.receipt_ref
        ):
            raise ValueError("atomic exchange disagrees with its projection bundle")
        attachment_refs, attachment_provenance = canonical_tool_attachment_lineage(
            descriptor, self.canonical_artifact_commits
        )
        expected_artifact_refs = (
            unique_tool_artifact_refs((*bundle.lineage_artifact_refs, *attachment_refs))
            if self.canonical_artifact_commits
            else bundle.lineage_artifact_refs
        )
        if self.artifact_refs != expected_artifact_refs:
            raise ValueError("atomic exchange lineage differs from its projection bundle")
        if self.canonical_artifact_commits and self.provenance_refs != (
            descriptor.provenance, *attachment_provenance
        ):
            raise ValueError("atomic exchange attachment provenance differs from its proof")
        if descriptor.provenance not in self.provenance_refs:
            raise ValueError("atomic exchange omits canonical artifact provenance")
        artifact_keys = [
            (item.artifact_ref, item.sha256) for item in self.artifact_refs
        ]
        if len(set(artifact_keys)) != len(artifact_keys):
            raise ValueError("atomic exchange artifact refs must be unique")
        provenance_keys = [item.provenance_ref for item in self.provenance_refs]
        if len(set(provenance_keys)) != len(provenance_keys):
            raise ValueError("atomic exchange provenance refs must be unique")
        if self.terminal_state is AtomicExchangeTerminalState.OUTCOME_UNKNOWN:
            if self.receipt_ref is None:
                raise ValueError("outcome_unknown exchange requires responsibility receipt")
        if self.terminal_state is AtomicExchangeTerminalState.REPORT_MISSING:
            if self.exchange_kind is not AtomicExchangeKind.CHILD:
                raise ValueError("report_missing is only valid for child exchange")
        return self

    @property
    def model_projection_artifact(self) -> ArtifactRef:
        return self.projection_bundle.model.artifact


class ChildContextSummary(WorkbenchV2Contract):
    schema_version: Literal["1.0"] = COMPACTION_SCHEMA_VERSION
    assignment_id: str = Field(min_length=1, max_length=192, pattern=_REFERENCE_PATTERN)
    terminal_state: AtomicExchangeTerminalState
    conclusion: str = Field(min_length=1, max_length=32_768)
    plan_recommendations: tuple[str, ...] = Field(default=(), max_length=256)
    unresolved_items: tuple[str, ...] = Field(default=(), max_length=256)
    artifact_refs: tuple[ArtifactRef, ...] = Field(default=(), max_length=512)
    provenance_refs: tuple[ProvenanceRef, ...] = Field(default=(), max_length=512)
    budget_consumed_sha256: str = Field(pattern=_SHA256_PATTERN)
    effect_receipt_refs: tuple[str, ...] = Field(default=(), max_length=1_024)

    @field_validator("conclusion")
    @classmethod
    def reject_identity_fields_in_summary(cls, value: str) -> str:
        if value != value.strip() or not value:
            raise ValueError("child conclusion must be non-blank and trimmed")
        return value

    @model_validator(mode="after")
    def validate_model_safe_summary(self) -> Self:
        validate_model_projection_payload(
            {
                "conclusion": self.conclusion,
                "plan_recommendations": self.plan_recommendations,
                "unresolved_items": self.unresolved_items,
            }
        )
        return self


class RollingCompactionFacts(WorkbenchV2Contract):
    """The durable fence used when saving a model-written rolling note.

    This object deliberately contains no reconstructed goal, plan, budget, tool
    exchange, or child state. Those facts remain in the ledger. The note is the
    only semantic input to a compaction checkpoint and is supplied separately
    by the provider-facing compaction call.
    """

    execution_id: str = Field(min_length=1, max_length=192, pattern=_REFERENCE_PATTERN)
    generation: int = Field(ge=1)
    b04_head_sequence: int = Field(ge=1)
    b04_head_transaction_sha256: str = Field(pattern=_SHA256_PATTERN)
    context_revision: int = Field(ge=0)
    checkpoint_revision: int = Field(ge=1)
    previous_checkpoint_sha256: str | None = Field(
        default=None, pattern=_SHA256_PATTERN
    )

    @model_validator(mode="after")
    def validate_checkpoint_fence(self) -> Self:
        if self.checkpoint_revision == 1:
            if self.previous_checkpoint_sha256 is not None:
                raise ValueError("first checkpoint cannot have a predecessor")
        elif self.previous_checkpoint_sha256 is None:
            raise ValueError("successive checkpoint requires a predecessor")
        return self


class SemanticCheckpointState(WorkbenchV2Contract):
    """The complete model-written rolling note and its two context counters."""

    context_revision: int = Field(ge=0)
    checkpoint_revision: int = Field(ge=1)
    rolling_note: str = Field(min_length=1)
    pending_transport_step_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=_REFERENCE_PATTERN,
    )

    @field_validator("rolling_note")
    @classmethod
    def reject_blank_note(cls, value: str) -> str:
        if not value.strip():
            raise ValueError("rolling note must be non-blank")
        return value

class SemanticCheckpointPayload(WorkbenchV2Contract):
    state: SemanticCheckpointState


class SemanticCheckpointStorePort(Protocol):
    def load_head(self, execution_id: str) -> LedgerHead: ...

    def save_checkpoint(
        self,
        execution_id: str,
        *,
        expected_sequence: int,
        expected_generation: int,
        expected_checkpoint_payload_sha256: str | None,
        checkpoint_kind: str,
        payload: dict[str, JsonValue],
        artifact_refs: tuple[ArtifactRef, ...] = (),
        created_at_unix_ms: int | None = None,
    ) -> CheckpointRecord: ...

    def load_checkpoint(self, execution_id: str) -> CheckpointRecord | None: ...

    def replace_checkpoint_payload(
        self,
        execution_id: str,
        *,
        expected_checkpoint: CheckpointRecord,
        payload: dict[str, JsonValue],
    ) -> CheckpointRecord: ...


class SemanticCheckpointBuilder:
    """Persist a note generated by the ordinary model route.

    The builder is intentionally storage-only. It never calls a provider and
    never derives semantic state from ledger facts.
    """

    def __init__(
        self,
        *,
        store: SemanticCheckpointStorePort,
        fault_injector: Callable[[str], None] | None = None,
    ) -> None:
        self._store = store
        self._fault_injector = fault_injector

    def persist(
        self,
        facts: RollingCompactionFacts,
        *,
        rolling_note: str,
        pending_transport_step_id: str | None = None,
    ) -> CheckpointRecord:
        """Save the externally generated note at the supplied ledger fence."""

        head = self._store.load_head(facts.execution_id)
        _assert_head_matches(facts, head)
        state = SemanticCheckpointState(
            context_revision=facts.context_revision,
            checkpoint_revision=facts.checkpoint_revision,
            rolling_note=rolling_note,
            pending_transport_step_id=pending_transport_step_id,
        )
        payload = SemanticCheckpointPayload(state=state)
        self._inject_fault("before_checkpoint_commit")
        _assert_head_matches(facts, self._store.load_head(facts.execution_id))
        checkpoint = self._store.save_checkpoint(
            facts.execution_id,
            expected_sequence=facts.b04_head_sequence,
            expected_generation=facts.generation,
            expected_checkpoint_payload_sha256=facts.previous_checkpoint_sha256,
            checkpoint_kind=SEMANTIC_CHECKPOINT_KIND,
            payload=payload.model_dump(mode="json"),
        )
        loaded = self.load_current(facts.execution_id)
        if loaded is None or loaded[0] != checkpoint or loaded[1] != payload:
            raise SemanticCheckpointCorruptionError(
                "semantic checkpoint did not survive durable verification"
            )
        self._inject_fault("after_checkpoint_commit")
        return checkpoint

    def mark_transport_released(
        self,
        execution_id: str,
        *,
        expected_checkpoint: CheckpointRecord,
    ) -> CheckpointRecord:
        """Clear a persisted release obligation after idempotent physical cleanup."""

        current = self.load_current(execution_id)
        if current is None or current[0] != expected_checkpoint:
            raise CompactionError("semantic checkpoint changed before transport release")
        checkpoint, payload = current
        if payload.state.pending_transport_step_id is None:
            return checkpoint
        cleared = SemanticCheckpointPayload(
            state=payload.state.model_copy(
                update={"pending_transport_step_id": None}
            )
        )
        saved = self._store.replace_checkpoint_payload(
            execution_id,
            expected_checkpoint=checkpoint,
            payload=cleared.model_dump(mode="json"),
        )
        loaded = self.load_current(execution_id)
        if loaded is None or loaded[0] != saved or loaded[1] != cleared:
            raise SemanticCheckpointCorruptionError(
                "released compaction transport obligation did not persist"
            )
        return saved

    def load_current(
        self, execution_id: str
    ) -> tuple[CheckpointRecord, SemanticCheckpointPayload] | None:
        checkpoint = self._store.load_checkpoint(execution_id)
        if checkpoint is None:
            return None
        payload = validate_semantic_checkpoint_record(
            checkpoint,
            execution_id=execution_id,
        )
        head = self._store.load_head(execution_id)
        if checkpoint.sequence > head.sequence:
            raise SemanticCheckpointCorruptionError(
                "semantic checkpoint is outside the current B03 ledger prefix"
            )
        return checkpoint, payload

    def _inject_fault(self, stage: str) -> None:
        if self._fault_injector is not None:
            self._fault_injector(stage)


def _assert_head_matches(facts: RollingCompactionFacts, head: LedgerHead) -> None:
    if (
        head.ledger_id != facts.execution_id
        or head.sequence != facts.b04_head_sequence
        or head.transaction_sha256 != facts.b04_head_transaction_sha256
        or head.generation != facts.generation
    ):
        raise CompactionError("semantic checkpoint durable head/generation fence is stale")


def validate_semantic_checkpoint_record(
    checkpoint: CheckpointRecord,
    *,
    execution_id: str,
) -> SemanticCheckpointPayload:
    if (
        checkpoint.checkpoint_kind != SEMANTIC_CHECKPOINT_KIND
        or checkpoint.ledger_id != execution_id
    ):
        raise SemanticCheckpointCorruptionError(
            "current B03 checkpoint is not a semantic context checkpoint"
        )
    try:
        payload = SemanticCheckpointPayload.model_validate_json(
            canonical_json_bytes(checkpoint.payload)
        )
    except (TypeError, ValueError) as exc:
        raise SemanticCheckpointCorruptionError(
            "semantic checkpoint payload is corrupt or from an unknown schema"
        ) from exc
    return payload


__all__ = [
    "COMPACTION_SCHEMA_VERSION",
    "SEMANTIC_CHECKPOINT_KIND",
    "AtomicContextExchange",
    "AtomicExchangeKind",
    "AtomicExchangeTerminalState",
    "ChildContextSummary",
    "CompactionError",
    "ContextCompactionProviderError",
    "ContextCompactionResult",
    "ContextLimitSnapshot",
    "RollingCompactionFacts",
    "SemanticCheckpointBuilder",
    "SemanticCheckpointCorruptionError",
    "SemanticCheckpointPayload",
    "SemanticCheckpointState",
    "calculate_effective_context_target",
    "validate_semantic_checkpoint_record",
]
