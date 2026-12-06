"""Resource contracts plus real accepted-MCP lifecycle coverage.

Protocol serialization uses an explicit summary double rather than guessing an
AbilityProtocolSummary constructor. The owned-Skill source-filtering test stubs
the material loader/row boundary, not the shared visibility source collector.
"""
from __future__ import annotations

from copy import deepcopy
import json
import sqlite3
from types import SimpleNamespace

import pytest

import core.beichen_hub.sequence_protocol.four_view_projection as four_module
from core.beichen_hub.capabilities.tool_package_contracts import ToolBindingKind
from core.beichen_hub.contracts import (
    AbilityProtocolCatalogSnapshot, CapabilityCatalogSnapshot, CapabilityDefinition,
    ControlMode, ProtocolInterfaceCard, ProtocolInterfaceCatalogSnapshot,
    ProtocolInterfaceKind, ToolExecutionStatus, canonical_json_hash,
)
from core.beichen_hub.sequence_protocol.four_view_projection import (
    FourViewCallerAccess, FourViewVisibility, SequenceFourViewProjection,
)
from core.beichen_hub.sequence_protocol.resource_projection import (
    ResourceIdentity, SequenceResourceProjection,
)
from .test_managed_mcp_runtime import make_owner, make_package
from .test_tool_package_lifecycle import owned_runtime  # noqa: F401


class _Summary:
    """Only the original serializer contract is relevant to this adapter."""

    def __init__(self, payload):
        self.data = deepcopy(payload)

    def model_dump(self, *, mode):
        assert mode == 'json'
        return deepcopy(self.data)


def _payload(ref_id='shared.ref', version='1'):
    return {
        'protocol_id': ref_id, 'version': version, 'display_name': 'Collision',
        'protocol_hash': canonical_json_hash({'id': ref_id, 'version': version}),
        'execution_refs': [
            {'candidate_id': 'tool_' + 'a' * 64, 'binding_hash': 'b' * 64,
             'version': 'original-pin', 'ref_id': 'original.runtime.target'},
        ],
    }


def _protocol_identity(summary):
    # Explicit test-host adapter; production does not assume these field names.
    return ResourceIdentity('protocol', summary.data['protocol_id'], summary.data['version'])


def _protocols(*summaries, generation=1):
    if not summaries:
        return AbilityProtocolCatalogSnapshot.create(generation=generation, protocols=[], groups=[])
    return SimpleNamespace(
        protocols=list(summaries), generation=generation,
        catalog_hash=canonical_json_hash([item.model_dump(mode='json') for item in summaries]),
    )


def _tool(capability_id, description='Original tool'):
    return CapabilityDefinition(
        capability_id=capability_id, llm_name=capability_id.replace('.', '_'),
        description=description,
    )


def _capabilities(items=(), *, generation=1):
    return CapabilityCatalogSnapshot.create(
        generation=generation, work_mode_id=1, control_mode=ControlMode.WORKSPACE,
        capabilities=list(items), packages=[], provider_capability_ids=[],
    )


def _card(ref_id, *, version='1', description='Instruction text', metadata=None):
    return ProtocolInterfaceCard(
        kind=ProtocolInterfaceKind.SKILL, ref_id=ref_id, display_name='Collision',
        version=version, description=description, metadata={} if metadata is None else metadata,
    )


def _interfaces(*cards, generation=1):
    return ProtocolInterfaceCatalogSnapshot.create(generation=generation, interfaces=list(cards))


def _visibility(*, capability=lambda _: False, ability=lambda _: False,
                owned=lambda _: False, instruction=lambda _: False):
    return FourViewVisibility(
        capability_definition=capability, ability_protocol=ability,
        owned_definition=owned, instruction_card=instruction,
    )


def _snapshot(projection, capabilities, *, protocols=None, interfaces=None,
              policy=None, groups=None, **query):
    return projection.snapshot(
        capability_catalog=capabilities,
        protocol_catalog=_protocols() if protocols is None else protocols,
        interface_catalog=_interfaces() if interfaces is None else interfaces,
        trusted_visibility=_visibility() if policy is None else policy,
        tool_group_membership={} if groups is None else groups,
        **query,
    )


