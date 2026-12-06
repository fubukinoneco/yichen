from contextvars import copy_context
from copy import copy
from dataclasses import replace
from time import monotonic
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest

from core.conversation_framework import ToolCapability
from core.conversation_framework import sequence_effect_lease as lease
from core.conversation_framework.native_host import NATIVE_INVOKE
from core.conversation_framework.tools import AGENT_DESCRIPTOR_REF
from core.yichen_llm_workbench.v2 import task_runtime_tools as native_tools
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired
from core.yichen_llm_workbench.v2.tools.execution_context import ToolExecutionContextError
from tests.yichen_llm_workbench.current_runtime.current_kernel_fixture import current_kernel_fixture
from tests.yichen_llm_workbench.test_conversation_framework import (
    Host, pending_event, resolve, scope, start,
)
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call


REF = 'descriptor:sequence.shared.mcp.fixture.call'


def _host(tmp_path, policy):
    return Host(tmp_path, tool_options=lambda: (REF,), policy_capability=lambda *_: policy[0])


def _capture_success(binding, command, arguments, authorize, body=None):
    # This exercises owner capture, not a synthetic native lease grant. The
    # separate kernel test below uses a genuinely dispatched installed backend.
    turn = SimpleNamespace(binding=binding, spec=SimpleNamespace(execution_id='capture-fixture'),
                           turn_id=command['turn_id'], turn_epoch=command['turn_epoch'])
    call = SimpleNamespace(descriptor_ref=REF, arguments=arguments)

    def effect(turn, call, *, record, authorize_dispatch):
        if authorize_dispatch() is not True:
            return None
        capture = lease._capture.get()
        return capture.positive if body is None else body(capture)

    return lease._run_shared_sequence_effect(
        effect, turn, call, record=lambda *args, **kwargs: None, authorize_dispatch=authorize)


def test_real_allow_capture_requires_owner_advancement_and_exact_issued_binding(tmp_path):
    policy = [ToolCapability('covered', effect_revision='host-offer-1')]
    host = _host(tmp_path, policy)
    try:
        row = host.create(mode='full')
        binding = host.owner.issue_binding(**scope(row))
        command = start(binding)
        arguments = {'value': 'one'}
        authorize = lambda: binding.authorize('tool', REF, arguments)
        positive = _capture_success(binding, command, arguments, authorize)
        assert positive.binding is binding
        assert positive.context is host.owner._issued[binding]
        assert (positive.turn_id, positive.turn_epoch) == (command['turn_id'], command['turn_epoch'])
        assert host.owner._sequence_effect_lease_current(binding, positive)

        # A true return, a live predicate result, and an equal copied Context
        # are not owner advancements and cannot arm another dispatch.
        assert _capture_success(binding, command, arguments, lambda: True) is None
        assert _capture_success(binding, command, arguments,
                                lambda: host.owner._sequence_effect_lease_current(binding, positive)) is None
        copied_context = replace(positive.context)
        assert copied_context == positive.context and copied_context is not positive.context
        assert not host.owner._sequence_effect_lease_current(
            binding, replace(positive, context=copied_context))
        copied_binding = replace(binding)
        assert not host.owner.validate_binding(copied_binding)
        assert _capture_success(copied_binding, command, arguments,
                                lambda: copied_binding.authorize('tool', REF, arguments)) is None
        assert not lease._leases
    finally:
        host.owner.close()


