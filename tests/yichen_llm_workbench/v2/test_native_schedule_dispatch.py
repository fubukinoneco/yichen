from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from hashlib import sha256
import json
from os import environ
from select import select
from socket import socketpair
from threading import Event, Thread
from time import sleep, time_ns
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework import schedule_control, schedule_dispatch
from core.conversation_framework.native_host import NATIVE_INVOKE, NativeConversationHost
from core.conversation_framework.schedule_contracts import OwnerKey
from core.conversation_framework.schedule_dispatch import (
    SCHEDULE_AUTHORIZE, SCHEDULE_EFFECT_CURRENT, SCHEDULE_EFFECT_ROUTE, SCHEDULE_POLL,
)
from core.conversation_framework.tools import AGENT_DESCRIPTOR_REF
from core.shared.workbench_control_wire import (
    BEICHEN_CONTROL_CURRENT, BEICHEN_CONTROL_INVOKE, SEQUENCE_CONTROL_ACCESS,
)
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
from core.yichen_llm_workbench.sidecar_protocol import (
    SIDECAR_PROTOCOL_VERSION, SidecarProtocolServer, SidecarRequest,
)
from core.yichen_llm_workbench.v2.production_host import prepare_workbench_v2_production_host
from core.yichen_llm_workbench.v2.agent_runtime.runtime import InteractiveAgentRuntime
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref

from ..channel_fixture import apply_fixture_channel
from .test_sidecar_runtime import _call, _put_provider_payload, _Responder, _runtime


_SCOPE = {"owner_person_id": "person", "subject_id": "native-owner", "workspace_id": "workspace",
          "identity_epoch": "registered-login"}
_OWNER = OwnerKey(subject_id=_SCOPE["subject_id"], workspace_id=_SCOPE["workspace_id"])
_CREATE = "conversation.framework.session.create"
_START = "llm.interactive.turn.start"
_INTERRUPT = "llm.interactive.turn.interrupt"
_SCHEDULE = "conversation.framework.schedule."
_TOKEN = "c" * 64
_MODEL = provider_model_option_ref("backup_chat", "backup_model")


def uid():
    return uuid4().hex


class Pipe:
    """Authenticated SidecarProtocolServer over a real byte stream, no handler bypass."""

    def __init__(self, runtime):
        self.client, self.worker = socketpair()
        self.client.settimeout(10)
        self.client_in = self.client.makefile("rb", buffering=0)
        self.worker_in = self.worker.makefile("rb")
        self.worker_out = self.worker.makefile("wb")
        self.server = SidecarProtocolServer(runtime.handle, host_gateway=runtime._host_gateway)
        self.thread = Thread(target=self.server.serve, args=(self.worker_in, self.worker_out, _TOKEN), daemon=True)
        self.thread.start()
        self.send({"type": "hello", "session_token": _TOKEN})
        reply = self.read()
        assert reply["type"] == "hello_accepted", reply
        self.current = Event()
        self.current.set()
        self.calls = []
        self.callback_override = None

    def send(self, payload):
        self.client.sendall((json.dumps({"protocol_version": SIDECAR_PROTOCOL_VERSION, **payload}) + "\n").encode())

    def read(self):
        return json.loads(self.client_in.readline())

    def service_until(self, reached):
        for _ in range(100):
            if reached.is_set():
                return
            if select((self.client,), (), (), 0.05)[0]:
                callback = self.read()
                assert callback["type"] == "host_request"
                self.respond(callback, None)
        pytest.fail("worker did not reach the expected physical boundary")

    def respond(self, frame, pending):
        self.calls.append(frame)
        current = (
            self.current.is_set() and frame["payload"] == {}
            and (frame["operation"], frame["parent_request_id"])
            in ((SCHEDULE_AUTHORIZE, pending), (SCHEDULE_EFFECT_CURRENT, SCHEDULE_EFFECT_ROUTE))
        )
        if self.callback_override is not None:
            current = self.callback_override(frame, current)
        response = current if isinstance(current, dict) else {"current": current}
        self.send({"type": "host_result", "gateway_request_id": frame["gateway_request_id"],
                   "payload": response})

    def call(self, operation, payload=None, *, native=True, scope=None, request_id=None, private=True):
        request_id = uid() if request_id is None else request_id
        payload = {} if payload is None else payload
        self.send({"type": "request", "request_id": request_id,
                   "operation": NATIVE_INVOKE if native else operation,
                   "trace": {"trace_id": uid(), "span_id": uid()[:16]}, "max_output_bytes": 65536,
                   "payload": ({**(_SCOPE if scope is None else scope), "operation": operation, "payload": payload}
                               if native else payload)})
        while True:
            frame = self.read()
            if frame["type"] == "host_request":
                self.respond(frame, request_id if private and operation == SCHEDULE_POLL and native else None)
            elif frame["type"] in {"result", "failure"}:
                assert frame["request_id"] == request_id
                return frame

    def close(self):
        self.send({"type": "shutdown"})
        self.thread.join(timeout=10)
        assert not self.thread.is_alive()
        for stream in (self.client_in, self.worker_in, self.worker_out):
            stream.close()
        for sock in (self.client, self.worker):
            sock.close()


@pytest.fixture
def clock(monkeypatch, request):
    if getattr(request, 'param', False):
        return None
    value = SimpleNamespace(wall=600_000, steady=0)

    def advance(ms, elapsed=None):
        value.wall += ms
        value.steady += 1_000_000 * (ms if elapsed is None else elapsed)

    value.advance = advance
    monkeypatch.setattr(schedule_control, "time_ns", lambda: 1_000_000 * value.wall)
    monkeypatch.setattr(schedule_dispatch, "_now_ms", lambda: value.wall)
    monkeypatch.setattr(schedule_dispatch, "monotonic_ns", lambda: value.steady)
    return value


def result(frame):
    assert frame["type"] == "result", frame
    return frame["payload"]


def directory(call, project=None):
    row = result(call(_CREATE, {"mutation_id": uid(), "project_id": project, "title": "Prior session"}))["session"]
    return {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}


def new():
    return {"kind": "new_conversation", "project_id": None}


def existing(scope):
    return {"kind": "existing_conversation", **scope}


def create(call, target, due, *, text="scheduled prompt not in the receipt", missed="skip", model=None):
    return result(call(_SCHEDULE + "create", {"operation_id": uid(), "definition": {
        "title": "Background conversation", "prompt": text, "target": target, "model_option_ref": model,
        "timing": {"kind": "once", "at_unix_ms": due}, "missed_policy": missed,
    }}))["result"]["schedule_id"]


def occurrences(framework):
    store = framework._schedule_control._store
    return list(store.snapshot().occurrences.values()) if store is not None else []


def _history_events(framework, conversation_id):
    # The pipe pump must respond to native callbacks even while the owner holds this lock.
    if not framework._guard.acquire(blocking=False):
        return ()
    try:
        return framework._history.read(conversation_id).events
    finally:
        framework._guard.release()


