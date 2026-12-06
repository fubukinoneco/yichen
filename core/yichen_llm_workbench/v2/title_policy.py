from __future__ import annotations

import re
import unicodedata
from collections.abc import Mapping
from enum import StrEnum
from urllib.parse import urlsplit, urlunsplit

from pydantic import Field, JsonValue, model_validator

from .contracts import (
    TaskOriginEnvelope,
    TaskSubmitRequest,
    WorkbenchV2Contract,
    canonical_sha256,
)
from .identity_contracts import REFERENCE_PATTERN, TitleSourcePolicySnapshot


TITLE_CANONICALIZER_VERSION = "natural-sentence-v1"


class TitlePolicyError(RuntimeError):
    pass


class TitleSourceKind(StrEnum):
    GOAL = "goal"
    BUSINESS_FIELDS = "business_fields"


class ManagedTaskPortTitlePolicy(WorkbenchV2Contract):
    """Management-owned title source policy for one registered Task port."""

    schema_version: str = "1.0"
    task_port_ref: str = Field(min_length=1, max_length=192, pattern=REFERENCE_PATTERN)
    title_source_policy_ref: str = Field(
        min_length=1,
        max_length=192,
        pattern=REFERENCE_PATTERN,
    )
    title_policy_version: str = Field(min_length=1, max_length=96)
    source_kind: TitleSourceKind
    business_field_paths: tuple[str, ...] = Field(default=(), max_length=64)
    max_graphemes: int = Field(default=96, ge=16, le=512)
    max_sentences: int = Field(default=3, ge=1, le=8)
    placeholder: str = Field(default="未提供任务摘要", min_length=1, max_length=128)

    @model_validator(mode="after")
    def validate_source_policy(self) -> "ManagedTaskPortTitlePolicy":
        if self.source_kind is TitleSourceKind.GOAL:
            if self.business_field_paths:
                raise ValueError("goal title policy cannot expose business fields")
        elif not self.business_field_paths:
            raise ValueError("business title policy requires approved field paths")
        if len(set(self.business_field_paths)) != len(self.business_field_paths):
            raise ValueError("approved title business field paths must be unique")
        for path in self.business_field_paths:
            parts = path.split(".")
            if (
                not parts
                or any(
                    not part
                    or re.fullmatch(r"[A-Za-z][A-Za-z0-9_-]{0,63}", part) is None
                    for part in parts
                )
            ):
                raise ValueError("approved title business field path is invalid")
        canonical = _normalize_visible_text(self.placeholder)
        if not canonical:
            raise ValueError("title placeholder is empty after canonicalization")
        if len(_grapheme_clusters(canonical)) > self.max_graphemes:
            raise ValueError("title placeholder exceeds the configured grapheme budget")
        return self


_AUTHORIZATION_VALUE = re.compile(
    r"(?i)\b(?:bearer|basic)\s+[A-Za-z0-9._~+/=-]{6,}"
)
_SENSITIVE_ASSIGNMENT = re.compile(
    r"(?i)\b(api[_-]?key|access[_-]?token|refresh[_-]?token|token|secret|"
    r"password|passwd|cookie|authorization|client[_-]?secret)"
    r"\s*[:=]\s*(?:\"[^\"]*\"|'[^']*'|[^\s,;，；]+)"
)
_URL = re.compile(r"(?i)\bhttps?://[^\s<>]+")
_SENTENCE_END = frozenset("。！？!?；;.")
_CLAUSE_BOUNDARY = frozenset("，,、：:；;")
_CLOSING_PUNCTUATION = frozenset("'\"”’）)]}》〉」』】")


def _normalize_visible_text(value: str) -> str:
    normalized = unicodedata.normalize("NFC", value)
    characters: list[str] = []
    for character in normalized:
        category = unicodedata.category(character)
        if category in {"Cc", "Cs"} or (
            category == "Cf" and character != "\u200d"
        ):
            characters.append(" ")
        else:
            characters.append(character)
    return " ".join("".join(characters).split()).strip()


