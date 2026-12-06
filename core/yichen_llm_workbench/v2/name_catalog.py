from __future__ import annotations

import hashlib
import re
import unicodedata
from collections.abc import Iterable
from enum import StrEnum
from itertools import count
from pathlib import Path
from typing import Literal, Self

from pydantic import Field, field_validator, model_validator

from .config import StrictConfigModel
from .identity_contracts import (
    CHILD_NAME_CATEGORIES,
    REFERENCE_PATTERN,
    AgentNameCategory,
    AgentNameSnapshot,
    DisplayLanguage,
    validate_english_name_key,
)


NAME_CATALOG_SCHEMA_VERSION: Literal["1.0"] = "1.0"
MANAGED_NAME_CATALOG_FILENAME = "agent_name_catalog.v1.json"
_NUMBERED_REF_PREFIX = "name-slot.v1."
_NUMBERED_KEY_PREFIX = "numbered-name-"
_NUMBERED_REF = re.compile(r"name-slot\.v1\.([0-9a-f]{64})\.([1-9][0-9]{0,18})\Z")


class NameCatalogError(RuntimeError):
    pass


class NameCatalogReservationError(NameCatalogError):
    pass


class NamePool(StrEnum):
    MAIN = "main"
    CHILD = "child"


class NameCatalogStatus(StrEnum):
    HEALTHY = "healthy"
    MAIN_EXHAUSTED = "main-exhausted"
    CHILD_EXHAUSTED = "child-exhausted"
    EXHAUSTED = "exhausted"


def _validate_managed_text(value: str, *, field_name: str) -> str:
    if value != value.strip() or not value:
        raise ValueError(f"{field_name} must be non-blank and trimmed")
    if unicodedata.normalize("NFC", value) != value:
        raise ValueError(f"{field_name} must already use NFC normalization")
    if any(ord(character) < 32 or 127 <= ord(character) <= 159 for character in value):
        raise ValueError(f"{field_name} contains control characters")
    return value


def _collision_key(value: str) -> str:
    return unicodedata.normalize("NFC", value).casefold()


def _slot_base(name_ref: str) -> str:
    return hashlib.sha256(name_ref.encode("ascii")).hexdigest()


def _numbered_snapshot(base: AgentNameSnapshot, base_digest: str, ordinal: int) -> AgentNameSnapshot:
    zh_suffix = f"\uff08{ordinal}\uff09"
    en_suffix = f" ({ordinal})"
    key_suffix = f"-{base_digest}-{ordinal}"
    key_prefix_limit = 128 - len(_NUMBERED_KEY_PREFIX) - len(key_suffix)
    return base.model_copy(update={
        "name_ref": f"{_NUMBERED_REF_PREFIX}{base_digest}.{ordinal}",
        "english_name_key": _NUMBERED_KEY_PREFIX + base.english_name_key[:key_prefix_limit].rstrip("-") + key_suffix,
        "zh_cn": base.zh_cn[:160 - len(zh_suffix)].rstrip() + zh_suffix,
        "en": base.en[:160 - len(en_suffix)].rstrip() + en_suffix,
    })


def _name_tokens(name: AgentNameSnapshot) -> set[tuple[str, str]]:
    return {("ref", name.name_ref.casefold()), ("key", name.english_name_key),
            ("display", _collision_key(name.zh_cn)), ("display", _collision_key(name.en))}


