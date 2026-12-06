from __future__ import annotations

from datetime import datetime
from enum import StrEnum
from typing import Annotated, Any, Literal
from uuid import uuid4

from pydantic import Field, field_validator, model_validator

from .common import ContractModel, RunId, ensure_json_serializable, ensure_utc, utc_now
from .content import AttachmentReference


def new_standard_information_id() -> str:
    return f"sinfo_{uuid4().hex}"


def new_standard_output_action_id() -> str:
    return f"sout_{uuid4().hex}"


def new_send_feedback_id() -> str:
    return f"sfb_{uuid4().hex}"


class ConnectorType(StrEnum):
    NATIVE_INTERACTION = "native_interaction"
    CHAT_PLATFORM = "chat_platform"
    VISUAL_SENSOR = "visual_sensor"
    WEBHOOK = "webhook"
    SYSTEM_EVENT = "system_event"
    HYBRID = "hybrid"


class ConnectorTrustLevel(StrEnum):
    LOW = "low"
    MEDIUM = "medium"
    HIGH = "high"
    LOCAL = "local"


class InformationType(StrEnum):
    MESSAGE = "message"
    COMMAND = "command"
    NOTICE = "notice"
    REQUEST = "request"
    OBSERVATION = "observation"
    FEEDBACK = "feedback"
    SYSTEM = "system"


class StandardActorKind(StrEnum):
    USER = "user"
    SENSOR = "sensor"
    SYSTEM = "system"
    BOT = "bot"
    CONNECTOR = "connector"
    SERVICE = "service"


class StandardTargetKind(StrEnum):
    DIRECT_SESSION = "direct_session"
    GROUP_SESSION = "group_session"
    CHANNEL = "channel"
    THREAD = "thread"
    ENVIRONMENT = "environment"
    SYSTEM = "system"
    INTERNAL = "internal"


class PayloadPartType(StrEnum):
    TEXT = "text"
    IMAGE = "image"
    AUDIO = "audio"
    VOICE = "voice"
    VIDEO = "video"
    FILE = "file"
    EMOJI = "emoji"
    MENTION = "mention"
    REPLY_REF = "reply_ref"
    LOCATION = "location"
    CAMERA_FRAME = "camera_frame"
    LIVE2D_SIGNAL = "live2d_signal"
    UI_EVENT = "ui_event"
    SYSTEM_HINT = "system_hint"


class InteractionInputModality(StrEnum):
    VOICE = "voice"


class ReplyPolicy(StrEnum):
    NO_REPLY = "no_reply"
    MAY_REPLY = "may_reply"
    SHOULD_REPLY = "should_reply"
    MUST_REPLY = "must_reply"
    SILENT_TASK = "silent_task"
    DEFERRED_REPLY = "deferred_reply"


class ReplyDecisionReason(StrEnum):
    """The connector-local reason for the final reply decision."""

    PRIVATE_ALWAYS = "private_always"
    GROUP_MENTION = "group_mention"
    GROUP_ALWAYS = "group_always"
    GROUP_REGEX = "group_regex"
    GROUP_WAKE_WORD = "group_wake_word"
    GROUP_RANDOM = "group_random"
    NOT_MESSAGE = "not_message"
    SELF_MESSAGE = "self_message"
    DENIED_IDENTITY = "denied_identity"
    WHITELIST = "whitelist"
    CONTENT_SAFETY = "content_safety"
    NO_TRIGGER = "no_trigger"
    RATE_LIMITED = "rate_limited"
    REFUSED_QQ_ID = "refused_qq_id"


class ReplyDecision(ContractModel):
    """One immutable reply decision shared by connector and inbound handling."""

    should_reply: bool
    reason: ReplyDecisionReason
    annotation: str | None = Field(default=None, max_length=64)
    forced_trigger_suppressed: bool = False

    @model_validator(mode="after")
    def validate_decision(self) -> "ReplyDecision":
        if self.reason == ReplyDecisionReason.REFUSED_QQ_ID:
            if self.should_reply:
                raise ValueError("refused QQ IDs cannot request a reply")
            if not self.forced_trigger_suppressed:
                raise ValueError("refused QQ IDs must suppress forced triggers")
        if self.forced_trigger_suppressed:
            if self.annotation != "已拒收":
                raise ValueError("suppressed QQ triggers require the refused annotation")
            if self.should_reply and self.reason != ReplyDecisionReason.GROUP_RANDOM:
                raise ValueError("a refused QQ ID may reply only through group random policy")
        elif self.annotation is not None:
            raise ValueError("only suppressed QQ triggers may carry an annotation")
        return self


