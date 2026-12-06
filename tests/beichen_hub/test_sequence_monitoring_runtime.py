'''Runtime hooks use real admissions; synthetic fixtures are not live-model evidence.'''
from __future__ import annotations

import json
import os
import sqlite3
from contextlib import closing, contextmanager
from dataclasses import replace
from threading import Event
from time import monotonic, sleep
from types import SimpleNamespace
from uuid import uuid4

import pytest
from jsonschema.exceptions import ValidationError

from core.beichen_hub import BeichenApplication, LLMCoreMaintenanceConfig, ToolCallItem
from core.beichen_hub.capabilities.provider import ToolExecutionContext
from core.beichen_hub.contracts import (
    ProtocolNodeType, ProtocolRuntimeResult, ProtocolRuntimeStatus,
    ToolExecutionStatus, new_execution_id,
)
from core.beichen_hub.data_chart_toolkit.service import ChartRuntime, DataChartService
from core.beichen_hub.errors import HUB_CAPABILITY_EXECUTION_UNCERTAIN, HubRuntimeError
from core.beichen_hub.sequence_protocol.data_chart_design import data_chart_protocol_provider
from core.beichen_hub.sequence_protocol.external_contract import CHART_DESIGN_ID, MEDIA_PLAN_ID, SequenceAck
from core.beichen_hub.sequence_protocol.external_owner import ExternalSequenceOwner
from core.beichen_hub.sequence_protocol.invocation_journal import (
    InMemoryProtocolInvocationJournal, ProtocolInvocationPin, SQLiteProtocolInvocationJournal,
)
from core.beichen_hub.sequence_protocol.media_reading import media_reading_protocol_provider
from core.beichen_hub.sequence_protocol.monitoring_owner import (
    SequenceProtocolMonitor, protocol_monitoring_resource,
)
from core.beichen_hub.sequence_protocol.registry import AbilityProtocolRegistry
from core.beichen_hub.sequence_protocol.runtime import ProtocolRuntime

from .test_data_chart_documents import reading
from .test_data_chart_source_retention import ChartRunner
from .test_external_sequence_owner import _lookup, _scope, _submit, _wait
from .test_sequence_owned_async import _HoldLeaf, _registered_child, graph  # noqa: F401


class _RecordingMonitor:
    '''Only records hook arguments; terminal-only IDs cannot create resources.'''

    def __init__(self, events=None):
        self.events = [] if events is None else events
        self.read_status = None
        self.started = False
        self.admissions = []
        self.terminal_calls = []
        self.facts = {}
        self.admitted = Event()
        self.terminated = Event()

    def start(self, *, read_status=None):
        self.read_status = read_status
        self.started = True
        self.events.append(('monitor.start',))

    def stop(self):
        self.started = False
        self.events.append(('monitor.stop',))

    def observe_admission(self, **fact):
        self.admissions.append(fact)
        invocation_id = fact['invocation_id']
        self.facts[invocation_id] = 'started'
        self.events.append(('monitor.admission', invocation_id))
        self.admitted.set()

    def observe_terminal(self, invocation_id, *, outcome, attempts=(), link=None):
        self.terminal_calls.append((invocation_id, outcome))
        if invocation_id in self.facts:
            self.facts[invocation_id] = outcome
        self.events.append(('monitor.terminal', invocation_id, outcome))
        self.terminated.set()

    def health(self):
        return {'status': 'healthy' if self.started else 'stopped', 'coverage_gap': False}


class _BrokenMonitor(_RecordingMonitor):
    def __init__(self, stage):
        super().__init__()
        self.stage = stage

    def _break(self, stage):
        if self.stage == stage:
            raise RuntimeError('synthetic_observer_failure')

    def start(self, *, read_status=None):
        super().start(read_status=read_status)
        self._break('start')

    def stop(self):
        super().stop()
        self._break('stop')

    def observe_admission(self, **fact):
        super().observe_admission(**fact)
        self._break('admission')

    def observe_terminal(self, invocation_id, *, outcome, attempts=(), link=None):
        super().observe_terminal(invocation_id, outcome=outcome, attempts=attempts, link=link)
        self._break('terminal')

    def health(self):
        self._break('health')
        return super().health()


