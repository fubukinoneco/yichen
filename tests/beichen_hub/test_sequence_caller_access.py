from __future__ import annotations

import json
import sqlite3
from contextlib import contextmanager

import pytest

from core.beichen_hub.contracts import canonical_json_hash
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.sequence_protocol.caller_access import (
    DENIED, INVALID, MAX_OVERRIDES, MAX_REVISION, OPERATION_CONFLICT,
    REVISION_CONFLICT, SEQUENCE_CALLER_ACCESS_SCHEMA_SQL,
    CallerAccessFlags as Flags, CallerAccessTarget as Target,
    SequenceCallerAccessStore,
)

ON = Flags(beichen=True, workbench=True)
OFF = Flags(beichen=False, workbench=False)
TARGET = Target(kind='skill', id='opaque/Target ')
SURFACES = ('default_injection', 'discovery', 'search', 'use', 'modify')
CALLERS = ('beichen', 'workbench', 'native_admin')


class Database:
    def __init__(self):
        self.connection = sqlite3.connect(':memory:', isolation_level=None)
        self.connection.row_factory = sqlite3.Row
        self.connection.executescript(SEQUENCE_CALLER_ACCESS_SCHEMA_SQL)

    def read_one(self, sql):
        return self.connection.execute(sql).fetchone()

    @contextmanager
    def transaction(self):
        self.connection.execute('BEGIN IMMEDIATE')
        try:
            yield self.connection
        except BaseException:
            self.connection.rollback()
            raise
        else:
            self.connection.commit()


@pytest.fixture
def db():
    database = Database()
    yield database
    database.connection.close()


@pytest.fixture
def env(db):
    defaults = {}
    store = SequenceCallerAccessStore(
        db, resolve_defaults=lambda target: defaults.get((target.kind, target.id)),
    )
    return db, defaults, store


def edit(store, target=TARGET, flags=OFF, **changes):
    request = dict(operation_id='op', actor_id='actor', caller='native_admin',
                   target=target, flags=flags, expected_revision=0,
                   authorize=lambda *_: True)
    request.update(changes)
    return store.set_flags(**request)


@contextmanager
def fails(code):
    with pytest.raises(HubRuntimeError) as caught:
        yield
    assert caught.value.code == code


def state_payload(db):
    row = db.read_one('SELECT payload_json FROM sequence_caller_access_state WHERE singleton = 1')
    return json.loads(row['payload_json'])


def replace_state(db, payload):
    db.connection.execute(
        'UPDATE sequence_caller_access_state SET revision=?, payload_json=?, payload_hash=? '
        'WHERE singleton=1',
        (payload['revision'], json.dumps(payload, sort_keys=True), canonical_json_hash(payload)),
    )


def test_four_kinds_are_independent_and_inspection_is_live(env):
    db, defaults, store = env
    opaque = ' \tExact:/opaque.ID ☃ '
    targets = [Target(kind=kind, id=opaque) for kind in ('tool_group', 'mcp', 'skill', 'ability')]
    defaults.update({(target.kind, target.id): ON for target in targets})
    defaults[(targets[0].kind, opaque)] = OFF
    assert store.inspect(targets[0]).flags == OFF
    defaults[(targets[0].kind, opaque)] = ON
    assert store.inspect(targets[0]).flags == ON
    assert store.inspect(targets[0]).target.id == opaque
    assert store.inspect(targets[0]).revision == 0
    assert db.connection.total_changes == 0
    for index, target in enumerate(targets):
        result = edit(store, target, operation_id=f'kind-{index}', expected_revision=index)
        assert result['revision'] == index + 1
        for other_index, other in enumerate(targets):
            assert store.inspect(other).flags == (OFF if other_index <= index else ON)
    original = state_payload(db)
    noop = edit(store, targets[1], operation_id='kind-noop', expected_revision=4)
    assert noop['revision'] == 4 and noop['changed'] is False
    assert state_payload(db) == original
    reopened = SequenceCallerAccessStore(
        db, resolve_defaults=lambda target: defaults.get((target.kind, target.id)),
    )
    assert all(reopened.inspect(target).flags == OFF for target in targets)
    assert set(original) == {'schema_version', 'revision', 'overrides'}
    assert len(original['overrides']) == 4
    assert all(set(item) == {'schema_version', 'target', 'flags'} for item in original['overrides'])


