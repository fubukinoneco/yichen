"""Bounded, data-only projection of host-approved plug-in prompt material."""

from __future__ import annotations

import json
import re
from dataclasses import dataclass, field
from enum import StrEnum
from typing import Literal

from .materials import AgentRole


MAX_CONTRIBUTION_BYTES = 2_048
MAX_PROJECTION_BYTES = 8_192
_MAX_CONTRIBUTIONS = 128
_MAX_PROJECTED = 32
_ID = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9_.:-]{0,191}")
_VERSION = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9_.+-]{0,63}")
_DIGEST = re.compile(r"[0-9a-f]{64}")


class PromptMode(StrEnum):
    TASK = "task"
    CONVERSATION = "conversation"
    APPROVAL = "approval"


class PromptSlot(StrEnum):
    PROJECT_INSTRUCTIONS = "project_instructions"
    SKILL_SUMMARY = "skill_summary"
    TASK_CONTEXT = "task_context"


_SLOT_ORDER = {slot: index for index, slot in enumerate(PromptSlot)}
ContributionKey = tuple[str, str]


class RequiredPromptContributionUnavailable(ValueError):
    """Required material could not be safely disclosed for this turn."""

    code = "required_prompt_contribution_unavailable"

    def __init__(self) -> None:
        super().__init__(self.code)


def _check_identifier(value: str, pattern: re.Pattern[str] = _ID) -> None:
    if type(value) is not str or pattern.fullmatch(value) is None:
        raise ValueError("invalid prompt contribution identity")


def _check_scope(project_ref: str | None, conversation_ref: str | None) -> None:
    for ref in (project_ref, conversation_ref):
        if ref is not None:
            _check_identifier(ref)


@dataclass(frozen=True, slots=True)
class PromptContributionSource:
    """Provenance supplied by the package owner, not by model/renderer input."""

    plugin_id: str
    version: str
    package_digest: str

    def __post_init__(self) -> None:
        _check_identifier(self.plugin_id)
        _check_identifier(self.version, _VERSION)
        _check_identifier(self.package_digest, _DIGEST)


@dataclass(frozen=True, slots=True)
class PromptContributionScope:
    """The current host-authorized scope, not a grant encoded as prompt data."""

    mode: PromptMode
    role: AgentRole
    project_ref: str | None = None
    conversation_ref: str | None = None

    def __post_init__(self) -> None:
        if type(self.mode) is not PromptMode or type(self.role) is not AgentRole:
            raise ValueError("invalid prompt contribution scope")
        _check_scope(self.project_ref, self.conversation_ref)


@dataclass(frozen=True, slots=True)
class PromptContribution:
    """One resolved fragment; None denotes a material failure known to the host."""

    source: PromptContributionSource
    contribution_id: str
    slot: PromptSlot
    mode: PromptMode
    roles: tuple[AgentRole, ...]
    text: str | None = field(repr=False)
    project_ref: str | None = None
    conversation_ref: str | None = None

    def __post_init__(self) -> None:
        if (
            type(self.source) is not PromptContributionSource
            or type(self.slot) is not PromptSlot
            or type(self.mode) is not PromptMode
            or self.mode is PromptMode.APPROVAL
            or type(self.roles) is not tuple
            or not 1 <= len(self.roles) <= len(AgentRole)
            or any(type(role) is not AgentRole for role in self.roles)
            or len(set(self.roles)) != len(self.roles)
        ):
            raise ValueError("invalid prompt contribution kind or scope")
        _check_identifier(self.contribution_id)
        _check_scope(self.project_ref, self.conversation_ref)
        if self.text is not None:
            if type(self.text) is not str or not 1 <= len(self.text) <= MAX_CONTRIBUTION_BYTES:
                raise ValueError("invalid prompt contribution text size")
            try:
                size = len(self.text.encode("utf-8"))
            except UnicodeEncodeError:
                raise ValueError("invalid prompt contribution text encoding") from None
            if size > MAX_CONTRIBUTION_BYTES or not self.text.strip() or "\x00" in self.text:
                raise ValueError("invalid prompt contribution text")

    @property
    def key(self) -> ContributionKey:
        return self.source.plugin_id, self.contribution_id

    def _matches(self, scope: PromptContributionScope) -> bool:
        return (
            self.mode is scope.mode
            and scope.role in self.roles
            and (self.project_ref is None or self.project_ref == scope.project_ref)
            and (self.conversation_ref is None or self.conversation_ref == scope.conversation_ref)
        )

    def _model_data(self) -> dict[str, str]:
        if self.text is None:
            raise ValueError("unavailable prompt contribution has no model data")
        return {
            "slot": self.slot.value,
            "plugin_id": self.source.plugin_id,
            "plugin_version": self.source.version,
            "package_digest": self.source.package_digest,
            "contribution_id": self.contribution_id,
            "text": self.text,
        }


