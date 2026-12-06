"""Native schedule CONTROL integration tests using the accepted timing contract."""

from copy import deepcopy
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework import native_host as native_host_module
from core.conversation_framework import schedule_control as schedule_control_module
from core.conversation_framework.native_host import (
    NativeConversationHost, NATIVE_OPERATIONS, _READ_ONLY_NATIVE_OPERATIONS,
)
from core.conversation_framework.schedule_contracts import (
    OccurrenceRecord, OwnerKey, ScheduleDefinition, occurrence_id_for, operation_key,
)
from core.conversation_framework.schedule_control import (
    SCHEDULE_OPERATIONS, SCHEDULE_READ_ONLY_OPERATIONS,
)
from core.conversation_framework.schedule_store import ScheduleStateStore
from core.conversation_framework.schedule_timing import (
    next_due, previous_due, validate_timing,
)


PREFIX = 'conversation.framework.'
NAMES = ('list', 'get', 'create', 'update', 'set_enabled', 'remove')
LOCAL_OWNER = OwnerKey(subject_id='native-principal', workspace_id='local-workspace')


def uid():
    return uuid4().hex


def request(operation, payload=None, **identity):
    return {
        'owner_person_id': 'local-person',
        'subject_id': 'native-principal',
        'workspace_id': 'local-workspace',
        'identity_epoch': 'identity-session',
        'operation': PREFIX + operation,
        'payload': {} if payload is None else payload,
        **identity,
    }


def dispatch(host, operation, payload=None, **identity):
    with host.invocation(request(operation, payload, **identity)) as incoming:
        return host.dispatch(incoming.operation, incoming.payload)


class Gateway:
    def __init__(self, selected):
        self.selected = selected
        self.calls = []
        self.reject_cleanup = False

    def request(self, **kwargs):
        self.calls.append(kwargs)
        if kwargs['payload']['action'] == 'browser.close_owned':
            return {'closed': False if self.reject_cleanup else 0}
        return {'path': str(self.selected)}


@pytest.fixture
def factory(tmp_path):
    selected = tmp_path / 'user-project'
    selected.mkdir()
    roots = SimpleNamespace(data_root=tmp_path / 'private')
    gateway = Gateway(selected)
    models = ['fixture:model']
    owners = []

    def open_host():
        host = NativeConversationHost(
            roots=roots, model_options=lambda: tuple(models),
            tool_options=lambda: (), gateway=gateway,
        )
        owners.append(host)
        return host

    try:
        yield SimpleNamespace(
            open=open_host, roots=roots, gateway=gateway, models=models,
        )
    finally:
        for host in reversed(owners):
            host.close()


@pytest.fixture
def timing_rule(request):
    supplied = getattr(request, 'param', {
        'kind': 'interval', 'start_unix_ms': 0, 'interval_seconds': 60,
    })
    return validate_timing(supplied)


@pytest.fixture
def definition(timing_rule):
    return ScheduleDefinition(
        title='Scheduled question', prompt='Read the current conversation.',
        target={'kind': 'new_conversation', 'project_id': None},
        timing=timing_rule, enabled=True,
    ).model_dump(mode='json')


def snapshot(host):
    store = host._schedule_control._store
    assert store is not None
    return store.snapshot()


def schedule_bytes(host):
    path = host.root / 'schedules.json'
    return path.read_bytes() if path.exists() else None


def ordinary_session(host, project_id=None):
    return dispatch(host, 'session.create', {
        'mutation_id': uid(), 'project_id': project_id,
        'title': 'Ordinary conversation', 'permission_mode': 'user_approval',
    })['session']


def delete_session(host, row):
    return dispatch(host, 'session.delete', {
        'mutation_id': uid(), 'project_id': row['project_id'],
        'conversation_id': row['session']['conversation_id'],
        'expected_revision': row['revision'],
        'expected_owner_epoch': row['owner_epoch'],
    })


def existing_definition(definition, row):
    return {
        **deepcopy(definition),
        'target': {
            'kind': 'existing_conversation', 'project_id': row['project_id'],
            'conversation_id': row['session']['conversation_id'],
        },
    }


def assert_request_invalid(host, operation, payload):
    with pytest.raises(FrameworkError, match='schedule_request_invalid') as error:
        dispatch(host, operation, payload)
    assert 'DO_NOT_ECHO_UNTRUSTED' not in str(error.value)
    assert error.value.__suppress_context__