class _TrackingJournal(SQLiteProtocolInvocationJournal):
    def __init__(self, path, *, events=None, fail=()):
        super().__init__(path)
        self.events = [] if events is None else events
        self.fail = set(fail)
        self.status_reads = []

    def _break(self, stage):
        if stage in self.fail:
            raise OSError('synthetic journal failure')

    def start(self):
        self._break('start')
        recovered = super().start()
        self.events.append(('journal.start',))
        return recovered

    def begin(self, pin):
        self._break('begin')
        super().begin(pin)
        self.events.append(('journal.begin', pin.invocation_id))

    def finish(self, invocation_id, *, status, output_hash=None):
        self._break('recovery' if status == 'recovery_blocked' else 'finish')
        super().finish(invocation_id, status=status, output_hash=output_hash)
        self.events.append(('journal.finish', invocation_id, status))

    def read_status(self, invocation_id):
        self.status_reads.append(invocation_id)
        self._break('read')
        return super().read_status(invocation_id)


@contextmanager
def _external(tmp_path, *, monitoring, journal=None, availability=None):
    tmp_path.mkdir(parents=True, exist_ok=True)
    node, renderer = tmp_path / 'node.exe', tmp_path / 'renderer.exe'
    node.touch()
    renderer.touch()
    runner = ChartRunner()
    chart = DataChartService(tmp_path / 'artifacts',
        runtime=ChartRuntime(node, renderer, tmp_path), runner=runner)
    chart.bind_native_materializer(
        lambda _: (_ for _ in ()).throw(AssertionError('native reply owner was used')))
    registry = AbilityProtocolRegistry(providers=(
        data_chart_protocol_provider(), media_reading_protocol_provider()))
    registry.start()
    journal = journal or _TrackingJournal(tmp_path / 'invocations.sqlite3')
    runtime = ProtocolRuntime(registry=registry, invocation_journal=journal, monitoring=monitoring)
    owner = None
    try:
        runtime.start()
        owner = ExternalSequenceOwner(runtime, chart,
            availability=availability or (lambda _protocol, _surface: True))
        yield SimpleNamespace(owner=owner, runtime=runtime, journal=journal,
            registry=registry, renderer=runner)
    finally:
        if owner is not None:
            owner.close()
        runtime.stop()
        registry.stop()


def _chart_arguments():
    return {'request': {'action': 'submit', 'session': 'monitor_fixture',
        'registrations': [{'id': 'example', 'data': reading()['data']}]}}


def _wait_for_monitor(monitor, *states):
    deadline = monotonic() + 5
    while monotonic() < deadline:
        if monitor.health()['status'] in states:
            return
        sleep(0.01)
    pytest.fail(f'monitor did not reach {states}')


def test_application_installs_optional_monitor_only_under_bound_data_root(tmp_path, config_dir):
    app = BeichenApplication(project_root=tmp_path, core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False))
    monitor = app.sequence_runtime.monitoring
    assert isinstance(monitor, SequenceProtocolMonitor)
    root = tmp_path / 'runtime_state' / 'beichen_hub'
    path = root / 'sequence_protocol_monitoring.sqlite3'
    try:
        assert not path.exists()
        # Exercise the real components responsible for the two owners without
        # unrelated model channels, scheduler, adapters or a native bridge.
        app.sequence_protocols.start()
        app.sequence_runtime.start()
        _wait_for_monitor(monitor, 'running')
        assert path.is_file()
        assert (root / 'sequence_protocol_invocations.sqlite3').is_file()
        assert not path.samefile(root / 'sequence_protocol_invocations.sqlite3')
        assert app.sequence_runtime.health()['monitoring']['coverage_gap'] is False
    finally:
        app.sequence_runtime.stop()
        _wait_for_monitor(monitor, 'stopped')
        app.sequence_protocols.stop()
        app.stop()


def test_composed_observer_persists_real_export_and_does_not_fabricate_provider_usage(tmp_path):
    monitor = SequenceProtocolMonitor(tmp_path / 'monitor.sqlite3')
    resource = protocol_monitoring_resource(MEDIA_PLAN_ID)
    with _external(tmp_path, monitoring=monitor) as bundle:
        request = _submit(bundle.owner, _scope(), MEDIA_PLAN_ID, {'purpose': 'audio_brief'})
        bundle.owner.submit(request)
        assert _wait(bundle.owner, request)['state'] == 'completed'
        assert bundle.owner.submit(request)['state'] == 'completed'
        assert bundle.owner.lookup(_lookup(request))['state'] == 'completed'
        pin = bundle.registry.pin(bundle.registry.get(MEDIA_PLAN_ID))
    _wait_for_monitor(monitor, 'stopped')
    # Reopen proves that the real owner emitted durable facts, not just callbacks.
    reopened = SequenceProtocolMonitor(tmp_path / 'monitor.sqlite3')
    view = reopened.query(resource, execution_harness='beichen')
    fact, = view.snapshots
    assert fact.invocation_id == 'inv_' + request.call_id
    assert fact.version == pin.definition_hash
    assert (fact.outcome, fact.execution_harness, fact.origin_harness) == (
        'succeeded', 'beichen', 'workbench',
    )
    assert reopened.query(resource, execution_harness='workbench').invocation_count == 0
    assert view.usage.invocations_without_requests == 1
    assert view.usage.actual_total_tokens.known_sum is None
    assert not monitor.health()['coverage_gap']


