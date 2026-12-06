"""Standalone availability metadata; schema installation belongs to the host."""
from __future__ import annotations

import json
from collections.abc import Callable
from typing import Annotated, Any, Literal

from pydantic import ConfigDict, Field

from ..caller_access_schema import (
    SEQUENCE_CALLER_ACCESS_SCHEMA_SQL as SEQUENCE_CALLER_ACCESS_SCHEMA_SQL,
)
from ..contracts import canonical_json_hash
from ..contracts.common import ContractModel
from ..errors import HubRuntimeError

INVALID = 'HUB-SEQUENCE-CALLER-ACCESS-INVALID'
DENIED = 'HUB-SEQUENCE-CALLER-ACCESS-DENIED'
REVISION_CONFLICT = 'HUB-SEQUENCE-CALLER-ACCESS-REVISION-CONFLICT'
OPERATION_CONFLICT = 'HUB-SEQUENCE-CALLER-ACCESS-OPERATION-CONFLICT'
MAX_OVERRIDES = 4096
MAX_REVISION = (1 << 63) - 1

Caller = Literal['beichen', 'workbench', 'native_admin']
Surface = Literal['default_injection', 'discovery', 'search', 'use', 'modify']
OpaqueId = Annotated[str, Field(strict=True, min_length=1, max_length=256)]
Revision = Annotated[int, Field(strict=True, ge=0, le=MAX_REVISION)]

_STATE_SELECT = (
    'SELECT revision, payload_json, payload_hash FROM sequence_caller_access_state '
    'WHERE singleton = 1'
)


class CallerAccessTarget(ContractModel):
    model_config = ConfigDict(revalidate_instances='always')
    kind: Literal['tool_group', 'mcp', 'skill', 'ability']
    id: OpaqueId


class CallerAccessFlags(ContractModel):
    model_config = ConfigDict(revalidate_instances='always')
    beichen: bool = Field(strict=True)
    workbench: bool = Field(strict=True)


class CallerAccessInspection(ContractModel):
    target: CallerAccessTarget
    revision: Revision
    flags: CallerAccessFlags | None


class _Override(ContractModel):
    target: CallerAccessTarget
    flags: CallerAccessFlags


class _State(ContractModel):
    revision: Revision
    overrides: list[_Override] = Field(max_length=MAX_OVERRIDES)


class _Check(ContractModel):
    caller: Caller
    target: CallerAccessTarget
    surface: Surface


class _Edit(ContractModel):
    operation_id: OpaqueId
    actor_id: OpaqueId
    caller: Caller
    target: CallerAccessTarget
    flags: CallerAccessFlags
    expected_revision: Revision


class _Result(ContractModel):
    operation_id: OpaqueId
    target: CallerAccessTarget
    flags: CallerAccessFlags
    revision: Revision
    changed: bool = Field(strict=True)


def _unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    value = dict(pairs)
    if len(value) != len(pairs):
        raise ValueError('Repeated JSON key.')
    return value


def _json(raw: Any, limit: int = MAX_OVERRIDES * 4096 + 1024) -> Any:
    # Includes room for fully escaped, maximum-length opaque IDs.
    if type(raw) is not str or len(raw) > limit:
        raise ValueError('Invalid or oversized metadata JSON.')
    return json.loads(raw, object_pairs_hook=_unique_object)


def _state(row: Any) -> _State:
    if row is None:
        return _State(revision=0, overrides=[])
    try:
        payload = _json(row['payload_json'])
        state = _State.model_validate(payload, strict=True)
        keys = {(item.target.kind, item.target.id) for item in state.overrides}
        if (type(row['revision']) is not int or row['revision'] != state.revision
                or payload != state.model_dump(mode='json')
                or row['payload_hash'] != canonical_json_hash(payload)
                or len(keys) != len(state.overrides)):
            raise ValueError('Invalid caller-access metadata.')
        return state
    except (ValueError, TypeError, KeyError, IndexError, RecursionError) as exc:
        raise HubRuntimeError(INVALID, 'Caller-access state is corrupt.') from exc


