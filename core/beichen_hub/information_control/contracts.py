from __future__ import annotations

import hashlib
import json
import math
from datetime import datetime, timezone
from enum import Enum, StrEnum
from functools import lru_cache
from typing import Annotated, Any, Literal

from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    StringConstraints,
    field_validator,
    model_serializer,
    model_validator,
)

from ..identity_channels import ChannelIdentityDetails, validate_channel_identity_groups


INFORMATION_SCHEMA_VERSION: Literal["1.0"] = "1.0"

NonEmptyString = Annotated[
    str,
    StringConstraints(strip_whitespace=True, min_length=1, max_length=512),
]
Sha256Hex = Annotated[str, StringConstraints(pattern=r"^[0-9a-f]{64}$")]
Namespace = Annotated[
    str,
    StringConstraints(pattern=r"^[a-z][a-z0-9]*(?:\.[a-z][a-z0-9_-]*)+$"),
]


class InformationContractModel(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True)


def _utc(value: datetime) -> datetime:
    if value.tzinfo is None or value.utcoffset() is None:
        raise ValueError("datetime must include timezone information")
    return value.astimezone(timezone.utc)


def _canonical_value(value: Any) -> Any:
    if isinstance(value, BaseModel):
        return _canonical_value(value.model_dump(mode="python"))
    if isinstance(value, datetime):
        return _utc(value).isoformat(timespec="microseconds").replace("+00:00", "Z")
    if isinstance(value, Enum):
        return value.value
    if isinstance(value, dict):
        if any(not isinstance(key, str) for key in value):
            raise TypeError("canonical JSON object keys must be strings")
        return {key: _canonical_value(item) for key, item in value.items()}
    if isinstance(value, (list, tuple)):
        return [_canonical_value(item) for item in value]
    if isinstance(value, float) and not math.isfinite(value):
        raise ValueError("canonical JSON does not permit non-finite numbers")
    if value is None or isinstance(value, (str, int, float, bool)):
        return value
    raise TypeError(f"unsupported canonical JSON value: {type(value).__name__}")