def test_exact_native_registration_and_read_only_classification():
    expected = frozenset(PREFIX + 'schedule.' + name for name in NAMES)
    assert SCHEDULE_OPERATIONS == expected
    assert expected <= NATIVE_OPERATIONS
    assert SCHEDULE_READ_ONLY_OPERATIONS == frozenset({
        PREFIX + 'schedule.list', PREFIX + 'schedule.get',
    })
    assert SCHEDULE_READ_ONLY_OPERATIONS <= _READ_ONLY_NATIVE_OPERATIONS
    assert not (expected - SCHEDULE_READ_ONLY_OPERATIONS) & _READ_ONLY_NATIVE_OPERATIONS


def test_every_operation_requires_current_native_request_scope(factory):
    host = factory.open()
    for name in NAMES:
        with pytest.raises(FrameworkError, match='actor_denied'):
            host.dispatch(PREFIX + 'schedule.' + name, {})
    assert host._schedule_control._store is None
    assert dispatch(host, 'schedule.list') == {'schedules': []}
    for name in NAMES:
        with pytest.raises(FrameworkError, match='actor_denied'):
            host.dispatch(PREFIX + 'schedule.' + name, {})
    assert schedule_bytes(host) is None


def test_payload_cannot_supply_owner_identity_role_or_root(factory):
    host = factory.open()
    bases = {
        'schedule.list': {},
        'schedule.get': {'schedule_id': uid()},
        'schedule.set_enabled': {
            'operation_id': 'pause', 'schedule_id': uid(),
            'expected_revision': 1, 'enabled': False,
        },
        'schedule.remove': {
            'operation_id': 'remove', 'schedule_id': uid(), 'expected_revision': 1,
        },
    }
    spoofs = (
        {'owner': {'subject_id': 'other', 'workspace_id': 'other'}},
        {'owner_person_id': 'other'}, {'subject_id': 'other'},
        {'workspace_id': 'other'}, {'identity_epoch': 'other'},
        {'role': 'owner'}, {'core_admin': True}, {'features': ['session.send']},
        {'permission_mode': 'full'}, {'identity': {'authenticated': True}},
        {'root': '/DO_NOT_ECHO_UNTRUSTED'},
    )
    for operation, base in bases.items():
        for spoof in spoofs:
            assert_request_invalid(host, operation, {**base, **spoof})
    assert host._schedule_control._store is None
    assert schedule_bytes(host) is None


@pytest.mark.parametrize('operation,payload', [
    ('schedule.list', {'schedule_id': 'a' * 32}),
    ('schedule.get', {}),
    ('schedule.get', {'schedule_id': '/DO_NOT_ECHO_UNTRUSTED'}),
    ('schedule.get', {'schedule_id': 'A' * 32}),
    ('schedule.remove', {'operation_id': '', 'schedule_id': 'a' * 32, 'expected_revision': 1}),
    ('schedule.remove', {'operation_id': ' ', 'schedule_id': 'a' * 32, 'expected_revision': 1}),
    ('schedule.remove', {'operation_id': '\0', 'schedule_id': 'a' * 32, 'expected_revision': 1}),
    ('schedule.remove', {'operation_id': 'x' * 257, 'schedule_id': 'a' * 32, 'expected_revision': 1}),
    ('schedule.remove', {'operation_id': 1, 'schedule_id': 'a' * 32, 'expected_revision': 1}),
    ('schedule.remove', {'operation_id': 'remove', 'schedule_id': 'a' * 32, 'expected_revision': True}),
    ('schedule.remove', {'operation_id': 'remove', 'schedule_id': 'a' * 32, 'expected_revision': 0}),
    ('schedule.set_enabled', {'operation_id': 'enable', 'schedule_id': 'a' * 32, 'expected_revision': 1, 'enabled': 1}),
    ('schedule.set_enabled', {'operation_id': 'enable', 'schedule_id': 'a' * 32, 'expected_revision': 1}),
    ('schedule.create', {'operation_id': 'create', 'definition': {}}),
    ('schedule.update', {'operation_id': 'update', 'schedule_id': 'a' * 32, 'expected_revision': 1}),
])
def test_invalid_arguments_have_one_non_echoing_error(factory, operation, payload):
    host = factory.open()
    assert_request_invalid(host, operation, payload)
    assert host._schedule_control._store is None
    assert schedule_bytes(host) is None