def test_recovery_reads_only_real_journal_and_fails_open_for_the_graph(tmp_path):
    path = tmp_path / 'monitor.sqlite3'
    resource = protocol_monitoring_resource(MEDIA_PLAN_ID)
    monitor = SequenceProtocolMonitor(path)

    class DropTerminal:
        def __getattr__(self, name):
            return getattr(monitor, name)

        def observe_terminal(self, *_args, **_options):
            raise OSError('diagnostic terminal write was unavailable')

    with _external(tmp_path, monitoring=DropTerminal()) as bundle:
        request = _submit(bundle.owner, _scope(), MEDIA_PLAN_ID, {'purpose': 'audio_brief'})
        bundle.owner.submit(request)
        assert _wait(bundle.owner, request)['state'] == 'completed'
        assert bundle.runtime.health()['monitoring']['coverage_gap'] is True
    _wait_for_monitor(monitor, 'stopped')
    (pending,) = monitor.query(resource).snapshots
    assert (pending.revision, pending.outcome) == (0, 'unknown')

    reopened = SequenceProtocolMonitor(path)
    journal = _TrackingJournal(tmp_path / 'invocations.sqlite3', fail=('read',))
    with _external(tmp_path, monitoring=reopened, journal=journal) as bundle:
        _wait_for_monitor(reopened, 'running')
        assert journal.status_reads == ['inv_' + request.call_id]
        assert bundle.runtime.health()['monitoring']['coverage_gap'] is True
        assert bundle.runtime.health()['status'] == 'healthy'
    _wait_for_monitor(reopened, 'stopped')
    assert reopened.query(resource).snapshots == (pending,)

    recovered = SequenceProtocolMonitor(path)
    with _external(tmp_path, monitoring=recovered) as bundle:
        _wait_for_monitor(recovered, 'running')
        assert bundle.journal.status_reads == ['inv_' + request.call_id]
        (terminal,) = recovered.query(resource).snapshots
        assert (terminal.invocation_first_seen, terminal.revision, terminal.outcome) == (
            pending.invocation_first_seen, 1, 'succeeded',
        )
    _wait_for_monitor(recovered, 'stopped')


def test_corrupt_real_monitor_reports_gap_without_rejecting_export(tmp_path):
    path = tmp_path / 'monitor.sqlite3'
    path.write_bytes(b'not a monitoring database')
    monitor = SequenceProtocolMonitor(path)
    with _external(tmp_path, monitoring=monitor) as bundle:
        _wait_for_monitor(monitor, 'unavailable')
        request = _submit(bundle.owner, _scope(), MEDIA_PLAN_ID, {'purpose': 'audio_brief'})
        bundle.owner.submit(request)
        assert _wait(bundle.owner, request)['state'] == 'completed'
        assert bundle.journal.read_status('inv_' + request.call_id) == 'completed'
        health = bundle.runtime.health()
        assert health['status'] == 'healthy'
        assert health['monitoring']['coverage_gap'] is True
    _wait_for_monitor(monitor, 'stopped')
    assert path.read_bytes() == b'not a monitoring database'


def test_locked_monitor_sidecar_does_not_delay_original_business_terminal(tmp_path):
    path = tmp_path / 'monitor.sqlite3'
    monitor = SequenceProtocolMonitor(path)
    with _external(tmp_path, monitoring=monitor) as bundle:
        _wait_for_monitor(monitor, 'running')
        with closing(sqlite3.connect(path, isolation_level=None)) as blocker:
            blocker.execute('BEGIN IMMEDIATE')
            request = _submit(bundle.owner, _scope(), MEDIA_PLAN_ID, {'purpose': 'audio_brief'})
            bundle.owner.submit(request)
            assert _wait(bundle.owner, request)['state'] == 'completed'
            assert bundle.journal.read_status('inv_' + request.call_id) == 'completed'
            deadline = monotonic() + 2
            while not monitor.health()['coverage_gap'] and monotonic() < deadline:
                sleep(0.01)
            assert bundle.runtime.health()['monitoring']['coverage_gap'] is True
            blocker.rollback()
    _wait_for_monitor(monitor, 'stopped')


