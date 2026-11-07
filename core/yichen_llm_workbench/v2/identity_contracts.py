from __future__ import annotations

import re
from datetime import datetime, timezone
from enum import StrEnum
from typing import Any, Mapping, Self

from pydantic import BaseModel, ConfigDict, Field, field_validator, model_validator


ENGLISH_NAME_KEY_PATTERN = r"^[a-z][a-z0-9]*(?:-[a-z0-9]+)*$"
HLC_WIRE_PATTERN = r"^\d{8}T\d{12}Z-\d{6}$"
AGENT_ID_PATTERN = (
    r"^[a-z][a-z0-9]*(?:-[a-z0-9]+)*@\d{8}T\d{12}Z-\d{6}$"
)
AUTHORITY_NAMESPACE_PATTERN = (
    r"^[a-z][a-z0-9]*(?:[._:/-][a-z0-9]+)*$"
)
REFERENCE_PATTERN = r"^[A-Za-z0-9][A-Za-z0-9._:@/-]{0,191}$"
SHA256_PATTERN = r"^[0-9a-f]{64}$"


class _IdentityContract(BaseModel):
    model_config = ConfigDict(
        extra="forbid",
        frozen=True,
        strict=True,
        validate_default=True,
    )

    def model_copy(
        self,
        *,
        update: Mapping[str, Any] | None = None,
        deep: bool = False,
    ) -> Self:
        del deep
        payload = self.model_dump(mode="python", round_trip=True)
        if update:
            payload.update(update)
        return type(self).model_validate(payload)


class AgentKind(StrEnum):
    MAIN = "main"
    CHILD = "child"


class DisplayLanguage(StrEnum):
    ZH_CN = "zh-CN"
    EN = "en"


class AgentNameCategory(StrEnum):
    CONSTELLATION = "constellation"
    PLANET = "planet"
    DWARF_PLANET = "dwarf_planet"
    STAR = "star"
    NATURAL_SATELLITE = "natural_satellite"
    OTHER_NAMED_CELESTIAL_BODY = "other_named_celestial_body"


CHILD_NAME_CATEGORIES = frozenset(
    {
        AgentNameCategory.PLANET,
        AgentNameCategory.DWARF_PLANET,
        AgentNameCategory.STAR,
        AgentNameCategory.NATURAL_SATELLITE,
        AgentNameCategory.OTHER_NAMED_CELESTIAL_BODY,
    }
)


class NameLeaseKind(StrEnum):
    MAIN = "main"
    CHILD = "child"


class NameLeaseState(StrEnum):
    RESERVED = "reserved"
    RELEASED = "released"


class NameLeaseReleaseReason(StrEnum):
    FINAL_LEDGER_CLEANUP_COMPLETE = "final_ledger_cleanup_complete"
    CHILD_RESULT_RESOURCE_RELEASED = "child_result_resource_released"


def validate_english_name_key(value: str) -> str:
    if len(value.encode("ascii", errors="ignore")) != len(value):
        raise ValueError("english_name_key must be ASCII")
    if not 1 <= len(value.encode("ascii")) <= 128:
        raise ValueError("english_name_key must contain 1 through 128 ASCII bytes")
    if re.fullmatch(ENGLISH_NAME_KEY_PATTERN, value) is None:
        raise ValueError("english_name_key is not canonical")
    return value


def validate_hlc_wire(value: str) -> str:
    if re.fullmatch(HLC_WIRE_PATTERN, value) is None:
        raise ValueError("durable HLC wire is not canonical")

    physical, logical = value.rsplit("-", 1)
    date = physical[0:8]
    time = physical[9:15]
    micros = physical[15:21]
    try:
        instant = datetime(
            int(date[0:4]),
            int(date[4:6]),
            int(date[6:8]),
            int(time[0:2]),
            int(time[2:4]),
            int(time[4:6]),
            int(micros),
            tzinfo=timezone.utc,
        )
    except ValueError as exc:
        raise ValueError("durable HLC wire contains an invalid UTC instant") from exc

    canonical = (
        f"{instant.year:04d}{instant.month:02d}{instant.day:02d}T"
        f"{instant.hour:02d}{instant.minute:02d}{instant.second:02d}"
        f"{instant.microsecond:06d}Z-{int(logical):06d}"
    )
    if canonical != value:
        raise ValueError("durable HLC wire is not canonical")
    return value