@pytest.mark.parametrize('payload', [None, [], 'DO_NOT_ECHO_UNTRUSTED', 1, False])
def test_non_object_direct_dispatch_payload_is_normalized(factory, payload):
    host = factory.open()
    with host.invocation(request('schedule.list')):
        with pytest.raises(FrameworkError, match='schedule_request_invalid') as error:
            host.dispatch(PREFIX + 'schedule.list', payload)
        assert 'DO_NOT_ECHO_UNTRUSTED' not in str(error.value)
        assert error.value.__suppress_context__
    assert host._schedule_control._store is None


def test_operation_id_uses_owner_semantics_not_an_object_id_or_trim_rule(factory):
    host = factory.open()
    with pytest.raises(FrameworkError, match='schedule_not_found'):
        dispatch(host, 'schedule.remove', {
            'operation_id': ' receipt key with spaces ', 'schedule_id': uid(),
            'expected_revision': 1,
        })
    assert snapshot(host).operations == {}
    assert schedule_bytes(host) is None


def test_current_actor_context_identity_survives_success_error_and_epoch_rejection(factory):
    host = factory.open()
    with host.invocation(request('schedule.list')) as incoming:
        actor = host._request_actor()
        context_value = host._native_context.get()
        assert actor is host._actor()
        assert host.dispatch(incoming.operation, incoming.payload) == {'schedules': []}
        assert host._request_actor() is actor
        assert host._native_context.get() is context_value
        with pytest.raises(FrameworkError, match='schedule_request_invalid'):
            host.dispatch(incoming.operation, {'role': 'owner'})
        with pytest.raises(FrameworkError, match='native_identity_changed'):
            dispatch(host, 'schedule.list', identity_epoch='retired-epoch')
        assert host._request_actor() is actor
        assert host._native_context.get() is context_value
    assert host._request_actor() is None
    for changed in ({'subject_id': 'other'}, {'workspace_id': 'other'}):
        with pytest.raises(FrameworkError, match='native_identity_changed'):
            dispatch(host, 'schedule.list', **changed)
    assert snapshot(host).generation == 0


def test_corrupt_schedule_file_is_lazy_feature_failure_not_startup_failure(factory):
    first = factory.open()
    root = first.root
    first.close()
    damaged = b'{not-valid-schedule-json'
    path = root / 'schedules.json'
    path.write_bytes(damaged)

    restored = factory.open()
    assert restored._schedule_control._store is None
    assert dispatch(restored, 'session.list')['sessions'] == []
    for _ in range(2):
        with pytest.raises(FrameworkError, match='schedule_state_invalid'):
            dispatch(restored, 'schedule.list')
        assert path.read_bytes() == damaged
    row = ordinary_session(restored)
    assert row['session']['source_workspace_id'] == 'local-workspace'
    assert dispatch(restored, 'session.list')['sessions']
    restored.close()
    assert path.read_bytes() == damaged
    # A failed lazy open must not retain the schedule writer.
    with pytest.raises(FrameworkError, match='schedule_state_invalid'):
        ScheduleStateStore(root)
    again = factory.open()
    assert dispatch(again, 'session.list')['sessions']
    assert path.read_bytes() == damaged


def test_read_only_schedule_calls_do_not_recover_unrelated_pending_deletion(factory):
    first = factory.open()
    row = ordinary_session(first)
    factory.gateway.reject_cleanup = True
    with pytest.raises(FrameworkError):
        delete_session(first, row)
    first.close()
    factory.gateway.reject_cleanup = False
    factory.gateway.calls.clear()

    restored = factory.open()
    catalog = restored.root / 'directory.json'
    before = catalog.read_bytes()
    assert factory.gateway.calls == []
    assert dispatch(restored, 'schedule.list') == {'schedules': []}
    with pytest.raises(FrameworkError, match='schedule_not_found'):
        dispatch(restored, 'schedule.get', {'schedule_id': uid()})
    assert catalog.read_bytes() == before
    assert factory.gateway.calls == []
    assert not restored._native_cleanup_recovered

    assert dispatch(restored, 'session.list')['sessions'] == []
    assert len(factory.gateway.calls) == 1
    assert factory.gateway.calls[0]['payload']['action'] == 'browser.close_owned'