def test_original_resolve_and_consume_are_once_only_and_history_cannot_mint(tmp_path):
    policy = [ToolCapability('approvable', preview={'operation': 'fixture'},
                             effect_revision='host-offer-1', requires_human_approval=True)]
    host = _host(tmp_path, policy)
    try:
        row = host.create(mode='full')
        binding = host.owner.issue_binding(**scope(row))
        command = start(binding)
        arguments = {'value': 'one'}
        approval = binding.authorize('tool', REF, arguments)
        assert isinstance(approval, InteractiveApprovalRequired)
        assert not approval.consume()
        requested = pending_event(host, row)
        assert resolve(host, row, requested)['status'] == 'approved'
        assert approval.decision.result(1) is True
        contexts = []

        def retain(capture):
            contexts.append(copy_context())
            return capture.positive

        positive = _capture_success(binding, command, arguments, approval.consume, retain)
        assert positive.review.approval_id == requested['approval_id']
        assert positive.action_sha256 == requested['action_sha256']
        assert positive.policy_stamp == requested['permission_revision']
        assert positive.pending.status == 'consumed'
        assert host.owner._sequence_effect_lease_current(binding, positive)
        assert not approval.consume()
        assert _capture_success(binding, command, arguments, approval.consume) is None
        assert _capture_success(binding, command, arguments, lambda: approval.decision.result() is True) is None

        # Even a copied ContextVar context retaining the original positive
        # record is inactive after its lexical worker scope returns.
        with pytest.raises(lease._LeaseDenied):
            contexts[0].run(lease._compose_shared_sequence_lease,
                            backend=object(), request=object(), context=object(), offer=requested)
        with pytest.raises(lease._LeaseDenied):
            lease._publish_shared_sequence_lease(requested)
        with pytest.raises(lease._LeaseDenied):
            lease._consume_shared_sequence_phase(
                requested, phase='business_call', backend=object(), request=object(),
                context=object(), offer=requested)
        statuses = [event['payload']['status'] for event in host.owner.read_events(**scope(row))['events']
                    if event['kind'] == 'approval.resolved']
        assert statuses.count('consumed') == 1
        assert positive.pending.status == 'consumed'

        # Consuming the original approval does not extend its original deadline.
        positive.pending.deadline = 0
        assert not host.owner._sequence_effect_lease_current(binding, positive)
        assert positive.pending.status == 'consumed'
    finally:
        host.owner.close()


@pytest.mark.parametrize('change', ['policy_revision', 'action'])
def test_original_approval_invalidates_policy_and_action_mismatches_separately(tmp_path, change):
    policy = [ToolCapability('approvable', preview={'operation': 'fixture'},
                             effect_revision='host-offer-1', requires_human_approval=True)]
    host = _host(tmp_path, policy)
    try:
        row = host.create(mode='full')
        binding = host.owner.issue_binding(**scope(row))
        command = start(binding)
        arguments = {'value': 'one'}
        approval = binding.authorize('tool', REF, arguments)
        requested = pending_event(host, row)
        resolve(host, row, requested)
        if change == 'policy_revision':
            policy[0] = replace(policy[0], effect_revision='host-offer-2')
        else:
            arguments['value'] = 'two'
        _, current_action = host.owner._tool_policy(host.owner._issued[binding], REF, arguments)
        assert (current_action == requested['action_sha256']) is (change == 'policy_revision')
        assert _capture_success(binding, command, arguments, approval.consume) is None
        assert not approval.consume()
        assert any(event['kind'] == 'approval.resolved' and event['payload']['status'] == 'invalidated'
                   for event in host.owner.read_events(**scope(row))['events'])
    finally:
        host.owner.close()


def test_captured_allow_rechecks_live_policy_action_and_real_turn_cancellation(tmp_path):
    original = ToolCapability('covered', effect_revision='host-offer-1')
    policy = [original]
    host = _host(tmp_path, policy)
    try:
        row = host.create(mode='full')
        binding = host.owner.issue_binding(**scope(row))
        command = start(binding)
        arguments = {'value': 'one'}
        positive = _capture_success(binding, command, arguments, lambda: binding.authorize('tool', REF, arguments))
        assert host.owner._sequence_effect_lease_current(binding, positive)
        policy[0] = replace(original, effect_revision='host-offer-2')
        assert not host.owner._sequence_effect_lease_current(binding, positive)
        policy[0] = original
        assert not host.owner._sequence_effect_lease_current(
            binding, replace(positive, arguments=lease._json({'value': 'two'})))
        assert host.owner._sequence_effect_lease_current(binding, positive)
        binding.transition(command['turn_id'], 'cancelling')
        assert not host.owner._sequence_effect_lease_current(binding, positive)
    finally:
        host.owner.close()


