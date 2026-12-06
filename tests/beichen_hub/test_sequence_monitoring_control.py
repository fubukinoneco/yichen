from threading import Event
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.beichen_hub import BeichenApplication, LLMCoreMaintenanceConfig
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.sequence_protocol import monitoring as m
from core.beichen_hub.sequence_protocol import monitoring_control
from core.beichen_hub.sequence_protocol.caller_access import CallerAccessFlags, CallerAccessTarget
from core.beichen_hub.sequence_protocol.external_contract import MEDIA_PLAN_ID
from core.beichen_hub.sequence_protocol.monitoring_control import (
    MonitoringRuleChange, MonitoringRules, MonitoringSnapshotRequest, native_monitoring_snapshot,
    project_dynamic_monitoring, project_monitoring,
)
from core.beichen_hub.sequence_protocol.monitoring_owner import (
    owned_monitoring_resource, protocol_monitoring_resource,
)
from core.beichen_hub.sequence_protocol.resource_projection import ResourceProjectionSnapshotConflict
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.shared.sequence_tool_groups import BEICHEN_BROWSER_GROUP, WORKBENCH_BROWSER_GROUP

from .test_sequence_monitoring_owner import eventually, factory, start, stop  # noqa: F401


def _record(monitor, resource, identity, *, harness='beichen', outcome='failed', **terminal):
    monitor.observe_resource_admission(resource=resource, version_sha256='a' * 64,
        invocation_id=identity, execution_harness=harness, origin_harness=None, version_revision=1)
    monitor.observe_resource_terminal(identity, outcome=outcome, **terminal)
    eventually(lambda: any(item.invocation_id == identity and item.revision == 1
                           for item in monitor.query(resource).snapshots))


def test_private_settings_reopen_and_real_cas(tmp_path, factory):
    path = tmp_path / 'monitor.sqlite3'
    monitor = factory(path)
    start(monitor)
    requested = MonitoringRuleChange(operation_id='a' * 32, expected_revision=0,
        rules=MonitoringRules(duration_ms_threshold=8, request_threshold=10))

    with pytest.raises(HubRuntimeError):
        monitor.change_rules(requested, authorize=lambda: False)
    assert monitor.rules().revision == 0
    accepted = monitor.change_rules(requested, authorize=lambda: True)
    assert accepted.revision == 1
    assert monitor.change_rules(requested, authorize=lambda: True) == accepted
    with pytest.raises(HubRuntimeError, match='operation changed'):
        monitor.change_rules(requested.model_copy(update={'rules': MonitoringRules()}), authorize=lambda: True)
    with pytest.raises(HubRuntimeError, match='were changed'):
        monitor.change_rules(requested.model_copy(update={'operation_id': 'b' * 32}), authorize=lambda: True)
    stop(monitor)
    assert factory(path).rules() == accepted


def test_typed_model_facts_and_composite_links_are_filtered_before_display(tmp_path, factory):
    monitor = factory(tmp_path / 'monitor.sqlite3')
    start(monitor)
    parent, child, hidden = (owned_monitoring_resource(kind, identifier) for kind, identifier in (
        ('skill', 'parent-skill'), ('mcp', 'child-mcp'), ('mcp', 'hidden-mcp')))
    request = m.RequestUsage(provider='source', request_id='physical-1', actual_total_tokens=18,
        channel_ref='canonical-channel', model_ref='synthetic-model', phase='execution')
    review = m.RequestUsage(provider='source', request_id='review-1', actual_total_tokens=999,
        phase='approval_review')
    composite = m.RequestUsage(provider='source', request_id='physical-2', actual_total_tokens=777,
        phase='execution')
    _record(monitor, parent, 'parent-real', outcome='succeeded', attribution='composite', request_coverage='partial',
            attempts=(m.AttemptFact(attempt_id='combo', outcome='succeeded', requests=(composite,)),))
    _record(monitor, child, 'child-real', link=m.MonitoringLink(parent_invocation_id='parent-real', relation='nested'),
            attribution='exclusive', request_coverage='complete',
            attempts=(m.AttemptFact(attempt_id='attempt', outcome='failed', requests=(request, review), elapsed_ms=8),),
            artifact_refs=('attachment:physical-chart',))
    _record(monitor, hidden, 'private-real', link=m.MonitoringLink(parent_invocation_id='parent-real', relation='handoff'))
    result = project_monitoring(monitor, ((child, 'Child'), (parent, 'Parent')),
        harness='beichen', status_visible=True)
    child_summary, parent_summary = result['resources']
    assert child_summary['recorded_requests'] == 1 and child_summary['review_requests'] == 1
    assert child_summary['actual_total_tokens']['known_sum'] == 18
    assert child_summary['recent_calls'][0]['artifact_refs'] == ('attachment:physical-chart',)
    assert child_summary['observed_routes'] == [dict(channel_ref='canonical-channel', model_ref='synthetic-model', request_count=1)]
    assert parent_summary['recorded_requests'] is None and parent_summary['composite_invocations'] == 1
    assert parent_summary['statistics']['versions'][0]['terminal_count'] == 0
    assert result['causal_links'] == [{'from': 'Parent', 'to': 'Child', 'relation': 'nested', 'observed_count': 1}]
    assert 'private-real' not in str(result)
    projected = project_dynamic_monitoring(monitor, ((child, 'Child'),), harness='beichen', core_admin=True)
    assert 'child-real' in projected and 'Beichen 核心管理员' in projected and 'private-real' not in projected
    projected = project_dynamic_monitoring(monitor, ((child, 'Child'),), harness='beichen')
    assert '与用户共同检查' in projected and 'Beichen 核心管理员' not in projected
    assert project_dynamic_monitoring(monitor, ((child, 'Child'),), harness='workbench') == ''
    stop(monitor)
    reopened = factory(tmp_path / 'monitor.sqlite3')
    assert reopened.query(child).snapshots[0].artifact_refs == ('attachment:physical-chart',)