def test_close_retires_live_scope_and_releases_schedule_and_host_writers(factory):
    host = factory.open()
    with host.invocation(request('schedule.list')) as incoming:
        actor = host._request_actor()
        assert host.dispatch(incoming.operation, incoming.payload) == {'schedules': []}
        with pytest.raises(FrameworkError):
            ScheduleStateStore(host.root)
        host.close()
        assert host._native_context.get() is actor
        assert host._request_actor() is None
        for name in NAMES:
            with pytest.raises(FrameworkError):
                host.dispatch(PREFIX + 'schedule.' + name, {})
    host.close()
    with pytest.raises(FrameworkError):
        dispatch(host, 'schedule.list')
    store = ScheduleStateStore(host.root)
    try:
        assert store.snapshot().generation == 0
    finally:
        store.close()
    restored = factory.open()
    assert dispatch(restored, 'session.list')['sessions'] == []
    assert dispatch(restored, 'schedule.list') == {'schedules': []}


def test_schedule_close_error_still_runs_existing_host_cleanup(factory, monkeypatch):
    host = factory.open()
    dispatch(host, 'schedule.list')
    store = host._schedule_control._store
    assert store is not None
    real_close = store.close

    def close_then_report_failure():
        real_close()
        raise FrameworkError('storage_unavailable')

    monkeypatch.setattr(store, 'close', close_then_report_failure)
    with pytest.raises(FrameworkError, match='storage_unavailable'):
        host.close()
    assert host._closed
    host.close()
    restored = factory.open()
    assert dispatch(restored, 'session.list')['sessions'] == []
    assert dispatch(restored, 'schedule.list') == {'schedules': []}


def test_partial_native_construction_closes_an_already_open_schedule_writer(factory, monkeypatch):
    observed = []

    def fail_attachments(host, root):
        # Exercise the actual authenticated method, not an allowing authorizer.
        assert dispatch(host, 'schedule.list') == {'schedules': []}
        observed.append(host._schedule_control._store)
        raise RuntimeError('attachment construction failed')

    with monkeypatch.context() as patch:
        patch.setattr(native_host_module, 'AttachmentPort', fail_attachments)
        with pytest.raises(RuntimeError, match='attachment construction failed'):
            factory.open()
    assert len(observed) == 1 and observed[0]._closed
    store = ScheduleStateStore(factory.roots.data_root / 'conversation_framework')
    store.close()
    restored = factory.open()
    assert dispatch(restored, 'session.list')['sessions'] == []


def test_partial_lazy_owner_construction_releases_its_real_store(factory, monkeypatch):
    host = factory.open()
    observed = []

    def fail_owner(store, *, now_ms):
        observed.append(store)
        raise RuntimeError('schedule owner construction failed')

    with monkeypatch.context() as patch:
        patch.setattr(schedule_control_module, 'ScheduleOwner', fail_owner)
        with pytest.raises(RuntimeError, match='schedule owner construction failed'):
            dispatch(host, 'schedule.list')
    assert len(observed) == 1 and observed[0]._closed
    assert host._schedule_control._store is None
    store = ScheduleStateStore(host.root)
    store.close()
    assert dispatch(host, 'session.list')['sessions'] == []
    assert dispatch(host, 'schedule.list') == {'schedules': []}


def test_create_update_and_nested_definitions_forbid_authority_spoofs(factory, definition):
    host = factory.open()
    for operation in ('schedule.create', 'schedule.update'):
        base = {'operation_id': operation, 'definition': deepcopy(definition)}
        if operation == 'schedule.update':
            base.update(schedule_id=uid(), expected_revision=1)
        for spoof in (
            {'owner': {'subject_id': 'other', 'workspace_id': 'other'}},
            {'subject_id': 'other'}, {'workspace_id': 'other'},
            {'role': 'owner'}, {'core_admin': True},
            {'identity_epoch': 'other'}, {'permission_mode': 'full'},
        ):
            assert_request_invalid(host, operation, {**base, **spoof})
            assert_request_invalid(host, operation, {
                **base, 'definition': {**deepcopy(definition), **spoof},
            })
            nested = deepcopy(definition)
            nested['target'].update(spoof)
            assert_request_invalid(host, operation, {**base, 'definition': nested})
    assert host._schedule_control._store is None
    assert schedule_bytes(host) is None