def test_actual_current_kernel_backend_control_is_live_exact_and_not_a_lease(tmp_path, monkeypatch):
    # Exercise the real admitted AGENT backend to establish the native-control
    # leg without inventing a shared-descriptor installation API. This is NOT
    # a positive shared-MCP lease/phase integration test; see coverage notes.
    import json

    wires = []
    observed = []
    patched = set()
    original_execute = native_tools.CurrentTaskToolRuntime.execute

    def execute(runtime, **values):
        if values['descriptor_ref'] == AGENT_DESCRIPTOR_REF:
            token = values['token']
            with runtime._lock:
                bundle = runtime._task_bundles.get(token.execution_id)
                private = bundle is not None and AGENT_DESCRIPTOR_REF in bundle.backends
                backend = (bundle.backends if private else runtime._backends)[AGENT_DESCRIPTOR_REF]
            backend_type = type(backend)
            if backend_type not in patched:
                original_backend = backend_type.execute
                boundary_outcome = backend_type._outcome
                native_owner = values['owner']

                def probe(installed, request, *, context):
                    if request.descriptor_ref != AGENT_DESCRIPTOR_REF:
                        return original_backend(installed, request, context=context)
                    assert native_owner.attempt(token).status not in {
                        native_tools.RuntimeAttemptStatus.CLAIMED,
                        native_tools.RuntimeAttemptStatus.NOT_EXECUTED,
                    }
                    control, descriptor, _ = lease._installed_backend(installed, request, context)
                    assert descriptor.descriptor_ref == AGENT_DESCRIPTOR_REF
                    assert control._current_context is context
                    control.assert_current_authority(allow_observation=False)
                    with pytest.raises(ToolExecutionContextError):
                        control.for_transport().assert_current_authority(allow_observation=False)
                    with pytest.raises(lease._LeaseDenied):
                        lease._installed_backend(installed, copy(request), context)
                    with pytest.raises(lease._LeaseDenied):
                        lease._installed_backend(installed, request, replace(context))
                    offer = lease._InstalledSharedMcpOffer(
                        REF, 'host-offer-1', lease._json({'server_ref': 'fixture'}),
                        lease._json({'revision': 'fixture-1'}), lease._json({'tool': 'fixture'}),
                        lease._json(['tool', REF, {'value': 'one'}]),
                    )
                    # An actually running non-shared backend, without a genuine
                    # shared owner advancement, must not promote metadata.
                    with pytest.raises(lease._LeaseDenied):
                        lease._compose_shared_sequence_lease(
                            backend=installed, request=request, context=context, offer=offer)
                    observed.append((installed, request, context, control))
                    from time import monotonic_ns

                    return boundary_outcome(request, monotonic_ns(), code='lease_fixture_probe')

                monkeypatch.setattr(backend_type, 'execute', probe)
                patched.add(backend_type)
        return original_execute(runtime, **values)

    monkeypatch.setattr(native_tools.CurrentTaskToolRuntime, 'execute', execute)

    def respond(request):
        wire = json.loads(request.content)
        wires.append(wire)
        if len(wires) == 1:
            [tool] = wire['tools']
            message = {'content': '', 'tool_calls': [{
                'id': 'lease_fixture_call', 'type': 'function', 'function': {
                    'name': tool['function']['name'],
                    'arguments': json.dumps({'action': 'spawn', 'text': 'lease fixture'}),
                },
            }]}
            return httpx.Response(200, json={'choices': [{'message': message, 'finish_reason': 'tool_calls'}]})
        return httpx.Response(200, json={'choices': [{
            'message': {'content': 'Fixture complete.'}, 'finish_reason': 'stop',
        }]})

    with current_kernel_fixture(tmp_path, monkeypatch, respond, sidecar_facade=True) as fixture:
        framework = fixture.sidecar._interactive_framework
        monkeypatch.setattr(framework, '_tool_options', lambda: (AGENT_DESCRIPTOR_REF,))

        def native(operation, **payload):
            response = _call(fixture.sidecar, NATIVE_INVOKE, {
                'owner_person_id': 'local-person', 'subject_id': 'lease-fixture',
                'workspace_id': 'workbench', 'identity_epoch': 'lease-fixture-epoch',
                'operation': operation, 'payload': payload,
            })
            assert response.failure is None, (operation, response.failure)
            return response.completed

        row = native('conversation.framework.session.create', mutation_id=uuid4().hex,
                     project_id=None, title='Lease boundary fixture', permission_mode='full')['session']
        target = scope(row)
        turn = native('llm.interactive.turn.start', **target, request_id=uuid4().hex, text='Probe native tool control')
        cursor = 0
        completed = False
        deadline = monotonic() + 10
        while monotonic() < deadline and not completed:
            page = native('llm.interactive.events.read', **target, after_sequence=cursor, wait_ms=500)
            cursor = page['next_sequence']
            assert not page['tail_incomplete']
            for event in page['events']:
                if event['kind'] == 'turn.state' and event['payload'].get('turn_id') == turn['turn_id']:
                    assert event['payload']['state'] not in {'failed', 'unknown', 'interrupted'}
                    completed |= event['payload']['state'] == 'completed'
        assert completed and len(observed) == 1
        installed, request, context, control = observed[0]
        with pytest.raises(ToolExecutionContextError):
            control.assert_current_authority(allow_observation=False)
        with pytest.raises(lease._LeaseDenied):
            lease._installed_backend(installed, request, context)
        assert not lease._leases