def _attach(runtime, monitor):
    runtime.stop()
    runtime.monitoring = monitor
    runtime.start()


def _call_result(graph, arguments):
    context = graph.context()
    return graph.executor.execute_ordered([
        ToolCallItem(tool_name='beichen_sequence_run_protocol', arguments=arguments,
            provider_call_id='synthetic-monitor:' + uuid4().hex),
    ], catalog=context.catalog_snapshot, context=context).results[0]


def test_construction_does_not_create_optional_or_original_database(tmp_path):
    path = tmp_path / 'optional' / 'monitor.sqlite3'
    monitor = SequenceProtocolMonitor(path)
    journal = SQLiteProtocolInvocationJournal(tmp_path / 'original' / 'journal.sqlite3')
    runtime = ProtocolRuntime(registry=AbilityProtocolRegistry(
        providers=(media_reading_protocol_provider(),)), invocation_journal=journal, monitoring=monitor)
    assert runtime.monitoring is monitor
    assert not path.parent.exists()
    assert not journal.path.parent.exists()


@pytest.mark.parametrize('windows_verbatim', [
    False,
    pytest.param(True, marks=pytest.mark.skipif(os.name != 'nt', reason='Native Windows drive namespace')),
])
def test_status_read_is_read_only_and_independent_of_existing_connection_helper(tmp_path, monkeypatch, windows_verbatim):
    plain = tmp_path / 'journal # % \u6d4b\u8bd5.sqlite3'

    def spelling(path):
        return type(path)('\\\\?\\' + str(path)) if windows_verbatim else path

    journal = SQLiteProtocolInvocationJournal(spelling(plain))
    journal.start()
    journal.begin(ProtocolInvocationPin(invocation_id='synthetic_invocation',
        protocol_id=MEDIA_PLAN_ID, protocol_version='1', caller_binding={}))
    assert journal.read_status('synthetic_invocation') == 'running'
    journal.finish('synthetic_invocation', status='completed')

    def forbidden():
        raise AssertionError('status reader used the mutable connection helper')

    before = (plain.stat().st_mtime_ns, plain.read_bytes())
    monkeypatch.setattr(journal, '_connect', forbidden)
    assert journal.read_status('synthetic_invocation') == 'completed'
    assert journal.read_status('absent') is None
    assert (plain.stat().st_mtime_ns, plain.read_bytes()) == before
    missing = SQLiteProtocolInvocationJournal(spelling(tmp_path / 'absent' / 'journal.sqlite3'))
    with pytest.raises(sqlite3.OperationalError):
        missing.read_status('absent')
    assert not missing.path.parent.exists()


def test_optional_start_reader_faults_and_disabled_health_are_isolated(tmp_path):
    registry = AbilityProtocolRegistry(providers=(media_reading_protocol_provider(),))
    registry.start()
    runtimes = []
    try:
        journal = _TrackingJournal(tmp_path / 'disabled.sqlite3')
        runtime = ProtocolRuntime(registry=registry, invocation_journal=journal)
        runtimes.append(runtime)
        runtime.start()
        runtime.run(MEDIA_PLAN_ID, {'purpose': 'audio_brief'})
        assert set(runtime.health()) == {
            'status', 'run_count', 'last_error', 'trusted_scripts', 'invocation_journal'}
        assert journal.status_reads == []

        events = []
        monitor = _RecordingMonitor(events)
        journal = _TrackingJournal(tmp_path / 'enabled.sqlite3', events=events, fail=('read',))
        runtime = ProtocolRuntime(registry=registry, invocation_journal=journal, monitoring=monitor)
        runtimes.append(runtime)
        runtime.start()
        assert events[:2] == [('journal.start',), ('monitor.start',)]
        assert journal.status_reads == []
        assert monitor.read_status is not None
        with pytest.raises(OSError):
            monitor.read_status('synthetic_missing')
        health = runtime.health()
        assert health['status'] == 'healthy' and health['last_error'] is None
        assert health['monitoring']['coverage_gap'] is False  # Health belongs to the writer.

        monitor = _RecordingMonitor()
        runtime = ProtocolRuntime(registry=registry, monitoring=monitor,
            invocation_journal=_TrackingJournal(tmp_path / 'failed.sqlite3', fail=('start',)))
        runtimes.append(runtime)
        with pytest.raises(OSError):
            runtime.start()
        assert ('monitor.start',) not in monitor.events

        monitor = _RecordingMonitor()
        runtime = ProtocolRuntime(registry=registry, monitoring=monitor,
            invocation_journal=InMemoryProtocolInvocationJournal())
        runtimes.append(runtime)
        runtime.start()
        assert monitor.read_status is None
    finally:
        for runtime in runtimes:
            runtime.stop()
        registry.stop()