def test_real_crud_json_projection_persistence_and_original_exact_replays(factory, definition):
    host = factory.open()
    create = {'operation_id': 'create', 'definition': deepcopy(definition)}
    created = dispatch(host, 'schedule.create', create)
    schedule_id = created['result']['schedule_id']
    second = dispatch(host, 'schedule.create', {
        'operation_id': 'second', 'definition': {**deepcopy(definition), 'title': 'Second'},
    })
    assert set(created['result']) == {
        'schedule_id', 'revision', 'changed', 'removed', 'next_due_unix_ms',
    }
    state = snapshot(host)
    rows = {
        key: {**record.model_dump(mode='json'), 'state': 'scheduled', 'latest_occurrence': None}
        for key, record in state.schedules.items()
    }
    assert dispatch(host, 'schedule.list') == {'schedules': [rows[key] for key in sorted(rows)]}
    assert dispatch(host, 'schedule.get', {'schedule_id': schedule_id}) == {'schedule': rows[schedule_id]}

    update = {
        'operation_id': 'update', 'schedule_id': schedule_id,
        'expected_revision': created['result']['revision'],
        'definition': {**deepcopy(definition), 'prompt': 'Updated prompt.'},
    }
    updated = dispatch(host, 'schedule.update', update)
    pause = {
        'operation_id': 'pause', 'schedule_id': schedule_id,
        'expected_revision': updated['result']['revision'], 'enabled': False,
    }
    paused = dispatch(host, 'schedule.set_enabled', pause)
    enable = {
        'operation_id': 'enable', 'schedule_id': schedule_id,
        'expected_revision': paused['result']['revision'], 'enabled': True,
    }
    enabled = dispatch(host, 'schedule.set_enabled', enable)
    replays = [
        ('schedule.create', create, created), ('schedule.update', update, updated),
        ('schedule.set_enabled', pause, paused), ('schedule.set_enabled', enable, enabled),
    ]
    state = snapshot(host)
    for _, payload, response in replays:
        receipt = state.operations[operation_key(LOCAL_OWNER, payload['operation_id'])]
        assert response == {'result': receipt.result.model_dump(mode='json')}
    before = schedule_bytes(host)
    for operation, payload, response in replays:
        assert dispatch(host, operation, payload) == response
    assert schedule_bytes(host) == before
    with pytest.raises(FrameworkError, match='schedule_operation_conflict'):
        dispatch(host, 'schedule.create', {
            **create, 'definition': {**deepcopy(definition), 'title': 'Different intent'},
        })
    with pytest.raises(FrameworkError, match='schedule_revision_conflict'):
        dispatch(host, 'schedule.update', {**update, 'operation_id': 'stale-update'})
    assert schedule_bytes(host) == before

    host.close()
    restored = factory.open()
    row = dispatch(restored, 'schedule.get', {'schedule_id': schedule_id})['schedule']
    assert row['revision'] == enabled['result']['revision']
    assert row == {**snapshot(restored).schedules[schedule_id].model_dump(mode='json'),
                   'state': 'scheduled', 'latest_occurrence': None}
    for operation, payload, response in replays:
        assert dispatch(restored, operation, payload) == response
    assert schedule_bytes(restored) == before

    remove = {
        'operation_id': 'remove', 'schedule_id': schedule_id,
        'expected_revision': enabled['result']['revision'],
    }
    removed = dispatch(restored, 'schedule.remove', remove)
    assert removed['result']['removed']
    after_remove = schedule_bytes(restored)
    for operation, payload, response in replays + [('schedule.remove', remove, removed)]:
        assert dispatch(restored, operation, payload) == response
    assert schedule_bytes(restored) == after_remove
    assert [item['schedule_id'] for item in dispatch(restored, 'schedule.list')['schedules']] == [
        second['result']['schedule_id'],
    ]
    with pytest.raises(FrameworkError, match='schedule_not_found'):
        dispatch(restored, 'schedule.get', {'schedule_id': schedule_id})
    assert restored._catalog.state.sessions == {}