def _redact_url(match: re.Match[str]) -> str:
    raw = match.group(0)
    trailing = ""
    while raw and raw[-1] in ".,;:!?，。；：！？)]}》〉」』】":
        trailing = raw[-1] + trailing
        raw = raw[:-1]
    try:
        parsed = urlsplit(raw)
        if not parsed.hostname:
            return "[redacted-url]" + trailing
        host = parsed.hostname
        if ":" in host and not host.startswith("["):
            host = f"[{host}]"
        port = f":{parsed.port}" if parsed.port is not None else ""
        safe = urlunsplit((parsed.scheme.lower(), f"{host}{port}", "", "", ""))
        return safe + trailing
    except ValueError:
        return "[redacted-url]" + trailing


def _redact_title_source(value: str) -> str:
    redacted = _AUTHORIZATION_VALUE.sub("[redacted-authorization]", value)
    redacted = _SENSITIVE_ASSIGNMENT.sub(
        lambda match: f"{match.group(1)}=[redacted]",
        redacted,
    )
    redacted = _URL.sub(_redact_url, redacted)
    return _normalize_visible_text(redacted)


def _approved_business_value(
    payload: Mapping[str, JsonValue],
    path: str,
) -> str | None:
    current: object = payload
    for part in path.split("."):
        if not isinstance(current, Mapping) or part not in current:
            return None
        current = current[part]
    if isinstance(current, str):
        return current
    if isinstance(current, bool):
        return "true" if current else "false"
    if isinstance(current, (int, float)) and not isinstance(current, bool):
        return str(current)
    return None


def _is_extend(character: str) -> bool:
    codepoint = ord(character)
    return (
        unicodedata.category(character).startswith("M")
        or 0xFE00 <= codepoint <= 0xFE0F
        or 0xE0100 <= codepoint <= 0xE01EF
        or 0x1F3FB <= codepoint <= 0x1F3FF
        or codepoint == 0x20E3
    )


def _grapheme_clusters(value: str) -> tuple[str, ...]:
    """Small deterministic extended-grapheme segmenter for title truncation.

    It keeps combining marks, variation selectors, emoji modifiers, regional
    indicator pairs and ZWJ sequences together. The external contract fixture
    remains the authority when bindings are generated in a later batch.
    """

    clusters: list[str] = []
    index = 0
    regional_run = 0
    while index < len(value):
        start = index
        character = value[index]
        codepoint = ord(character)
        index += 1
        if character == "\r" and index < len(value) and value[index] == "\n":
            index += 1
        is_regional = 0x1F1E6 <= codepoint <= 0x1F1FF
        if is_regional:
            regional_run += 1
            if regional_run % 2 == 1 and index < len(value):
                following = ord(value[index])
                if 0x1F1E6 <= following <= 0x1F1FF:
                    index += 1
                    regional_run += 1
        else:
            regional_run = 0
        while index < len(value) and _is_extend(value[index]):
            index += 1
        while index < len(value) and value[index] == "\u200d":
            if index + 1 >= len(value):
                index += 1
                break
            index += 2
            while index < len(value) and _is_extend(value[index]):
                index += 1
        clusters.append(value[start:index])
    return tuple(clusters)


def _sentence_ranges(clusters: tuple[str, ...]) -> tuple[tuple[int, int], ...]:
    ranges: list[tuple[int, int]] = []
    start = 0
    index = 0
    while index < len(clusters):
        if clusters[index][-1] not in _SENTENCE_END:
            index += 1
            continue
        end = index + 1
        while end < len(clusters) and clusters[end][-1] in _CLOSING_PUNCTUATION:
            end += 1
        ranges.append((start, end))
        start = end
        while start < len(clusters) and clusters[start].isspace():
            start += 1
        index = start
    if start < len(clusters):
        ranges.append((start, len(clusters)))
    return tuple(ranges)