def test_real_workbench_admission_uses_beichen_executor_and_replays_do_not_count(tmp_path):
    events = []
    monitor = _RecordingMonitor(events)
    journal = _TrackingJournal(tmp_path / 'invocations.sqlite3', events=events)
    with _external(tmp_path, monitoring=monitor, journal=journal) as bundle:
        bundle.renderer.images = ['example']
        request = _submit(bundle.owner, _scope(), CHART_DESIGN_ID, _chart_arguments())
        assert bundle.owner.submit(request)['state'] == 'accepted'
        result = _wait(bundle.owner, request)
        assert result['state'] == 'completed'
        assert monitor.terminated.wait(3)
        invocation_id = 'inv_' + request.call_id
        assert len(monitor.admissions) == 1
        fact = monitor.admissions[0]
        assert fact == {'pin': bundle.registry.pin(bundle.registry.get(CHART_DESIGN_ID)),
            'invocation_id': invocation_id, 'execution_harness': 'beichen', 'origin_harness': 'workbench'}
        assert journal.read_status(invocation_id) == 'completed'
        assert events.index(('journal.begin', invocation_id)) < events.index(('monitor.admission', invocation_id))
        assert events.index(('journal.finish', invocation_id, 'completed')) < events.index(
            ('monitor.terminal', invocation_id, 'succeeded'))
        for _ in range(3):
            assert bundle.owner.submit(request)['state'] == 'completed'
            assert bundle.owner.lookup(_lookup(request))['state'] == 'completed'
        ack = SequenceAck.model_validate(_lookup(request).model_dump() | {
            'artifacts': [item['artifact_ref'] for item in result['attachments']]})
        assert bundle.owner.acknowledge(ack) == {'state': 'acknowledged'}
        assert bundle.owner.acknowledge(ack) == {'state': 'acknowledged'}
        assert len(bundle.renderer.calls) == 1
        assert len(monitor.admissions) == 1
        assert monitor.terminal_calls == [(invocation_id, 'succeeded')]
        assert bundle.runtime.health()['monitoring']['coverage']['provider_usage'] == 'unobserved'


