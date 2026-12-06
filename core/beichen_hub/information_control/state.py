from __future__ import annotations

from datetime import datetime
from enum import StrEnum

from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator

from ..contracts.common import ensure_utc
from ..experience_journal.contracts import ExperienceReceipt
from .contracts import (
    ChannelNormalizedInformation,
    FinalStandardInformation,
    InformationDirection,
)


class ExperienceBoundaryKind(StrEnum):
    RECEIVED = "received"
    SENT = "sent"
    OBSERVED = "observed"

    @classmethod
    def for_direction(
        cls,
        direction: InformationDirection,
    ) -> "ExperienceBoundaryKind":
        return {
            InformationDirection.INBOUND: cls.RECEIVED,
            InformationDirection.OUTBOUND: cls.SENT,
            InformationDirection.INTERNAL: cls.OBSERVED,
        }[direction]


class InformationRecordStatus(StrEnum):
    ADMITTED = "admitted"
    CLAIMED = "claimed"
    STANDARDIZED = "standardized"
    JOURNAL_PENDING = "journal_pending"
    JOURNALED = "journaled"
    CONFLICT = "conflict"
    FAILED = "failed"

    @property
    def terminal(self) -> bool:
        return self in {
            InformationRecordStatus.JOURNALED,
            InformationRecordStatus.CONFLICT,
            InformationRecordStatus.FAILED,
        }


_LEGAL_TRANSITIONS: dict[
    InformationRecordStatus,
    frozenset[InformationRecordStatus],
] = {
    InformationRecordStatus.ADMITTED: frozenset(
        {
            InformationRecordStatus.CLAIMED,
            InformationRecordStatus.CONFLICT,
            InformationRecordStatus.FAILED,
        }
    ),
    InformationRecordStatus.CLAIMED: frozenset(
        {
            InformationRecordStatus.STANDARDIZED,
            InformationRecordStatus.CONFLICT,
            InformationRecordStatus.FAILED,
        }
    ),
    InformationRecordStatus.STANDARDIZED: frozenset(
        {
            InformationRecordStatus.JOURNAL_PENDING,
            InformationRecordStatus.JOURNALED,
            InformationRecordStatus.CONFLICT,
            InformationRecordStatus.FAILED,
        }
    ),
    InformationRecordStatus.JOURNAL_PENDING: frozenset(
        {
            InformationRecordStatus.JOURNALED,
            InformationRecordStatus.CONFLICT,
            InformationRecordStatus.FAILED,
        }
    ),
    InformationRecordStatus.JOURNALED: frozenset({InformationRecordStatus.CONFLICT}),
    InformationRecordStatus.CONFLICT: frozenset(),
    InformationRecordStatus.FAILED: frozenset(),
}


def transition_is_legal(
    current: InformationRecordStatus,
    target: InformationRecordStatus,
) -> bool:
    return target in _LEGAL_TRANSITIONS[current]