@pytest.mark.parametrize('other', [
    {'subject_id': 'other-native-principal'},
    {'workspace_id': 'other-local-workspace'},
])
def test_schedule_ownership_isolated_by_both_live_identity_components(factory, definition, other):
    first = factory.open()
    original = dispatch(first, 'schedule.create', {
        'operation_id': 'shared-operation-id', 'definition': deepcopy(definition),
    })
    schedule_id = original['result']['schedule_id']
    first.close()
    second = factory.open()
    assert dispatch(second, 'schedule.list', **other) == {'schedules': []}
    before = schedule_bytes(second)
    with pytest.raises(FrameworkError, match='schedule_not_found'):
        dispatch(second, 'schedule.get', {'schedule_id': schedule_id}, **other)
    for suffix, operation, extra in (
        ('update', 'schedule.update', {'definition': deepcopy(definition)}),
        ('pause', 'schedule.set_enabled', {'enabled': False}),
        ('enable', 'schedule.set_enabled', {'enabled': True}),
        ('remove', 'schedule.remove', {}),
    ):
        with pytest.raises(FrameworkError, match='schedule_not_found'):
            dispatch(second, operation, {
                'operation_id': 'foreign-' + suffix, 'schedule_id': schedule_id,
                'expected_revision': original['result']['revision'], **extra,
            }, **other)
    assert schedule_bytes(second) == before
    own = dispatch(second, 'schedule.create', {
        'operation_id': 'shared-operation-id', 'definition': deepcopy(definition),
    }, **other)
    assert own['result']['schedule_id'] != schedule_id
    assert [item['schedule_id'] for item in dispatch(second, 'schedule.list', **other)['schedules']] == [
        own['result']['schedule_id'],
    ]
    with pytest.raises(FrameworkError, match='native_identity_changed'):
        dispatch(second, 'schedule.list', **{**other, 'identity_epoch': 'changed'})
    second.close()
    restored = factory.open()
    assert [item['schedule_id'] for item in dispatch(restored, 'schedule.list')['schedules']] == [schedule_id]


def test_existing_target_is_an_ordinary_created_conversation_without_permission_override(factory, definition):
    host = factory.open()
    row = ordinary_session(host)
    conversation_id = row['session']['conversation_id']
    original_session = host._catalog.state.sessions[conversation_id].model_dump(mode='json')
    count = len(host._catalog.state.sessions)
    supplied = {
        **existing_definition(definition, row), 'model_option_ref': factory.models[0],
    }
    created = dispatch(host, 'schedule.create', {
        'operation_id': 'existing-create', 'definition': supplied,
    })
    updated = dispatch(host, 'schedule.update', {
        'operation_id': 'existing-update', 'schedule_id': created['result']['schedule_id'],
        'expected_revision': created['result']['revision'],
        'definition': {**deepcopy(supplied), 'title': 'Updated title'},
    })
    dispatch(host, 'schedule.set_enabled', {
        'operation_id': 'existing-enable', 'schedule_id': created['result']['schedule_id'],
        'expected_revision': updated['result']['revision'], 'enabled': True,
    })
    assert len(host._catalog.state.sessions) == count
    assert host._catalog.state.sessions[conversation_id].model_dump(mode='json') == original_session
    assert original_session['permission_mode'] == 'user_approval'


@pytest.mark.parametrize('bad_case,reason', [
    ('missing_new_project', 'project_denied'),
    ('logical_new_project', 'project_denied'),
    ('missing_existing_project', 'session_denied'),
    ('missing_session', 'session_denied'),
    ('mismatched_session_project', 'session_denied'),
    ('invisible_model', 'schedule_model_denied'),
    ('invalid_project_id', 'schedule_request_invalid'),
])
def test_invalid_target_or_model_is_denied_before_schedule_write(factory, definition, bad_case, reason):
    host = factory.open()
    row = ordinary_session(host)
    another = ordinary_session(host)
    supplied = deepcopy(definition)
    if bad_case == 'missing_new_project':
        supplied['target'] = {'kind': 'new_conversation', 'project_id': uid()}
    elif bad_case == 'logical_new_project':
        supplied['target'] = {'kind': 'new_conversation', 'project_id': row['project_id']}
    elif bad_case == 'missing_existing_project':
        supplied = existing_definition(definition, row)
        supplied['target']['project_id'] = uid()
    elif bad_case == 'missing_session':
        supplied = existing_definition(definition, row)
        supplied['target']['conversation_id'] = uid()
    elif bad_case == 'mismatched_session_project':
        supplied = existing_definition(definition, row)
        supplied['target']['project_id'] = another['project_id']
    elif bad_case == 'invisible_model':
        supplied['model_option_ref'] = 'unpublished-model'
    else:
        supplied['target'] = {'kind': 'new_conversation', 'project_id': '/DO_NOT_ECHO_UNTRUSTED'}
    assert schedule_bytes(host) is None
    with pytest.raises(FrameworkError, match=reason) as error:
        dispatch(host, 'schedule.create', {
            'operation_id': 'denied-create', 'definition': supplied,
        })
    assert 'DO_NOT_ECHO_UNTRUSTED' not in str(error.value)
    assert host._schedule_control._store is None
    assert schedule_bytes(host) is None

    created = dispatch(host, 'schedule.create', {
        'operation_id': 'valid-create', 'definition': deepcopy(definition),
    })
    before = schedule_bytes(host)
    operations = snapshot(host).operations
    with pytest.raises(FrameworkError, match=reason):
        dispatch(host, 'schedule.update', {
            'operation_id': 'denied-update', 'schedule_id': created['result']['schedule_id'],
            'expected_revision': created['result']['revision'], 'definition': supplied,
        })
    assert schedule_bytes(host) == before
    assert snapshot(host).operations == operations