def split_agent_id(agent_id: str) -> tuple[str, str]:
    if re.fullmatch(AGENT_ID_PATTERN, agent_id) is None:
        raise ValueError("agent_id is not canonical")
    english_name_key, separator, durable_hlc_time = agent_id.partition("@")
    if separator != "@":
        raise ValueError("agent_id is not canonical")
    validate_english_name_key(english_name_key)
    validate_hlc_wire(durable_hlc_time)
    return english_name_key, durable_hlc_time


def _validate_visible_text(value: str, *, field_name: str) -> str:
    if value != value.strip() or not value:
        raise ValueError(f"{field_name} must be non-blank and already trimmed")
    if any(ord(character) < 32 or 127 <= ord(character) <= 159 for character in value):
        raise ValueError(f"{field_name} contains control characters")
    return value


class AgentIdentityRef(_IdentityContract):
    agent_authority_namespace: str = Field(
        min_length=1,
        max_length=192,
        pattern=AUTHORITY_NAMESPACE_PATTERN,
    )
    agent_id: str = Field(min_length=1, max_length=192, pattern=AGENT_ID_PATTERN)

    @field_validator("agent_id")
    @classmethod
    def validate_agent_id(cls, value: str) -> str:
        split_agent_id(value)
        return value


class AgentIdentity(_IdentityContract):
    agent_authority_namespace: str = Field(
        min_length=1,
        max_length=192,
        pattern=AUTHORITY_NAMESPACE_PATTERN,
    )
    agent_id: str = Field(min_length=1, max_length=192, pattern=AGENT_ID_PATTERN)
    agent_kind: AgentKind
    english_name_key: str = Field(min_length=1, max_length=128)
    durable_hlc_time: str = Field(min_length=29, max_length=29, pattern=HLC_WIRE_PATTERN)

    @field_validator("english_name_key")
    @classmethod
    def validate_key(cls, value: str) -> str:
        return validate_english_name_key(value)

    @field_validator("durable_hlc_time")
    @classmethod
    def validate_hlc(cls, value: str) -> str:
        return validate_hlc_wire(value)

    @model_validator(mode="after")
    def validate_identity(self) -> Self:
        parsed_key, parsed_hlc = split_agent_id(self.agent_id)
        if parsed_key != self.english_name_key or parsed_hlc != self.durable_hlc_time:
            raise ValueError("agent_id must match the frozen key and durable HLC wire")
        return self

    def as_ref(self) -> AgentIdentityRef:
        return AgentIdentityRef(
            agent_authority_namespace=self.agent_authority_namespace,
            agent_id=self.agent_id,
        )


class AgentNameSnapshot(_IdentityContract):
    name_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    english_name_key: str = Field(min_length=1, max_length=128)
    zh_cn: str = Field(min_length=1, max_length=160)
    en: str = Field(min_length=1, max_length=160)
    category: AgentNameCategory
    source_authority: str = Field(min_length=1, max_length=192)
    source_version: str = Field(min_length=1, max_length=96)
    catalog_revision: str = Field(min_length=1, max_length=96)

    @field_validator("english_name_key")
    @classmethod
    def validate_key(cls, value: str) -> str:
        return validate_english_name_key(value)

    @field_validator(
        "zh_cn",
        "en",
        "source_authority",
        "source_version",
        "catalog_revision",
    )
    @classmethod
    def validate_snapshot_text(cls, value: str, info) -> str:
        return _validate_visible_text(value, field_name=info.field_name)

    def display_name(self, language: DisplayLanguage = DisplayLanguage.ZH_CN) -> str:
        return self.zh_cn if language is DisplayLanguage.ZH_CN else self.en


class TitleSourcePolicySnapshot(_IdentityContract):
    task_port_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    title_source_policy_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    title_policy_version: str = Field(min_length=1, max_length=96)
    canonicalizer_version: str = Field(min_length=1, max_length=96)
    title_source_sha256: str = Field(pattern=SHA256_PATTERN)
    title_excerpt: str = Field(min_length=1, max_length=512)
    placeholder_used: bool

    @field_validator(
        "title_policy_version",
        "canonicalizer_version",
        "title_excerpt",
    )
    @classmethod
    def validate_title_text(cls, value: str, info) -> str:
        return _validate_visible_text(value, field_name=info.field_name)

    def render(
        self,
        name: AgentNameSnapshot,
        language: DisplayLanguage = DisplayLanguage.ZH_CN,
    ) -> str:
        return f"{name.display_name(language)}：{self.title_excerpt}"


