from __future__ import annotations

import hashlib
import json
import math
import os
from functools import wraps
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from shutil import copy2, copytree
from statistics import median
from threading import Thread, local
from time import monotonic, monotonic_ns
from uuid import uuid4

import pytest
import httpx

from core.conversation_framework.contracts import ApprovalReview, ApprovalReviewDecision, ToolCapability
from core.conversation_framework.native_host import NATIVE_INVOKE, NativeConversationHost
from core.yichen_llm_workbench import providers
from core.llm_core.bundled_local_channel import bootstrap_bundled_local_channel
from core.yichen_llm_workbench.local_deploy.assets import LocalLlmAssetCatalog, LocalLlmAssetError
from core.yichen_llm_workbench.local_deploy.provider import LocalLlamaProviderClient
from core.yichen_llm_workbench.local_deploy.server import LocalLlamaServerSession
from core.yichen_llm_workbench.local_deploy.windows_process import process_exists
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
from core.yichen_llm_workbench.v2.agent_runtime.timeline import ReviewObservation, timing_facts
from core.yichen_llm_workbench.v2.approval_review import (
    ApprovalReviewLane, ApprovalReviewUnavailable, _REVIEW_SECONDS, _decode_decision,
)
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.task_runtime_provider import CurrentTaskProviderAdapter
from core.yichen_llm_workbench.v2.tools.data_chart import DATA_CHART_DESCRIPTOR_REF

from ..channel_fixture import apply_fixture_channel, beichen_roots, fixture_channel_registry, publish_fixture_channels
from . import test_sidecar_runtime as helpers


_MODEL = 'qwen3_5_0_8b_q8_0'
_MAIN = 'conversation-main'
_PROOF = ('approval_id', 'action_sha256', 'permission_revision')