def _available(caller: Caller, flags: CallerAccessFlags | None, surface: Surface) -> bool:
    return flags is not None and (
        caller == 'native_admin'
        or (caller == 'workbench' and flags.workbench)
        or (caller == 'beichen' and (surface != 'default_injection' or flags.beichen))
    )


class SequenceCallerAccessStore:
    """Availability checks, NOT authorization; only overrides and receipts persist.

    The host supplies trusted caller/actor identities; existing scoped authorization
    is separately required for every action. No definitions, grants, or pins live here.
    resolve_defaults(target) is a trusted live lookup; None means unknown/retired,
    reported by inspect as flags=None, regardless of any old override.
    Both callbacks must be read-only. authorize(actor_id, caller, target) checks
    current scoped modify permission and must return exactly True to permit an edit.
    Database transactions must serialize writers, e.g. SQLite BEGIN IMMEDIATE.
    """

    def __init__(self, database: Any, *, resolve_defaults: Callable[
        [CallerAccessTarget], CallerAccessFlags | dict[str, Any] | None,
    ]) -> None:
        if not callable(resolve_defaults):
            raise TypeError('A trusted live defaults resolver is required.')
        self.database = database
        self.resolve_defaults = resolve_defaults

    def _resolve(self, state: _State, target: CallerAccessTarget
                 ) -> tuple[CallerAccessFlags | None, CallerAccessFlags | None]:
        raw = self.resolve_defaults(target)
        if raw is None:
            return None, None
        try:
            defaults = CallerAccessFlags.model_validate(raw, strict=True)
        except (ValueError, TypeError) as exc:
            raise HubRuntimeError(INVALID, 'Trusted caller-access defaults are invalid.') from exc
        current = next((item.flags for item in state.overrides if item.target == target), defaults)
        return defaults, current

    def inspect(self, target: CallerAccessTarget | dict[str, Any]) -> CallerAccessInspection:
        target = CallerAccessTarget.model_validate(target, strict=True)
        state = _state(self.database.read_one(_STATE_SELECT))
        _, flags = self._resolve(state, target)
        return CallerAccessInspection(target=target, revision=state.revision, flags=flags)

    def visibility_revision(self) -> int:
        return _state(self.database.read_one(_STATE_SELECT)).revision

    def allows(self, caller: Caller, target: CallerAccessTarget | dict[str, Any],
               surface: Surface) -> bool:
        check = _Check(caller=caller, target=target, surface=surface)
        return _available(check.caller, self.inspect(check.target).flags, check.surface)

    def set_flags(
        self, *, operation_id: str, actor_id: str, caller: Caller,
        target: CallerAccessTarget | dict[str, Any],
        flags: CallerAccessFlags | dict[str, Any], expected_revision: int,
        authorize: Callable[[str, Caller, CallerAccessTarget], bool] | None = None,
        changed_field: Literal['beichen', 'workbench'] | None = None,
        protocol_alias: CallerAccessTarget | None = None,
    ) -> dict[str, Any]:
        edit = _Edit(operation_id=operation_id, actor_id=actor_id, caller=caller,
                     target=target, flags=flags, expected_revision=expected_revision)
        evidence = edit.model_dump(mode='json', exclude={'operation_id', 'actor_id', 'caller'})
        if changed_field is not None:
            if edit.caller != 'native_admin' or changed_field not in {'beichen', 'workbench'}:
                raise HubRuntimeError(DENIED, 'Only the native owner can change one presentation switch.')
            evidence['changed_field'] = changed_field
        if protocol_alias is not None:
            if (changed_field is None or edit.target.id != protocol_alias.id
                    or {edit.target.kind, protocol_alias.kind} != {'skill', 'ability'}):
                raise HubRuntimeError(DENIED, 'An exact native switch is required for the original Skill/Ability alias.')
            evidence['protocol_alias'] = protocol_alias.model_dump(mode='json')
        fingerprint = canonical_json_hash(evidence)
        with self.database.transaction() as connection:
            previous = connection.execute(
                'SELECT actor_id, caller, fingerprint, result_json '
                'FROM sequence_caller_access_operations WHERE operation_id = ?',
                (edit.operation_id,),
            ).fetchone()
            if previous is not None and (
                previous['actor_id'] != edit.actor_id or previous['caller'] != edit.caller
                or previous['fingerprint'] != fingerprint
            ):
                raise HubRuntimeError(OPERATION_CONFLICT, 'The original operation has different input.')
            state = _state(connection.execute(_STATE_SELECT).fetchone())
            defaults, current = self._resolve(state, edit.target)
            if (not _available(edit.caller, current, 'modify') or not callable(authorize)
                    or authorize(edit.actor_id, edit.caller, edit.target) is not True):
                raise HubRuntimeError(DENIED, 'Current registration, availability and scoped permission are required.')
            updates = None if changed_field is None else {changed_field: getattr(edit.flags, changed_field)}
            requested = edit.flags if updates is None else current.model_copy(update=updates)
            changes = [(edit.target, defaults, current, requested)]
            effective = requested
            if protocol_alias is not None:
                alias_defaults, alias_current = self._resolve(state, protocol_alias)
                if alias_current is None or authorize(edit.actor_id, edit.caller, protocol_alias) is not True:
                    raise HubRuntimeError(DENIED, 'The original alias and its scoped permission are required.')
                aliased = alias_current.model_copy(update=updates)
                changes.append((protocol_alias, alias_defaults, alias_current, aliased))
                effective = CallerAccessFlags(beichen=requested.beichen and aliased.beichen,
                                              workbench=requested.workbench and aliased.workbench)
            if previous is not None:
                try:
                    payload = _json(previous['result_json'], 16384)
                    result = _Result.model_validate(payload, strict=True)
                    if (payload != result.model_dump(mode='json')
                            or result.operation_id != edit.operation_id
                            or result.target != edit.target
                            or (result.flags != edit.flags if changed_field is None
                                else getattr(result.flags, changed_field) != getattr(edit.flags, changed_field))
                            or result.revision != edit.expected_revision + int(result.changed)
                            or result.revision > state.revision):
                        raise ValueError('Invalid operation result.')
                except (ValueError, TypeError, KeyError, IndexError, RecursionError) as exc:
                    raise HubRuntimeError(INVALID, 'Caller-access receipt is corrupt.') from exc
                return result.model_dump(mode='json')
            if state.revision != edit.expected_revision:
                raise HubRuntimeError(REVISION_CONFLICT, 'Use the current caller-access revision.')
            changed = any(before != after for _, _, before, after in changes)
            if changed:
                if state.revision == MAX_REVISION:
                    raise HubRuntimeError(REVISION_CONFLICT, 'Caller-access revision is exhausted.')
                targets = tuple(item[0] for item in changes)
                overrides = [item for item in state.overrides if item.target not in targets]
                overrides.extend(_Override(target=target, flags=after)
                                 for target, default, _, after in changes if after != default)
                if len(overrides) > MAX_OVERRIDES:
                    raise HubRuntimeError(INVALID, 'Caller-access override budget is exhausted.')
                state = _State(revision=state.revision + 1, overrides=overrides)
                payload = state.model_dump(mode='json')
                cursor = connection.execute(
                    'INSERT INTO sequence_caller_access_state '
                    '(singleton, revision, payload_json, payload_hash) VALUES (1, ?, ?, ?) '
                    'ON CONFLICT(singleton) DO UPDATE SET revision=excluded.revision, '
                    'payload_json=excluded.payload_json, payload_hash=excluded.payload_hash '
                    'WHERE sequence_caller_access_state.revision = ?',
                    (state.revision, json.dumps(payload, ensure_ascii=False, sort_keys=True),
                     canonical_json_hash(payload), edit.expected_revision),
                )
                if cursor.rowcount != 1:
                    raise HubRuntimeError(REVISION_CONFLICT, 'Use the current caller-access revision.')
            result = _Result(operation_id=edit.operation_id, target=edit.target,
                             flags=effective, revision=state.revision,
                             changed=changed).model_dump(mode='json')
            connection.execute(
                'INSERT INTO sequence_caller_access_operations '
                '(operation_id, actor_id, caller, fingerprint, result_json) VALUES (?, ?, ?, ?, ?)',
                (edit.operation_id, edit.actor_id, edit.caller, fingerprint,
                 json.dumps(result, ensure_ascii=False, sort_keys=True)),
            )
        return result
