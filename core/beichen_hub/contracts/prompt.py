from __future__ import annotations

from datetime import datetime
from enum import StrEnum
from typing import Any, Literal

from pydantic import Field, PrivateAttr, field_validator, model_validator

from core.llm_core import ChatMessage

from .common import (
    ContractModel,
    EventId,
    InvocationId,
    RunId,
    SnapshotId,
    ensure_json_serializable,
    ensure_utc,
    new_snapshot_id,
    utc_now,
)
from .capability import CapabilityCatalogSnapshot
from .context import ContextRetrievalResult
from .event import ControlMode
from .sequence_protocol import AbilityProtocolCatalogSnapshot
from .work_mode import ResolvedWorkMode
from .work_thread import LogicalWorkThreadRef


class PromptModuleId(StrEnum):
    PERSONALITY = "personality"
    FRAMEWORK = "framework"
    PERMISSION = "permission"
    # Retained for historical snapshots and legacy configuration decoding only.
    CAPABILITY_REGISTRY = "capability_registry"
    TOOL_NAVIGATION = "tool_navigation"
    MEMORY_CONTEXT = "memory_context"
    TASK_CONTEXT = "task_context"
    OUTPUT_PROTOCOL = "output_protocol"


class RenderedPromptModule(ContractModel):
    module_id: PromptModuleId
    title: str = Field(min_length=1)
    order: int = Field(ge=0)
    enabled: bool = True
    sources: list[str] = Field(min_length=1)
    rendered_content: str
    rendered_block: str = Field(min_length=1)
    content_hash: str = Field(pattern=r"^[0-9a-f]{64}$")


class ModelInvocationBinding(ContractModel):
    channel_id: str = Field(min_length=1, max_length=512)
    model_id: str = Field(min_length=1, max_length=512)
    personality_generation: int | None = Field(default=None, ge=1)
    configuration_revision: int | None = Field(default=None, ge=1)


class FrozenPromptContext(ContractModel):
    """The one immutable view used to budget and render one model invocation."""

    run_id: RunId
    logical_work_thread: LogicalWorkThreadRef | None = None
    invocation_id: InvocationId
    root_event_id: EventId
    trigger_event_id: EventId
    work_mode: ResolvedWorkMode
    control_mode: ControlMode
    capability_catalog: CapabilityCatalogSnapshot
    sequence_protocol_catalog: AbilityProtocolCatalogSnapshot | None = None
    model_binding: ModelInvocationBinding | None = None
    meme_profile: dict[str, Any] | None = None
    context: ContextRetrievalResult
    modules: list[RenderedPromptModule] = Field(min_length=3, max_length=8)
    fixed_messages: list[ChatMessage] = Field(min_length=2, max_length=2)
    prior_messages: list[ChatMessage] = Field(default_factory=list)
    continuation_messages: list[ChatMessage] = Field(default_factory=list)
    formal_input_only: bool = False
    formal_task_continuation: bool = False
    auxiliary_attention: bool = False
    source_fingerprint: str | None = Field(
        default=None,
        pattern=r"^[0-9a-f]{64}$",
    )
    frozen_at: datetime = Field(default_factory=utc_now)
    _history_projections: dict[int, tuple[ChatMessage, ChatMessage]] = PrivateAttr(default_factory=dict)

    @field_validator("meme_profile")
    @classmethod
    def validate_meme_profile(cls, value: Any) -> Any:
        return ensure_json_serializable(value, field_name="meme_profile")

    @field_validator("frozen_at")
    @classmethod
    def validate_frozen_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_frozen_context(self) -> "FrozenPromptContext":
        if self.fixed_messages[0].role != "system":
            raise ValueError("frozen prompt context must begin with system")
        if self.fixed_messages[1].role != "user":
            raise ValueError("frozen prompt context requires current user input")
        if any(
            message.role == "system"
            for message in [*self.prior_messages, *self.continuation_messages]
        ):
            raise ValueError("frozen history cannot contain system messages")
        if self.formal_input_only and self.prior_messages:
            raise ValueError("formal input isolation cannot freeze prior history")
        if (
            self.formal_input_only
            and self.continuation_messages
            and not self.formal_task_continuation
        ):
            raise ValueError("formal input isolation cannot freeze continuation history")
        return self