@pytest.mark.parametrize('flags', [ON, OFF, Flags(beichen=False, workbench=True),
                                  Flags(beichen=True, workbench=False)])
def test_availability_matrix_is_not_authorization(env, flags):
    _, defaults, store = env
    defaults[(TARGET.kind, TARGET.id)] = flags
    for caller in CALLERS:
        for surface in SURFACES:
            expected = (caller == 'native_admin'
                        or (caller == 'workbench' and flags.workbench)
                        or (caller == 'beichen' and (surface != 'default_injection' or flags.beichen)))
            assert store.allows(caller, TARGET, surface) is expected


def test_workbench_cannot_self_enable_but_controller_and_admin_remain_reachable(env):
    db, defaults, store = env
    defaults[(TARGET.kind, TARGET.id)] = ON
    disabled = edit(store, caller='workbench')
    before = db.connection.total_changes
    with fails(DENIED):
        edit(store, caller='workbench')  # Even a matching receipt must recheck availability.
    with fails(DENIED):
        edit(store, flags=ON, caller='workbench', operation_id='wb-enable', expected_revision=1)
    with fails(DENIED):
        edit(store, caller='workbench', operation_id='wb-noop', expected_revision=1)
    assert db.connection.total_changes == before
    controller = edit(store, flags=Flags(beichen=True, workbench=False), caller='beichen',
                      operation_id='controller', expected_revision=1)
    assert controller['revision'] == 2
    restored = edit(store, flags=ON, operation_id='admin', expected_revision=2)
    assert restored['revision'] == 3
    before = db.connection.total_changes
    assert edit(store, caller='workbench') == disabled
    assert db.connection.total_changes == before
    assert store.inspect(TARGET).flags == ON  # Replay did not disable it again.


def test_absent_and_revoked_scoped_grants_deny_even_admin_replays(db):
    inside = []
    grant = {'active': True}

    def resolve(target):
        assert target == TARGET
        inside.append(db.connection.in_transaction)
        return ON

    def authorize(actor, caller, target):
        assert db.connection.in_transaction
        assert (actor, caller, target) == ('actor', 'native_admin', TARGET)
        return grant['active']

    store = SequenceCallerAccessStore(db, resolve_defaults=resolve)
    request = dict(operation_id='op', actor_id='actor', caller='native_admin',
                   target=TARGET, flags=OFF, expected_revision=0)
    with fails(DENIED):
        store.set_flags(**request)
    for decision in (False, None, 1, 'yes'):
        with fails(DENIED):
            store.set_flags(**request, authorize=lambda *_, value=decision: value)
    original = store.set_flags(**request, authorize=authorize)
    before = db.connection.total_changes
    with fails(DENIED):
        store.set_flags(**request)
    grant['active'] = False
    with fails(DENIED):
        store.set_flags(**request, authorize=authorize)
    grant['active'] = True
    assert store.set_flags(**request, authorize=authorize) == original
    assert db.connection.total_changes == before
    assert inside and all(inside)


def test_shared_cas_noops_default_removal_and_original_result_replay(env):
    db, defaults, store = env
    other = Target(kind='mcp', id='other')
    defaults.update({(TARGET.kind, TARGET.id): ON, (other.kind, other.id): ON})
    noop = edit(store, flags=ON, operation_id='initial-noop')
    assert noop['revision'] == 0 and noop['changed'] is False
    assert db.read_one('SELECT * FROM sequence_caller_access_state') is None
    before = db.connection.total_changes
    assert edit(store, flags=ON, operation_id='initial-noop') == noop
    assert db.connection.total_changes == before
    original = edit(store, operation_id='change')
    assert original['revision'] == 1 and original['changed'] is True
    same = edit(store, operation_id='same', expected_revision=1)
    assert same['revision'] == 1 and same['changed'] is False
    with fails(REVISION_CONFLICT):
        edit(store, other, operation_id='shared-stale')
    with fails(REVISION_CONFLICT):
        edit(store, operation_id='stale-noop')
    reset = edit(store, flags=ON, operation_id='reset', expected_revision=1)
    assert reset['revision'] == 2 and reset['changed'] is True
    assert state_payload(db)['overrides'] == []
    before = db.connection.total_changes
    assert edit(store, operation_id='change') == original
    assert db.connection.total_changes == before
    assert store.inspect(TARGET).flags == ON