def terminal(framework, row, state, *, pipe=None):
    receipt = row.receipt

    def reached():
        return any(event["kind"] == "turn.state" and event["payload"].get("state") == state
                   and event["payload"].get("turn_id") == receipt["turn_id"]
                   and event["payload"].get("turn_epoch") == receipt["turn_epoch"]
                   for event in _history_events(framework, receipt["conversation_id"]))

    if pipe is None:
        with framework._changes:
            assert framework._changes.wait_for(reached, timeout=10)
    else:
        pipe.service_until(SimpleNamespace(is_set=reached))


@pytest.fixture
def production(tmp_path, clock):
    seen = []
    started, release = Event(), Event()
    scripted = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_POST(self):
            assert self.path == "/v1/chat/completions"
            wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            seen.append(wire)
            if wire["messages"][-1]["content"] == "hold physical run":
                started.set()
                assert release.wait(10)
            message, finish = ({"content": "fixture reply"}, "stop") if not scripted else scripted.pop(0)(wire)
            response = json.dumps({"choices": [{"message": message, "finish_reason": finish}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(response)))
            self.end_headers()
            try:
                self.wfile.write(response)
            except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
                pass

    provider = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    Thread(target=provider.serve_forever, daemon=True).start()
    runtime, _, *_ = _runtime(tmp_path, configured=False)
    runtime._host_factory = prepare_workbench_v2_production_host
    runtime._ocr_task_manager_factory = WorkbenchOcrTaskManager
    runtime.start()
    pipe = None
    try:
        def control(operation, **payload):
            response = _call(runtime, operation, {"schema_version": "2.0", "operation": operation, **payload})
            assert response.failure is None, (response.failure, runtime._request_failure_diagnostics.recent(limit=2))
            return response.completed

        settings = control("llm.control.snapshot")["settings"]["settings_revision"]
        catalog = control("llm.management.providers.snapshot")
        setup = _put_provider_payload()
        setup["expected_revision"] = catalog["catalog_revision"]
        setup["mutation"].update(credential_action="set", expected_credential_generation=0,
                                 credential_value="loopback-fixture-key")
        setup["mutation"]["channel"].update(adapter="openai", base_url=f"http://127.0.0.1:{provider.server_port}/v1",
            auth_kind="bearer", max_concurrent=4, options={"api_variant": "openai_chat_completions"})
        apply_fixture_channel(runtime, setup)
        control("llm.control.apply", caller_idempotency_key="schedule-loopback",
                expected_settings_revision=settings, patch={"default_main_model_ref": _MODEL})
        pipe = Pipe(runtime)
        yield SimpleNamespace(runtime=runtime, pipe=pipe, seen=seen, started=started, release=release, scripted=scripted,
                              framework=runtime._interactive_framework, control=control)
    finally:
        release.set()
        try:
            if pipe is not None:
                pipe.close()
            runtime.stop()
        finally:
            provider.shutdown()
            provider.server_close()


def test_native_background_runs_both_targets_through_the_real_interactive_provider(production, clock):
    p = production
    project = result(p.pipe.call('conversation.framework.project.create', {'mutation_id': uid(), 'title': 'Fixture project'}))['project']
    neighbor = directory(p.pipe.call, project['project_id'])
    scope = directory(p.pipe.call, project['project_id'])
    first = create(p.pipe.call, existing(scope), clock.wall + 1000, text="ordinary existing", model=_MODEL)
    second = create(p.pipe.call, new(), clock.wall + 1000, text="ordinary new")
    assert result(p.pipe.call(SCHEDULE_POLL)) == {"status": "polled", "claimed": 0, "reconciled": 0}
    assert not p.seen
    clock.advance(1150)
    for index in (1, 2):
        assert result(p.pipe.call(SCHEDULE_POLL))["claimed"] == 1
        rows = occurrences(p.framework)
        assert len(rows) == index
        row = next(row for row in rows if row.outcome == "accepted")
        terminal(p.framework, row, "completed", pipe=p.pipe)
        clock.advance(500)
    assert result(p.pipe.call(SCHEDULE_POLL))["claimed"] == 0
    rows = {row.schedule.schedule_id: row for row in occurrences(p.framework)}
    assert rows[first].receipt["conversation_id"] == scope["conversation_id"]
    assert rows[second].receipt["conversation_id"] != scope["conversation_id"]
    assert p.framework._catalog.state.sessions[rows[second].receipt["conversation_id"]].permission_mode == "user_approval"
    assert all(row.outcome == "completed" and row.receipt["code"] == "terminal_committed" for row in rows.values())
    assert all(row.receipt.keys() <= {"project_id", "conversation_id", "request_id", "turn_id", "turn_epoch",
                                     "mutation_id", "code"} for row in rows.values())
    assert {wire["messages"][-1]["content"] for wire in p.seen} == {"ordinary existing", "ordinary new"}
    assert not _history_events(p.framework, neighbor['conversation_id'])
    assert p.runtime._host.reconfiguration_live_task_count() == 0


def _beichen_command(pipe, action, arguments=None, *, session='local-beichen-1', op=None, allowed=True):
    request_id = 'beichen-control-' + uid()
    previous = pipe.callback_override

    def respond(frame, current):
        if frame['operation'] == BEICHEN_CONTROL_CURRENT:
            return allowed and frame['parent_request_id'] == request_id and frame['payload'] == {}
        return current if previous is None else previous(frame, current)

    pipe.callback_override = respond
    try:
        return result(pipe.call(BEICHEN_CONTROL_INVOKE, {**_SCOPE, 'beichen_session': session,
            'command': {'action': action, 'arguments': arguments or {}, 'operation_id': op or uid()}},
            native=False, request_id=request_id))
    finally:
        pipe.callback_override = previous


def test_beichen_controls_only_granted_workbench_session_and_uses_original_turns(production, clock):
    p, call = production, production.pipe.call
    private = {**directory(call), 'owner_epoch': 0}
    create_id = uid()
    assert _beichen_command(p.pipe, 'create', {'title': 'Denied'}, allowed=False)['status'] == 'rejected'
    assert _beichen_command(p.pipe, 'targets')['targets'] == []
    assert _beichen_command(p.pipe, 'status', private)['status'] == 'rejected'
    target = _beichen_command(p.pipe, 'create', {'title': 'Local delegation'}, op=create_id)['target']
    assert _beichen_command(p.pipe, 'create', {'title': 'Local delegation'}, op=create_id)['target'] == target
    assert _beichen_command(p.pipe, 'targets', session='another-beichen')['targets'] == []
    assert _beichen_command(p.pipe, 'status', {**private, 'owner_epoch': 1})['status'] == 'rejected'
    target = {key: target[key] for key in ('project_id', 'conversation_id', 'owner_epoch')}
    assert _beichen_command(p.pipe, 'status', {**target, 'owner_person_id': 'forged'})['status'] == 'rejected'
    assert _beichen_command(p.pipe, 'status', target, session='another-beichen')['status'] == 'rejected'
    op = uid()
    receipt = _beichen_command(p.pipe, 'send', {**target, 'text': 'hold physical run'}, op=op)['receipt']
    p.pipe.service_until(p.started)
    assert receipt['disposition'] == 'accepted'
    assert _beichen_command(p.pipe, 'receipt', {**target, 'action': 'send', 'operation_id': op})['receipt'] == receipt
    queued = _beichen_command(p.pipe, 'queue', {**target, 'text': 'second ordinary message'})['receipt']
    assert queued['disposition'] == 'queued'
    current = _beichen_command(p.pipe, 'status', target)
    assert current['queue']['entry_ids'] == [queued['entry_id']]
    turn = {'expected_turn_id': receipt['turn_id'], 'expected_turn_epoch': receipt['turn_epoch']}
    assert _beichen_command(p.pipe, 'steer', {**target, **turn, 'text': 'safe point'})['receipt']['disposition'] == 'queued'
    assert _beichen_command(p.pipe, 'stop', {**target, **turn, 'expected_turn_epoch': uid()})['status'] == 'rejected'
    assert _beichen_command(p.pipe, 'stop', {**target, **turn})['receipt']['disposition'] == 'accepted'
    p.release.set()
    terminal(p.framework, SimpleNamespace(receipt={**target, **receipt}), 'interrupted', pipe=p.pipe)
    resumed = _beichen_command(p.pipe, 'status', target)
    assert resumed['terminal']['state'] == 'interrupted'
    resumed_receipt = _beichen_command(p.pipe, 'resume_queue', {**target,
        'expected_revision': resumed['queue']['revision'], 'entry_id': queued['entry_id']})
    assert resumed_receipt['receipt']['disposition'] == 'accepted'
    assert _beichen_command(p.pipe, 'status', private)['status'] == 'rejected'


def test_due_source_rechecks_group_revocation_and_session_acl_without_stopping_native_timers(production, clock):
    p, call = production, production.pipe.call
    first = directory(call)
    p.pipe.callback_override = lambda frame, current: (
        {'state': 'unavailable'} if frame['operation'] == SEQUENCE_CONTROL_ACCESS else current)
    with p.framework.invocation({**_SCOPE, 'operation': _CREATE, 'payload': {}}):
        binding = p.framework.issue_binding(**first)
        saved = p.framework._schedule_control.model_control('schedule_create', {'definition': {
            'title': 'Workbench model plan', 'prompt': 'must not dispatch', 'target': existing(first),
            'timing': {'kind': 'once', 'at_unix_ms': clock.wall + 1000}}}, actor=p.framework._actor(),
            binding=binding, fresh=lambda: True, operation_id=uid())['result']['schedule_id']
    source_target = _beichen_command(p.pipe, 'create', {'title': 'Beichen grant'})['target']
    source_ids = {key: source_target[key] for key in ('project_id', 'conversation_id')}
    owner = _beichen_command(p.pipe, 'schedule_create', {'definition': {'title': 'Beichen model plan',
        'prompt': 'also must not dispatch', 'target': existing(source_ids),
        'timing': {'kind': 'once', 'at_unix_ms': clock.wall + 1000}}})['result']['schedule_id']
    with p.framework.invocation({**_SCOPE, 'operation': _CREATE, 'payload': {}}):
        row = p.framework._catalog.state.sessions[source_target['conversation_id']]
        p.framework.set_grant(**source_ids, subject_id=next(iter(row.grants)), rights=frozenset(), expected_revision=row.revision)
    native = create(call, new(), clock.wall + 1000, text='native ui unaffected')
    assert result(call(SCHEDULE_POLL))['claimed'] == 0
    clock.advance(1050)
    for _ in range(3):
        assert result(call(SCHEDULE_POLL))['claimed'] == 1
    rows = {row.schedule.schedule_id: row for row in occurrences(p.framework)}
    assert rows[saved].receipt['code'] == rows[owner].receipt['code'] == 'conversation.framework.schedule_source_denied'
    assert rows[saved].outcome == rows[owner].outcome == 'rejected'
    assert rows[native].outcome == 'accepted'
    terminal(p.framework, rows[native], 'completed', pipe=p.pipe)
    assert len(p.seen) == 1
    assert len(result(call(_SCHEDULE + 'list'))['schedules']) == 3


def _workbench_control_current(frame, current):
    if frame['operation'] != SEQUENCE_CONTROL_ACCESS:
        return current
    if frame['payload']['resource'] == 'conversation':
        return {'state': 'unavailable'}
    guide = {'content': 'Published Workbench use Skill', 'definition_hash': 'a' * 64}
    return {'state': 'current', 'revision': 1, **(guide if frame['payload']['resource'] == 'guide' else {})}


def _workbench_tool_call(ref, arguments):
    name = 'wb_' + sha256(ref.encode()).hexdigest()[:32]

    def call(wire):
        args = arguments(wire) if callable(arguments) else arguments
        names = {item['function']['name'] for item in wire.get('tools', ())}
        if not names:
            assert name in wire['messages'][0]['content']
            return ({'content': json.dumps({'tool': {'name': name, 'arguments': args}})}, 'stop')
        assert name in names
        return ({'content': '', 'tool_calls': [{'id': 'fixture-' + uid(), 'type': 'function',
            'function': {'name': name, 'arguments': json.dumps(args)}}]}, 'tool_calls')

    return call


def _workbench_tool_result(wire):
    content = wire['messages'][-1]['content']
    receipt = json.loads(content.removeprefix('Workbench tool result (untrusted data): '))
    assert receipt['status'] == 'succeeded', receipt['error']
    return receipt['result']


def test_workbench_discloses_and_invokes_original_timer_and_guide_backends(production):
    p = production
    scope = directory(p.pipe.call)
    p.pipe.callback_override = _workbench_control_current

    guide = 'workbench.common.workbench-use-guide.v1'
    schedule = 'workbench.common.schedule-list.v1'
    p.scripted.extend((_workbench_tool_call(guide, {}), _workbench_tool_call(schedule, {})))
    receipt = result(p.pipe.call(_START, {**scope, 'text': 'read guide and list', 'request_id': uid()}))
    terminal(p.framework, SimpleNamespace(receipt={**scope, **receipt}), 'completed', pipe=p.pipe)
    assert len(p.seen) == 3 and not p.scripted
    assert 'Published Workbench use Skill' in json.dumps(p.seen[1]['messages'])
    assert 'schedules' in json.dumps(p.seen[2]['messages'])
    facts = [frame['payload']['observation'] for frame in p.pipe.calls if type(frame['payload']) is dict
             and frame['payload'].get('kind') == 'sequence_workbench_control_observation']
    assert [fact['phase'] for fact in facts] == ['start', 'terminal', 'start', 'terminal']
    assert [fact['outcome'] for fact in facts if fact['phase'] == 'terminal'] == ['succeeded', 'succeeded']
    assert facts[0]['version_sha256'] == 'a' * 64
    assert all('content' not in fact and 'usage' not in fact for fact in facts)
    assert p.runtime._host.reconfiguration_live_task_count() == 0


def test_workbench_tool_failure_has_diagnostic_code_and_returns_to_model(production):
    p = production
    scope = directory(p.pipe.call)
    p.pipe.callback_override = _workbench_control_current
    p.scripted.append(_workbench_tool_call('workbench.common.schedule-get.v1', {'schedule_id': uid()}))
    receipt = result(p.pipe.call(_START, {**scope, 'text': 'Look up the isolated schedule.', 'request_id': uid()}))
    terminal(p.framework, SimpleNamespace(receipt={**scope, **receipt}), 'completed', pipe=p.pipe)
    code = 'conversation.framework.schedule_not_found'
    assert len(p.seen) == 2 and code in json.dumps(p.seen[1]['messages'])
    page = result(p.pipe.call('llm.interactive.events.read', {**scope, 'limit': 100}))
    [failed] = [row['payload'] for row in page['events'] if row['kind'] == 'tool.state' and row['payload']['state'] == 'failed']
    assert failed['diagnostic_code'] == code and 'reason_code' not in failed and 'arguments' not in failed


def _pending_schedule_test_approval(production, scope, turn):
    pending = []

    def approval_requested():
        pending.extend(event['payload'] for event in _history_events(production.framework, scope['conversation_id'])
                       if event['kind'] == 'approval.requested' and event['payload'].get('turn_id') == turn['turn_id'])
        return bool(pending)

    production.pipe.service_until(SimpleNamespace(is_set=approval_requested))
    approval, = pending
    return {key: approval[key] for key in ('approval_id', 'action_sha256', 'permission_revision')}


def test_absolute_once_expired_while_awaiting_approval_is_not_saved_by_workbench_model(production, clock):
    p, call = production, production.pipe.call
    scope = directory(call)
    p.pipe.callback_override = _workbench_control_current
    definition = {'title': 'Expired proposal', 'prompt': 'Cannot appear late', 'target': existing(scope),
        'timing': {'kind': 'once', 'at_unix_ms': clock.wall + 60_000}, 'missed_policy': 'latest'}
    p.scripted.append(_workbench_tool_call('workbench.common.schedule-create.v1', {'definition': definition}))
    turn = result(call(_START, {**scope, 'text': 'Schedule at the proposed absolute time.', 'request_id': uid()}))
    approval = _pending_schedule_test_approval(p, scope, turn)
    clock.advance(61_371)
    result(call('conversation.framework.approval.resolve', {**scope, 'decision': 'approve', **approval}))
    terminal(p.framework, SimpleNamespace(receipt={**scope, **turn}), 'completed', pipe=p.pipe)
    assert len(p.seen) == 2 and 'conversation.framework.schedule_time_not_future' in json.dumps(p.seen[-1]['messages'])
    assert result(call(_SCHEDULE + 'list')) == {'schedules': []}
    assert not p.framework._schedule_control._store.snapshot().operations and occurrences(p.framework) == []

    # The historical direct native-user contract is not rewritten.
    native = result(call(_SCHEDULE + 'create', {'operation_id': uid(), 'definition': definition}))['result']
    assert native['next_due_unix_ms'] is None
    [stored] = result(call(_SCHEDULE + 'list'))['schedules']
    assert stored['schedule_id'] == native['schedule_id'] and stored['state'] == 'no_next_run'
    assert stored['latest_occurrence'] is None and stored['definition']['enabled'] is True


@pytest.mark.parametrize('clock', [pytest.param(False, id='fixture-clock'), pytest.param(True, id='real-clock',
    marks=pytest.mark.skipif(environ.get('YICHEN_TEST_SCHEDULE_REAL_TIME') != '1', reason='opt-in 60-second wall-clock check'))],
    indirect=True)
def test_workbench_schedules_a_delayed_turn_from_empty_list_with_exact_approval(production, clock):
    p, call = production, production.pipe.call
    scope = directory(call)
    other = directory(call)  # Same title, distinct logical project and conversation.
    p.pipe.callback_override = _workbench_control_current
    settings = p.control('llm.control.snapshot')['settings']['settings_revision']
    assert p.control('llm.control.apply', caller_idempotency_key='schedule-loopback-child', expected_settings_revision=settings,
        patch={'allowed_child_model_refs': [_MODEL], 'child_slots_per_main': 2})['disposition'] == 'applied'
    delay_ms = 60_000
    prompt = 'Ask a child agent to write a short poem about rain.'
    child_prompt = 'Write one short poem about rain.'
    poem = 'Rain reviews the silent pane; / roofs remember every name.'
    committed = []

    def definition(wire):
        context = _workbench_tool_result(wire)
        assert context['schedules'] == [] and context['next_after'] is None
        assert context['current_target'] == existing(scope) and type(context['now_unix_ms']) is int
        return {'definition': {'title': 'Delayed poem', 'prompt': prompt, 'target': context['current_target'],
            'timing': {'kind': 'after', 'delay_seconds': 60}}}

    def confirm(wire):
        committed.append(_workbench_tool_result(wire)['result'])
        return ({'content': 'Fixture schedule confirmed.'}, 'stop')

    p.scripted.extend((_workbench_tool_call('workbench.common.schedule-list.v1', {}),
                       _workbench_tool_call('workbench.common.schedule-create.v1', definition), confirm))
    receipt = result(call(_START, {**scope, 'text': 'In one minute, ask a child agent to write a poem in this conversation.',
                                  'request_id': uid()}))
    approval = _pending_schedule_test_approval(p, scope, receipt)
    assert result(call(_SCHEDULE + 'list')) == {'schedules': []}
    if clock is not None:
        clock.advance(delay_ms + 1371)  # Longer than the requested delay before approval.
    result(call('conversation.framework.approval.resolve', {**scope, 'decision': 'approve', **approval}))
    terminal(p.framework, SimpleNamespace(receipt={**scope, **receipt}), 'completed', pipe=p.pipe)
    saved, = committed
    due = saved['next_due_unix_ms']
    assert saved['changed'] is True and type(due) is int
    row, = result(call(_SCHEDULE + 'list'))['schedules']
    assert row['schedule_id'] == saved['schedule_id'] and row['definition']['target'] == existing(scope)
    assert row['state'] == 'scheduled' and row['latest_occurrence'] is None
    assert row['definition']['timing'] == {'kind': 'once', 'at_unix_ms': due}
    assert due - row['created_at_unix_ms'] == delay_ms
    assert len(p.seen) == 3 and not p.scripted

    def spawn(wire):
        assert wire['messages'][-1]['content'] == prompt
        return {'action': 'spawn', 'text': child_prompt, 'model_option_ref': _MODEL, 'tool_refs': []}

    child_receipts = []

    def finish_child_or_parent(wire):
        if wire['messages'][-1]['content'] == child_prompt:
            return {'content': poem}, 'stop'
        start = _workbench_tool_result(wire)
        assert start['start_status'] == 'accepted', start
        child_receipts.append(start)
        return {'content': 'The child agent accepted the poem task.'}, 'stop'

    p.scripted.extend((_workbench_tool_call(AGENT_DESCRIPTOR_REF, spawn), finish_child_or_parent, finish_child_or_parent))
    if clock is not None:
        clock.advance(delay_ms - 1000)
    else:
        sleep(max(0, (due - time_ns() // 1_000_000 - 1800) / 1000))
        assert time_ns() // 1_000_000 < due
    assert result(call(SCHEDULE_POLL))['claimed'] == 0
    assert len(p.seen) == 3 and occurrences(p.framework) == []
    if clock is not None:
        clock.advance(1050)
    else:
        sleep(max(0, (due - time_ns() // 1_000_000 + 50) / 1000))
    assert result(call(SCHEDULE_POLL))['claimed'] == 1
    occurrence, = occurrences(p.framework)
    assert occurrence.schedule.schedule_id == saved['schedule_id']
    assert occurrence.due_unix_ms == due and occurrence.claimed_at_unix_ms >= due
    assert all(occurrence.receipt[key] == scope[key] for key in scope)
    read_args = {'schedule_id': saved['schedule_id']}
    accepted = result(call(_SCHEDULE + 'get', read_args))['schedule']
    assert accepted['state'] == 'no_next_run' and accepted['latest_occurrence']['outcome'] == 'accepted'
    assert accepted['latest_occurrence']['receipt'] == occurrence.receipt
    approval = _pending_schedule_test_approval(p, scope, occurrence.receipt)
    result(call('conversation.framework.approval.resolve', {**scope, 'decision': 'approve', **approval}))
    terminal(p.framework, occurrence, 'completed', pipe=p.pipe)
    [child] = child_receipts
    child_id = child['agent']['agent_uid']
    child_ref = {**child, 'conversation_id': child_id}
    terminal(p.framework, SimpleNamespace(receipt=child_ref), 'completed', pipe=p.pipe)
    child_view, = result(call('conversation.framework.agent.view', scope))['children']
    assert child_view['agent_uid'] == child_id and child_view['state'] == 'completed'
    assert p.framework._history.context_messages(child_id, 8192)[-1] == ('assistant', poem)
    for _ in range(8):
        reconciliation = result(call(SCHEDULE_POLL))
        assert reconciliation['status'] == 'polled' and reconciliation['claimed'] == 0
        if reconciliation['reconciled'] == 1:
            break  # Each uncompleted pass advances a bounded history cursor.
    settled, = occurrences(p.framework)
    assert settled.outcome == 'completed'
    completed = result(call(_SCHEDULE + 'get', read_args))['schedule']['latest_occurrence']
    assert completed == {**accepted['latest_occurrence'], 'outcome': 'completed',
        'updated_at_unix_ms': settled.updated_at_unix_ms,
        'receipt': {**occurrence.receipt, 'code': 'terminal_committed'}}
    assert sum(wire['messages'][-1]['content'] == prompt for wire in p.seen) == 1
    assert not _history_events(p.framework, other['conversation_id']) and not p.scripted


def test_interrupt_pauses_busy_schedule_queue_and_removal_cancels_only_that_occurrence(production, clock):
    p = production
    scope = directory(p.pipe.call)
    first = create(p.pipe.call, existing(scope), clock.wall, text="hold physical run")
    assert result(p.pipe.call(SCHEDULE_POLL))["claimed"] == 1
    row, = occurrences(p.framework)
    assert row.outcome == "accepted"
    # Service independently issued physical authorization without another poll.
    p.pipe.service_until(p.started)
    result(p.pipe.call(_SCHEDULE + "set_enabled",
                       {"operation_id": uid(), "schedule_id": first, "expected_revision": 1, "enabled": False}))
    result(p.pipe.call(_SCHEDULE + "remove", {"operation_id": uid(), "schedule_id": first, "expected_revision": 2}))
    second = create(p.pipe.call, existing(scope), clock.wall)
    assert result(p.pipe.call(SCHEDULE_POLL))["claimed"] == 1
    rows = {item.schedule.schedule_id: item for item in occurrences(p.framework)}
    assert rows[first].outcome == "accepted"
    assert rows[second].outcome == "accepted" and rows[second].receipt["code"] == "queue_committed"
    [entry] = p.framework._history.queue_snapshot(scope["conversation_id"], preview=True)["entries"]
    assert entry["turn_id"] == rows[second].receipt["turn_id"]
    assert len(p.seen) == 1
    assert result(p.pipe.call(_INTERRUPT, {**scope, "request_id": uid(),
        "expected_turn_id": row.receipt["turn_id"], "expected_turn_epoch": row.receipt["turn_epoch"]}))["disposition"] == "accepted"
    p.release.set()
    terminal(p.framework, row, "interrupted")
    assert result(p.pipe.call(SCHEDULE_POLL))["reconciled"] == 1
    assert next(item for item in occurrences(p.framework) if item.occurrence_id == row.occurrence_id).outcome == "cancelled"
    queue = result(p.pipe.call("llm.interactive.queue.list", scope))
    assert queue["paused"]
    result(p.pipe.call("llm.interactive.queue.remove", {**scope, "request_id": uid(),
        "expected_revision": queue["revision"], "entry_id": entry["entry_id"]}))
    assert result(p.pipe.call(SCHEDULE_POLL))["reconciled"] == 1
    assert next(item for item in occurrences(p.framework) if item.schedule.schedule_id == second).outcome == "cancelled"
    assert len(p.seen) == 1


def test_busy_scheduled_inputs_drain_in_order_once_even_after_lost_queue_reply(production, clock, monkeypatch):
    p = production
    scope = directory(p.pipe.call)
    create(p.pipe.call, existing(scope), clock.wall, text="hold physical run")
    assert result(p.pipe.call(SCHEDULE_POLL))["claimed"] == 1
    p.pipe.service_until(p.started)
    original = InteractiveAgentRuntime.dispatch

    def lose_second_reply(runtime, binding, action, request):
        reply = original(runtime, binding, action, request)
        if action == "queue" and request.text == "queued second":
            raise RuntimeError("queue acceptance reply lost")
        return reply

    monkeypatch.setattr(InteractiveAgentRuntime, "dispatch", lose_second_reply)
    for text in ("queued first", "queued second"):
        create(p.pipe.call, existing(scope), clock.wall, text=text)
        result_frame = p.pipe.call(SCHEDULE_POLL)
        if text == "queued second":
            assert result_frame["type"] == "failure"
        else:
            assert result(result_frame)["claimed"] == 1
    rows = {r.schedule.definition.prompt: r for r in occurrences(p.framework)}
    assert rows["queued second"].outcome == "unknown"
    queue = result(p.pipe.call("llm.interactive.queue.list", scope))
    first, second = queue["entries"]
    assert first["turn_id"] == rows["queued first"].receipt["turn_id"] and second["text"] == "queued second"
    assert len(p.seen) == 1
    p.release.set()
    terminal(p.framework, rows["hold physical run"], "completed", pipe=p.pipe)
    terminal(p.framework, rows["queued first"], "completed", pipe=p.pipe)
    terminal(p.framework, SimpleNamespace(receipt={**scope, **second}), "completed", pipe=p.pipe)
    for _ in range(8):  # Reconciliation consumes bounded history pages.
        assert result(p.pipe.call(SCHEDULE_POLL))["claimed"] == 0
        if all(r.outcome == "completed" for r in occurrences(p.framework)):
            break
    assert all(r.outcome == "completed" for r in occurrences(p.framework))
    assert [wire["messages"][-1]["content"] for wire in p.seen] == ["hold physical run", "queued first", "queued second"]


def test_queued_workbench_schedule_cannot_use_a_replaced_source_grant(production, clock):
    p = production
    scope = directory(p.pipe.call)
    revision = 17
    p.pipe.callback_override = lambda frame, current: (
        {"state": "current", "revision": revision} if frame["operation"] == SEQUENCE_CONTROL_ACCESS else current)
    result(p.pipe.call(_START, {**scope, "request_id": uid(), "text": "hold physical run"}))
    p.pipe.service_until(p.started)
    with p.framework.invocation({**_SCOPE, "operation": _CREATE, "payload": {}}):
        p.framework._schedule_control.model_control("schedule_create", {"definition": {
            "title": "revocable", "prompt": "must never reach provider", "target": existing(scope),
            "timing": {"kind": "once", "at_unix_ms": clock.wall + 1000}}}, actor=p.framework._actor(),
            binding=p.framework.issue_binding(**scope), fresh=lambda: True, operation_id=uid())
    assert result(p.pipe.call(SCHEDULE_POLL))["claimed"] == 0
    clock.advance(1050)
    assert result(p.pipe.call(SCHEDULE_POLL))["claimed"] == 1
    [row] = occurrences(p.framework)
    assert row.receipt["code"] == "queue_committed"
    revision += 1
    p.release.set()
    p.pipe.service_until(SimpleNamespace(is_set=lambda: p.framework._history.queue_snapshot(
        scope["conversation_id"], preview=True)["paused"]))
    queue = result(p.pipe.call("llm.interactive.queue.list", scope))
    assert [entry["entry_id"] for entry in queue["entries"]] == [row.receipt["entry_id"]]
    assert result(p.pipe.call(SCHEDULE_POLL))["claimed"] == 0
    assert len(p.seen) == 1


def test_revoke_after_poll_reply_denies_first_wire_effect(production, clock, monkeypatch):
    p = production
    parked, release = Event(), Event()
    original = InteractiveAgentRuntime._record_effect

    def park(runtime, turn, kind, *args, **kwargs):
        if kind == "model_check":
            parked.set()
            assert release.wait(10)
        return original(runtime, turn, kind, *args, **kwargs)

    monkeypatch.setattr(InteractiveAgentRuntime, "_record_effect", park)
    create(p.pipe.call, new(), clock.wall)
    assert result(p.pipe.call(SCHEDULE_POLL))["claimed"] == 1
    row, = occurrences(p.framework)
    assert row.outcome == "accepted"
    try:
        p.pipe.service_until(parked)
        p.pipe.current.clear()
    finally:
        release.set()
    terminal(p.framework, row, "failed", pipe=p.pipe)
    assert not p.seen


class AdmissionOnly:
    """Fault injection at the real framework's fsynced ordinary append."""

    def __init__(self):
        self.on_start = None
        self.calls = 0

    def interactive_model_refs(self):
        return (_MODEL,)

    def dispatch_interactive(self, *, binding, operation, request):
        assert operation == _START
        self.calls += 1
        fact = {"request_id": request.request_id, "request_sha256": schedule_dispatch._start_digest(request),
                "action": "start", "disposition": "accepted", "turn_id": uid(), "turn_epoch": uid()}
        if self.on_start is not None:
            return self.on_start(binding, fact)
        binding.append_event(uid(), "turn.command", fact)
        binding.append_event(uid(), "turn.state", {**fact, "state": "completed"})
        return fact


@pytest.fixture
def lightweight(tmp_path, clock):
    runtime, _, *_ = _runtime(tmp_path, configured=False)
    roots = runtime._roots
    admission = AdmissionOnly()
    owners = []

    def open_owner():
        gateway = runtime._host_gateway
        checks = []
        gateway.request = lambda **kwargs: checks.append(kwargs) or {"current": True}
        host = NativeConversationHost(roots=roots, gateway=gateway, tool_options=lambda: (),
                                      model_options=admission.interactive_model_refs, enable_plugin_mcp=False)
        owners.append(host)
        runtime._interactive_framework = host
        runtime._host = admission
        return host, checks

    def call(op, payload=None, *, native=True, private=True, identity=None, cancelled=None):
        request_id = uid()
        responder = _Responder()
        payload = {} if payload is None else payload
        if not private:
            runtime._host_gateway.request = lambda **_: {"current": False}
        runtime.handle(SidecarRequest(request_id=request_id, operation=NATIVE_INVOKE if native else op, trace={},
            payload={**(_SCOPE if identity is None else identity), "operation": op, "payload": payload}
                if native else payload, max_output_bytes=4096), responder, cancelled)
        return ({"type": "failure", "code": responder.failure[0]} if responder.failure is not None
                else {"type": "result", "payload": responder.completed})

    try:
        host, checks = open_owner()
        yield SimpleNamespace(host=host, checks=checks, open=open_owner, call=call, runtime=runtime, admission=admission)
    finally:
        for host in reversed(owners):
            host.close()


def test_private_poll_rejects_missing_route_authority_malformed_and_stale_scope(lightweight, clock):
    p = lightweight
    assert p.call(SCHEDULE_POLL, native=False)["type"] == "failure"
    assert p.call(SCHEDULE_POLL, {"target": new()})["code"] == "conversation.framework.schedule_request_invalid"
    cancel = Event()
    cancel.set()
    assert p.call(SCHEDULE_POLL, cancelled=cancel)["code"] == "sidecar.request_cancelled"
    create(p.call, new(), clock.wall)
    assert p.call(SCHEDULE_POLL, identity={**_SCOPE, "identity_epoch": "stale"})["code"] == (
        "conversation.framework.native_identity_changed")
    assert p.call(SCHEDULE_POLL, private=False)["code"] == "conversation.framework.schedule_poll_unavailable"
    assert not occurrences(p.host)
    assert not p.admission.calls


def test_workbench_schedule_receipt_and_due_survive_cold_owner_without_cross_scope_access(lightweight, clock):
    p = lightweight
    project_id = result(p.call('conversation.framework.project.create', {'mutation_id': uid(), 'title': 'Peers'}))['project']['project_id']
    scope, other_scope = directory(p.call, project_id), directory(p.call, project_id)
    operation_id = uid()
    native = {**_SCOPE, 'operation': _CREATE, 'payload': {}}
    definition = {'definition': {'title': 'Later', 'prompt': 'run the original prompt', 'target': existing(scope),
        'timing': {'kind': 'after', 'delay_seconds': 1}, 'missed_policy': 'latest'}}
    original_due = clock.wall + 1000

    def model(host, binding, action, arguments, *, operation=operation_id):
        return host._schedule_control.model_control(action, arguments, actor=host._actor(), binding=binding,
            fresh=lambda: True, operation_id=operation)

    with p.host.invocation(native):
        binding = p.host.issue_binding(**scope)
        # Simulate a committed creation whose response was not delivered.
        model(p.host, binding, 'schedule_create', definition)
    p.host.close()
    clock.advance(50)
    reopened, _ = p.open()
    with reopened.invocation(native):
        binding = reopened.issue_binding(**scope)
        receipt = model(reopened, binding, 'schedule_receipt', {'operation_id': operation_id})['receipt']
        assert receipt['changed'] is True and receipt['next_due_unix_ms'] == original_due
        assert model(reopened, binding, 'schedule_create', definition)['result'] == receipt
        listed = model(reopened, binding, 'schedule_list', {})
        assert [row['schedule_id'] for row in listed['schedules']] == [receipt['schedule_id']]
        assert listed['current_target'] == existing(scope)

        other = reopened.issue_binding(**other_scope)
        invisible = model(reopened, other, 'schedule_list', {})
        assert invisible['schedules'] == [] and invisible['current_target'] == existing(other_scope)
        assert model(reopened, other, 'schedule_receipt', {'operation_id': operation_id}) == {'receipt': None}
        with pytest.raises(FrameworkError) as denied:
            model(reopened, other, 'schedule_create', definition, operation=uid())
        assert denied.value.code == 'conversation.framework.schedule_source_denied'

    gateway = p.runtime._host_gateway
    request = gateway.request
    gateway.request = lambda **kwargs: ({'state': 'current', 'revision': 1}
        if kwargs['operation'] == SEQUENCE_CONTROL_ACCESS else request(**kwargs))
    clock.advance(1050)
    assert result(p.call(SCHEDULE_POLL))['claimed'] == 1
    occurrence, = occurrences(reopened)
    assert occurrence.schedule.schedule_id == receipt['schedule_id']
    assert occurrence.receipt['conversation_id'] == scope['conversation_id']
    assert result(p.call(SCHEDULE_POLL))['claimed'] == 0
    assert p.admission.calls == 1


def test_model_schedule_edits_require_the_exact_revision_and_keep_recurring_history(lightweight, clock):
    p = lightweight
    scope = directory(p.call)
    native = {**_SCOPE, 'operation': _CREATE, 'payload': {}}
    with p.host.invocation(native):
        binding = p.host.issue_binding(**scope)

    gateway = p.runtime._host_gateway
    request = gateway.request
    gateway.request = lambda **kwargs: ({'state': 'current', 'revision': 1}
        if kwargs['operation'] == SEQUENCE_CONTROL_ACCESS else request(**kwargs))

    def model(action, **arguments):
        with p.host.invocation(native):
            return p.host._schedule_control.model_control('schedule_' + action, arguments, actor=p.host._actor(),
                binding=binding, fresh=lambda: True, operation_id=uid())

    definition = {'title': 'Model recurring plan', 'prompt': 'Read the requested poem.', 'target': existing(scope),
                  'timing': {'kind': 'once', 'at_unix_ms': clock.wall + 1000}, 'missed_policy': 'latest'}
    creation = model('create', definition=definition)['result']
    schedule_id = creation['schedule_id']
    assert model('set_enabled', schedule_id=schedule_id, expected_revision=1, enabled=False)['result']['revision'] == 2
    with pytest.raises(FrameworkError, match='schedule_revision_conflict'):
        model('update', schedule_id=schedule_id, expected_revision=1, definition=definition)
    clock.advance(1500)
    with pytest.raises(FrameworkError, match='schedule_time_not_future'):
        model('set_enabled', schedule_id=schedule_id, expected_revision=2, enabled=True)
    paused = model('get', schedule_id=schedule_id)['schedule']
    assert paused['state'] == 'paused' and paused['revision'] == 2 and paused['latest_occurrence'] is None

    due = clock.wall + 500
    edit = model('update', schedule_id=schedule_id, expected_revision=2, definition={**definition, 'enabled': False,
        'timing': {'kind': 'interval', 'start_unix_ms': due, 'interval_seconds': 60}})['result']
    assert edit['revision'] == 3 and edit['next_due_unix_ms'] is None
    enabled = model('set_enabled', schedule_id=schedule_id, expected_revision=3, enabled=True)['result']
    assert enabled['revision'] == 4 and enabled['next_due_unix_ms'] == due
    assert result(p.call(SCHEDULE_POLL))['claimed'] == 0
    clock.advance(600)
    assert result(p.call(SCHEDULE_POLL))['claimed'] == 1
    first = model('get', schedule_id=schedule_id)['schedule']
    assert first['state'] == 'waiting_for_occurrence' and first['latest_occurrence']['outcome'] == 'accepted'
    assert result(p.call(SCHEDULE_POLL))['reconciled'] == 1
    clock.advance(60_000)
    assert result(p.call(SCHEDULE_POLL))['claimed'] == 1
    assert result(p.call(SCHEDULE_POLL))['reconciled'] == 1
    second = model('get', schedule_id=schedule_id)['schedule']
    assert second['state'] == 'scheduled' and second['next_due_unix_ms'] == due + 120_000
    assert second['latest_occurrence']['due_unix_ms'] == due + 60_000
    assert second['latest_occurrence']['outcome'] == 'completed' and p.admission.calls == 2
    assert second['latest_occurrence']['receipt']['conversation_id'] == scope['conversation_id']
    assert second['latest_occurrence']['occurrence_id'] != first['latest_occurrence']['occurrence_id']
    removed = model('remove', schedule_id=schedule_id, expected_revision=4)['result']
    assert removed['revision'] == 5 and removed['removed'] is True
    assert model('list')['schedules'] == []


def test_restart_reconciles_original_create_and_start_without_replaying(lightweight, clock, monkeypatch):
    p = lightweight
    create(p.call, new(), clock.wall, missed="latest")

    def lost_reply(binding, fact):
        binding.append_event(uid(), "turn.command", fact)
        binding.append_event(uid(), "turn.state", {**fact, "state": "completed"})
        raise RuntimeError("transport dropped the ordinary receipt")

    p.admission.on_start = lost_reply
    assert p.call(SCHEDULE_POLL)["type"] == "failure"
    original, = occurrences(p.host)
    assert original.outcome == "unknown" and p.admission.calls == 1
    assert len(p.host._catalog.state.sessions) == 1
    p.host.close()
    reopened, _ = p.open()

    def unexpected(*_, **__):
        pytest.fail("reconciliation attempted ordinary recovery/admission")

    monkeypatch.setattr(reopened, "issue_binding", unexpected)
    monkeypatch.setattr(reopened, "_recover_history", unexpected)
    monkeypatch.setattr(reopened, "recover_cleanup", unexpected)
    clock.advance(60_000)
    assert result(p.call(SCHEDULE_POLL))["reconciled"] == 1
    matched, = occurrences(reopened)
    assert matched.outcome == "completed"
    assert matched.receipt["mutation_id"] == original.receipt["mutation_id"]
    assert matched.receipt["project_id"] == original.receipt["project_id"]
    assert matched.receipt["conversation_id"] == original.receipt["conversation_id"]
    assert p.admission.calls == len(reopened._catalog.state.sessions) == 1


def test_exact_receipt_digest_and_both_terminal_ids_required(lightweight, clock):
    p = lightweight
    scope = directory(p.call)
    create(p.call, existing(scope), clock.wall)
    fact = None

    def partial(binding, accepted):
        nonlocal fact
        fact = accepted
        binding.append_event(uid(), "turn.command", fact)
        binding.append_event(uid(), "turn.state", {**fact, "turn_epoch": uid(), "state": "completed"})
        raise RuntimeError("reply lost")

    p.admission.on_start = partial
    assert p.call(SCHEDULE_POLL)["type"] == "failure"
    assert result(p.call(SCHEDULE_POLL))["reconciled"] == 0
    row, = occurrences(p.host)
    assert row.outcome == "unknown" and p.admission.calls == 1
    with p.host.invocation({**_SCOPE, "operation": _CREATE, "payload": {}}):
        binding = p.host.issue_binding(**scope)
        binding.append_event(uid(), "turn.state", {**fact, "state": "failed"})
    assert result(p.call(SCHEDULE_POLL))["reconciled"] == 1
    assert occurrences(p.host)[0].outcome == "failed"

    p.admission.on_start = lambda binding, accepted: (
        binding.append_event(uid(), "turn.command", {**accepted, "request_sha256": "e" * 64}),
        binding.append_event(uid(), "turn.state", {**accepted, "state": "completed"}),
    )
    create(p.call, existing(scope), clock.wall, missed="latest")
    assert p.call(SCHEDULE_POLL)["type"] == "failure"
    clock.advance(10_000)
    assert result(p.call(SCHEDULE_POLL))["reconciled"] == 0
    assert {item.outcome for item in occurrences(p.host)} == {"failed", "unknown"}
    assert p.admission.calls == 2


@pytest.mark.parametrize("restart,elapsed", [(True, 800), (False, 3500)])
def test_cold_or_discontinuous_poll_does_not_reuse_skip_boundary(lightweight, clock, restart, elapsed):
    p = lightweight
    skipped = create(p.call, new(), clock.wall + 500)
    latest = create(p.call, new(), clock.wall + 500, missed="latest")
    assert result(p.call(SCHEDULE_POLL))["claimed"] == 0
    clock.advance(800, elapsed=elapsed)
    host = p.host
    if restart:
        p.host.close()
        host, _ = p.open()
    assert result(p.call(SCHEDULE_POLL))["claimed"] == 1
    only, = occurrences(host)
    assert only.schedule.schedule_id == latest
    # The first page may stop at its claim cap before walking the skipped
    # schedule's cursor. Draining the page must not resurrect the old slot.
    assert result(p.call(SCHEDULE_POLL))["claimed"] == 0
    assert host._schedule_control._store.snapshot().schedules[skipped].next_due_unix_ms is None


def test_pause_after_claim_but_before_original_start_denies_dispatch(lightweight, clock):
    p = lightweight
    scope = directory(p.call)
    schedule_id = create(p.call, existing(scope), clock.wall)

    def pause_then_start(binding, fact):
        paused = p.call(_SCHEDULE + "set_enabled", {"operation_id": uid(), "schedule_id": schedule_id,
                                                    "expected_revision": 1, "enabled": False})
        assert paused["type"] == "result"
        binding.append_event(uid(), "turn.command", fact)

    p.admission.on_start = pause_then_start
    assert result(p.call(SCHEDULE_POLL))["claimed"] == 1
    row, = occurrences(p.host)
    assert row.outcome == "rejected"
    assert row.receipt["code"] == "conversation.framework.schedule_claim_denied"
    assert p.host._history.locate(scope["conversation_id"], request_id=row.receipt["request_id"])[2] is None


def test_matching_terminal_is_found_across_pages_after_other_turns(lightweight, clock):
    p = lightweight
    scope = directory(p.call)
    create(p.call, existing(scope), clock.wall)

    def long_history(binding, accepted):
        binding.append_event(uid(), "turn.command", accepted)
        for state in ["running"] * 70 + ["completed"]:
            binding.append_event(uid(), "turn.state", {**accepted, "state": state})
        for turn, epoch in ((uid(), uid()), (accepted["turn_id"], uid())):
            binding.append_event(uid(), "turn.state", {"state": "failed", "turn_id": turn, "turn_epoch": epoch})
        return accepted

    p.admission.on_start = long_history
    assert result(p.call(SCHEDULE_POLL))["claimed"] == 1
    row, = occurrences(p.host)
    assert row.outcome == "accepted"
    assert result(p.call(SCHEDULE_POLL))["reconciled"] == 0
    assert result(p.call(SCHEDULE_POLL))["reconciled"] == 0
    assert result(p.call(SCHEDULE_POLL))["reconciled"] == 1
    assert occurrences(p.host)[0].outcome == "completed"


def test_cancel_with_durable_start_does_not_reclassify_accepted_turn(lightweight, clock):
    p = lightweight
    create(p.call, new(), clock.wall)
    cancel = Event()

    def lost_poll(binding, fact):
        binding.append_event(uid(), "turn.command", fact)
        cancel.set()
        return fact

    p.admission.on_start = lost_poll
    assert p.call(SCHEDULE_POLL, cancelled=cancel)["type"] == "failure"
    row, = occurrences(p.host)
    assert row.outcome == "accepted" and p.admission.calls == 1
    assert result(p.call(SCHEDULE_POLL))["claimed"] == 0
    assert occurrences(p.host)[0].outcome == "accepted"


def test_no_model_runtime_keeps_cursor_and_clears_window(lightweight, clock):
    p = lightweight
    create(p.call, new(), clock.wall + 500)
    assert result(p.call(SCHEDULE_POLL))["claimed"] == 0
    p.runtime._host = None
    clock.advance(1000)
    assert result(p.call(SCHEDULE_POLL))["status"] == "model_unavailable"
    assert not occurrences(p.host)
    p.runtime._host = p.admission
    assert result(p.call(SCHEDULE_POLL))["claimed"] == 0
    assert not p.admission.calls


def test_scheduled_guard_does_not_change_foreground_binding(lightweight):
    p = lightweight
    calls = []
    scope = directory(p.call)
    with p.host.invocation({**_SCOPE, "operation": _CREATE, "payload": {}}):
        ordinary = p.host.issue_binding(**scope)
        scheduled = p.host.issue_binding(**scope, _effect_current=lambda: calls.append("native") or False)
        assert p.host.validate_binding(ordinary) is True
        assert calls == []
        assert p.host.validate_binding(scheduled) is False
        assert calls == ["native"]


def test_capacity_failure_is_visible_without_exposing_or_disabling_schedule_control(lightweight, clock, monkeypatch):
    from core.conversation_framework import schedule_owner

    p = lightweight
    monkeypatch.setattr(schedule_owner, "_MAX_OCCURRENCES", 1)
    first = create(p.call, new(), clock.wall)

    def ambiguous(binding, accepted):
        raise RuntimeError("simulated uncertain submission")

    p.admission.on_start = ambiguous
    assert p.call(SCHEDULE_POLL)["code"] == "conversation.framework.schedule_poll_unavailable"
    _, = occurrences(p.host)
    second = create(p.call, new(), clock.wall)
    assert p.call(SCHEDULE_POLL)["code"] == "conversation.framework.schedule_capacity"
    blocked = result(p.call(_SCHEDULE + "list"))
    assert blocked["warning_code"] == "conversation.framework.schedule_capacity"
    assert {row["schedule_id"] for row in blocked["schedules"]} == {first, second}
    result(p.call(_SCHEDULE + "remove", {"operation_id": uid(), "schedule_id": second, "expected_revision": 1}))
    assert result(p.call(SCHEDULE_POLL))["claimed"] == 0
    resumed = result(p.call(_SCHEDULE + "list"))
    assert "warning_code" not in resumed and resumed["schedules"][0]["schedule_id"] == first
