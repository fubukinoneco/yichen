from __future__ import annotations

from base64 import b64decode
from contextlib import contextmanager
import sqlite3
from threading import Event, RLock
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.beichen_hub.data_chart_toolkit.service import ChartRuntime, DataChartService
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.sequence_protocol import external_owner as owner_module
from core.beichen_hub.sequence_protocol.caller_access import (
    DENIED, SEQUENCE_CALLER_ACCESS_SCHEMA_SQL,
    CallerAccessFlags as Flags, CallerAccessTarget as Target,
)
from core.beichen_hub.sequence_protocol.data_chart_design import data_chart_protocol_provider
from core.beichen_hub.sequence_protocol.external_availability import create_external_sequence_availability
from core.beichen_hub.sequence_protocol.external_contract import (
    CHART_DESIGN_ID, MEDIA_PLAN_ID, SequenceAck, SequenceChunk, SequenceDiscover, SequenceSubmit,
)
from core.beichen_hub.sequence_protocol.external_owner import ExternalSequenceOwner
from core.beichen_hub.sequence_protocol.invocation_journal import SQLiteProtocolInvocationJournal
from core.beichen_hub.sequence_protocol.media_reading import media_reading_protocol_provider
from core.beichen_hub.sequence_protocol.registry import AbilityProtocolRegistry
from core.beichen_hub.sequence_protocol.runtime import ProtocolRuntime
from core.beichen_hub.state_store.service import RuntimeStateService

from .test_data_chart_documents import reading
from .test_data_chart_source_retention import ChartRunner, png_bytes
from .test_external_sequence_owner import _lookup, _scope, _submit, _wait


CHART_SKILL = Target(kind='skill', id=CHART_DESIGN_ID)
CHART_ABILITY = Target(kind='ability', id=CHART_DESIGN_ID)
CHART_GROUP = Target(kind='tool_group', id='beichen.tools.data_chart')
MEDIA_SKILL = Target(kind='skill', id=MEDIA_PLAN_ID)
MEDIA_ABILITY = Target(kind='ability', id=MEDIA_PLAN_ID)


class Database:
    def __init__(self):
        self.lock = RLock()
        self.connection = sqlite3.connect(
            ':memory:', isolation_level=None, check_same_thread=False,
        )
        self.connection.row_factory = sqlite3.Row
        self.connection.executescript(SEQUENCE_CALLER_ACCESS_SCHEMA_SQL)

    def read_one(self, sql):
        with self.lock:
            return self.connection.execute(sql).fetchone()

    @contextmanager
    def transaction(self):
        # One shared connection, serialized writers, and real SQLite rollback
        # semantics also apply when the external worker is reading metadata.
        with self.lock:
            self.connection.execute('BEGIN IMMEDIATE')
            try:
                yield self.connection
            except BaseException:
                self.connection.rollback()
                raise
            else:
                self.connection.commit()

    def close(self):
        with self.lock:
            self.connection.close()


class RuntimeState:
    def __init__(self, database):
        self._database = database
        self.stores = []

    def create_sequence_caller_access_store(self, *, resolve_defaults):
        store = RuntimeStateService.create_sequence_caller_access_store(
            self, resolve_defaults=resolve_defaults,
        )
        self.stores.append(store)
        return store


class Registry:
    def __init__(self):
        self.protocols = {
            protocol_id: SimpleNamespace(protocol_id=protocol_id)
            for protocol_id in (CHART_DESIGN_ID, MEDIA_PLAN_ID, MEDIA_PLAN_ID + '.future')
        }

    def get(self, protocol_id):
        return self.protocols.get(protocol_id)


@pytest.fixture
def db():
    database = Database()
    try:
        yield database
    finally:
        database.close()


def _edit(store, target, *, beichen=True, workbench=False):
    return store.set_flags(
        operation_id=uuid4().hex, actor_id='native-admin', caller='native_admin',
        target=target, flags=Flags(beichen=beichen, workbench=workbench),
        expected_revision=store.inspect(target).revision,
        authorize=lambda *_: True,
    )


def _arguments(protocol_id):
    if protocol_id == MEDIA_PLAN_ID:
        return {'purpose': 'audio_brief'}
    return {'request': {
        'action': 'navigate', 'session': 'chart', 'trigger': 'teaching',
        'trigger_evidence': 'Requested chart', 'need': 'Compare values',
        'expected_gain': 'Readable figure',
    }}