def _unexpected(*args, **kwargs):
    pytest.fail('Denied or non-material resources must not be resolved/observed')


def _json(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True)


def _heads(author):
    return tuple(author._read(
        'SELECT package_id, candidate_id, version, revision, withdrawn, accepted_definition_json '
        'FROM heads ORDER BY package_id'
    ))


def _registered_mcp(runtime, tmp_path):
    owner, client = make_owner(tmp_path)
    runtime.author.binding_resolver.mcp_owner = owner
    definition, _, files = make_package(tmp_path, owner)
    manifest, _ = runtime.author.store.save_tool_candidate(
        definition,
        materials={key: value for key, value in files.items() if key.startswith('materials/')},
    )
    result = runtime.public('register', {'candidate_id': 'tool_' + manifest.manifest_hash})
    assert result.status == ToolExecutionStatus.SUCCEEDED, (result.error_code, result.error_message)
    runtime.describe(definition.package_id)
    context = runtime.fresh()
    registration = next(
        item for item in runtime.author.load()
        if item.definition.capability_id == definition.package_id
    )
    return SimpleNamespace(
        definition=definition, manifest=manifest, registration=registration,
        context=context, client=client,
    )


def test_visibility_is_mandatory_and_queries_validate_before_observation():
    projection = SequenceResourceProjection(SimpleNamespace(load=_unexpected))
    capabilities = _capabilities()
    arguments = {
        'capability_catalog': capabilities, 'protocol_catalog': _protocols(),
        'interface_catalog': _interfaces(), 'tool_group_membership': {},
    }
    with pytest.raises(TypeError):
        projection.snapshot(**arguments)
    for visibility in (None, object()):
        with pytest.raises(TypeError, match='requires_host_visibility'):
            projection.snapshot(**arguments, trusted_visibility=visibility)
    for query in (
        {'view': 'abilities'}, {'offset': True}, {'offset': -1},
        {'limit': False}, {'limit': 0}, {'limit': 101},
    ):
        with pytest.raises(ValueError, match='resource_queries'):
            _snapshot(projection, capabilities, **query)
    with pytest.raises(TypeError, match='caller_access'):
        _snapshot(projection, capabilities, caller_access=object())
    with pytest.raises(ValueError, match='context_must_match'):
        _snapshot(
            projection, capabilities,
            context=SimpleNamespace(catalog_snapshot=_capabilities(generation=2)),
        )


def test_only_exact_true_discloses_and_observation_errors_deny():
    projection = SequenceResourceProjection(SimpleNamespace(load=lambda: ()))
    capabilities = _capabilities([_tool('hidden.tool')])
    protocols = _protocols(_Summary(_payload('hidden.protocol')))
    interfaces = _interfaces(_card('hidden.card'))

    def broken():
        raise sqlite3.OperationalError('nonpublic diagnostic')

    for result in (None, False, 1, 'true', broken):
        def decision(_item, result=result):
            return result() if callable(result) else result

        page = _snapshot(
            projection, capabilities, protocols=protocols, interfaces=interfaces,
            policy=_visibility(capability=decision, ability=decision,
                               owned=decision, instruction=decision),
            protocol_identity=_unexpected, caller_access=_unexpected,
            skill_graphs={ResourceIdentity('protocol', 'hidden.protocol', '1'): object()},
        )
        assert page['summary']['counts'] == {'groups': 0, 'tools': 0, 'mcp': 0, 'skills': 0}
        assert page['summary']['resource_count'] == 0
        assert all(not rows for rows in page['views'].values())
        assert 'nonpublic diagnostic' not in _json(page)