def test_new_project_and_existing_session_use_ordinary_workspace_checks(factory, definition):
    first = factory.open()
    selection = dispatch(first, 'project.directory.select', {'request_id': uid()})
    project = dispatch(first, 'project.create', {
        'mutation_id': uid(), 'title': 'Ordinary directory project',
        'directory_selection_ref': selection['directory_selection_ref'],
    })['project']
    row = ordinary_session(first, project['project_id'])
    new_target = {
        **deepcopy(definition),
        'target': {'kind': 'new_conversation', 'project_id': project['project_id']},
    }
    dispatch(first, 'schedule.create', {
        'operation_id': 'valid-project-target', 'definition': new_target,
    })
    assert len(first._catalog.state.sessions) == 1
    before = schedule_bytes(first)
    first.close()

    other = factory.open()
    identity = {'workspace_id': 'other-local-workspace'}
    for operation_id, supplied, reason in (
        ('foreign-project', new_target, 'project_denied'),
        ('foreign-session', existing_definition(definition, row), 'session_denied'),
    ):
        with pytest.raises(FrameworkError, match=reason):
            dispatch(other, 'schedule.create', {
                'operation_id': operation_id, 'definition': supplied,
            }, **identity)
    assert other._schedule_control._store is None
    assert schedule_bytes(other) == before


def test_current_model_preflight_on_definitions_preserves_original_receipts(factory, definition):
    host = factory.open()
    model_ref = factory.models[0]
    supplied = {**deepcopy(definition), 'model_option_ref': model_ref}
    create = {'operation_id': 'model-create', 'definition': supplied}
    created = dispatch(host, 'schedule.create', create)
    schedule_id = created['result']['schedule_id']
    update = {
        'operation_id': 'model-update', 'schedule_id': schedule_id,
        'expected_revision': created['result']['revision'],
        'definition': {**deepcopy(supplied), 'title': 'Updated model schedule'},
    }
    updated = dispatch(host, 'schedule.update', update)
    pause = {
        'operation_id': 'model-pause', 'schedule_id': schedule_id,
        'expected_revision': updated['result']['revision'], 'enabled': False,
    }
    paused = dispatch(host, 'schedule.set_enabled', pause)
    enable = {
        'operation_id': 'model-enable', 'schedule_id': schedule_id,
        'expected_revision': paused['result']['revision'], 'enabled': True,
    }
    enabled = dispatch(host, 'schedule.set_enabled', enable)
    original_operations = snapshot(host).operations
    before = schedule_bytes(host)
    factory.models.clear()

    for operation, payload in (('schedule.create', create), ('schedule.update', update)):
        with pytest.raises(FrameworkError, match='schedule_model_denied'):
            dispatch(host, operation, payload)
    with pytest.raises(FrameworkError, match='schedule_model_denied'):
        dispatch(host, 'schedule.update', {
            **update, 'operation_id': 'new-disabled-update',
            'expected_revision': enabled['result']['revision'],
            'definition': {**deepcopy(supplied), 'enabled': False},
        })
    with pytest.raises(FrameworkError, match='schedule_model_denied'):
        dispatch(host, 'schedule.set_enabled', {
            **enable, 'operation_id': 'fresh-enable',
            'expected_revision': enabled['result']['revision'],
        })
    assert snapshot(host).operations == original_operations
    assert schedule_bytes(host) == before
    # No definition is supplied and no effect can be repeated: retain the exact
    # old receipt rather than treating it as authority for a fresh enable.
    assert dispatch(host, 'schedule.set_enabled', enable) == enabled
    assert schedule_bytes(host) == before

    stale_pause = dispatch(host, 'schedule.set_enabled', {
        'operation_id': 'stale-model-pause', 'schedule_id': schedule_id,
        'expected_revision': enabled['result']['revision'], 'enabled': False,
    })
    dispatch(host, 'schedule.remove', {
        'operation_id': 'stale-model-remove', 'schedule_id': schedule_id,
        'expected_revision': stale_pause['result']['revision'],
    })
    for key, receipt in original_operations.items():
        assert snapshot(host).operations[key] == receipt
    factory.models.append(model_ref)
    after_remove = schedule_bytes(host)
    for operation, payload, response in (
        ('schedule.create', create, created), ('schedule.update', update, updated),
        ('schedule.set_enabled', pause, paused), ('schedule.set_enabled', enable, enabled),
    ):
        assert dispatch(host, operation, payload) == response
    assert schedule_bytes(host) == after_remove
    assert host._catalog.state.sessions == {}