@pytest.fixture
def env(tmp_path, db, monkeypatch):
    node, renderer = tmp_path / 'node.exe', tmp_path / 'renderer.exe'
    node.touch()
    renderer.touch()
    runner = ChartRunner()
    chart = DataChartService(
        tmp_path / 'artifacts', runtime=ChartRuntime(node, renderer, tmp_path), runner=runner,
    )
    chart.bind_native_materializer(
        lambda _: (_ for _ in ()).throw(AssertionError('Beichen reply owner used')),
    )
    registry = AbilityProtocolRegistry(
        providers=(data_chart_protocol_provider(), media_reading_protocol_provider()),
    )
    registry.start()
    journal = SQLiteProtocolInvocationJournal(tmp_path / 'invocations.sqlite3')
    runtime = ProtocolRuntime(registry=registry, invocation_journal=journal)
    runtime.start()
    state = RuntimeState(db)
    availability = create_external_sequence_availability(state, registry)
    admissions, effects, runs = [], [], []
    original_admit = chart.admit_external_source
    original_execute = chart.execute_external_design
    original_run = runtime.run_external

    def admit(*args, **kwargs):
        admissions.append(args)
        return original_admit(*args, **kwargs)

    def execute(*args, **kwargs):
        effects.append(args)
        return original_execute(*args, **kwargs)

    def run(admission):
        runs.append(admission.request.call_id)
        return original_run(admission)

    monkeypatch.setattr(chart, 'admit_external_source', admit)
    monkeypatch.setattr(chart, 'execute_external_design', execute)
    monkeypatch.setattr(runtime, 'run_external', run)
    owner = ExternalSequenceOwner(runtime, chart, availability=availability)
    try:
        yield SimpleNamespace(
            owner=owner, chart=chart, runtime=runtime, runner=runner, db=db,
            store=state.stores[0], availability=availability,
            admissions=admissions, effects=effects, runs=runs,
        )
    finally:
        owner.close()


def _pause_before(monkeypatch, owner, stage):
    reached, release = Event(), Event()

    def pause():
        reached.set()
        release.wait(5)

    if stage == 'start':
        original = owner._run

        def delayed(receipt):
            pause()
            return original(receipt)

        monkeypatch.setattr(owner, '_run', delayed)
    elif stage == 'consume':
        original = owner.runtime.run_external

        def delayed(admission):
            pause()
            return original(admission)

        monkeypatch.setattr(owner.runtime, 'run_external', delayed)
    else:
        assert stage == 'effect'
        original = owner_module.resolve_node_arguments

        def delayed(node, context):
            arguments = original(node, context)
            pause()
            return arguments

        monkeypatch.setattr(owner_module, 'resolve_node_arguments', delayed)
    return reached, release


def test_factory_uses_existing_database_fixed_membership_live_registry_and_both_aliases(db):
    state, registry = RuntimeState(db), Registry()
    callback = create_external_sequence_availability(state, registry)
    store = state.stores[0]
    assert store.database is db
    for target in (CHART_SKILL, CHART_ABILITY, CHART_GROUP, MEDIA_SKILL, MEDIA_ABILITY):
        assert store.inspect(target).flags == Flags(beichen=True, workbench=True)
    for target in (
        Target(kind='skill', id=MEDIA_PLAN_ID + '.future'),
        Target(kind='ability', id=CHART_DESIGN_ID + '.future'),
        Target(kind='tool_group', id=CHART_GROUP.id + '.future'),
        Target(kind='mcp', id=CHART_DESIGN_ID),
    ):
        assert store.inspect(target).flags is None
    assert callback(MEDIA_PLAN_ID + '.future', 'use') is False
    assert callback(CHART_GROUP.id, 'use') is False
    assert callback(MEDIA_PLAN_ID, 'modify') is False

    _edit(store, CHART_ABILITY)
    rebound = create_external_sequence_availability(state, registry)
    for surface in ('discovery', 'use'):
        assert callback(CHART_DESIGN_ID, surface) is False
        assert rebound(CHART_DESIGN_ID, surface) is False
    _edit(store, CHART_ABILITY, workbench=True)
    _edit(store, CHART_SKILL)
    assert rebound(CHART_DESIGN_ID, 'use') is False

    registry.protocols.pop(CHART_DESIGN_ID)
    assert store.inspect(CHART_SKILL).flags is None
    assert store.inspect(CHART_GROUP).flags is None
    assert callback(CHART_DESIGN_ID, 'use') is False
    assert callback(MEDIA_PLAN_ID, 'use') is True
    registry.protocols.pop(MEDIA_PLAN_ID)
    assert callback(MEDIA_PLAN_ID, 'discovery') is False