def test_hidden_catalog_mapping_and_graph_changes_do_not_leak_into_counts_or_hash():
    projection = SequenceResourceProjection(SimpleNamespace(load=lambda: ()))
    left, right = _tool('test.a_visible'), _tool('test.z_visible')
    denied = _tool('test.hidden', 'Hidden original')
    capabilities_a = _capabilities([right, denied, left], generation=4)
    capabilities_b = _capabilities([
        left, right, denied.model_copy(update={'description': 'Hidden changed'}),
        _tool('other.hidden'),
    ], generation=44)
    card = _card('visible.card')
    interfaces_a = _interfaces(card, _card('hidden.card'), generation=5)
    interfaces_b = _interfaces(
        card, _card('hidden.card', description='Hidden changed'), _card('another.hidden'),
        generation=55,
    )
    protocols_a = _protocols(_Summary(_payload('hidden.protocol')), generation=6)
    changed = _payload('hidden.protocol')
    changed['execution_refs'] = [{'ref_id': 'different.hidden.target'}]
    protocols_b = _protocols(_Summary(changed), _Summary(_payload('another.hidden')), generation=66)
    policy = _visibility(
        capability=lambda item: item.capability_id in {left.capability_id, right.capability_id},
        instruction=lambda item: item.ref_id == card.ref_id,
    )
    groups = {left.capability_id: 'directory.group.19', right.capability_id: 'directory.group.19'}
    first = _snapshot(
        projection, capabilities_a, protocols=protocols_a, interfaces=interfaces_a,
        policy=policy, groups={**groups, denied.capability_id: object()},
        skill_graphs={ResourceIdentity('protocol', 'hidden.protocol', '1'): object()},
    )
    second = _snapshot(
        projection, capabilities_b, protocols=protocols_b, interfaces=interfaces_b,
        policy=policy, groups={**groups, denied.capability_id: '', 'other.hidden': None},
        skill_graphs={ResourceIdentity('protocol', 'hidden.protocol', '1'): {'changed': True}},
    )
    assert first == second
    assert first['summary']['counts'] == {'groups': 1, 'tools': 2, 'mcp': 0, 'skills': 1}
    assert first['summary']['resource_count'] == 3
    assert [row['source'] for row in first['views']['tools']] == [
        left.model_dump(mode='json'), right.model_dump(mode='json'),
    ]
    assert 'generations' not in first
    for forbidden in (
        denied.capability_id, 'hidden.protocol', 'hidden.card',
        capabilities_a.catalog_hash, protocols_a.catalog_hash, interfaces_a.catalog_hash,
    ):
        assert forbidden not in _json(first)


def test_group_membership_is_explicit_complete_and_tools_are_unique_capability_ids():
    projection = SequenceResourceProjection(SimpleNamespace(load=lambda: ()))
    tools = [_tool('same.first'), _tool('same.second'), _tool('unrelated.third')]
    capabilities = _capabilities(tools)
    policy = _visibility(capability=lambda _: True)
    groups = {
        'same.first': 'inventory.group.a', 'same.second': 'inventory.group.b',
        'unrelated.third': 'inventory.group.a', 'hidden.invalid': object(),
    }
    page = _snapshot(projection, capabilities, policy=policy, groups=groups,
                     registered_inventory_status='available')
    assert page['summary']['counts'] == {'groups': 2, 'tools': 3, 'mcp': 0, 'skills': 0}
    assert page['summary']['tool_members'] == {
        'total': 3, 'ordinary': 3, 'mcp': 0, 'skill_material': 0,
    }
    assert page['view_status'] == {'tools': 'ready', 'mcp': 'ready', 'skills': 'ready'}
    assert all(row['execution']['execution_adapter_available'] is None
               for row in page['views']['tools'])
    ungrouped = _snapshot(projection, capabilities, policy=policy, groups={**groups, 'same.second': None})
    assert ungrouped['summary']['counts']['groups'] == 1
    assert next(row for row in ungrouped['views']['tools'] if row['identity']['ref_id'] == 'same.second')['group_ids'] == []
    for bad in ({}, {**groups, 'same.first': ''},
                {**groups, 'same.first': ' invented ' }):
        with pytest.raises(ValueError, match='membership_unavailable'):
            _snapshot(projection, capabilities, policy=policy, groups=bad)

    # Defensive unit input: catalog builders may already reject duplicates.
    duplicate_catalog = SimpleNamespace(capabilities=[tools[0], tools[0]])
    unique = _snapshot(projection, duplicate_catalog, policy=policy, groups=groups)
    assert unique['summary']['counts']['tools'] == 1
    assert unique['summary']['tool_members']['total'] == 1
    conflicting = SimpleNamespace(capabilities=[
        tools[0], tools[0].model_copy(update={'description': 'conflicting source'}),
    ])
    with pytest.raises(ValueError, match='capability_identity_conflict'):
        _snapshot(projection, conflicting, policy=policy, groups=groups)