class NameLease(_IdentityContract):
    lease_id: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    lease_kind: NameLeaseKind
    agent: AgentIdentityRef
    name_snapshot: AgentNameSnapshot
    task_execution_id: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    parent_main_agent: AgentIdentityRef | None = None
    assignment_id: str | None = Field(
        default=None,
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    state: NameLeaseState
    reserved_at_unix_ms: int = Field(ge=0)
    reserved_sequence: int = Field(ge=0)
    released_at_unix_ms: int | None = Field(default=None, ge=0)
    released_sequence: int | None = Field(default=None, ge=0)
    release_reason: NameLeaseReleaseReason | None = None

    @model_validator(mode="after")
    def validate_lease(self) -> Self:
        key, _ = split_agent_id(self.agent.agent_id)
        if key != self.name_snapshot.english_name_key:
            raise ValueError("name lease snapshot must match the agent ID key")

        if self.lease_kind is NameLeaseKind.MAIN:
            if self.name_snapshot.category is not AgentNameCategory.CONSTELLATION:
                raise ValueError("main name leases require a constellation")
            if self.parent_main_agent is not None or self.assignment_id is not None:
                raise ValueError("main name leases cannot carry child reservation fields")
        else:
            if self.name_snapshot.category not in CHILD_NAME_CATEGORIES:
                raise ValueError("child name leases require an approved celestial category")
            if self.parent_main_agent is None or self.assignment_id is None:
                raise ValueError("child name leases require the durable assignment identity")
            if (
                self.parent_main_agent.agent_authority_namespace
                != self.agent.agent_authority_namespace
            ):
                raise ValueError("child and parent name leases must share an authority namespace")
            if self.parent_main_agent.agent_id == self.agent.agent_id:
                raise ValueError("a child name lease cannot name its parent")

        release_fields = (
            self.released_at_unix_ms,
            self.released_sequence,
            self.release_reason,
        )
        if self.state is NameLeaseState.RESERVED:
            if any(value is not None for value in release_fields):
                raise ValueError("reserved name leases cannot contain release facts")
            return self

        if any(value is None for value in release_fields):
            raise ValueError("released name leases require complete release facts")
        assert self.released_at_unix_ms is not None
        assert self.released_sequence is not None
        assert self.release_reason is not None
        if self.released_at_unix_ms < self.reserved_at_unix_ms:
            raise ValueError("a name lease cannot be released before it was reserved")
        if self.released_sequence <= self.reserved_sequence:
            raise ValueError("name lease release sequence must advance")
        if (
            self.lease_kind is NameLeaseKind.MAIN
            and self.release_reason
            is not NameLeaseReleaseReason.FINAL_LEDGER_CLEANUP_COMPLETE
        ):
            raise ValueError("main names return only after FinalLedger cleanup closes")
        if (
            self.lease_kind is NameLeaseKind.CHILD
            and self.release_reason
            is not NameLeaseReleaseReason.CHILD_RESULT_RESOURCE_RELEASED
        ):
            raise ValueError("child names return only after durable result resource release")
        return self


__all__ = [
    "AGENT_ID_PATTERN",
    "AUTHORITY_NAMESPACE_PATTERN",
    "CHILD_NAME_CATEGORIES",
    "ENGLISH_NAME_KEY_PATTERN",
    "HLC_WIRE_PATTERN",
    "REFERENCE_PATTERN",
    "SHA256_PATTERN",
    "AgentIdentity",
    "AgentIdentityRef",
    "AgentKind",
    "AgentNameCategory",
    "AgentNameSnapshot",
    "DisplayLanguage",
    "NameLease",
    "NameLeaseKind",
    "NameLeaseReleaseReason",
    "NameLeaseState",
    "TitleSourcePolicySnapshot",
    "split_agent_id",
    "validate_english_name_key",
    "validate_hlc_wire",
]