@dataclass(frozen=True, slots=True)
class PromptContributionProjection:
    _visible: tuple[PromptContribution, ...] = field(repr=False)
    skipped: tuple[tuple[ContributionKey, Literal["material_unavailable", "budget_exceeded"]], ...]

    def model_data(self) -> list[dict[str, str]]:
        """User-role JSON only. Do not interpolate this into instructions."""
        return [item._model_data() for item in self._visible]


@dataclass(frozen=True, slots=True, init=False)
class PromptContributionSnapshot:
    """Built once from enabled, authorized package material for a turn revision."""

    _records: tuple[tuple[PromptContribution, int], ...] = field(repr=False)

    def __init__(self, contributions: tuple[PromptContribution, ...] = ()) -> None:
        if type(contributions) is not tuple or len(contributions) > _MAX_CONTRIBUTIONS:
            raise ValueError("too many prompt contributions")
        sources: dict[str, PromptContributionSource] = {}
        distinct: dict[ContributionKey, PromptContribution] = {}
        for item in contributions:
            if type(item) is not PromptContribution:
                raise ValueError("unresolved prompt contribution")
            if sources.setdefault(item.source.plugin_id, item.source) != item.source:
                raise ValueError("multiple enabled versions of a prompt contributor")
            if distinct.setdefault(item.key, item) != item:
                raise ValueError("conflicting prompt contribution identity")
        ordered = sorted(
            distinct.values(), key=lambda item: (_SLOT_ORDER[item.slot], item.key),
        )
        # Count escaped JSON so either UTF-8 or ASCII-escaped adapters fit.
        records = tuple(
            (item, 0 if item.text is None else len(json.dumps(
                item._model_data(), ensure_ascii=True, separators=(",", ":"),
            )))
            for item in ordered
        )
        object.__setattr__(self, "_records", records)

    def project(
        self,
        scope: PromptContributionScope,
        *,
        byte_budget: int = MAX_PROJECTION_BYTES,
        required: frozenset[ContributionKey] = frozenset(),
    ) -> PromptContributionProjection:
        if (
            type(scope) is not PromptContributionScope
            or type(byte_budget) is not int
            or not 2 <= byte_budget <= MAX_PROJECTION_BYTES
            or type(required) is not frozenset
            or len(required) > _MAX_PROJECTED
        ):
            raise ValueError("invalid prompt contribution projection")
        eligible = tuple((item, size) for item, size in self._records if item._matches(scope))
        required_records = tuple((item, size) for item, size in eligible if item.key in required)
        used = 2 + sum(size for _, size in required_records) + max(0, len(required_records) - 1)
        if (
            len(required_records) != len(required)
            or any(size == 0 for _, size in required_records)
            or used > byte_budget
        ):
            raise RequiredPromptContributionUnavailable()
        included = set(required)
        skipped = []
        for item, size in eligible:
            if item.key in required:
                continue
            cost = size + bool(included)
            if not size:
                skipped.append((item.key, "material_unavailable"))
            elif used + cost > byte_budget or len(included) == _MAX_PROJECTED:
                skipped.append((item.key, "budget_exceeded"))
            else:
                included.add(item.key)
                used += cost
        return PromptContributionProjection(
            tuple(item for item, _ in eligible if item.key in included),
            tuple(skipped),
        )