def test_factory_database_errors_fail_closed(db, monkeypatch):
    state = RuntimeState(db)
    callback = create_external_sequence_availability(state, Registry())

    def broken_read(_sql):
        raise sqlite3.DatabaseError('availability read unavailable')

    monkeypatch.setattr(db, 'read_one', broken_read)
    assert callback(CHART_DESIGN_ID, 'discovery') is False
    assert callback(MEDIA_PLAN_ID, 'use') is False


def test_bound_store_edits_still_require_existing_authorize_callback(db):
    state = RuntimeState(db)
    callback = create_external_sequence_availability(state, Registry())
    store = state.stores[0]
    with pytest.raises(HubRuntimeError) as caught:
        store.set_flags(
            operation_id='without-permission', actor_id='native-admin', caller='native_admin',
            target=CHART_SKILL, flags=Flags(beichen=True, workbench=False),
            expected_revision=0,
        )
    assert caught.value.code == DENIED
    assert callback(CHART_DESIGN_ID, 'use') is True
    _edit(store, CHART_SKILL)
    assert callback(CHART_DESIGN_ID, 'use') is False


@pytest.mark.parametrize(('protocol_id', 'target'), [
    (CHART_DESIGN_ID, CHART_SKILL), (CHART_DESIGN_ID, CHART_ABILITY),
    (CHART_DESIGN_ID, CHART_GROUP), (MEDIA_PLAN_ID, MEDIA_SKILL),
    (MEDIA_PLAN_ID, MEDIA_ABILITY),
])
def test_revocation_between_discovery_and_submit_precedes_source_admission(env, protocol_id, target):
    request = _submit(env.owner, _scope(), protocol_id, _arguments(protocol_id))
    _edit(env.store, target)
    offer = env.owner.discover(SequenceDiscover(scope=_scope()))
    assert protocol_id not in {item['protocol_id'] for item in offer.get('exports', [])}
    assert env.owner.submit(request) == {'state': 'unavailable'}
    assert env.admissions == env.effects == env.runs == env.runner.calls == []


def test_beichen_hidden_alone_does_not_deny_workbench(env):
    for target in (CHART_SKILL, CHART_ABILITY, CHART_GROUP, MEDIA_SKILL, MEDIA_ABILITY):
        _edit(env.store, target, beichen=False, workbench=True)
        assert env.store.allows('beichen', target, 'default_injection') is False
    offer = env.owner.discover(SequenceDiscover(scope=_scope()))
    assert {item['protocol_id'] for item in offer['exports']} == {CHART_DESIGN_ID, MEDIA_PLAN_ID}
    for protocol_id in (MEDIA_PLAN_ID, CHART_DESIGN_ID):
        request = _submit(env.owner, _scope(), protocol_id, _arguments(protocol_id))
        assert env.owner.submit(request)['state'] == 'accepted'
        assert _wait(env.owner, request)['state'] == 'completed'
    assert len(env.runner.calls) == len(env.effects) == 1


def test_media_output_plan_does_not_require_chart_tool_group(env):
    _edit(env.store, CHART_GROUP, beichen=False, workbench=False)
    offer = env.owner.discover(SequenceDiscover(scope=_scope()))
    assert {item['protocol_id'] for item in offer['exports']} == {MEDIA_PLAN_ID}
    request = _submit(env.owner, _scope(), MEDIA_PLAN_ID, _arguments(MEDIA_PLAN_ID))
    assert env.owner.submit(request)['state'] == 'accepted'
    assert _wait(env.owner, request)['state'] == 'completed'
    assert env.admissions == env.effects == env.runner.calls == []


@pytest.mark.parametrize('stage', ('start', 'consume', 'effect'))
def test_live_flag_revocation_at_each_execution_gate_denies_new_effects(env, monkeypatch, stage):
    request = _submit(env.owner, _scope(), CHART_DESIGN_ID, _arguments(CHART_DESIGN_ID))
    reached, release = _pause_before(monkeypatch, env.owner, stage)
    try:
        assert env.owner.submit(request)['state'] == 'accepted'
        assert reached.wait(2)
        _edit(env.store, CHART_GROUP)
        release.set()
        result = _wait(env.owner, request)
        assert result['state'] in {'failed', 'outcome_unknown'}
        if stage == 'start':
            assert result['state'] == 'failed'
            assert env.runs == []
        assert len(env.admissions) == 1
        assert env.effects == env.runner.calls == []
        assert env.owner.submit(request) == result
    finally:
        release.set()


def test_missing_host_callback_defaults_to_deny(env):
    owner = ExternalSequenceOwner(env.runtime, env.chart)
    try:
        assert owner.discover(SequenceDiscover(scope=_scope())) == {'state': 'unavailable'}
        assert env.admissions == env.effects == env.runs == env.runner.calls == []
    finally:
        owner.close()