def test_real_native_owner_snapshot_and_hard_workbench_disclosure(tmp_path, config_dir):
    app = BeichenApplication(project_root=tmp_path, core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False))
    for actual in (app.runtime_state, app.capability_registry, app.sequence_protocols, app.sequence_runtime, app.sequence_interfaces):
        actual.start()
    try:
        monitor = app.sequence_runtime.monitoring
        eventually(lambda: monitor.health()['status'] == 'running')
        resource = protocol_monitoring_resource(MEDIA_PLAN_ID)
        _record(monitor, resource, 'inv_' + 'd' * 32, harness='workbench')
        access = app.sequence_resources_access
        desktop = CallerAccessTarget(kind='tool_group', id=BEICHEN_BROWSER_GROUP)
        browser = CallerAccessTarget(kind='tool_group', id=WORKBENCH_BROWSER_GROUP)
        assert access.allows('beichen', desktop, 'default_injection')
        assert not access.allows('beichen', browser, 'default_injection') and access.allows('beichen', browser, 'search')
        assert access.allows('workbench', browser, 'use') and not access.allows('workbench', desktop, 'use')
        groups = native_monitoring_snapshot(app, MonitoringSnapshotRequest(harness='workbench', view='tools'))
        assert WORKBENCH_BROWSER_GROUP in str(groups) and BEICHEN_BROWSER_GROUP not in str(groups)
        with pytest.raises(HubRuntimeError, match='cannot borrow'):
            access.set_flags(operation_id=uuid4().hex, actor_id='fixture-owner', caller='native_admin', target=desktop,
                flags=CallerAccessFlags(beichen=True, workbench=True), expected_revision=0, authorize=lambda *_: True)
        settings = MonitoringSnapshotRequest(harness='workbench', view='skills')
        overview = settings.model_copy(update={'view': 'overview'})
        wb_before = native_monitoring_snapshot(app, settings)
        assert any(item['resource']['id'] == resource.id for item in wb_before['resources'])
        assert wb_before['coverage_gap'] is None and not wb_before['management']
        overview_before = native_monitoring_snapshot(app, overview)
        assert overview_before['categories'] == {'execution_failed': 1}
        assert len(overview_before['recent_alerts']) == 1 and not overview_before['resources']
        target = CallerAccessTarget(kind='skill', id=MEDIA_PLAN_ID)
        access.set_flags(operation_id=uuid4().hex, actor_id='fixture-owner', caller='native_admin', target=target,
            flags=CallerAccessFlags(beichen=False, workbench=False), expected_revision=access.visibility_revision(),
            authorize=lambda actor, _, exact: actor == 'fixture-owner' and exact == target)
        assert not access.allows('beichen', target, 'default_injection')
        assert access.allows('beichen', target, 'search') and access.allows('beichen', target, 'use')
        assert all(not access.allows('workbench', target, surface) for surface in ('search', 'use', 'modify', 'discovery'))
        wb_after = native_monitoring_snapshot(app, settings)
        assert resource.id not in str(wb_after) and not wb_after['categories']
        overview_after = native_monitoring_snapshot(app, overview)
        assert not overview_after['categories'] and not overview_after['recent_alerts']
        with pytest.raises(ResourceProjectionSnapshotConflict, match='snapshot_changed'):
            native_monitoring_snapshot(app, settings.model_copy(update={'expected': wb_before['expected']}))
        assert monitor.query(resource, execution_harness='workbench').invocation_count == 1
        beichen = native_monitoring_snapshot(app, settings.model_copy(update={'harness': 'beichen'}))
        assert any(item['target']['id'] == MEDIA_PLAN_ID and not item['flags']['beichen'] for item in beichen['management'])
        assert not beichen['categories']

        host = SimpleNamespace(application=app, _native_owner_person_id='fixture-owner',
            _native_conversation_reset_owner_id=None, yichen_bridge=object())
        replies, failures = [], []
        responder = SimpleNamespace(complete=replies.append, fail=failures.append)

        def dispatch(operation, selection):
            request = SimpleNamespace(operation='settings.sequence.monitoring.' + operation, payload={
                'owner_person_id': 'fixture-owner', 'selection': selection})
            SidecarApplicationRuntime._handle_sequence_monitoring_settings(host, request, responder, Event())

        for harness in ('beichen', 'workbench'):
            for view in ('overview', 'tools', 'mcp', 'skills'):
                dispatch('read', {'harness': harness, 'view': view, 'offset': 0, 'expected': None})
                assert (replies[-1]['harness'], replies[-1]['view']) == (harness, view)
                if harness == 'workbench':
                    assert not replies[-1]['management'] and replies[-1]['coverage_gap'] is None
        assert len(replies) == 8 and not failures

        for snapshot in (wb_before, wb_after):
            dispatch('read', settings.model_copy(update={'expected': snapshot['expected']}).model_dump(mode='json'))
        assert failures == ['beichen.sequence.monitoring_conflict']
        assert len(replies) == 9 and replies[-1]['expected'] == wb_after['expected']

        access_revision = access.visibility_revision()
        dispatch('caller_access', {'operation_id': uuid4().hex, 'expected_revision': access_revision,
            'target': desktop.model_dump(mode='json'), 'flags': {'beichen': True, 'workbench': True},
            'changed_field': 'workbench'})
        assert failures[-1] == 'beichen.sequence.monitoring_denied'
        assert len(replies) == 9 and access.visibility_revision() == access_revision

        from core.beichen_hub.contracts import AbilityProtocol
        from core.beichen_hub.sequence_protocol.repo_install import validate_native_definition_only

        identifier = 'user.alias_monitor_fixture'
        graph = AbilityProtocol.model_validate({'protocol_id': identifier, 'protocol_name': 'Alias monitor',
            'version': '1', 'description': 'Read only', 'entry_node': 'result',
            'nodes': [{'node_id': 'result', 'node_type': 'output', 'title': 'Result'}]})
        author = app.sequence_protocol_author
        manifest, candidate = author.store.save_portable_candidate(graph, materials={}, references=[], required_paths=[], requirements=[])
        author._register_candidate(candidate.name, graph, None, uuid4().hex, 'a' * 64,
            check=lambda: validate_native_definition_only(graph, manifest))
        target = CallerAccessTarget(kind='skill', id=identifier)

        def modify(subject, beichen, workbench, field=None):
            return access.set_flags(operation_id=uuid4().hex, actor_id='fixture-owner', caller='native_admin', target=subject,
                flags=CallerAccessFlags(beichen=beichen, workbench=workbench), expected_revision=access.visibility_revision(),
                changed_field=field, authorize=lambda *_: True)

        def row():
            native = native_monitoring_snapshot(app, settings.model_copy(update={'harness': 'beichen'}))
            [item] = [item for item in native['management'] if item['target']['id'] == identifier]
            assert item['target']['kind'] == 'skill'
            return item['flags']

        modify(target, True, True)
        modify(CallerAccessTarget(kind='ability', id=identifier), False, False)
        assert row() == {'beichen': False, 'workbench': False}
        modify(target, True, True, 'workbench')
        assert row() == {'beichen': False, 'workbench': True}
    finally:
        for actual in (app.sequence_interfaces, app.sequence_runtime, app.sequence_protocols, app.capability_registry, app.runtime_state):
            actual.stop()
        app.stop()