def test_pause_remove_after_target_deletion_preserve_occurrences_and_receipts(factory, definition):
    host = factory.open()
    row = ordinary_session(host)
    supplied = existing_definition(definition, row)
    create = {'operation_id': 'target-create', 'definition': supplied}
    created = dispatch(host, 'schedule.create', create)
    schedule_id = created['result']['schedule_id']
    enable = {
        'operation_id': 'target-enable-receipt', 'schedule_id': schedule_id,
        'expected_revision': created['result']['revision'], 'enabled': True,
    }
    enabled = dispatch(host, 'schedule.set_enabled', enable)

    # Durable test metadata only: no tick, dispatcher, model, or claimed external
    # execution is involved in establishing this preservation fixture.
    store = host._schedule_control._store
    assert store is not None
    state = store.snapshot()
    record = state.schedules[schedule_id]
    due = previous_due(record.definition.timing, record.created_at_unix_ms)
    if due is None:
        due = next_due(record.definition.timing, record.created_at_unix_ms)
    assert due is not None, 'The accepted timing fixture must have an occurrence.'
    claimed_at = max(record.created_at_unix_ms, due)
    occurrence = OccurrenceRecord(
        occurrence_id=occurrence_id_for(record, due), schedule=record,
        due_unix_ms=due, claimed_at_unix_ms=claimed_at,
        updated_at_unix_ms=claimed_at, outcome='claimed', receipt={},
    )
    state.occurrences[occurrence.occurrence_id] = occurrence
    store.commit(state.generation, state)
    original_occurrences = store.snapshot().occurrences
    original_operations = store.snapshot().operations
    before_delete = schedule_bytes(host)

    delete_session(host, row)
    assert schedule_bytes(host) == before_delete
    with pytest.raises(FrameworkError, match='session_denied'):
        dispatch(host, 'schedule.create', create)
    assert dispatch(host, 'schedule.set_enabled', enable) == enabled
    assert snapshot(host).operations == original_operations

    pause = {
        'operation_id': 'deleted-target-pause', 'schedule_id': schedule_id,
        'expected_revision': enabled['result']['revision'], 'enabled': False,
    }
    paused = dispatch(host, 'schedule.set_enabled', pause)
    assert snapshot(host).occurrences == original_occurrences
    before_denial = schedule_bytes(host)
    with pytest.raises(FrameworkError, match='session_denied'):
        dispatch(host, 'schedule.set_enabled', {
            'operation_id': 'deleted-target-fresh-enable', 'schedule_id': schedule_id,
            'expected_revision': paused['result']['revision'], 'enabled': True,
        })
    with pytest.raises(FrameworkError, match='session_denied'):
        dispatch(host, 'schedule.update', {
            'operation_id': 'deleted-target-update', 'schedule_id': schedule_id,
            'expected_revision': paused['result']['revision'],
            'definition': {**deepcopy(supplied), 'enabled': False},
        })
    assert schedule_bytes(host) == before_denial
    remove = {
        'operation_id': 'deleted-target-remove', 'schedule_id': schedule_id,
        'expected_revision': paused['result']['revision'],
    }
    removed = dispatch(host, 'schedule.remove', remove)
    state = snapshot(host)
    assert schedule_id not in state.schedules
    assert state.occurrences == original_occurrences
    for key, receipt in original_operations.items():
        assert state.operations[key] == receipt
    after_remove = schedule_bytes(host)
    assert dispatch(host, 'schedule.set_enabled', pause) == paused
    assert dispatch(host, 'schedule.set_enabled', enable) == enabled
    assert dispatch(host, 'schedule.remove', remove) == removed
    assert schedule_bytes(host) == after_remove