def test_protocols_merge_as_skills_without_rewriting_pins_and_pages_share_full_hash():
    projection = SequenceResourceProjection(SimpleNamespace(load=lambda: ()))
    summary = _Summary(_payload())
    original = deepcopy(summary.data)
    protocols = _protocols(summary)
    interfaces = _interfaces(_card('shared.ref'))
    capabilities = _capabilities([_tool('ordinary.a'), _tool('ordinary.b')])
    identity = ResourceIdentity('protocol', 'shared.ref', '1')
    graph = {'nodes': [{'id': 'original-node', 'execution_ref': deepcopy(original['execution_refs'][0])}],
             'edges': []}
    arguments = {
        'protocols': protocols, 'interfaces': interfaces,
        'policy': _visibility(capability=lambda _: True, ability=lambda _: True,
                              instruction=lambda _: True),
        'groups': {'ordinary.a': 'directory.actual', 'ordinary.b': 'directory.actual'},
        'protocol_identity': _protocol_identity, 'caller_access': _unexpected,
        'skill_graphs': {identity: graph},
    }
    full = _snapshot(projection, capabilities, **arguments)
    assert set(full['views']) == {'tools', 'mcp', 'skills'}
    assert full['summary']['counts'] == {'groups': 1, 'tools': 2, 'mcp': 0, 'skills': 2}
    skills = {row['identity']['origin']: row for row in full['views']['skills']}
    assert skills['protocol']['source'] == original
    assert skills['protocol']['identity'] == identity.to_dict()
    assert skills['protocol']['execution'] == {
        'caller_authorized': None, 'execution_adapter_available': None, 'executable': None,
    }
    assert skills['protocol']['metadata']['skill_graph'] == graph
    assert skills['interface']['source']['material_ref'] is None
    assert skills['interface']['execution']['executable'] is False
    assert 'metadata' not in skills['interface']

    first = _snapshot(projection, capabilities, **arguments, view='skills', limit=1)
    second = _snapshot(
        projection, capabilities, **arguments, view='skills', offset=1, limit=1,
        expected_snapshot_hash=full['snapshot_hash'],
    )
    tools_page = _snapshot(
        projection, capabilities, **arguments, view='tools', offset=1, limit=1,
        expected_snapshot_hash=first['snapshot_hash'],
    )
    assert first['snapshot_hash'] == second['snapshot_hash'] == tools_page['snapshot_hash'] == full['snapshot_hash']
    assert first['views']['skills'] + second['views']['skills'] == full['views']['skills']
    assert first['pages']['skills']['total'] == 2
    assert first['pages']['skills']['next_offset'] == 1
    assert second['pages']['skills']['next_offset'] is None
    assert tools_page['summary'] == full['summary']
    assert all(not first['views'][name] for name in ('tools', 'mcp'))

    changed_graph = deepcopy(graph)
    changed_graph['nodes'][0]['id'] = 'new-visible-metadata'
    with pytest.raises(ValueError, match='^resource_projection_snapshot_changed$'):
        _snapshot(
            projection, capabilities, **{**arguments, 'skill_graphs': {identity: changed_graph}},
            view='tools', offset=100, expected_snapshot_hash=full['snapshot_hash'],
        )
    with pytest.raises(ValueError, match='^resource_projection_snapshot_changed$'):
        _snapshot(
            projection, capabilities,
            **{**arguments, 'policy': _visibility(capability=lambda _: True, ability=lambda _: True)},
            view='tools', expected_snapshot_hash=full['snapshot_hash'],
        )
    # Returned metadata and nested original execution pins are detached copies.
    skills['protocol']['source']['execution_refs'][0]['candidate_id'] = 'response-only-change'
    skills['protocol']['metadata']['skill_graph']['nodes'][0]['id'] = 'response-only-change'
    assert summary.data == original
    assert graph['nodes'][0]['id'] == 'original-node'
    assert _snapshot(projection, capabilities, **arguments)['snapshot_hash'] == full['snapshot_hash']


