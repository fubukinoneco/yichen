from __future__ import annotations

from typing import Any, Literal

from pydantic import Field, field_validator, model_validator

from .common import (
    ContractModel,
    EventId,
    InvocationId,
    RunId,
    ensure_json_serializable,
)
from .work_thread import LogicalWorkThreadRef


class ContextQuery(ContractModel):
    run_id: RunId
    logical_work_thread: LogicalWorkThreadRef | None = None
    invocation_id: InvocationId
    root_event_id: EventId
    trigger_event_id: EventId
    event_type: str = Field(min_length=1)
    source_adapter: str = Field(min_length=1)
    source_instance_id: str = Field(min_length=1)
    module_id: str | None = None
    actor_kind: str = Field(min_length=1)
    actor_external_id: str = Field(min_length=1)
    session_id: str = Field(min_length=1)
    session_scope: str = Field(min_length=1)
    query_text: str | None = None
    excluded_information_ids: list[str] = Field(default_factory=list)


class ContextFragment(ContractModel):
    fragment_id: str = Field(min_length=1)
    provider_id: str = Field(min_length=1)
    category: str = Field(min_length=1)
    content: str = Field(min_length=1)
    priority: int = 0
    relevance: float = Field(default=0.0, ge=0.0, le=1.0)
    provenance: str = Field(min_length=1)
    metadata: dict[str, Any] = Field(default_factory=dict)

    @field_validator("metadata")
    @classmethod
    def validate_metadata(cls, value: dict[str, Any]) -> dict[str, Any]:
        return ensure_json_serializable(value, field_name="metadata")


class SelectedContextFragment(ContractModel):
    fragment: ContextFragment
    provider_order: int = Field(ge=0)
    original_order: int = Field(ge=0)
    truncated: bool = False


class ContextProviderObservation(ContractModel):
    provider_order: int = Field(ge=0)
    provider_id: str = Field(min_length=1)
    status: Literal["ready", "degraded"]
    failure_code: str | None = Field(default=None, min_length=1)

    @model_validator(mode="after")
    def validate_status(self) -> "ContextProviderObservation":
        if (self.status == "degraded") != (self.failure_code is not None):
            raise ValueError("degraded context provider status requires a failure code")
        return self


class ContextRetrievalResult(ContractModel):
    query: ContextQuery
    providers: list[ContextProviderObservation] = Field(default_factory=list)
    selected: list[SelectedContextFragment] = Field(default_factory=list)
    omitted_count: int = Field(default=0, ge=0)
    total_characters: int = Field(default=0, ge=0)
    fragment_limit_reached: bool = False
    character_limit_reached: bool = False
    token_limit_reached: bool = False