class InformationRecord(BaseModel):
    """Decoded runtime-state row for one information-control delivery."""

    model_config = ConfigDict(extra="forbid", frozen=True)

    information_id: str = Field(min_length=1, max_length=512)
    direction: InformationDirection
    event_id: str | None = None
    response_id: str | None = None
    run_id: str | None = None
    path_key: str = Field(min_length=1, max_length=512)
    idempotency_key: str = Field(min_length=1, max_length=512)
    status: InformationRecordStatus
    revision: int = Field(ge=1)
    channel_information: ChannelNormalizedInformation | None
    channel_payload_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")
    boundary_kind: ExperienceBoundaryKind | None = None
    boundary_at: datetime | None = None
    experience_order: int | None = Field(default=None, ge=1)
    final_information: FinalStandardInformation | None = None
    final_payload_sha256: str | None = Field(
        default=None,
        pattern=r"^[0-9a-f]{64}$",
    )
    final_hash: str | None = Field(default=None, pattern=r"^[0-9a-f]{64}$")
    journal_receipt: ExperienceReceipt | None = None
    journal_receipt_sha256: str | None = Field(
        default=None,
        pattern=r"^[0-9a-f]{64}$",
    )
    error_code: str | None = Field(default=None, max_length=256)
    error_message: str | None = Field(default=None, max_length=2_048)
    created_at: datetime
    updated_at: datetime

    @field_validator("boundary_at", "created_at", "updated_at")
    @classmethod
    def validate_time(cls, value: datetime | None) -> datetime | None:
        return ensure_utc(value) if value is not None else None

    @model_validator(mode="after")
    def validate_record(self) -> "InformationRecord":
        self._validate_direction_links()
        self._validate_channel_payload()
        self._validate_boundary()
        self._validate_final_payload()
        self._validate_status_payloads()
        if self.updated_at < self.created_at:
            raise ValueError("information updated_at cannot precede created_at")
        return self

    def _validate_direction_links(self) -> None:
        if self.direction == InformationDirection.INBOUND:
            if self.event_id is None or self.response_id is not None:
                raise ValueError("inbound information requires only event_id")
        elif self.direction == InformationDirection.OUTBOUND:
            if self.response_id is None or self.event_id is not None:
                raise ValueError("outbound information requires only response_id")
        elif self.event_id is not None or self.response_id is not None:
            raise ValueError("internal information cannot link an event or response")

    def _validate_channel_payload(self) -> None:
        information = self.channel_information
        if information is None:
            if self.status != InformationRecordStatus.FAILED:
                raise ValueError("only a failed row may omit damaged channel payload")
            return
        if (
            information.information_id != self.information_id
            or information.direction != self.direction
            or information.idempotency_key != self.idempotency_key
        ):
            raise ValueError("stored channel information does not match row identity")

    def _validate_boundary(self) -> None:
        present = (
            self.boundary_kind is not None,
            self.boundary_at is not None,
            self.experience_order is not None,
        )
        if any(present) and not all(present):
            raise ValueError("experience boundary fields must be stored together")
        if self.boundary_kind is not None and self.boundary_kind != (
            ExperienceBoundaryKind.for_direction(self.direction)
        ):
            raise ValueError("experience boundary kind does not match direction")

    def _validate_final_payload(self) -> None:
        final = self.final_information
        if final is None:
            if self.status != InformationRecordStatus.FAILED and (
                self.final_payload_sha256 is not None or self.final_hash is not None
            ):
                raise ValueError("final payload metadata requires a decoded payload")
            return
        if self.final_payload_sha256 is None or self.final_hash != final.final_hash:
            raise ValueError("final payload hashes are incomplete or inconsistent")
        if (
            final.information_id != self.information_id
            or final.direction != self.direction
            or final.idempotency_key != self.idempotency_key
            or final.experience_order != self.experience_order
        ):
            raise ValueError("final information does not match runtime-state identity")
        expected_at = {
            InformationDirection.INBOUND: final.received_at,
            InformationDirection.OUTBOUND: final.sent_at,
            InformationDirection.INTERNAL: final.observed_at,
        }[self.direction]
        if expected_at != self.boundary_at:
            raise ValueError("final information does not match experience boundary")
        if final.runtime.run_id is not None and final.runtime.run_id != self.run_id:
            raise ValueError("final information belongs to a different run")

    def _validate_status_payloads(self) -> None:
        if self.status == InformationRecordStatus.ADMITTED:
            if self.boundary_at is not None or self.final_information is not None:
                raise ValueError("admitted information cannot have a boundary or final")
        elif self.status == InformationRecordStatus.CLAIMED:
            if self.boundary_at is None or self.final_information is not None:
                raise ValueError("claimed information requires only its boundary")
        elif self.status in {
            InformationRecordStatus.STANDARDIZED,
            InformationRecordStatus.JOURNAL_PENDING,
        }:
            if self.final_information is None or self.journal_receipt is not None:
                raise ValueError("pending journal information requires only its final")
        elif self.status == InformationRecordStatus.JOURNALED:
            if self.final_information is None or self.journal_receipt is None:
                raise ValueError("journaled information requires final and receipt")
        if self.journal_receipt is None:
            if (
                self.status != InformationRecordStatus.FAILED
                and self.journal_receipt_sha256 is not None
            ):
                raise ValueError("journal receipt hash requires a decoded receipt")
        elif self.journal_receipt_sha256 is None:
            raise ValueError("journal receipt requires its storage hash")