def natural_title_excerpt(
    value: str,
    *,
    max_graphemes: int,
    max_sentences: int,
) -> str:
    canonical = _redact_title_source(value)
    if not canonical:
        return ""
    clusters = _grapheme_clusters(canonical)
    if len(clusters) <= max_graphemes and len(canonical) <= 512:
        return canonical

    content_budget = min(max_graphemes - 1, len(clusters))
    codepoint_budget = 511
    codepoints = 0
    codepoint_limited_budget = 0
    for cluster in clusters[:content_budget]:
        if codepoints + len(cluster) > codepoint_budget:
            break
        codepoints += len(cluster)
        codepoint_limited_budget += 1
    content_budget = codepoint_limited_budget
    if content_budget == 0:
        return "…"
    ranges = _sentence_ranges(clusters)
    chosen_end = 0
    chosen_sentences = 0
    for start, end in ranges:
        if chosen_sentences >= max_sentences or end > content_budget:
            break
        if start > chosen_end and any(not item.isspace() for item in clusters[chosen_end:start]):
            break
        chosen_end = end
        chosen_sentences += 1
    if chosen_end:
        return "".join(clusters[:chosen_end]).rstrip() + "…"

    boundary = 0
    for index, cluster in enumerate(clusters[:content_budget], start=1):
        if cluster.isspace() or cluster[-1] in _CLAUSE_BOUNDARY:
            boundary = index
    if boundary < max(1, content_budget // 2):
        boundary = content_budget
    return "".join(clusters[:boundary]).rstrip() + "…"


class ManagedTaskPortTitleResolver:
    """Immutable internal registry implementing the trusted admission port."""

    def __init__(self, policies: tuple[ManagedTaskPortTitlePolicy, ...]) -> None:
        by_port: dict[str, ManagedTaskPortTitlePolicy] = {}
        policy_refs: set[str] = set()
        for policy in policies:
            if policy.task_port_ref in by_port:
                raise TitlePolicyError("Task port has multiple title source policies")
            if policy.title_source_policy_ref in policy_refs:
                raise TitlePolicyError("title source policy ref is not unique")
            by_port[policy.task_port_ref] = policy
            policy_refs.add(policy.title_source_policy_ref)
        if not by_port:
            raise TitlePolicyError("at least one managed title source policy is required")
        self._by_port = by_port

    def resolve_title(
        self,
        request: TaskSubmitRequest,
        origin: TaskOriginEnvelope,
    ) -> TitleSourcePolicySnapshot:
        if not origin.authenticated or origin.envelope_kind != "trusted_task_origin":
            raise TitlePolicyError("title resolution requires authenticated origin")
        policy = self._by_port.get(request.task_port_ref)
        if policy is None:
            raise TitlePolicyError("Task port has no managed title source policy")
        if policy.source_kind is TitleSourceKind.GOAL:
            selected = (request.goal,)
        else:
            selected = tuple(
                value
                for path in policy.business_field_paths
                if (
                    value := _approved_business_value(request.business_input, path)
                )
                is not None
            )
        canonical_source = _redact_title_source(" ".join(selected))
        excerpt = natural_title_excerpt(
            canonical_source,
            max_graphemes=policy.max_graphemes,
            max_sentences=policy.max_sentences,
        )
        placeholder_used = not excerpt or not any(
            character.isalnum() for character in excerpt
        )
        if placeholder_used:
            excerpt = _normalize_visible_text(policy.placeholder)
        return TitleSourcePolicySnapshot(
            task_port_ref=policy.task_port_ref,
            title_source_policy_ref=policy.title_source_policy_ref,
            title_policy_version=policy.title_policy_version,
            canonicalizer_version=TITLE_CANONICALIZER_VERSION,
            title_source_sha256=canonical_sha256(
                {
                    "task_port_ref": policy.task_port_ref,
                    "title_source_policy_ref": policy.title_source_policy_ref,
                    "title_policy_version": policy.title_policy_version,
                    "canonical_source": canonical_source,
                }
            ),
            title_excerpt=excerpt,
            placeholder_used=placeholder_used,
        )


__all__ = [
    "ManagedTaskPortTitlePolicy",
    "ManagedTaskPortTitleResolver",
    "TITLE_CANONICALIZER_VERSION",
    "TitlePolicyError",
    "TitleSourceKind",
    "natural_title_excerpt",
]