@pytest.mark.parametrize('change', [
    {'actor_id': 'another'}, {'caller': 'beichen'},
    {'target': Target(kind='ability', id='another')},
    {'flags': ON}, {'expected_revision': 1},
])
def test_idempotency_binds_actor_caller_and_fingerprint(env, change):
    db, defaults, store = env
    defaults[(TARGET.kind, TARGET.id)] = ON
    edit(store)
    before = db.connection.total_changes
    with fails(OPERATION_CONFLICT):
        edit(store, **change)
    assert db.connection.total_changes == before


def test_unknown_and_retired_targets_ignore_old_overrides_and_receipts(env):
    db, defaults, store = env
    assert store.inspect(TARGET).flags is None
    for caller in CALLERS:
        for surface in SURFACES:
            assert store.allows(caller, TARGET, surface) is False
    with fails(DENIED):
        edit(store)
    defaults[(TARGET.kind, TARGET.id)] = ON
    edit(store)
    del defaults[(TARGET.kind, TARGET.id)]
    before = db.connection.total_changes
    assert store.inspect(TARGET).flags is None
    for caller in CALLERS:
        assert store.allows(caller, TARGET, 'modify') is False
        with fails(DENIED):
            edit(store, flags=ON, caller=caller, operation_id=caller, expected_revision=1)
    with fails(DENIED):
        edit(store)
    assert db.connection.total_changes == before
    assert len(state_payload(db)['overrides']) == 1
    defaults[(TARGET.kind, TARGET.id)] = ON
    assert store.inspect(TARGET).flags == OFF


def test_strict_inputs_and_exact_opaque_ids(env):
    db, defaults, store = env
    defaults[(TARGET.kind, TARGET.id)] = ON
    assert Target(kind='ability', id=' x ').id == ' x '
    assert len(Target(kind='tool_group', id='x' * 256).id) == 256
    for value in ('', 'x' * 257, 1, True, None, b'x'):
        with pytest.raises(ValueError):
            Target(kind='skill', id=value)
    for value in ({'kind': 'tool', 'id': 'x'}, {'kind': 'skill', 'id': 'x', 'grant': True}):
        with pytest.raises(ValueError):
            Target.model_validate(value)
    for name in ('beichen', 'workbench'):
        for value in (0, 1, 'false', None):
            with pytest.raises(ValueError):
                Flags.model_validate(dict(beichen=True, workbench=True) | {name: value})
    for value in ({'beichen': True}, {'beichen': True, 'workbench': True, 'grant': True}):
        with pytest.raises(ValueError):
            Flags.model_validate(value)
    for changes in (
        {'operation_id': ''}, {'operation_id': 'x' * 257}, {'operation_id': 1},
        {'actor_id': ''}, {'actor_id': 'x' * 257}, {'actor_id': True},
        {'expected_revision': True}, {'expected_revision': -1},
        {'expected_revision': 1.0}, {'expected_revision': MAX_REVISION + 1},
        {'caller': 'admin'}, {'target': TARGET.model_copy(update={'id': ''})},
        {'flags': OFF.model_copy(update={'beichen': 1})},
    ):
        with pytest.raises(ValueError):
            edit(store, **changes)
    with pytest.raises(ValueError):
        store.allows('admin', TARGET, 'use')
    with pytest.raises(ValueError):
        store.allows('beichen', TARGET, 'execute')
    assert db.connection.total_changes == 0


def test_incomplete_or_nonboolean_defaults_are_not_guessed(db):
    for raw in ({'beichen': True}, {'beichen': True, 'workbench': 1}):
        store = SequenceCallerAccessStore(db, resolve_defaults=lambda _, value=raw: value)
        for action in (lambda: store.inspect(TARGET),
                       lambda: store.allows('native_admin', TARGET, 'use'),
                       lambda: edit(store)):
            with fails(INVALID):
                action()
    assert db.connection.total_changes == 0