class MemoryPolicy(StrEnum):
    IGNORE = "ignore"
    WRITE = "write"
    CONDITIONAL_WRITE = "conditional_write"
    AUDIT_ONLY = "audit_only"


class ToolHint(StrEnum):
    NONE = "none"
    VISUAL_UNDERSTANDING_POSSIBLE = "visual_understanding_possible"
    SPEECH_TO_TEXT_POSSIBLE = "speech_to_text_possible"
    FILE_READER_POSSIBLE = "file_reader_possible"
    IMAGE_GENERATION_POSSIBLE = "image_generation_possible"


class OutputType(StrEnum):
    SEND_MESSAGE = "send_message"
    SEND_IMAGE = "send_image"
    SEND_AUDIO = "send_audio"
    SEND_FILE = "send_file"
    SEND_MULTIMODAL = "send_multimodal"
    SHOW_UI_CARD = "show_ui_card"
    SHOW_NOTIFICATION = "show_notification"
    UPDATE_LIVE2D_STATE = "update_live2d_state"
    SILENT_ACK = "silent_ack"


class SendFeedbackStatus(StrEnum):
    SUCCEEDED = "succeeded"
    FAILED = "failed"
    RETRYABLE_FAILED = "retryable_failed"
    SKIPPED = "skipped"


class AssetRef(ContractModel):
    asset_id: str = Field(min_length=1, max_length=512)
    media_type: str = Field(min_length=1, max_length=64)
    uri: str | None = Field(default=None, max_length=4096)
    mime_type: str | None = Field(default=None, max_length=256)
    filename: str | None = Field(default=None, max_length=512)
    size_bytes: int | None = Field(default=None, ge=0)
    temporary: bool = False
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")


class PayloadPart(ContractModel):
    part_id: str = Field(default_factory=lambda: f"part_{uuid4().hex}")
    part_type: PayloadPartType
    content: str | None = None
    asset_ref: AssetRef | None = None
    attachment: AttachmentReference | None = None
    mime_type: str | None = None
    duration_seconds: float | None = Field(default=None, ge=0)
    size_bytes: int | None = Field(default=None, ge=0)
    alt_text: str | None = None
    transcript: str | None = None
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")

    @model_validator(mode="after")
    def validate_payload(self) -> "PayloadPart":
        if self.part_type == PayloadPartType.TEXT and not self.content:
            raise ValueError("text payload parts require content")
        if self.part_type in {
            PayloadPartType.IMAGE,
            PayloadPartType.AUDIO,
            PayloadPartType.VOICE,
            PayloadPartType.VIDEO,
            PayloadPartType.FILE,
            PayloadPartType.CAMERA_FRAME,
        } and self.asset_ref is None and self.attachment is None:
            raise ValueError("binary payload parts require asset_ref or attachment")
        return self


class ConnectorSource(ContractModel):
    platform: str = Field(min_length=1, max_length=128)
    channel: str | None = Field(default=None, max_length=128)
    device_id: str | None = Field(default=None, max_length=256)
    external_event_id: str | None = Field(default=None, max_length=512)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")


class StandardActor(ContractModel):
    kind: StandardActorKind
    external_id: str = Field(min_length=1, max_length=512)
    display_name: str | None = Field(default=None, max_length=256)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")


class StandardTarget(ContractModel):
    kind: StandardTargetKind
    target_id: str = Field(min_length=1, max_length=512)
    thread_id: str | None = Field(default=None, max_length=512)
    address: dict[str, Any] = Field(default_factory=dict)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("address", "metadata")
    @classmethod
    def validate_json_fields(cls, value: dict[str, Any], info: Any) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name=info.field_name)