def canonical_json_bytes(value: Any) -> bytes:
    return json.dumps(
        _canonical_value(value),
        ensure_ascii=False,
        allow_nan=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")


def canonical_json_hash(value: Any) -> str:
    return hashlib.sha256(canonical_json_bytes(value)).hexdigest()


class IngressDomain(StrEnum):
    EXTERNAL_CHANNEL = "external_channel"
    YICHEN_NATIVE = "yichen_native"
    SYSTEM_INTERNAL = "system_internal"


class ChannelPath(InformationContractModel):
    ingress_domain: IngressDomain
    stable_endpoint: NonEmptyString
    activity_scope: NonEmptyString

    @property
    @lru_cache(maxsize=1024)
    def canonical_hash(self) -> str:
        return canonical_json_hash(
            {
                "activity_scope": self.activity_scope,
                "ingress_domain": self.ingress_domain.value,
                "stable_endpoint": self.stable_endpoint,
                "version": "1",
            }
        )

    @property
    def path_key(self) -> str:
        return f"channel-path:v1:{self.canonical_hash}"


class InformationDirection(StrEnum):
    INBOUND = "inbound"
    OUTBOUND = "outbound"
    INTERNAL = "internal"


class InformationCategory(StrEnum):
    HUMAN_MESSAGE = "human_message"
    BEICHEN_EXPRESSION = "beichen_expression"
    SYSTEM_NOTIFICATION = "system_notification"
    AUTOMATION_WAKEUP = "automation_wakeup"
    WORKBENCH_CALLBACK = "workbench_callback"
    TOOL_EVENT = "tool_event"
    REPAIR_EVENT = "repair_event"
    SENSOR_OBSERVATION = "sensor_observation"
    INTERACTION_RESPONSE = "interaction_response"
    BEICHEN_THOUGHT = "beichen_thought"


class ThoughtRepresentation(StrEnum):
    RAW = "raw"
    SUMMARY = "summary"
    PROVIDER_UNSPECIFIED = "provider_unspecified"


class ThoughtCompleteness(StrEnum):
    COMPLETE = "complete"
    PARTIAL = "partial"
    PROVIDER_UNSPECIFIED = "provider_unspecified"


class InformationActorKind(StrEnum):
    HUMAN = "human"
    BEICHEN = "beichen"
    SYSTEM_COMPONENT = "system_component"
    SERVICE = "service"
    TOOL = "tool"
    AUTOMATION = "automation"
    SENSOR = "sensor"
    UNKNOWN = "unknown"


class ChannelActor(InformationContractModel):
    kind: InformationActorKind
    channel_account_id: NonEmptyString
    display_name_snapshot: str | None = Field(default=None, max_length=256)
    channel_role: str | None = Field(default=None, max_length=128)


class TargetKind(StrEnum):
    DIRECT_SESSION = "direct_session"
    GROUP_SESSION = "group_session"
    CHANNEL = "channel"
    THREAD = "thread"
    ENVIRONMENT = "environment"
    SYSTEM = "system"
    INTERNAL = "internal"
    TASK = "task"


class InformationTarget(InformationContractModel):
    kind: TargetKind
    target_id: NonEmptyString
    thread_id: NonEmptyString | None = None


class AudienceVisibility(StrEnum):
    DIRECT = "direct"
    GROUP = "group"
    CHANNEL = "channel"
    INTERNAL = "internal"
    PUBLIC = "public"
    UNKNOWN = "unknown"


class InformationAudience(InformationContractModel):
    visibility: AudienceVisibility
    channel_account_ids: tuple[NonEmptyString, ...] = ()


class TextInformationPart(InformationContractModel):
    kind: Literal["text"] = "text"
    part_id: NonEmptyString
    text: str = Field(min_length=1)


class AttachmentInformationPart(InformationContractModel):
    kind: Literal["attachment"] = "attachment"
    part_id: NonEmptyString
    media_type: Literal["image", "audio", "video", "file"]
    durable_reference: NonEmptyString
    evidence_sha256: Sha256Hex
    filename: str | None = Field(default=None, max_length=512)
    mime_type: str | None = Field(default=None, max_length=256)
    size_bytes: int | None = Field(default=None, ge=0)


class MentionInformationPart(InformationContractModel):
    kind: Literal["mention"] = "mention"
    part_id: NonEmptyString
    target_kind: NonEmptyString
    channel_account_id: NonEmptyString | None = None
    display_name_snapshot: str | None = Field(default=None, max_length=256)


class ReferenceInformationPart(InformationContractModel):
    kind: Literal["reference"] = "reference"
    part_id: NonEmptyString
    reference_kind: NonEmptyString
    reference_id: NonEmptyString
    excerpt: str | None = None


class StructuredInformationPart(InformationContractModel):
    kind: Literal["structured"] = "structured"
    part_id: NonEmptyString
    content_type: NonEmptyString
    data: dict[str, Any]

    @field_validator("data")
    @classmethod
    def validate_data(cls, value: dict[str, Any]) -> dict[str, Any]:
        canonical_json_bytes(value)
        return value


OrderedInformationPart = Annotated[
    TextInformationPart
    | AttachmentInformationPart
    | MentionInformationPart
    | ReferenceInformationPart
    | StructuredInformationPart,
    Field(discriminator="kind"),
]


class RelationKind(StrEnum):
    REPLY = "reply"
    QUOTE = "quote"
    MENTION = "mention"
    CONTINUATION = "continuation"
    CAUSED_BY = "caused_by"
    WAIT = "wait"
    TOOL_REQUEST = "tool_request"
    TOOL_RESULT = "tool_result"


class InformationRelation(InformationContractModel):
    kind: RelationKind
    reference_id: NonEmptyString
    reference_revision: NonEmptyString | None = None


class ProofEvidence(InformationContractModel):
    owner: NonEmptyString
    evidence_id: NonEmptyString
    revision: NonEmptyString | None = None
    sha256: Sha256Hex | None = None


class SourceProof(InformationContractModel):
    connector_id: NonEmptyString
    adapter: NonEmptyString
    protocol: NonEmptyString
    external_message_id: NonEmptyString | None = None
    normalization_version: NonEmptyString
    evidence: tuple[ProofEvidence, ...] = ()


class RawEvidenceStatus(StrEnum):
    DURABLE = "durable"
    LEGACY_EPHEMERAL = "legacy_ephemeral"
    UNAVAILABLE = "unavailable"


class RawEvidence(InformationContractModel):
    status: RawEvidenceStatus
    sha256: Sha256Hex | None = None
    reference: NonEmptyString | None = None

    @model_validator(mode="after")
    def validate_state(self) -> "RawEvidence":
        if self.status == RawEvidenceStatus.DURABLE and (
            self.sha256 is None or self.reference is None
        ):
            raise ValueError("durable raw evidence requires reference and sha256")
        if self.status == RawEvidenceStatus.LEGACY_EPHEMERAL and self.sha256 is None:
            raise ValueError("legacy ephemeral raw evidence requires sha256")
        if self.status != RawEvidenceStatus.DURABLE and self.reference is not None:
            raise ValueError("only durable raw evidence may carry a reference")
        return self


class CompletenessStatus(StrEnum):
    COMPLETE = "complete"
    DEGRADED = "degraded"
    CONFLICT = "conflict"
    DAMAGED_PLACEHOLDER = "damaged_placeholder"


class InformationCompleteness(InformationContractModel):
    status: CompletenessStatus
    reasons: tuple[NonEmptyString, ...] = ()

    @model_validator(mode="after")
    def validate_reasons(self) -> "InformationCompleteness":
        if self.status != CompletenessStatus.COMPLETE and not self.reasons:
            raise ValueError("non-complete information requires a reason")
        return self


class ExtensionVisibility(StrEnum):
    FACT_ONLY = "fact_only"
    MODEL_ELIGIBLE = "model_eligible"


class InformationExtension(InformationContractModel):
    namespace: Namespace
    type_name: NonEmptyString
    version: NonEmptyString
    visibility: ExtensionVisibility = ExtensionVisibility.FACT_ONLY
    value: dict[str, Any]

    @field_validator("value")
    @classmethod
    def validate_value(cls, value: dict[str, Any]) -> dict[str, Any]:
        canonical_json_bytes(value)
        return value


INTERACTION_MODALITY_EXTENSION_NAMESPACE = "beichen.interaction"
INTERACTION_MODALITY_EXTENSION_TYPE_NAME = "modality"
INTERACTION_MODALITY_EXTENSION_VERSION = "1"


class InteractionModalityExtensionValue(InformationContractModel):
    note: Literal["语音输入", "语音输出", "语音、文字同时回复"]
    input_modality: Literal["voice"] | None = None
    output_modalities: tuple[Literal["text", "voice"], ...] = ()

    @model_validator(mode="after")
    def validate_note(self) -> "InteractionModalityExtensionValue":
        expected = (
            "语音输入"
            if self.input_modality == "voice" and not self.output_modalities
            else "语音输出"
            if self.input_modality is None and self.output_modalities == ("voice",)
            else "语音、文字同时回复"
            if self.input_modality is None
            and self.output_modalities == ("text", "voice")
            else None
        )
        if self.note != expected:
            raise ValueError("interaction modality note does not match facts")
        return self


INBOUND_HANDLING_EXTENSION_NAMESPACE = "beichen.connector"
INBOUND_HANDLING_EXTENSION_TYPE_NAME = "inbound_handling"
INBOUND_HANDLING_EXTENSION_VERSION = "1"


class InboundProcessingAnnotation(InformationContractModel):
    """A bounded, adapter-verified reason that may enter formal memory."""

    code: str = Field(
        min_length=1,
        max_length=64,
        pattern=r"^[a-z0-9][a-z0-9_.-]*$",
    )
    note: str = Field(min_length=1, max_length=64)
    reason: str = Field(
        min_length=1,
        max_length=64,
        pattern=r"^[a-z0-9][a-z0-9_.-]*$",
    )
    policy_revision: str = Field(
        min_length=1,
        max_length=128,
        pattern=r"^[A-Za-z0-9][A-Za-z0-9_.:@/-]*$",
    )


class InboundHandlingExtensionValue(InformationContractModel):
    """Narrow connector decision carried into durable inbound information."""

    main_prompt_eligible: bool
    annotations: tuple[InboundProcessingAnnotation, ...] = Field(
        default=(),
        max_length=8,
    )

    @model_validator(mode="after")
    def validate_annotations(self) -> "InboundHandlingExtensionValue":
        identities = tuple(
            (item.code, item.reason, item.policy_revision)
            for item in self.annotations
        )
        if len(set(identities)) != len(identities):
            raise ValueError("processing annotations cannot be duplicated")
        return self


def inbound_handling_extension_declared(
    extensions: tuple[InformationExtension, ...],
) -> bool:
    return any(
        item.namespace == INBOUND_HANDLING_EXTENSION_NAMESPACE
        and item.type_name == INBOUND_HANDLING_EXTENSION_TYPE_NAME
        for item in extensions
    )


def inbound_handling_from_extensions(
    extensions: tuple[InformationExtension, ...],
) -> InboundHandlingExtensionValue | None:
    candidates = tuple(
        item
        for item in extensions
        if item.namespace == INBOUND_HANDLING_EXTENSION_NAMESPACE
        and item.type_name == INBOUND_HANDLING_EXTENSION_TYPE_NAME
    )
    if len(candidates) != 1:
        return None
    candidate = candidates[0]
    if (
        candidate.version != INBOUND_HANDLING_EXTENSION_VERSION
        or candidate.visibility != ExtensionVisibility.MODEL_ELIGIBLE
    ):
        return None
    try:
        return InboundHandlingExtensionValue.model_validate(candidate.value)
    except ValueError:
        return None


def inbound_handling_label(
    handling: InboundHandlingExtensionValue | None,
) -> Literal["已拒收"] | None:
    if handling is not None:
        for annotation in handling.annotations:
            if (
                annotation.code == "reply_trigger_suppressed"
                and annotation.note == "已拒收"
                and annotation.reason == "qq_refused_id"
            ):
                return "已拒收"
    return None


class ChannelNormalizedInformation(InformationContractModel):
    schema_name: Literal["beichen.channel_normalized_information"] = (
        "beichen.channel_normalized_information"
    )
    schema_version: Literal["1.0"] = INFORMATION_SCHEMA_VERSION
    information_id: NonEmptyString
    idempotency_key: NonEmptyString
    category: InformationCategory
    direction: InformationDirection
    external_time: datetime | None = None
    queued_at: datetime | None = None
    path: ChannelPath
    actor: ChannelActor
    target: InformationTarget
    audience: InformationAudience
    content: tuple[OrderedInformationPart, ...] = Field(min_length=1)
    relations: tuple[InformationRelation, ...] = ()
    source_proof: SourceProof
    raw_evidence: RawEvidence
    completeness: InformationCompleteness
    extensions: tuple[InformationExtension, ...] = ()

    @field_validator("external_time", "queued_at")
    @classmethod
    def validate_optional_time(cls, value: datetime | None) -> datetime | None:
        return _utc(value) if value is not None else None

    @model_validator(mode="after")
    def validate_extensions(self) -> "ChannelNormalizedInformation":
        identities = [(item.namespace, item.type_name) for item in self.extensions]
        if len(identities) != len(set(identities)):
            raise ValueError("extension namespace and type pairs must be unique")
        return self


class ProjectionStatus(StrEnum):
    RESOLVED = "resolved"
    UNRESOLVED = "unresolved"
    CONFLICT = "conflict"
    UNAVAILABLE = "unavailable"
    NOT_REQUESTED = "not_requested"


class ProjectionEvidence(InformationContractModel):
    provider: NonEmptyString
    evidence_id: NonEmptyString
    revision: NonEmptyString | None = None


class SenderPersonProfile(InformationContractModel):
    """Full person record obtained only through the exact channel binding."""

    record_id: NonEmptyString
    person_id: NonEmptyString
    objective_identity_attributes: dict[str, str]
    channel_identity_index: dict[str, str]
    channel_identities: dict[str, "ChannelIdentityDetails"] = Field(default_factory=dict)
    objective_relationships: tuple[str, ...]
    subjective_relationships: tuple[str, ...]
    subjective_affinity: int
    knowledge_and_experiences: tuple[str, ...]
    long_term_summary: str
    temporary_notes: str | None = None
    person_relationships: tuple[dict[str, Any], ...]
    permission_group_id: NonEmptyString
    occurred_week: str
    revision: int = Field(ge=1)

    @model_validator(mode="after")
    def validate_channel_references(self) -> "SenderPersonProfile":
        if self.channel_identities:
            validate_channel_identity_groups(self.channel_identities, self.channel_identity_index)
        return self


class IdentityProjection(InformationContractModel):
    status: ProjectionStatus
    revision: NonEmptyString
    evidence: tuple[ProjectionEvidence, ...] = Field(min_length=1)
    canonical_subject_id: NonEmptyString | None = None
    canonical_display_name: str | None = Field(default=None, max_length=256)
    permission_group_id: NonEmptyString | None = None
    candidate_subject_ids: tuple[NonEmptyString, ...] = ()
    person_profile: SenderPersonProfile | None = None

    @model_serializer(mode="wrap")
    def serialize_compatible_identity(self, handler: Any) -> dict[str, Any]:
        values = handler(self)
        if self.person_profile is None:
            values.pop("person_profile", None)
        return values

    @model_validator(mode="after")
    def validate_resolution(self) -> "IdentityProjection":
        if self.status == ProjectionStatus.RESOLVED:
            if self.canonical_subject_id is None:
                raise ValueError("resolved identity requires canonical_subject_id")
            if self.candidate_subject_ids:
                raise ValueError("resolved identity cannot carry candidates")
            if self.person_profile is not None and (
                self.person_profile.person_id != self.canonical_subject_id
                or self.person_profile.permission_group_id != self.permission_group_id
            ):
                raise ValueError("sender profile does not match resolved identity")
        elif (
            self.canonical_subject_id is not None
            or self.permission_group_id is not None
            or self.person_profile is not None
        ):
            raise ValueError(
                "non-resolved identity cannot claim a canonical subject or group"
            )
        if self.status == ProjectionStatus.CONFLICT and len(self.candidate_subject_ids) < 2:
            raise ValueError("conflicting identity requires at least two candidates")
        return self


class GovernanceProjection(InformationContractModel):
    status: ProjectionStatus
    revision: NonEmptyString
    evidence: tuple[ProjectionEvidence, ...] = Field(min_length=1)
    administrative_identity: bool | None = None
    dynamic_groups: tuple[NonEmptyString, ...] = ()
    allowed_scopes: tuple[NonEmptyString, ...] = ()
    denied_scopes: tuple[NonEmptyString, ...] = ()
    group_name: NonEmptyString | None = None
    soft_prompt_description: str | None = Field(default=None, max_length=1_024)
    governance_revision: int | None = Field(default=None, ge=1)

    @model_validator(mode="after")
    def validate_resolution(self) -> "GovernanceProjection":
        if self.status != ProjectionStatus.RESOLVED and (
            self.administrative_identity is not None
            or self.group_name is not None
            or self.soft_prompt_description is not None
            or self.governance_revision is not None
        ):
            raise ValueError("non-resolved governance cannot claim resolved fields")
        if (self.group_name is None) != (self.soft_prompt_description is None):
            raise ValueError("governance group name and prompt must be projected together")
        if self.group_name is not None and (
            "\n" in self.group_name or "\r" in self.group_name
        ):
            raise ValueError("governance group name must fit on one line")
        if self.soft_prompt_description is not None and (
            "\n" in self.soft_prompt_description
            or "\r" in self.soft_prompt_description
        ):
            raise ValueError("governance group prompt must fit on one line")
        overlap = set(self.allowed_scopes) & set(self.denied_scopes)
        if overlap:
            raise ValueError("governance scopes cannot be both allowed and denied")
        return self


class RuntimeCorrelation(InformationContractModel):
    run_id: NonEmptyString | None = None
    step_id: NonEmptyString | None = None
    interaction_id: NonEmptyString | None = None
    responsibility_id: NonEmptyString | None = None
    automation_id: NonEmptyString | None = None
    tool_call_id: NonEmptyString | None = None
    workbench_id: NonEmptyString | None = None


class _FinalStandardInformationBody(ChannelNormalizedInformation):
    schema_name: Literal["beichen.final_standard_information"] = (
        "beichen.final_standard_information"
    )
    received_at: datetime | None = None
    sent_at: datetime | None = None
    observed_at: datetime | None = None
    experience_order: int = Field(ge=1)
    standardized_at: datetime
    identity: IdentityProjection
    governance: GovernanceProjection
    runtime: RuntimeCorrelation = Field(default_factory=RuntimeCorrelation)
    source_revision: NonEmptyString

    @field_validator("received_at", "sent_at", "observed_at")
    @classmethod
    def validate_boundary_time(cls, value: datetime | None) -> datetime | None:
        return _utc(value) if value is not None else None

    @field_validator("standardized_at")
    @classmethod
    def validate_standardized_at(cls, value: datetime) -> datetime:
        return _utc(value)

    @model_validator(mode="after")
    def validate_boundary_semantics(self) -> "_FinalStandardInformationBody":
        present = sum(
            value is not None
            for value in (self.received_at, self.sent_at, self.observed_at)
        )
        if present != 1:
            raise ValueError("exactly one experience boundary time is required")
        expected = {
            InformationDirection.INBOUND: self.received_at,
            InformationDirection.OUTBOUND: self.sent_at,
            InformationDirection.INTERNAL: self.observed_at,
        }[self.direction]
        if expected is None:
            raise ValueError("experience boundary time must match direction")
        if (
            self.direction == InformationDirection.OUTBOUND
            and self.actor.kind == InformationActorKind.BEICHEN
            and self.actor.display_name_snapshot != "我"
        ):
            raise ValueError("Beichen outbound expressions must use the display name 我")
        return self


class FinalStandardInformation(_FinalStandardInformationBody):
    final_hash: Sha256Hex


class ModelRole(StrEnum):
    USER = "user"
    ASSISTANT = "assistant"
    SYSTEM = "system"
    TOOL = "tool"


class ModelProjectionDescription(InformationContractModel):
    projection_version: NonEmptyString
    purpose: NonEmptyString
    selected_part_ids: tuple[NonEmptyString, ...]
    omitted_part_ids: tuple[NonEmptyString, ...] = ()
    source_revisions: tuple[NonEmptyString, ...] = ()
    limitations: tuple[NonEmptyString, ...] = ()

    @model_validator(mode="after")
    def validate_selection(self) -> "ModelProjectionDescription":
        if set(self.selected_part_ids) & set(self.omitted_part_ids):
            raise ValueError("a content part cannot be both selected and omitted")
        if len(self.selected_part_ids) != len(set(self.selected_part_ids)):
            raise ValueError("selected content part IDs must be unique")
        return self


class _ModelVisibleInformationBody(InformationContractModel):
    schema_name: Literal["beichen.model_visible_information"] = (
        "beichen.model_visible_information"
    )
    schema_version: Literal["1.0"] = INFORMATION_SCHEMA_VERSION
    projection_id: NonEmptyString
    source_information_id: NonEmptyString
    source_final_hash: Sha256Hex
    role: ModelRole
    direction: InformationDirection
    category: InformationCategory
    boundary_at: datetime
    path: ChannelPath
    actor: ChannelActor
    target: InformationTarget
    identity: IdentityProjection
    governance: GovernanceProjection
    relations: tuple[InformationRelation, ...] = ()
    actor_display_name: str | None = Field(default=None, max_length=256)
    handling_label: Literal["已拒收"] | None = None
    content: tuple[OrderedInformationPart, ...] = Field(min_length=1)
    projection: ModelProjectionDescription

    @field_validator("boundary_at")
    @classmethod
    def validate_boundary_at(cls, value: datetime) -> datetime:
        return _utc(value)

    @model_validator(mode="after")
    def validate_projected_parts(self) -> "_ModelVisibleInformationBody":
        content_ids = tuple(part.part_id for part in self.content)
        if content_ids != self.projection.selected_part_ids:
            raise ValueError("projection selected_part_ids must match ordered content")
        return self


class ModelVisibleInformation(_ModelVisibleInformationBody):
    pass


def _final_information(
    information: ChannelNormalizedInformation,
    *,
    experience_order: int,
    standardized_at: datetime,
    identity: IdentityProjection,
    governance: GovernanceProjection,
    source_revision: str,
    runtime: RuntimeCorrelation | None,
    received_at: datetime | None = None,
    sent_at: datetime | None = None,
    observed_at: datetime | None = None,
) -> FinalStandardInformation:
    values = {
        name: getattr(information, name)
        for name in ChannelNormalizedInformation.model_fields
    }
    values.update(
        schema_name="beichen.final_standard_information",
        received_at=received_at,
        sent_at=sent_at,
        observed_at=observed_at,
        experience_order=experience_order,
        standardized_at=standardized_at,
        identity=identity,
        governance=governance,
        runtime=runtime or RuntimeCorrelation(),
        source_revision=source_revision,
    )
    if (
        information.direction == InformationDirection.OUTBOUND
        and information.actor.kind == InformationActorKind.BEICHEN
    ):
        values["actor"] = information.actor.model_copy(
            update={"display_name_snapshot": "我"}
        )
    body = _FinalStandardInformationBody.model_validate(values)
    body_values = body.model_dump(mode="python")
    return FinalStandardInformation.model_construct(
        **body.__dict__, final_hash=canonical_json_hash(body_values)
    )


def build_final_inbound(
    information: ChannelNormalizedInformation,
    *,
    received_at: datetime,
    experience_order: int,
    standardized_at: datetime,
    identity: IdentityProjection,
    governance: GovernanceProjection,
    source_revision: str,
    runtime: RuntimeCorrelation | None = None,
) -> FinalStandardInformation:
    if information.direction != InformationDirection.INBOUND:
        raise ValueError("inbound builder requires inbound channel information")
    return _final_information(
        information,
        received_at=received_at,
        experience_order=experience_order,
        standardized_at=standardized_at,
        identity=identity,
        governance=governance,
        source_revision=source_revision,
        runtime=runtime,
    )


def build_final_outbound(
    information: ChannelNormalizedInformation,
    *,
    sent_at: datetime,
    experience_order: int,
    standardized_at: datetime,
    identity: IdentityProjection,
    governance: GovernanceProjection,
    source_revision: str,
    runtime: RuntimeCorrelation | None = None,
) -> FinalStandardInformation:
    if information.direction != InformationDirection.OUTBOUND:
        raise ValueError("outbound builder requires outbound channel information")
    return _final_information(
        information,
        sent_at=sent_at,
        experience_order=experience_order,
        standardized_at=standardized_at,
        identity=identity,
        governance=governance,
        source_revision=source_revision,
        runtime=runtime,
    )


def build_final_internal(
    information: ChannelNormalizedInformation,
    *,
    observed_at: datetime,
    experience_order: int,
    standardized_at: datetime,
    identity: IdentityProjection,
    governance: GovernanceProjection,
    source_revision: str,
    runtime: RuntimeCorrelation | None = None,
) -> FinalStandardInformation:
    if information.direction != InformationDirection.INTERNAL:
        raise ValueError("internal builder requires internal channel information")
    return _final_information(
        information,
        observed_at=observed_at,
        experience_order=experience_order,
        standardized_at=standardized_at,
        identity=identity,
        governance=governance,
        source_revision=source_revision,
        runtime=runtime,
    )


def build_model_visible_information(
    *,
    projection_id: str,
    source: FinalStandardInformation,
    role: ModelRole,
    content: tuple[OrderedInformationPart, ...],
    projection: ModelProjectionDescription,
    actor_display_name: str | None = None,
    handling_label: Literal["已拒收"] | None = None,
) -> ModelVisibleInformation:
    boundary_at = source.received_at or source.sent_at or source.observed_at
    if boundary_at is None:
        raise ValueError("final standard information has no boundary time")
    return ModelVisibleInformation(
        projection_id=projection_id,
        source_information_id=source.information_id,
        source_final_hash=source.final_hash,
        role=role,
        direction=source.direction,
        category=source.category,
        boundary_at=boundary_at,
        path=source.path,
        actor=source.actor,
        target=source.target,
        identity=source.identity,
        governance=source.governance,
        relations=source.relations,
        actor_display_name=actor_display_name,
        handling_label=handling_label,
        content=content,
        projection=projection,
    )