@pytest.mark.parametrize('case', [
    'hash', 'json', 'extra', 'revision_type', 'revision_mismatch', 'revision_overflow',
    'duplicate', 'kind', 'flag', 'missing', 'duplicate_json_key',
])
def test_corrupt_state_fails_closed_for_reads_writes_and_replays(env, case):
    db, defaults, store = env
    defaults[(TARGET.kind, TARGET.id)] = ON
    edit(store)
    payload = state_payload(db)
    if case == 'extra':
        payload['grants'] = []
    elif case == 'revision_type':
        payload['revision'] = True
    elif case == 'revision_overflow':
        payload['revision'] = MAX_REVISION + 1
    elif case == 'duplicate':
        payload['overrides'].append(payload['overrides'][0])
    elif case == 'kind':
        payload['overrides'][0]['target']['kind'] = 'interface'
    elif case == 'flag':
        payload['overrides'][0]['flags']['workbench'] = 0
    elif case == 'missing':
        del payload['overrides'][0]['flags']['beichen']
    raw = json.dumps(payload, sort_keys=True)
    payload_hash = canonical_json_hash(payload)
    if case == 'hash':
        payload_hash = 'corrupt'
    elif case == 'json':
        raw = '{'
    elif case == 'duplicate_json_key':
        marker = json.dumps('revision') + ': 1'
        raw = raw.replace(marker, marker + ', ' + marker, 1)
    db.connection.execute(
        'UPDATE sequence_caller_access_state SET revision=?, payload_json=?, payload_hash=?',
        (2 if case == 'revision_mismatch' else 1, raw, payload_hash),
    )
    before = db.connection.total_changes
    for action in (lambda: store.inspect(TARGET),
                   lambda: store.allows('native_admin', TARGET, 'modify'),
                   lambda: edit(store)):
        with fails(INVALID):
            action()
    assert db.connection.total_changes == before


@pytest.mark.parametrize('case', ['extra', 'revision', 'flags', 'json'])
def test_corrupt_receipt_is_not_returned(env, case):
    db, defaults, store = env
    defaults[(TARGET.kind, TARGET.id)] = ON
    result = edit(store)
    if case == 'extra':
        result['grants'] = []
    elif case == 'revision':
        result['revision'] = 0
    elif case == 'flags':
        result['flags'] = ON.model_dump(mode='json')
    raw = '{' if case == 'json' else json.dumps(result)
    db.connection.execute(
        'UPDATE sequence_caller_access_operations SET result_json=? WHERE operation_id=?',
        (raw, 'op'),
    )
    before = db.connection.total_changes
    with fails(INVALID):
        edit(store)
    assert db.connection.total_changes == before


def test_override_budget_default_removal_and_revision_exhaustion(db):
    store = SequenceCallerAccessStore(db, resolve_defaults=lambda _: ON)
    edit(store)
    payload = state_payload(db)
    template = payload['overrides'][0]
    payload['overrides'] = [
        dict(template, target=Target(kind='skill', id=f'entry-{index}').model_dump(mode='json'))
        for index in range(MAX_OVERRIDES)
    ]
    replace_state(db, payload)
    fresh = Target(kind='ability', id='new')
    before = db.connection.total_changes
    with fails(INVALID):
        edit(store, fresh, operation_id='full', expected_revision=1)
    assert db.connection.total_changes == before
    edit(store, Target(kind='skill', id='entry-0'), flags=ON,
         operation_id='remove', expected_revision=1)
    assert len(state_payload(db)['overrides']) == MAX_OVERRIDES - 1
    edit(store, fresh, operation_id='add', expected_revision=2)
    assert len(state_payload(db)['overrides']) == MAX_OVERRIDES
    payload = state_payload(db)
    payload['revision'] = MAX_REVISION
    replace_state(db, payload)
    noop = edit(store, fresh, operation_id='max-noop', expected_revision=MAX_REVISION)
    assert noop['revision'] == MAX_REVISION and noop['changed'] is False
    before = db.connection.total_changes
    with fails(REVISION_CONFLICT):
        edit(store, fresh, flags=ON, operation_id='overflow', expected_revision=MAX_REVISION)
    assert db.connection.total_changes == before
    payload = state_payload(db)
    payload['overrides'].append(dict(
        template, target=Target(kind='mcp', id='over-budget').model_dump(mode='json'),
    ))
    replace_state(db, payload)
    with fails(INVALID):
        store.inspect(fresh)
