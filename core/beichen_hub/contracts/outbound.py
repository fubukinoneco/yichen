from __future__ import annotations

from datetime import datetime
from enum import StrEnum
from hashlib import sha256
from typing import Annotated, Any, Literal
from uuid import uuid4

from pydantic import Field, StringConstraints, field_validator, model_validator

from .common import ContractModel, ensure_json_serializable, ensure_utc, utc_now


OutboundRouteId = Annotated[
    str,
    StringConstraints(pattern=r"^route_[0-9a-f]{32}$"),
]
OutboundIntentId = Annotated[
    str,
    StringConstraints(pattern=r"^out_[0-9a-f]{32}$"),
]


def new_outbound_route_id() -> OutboundRouteId:
    return f"route_{uuid4().hex}"


def new_outbound_intent_id() -> OutboundIntentId:
    return f"out_{uuid4().hex}"


class OutboundRouteAvailability(StrEnum):
    AVAILABLE = "available"
    DEGRADED = "degraded"
    UNAVAILABLE = "unavailable"


class OutboundIntentStatus(StrEnum):
    PREPARED = "prepared"
    QUEUED = "queued"
    LEASED = "leased"
    SENDING = "sending"
    ACKED = "acked"
    FAILED = "failed"
    PUBLICATION_UNCERTAIN = "publication_uncertain"
    CANCELLED = "cancelled"
    QUARANTINED = "quarantined"

    @property
    def terminal(self) -> bool:
        return self in {
            self.ACKED,
            self.FAILED,
            self.PUBLICATION_UNCERTAIN,
            self.CANCELLED,
            self.QUARANTINED,
        }


class OutboundSegmentStatus(StrEnum):
    PREPARED = "prepared"
    SENDING = "sending"
    ACKED = "acked"
    FAILED = "failed"
    PUBLICATION_UNCERTAIN = "publication_uncertain"


class OutboundRouteProjection(ContractModel):
    route_id: OutboundRouteId = Field(default_factory=new_outbound_route_id)
    owner_id: str = Field(min_length=1, max_length=256)
    principal_id: str = Field(min_length=1, max_length=256)
    connector_id: str = Field(min_length=1, max_length=256)
    connector_instance: str = Field(min_length=1, max_length=256)
    display_label: str = Field(min_length=1, max_length=128)
    channel_kind: str = Field(min_length=1, max_length=64)
    supported_content: tuple[Literal["text"], ...] = ("text",)
    enabled: bool = True
    availability: OutboundRouteAvailability = OutboundRouteAvailability.AVAILABLE
    route_revision: int = Field(ge=1)
    route_fingerprint: str = Field(pattern=r"^[0-9a-f]{64}$")
    physical_target: dict[str, Any] = Field(repr=False)

    @field_validator("physical_target")
    @classmethod
    def validate_physical_target(cls, value: dict[str, Any]) -> dict[str, Any]:
        if not value:
            raise ValueError("outbound route physical target cannot be empty")
        return ensure_json_serializable(value, field_name="physical_target")

    def public_projection(self) -> dict[str, Any]:
        return self.model_dump(
            mode="json",
            exclude={
                "schema_version",
                "owner_id",
                "principal_id",
                "connector_id",
                "connector_instance",
                "route_fingerprint",
                "physical_target",
            },
        )


class OutboundSendRequest(ContractModel):
    route_id: OutboundRouteId
    expected_route_revision: int = Field(ge=1)
    text: str = Field(min_length=1, max_length=16_000)
    idempotency_key: str = Field(min_length=1, max_length=128)
    reason: str = Field(min_length=1, max_length=512)


class OutboundSegmentReceipt(ContractModel):
    ordinal: int = Field(ge=0)
    status: OutboundSegmentStatus
    crossed_send_boundary: bool = False
    platform_receipt_id: str | None = Field(default=None, max_length=512)
    error_code: str | None = Field(default=None, max_length=256)
    observed_at: datetime = Field(default_factory=utc_now)

    @field_validator("observed_at")
    @classmethod
    def validate_observed_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)

    @model_validator(mode="after")
    def validate_receipt(self) -> "OutboundSegmentReceipt":
        if self.status == OutboundSegmentStatus.ACKED and not self.platform_receipt_id:
            raise ValueError("acked outbound segment requires a platform receipt")
        if self.status in {
            OutboundSegmentStatus.FAILED,
            OutboundSegmentStatus.PUBLICATION_UNCERTAIN,
        } and not self.error_code:
            raise ValueError("failed outbound segment requires an error code")
        return self