class PromptSnapshot(ContractModel):
    snapshot_id: SnapshotId = Field(default_factory=new_snapshot_id)
    run_id: RunId
    logical_work_thread: LogicalWorkThreadRef | None = None
    invocation_id: InvocationId
    root_event_id: EventId
    trigger_event_id: EventId
    work_mode_id: int = Field(ge=1)
    control_mode: ControlMode
    capability_catalog: CapabilityCatalogSnapshot
    sequence_protocol_catalog: AbilityProtocolCatalogSnapshot | None = None
    model_binding: ModelInvocationBinding | None = None
    meme_profile: dict[str, Any] | None = None
    context: ContextRetrievalResult | None = None
    context_capture_status: Literal["captured", "legacy_missing"] = (
        "legacy_missing"
    )
    modules: list[RenderedPromptModule] = Field(min_length=3, max_length=8)
    system_prompt: str = Field(min_length=1)
    messages: list[ChatMessage] = Field(min_length=2)
    system_prompt_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    messages_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    prompt_bundle_hash: str = Field(pattern=r"^[0-9a-f]{64}$")
    frozen_context_hash: str | None = Field(
        default=None,
        pattern=r"^[0-9a-f]{64}$",
    )
    frozen_at: datetime | None = None
    auxiliary_attention: bool = False
    created_at: datetime = Field(default_factory=utc_now)

    @field_validator("meme_profile")
    @classmethod
    def validate_meme_profile(cls, value: Any) -> Any:
        return ensure_json_serializable(value, field_name="meme_profile")

    @field_validator("frozen_at")
    @classmethod
    def validate_frozen_at(cls, value: datetime | None) -> datetime | None:
        return ensure_utc(value) if value is not None else None

    @field_validator("created_at")
    @classmethod
    def validate_created_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_snapshot(self) -> "PromptSnapshot":
        if (self.context_capture_status == "captured") != (
            self.context is not None
        ):
            raise ValueError("captured prompt context requires its structured snapshot")
        module_ids = [module.module_id for module in self.modules]
        if len(module_ids) != len(set(module_ids)):
            raise ValueError("prompt snapshot contains duplicate modules")
        if [module.order for module in self.modules] != list(range(len(self.modules))):
            raise ValueError("prompt snapshot modules must use contiguous list order")
        if any(not module.enabled for module in self.modules):
            raise ValueError("all first-stage prompt module slots must be enabled")
        if self.messages[0].role != "system":
            raise ValueError("prompt snapshot must begin with a system message")
        if not any(message.role == "user" for message in self.messages[1:]):
            raise ValueError("prompt snapshot requires a separate user message")
        if self.capability_catalog.work_mode_id != self.work_mode_id:
            raise ValueError("capability catalog work mode must match prompt snapshot")
        if self.capability_catalog.control_mode != self.control_mode:
            raise ValueError(
                "capability catalog control mode must match prompt snapshot"
            )
        return self


class PromptAssembly(ContractModel):
    snapshot: PromptSnapshot
    context: ContextRetrievalResult
    work_mode: ResolvedWorkMode
    capability_catalog: CapabilityCatalogSnapshot
    sequence_protocol_catalog: AbilityProtocolCatalogSnapshot | None = None
    messages: list[ChatMessage] = Field(min_length=2)

    @model_validator(mode="after")
    def validate_messages(self) -> "PromptAssembly":
        if self.messages != self.snapshot.messages:
            raise ValueError("assembly messages must match the saved snapshot")
        if self.capability_catalog != self.snapshot.capability_catalog:
            raise ValueError("assembly catalog must match the saved snapshot")
        if self.sequence_protocol_catalog != self.snapshot.sequence_protocol_catalog:
            raise ValueError("assembly sequence catalog must match the saved snapshot")
        if self.snapshot.context_capture_status != "captured":
            raise ValueError("new prompt assembly requires captured context provenance")
        if self.snapshot.context != self.context:
            raise ValueError("assembly context must match the saved snapshot")
        return self


class PromptInspectionKind(StrEnum):
    FULL = "full"
    ORDER = "order"
    MODULE = "module"


class PromptInspectionRequest(ContractModel):
    kind: PromptInspectionKind
    module_id: PromptModuleId | None = None

    @model_validator(mode="after")
    def validate_request(self) -> "PromptInspectionRequest":
        if self.kind == PromptInspectionKind.MODULE:
            if self.module_id is None:
                raise ValueError("module inspection requires module_id")
        elif self.module_id is not None:
            raise ValueError("module_id is valid only for module inspection")
        return self