def test_protocol_identity_is_explicit_and_conflicting_same_origin_rows_reject():
    projection = SequenceResourceProjection(SimpleNamespace(load=lambda: ()))
    first = _Summary(_payload())
    changed = _payload()
    changed['protocol_hash'] = 'd' * 64
    second = _Summary(changed)
    policy = _visibility(ability=lambda _: True)
    with pytest.raises(ValueError, match='protocol_identity_required'):
        _snapshot(projection, _capabilities(), protocols=_protocols(first), policy=policy)
    with pytest.raises(ValueError, match='protocol_identity_unavailable'):
        _snapshot(
            projection, _capabilities(), protocols=_protocols(first), policy=policy,
            protocol_identity=lambda _: ResourceIdentity('material', 'shared.ref', '1'),
        )
    with pytest.raises(ValueError, match='resource_identity_conflict'):
        _snapshot(
            projection, _capabilities(), protocols=_protocols(first, second), policy=policy,
            protocol_identity=_protocol_identity,
        )
    # A denied protocol never needs an identity callback or participates in dedup.
    page = _snapshot(projection, _capabilities(), protocols=_protocols(first, second))
    assert page['summary']['counts']['skills'] == 0


def test_instruction_only_has_no_invented_graph_adapter_or_execution():
    projection = SequenceResourceProjection(SimpleNamespace(load=lambda: ()))
    card = _card('instruction.only', metadata={'skill_graph': {'untrusted': 'not execution'}})
    arguments = {
        'interfaces': _interfaces(card), 'policy': _visibility(instruction=lambda _: True),
        'caller_access': _unexpected,
    }
    page = _snapshot(projection, _capabilities(), **arguments)
    row, = page['views']['skills']
    assert row['source'] == SequenceFourViewProjection._instruction_row(card)
    assert row['execution'] == {
        'caller_authorized': None, 'execution_adapter_available': False, 'executable': False,
    }
    assert row['source']['registered'] is False
    assert row['source']['material_ref'] is None
    assert 'metadata' not in row
    with pytest.raises(ValueError, match='instruction_material_has_no_execution_graph'):
        _snapshot(
            projection, _capabilities(), **arguments,
            skill_graphs={ResourceIdentity('interface', card.ref_id, card.version): {'nodes': []}},
        )


def test_unavailable_source_fails_closed_without_claiming_healthy_empty_inventory():
    def unavailable():
        raise sqlite3.OperationalError('nonpublic inventory diagnostic')

    projection = SequenceResourceProjection(SimpleNamespace(load=unavailable))
    capabilities = _capabilities([_tool('visible.tool')])
    arguments = {
        'protocols': _protocols(_Summary(_payload('visible.protocol'))),
        'interfaces': _interfaces(_card('visible.instruction')),
        'policy': _visibility(capability=lambda _: True, ability=lambda _: True,
                              instruction=lambda _: True),
        'groups': {'visible.tool': 'directory.group'},
        'protocol_identity': _protocol_identity, 'caller_access': _unexpected,
    }
    page = _snapshot(projection, capabilities, **arguments)
    assert page['views']['tools'] == page['views']['mcp'] == []
    assert page['summary']['counts'] == {'groups': 0, 'tools': 0, 'mcp': 0, 'skills': 2}
    assert page['summary']['count_scope'] == 'visible_projection'
    assert page['view_status'] == {
        'tools': 'not_observed', 'mcp': 'not_observed', 'skills': 'partial',
    }
    assert page['source_status']['registered_material_catalog'] == 'not_observed'
    assert 'nonpublic inventory diagnostic' not in _json(page)
    known = _snapshot(
        projection, capabilities, **arguments, registered_inventory_status='unavailable',
    )
    assert known['view_status'] == {'tools': 'unavailable', 'mcp': 'unavailable', 'skills': 'partial'}
    assert known['summary']['counts']['groups'] is None
    assert len(known['views']['skills']) == 2
    with pytest.raises(ValueError, match='resource_projection_snapshot_changed'):
        _snapshot(
            projection, capabilities, **arguments, registered_inventory_status='unavailable',
            expected_snapshot_hash=page['snapshot_hash'],
        )

    # An undisclosed inventory failure is not itself a global hash/health oracle.
    hidden_arguments = {
        **arguments, 'policy': _visibility(ability=lambda _: True, instruction=lambda _: True),
        'groups': {'visible.tool': object()},
    }
    healthy_redacted = _snapshot(
        SequenceResourceProjection(SimpleNamespace(load=lambda: ())),
        capabilities, **hidden_arguments,
    )
    assert _snapshot(projection, capabilities, **hidden_arguments) == healthy_redacted