def test_native_executor_proof_not_binding_strings_controls_registered_coverage(graph, monkeypatch):
    runtime = graph.sequence
    monitor = _RecordingMonitor()
    _attach(runtime, monitor)
    binding = _registered_child(graph)
    assert monitor.admissions == []  # Disclosure/authoring did not execute a graph.
    captured = []
    original = runtime._run_protocol

    def capture(protocol, **options):
        captured.append(options['owner_context'])
        return original(protocol, **options)

    monkeypatch.setattr(runtime, '_run_protocol', capture)
    actual = graph.call('beichen_sequence_run_protocol', {
        'protocol_id': binding['ref_id'], 'input': {'value': 4}})
    invocation_id = actual.output['protocol_invocation_id']
    parent = captured[0]
    assert isinstance(parent, ToolExecutionContext)
    assert parent.current_execution_id == actual.execution_id
    assert parent.current_execution_request.execution_id == parent.current_execution_id
    assert graph.left.values == [4]
    assert monitor.facts == {invocation_id: 'succeeded'}
    assert monitor.admissions[0]['origin_harness'] == 'beichen'
    assert monitor.admissions[0]['execution_harness'] == 'beichen'
    protocol = graph.protocols.get(binding['ref_id'])
    assert monitor.admissions[0]['pin'] == graph.protocols.pin(protocol)

    # Hook-only exclusion checks: even a completed, journaled compatibility
    # execution cannot gain provenance from arguments or a duck-typed context.
    terminal = ProtocolRuntimeResult(protocol_id=protocol.protocol_id,
        protocol_name=protocol.protocol_name, status=ProtocolRuntimeStatus.COMPLETED,
        reason_code='protocol_completed', message='Synthetic exclusion-only terminal.',
        steps=[], guard_state=runtime.guard.initial_state(), completed_node_id='done', output={})
    monkeypatch.setattr(runtime, '_run_protocol', lambda *args, **kwargs: terminal)
    with pytest.raises(ValidationError):
        runtime.run(protocol.protocol_id, {}, owner_context=parent)
    spoof = {'kind': 'capability_execution', 'origin_harness': 'workbench'}
    contexts = [None,
        SimpleNamespace(current_execution_id=parent.current_execution_id,
            current_execution_request=parent.current_execution_request),
        replace(parent, current_execution_id=None),
        replace(parent, current_execution_request=None),
        replace(parent, current_execution_request=SimpleNamespace(execution_id=parent.current_execution_id)),
        replace(parent, current_execution_id=new_execution_id())]
    for index, context in enumerate(contexts):
        result = runtime.run(protocol.protocol_id, {'value': 7}, owner_context=context,
            caller_binding=spoof, protocol_invocation_id=f'synthetic_untrusted_{index}')
        assert result.status == ProtocolRuntimeStatus.COMPLETED
    inline = protocol.model_copy(update={'metadata': {
        **protocol.metadata, 'managed_tool_binding_hash': 'a' * 64}})
    runtime.run_owned(inline, {'value': 7}, owner_context=parent, owner_binding_hash='a' * 64)
    assert len(monitor.admissions) == 1
    assert monitor.facts == {invocation_id: 'succeeded'}


@pytest.mark.parametrize('stage', ['start', 'admission', 'terminal', 'health', 'stop'])
def test_monitor_faults_preserve_real_effect_response_and_original_health(tmp_path, stage, monkeypatch):
    monitor = _BrokenMonitor(stage)
    with _external(tmp_path, monitoring=monitor) as bundle:
        bundle.renderer.images = ['example']
        request = _submit(bundle.owner, _scope(), CHART_DESIGN_ID, _chart_arguments())
        assert bundle.owner.submit(request)['state'] == 'accepted'
        assert _wait(bundle.owner, request)['state'] == 'completed'
        assert len(bundle.renderer.calls) == 1
        assert bundle.journal.read_status('inv_' + request.call_id) == 'completed'
        if stage == 'stop':
            bundle.runtime.stop()
        health = bundle.runtime.health()
        assert health['status'] == ('stopped' if stage == 'stop' else 'healthy')
        assert health['last_error'] is None and health['run_count'] == 1
        assert health['monitoring']['coverage_gap'] is True
        monkeypatch.setattr(monitor, 'health', lambda: {'status': 'healthy', 'coverage_gap': False,
            'last_error': 'synthetic_observer_failure', 'invocation_id': request.call_id, 'trace_count': 99})
        nested = bundle.runtime.health()['monitoring']
        assert nested['coverage_gap'] is True  # A later healthy report cannot clear a thrown hook.
        encoded = json.dumps(nested)
        assert request.call_id not in encoded
        assert 'synthetic_observer_failure' not in encoded and 'trace_count' not in encoded


def test_revocation_at_real_external_consume_blocks_effects_and_observation(tmp_path, monkeypatch):
    allowed, returned = [True], Event()
    monitor = _BrokenMonitor('start')
    with _external(tmp_path, monitoring=monitor,
            availability=lambda _protocol, _surface: allowed[0]) as bundle:
        original = bundle.runtime.run_external

        def revoke(admission):
            allowed[0] = False
            try:
                return original(admission)
            finally:
                returned.set()

        monkeypatch.setattr(bundle.runtime, 'run_external', revoke)
        request = _submit(bundle.owner, _scope(), CHART_DESIGN_ID, _chart_arguments())
        bundle.owner.submit(request)
        assert returned.wait(3)
        assert bundle.journal.read_status('inv_' + request.call_id) is None
        assert bundle.renderer.calls == []
        assert monitor.admissions == [] and monitor.facts == {}
        assert bundle.runtime.health()['monitoring']['coverage_gap'] is True