def available_name_snapshots(
    candidates: Iterable[AgentNameSnapshot], occupied: Iterable[AgentNameSnapshot],
) -> tuple[AgentNameSnapshot, ...]:
    """Return the free base names or the first free numbered layer of this pool.

    The caller owns the reservation lock and selects a candidate within it.
    Numbered slots inherit the managed base category and provenance; allocation
    never rewrites a previous name snapshot or consumes the other role's pool.
    """
    by_ref = {candidate.name_ref: candidate for candidate in candidates
              if not candidate.name_ref.casefold().startswith(_NUMBERED_REF_PREFIX)}
    ordered = tuple(by_ref[ref] for ref in sorted(by_ref))
    if not ordered:
        return ()
    used = set()
    occupied_layers: dict[int, set[str]] = {}
    for name in occupied:
        used.update(_name_tokens(name))
        match = _NUMBERED_REF.fullmatch(name.name_ref.casefold())
        if match is not None:
            occupied_layers.setdefault(int(match[2]), set()).add(match[1])
    available = tuple(candidate for candidate in ordered if used.isdisjoint(_name_tokens(candidate)))
    if available:
        return available

    bases = {_slot_base(base.name_ref): base for base in ordered}
    for ordinal in count(1):
        taken = occupied_layers.get(ordinal, ())
        free_slots = []
        for digest, base in bases.items():
            if digest not in taken:
                variant = _numbered_snapshot(base, digest, ordinal)
                if used.isdisjoint(_name_tokens(variant)):
                    free_slots.append(variant)
        if free_slots:
            return tuple(free_slots)


class NameCatalogSource(StrictConfigModel):
    authority_ref: str = Field(pattern=REFERENCE_PATTERN)
    source_url: str = Field(min_length=1, max_length=2_048)
    source_version: str = Field(min_length=1, max_length=96)
    scope: str = Field(min_length=1, max_length=512)
    reuse_note: str = Field(min_length=1, max_length=1_024)

    @field_validator("source_url", "source_version", "scope", "reuse_note")
    @classmethod
    def validate_source_text(cls, value: str, info) -> str:
        return _validate_managed_text(value, field_name=info.field_name)