def test_registered_mcp_counts_original_pins_observations_and_withdrawal(owned_runtime, tmp_path):
    runtime = owned_runtime
    registered = _registered_mcp(runtime, tmp_path)
    definition, context = registered.definition, registered.context
    projection = SequenceResourceProjection(runtime.author)
    policy = _visibility(
        capability=lambda item: item.capability_id == definition.package_id,
        owned=lambda _: True,
    )
    arguments = {
        'context': context, 'policy': policy,
        # Explicit test-host inventory membership, unrelated to display/prefixes.
        'groups': {definition.package_id: 'directory.registered.mcp-group'},
    }
    before = (_heads(runtime.author), len(registered.client.outcomes))
    original_definition = definition.model_dump(mode='json')
    page = _snapshot(projection, context.catalog_snapshot, **arguments)
    row, = page['views']['mcp']
    legacy = SequenceFourViewProjection(runtime.author).snapshot(
        capability_catalog=context.catalog_snapshot, protocol_catalog=_protocols(),
        interface_catalog=_interfaces(), context=context, trusted_visibility=policy,
    )
    assert row['source'] == legacy['views']['mcp'][0]
    assert row['source']['material_ref'] is not None
    pins = deepcopy(row['source']['material_ref'])
    assert row['source']['connection'] == 'not_observed'
    assert row['execution']['execution_adapter_available'] is None
    assert row['execution']['executable'] is None
    assert page['views']['tools'] == []
    assert page['summary']['counts'] == {'groups': 1, 'tools': 0, 'mcp': 1, 'skills': 0}
    assert page['summary']['resource_count'] == 1
    assert page['summary']['tool_members'] == {
        'total': 1, 'ordinary': 0, 'mcp': 1, 'skill_material': 0,
    }
    assert page['summary']['registered_materials']['mcp'] == 1
    for allowed, adapter, executable in (
        (True, None, None), (None, True, None), (True, True, True),
        (False, True, False), (True, False, False),
    ):
        observed = _snapshot(
            projection, context.catalog_snapshot, **arguments,
            caller_access=lambda ref, a=allowed, b=adapter: FourViewCallerAccess(a, b),
        )
        observed_row, = observed['views']['mcp']
        assert observed_row['execution'] == {
            'caller_authorized': allowed, 'execution_adapter_available': adapter,
            'executable': executable,
        }
        assert observed_row['source']['material_ref'] == pins
        assert observed_row['source']['connection'] == 'not_observed'
    with pytest.raises(ValueError, match='resource_projection_snapshot_changed'):
        _snapshot(
            projection, context.catalog_snapshot, **arguments, view='tools',
            caller_access=lambda _: FourViewCallerAccess(True, True),
            expected_snapshot_hash=page['snapshot_hash'],
        )
    invalid = _snapshot(
        projection, context.catalog_snapshot, **arguments, caller_access=lambda _: object(),
    )['views']['mcp'][0]
    assert invalid['execution']['execution_adapter_available'] is None
    assert invalid['execution']['executable'] is None
    row['source']['material_ref']['response_only'] = True
    row['source']['input_schema'].setdefault('properties', {})['response_only'] = {'type': 'string'}
    fresh = _snapshot(projection, context.catalog_snapshot, **arguments)
    assert fresh['views']['mcp'][0]['source']['material_ref'] == pins
    assert fresh['snapshot_hash'] == page['snapshot_hash']
    assert definition.model_dump(mode='json') == original_definition
    assert (_heads(runtime.author), len(registered.client.outcomes)) == before

    withdrawn = runtime.public('unregister', {
        'package_id': definition.package_id, 'expected_revision': 1,
    })
    assert withdrawn.status == ToolExecutionStatus.SUCCEEDED
    before = (_heads(runtime.author), len(registered.client.outcomes))
    # Preserve the exact old context: the accepted-head change alone must pin out.
    with pytest.raises(ValueError, match='resource_projection_snapshot_changed'):
        _snapshot(
            projection, context.catalog_snapshot, **arguments, caller_access=_unexpected,
            expected_snapshot_hash=page['snapshot_hash'],
        )
    historical = _snapshot(
        projection, context.catalog_snapshot, **arguments, caller_access=_unexpected,
    )
    historical_row, = historical['views']['mcp']
    assert historical_row['source']['registered'] is False
    assert historical_row['execution']['executable'] is False
    assert historical['summary']['counts']['mcp'] == 1
    assert historical['summary']['registered_materials']['mcp'] == 0
    assert (_heads(runtime.author), len(registered.client.outcomes)) == before