@pytest.mark.parametrize(('status', 'reason', 'expected'), [
    (ProtocolRuntimeStatus.COMPLETED, 'protocol_completed', 'succeeded'),
    (ProtocolRuntimeStatus.FAILED, 'synthetic_failure', 'failed'),
    (ProtocolRuntimeStatus.CANCELLED_PARTIAL, 'protocol_cancelled_partial', 'cancelled'),
    (ProtocolRuntimeStatus.BLOCKED, 'protocol_cancelled_before_execution', 'cancelled'),
    (ProtocolRuntimeStatus.BLOCKED, 'synthetic_authorization_text', 'unknown'),
    (ProtocolRuntimeStatus.BLOCKED, 'protocol_cancelled_before_execution_extra', 'unknown'),
    (ProtocolRuntimeStatus.UNCERTAIN, 'protocol_cancelled_effect_unknown', 'unknown'),
])
def test_terminal_mapping_uses_runtime_status_not_free_text(tmp_path, monkeypatch, status, reason, expected):
    monitor = _RecordingMonitor()
    with _external(tmp_path, monitoring=monitor) as bundle:
        # Real, effect-free unbound execution supplies a valid result fixture;
        # only the following status-mapping exercise replaces graph execution.
        template = bundle.runtime.run(MEDIA_PLAN_ID, {'purpose': 'audio_brief'})
        assert monitor.admissions == []
        terminal = template.model_copy(update={'status': status, 'reason_code': reason,
            'message': 'Synthetic text: denied, unauthorized, cancelled.'})
        monkeypatch.setattr(bundle.runtime, '_run_protocol', lambda *args, **kwargs: terminal)
        request = _submit(bundle.owner, _scope(), MEDIA_PLAN_ID, {'purpose': 'audio_brief'})
        bundle.owner.submit(request)
        _wait(bundle.owner, request)
        assert monitor.terminated.wait(3)
        invocation_id = 'inv_' + request.call_id
        assert bundle.journal.read_status(invocation_id) == status.value
        assert monitor.terminal_calls == [(invocation_id, expected)]


@pytest.mark.parametrize(('fail', 'effects', 'outcome'), [
    (('begin',), 0, None),
    (('finish',), 1, 'unknown'),
    (('finish', 'recovery'), 1, None),
])
def test_original_journal_failures_still_fail_business_and_never_report_success(
        tmp_path, monkeypatch, fail, effects, outcome):
    monitor = _RecordingMonitor()
    journal = _TrackingJournal(tmp_path / 'invocations.sqlite3', fail=fail)
    errors = []
    with _external(tmp_path, monitoring=monitor, journal=journal) as bundle:
        bundle.renderer.images = ['example']
        original = bundle.runtime.run_external

        def capture_error(admission):
            try:
                return original(admission)
            except Exception as error:
                errors.append(error)
                raise

        monkeypatch.setattr(bundle.runtime, 'run_external', capture_error)
        request = _submit(bundle.owner, _scope(), CHART_DESIGN_ID, _chart_arguments())
        bundle.owner.submit(request)
        assert _wait(bundle.owner, request)['state'] != 'completed'
        invocation_id = 'inv_' + request.call_id
        assert len(bundle.renderer.calls) == effects
        assert len(errors) == 1
        if 'begin' in fail:
            assert isinstance(errors[0], OSError)
            assert monitor.admissions == []
            assert journal.read_status(invocation_id) is None
        else:
            assert isinstance(errors[0], HubRuntimeError)
            assert errors[0].code == HUB_CAPABILITY_EXECUTION_UNCERTAIN
            assert len(monitor.admissions) == 1
        assert monitor.terminal_calls == ([] if outcome is None else [(invocation_id, outcome)])
        if outcome is not None:
            assert journal.read_status(invocation_id) == 'recovery_blocked'


def test_cancellation_after_admission_keeps_original_receipt_when_terminal_observer_throws(tmp_path, monkeypatch):
    monitor = _BrokenMonitor('terminal')
    with _external(tmp_path, monitoring=monitor) as bundle:
        request = _submit(bundle.owner, _scope(), MEDIA_PLAN_ID, {'purpose': 'audio_brief'})
        original = bundle.runtime._run_protocol

        def cancel_before_graph(protocol, **options):
            bundle.owner.lookup(_lookup(request), cancel=True)
            return original(protocol, **options)

        monkeypatch.setattr(bundle.runtime, '_run_protocol', cancel_before_graph)
        bundle.owner.submit(request)
        assert monitor.terminated.wait(3)
        result = _wait(bundle.owner, request)
        invocation_id = 'inv_' + request.call_id
        assert result['state'] == 'failed' and result['code'] == 'protocol_cancelled_before_execution'
        assert bundle.journal.read_status(invocation_id) == 'blocked'
        assert monitor.terminal_calls == [(invocation_id, 'cancelled')]
        assert bundle.renderer.calls == []
        health = bundle.runtime.health()
        assert health['status'] == 'healthy' and health['last_error'] is None
        assert health['monitoring']['coverage_gap'] is True