class OutboundIntent(ContractModel):
    intent_id: OutboundIntentId = Field(default_factory=new_outbound_intent_id)
    owner_id: str = Field(min_length=1, max_length=256)
    # Ownership is a human/tenant scope. Origin Run is separate so lifecycle
    # fencing can distinguish effects from concurrent work for the same owner.
    origin_run_id: str | None = Field(default=None, min_length=1, max_length=128)
    principal_id: str = Field(min_length=1, max_length=256)
    route_id: OutboundRouteId
    route_revision: int = Field(ge=1)
    route_fingerprint: str = Field(pattern=r"^[0-9a-f]{64}$")
    connector_id: str = Field(min_length=1, max_length=256)
    connector_instance: str = Field(min_length=1, max_length=256)
    route_label: str = Field(min_length=1, max_length=128)
    physical_target: dict[str, Any] = Field(repr=False)
    text: str = Field(min_length=1, max_length=16_000)
    text_digest: str = Field(pattern=r"^[0-9a-f]{64}$")
    message_summary: str = Field(min_length=1, max_length=256)
    idempotency_key: str = Field(min_length=1, max_length=128)
    reason: str = Field(min_length=1, max_length=512)
    status: OutboundIntentStatus = OutboundIntentStatus.PREPARED
    revision: int = Field(ge=1, default=1)
    lease_id: str | None = Field(default=None, max_length=128)
    lease_consumer_id: str | None = Field(default=None, max_length=256)
    lease_expires_at: datetime | None = None
    terminal_revision: int | None = Field(default=None, ge=1)
    terminal_event_pending: bool = False
    terminal_event_submitted_at: datetime | None = None
    partial_delivery: bool = False
    error_code: str | None = Field(default=None, max_length=256)
    segments: tuple[OutboundSegmentReceipt, ...] = ()
    created_at: datetime = Field(default_factory=utc_now)
    updated_at: datetime = Field(default_factory=utc_now)

    @field_validator("physical_target")
    @classmethod
    def validate_target(cls, value: dict[str, Any]) -> dict[str, Any]:
        if not value:
            raise ValueError("outbound intent target cannot be empty")
        return ensure_json_serializable(value, field_name="physical_target")

    @field_validator(
        "created_at",
        "updated_at",
        "lease_expires_at",
        "terminal_event_submitted_at",
    )
    @classmethod
    def validate_times(cls, value: datetime | None) -> datetime | None:
        return None if value is None else ensure_utc(value)

    @model_validator(mode="after")
    def validate_terminal(self) -> "OutboundIntent":
        if self.text_digest != outbound_text_digest(self.text):
            raise ValueError("outbound intent text digest does not match")
        if self.status.terminal != (self.terminal_revision is not None):
            raise ValueError("outbound terminal state and revision must agree")
        leased = self.status == OutboundIntentStatus.LEASED
        if leased != bool(
            self.lease_id and self.lease_consumer_id and self.lease_expires_at
        ):
            raise ValueError("outbound leased state requires complete lease metadata")
        if self.status in {
            OutboundIntentStatus.FAILED,
            OutboundIntentStatus.PUBLICATION_UNCERTAIN,
            OutboundIntentStatus.QUARANTINED,
        } and not self.error_code:
            raise ValueError("failed outbound intent requires an error code")
        failure_feedback = self.status in {
            OutboundIntentStatus.FAILED,
            OutboundIntentStatus.PUBLICATION_UNCERTAIN,
        }
        if self.terminal_event_pending and not failure_feedback:
            raise ValueError("outbound terminal event requires a failed intent")
        if self.terminal_event_submitted_at is not None and (
            self.terminal_event_pending or not failure_feedback
        ):
            raise ValueError("submitted outbound terminal event state is invalid")
        return self


def outbound_text_digest(text: str) -> str:
    return sha256(text.encode("utf-8")).hexdigest()