def test_monitoring_entry_denies_untrusted_renderer_scope_and_sidecar_generation():
    events = []
    host = SimpleNamespace(application=object(), _native_owner_person_id='owner', yichen_bridge=object())
    request = SimpleNamespace(operation='settings.sequence.monitoring.read', payload={
        'owner_person_id': 'different-owner', 'selection': {'harness': 'beichen'}})
    responder = SimpleNamespace(fail=events.append)
    SidecarApplicationRuntime._handle_sequence_monitoring_settings(host, request, responder, Event())
    assert events == ['beichen.sequence.monitoring_denied']
    with pytest.raises(ValueError):
        MonitoringSnapshotRequest.model_validate({'harness': 'workbench', 'offset': 4})
    with pytest.raises(ValueError):
        MonitoringSnapshotRequest.model_validate({'harness': 'beichen', 'actor_id': 'owner'})


def test_monitoring_stale_cursor_during_owner_replacement_is_unknown(monkeypatch):
    host = SimpleNamespace(application=object(), _native_owner_person_id='owner', yichen_bridge=object())

    def conflict(*_):
        host.yichen_bridge = object()
        raise ResourceProjectionSnapshotConflict('resource_projection_snapshot_changed')

    monkeypatch.setattr(monitoring_control, 'native_monitoring_snapshot', conflict)
    failures = []
    request = SimpleNamespace(operation='settings.sequence.monitoring.read', payload={
        'owner_person_id': 'owner', 'selection': {'harness': 'beichen'}})
    responder = SimpleNamespace(complete=lambda _: pytest.fail('owner no longer matches'), fail=failures.append)
    SidecarApplicationRuntime._handle_sequence_monitoring_settings(host, request, responder, Event())
    assert failures == ['beichen.sequence.monitoring_outcome_unknown']
