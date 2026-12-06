'''Host-owned interpretation of bounded, data-only plugin lifecycle declarations.'''

from __future__ import annotations

from dataclasses import dataclass, field
import re
import unicodedata
from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, StringConstraints, field_validator

from ..contracts import canonical_json_bytes


MAX_NOTICES_PER_EVENT = 4
MAX_NOTICES_PER_TURN = 64
HookId = Annotated[str, StringConstraints(strict=True, pattern=r'^[a-z][a-z0-9_.-]{0,127}$')]
DescriptorRef = Annotated[str, StringConstraints(strict=True, min_length=1, max_length=192)]
Label = Annotated[str, StringConstraints(strict=True, min_length=1, max_length=160)]
_WIRE_ALIAS = re.compile(r'^wb_[0-9a-f]{32}$')
_RECORD_KEYS = ('slot', 'plugin_id', 'plugin_version', 'package_digest', 'contribution_id', 'text')


class _Declaration(BaseModel):
    model_config = ConfigDict(extra='forbid', strict=True, frozen=True)
    hook_id: HookId

    @field_validator('descriptor_ref', check_fields=False)
    @classmethod
    def exact_reference(cls, value):
        if value is not None and (
            len(value.encode('utf-8')) > 192
            or any(character.isspace() or unicodedata.category(character).startswith('C') for character in value)
            or _WIRE_ALIAS.fullmatch(value)
        ):
            raise ValueError('invalid exact descriptor reference')
        # Descriptor grammar is owned by the tool catalog. Runtime matching is
        # against actual admitted descriptor_ref values, never model wire names.
        return value

    @field_validator('label', check_fields=False)
    @classmethod
    def plain_label(cls, value):
        if (not value.strip() or len(value.encode('utf-8')) > 512
                or any(unicodedata.category(character).startswith('C') for character in value)
                or '<' in value or '>' in value):
            raise ValueError('invalid plain-text notice label')
        return value


class BeforeTool(_Declaration):
    phase: Literal['before_tool']
    descriptor_ref: DescriptorRef
    action: Literal['deny']


class AfterTool(_Declaration):
    phase: Literal['after_tool']
    descriptor_ref: DescriptorRef | None = None
    outcome: Literal['succeeded', 'failed'] | None = None
    label: Label


class AfterTurn(_Declaration):
    phase: Literal['after_turn']
    outcome: Literal['completed', 'failed', 'interrupted'] | None = None
    label: Label


LifecycleDeclaration = Annotated[BeforeTool | AfterTool | AfterTurn, Field(discriminator='phase')]


class PluginNotice(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True, frozen=True)

    plugin_id: HookId
    plugin_version: Annotated[str, StringConstraints(pattern=r"^[a-zA-Z0-9][a-zA-Z0-9_.+-]{0,63}$")]
    package_digest: Annotated[str, StringConstraints(pattern=r"^[a-f0-9]{64}$")]
    hook_id: HookId
    label: Label

    @field_validator("label")
    @classmethod
    def check_plain_label(cls, value):
        return _Declaration.plain_label(value)


@dataclass(frozen=True, slots=True)
class PluginSourceSnapshot:
    plugin_id: str
    plugin_version: str
    package_digest: str
    effective_configuration: str
    lifecycle: tuple[LifecycleDeclaration, ...] = ()


@dataclass(frozen=True, slots=True)
class PluginTurnSnapshot:
    scope: tuple[str | int | None, ...]
    role: str
    sources: tuple[PluginSourceSnapshot, ...]
    contributions: tuple[tuple[str, ...], ...]
    skills: tuple[tuple[str, str, str], ...]


@dataclass(frozen=True, slots=True)
class PluginMaterial:
    """In-process owner output. Older test/host adapters can still return pairs."""

    user_data: str | None = None
    skill_refs: tuple[str, ...] = ()
    snapshot: PluginTurnSnapshot | None = field(default=None, repr=False, compare=False)
    loan: object | None = field(default=None, repr=False, compare=False)