def test_denied_owned_failure_does_not_leak_hash_counts_or_resolve(owned_runtime, tmp_path, monkeypatch):
    registered = _registered_mcp(owned_runtime, tmp_path)
    projection = SequenceResourceProjection(owned_runtime.author)
    policy = _visibility(
        capability=lambda item: item.capability_id == registered.definition.package_id,
        owned=lambda _: False, instruction=lambda _: True,
    )
    arguments = {
        'context': registered.context, 'policy': policy,
        'interfaces': _interfaces(_card('visible.instruction')), 'caller_access': _unexpected,
    }
    monkeypatch.setattr(SequenceFourViewProjection, '_owned_row', _unexpected)
    before = (_heads(owned_runtime.author), len(registered.client.outcomes))
    denied = _snapshot(projection, registered.context.catalog_snapshot, **arguments)
    assert denied['views']['tools'] == denied['views']['mcp'] == []
    original_load = four_module.load_tool_candidate

    def broken(store, candidate_id):
        if candidate_id == registered.registration.handler.candidate_id:
            raise ValueError('nonpublic hidden material diagnostic')
        return original_load(store, candidate_id)

    monkeypatch.setattr(four_module, 'load_tool_candidate', broken)
    unavailable = _snapshot(projection, registered.context.catalog_snapshot, **arguments)
    assert unavailable == denied
    assert 'nonpublic hidden material diagnostic' not in _json(unavailable)
    assert (_heads(owned_runtime.author), len(registered.client.outcomes)) == before