class Decision:
    def __init__(self, live):
        self.live, self.mode = live, 'live'

    def __call__(self, protocol_id, surface):
        if self.mode == 'exception':
            raise RuntimeError('availability check failed')
        if self.mode == 'live':
            return self.live(protocol_id, surface)
        return {'false': False, 'none': None, 'truthy': 1}[self.mode]


@pytest.mark.parametrize('mode', ('false', 'none', 'truthy', 'exception'))
@pytest.mark.parametrize('stage', ('discovery', 'submit', 'start', 'consume', 'effect'))
def test_only_exact_true_callback_result_permits_each_gate(env, monkeypatch, mode, stage):
    decision = Decision(env.availability)
    owner = ExternalSequenceOwner(env.runtime, env.chart, availability=decision)
    release = None
    try:
        if stage == 'discovery':
            decision.mode = mode
            assert owner.discover(SequenceDiscover(scope=_scope())) == {'state': 'unavailable'}
            return
        request = _submit(owner, _scope(), CHART_DESIGN_ID, _arguments(CHART_DESIGN_ID))
        if stage == 'submit':
            decision.mode = mode
            assert owner.submit(request) == {'state': 'unavailable'}
            assert env.admissions == []
        else:
            reached, release = _pause_before(monkeypatch, owner, stage)
            assert owner.submit(request)['state'] == 'accepted'
            assert reached.wait(2)
            decision.mode = mode
            release.set()
            assert _wait(owner, request)['state'] in {'failed', 'outcome_unknown'}
        assert env.effects == env.runner.calls == []
    finally:
        if release is not None:
            release.set()
        owner.close()


def test_revocation_after_effect_entry_preserves_original_receipt_and_artifacts(env, monkeypatch):
    reached, release = Event(), Event()
    original_run = env.runner.run
    env.runner.images = ['example']

    def stalled(command, **options):
        reached.set()
        assert release.wait(5)
        return original_run(command, **options)

    monkeypatch.setattr(env.runner, 'run', stalled)
    request = _submit(env.owner, _scope(), CHART_DESIGN_ID, {'request': {
        'action': 'submit', 'session': 'chart',
        'registrations': [{'id': 'example', 'data': reading()['data']}],
    }})
    try:
        assert env.owner.submit(request)['state'] == 'accepted'
        assert reached.wait(2)
        _edit(env.store, CHART_SKILL)
        assert env.owner.submit(request)['state'] in {'accepted', 'running'}
        release.set()
        result = _wait(env.owner, request)
        assert result['state'] == 'completed'
        assert env.owner.submit(request) == result
        assert env.owner.lookup(_lookup(request), cancel=True) == result

        fresh = SequenceSubmit.model_validate(request.model_dump() | {'call_id': uuid4().hex})
        assert env.owner.submit(fresh) == {'state': 'unavailable'}
        [image] = result['attachments']
        chunk = SequenceChunk.model_validate(_lookup(request).model_dump() | {
            'artifact_ref': image['artifact_ref'], 'offset': 0, 'length': image['size_bytes'],
        })
        assert b64decode(env.owner.chunk(chunk)['data_base64']) == png_bytes()
        wrong_scope = chunk.model_copy(update={'scope': _scope(project='4' * 32)})
        assert env.owner.chunk(wrong_scope) == {'state': 'absent'}
        ack = SequenceAck.model_validate(_lookup(request).model_dump() | {
            'artifacts': [image['artifact_ref']],
        })
        assert env.owner.acknowledge(ack) == {'state': 'acknowledged'}
        assert env.owner.acknowledge(ack) == {'state': 'acknowledged'}
        assert env.owner.chunk(chunk) == {'state': 'absent'}
        replay = env.owner.submit(request)
        assert replay['state'] == 'completed' and replay['attachments'] == []
        assert 'grant_id' not in replay
        assert len(env.admissions) == len(env.effects) == len(env.runs) == len(env.runner.calls) == 1
    finally:
        release.set()


def test_readonly_availability_database_checks_do_not_hold_owner_lock(env, monkeypatch):
    ownership = []
    original_read = env.db.read_one

    def read(sql):
        # Condition delegates this probe to its RLock. It reports ownership
        # by this callback thread, not concurrent ownership by another thread.
        ownership.append(env.owner._changed._is_owned())
        return original_read(sql)

    monkeypatch.setattr(env.db, 'read_one', read)
    request = _submit(env.owner, _scope(), CHART_DESIGN_ID, _arguments(CHART_DESIGN_ID))
    assert env.owner.submit(request)['state'] == 'accepted'
    assert _wait(env.owner, request)['state'] == 'completed'
    assert ownership and not any(ownership)