@pytest.mark.parametrize('initially_observed', [True, False])
@pytest.mark.parametrize('resume_raises', [True, False])
def test_trusted_resume_is_terminal_only_on_unchanged_real_checkpoint(
        graph, monkeypatch, initially_observed, resume_raises):
    runtime = graph.sequence
    monitor = _RecordingMonitor()
    runtime.stop()
    held = _HoldLeaf(runtime.node_dispatcher._owner_ports[ProtocolNodeType.TOOL])
    runtime.install_node_owner_port(ProtocolNodeType.TOOL, held)
    runtime.monitoring = monitor if initially_observed else None
    runtime.start()
    binding = _registered_child(graph)
    seen = []
    original = runtime._run_protocol

    def capture(protocol, **options):
        seen.append(options)
        return original(protocol, **options)

    monkeypatch.setattr(runtime, '_run_protocol', capture)
    first = graph.call('beichen_sequence_run_protocol', {
        'protocol_id': binding['ref_id'], 'input': {'value': 1}})
    invocation_id = seen[0]['protocol_invocation_id']
    journal = runtime.invocation_journal
    assert journal.read_status(invocation_id) == 'awaiting_child'
    checkpoint = journal.checkpoint(invocation_id)
    assert checkpoint['parent_operation_id'] == first.execution_id
    assert held.admissions == 1 and graph.left.values == []
    assert monitor.terminal_calls == []
    _attach(runtime, monitor)
    assert journal.checkpoint(invocation_id) == checkpoint

    if resume_raises:
        def fail_resume(protocol, **options):
            seen.append(options)
            assert options['checkpoint'] == checkpoint
            raise OSError('synthetic resumed graph failure')

        monkeypatch.setattr(runtime, '_run_protocol', fail_resume)
    resumed = _call_result(graph, {'protocol_id': binding['ref_id'],
        'resume_invocation_id': invocation_id})
    owner = seen[-1]['owner_context']
    assert isinstance(owner, ToolExecutionContext)
    assert owner.current_execution_request.execution_id == owner.current_execution_id
    assert journal.continuation_proof(invocation_id) == checkpoint
    assert held.admissions == 1
    if resume_raises:
        assert resumed.status != ToolExecutionStatus.SUCCEEDED
        assert journal.read_status(invocation_id) == 'recovery_blocked'
        assert graph.left.values == []
        expected = 'unknown'
    else:
        assert resumed.status == ToolExecutionStatus.SUCCEEDED
        assert journal.read_status(invocation_id) == 'completed'
        assert graph.left.values == [1]
        expected = 'succeeded'
    assert len(monitor.admissions) == int(initially_observed)
    # A newly enabled monitor gets no admission/resource from a resume, even
    # through the exception/recovery path. Unknown terminal IDs are not facts.
    assert monitor.facts == ({invocation_id: expected} if initially_observed else {})


def test_original_sqlite_uniqueness_remains_authoritative_across_restart(tmp_path):
    first_monitor = _RecordingMonitor()
    with _external(tmp_path, monitoring=first_monitor) as bundle:
        first = _submit(bundle.owner, _scope(), MEDIA_PLAN_ID, {'purpose': 'audio_brief'})
        bundle.owner.submit(first)
        assert _wait(bundle.owner, first)['state'] == 'completed'
        assert first_monitor.terminated.wait(3)
    second_monitor = _RecordingMonitor()
    with _external(tmp_path, monitoring=second_monitor) as bundle:
        replay = _submit(bundle.owner, _scope(), MEDIA_PLAN_ID, {'purpose': 'audio_brief'})
        replay = replay.model_copy(update={'call_id': first.call_id})
        bundle.owner.submit(replay)
        assert _wait(bundle.owner, replay)['state'] != 'completed'
        assert bundle.journal.read_status('inv_' + first.call_id) == 'completed'
        assert bundle.runtime.health()['run_count'] == 0
        assert second_monitor.admissions == [] and second_monitor.facts == {}