class ConnectorModelRoute(ContractModel):
    channel_id: str = Field(min_length=1)
    model_id: str = Field(min_length=1)
    route_name: str | None = None
    credential_ref: str | None = None


class RoutingPolicy(ContractModel):
    session_id: str = Field(min_length=1)
    control_mode: str = Field(default="project", min_length=1)
    work_mode_id: int | None = Field(default=1, ge=1)
    model_route: ConnectorModelRoute | None = None
    priority: int = 0
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")


class StandardInformation(ContractModel):
    information_id: str = Field(default_factory=new_standard_information_id)
    information_type: InformationType
    connector_id: str = Field(min_length=1, max_length=256)
    timestamp: datetime = Field(default_factory=utc_now)
    source: ConnectorSource
    actor: StandardActor
    target: StandardTarget
    payload_parts: list[PayloadPart] = Field(default_factory=list)
    payload_refs: list[AssetRef] = Field(default_factory=list)
    input_modality: InteractionInputModality | None = None
    direct_user_interaction: bool = False
    reply_policy: ReplyPolicy = ReplyPolicy.MAY_REPLY
    reply_decision: ReplyDecision | None = None
    memory_policy: MemoryPolicy = MemoryPolicy.WRITE
    routing_policy: RoutingPolicy
    tool_hint: ToolHint = ToolHint.NONE
    tags: list[str] = Field(default_factory=list)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("timestamp")
    @classmethod
    def validate_timestamp(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @field_validator("tags")
    @classmethod
    def validate_tags(cls, value: list[str]) -> list[str]:
        normalized = [item.strip() for item in value]
        if any(not item for item in normalized):
            raise ValueError("tags cannot be blank")
        return sorted(set(normalized))

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")

    @model_validator(mode="after")
    def validate_information(self) -> "StandardInformation":
        if not self.payload_parts and self.information_type in {
            InformationType.MESSAGE,
            InformationType.COMMAND,
            InformationType.REQUEST,
            InformationType.OBSERVATION,
        }:
            raise ValueError("interactive information requires payload_parts")
        if self.reply_decision is not None:
            if self.reply_decision.should_reply and self.reply_policy != ReplyPolicy.SHOULD_REPLY:
                raise ValueError("reply decision and reply policy disagree")
            if (
                not self.reply_decision.should_reply
                and self.reply_policy
                not in {ReplyPolicy.NO_REPLY, ReplyPolicy.SILENT_TASK}
            ):
                raise ValueError("reply decision and reply policy disagree")
        return self


class StandardOutputAction(ContractModel):
    action_id: str = Field(default_factory=new_standard_output_action_id)
    case_id: RunId
    connector_id: str = Field(min_length=1, max_length=256)
    target: StandardTarget
    output_type: OutputType
    payload_parts: list[PayloadPart] = Field(default_factory=list)
    payload_refs: list[AssetRef] = Field(default_factory=list)
    send_policy: dict[str, Any] = Field(default_factory=dict)
    memory_policy: MemoryPolicy = MemoryPolicy.WRITE
    tags: list[str] = Field(default_factory=list)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("send_policy", "metadata")
    @classmethod
    def validate_json_fields(cls, value: dict[str, Any], info: Any) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name=info.field_name)

    @field_validator("tags")
    @classmethod
    def validate_tags(cls, value: list[str]) -> list[str]:
        normalized = [item.strip() for item in value]
        if any(not item for item in normalized):
            raise ValueError("tags cannot be blank")
        return sorted(set(normalized))