@pytest.mark.skipif(
    os.name != 'nt' or os.environ.get('YICHEN_RUN_BUNDLED_0_8B_CPU_SMOKE') != '1',
    reason='requires Windows and YICHEN_RUN_BUNDLED_0_8B_CPU_SMOKE=1; pinned assets must already exist',
)
def test_bundled_0_8b_cpu_approval_path(tmp_path, monkeypatch):
    samples = int(os.environ.get('YICHEN_SMOKE_APPROVAL_SAMPLES', '1'))
    assert 1 <= samples <= 7
    repo = Path(__file__).resolve().parents[3]
    asset_override = os.environ.get('YICHEN_SMOKE_MODEL_ASSET_ROOT')
    try:
        source = LocalLlmAssetCatalog.from_resource_root(repo, model_asset_root=asset_override)
        resources = tmp_path / 'reviewer-resources'
        deploy = resources / source.deploy_root.relative_to(repo)
        # Managed pytest scratch is inside the repo; keep program and state disjoint.
        # The pinned GGUF remains in its existing read-only source location.
        for relative in ('core/yichen_llm_workbench/config', 'tool_packages/browser.service',
                         'tool_packages/beichen.target', 'tool_packages/resource_index.structure'):
            copytree(repo / relative, resources / relative)
        copytree(source.runtime_directory, deploy / source.manifest.runtime.directory)
        for relative in ('local_llm_assets.json', *(notice.path for notice in source.manifest.notices)):
            target = deploy / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            copy2(source.deploy_root / relative, target)
        roots = beichen_roots(tmp_path, data_root=tmp_path / 'data', resource_root=resources,
                              model_asset_root=source.model_asset_root)
        catalog = LocalLlmAssetCatalog.from_resource_root(resources, model_asset_root=roots.model_asset_root)
        catalog.verify_all(strict_hash=False)  # The real provider validates pinned files at launch.
    except LocalLlmAssetError as error:
        pytest.fail('Prepared pinned CPU assets failed verification: ' + str(error)[:600], pytrace=False)

    runtime, *_ = helpers._runtime(tmp_path, configured=False, roots=roots)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    bootstrap_bundled_local_channel(fixture_channel_registry(roots), resource_root=roots.resource_root,
                                    model_asset_root=roots.model_asset_root)
    publish_fixture_channels(runtime, before_start=True)

    wires, review_wires, outputs = [], [], []
    supervisors, closed, seen_sessions = [], [], []
    starts, stub_errors, samples_report = {}, [], []
    queued, dispatched, transport, loaded = {}, {}, [], []
    chat_context = local()

    # Pass-through observation only: no provider response, decoder, approval
    # decision, request parameters, or production deadline is replaced.
    def watch(cls, name, record):
        original = getattr(cls, name)

        @wraps(original)
        def observed(*args, **kwargs):
            at = monotonic()
            value = original(*args, **kwargs)
            record(args, kwargs, value, at)
            return value

        monkeypatch.setattr(cls, name, observed)

    def record_wire(_args, kwargs, _value, _at):
        payload = kwargs.get('payload')
        if isinstance(payload, dict) and payload.get('model') == _MODEL:
            review_wires.append(payload)

    # Patch the shared class hook so existing local-server import aliases work.
    watch(providers.ProviderWireObservation, '__init__', record_wire)
    watch(ReviewObservation, '__init__', lambda a, k, r, t: starts.__setitem__(a[0].step_id, t))
    watch(ReviewObservation, 'finish', lambda a, k, r, t: outputs.append(
        (a[1], k.get('uncertain', False), t - starts[a[0].step_id])) )
    watch(LocalLlamaProviderClient, 'bind_wire_observer',
          lambda a, k, r, t: supervisors.append(a[0].supervisor))
    watch(LocalLlamaServerSession, 'close', lambda a, k, r, t: closed.append((a[0], r)))
    watch(LocalLlamaServerSession, 'start', lambda a, k, r, t: loaded.append((a[0], r, monotonic() - t)))

    if samples > 1:
        def record_submit(_args, kwargs, _value, at):
            queued[kwargs['review'].approval_id] = at

        def record_dispatch(args, _kwargs, _value, at):
            job_id = args[3].job_id
            if job_id.startswith('approval-review-'):
                dispatched[job_id.removeprefix('approval-review-')] = at

        watch(ApprovalReviewLane, 'submit', record_submit)
        watch(CurrentTaskProviderAdapter, 'submit', record_dispatch)

        original_chat = LocalLlamaServerSession.chat

        @wraps(original_chat)
        def observe_chat(session, messages, *args, **kwargs):
            approval_id = json.loads(messages[1]['content'])['approval_id']
            chat_context.trace = approval_id, session
            try:
                return original_chat(session, messages, *args, **kwargs)
            finally:
                del chat_context.trace

        def record_response(_args, _kwargs, body, _at):
            trace = getattr(chat_context, 'trace', None)
            if trace is not None and isinstance(body, dict):
                values = body.get('timings') or {}
                transport.append((trace, {key: values.get(key) for key in ('prompt_ms', 'predicted_ms')}))

        original_finish = providers.ProviderWireObservation.finish

        @wraps(original_finish)
        def observe_finish(observation, *args, **kwargs):
            trace = getattr(chat_context, 'trace', None)
            if trace is not None:
                transport.append((trace, {'physical_start_ns': observation.started_ns,
                                           'physical_end_ns': observation.ended_ns}))
            return original_finish(observation, *args, **kwargs)

        monkeypatch.setattr(LocalLlamaServerSession, 'chat', observe_chat)
        monkeypatch.setattr(providers.ProviderWireObservation, 'finish', observe_finish)
        watch(httpx.Response, 'json', record_response)

    original_policy = NativeConversationHost._effect_policy

    def policy(host, actor, scope, descriptor, arguments):
        result = original_policy(host, actor, scope, descriptor, arguments)
        if (descriptor == DATA_CHART_DESCRIPTOR_REF and result.disposition == 'covered'
                and arguments.get('action') == 'read_guide' and arguments.get('chart_type') == 'reading'):
            return ToolCapability('approvable', preview=result.preview, effect_revision=result.effect_revision,
                requires_human_approval=False, review_risk='medium', review_risk_reason='fixture_effect')
        return result

    monkeypatch.setattr(NativeConversationHost, '_effect_policy', policy)
    chart_name = 'wb_' + hashlib.sha256(DATA_CHART_DESCRIPTOR_REF.encode()).hexdigest()[:32]

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            try:
                wire = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
                wires.append(wire)
                assert self.path == '/v1/chat/completions' and wire['model'] == _MAIN
                last = wire['messages'][-1]
                if len(wires) % 2 == 1:
                    assert last['role'] == 'user'
                    assert chart_name in {item['function']['name'] for item in wire['tools']}
                    message = {'content': '', 'tool_calls': [{
                        'id': 'guide_call', 'type': 'function', 'function': {
                            'name': chart_name,
                            'arguments': json.dumps({'action': 'read_guide', 'chart_type': 'reading'}),
                        },
                    }]}
                    reason = 'tool_calls'
                else:
                    assert last['role'] == 'tool'
                    assert last['tool_call_id'] == 'guide_call'
                    assert 'fixed-document-v1' in last['content']
                    message, reason = {'content': 'Read the synthetic chart guide.'}, 'stop'
                body = json.dumps({'choices': [{'message': message, 'finish_reason': reason}],
                                   'usage': {'prompt_tokens': 8, 'completion_tokens': 4, 'total_tokens': 12}}).encode()
            except Exception as error:
                stub_errors.append(type(error).__name__)
                self.send_error(500)
                return
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    server.daemon_threads = True
    worker = Thread(target=server.serve_forever, kwargs={'poll_interval': 0.1}, daemon=True)
    worker.start()

    def call(operation, payload):
        result = helpers._call(runtime, operation, payload)
        assert result.failure is None, (operation, result.failure, stub_errors[-2:])
        assert result.completed is not None
        return result.completed

    def control(operation, **payload):
        return call(operation, {'schema_version': '2.0', 'operation': operation, **payload})

    def native(operation, **payload):
        return call(NATIVE_INVOKE, {'owner_person_id': 'local-person', 'subject_id': 'approval-fixture',
            'workspace_id': 'approval-workspace', 'identity_epoch': 'test-generation',
            'operation': operation, 'payload': payload})

    def settings(patch):
        before = control('llm.control.snapshot')['settings']
        return control('llm.control.apply', caller_idempotency_key=uuid4().hex,
                       expected_settings_revision=before['settings_revision'], patch=patch)

    def states(events, kind, field):
        return [item['payload'][field] for item in events if item['kind'] == kind]

    def measure(events, proof, reason, session):
        approval_id = proof['approval_id']
        facts = [fact for item in events for fact in timing_facts(item['kind'], item['payload'])]
        terminal = next(fact for fact in facts if fact['kind'] == 'approval'
                        and fact['approval_id'] == approval_id and fact['state'] == 'completed')
        details = {key: value for (trace, candidate), values in transport
                   if (trace, candidate) == (approval_id, session) for key, value in values.items()}
        wire_ms = (details['physical_end_ns'] - details['physical_start_ns']) / 1_000_000
        usage = next(item['payload'] for item in events if item['kind'] == 'model.usage'
                     and item['payload']['kind'] == 'approval_review')
        assert usage['approval_id'] == approval_id
        wait_ms = (details['physical_start_ns'] - int(dispatched[approval_id] * 1_000_000_000)) / 1_000_000
        assert wait_ms >= 0 and wire_ms > 0 and terminal['duration_ms'] > 0
        samples_report.append({
            'worker_and_dispatch_ms': round((dispatched[approval_id] - queued[approval_id]) * 1000, 1),
            'provider_dispatch_to_wire_ms': round(wait_ms, 1),
            'wire_ms': round(wire_ms, 1),
            'prompt_ms': details.get('prompt_ms'), 'decode_ms': details.get('predicted_ms'),
            'approval_ticket_to_model_disposition_ms': terminal['duration_ms'],
            'input_tokens': usage['input_tokens'], 'output_tokens': usage['output_tokens'],
            'outcome': reason or 'approve',
        })

    def one_approval(index):
        before = len(review_wires)
        row = native('conversation.framework.session.create', mutation_id=uuid4().hex, project_id=None,
                     title='Synthetic CPU approval smoke', permission_mode='auto_review')['session']
        scope = {'project_id': row['project_id'], 'conversation_id': row['session']['conversation_id']}
        payload = {**scope, 'request_id': uuid4().hex, 'text': 'reading'}
        events, cursor, human_resolved = [], 0, False
        deadline = monotonic() + 90  # Allow handoff and resolution beyond the shared review window.
        first = native('llm.interactive.turn.start', **payload)
        while monotonic() < deadline:
            page = native('llm.interactive.events.read', **scope, after_sequence=cursor, wait_ms=1000)
            events.extend(page['events'])
            cursor = page['next_sequence']
            requested = [item['payload'] for item in events if item['kind'] == 'approval.requested']
            if requested and requested[-1]['mode'] == 'user_approval' and not human_resolved:
                assert len(requested) == 2
                original, current = requested
                assert current['reason_code'] in {'review_escalated', 'review_unavailable'}
                assert {key: value for key, value in current.items() if key != 'review_decoder_reason'} == {
                    **original, 'mode': 'user_approval',
                    'reason_code': current['reason_code'], 'timing': current['timing']}
                assert not states(events, 'approval.resolved', 'status')
                assert not {'running', 'completed'} & set(states(events, 'tool.state', 'state'))
                assert len(wires) == 2 * index + 1
                # Resolve the original owner-issued proof, never model-supplied IDs.
                assert native('conversation.framework.approval.resolve', **scope, decision='approve',
                    **{key: original[key] for key in _PROOF})['status'] == 'approved'
                human_resolved = True
            if {'completed', 'failed', 'unknown', 'interrupted'} & set(states(events, 'turn.state', 'state')):
                break

        tail = [(item['kind'], item['payload'].get('state'), item['payload'].get('reason_code'))
                for item in events[-8:]]
        assert 'completed' in states(events, 'turn.state', 'state'), (
            'CPU approval turn did not complete within 90s', tail, len(outputs), stub_errors[-2:])
        requested = [item['payload'] for item in events if item['kind'] == 'approval.requested']
        assert requested, 'The owner never issued an approval ticket'
        original = requested[0]
        proof = {key: original[key] for key in _PROOF}
        assert original['mode'] != 'user_approval'
        assert states(events, 'approval.resolved', 'status') == ['approved', 'consumed']
        assert states(events, 'tool.state', 'state') == ['waiting_approval', 'running', 'completed']
        approved_at = next(i for i, item in enumerate(events)
                           if item['kind'] == 'approval.resolved' and item['payload']['status'] == 'approved')
        running_at = next(i for i, item in enumerate(events)
                          if item['kind'] == 'tool.state' and item['payload']['state'] == 'running')
        assert approved_at < running_at
        assert len(wires) == 2 * (index + 1) and not stub_errors
        total = len(review_wires)
        assert total == len(outputs) == len(supervisors) == len(starts)
        assert 1 <= total - before <= 3

        wire = review_wires[-1]
        assert all(attempt == wire for attempt in review_wires[before:])
        assert wire['response_format'] == {'type': 'json_object'}
        assert not {'tools', 'tool_choice', 'functions', 'enable_search', 'background',
                    'previous_response_id', 'conversation', 'store'} & wire.keys()
        assert [message['role'] for message in wire['messages']] == ['system', 'user']
        request = json.loads(wire['messages'][1]['content'])
        assert set(request) == {*_PROOF, 'preview', 'tool', 'owner_authorization'}
        assert {key: request[key] for key in _PROOF} == proof
        assert request['tool'] == DATA_CHART_DESCRIPTOR_REF
        assert request['owner_authorization'] == 'within_owner_ceiling'

        output, uncertain, elapsed = outputs[-1]
        assert not uncertain and isinstance(output, dict), 'Real local reviewer returned no completed output'
        text = output.get('data', {}).get('text')
        assert isinstance(text, str) and text.strip(), 'Real local reviewer returned no nonempty response'
        # A timeout cannot pass merely because its fallback was human-approved.
        assert elapsed < _REVIEW_SECONDS, f'Real local review exceeded its production budget: {elapsed:.2f}s'
        usages = [item['payload'] for item in events if item['kind'] == 'model.usage'
                  and item['payload']['kind'] == 'approval_review']
        assert len(usages) == total - before
        usage = usages[-1]
        assert usage['approval_id'] == proof['approval_id']
        assert type(usage['total_tokens']) is int and usage['total_tokens'] > 0
        start, end = [fact for item in events for fact in timing_facts(item['kind'], item['payload'])
                      if fact.get('model_step_id') == usage['step_id']]
        assert start['kind'] == end['kind'] == 'model'
        assert start['state'] == 'open' and end['outcome'] == 'succeeded'
        assert end['approval_id'] == proof['approval_id']

        review = ApprovalReview(proof['approval_id'], 'approval-fixture', scope['project_id'],
            scope['conversation_id'], 'tool', DATA_CHART_DESCRIPTOR_REF,
            proof['action_sha256'], proof['permission_revision'], request['preview'])
        try:
            decision = _decode_decision(review, output, compact=True)
            reason = None if decision == ApprovalReviewDecision('approve') else 'review_escalated'
        except ApprovalReviewUnavailable as error:
            reason = 'review_unavailable'
            assert requested[-1].get('review_decoder_reason') == error.reason
        assert human_resolved == (reason is not None)
        assert len(requested) == 1 + int(human_resolved)
        if reason is not None:
            assert requested[-1]['reason_code'] == reason

        assert native('llm.interactive.turn.start', **payload) == first
        assert len(wires) == 2 * (index + 1) and len(review_wires) == len(outputs) == len(supervisors) == total
        session = supervisors[-1]._session
        assert session is not None, 'No real supervisor-owned local session observed'
        seen_sessions.append(session)
        pid = session.pid
        assert type(pid) is int and pid > 0 and process_exists(pid)
        if samples > 1:
            measure(events, proof, reason, session)

    try:
        runtime.start()
        review_ref = provider_model_option_ref('yichen_local', _MODEL)
        initial = control('llm.control.snapshot')['model_settings']
        assert initial['default_main_model_ref'] is None
        assert initial['default_approval_model_ref'] == review_ref
        setup = helpers._put_provider_payload()
        setup['expected_revision'] = control('llm.management.providers.snapshot')['catalog_revision']
        setup['mutation'].update(credential_action='set', expected_credential_generation=0,
                                 credential_value='review-loopback-fixture')
        setup['mutation']['channel'].update(adapter='openai', auth_kind='bearer',
            base_url=f'http://127.0.0.1:{server.server_port}/v1',
            options={'api_variant': 'openai_chat_completions'})
        setup['mutation']['channel']['models'][0]['provider_model'] = _MAIN
        apply_fixture_channel(runtime, setup)
        main_ref = provider_model_option_ref('backup_chat', 'backup_model')
        assert settings({'default_main_model_ref': main_ref})['disposition'] == 'applied'
        for patch in ({'default_main_model_ref': review_ref}, {'allowed_child_model_refs': [review_ref]},
                      {'role_default_model_refs': {'chat': review_ref}}):
            assert settings(patch)['disposition'] == 'rejected'
        configured = control('llm.control.snapshot')['model_settings']
        assert configured['default_main_model_ref'] == main_ref
        assert configured['default_approval_model_ref'] == review_ref
        assert runtime._approval_model_ref(None, None) == review_ref and not wires and not review_wires
        assert not control('llm.task.list')['tasks']

        for index in range(samples):
            one_approval(index)
        assert len(loaded) == 1 and all(session is loaded[0][0] for session in seen_sessions)
        assert control('llm.control.snapshot')['model_settings'] == configured
        assert not control('llm.task.list')['tasks']
        if samples_report:
            session, ready, start = loaded[0]
            hot = samples_report[1:]

            def summary(key):
                numbers = sorted(row[key] for row in hot if type(row[key]) in (int, float))
                return None if not numbers else {
                    'p50': round(median(numbers), 1), 'p95': numbers[math.ceil(.95 * len(numbers)) - 1], 'max': numbers[-1],
                }

            print('CPU_APPROVAL_PROFILE', json.dumps({
                'threads': session.threads, 'context_size': session.context_size,
                'sleep_idle_seconds': session.sleep_idle_seconds,
                'startup_before_ready_ms': round(ready * 1000, 1),
                'start_with_session_integrity_checks_ms': round(start * 1000, 1),
                'cold': samples_report[0], 'hot': hot, 'hot_summaries_ms': {
                    key: summary(key) for key in ('worker_and_dispatch_ms', 'provider_dispatch_to_wire_ms',
                        'wire_ms', 'prompt_ms', 'decode_ms', 'approval_ticket_to_model_disposition_ms')},
            }, sort_keys=True))
    finally:
        sessions = seen_sessions + [s._session for s in supervisors if s._session is not None]
        cleanup_errors = []
        for name, cleanup in (
            ('runtime.stop', runtime.stop), ('server.shutdown', server.shutdown),
            ('server.join', lambda: worker.join(5)), ('server.close', server.server_close),
        ):
            try:
                cleanup()
            except Exception as error:
                error.add_note(name)
                cleanup_errors.append(error)
        if worker.is_alive():
            cleanup_errors.append(AssertionError('Main-model stub thread did not stop'))
        sessions.extend(session for session, _report in closed)
        if not supervisors or not sessions:
            cleanup_errors.append(AssertionError('Actual local supervisor/session cleanup was not observed'))
        for session in {id(session): session for session in sessions}.values():
            reports = [report for candidate, report in closed if candidate is session]
            if session.pid is not None or not reports or reports[-1].get('cleanup_complete') is not True:
                cleanup_errors.append(AssertionError('runtime.stop did not prove local session cleanup'))
                try:
                    # Best effort only; a successful retry must not erase the failure above.
                    report = session.close()
                    assert report['cleanup_complete'] is True and session.pid is None
                except Exception as error:
                    cleanup_errors.append(error)
        for supervisor in supervisors:
            try:
                # Same terminal-empty predicate used by ProviderRuntimeHost;
                # pid/cleanup receipts above use the supplied real session API.
                with supervisor._state_lock:
                    assert (supervisor._accepting is False and supervisor._session is None
                            and supervisor._active_model_id is None
                            and supervisor._active_invocation_key is None)
            except Exception as error:
                cleanup_errors.append(error)
        if cleanup_errors:
            # Preserve actual cleanup exceptions and any original test failure as context.
            raise ExceptionGroup('CPU approval smoke cleanup could not be proved', cleanup_errors)