class ManagedAgentName(StrictConfigModel):
    name_ref: str = Field(pattern=REFERENCE_PATTERN)
    english_name_key: str = Field(min_length=1, max_length=128)
    zh_cn: str = Field(min_length=1, max_length=160)
    en: str = Field(min_length=1, max_length=160)
    category: AgentNameCategory
    pool: NamePool
    source_authority_refs: tuple[str, ...] = Field(min_length=1, max_length=16)
    source_version: str = Field(min_length=1, max_length=256)
    enabled: bool
    aliases: tuple[str, ...] = Field(default=(), max_length=64)

    @field_validator("english_name_key")
    @classmethod
    def validate_key(cls, value: str) -> str:
        return validate_english_name_key(value)

    @field_validator("zh_cn", "en", "source_version")
    @classmethod
    def validate_text(cls, value: str, info) -> str:
        return _validate_managed_text(value, field_name=info.field_name)

    @field_validator("aliases")
    @classmethod
    def validate_aliases(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        return tuple(
            _validate_managed_text(alias, field_name="alias") for alias in value
        )

    @model_validator(mode="after")
    def validate_name(self) -> Self:
        if not re.search(r"[\u3400-\u4dbf\u4e00-\u9fff]", self.zh_cn):
            raise ValueError("managed names require an explicit Chinese name")
        if re.search(r"[A-Za-z]", self.en) is None:
            raise ValueError("managed names require an explicit English proper name")
        if len(self.source_authority_refs) != len(set(self.source_authority_refs)):
            raise ValueError("source authority references must be unique")
        if len("+".join(self.source_authority_refs)) > 192:
            raise ValueError(
                "source authority references do not fit the durable name snapshot"
            )
        values = (self.zh_cn, self.en, *self.aliases)
        keys = [_collision_key(value) for value in values]
        if len(keys) != len(set(keys)):
            raise ValueError("canonical names and aliases must be unique within an entry")
        if self.pool is NamePool.MAIN:
            if self.category is not AgentNameCategory.CONSTELLATION:
                raise ValueError("Main names must be constellations")
        elif self.category not in CHILD_NAME_CATEGORIES:
            raise ValueError("Child names must use an approved named celestial category")
        return self


class ManagedNameCatalogAsset(StrictConfigModel):
    schema_version: Literal["1.0"] = NAME_CATALOG_SCHEMA_VERSION
    catalog_version: str = Field(min_length=1, max_length=96)
    catalog_revision: str = Field(min_length=1, max_length=96)
    published_at: str = Field(min_length=1, max_length=32)
    coverage_scope: str = Field(min_length=1, max_length=1_024)
    default_locale: DisplayLanguage = DisplayLanguage.ZH_CN
    sources: tuple[NameCatalogSource, ...] = Field(min_length=1, max_length=64)
    entries: tuple[ManagedAgentName, ...] = Field(min_length=1, max_length=8_192)

    @field_validator(
        "catalog_version",
        "catalog_revision",
        "published_at",
        "coverage_scope",
    )
    @classmethod
    def validate_metadata(cls, value: str, info) -> str:
        return _validate_managed_text(value, field_name=info.field_name)

    @model_validator(mode="after")
    def validate_catalog(self) -> Self:
        if self.default_locale is not DisplayLanguage.ZH_CN:
            raise ValueError("the managed name catalog default locale must be zh-CN")

        source_refs = [source.authority_ref for source in self.sources]
        if len(source_refs) != len(set(source_refs)):
            raise ValueError("name catalog authority references must be unique")
        source_ref_set = set(source_refs)

        name_refs: set[str] = set()
        english_keys: set[str] = set()
        visible_tokens: dict[str, str] = {}
        for entry in self.entries:
            folded_ref = entry.name_ref.casefold()
            if folded_ref.startswith(_NUMBERED_REF_PREFIX) or entry.english_name_key.startswith(_NUMBERED_KEY_PREFIX):
                raise ValueError("numbered name identity namespace is reserved")
            if folded_ref in name_refs:
                raise ValueError("name_ref must be case-insensitively unique")
            name_refs.add(folded_ref)
            if entry.english_name_key in english_keys:
                raise ValueError("english_name_key must be unique")
            english_keys.add(entry.english_name_key)
            if set(entry.source_authority_refs) - source_ref_set:
                raise ValueError("name entry references an unknown source authority")
            for visible in (entry.zh_cn, entry.en, *entry.aliases):
                key = _collision_key(visible)
                previous = visible_tokens.get(key)
                if previous is not None:
                    raise ValueError(
                        "Unicode/case/Chinese/English/alias name collision is ambiguous"
                    )
                visible_tokens[key] = entry.name_ref
        return self


class NameCatalogHealth(StrictConfigModel):
    schema_version: Literal["1.0"] = NAME_CATALOG_SCHEMA_VERSION
    catalog_version: str
    catalog_revision: str
    default_locale: DisplayLanguage
    coverage_scope: str
    source_authority_refs: tuple[str, ...]
    source_count: int = Field(ge=1, strict=True)
    enabled_main_names: int = Field(ge=0, strict=True)
    enabled_child_names: int = Field(ge=0, strict=True)
    disabled_names: int = Field(ge=0, strict=True)
    reserved_main_names: int = Field(ge=0, strict=True)
    reserved_child_names: int = Field(ge=0, strict=True)
    available_main_names: int = Field(ge=0, strict=True)
    available_child_names: int = Field(ge=0, strict=True)
    status: NameCatalogStatus


class NameCatalog:
    """Read-only managed catalog. Allocation and lease mutation belong to B03."""

    __slots__ = ("_asset", "_entries_by_ref", "_entries_by_slot_base")

    def __init__(self, asset: ManagedNameCatalogAsset) -> None:
        self._asset = asset
        self._entries_by_ref = {entry.name_ref: entry for entry in asset.entries}
        self._entries_by_slot_base = {_slot_base(entry.name_ref): entry for entry in asset.entries}

    @staticmethod
    def managed_asset_path() -> Path:
        return Path(__file__).with_name("assets") / MANAGED_NAME_CATALOG_FILENAME

    @classmethod
    def load(cls, path: str | Path) -> NameCatalog:
        try:
            asset = ManagedNameCatalogAsset.model_validate_json(
                Path(path).read_text(encoding="utf-8")
            )
        except (OSError, ValueError) as error:
            raise NameCatalogError("managed Agent name catalog is invalid") from error
        return cls(asset)

    @classmethod
    def load_managed(cls) -> NameCatalog:
        return cls.load(cls.managed_asset_path())

    @property
    def catalog_revision(self) -> str:
        return self._asset.catalog_revision

    @property
    def default_locale(self) -> DisplayLanguage:
        return self._asset.default_locale

    def snapshot_for_allocator(self, name_ref: str) -> AgentNameSnapshot:
        entry, numbered = self._reservation_entry(name_ref)
        base = self._snapshot(entry)
        return base if numbered is None else _numbered_snapshot(base, numbered[1], int(numbered[2]))

    def _reservation_entry(self, name_ref: str) -> tuple[ManagedAgentName, re.Match[str] | None]:
        entry = self._entries_by_ref.get(name_ref)
        numbered = None if entry is not None else _NUMBERED_REF.fullmatch(name_ref)
        if numbered is not None:
            entry = self._entries_by_slot_base.get(numbered[1])
        if entry is None or not entry.enabled:
            raise NameCatalogReservationError("reserved name ref is missing or disabled")
        return entry, numbered

    def snapshots_for_allocator(
        self,
        *,
        pool: NamePool,
    ) -> tuple[AgentNameSnapshot, ...]:
        """Return the immutable enabled candidate set for controller allocation."""

        return tuple(
            self._snapshot(entry)
            for entry in sorted(self._asset.entries, key=lambda item: item.name_ref)
            if entry.enabled and entry.pool is pool
        )

    def _snapshot(self, entry: ManagedAgentName) -> AgentNameSnapshot:
        return AgentNameSnapshot(
            name_ref=entry.name_ref,
            english_name_key=entry.english_name_key,
            zh_cn=entry.zh_cn,
            en=entry.en,
            category=entry.category,
            source_authority="+".join(entry.source_authority_refs),
            source_version=entry.source_version,
            catalog_revision=self._asset.catalog_revision,
        )

    def health(
        self,
        *,
        reserved_name_refs: tuple[str, ...] = (),
    ) -> NameCatalogHealth:
        if len(reserved_name_refs) != len(set(reserved_name_refs)):
            raise NameCatalogReservationError("reserved name refs must be unique")
        reserved_entries = [self._reservation_entry(reference) for reference in reserved_name_refs]

        enabled_main = sum(
            entry.enabled and entry.pool is NamePool.MAIN for entry in self._asset.entries
        )
        enabled_child = sum(
            entry.enabled and entry.pool is NamePool.CHILD for entry in self._asset.entries
        )
        disabled = sum(not entry.enabled for entry in self._asset.entries)
        reserved_main = sum(entry.pool is NamePool.MAIN for entry, _ in reserved_entries)
        reserved_child = sum(entry.pool is NamePool.CHILD for entry, _ in reserved_entries)
        # The existing numeric projection remains a count of free base names;
        # a configured pool with zero free bases still has numbered slots.
        available_main = enabled_main - sum(entry.pool is NamePool.MAIN and slot is None for entry, slot in reserved_entries)
        available_child = enabled_child - sum(entry.pool is NamePool.CHILD and slot is None for entry, slot in reserved_entries)
        if enabled_main == 0 and enabled_child == 0:
            status = NameCatalogStatus.EXHAUSTED
        elif enabled_main == 0:
            status = NameCatalogStatus.MAIN_EXHAUSTED
        elif enabled_child == 0:
            status = NameCatalogStatus.CHILD_EXHAUSTED
        else:
            status = NameCatalogStatus.HEALTHY

        return NameCatalogHealth(
            catalog_version=self._asset.catalog_version,
            catalog_revision=self._asset.catalog_revision,
            default_locale=self._asset.default_locale,
            coverage_scope=self._asset.coverage_scope,
            source_authority_refs=tuple(
                source.authority_ref for source in self._asset.sources
            ),
            source_count=len(self._asset.sources),
            enabled_main_names=enabled_main,
            enabled_child_names=enabled_child,
            disabled_names=disabled,
            reserved_main_names=reserved_main,
            reserved_child_names=reserved_child,
            available_main_names=available_main,
            available_child_names=available_child,
            status=status,
        )


__all__ = [
    "MANAGED_NAME_CATALOG_FILENAME",
    "NAME_CATALOG_SCHEMA_VERSION",
    "ManagedAgentName",
    "ManagedNameCatalogAsset",
    "NameCatalog",
    "NameCatalogError",
    "NameCatalogHealth",
    "NameCatalogReservationError",
    "NameCatalogSource",
    "NameCatalogStatus",
    "NamePool",
    "available_name_snapshots",
]