def test_owned_ref_version_dedup_and_same_named_different_origins(owned_runtime, tmp_path, monkeypatch):
    registered = _registered_mcp(owned_runtime, tmp_path)
    capability_id = registered.registration.definition.capability_id
    capability = next(item for item in registered.context.catalog_snapshot.capabilities
                      if item.capability_id == capability_id)
    capabilities = _capabilities([capability])
    # Unit-only Skill material at the loader boundary. The real accepted handler
    # and the original _visible_sources implementation perform filtering/dedup.
    skill_definition = SimpleNamespace(
        package_id='shared.ref',
        binding=SimpleNamespace(kind=ToolBindingKind.SKILL, ref_id='owned.target', version='1'),
    )
    original_load = four_module.load_tool_candidate

    def load(store, candidate_id):
        if candidate_id == registered.registration.handler.candidate_id:
            return skill_definition, registered.manifest, {}
        return original_load(store, candidate_id)

    owned_source = {
        'kind': 'skill', 'package_id': 'shared.ref', 'display_name': 'Collision',
        'material_kind': 'owned_execution', 'registered': True,
        'material_ref': {'candidate_id': registered.registration.handler.candidate_id,
                         'binding_hash': 'e' * 64, 'version': '1'},
        'caller_authorized': None, 'execution_adapter_available': None, 'executable': None,
    }
    calls = []

    def owned_row(self, registration, definition, manifest, current, **kwargs):
        assert definition is skill_definition
        assert set(kwargs['catalog_by_id']) == {capability_id}
        calls.append(registration.handler.candidate_id)
        return deepcopy(owned_source)

    monkeypatch.setattr(four_module, 'load_tool_candidate', load)
    monkeypatch.setattr(SequenceFourViewProjection, '_owned_row', owned_row)
    projection = SequenceResourceProjection(owned_runtime.author)
    summary = _Summary(_payload())
    original_protocol = deepcopy(summary.data)
    material_identity = ResourceIdentity('material', 'shared.ref', '1')
    arguments = {
        'protocols': _protocols(summary), 'protocol_identity': _protocol_identity,
        'policy': _visibility(
            capability=lambda item: item.capability_id == capability_id,
            ability=lambda _: True, owned=lambda item: item is skill_definition,
            instruction=lambda _: True,
        ),
        'groups': {capability_id: 'directory.skill-group'},
        'skill_graphs': {material_identity: {'nodes': [{'id': 'provided-only'}], 'edges': []}},
    }
    before = (_heads(owned_runtime.author), len(registered.client.outcomes))
    page = _snapshot(
        projection, capabilities, **arguments,
        interfaces=_interfaces(_card('shared.ref'), _card('owned.target')),
    )
    assert len(calls) == 1
    assert page['summary']['counts'] == {'groups': 1, 'tools': 0, 'mcp': 0, 'skills': 3}
    assert page['summary']['tool_members']['skill_material'] == 1
    assert page['summary']['resource_count'] == 3
    by_origin = {row['identity']['origin']: row for row in page['views']['skills']}
    assert set(by_origin) == {'protocol', 'material', 'interface'}
    assert all(row['identity']['ref_id'] == 'shared.ref' for row in by_origin.values())
    assert by_origin['material']['source'] == owned_source
    assert by_origin['protocol']['source'] == original_protocol
    assert by_origin['interface']['source']['material_ref'] is None
    assert by_origin['interface']['execution']['executable'] is False
    assert by_origin['material']['metadata']['skill_graph'] == arguments['skill_graphs'][material_identity]

    # Same accepted ref with a different version is NOT suppressed. Use a
    # separate catalog: interface catalogs can prohibit duplicate refs outright.
    mismatch = _snapshot(
        projection, capabilities, **arguments,
        interfaces=_interfaces(_card('shared.ref'), _card('owned.target', version='2')),
    )
    assert mismatch['pages']['skills']['total'] == 4
    assert any(row['identity'] == ResourceIdentity('interface', 'owned.target', '2').to_dict()
               for row in mismatch['views']['skills'])

    calls.clear()
    hidden_arguments = {
        **arguments, 'policy': _visibility(
            capability=lambda item: item.capability_id == capability_id,
            ability=lambda _: True, instruction=lambda _: True,
        ),
        'skill_graphs': {material_identity: object()},
    }
    hidden = _snapshot(
        projection, capabilities, **hidden_arguments,
        interfaces=_interfaces(_card('shared.ref'), _card('owned.target')),
    )
    assert calls == []
    assert hidden['views']['tools'] == []
    assert any(row['identity'] == ResourceIdentity('interface', 'owned.target', '1').to_dict()
               for row in hidden['views']['skills'])
    known_unavailable = _snapshot(
        projection, capabilities, **arguments, registered_inventory_status='unavailable',
        interfaces=_interfaces(_card('shared.ref'), _card('owned.target')),
    )
    assert calls == []
    assert known_unavailable['summary']['counts']['groups'] is None
    assert known_unavailable['views']['skills'] == hidden['views']['skills']
    assert summary.data == original_protocol
    assert (_heads(owned_runtime.author), len(registered.client.outcomes)) == before