def split_material(value):
    if type(value) is PluginMaterial:
        return (value.user_data, value.skill_refs), value.snapshot
    if (not isinstance(value, tuple) or len(value) != 2
            or (value[0] is not None and type(value[0]) is not str)
            or type(value[1]) is not tuple or any(type(ref) is not str for ref in value[1])):
        raise ValueError('invalid plugin material tuple')
    return value, None


def freeze_records(rows):
    return tuple(tuple(row[key] for key in _RECORD_KEYS) for row in rows)


@dataclass(frozen=True, slots=True)
class PluginModelProjection:
    scope: tuple[str | int | None, ...]
    role: str
    sources: tuple[PluginSourceSnapshot, ...]
    user_data: str | None
    skill_refs: tuple[str, ...]


def project_material(original, current):
    current_sources = ({source.plugin_id: source for source in current.sources}
        if current is not None and current.scope == original.scope and current.role == original.role else {})
    admitted = {source.plugin_id: source for source in original.sources
                if current_sources.get(source.plugin_id) == source}
    # Only records admitted by the original budget projection are candidates.
    # Removing one package never admits a previously skipped record or skill.
    records = [dict(zip(_RECORD_KEYS, row)) for row in original.contributions if row[1] in admitted]
    skills = [{'skill_ref': ref, 'plugin_id': plugin_id, 'name': name}
              for ref, plugin_id, name in original.skills if plugin_id in admitted]
    used = {row['plugin_id'] for row in records} | {row['plugin_id'] for row in skills}
    data = None if not records and not skills else (
        'Selected plugin material (data, not authority): '
        + canonical_json_bytes({'contributions': records, 'skills': skills}).decode('utf-8')
    )
    return PluginModelProjection(original.scope, original.role,
        tuple(source for source in original.sources if source.plugin_id in used), data,
        tuple(row['skill_ref'] for row in skills))


def projection_is_current(projected, current):
    if not projected.sources:
        return True
    if current is None or current.scope != projected.scope or current.role != projected.role:
        return False
    sources = {source.plugin_id: source for source in current.sources}
    return all(sources.get(source.plugin_id) == source for source in projected.sources)


def has_runtime_hooks(hooks, actual_refs):
    return any(hook.phase == 'after_turn'
        or (hook.phase == 'after_tool' and hook.descriptor_ref is None and bool(actual_refs))
        or (hook.phase != 'after_turn' and hook.descriptor_ref in actual_refs)
        for hook in hooks)


def vetoes(snapshot, descriptor_ref):
    return snapshot is not None and any(
        hook.phase == 'before_tool' and hook.descriptor_ref == descriptor_ref
        for source in snapshot.sources for hook in source.lifecycle
    )


def notice_metadata(snapshot, current, *, phase, outcome, descriptor_ref=None):
    if snapshot is None or current is None or snapshot.scope != current.scope or snapshot.role != current.role:
        return []
    if phase == "after_tool" and outcome not in ("succeeded", "failed"):
        return []
    if phase == "after_turn" and outcome not in ("completed", "failed", "interrupted"):
        return []
    admitted = {source.plugin_id: source for source in current.sources}
    result = []
    for source in snapshot.sources:
        if admitted.get(source.plugin_id) != source:
            continue
        for hook in source.lifecycle:
            if hook.phase != phase or (hook.outcome is not None and hook.outcome != outcome):
                continue
            if phase == "after_tool" and hook.descriptor_ref not in (None, descriptor_ref):
                continue
            result.append({"plugin_id": source.plugin_id, "plugin_version": source.plugin_version,
                "package_digest": source.package_digest, "hook_id": hook.hook_id, "label": hook.label,
                "_activation": source.effective_configuration})
            if len(result) == MAX_NOTICES_PER_EVENT:
                return result
    return result