class SendFeedback(ContractModel):
    feedback_id: str = Field(default_factory=new_send_feedback_id)
    case_id: RunId
    action_id: str = Field(min_length=1, max_length=256)
    connector_id: str = Field(min_length=1, max_length=256)
    timestamp: datetime = Field(default_factory=utc_now)
    status: SendFeedbackStatus
    external_message_id: str | None = Field(default=None, max_length=512)
    error_code: str | None = Field(default=None, max_length=256)
    error_message: str | None = Field(default=None, max_length=2048)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("timestamp")
    @classmethod
    def validate_timestamp(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")

    @model_validator(mode="after")
    def validate_feedback(self) -> "SendFeedback":
        if self.status == SendFeedbackStatus.SUCCEEDED:
            if self.error_code or self.error_message:
                raise ValueError("successful feedback cannot include errors")
        elif not self.error_code:
            raise ValueError("non-success feedback requires error_code")
        return self


class ConnectorManifest(ContractModel):
    connector_id: str = Field(min_length=1, max_length=256)
    connector_name: str = Field(min_length=1, max_length=256)
    connector_type: ConnectorType
    connector_version: str = Field(min_length=1, max_length=64)
    supported_platform: str = Field(min_length=1, max_length=128)
    supported_modalities: list[PayloadPartType] = Field(default_factory=list)
    trust_level: ConnectorTrustLevel = ConnectorTrustLevel.MEDIUM
    official_reference: list[str] = Field(default_factory=list)
    default_reply_policy: ReplyPolicy = ReplyPolicy.MAY_REPLY
    default_memory_policy: MemoryPolicy = MemoryPolicy.WRITE
    frontend_fields: dict[str, Any] = Field(default_factory=dict)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("official_reference")
    @classmethod
    def validate_references(cls, value: list[str]) -> list[str]:
        if any(not item.strip() for item in value):
            raise ValueError("official_reference entries cannot be blank")
        return value

    @field_validator("frontend_fields", "metadata")
    @classmethod
    def validate_json_fields(cls, value: dict[str, Any], info: Any) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name=info.field_name)


class ConnectorPackageCheckStatus(StrEnum):
    PASSED = "passed"
    FAILED = "failed"


class ConnectorPackageCheckIssue(ContractModel):
    code: str = Field(min_length=1, max_length=128)
    message: str = Field(min_length=1, max_length=2048)
    path: str | None = Field(default=None, max_length=512)


class ConnectorPackageCheckResult(ContractModel):
    status: ConnectorPackageCheckStatus
    manifest: ConnectorManifest | None = None
    issues: list[ConnectorPackageCheckIssue] = Field(default_factory=list)

    @model_validator(mode="after")
    def validate_result(self) -> "ConnectorPackageCheckResult":
        if self.status == ConnectorPackageCheckStatus.PASSED:
            if self.manifest is None or self.issues:
                raise ValueError("passed checks require a manifest and no issues")
        elif not self.issues:
            raise ValueError("failed checks require issues")
        return self


class ConnectorPackageSummary(ContractModel):
    connector_id: str
    connector_name: str
    connector_type: ConnectorType
    connector_version: str
    supported_platform: str
    trust_level: ConnectorTrustLevel


class ConnectorPackageCatalogSnapshot(ContractModel):
    generation: int = Field(ge=0)
    packages: list[ConnectorPackageSummary] = Field(default_factory=list)
    created_at: datetime = Field(default_factory=utc_now)

    @field_validator("created_at")
    @classmethod
    def validate_created_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class MemoryRecordType(StrEnum):
    INPUT_MESSAGE = "input_message"
    OUTPUT_MESSAGE = "output_message"
    TOOL_CALL = "tool_call"
    TOOL_FEEDBACK = "tool_feedback"
    SYSTEM_EVENT = "system_event"
    INTERNAL_DECISION = "internal_decision"
    SEND_FAILURE = "send_failure"
    CONNECTOR_EVENT = "connector_event"


class MemoryRecordPacket(ContractModel):
    record_id: str = Field(default_factory=lambda: f"mrec_{uuid4().hex}")
    case_id: RunId
    timestamp: datetime = Field(default_factory=utc_now)
    record_type: MemoryRecordType
    source: ConnectorSource
    actor: StandardActor
    target: StandardTarget
    content: str | None = None
    payload_parts: list[PayloadPart] = Field(default_factory=list)
    payload_refs: list[AssetRef] = Field(default_factory=list)
    tags: list[str] = Field(default_factory=list)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("timestamp")
    @classmethod
    def validate_timestamp(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")


ConnectorPackageFileKind = Literal[
    "CONNECTOR.md",
    "manifest.yaml",
    "input_mapping.md",
    "output_mapping.md",
    "policies.md",
    "llm_usage_guide.md",
]


ConnectorPackageFileName = Annotated[str, Field(min_length=1, max_length=512)]
