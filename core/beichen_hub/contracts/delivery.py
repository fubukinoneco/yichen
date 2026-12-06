from __future__ import annotations

from datetime import datetime
from enum import StrEnum
from typing import Any

from pydantic import Field, field_validator

from .common import ContractModel, ResponseId, ensure_utc
from .response import HubResponse


class ResponseDeliveryStatus(StrEnum):
    PENDING = "pending"
    LEASED = "leased"
    DELIVERED = "delivered"
    DEAD_LETTER = "dead_letter"
    PUBLICATION_UNCERTAIN = "publication_uncertain"


class OutputDeliveryModality(StrEnum):
    TEXT = "text"
    VOICE = "voice"
    TEXT_AND_VOICE = "text_and_voice"


class ResponseDelivery(ContractModel):
    response: HubResponse
    emission_key: str = Field(min_length=1, max_length=1024)
    status: ResponseDeliveryStatus
    attempt_count: int = Field(ge=1)
    consumer_id: str = Field(min_length=1)
    lease_id: str = Field(min_length=1)
    lease_expires_at: datetime
    prepared_delivery: dict[str, Any] | None = None

    @field_validator("lease_expires_at")
    @classmethod
    def validate_lease_expires_at(cls, value: datetime) -> datetime:
        return ensure_utc(value)


class ResponseDeliveryResult(ContractModel):
    response_id: ResponseId
    status: ResponseDeliveryStatus
    response: HubResponse | None = None
    error_code: str | None = None
    sent_at: datetime | None = None
    terminal_at: datetime | None = None
    output_modality: OutputDeliveryModality | None = None
    prepared_delivery: dict[str, Any] | None = None

    @field_validator("sent_at")
    @classmethod
    def validate_sent_at(cls, value: datetime | None) -> datetime | None:
        return ensure_utc(value) if value is not None else None

    @field_validator("terminal_at")
    @classmethod
    def validate_terminal_at(cls, value: datetime | None) -> datetime | None:
        return ensure_utc(value) if value is not None else None
