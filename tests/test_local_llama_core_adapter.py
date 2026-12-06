from __future__ import annotations

import threading
from copy import deepcopy
from dataclasses import FrozenInstanceError
from pathlib import Path

import pytest

import core.llm_core.local_deploy.llama_cpp as llama
import core.llm_core.runtime as runtime_module
from core.llm_core.artifacts import ArtifactManager
from core.llm_core.contracts import (
    ChannelConfig,
    ChannelsConfig,
    LLMRequest,
    LLMRoute,
    MediaSourceType,
    Operation,
    RuntimeConfig,
)
from core.llm_core.llm_manager import LLMManager
from core.llm_core.remote_call.base import ProviderAdapter, ProviderError, ProviderResult
from core.llm_core.remote_call.http_transport import (
    current_provider_cancellation_check,
    current_provider_request_budget,
    provider_request_timeout,
)
from core.shared.local_llm.server import (
    LocalLlamaServerError,
    _text_only_messages,
)
from core.shared.local_llm.supervisor import LocalLlamaSupervisor as SharedSupervisor


MODEL = "qwen3_5_0_8b_q8_0"


def _reply():
    return {
        "data": {
            "text": "answer",
            "finish_reason": "stop",
            "provider_response_id": "local-response",
        },
        "artifacts": [],
        "usage": {"input_tokens": 2, "output_tokens": 3, "total_tokens": 5},
    }


def _request(**changes):
    payload = {
        "request_id": "request-1",
        "route": {"channel_id": "yichen_local", "model_id": MODEL},
        "operation": Operation.CHAT,
        "input": {"messages": [{
            "role": "user", "content": [{"type": "text", "text": "hello"}],
        }]},
    }
    payload.update(changes)
    return LLMRequest.model_validate(payload)


class _FakeSupervisor:
    """No assets, HTTP, native process, or background engine threads."""

    def __init__(self, resource_root, *, model_asset_root=None):
        self.resource_root = resource_root
        self.model_asset_root = model_asset_root
        self._state = threading.RLock()
        self._execution = threading.Lock()
        self.starts = 0
        self.close_calls = 0
        self.native_starts = 0
        self.native_live = False
        self.accepting = False
        self.active_key = None
        self.active_call = None
        self.calls = []
        self.actions = []
        self.interrupts = []
        self.cancel_seen = []
        self.closed = threading.Event()
        self.interrupt_attempted = threading.Event()
        self.close_report = {
            "stopped": True, "cleanup_complete": True,
            "forced": False, "exit_code": 0,
        }
        self.response = _reply()
        self.before_begin = None
        self.operation = None
        self.chat_error = None
        self.health_error = None
        self.unavailable_reason = None

    def start(self):
        with self._state:
            self.starts += 1
            self.accepting = True
            self.actions.append(("start", None))

    def close(self):
        with self._state:
            self.close_calls += 1
            self.actions.append(("close", self.active_key))
            self.accepting = False
            report = deepcopy(self.close_report)
            if report.get("stopped") is True and report.get("cleanup_complete") is not False:
                self.native_live = False
                self.closed.set()
            return report

    def interrupt_current(self, invocation_key):
        with self._state:
            self.interrupts.append(invocation_key)
            if self.active_key != invocation_key:
                return False
            # Bypass the override: prove the Event was set before interruption,
            # rather than merely discovering cancellation during this assertion.
            self.cancel_seen.append(threading.Event.is_set(self.active_call["cancellation"]))
            self.interrupt_attempted.set()
        report = self.close()
        if report.get("stopped") is not True or report.get("cleanup_complete") is False:
            raise LocalLlamaServerError(
                "llm.local.shutdown_incomplete", "untrusted native diagnostic",
            )
        return True

    def chat(
        self, model_id, messages, parameters, *, invocation_key,
        cancellation=None, channel, runtime,
    ):
        call = {
            "model_id": model_id, "messages": messages, "parameters": parameters,
            "invocation_key": invocation_key, "cancellation": cancellation,
            "channel": channel, "runtime": runtime,
        }
        with self._state:
            call["index"] = len(self.calls) + 1
            self.calls.append(call)
        if self.before_begin is not None:
            self.before_begin(call)
        with self._execution:
            with self._state:
                self.active_key = invocation_key
                self.active_call = call
            try:
                if cancellation is not None and cancellation.is_set():
                    raise LocalLlamaServerError(
                        "llm.local.request_cancelled", "untrusted cancellation diagnostic",
                        retryable=True,
                    )
                with self._state:
                    if not self.accepting:
                        raise LocalLlamaServerError(
                            "llm.local.runtime_stopped", "untrusted stopped diagnostic",
                        )
                    if not self.native_live:
                        self.native_starts += 1
                        self.native_live = True
                    self.actions.append(("generate", invocation_key))
                if self.chat_error is not None:
                    raise self.chat_error
                if self.operation is not None:
                    return self.operation(call)
                return deepcopy(self.response)
            finally:
                with self._state:
                    if self.active_call is call:
                        self.active_key = None
                        self.active_call = None

    def route_unavailable_reason(self, model_id):
        assert model_id == MODEL
        if self.health_error is not None:
            raise self.health_error
        return self.unavailable_reason


@pytest.fixture
def local_channel():
    return ChannelConfig.model_validate({
        "channel_id": "yichen_local", "provider_id": "yichen_local",
        "adapter": "llama_cpp", "channel_role": "chat",
        "enabled": True, "activation_explicit": True,
        "base_url": "local://llama.cpp", "max_concurrent": 1,
        "models": [{
            "model_id": MODEL, "provider_model": MODEL,
            "operations": [Operation.CHAT],
        }],
    })


@pytest.fixture
def local_paths(tmp_path):
    return llama.LocalLlamaPaths(tmp_path / "resources", tmp_path / "models")


@pytest.fixture
def local_runtime(tmp_path):
    return RuntimeConfig.model_validate({
        "worker_threads": 2,
        "retry": {"timeout_seconds": 60, "max_retries": 0},
        "media": {
            "artifact_dir": str(tmp_path / "artifacts"),
            "allowed_local_roots": [str(tmp_path)],
        },
    })


@pytest.fixture
def artifacts(local_runtime, tmp_path):
    return ArtifactManager(local_runtime.media, base_dir=tmp_path)


@pytest.fixture
def make_adapter(monkeypatch, local_channel, local_runtime, artifacts, local_paths):
    engines = []
    adapters = []

    def factory(resource_root, *, model_asset_root=None):
        engine = _FakeSupervisor(resource_root, model_asset_root=model_asset_root)
        engines.append(engine)
        return engine

    monkeypatch.setattr(llama, "LocalLlamaSupervisor", factory)

    def make(*, channel=local_channel, runtime=local_runtime, paths=local_paths):
        count = len(engines)
        adapter = llama.LocalLlamaAdapter(channel, runtime, artifacts, paths=paths)
        adapters.append(adapter)
        return adapter, engines[count] if len(engines) > count else None

    make.engines = engines
    yield make
    for adapter in adapters:
        try:
            adapter.close()
        except ProviderError:
            pass


def _launch(operation):
    outcome = {}

    def run():
        try:
            outcome["result"] = operation()
        except BaseException as exc:
            outcome["error"] = exc

    thread = threading.Thread(target=run, daemon=False)
    thread.start()
    return thread, outcome


def _budgeted(adapter, request, cancellation):
    # ContextVars do not automatically propagate to a new worker thread.
    with provider_request_timeout(30, cancellation_check=cancellation.is_set):
        return adapter.execute(request)


def _assert_finished(thread):
    thread.join(3)
    assert not thread.is_alive()


def _assert_code(outcome, code):
    assert isinstance(outcome.get("error"), ProviderError), outcome
    assert outcome["error"].error.code == code


def test_paths_are_absolute_immutable_and_not_resolved(tmp_path):
    root = tmp_path / "unused" / ".." / "resources"
    paths = llama.LocalLlamaPaths(root, tmp_path / "models")
    assert paths.resource_root is root
    assert ".." in paths.resource_root.parts
    with pytest.raises(FrozenInstanceError):
        paths.resource_root = tmp_path / "other"
    for resource, model in [
        (Path("relative"), None),
        (str(tmp_path), None),
        (tmp_path, Path("relative")),
        (tmp_path, str(tmp_path)),
    ]:
        with pytest.raises(ValueError):
            llama.LocalLlamaPaths(resource, model)


def test_constructor_health_and_missing_paths_are_lazy(make_adapter, local_paths):
    adapter, engine = make_adapter()
    assert engine.resource_root is local_paths.resource_root
    assert engine.model_asset_root is local_paths.model_asset_root
    assert engine.starts == 1
    assert engine.native_starts == 0
    assert adapter.health()["status"] == "ready"
    assert engine.calls == []
    assert engine.native_starts == 0
    engine.unavailable_reason = "llm.local.model_missing"
    assert adapter.health()["status"] == "unavailable"
    assert engine.native_starts == 0
    missing, absent_engine = make_adapter(paths=None)
    assert absent_engine is None
    assert missing.health()["status"] == "unconfigured"
    with pytest.raises(ProviderError) as caught:
        missing.execute(_request())
    assert caught.value.error.code == "llm.local.configuration_invalid"


def test_expired_host_budget_never_calls_chat(make_adapter):
    adapter, engine = make_adapter()
    with provider_request_timeout(-1, cancellation_check=lambda: False):
        with pytest.raises(ProviderError) as caught:
            adapter.execute(_request())
    assert caught.value.error.code == "QUEUE-003"
    assert caught.value.error.module == "QUEUE"
    assert caught.value.error.retryable is True
    assert caught.value.error.details == {"timeout_subtype": "total_budget"}
    assert engine.calls == []
    assert engine.native_starts == 0
    assert adapter._invocation is None


def test_cancelled_host_attempt_stays_cancelled_after_completed_reconnect(make_adapter):
    adapter, engine = make_adapter()
    cancelled = threading.Event()
    with provider_request_timeout(30, cancellation_check=cancelled.is_set):
        cancelled.set()
        adapter.reconnect()
        with pytest.raises(ProviderError) as caught:
            adapter.execute(_request(metadata={"cancelled": False}))
    assert caught.value.error.code == "TASK-CANCELLED"
    assert caught.value.error.module == "TASK"
    assert engine.calls == []
    assert engine.native_starts == 0


def test_cancellation_at_supervisor_begin_does_not_depend_on_watcher_scheduling(
    make_adapter, monkeypatch,
):
    adapter, engine = make_adapter()
    cancelled = threading.Event()
    watchers = []

    def parked_watch(invocation):
        watchers.append(threading.current_thread())
        invocation.done.wait(3)

    monkeypatch.setattr(adapter, "_watch_budget", parked_watch)
    engine.before_begin = lambda call: cancelled.set()
    with provider_request_timeout(30, cancellation_check=cancelled.is_set):
        with pytest.raises(ProviderError) as caught:
            adapter.execute(_request())
    assert caught.value.error.code == "TASK-CANCELLED"
    assert engine.native_starts == 0
    assert all(not thread.is_alive() for thread in watchers)


def test_cancel_between_acceptance_and_begin_is_blocked_after_reconnect(make_adapter):
    adapter, engine = make_adapter()
    accepted = threading.Event()
    proceed = threading.Event()
    cancelled = threading.Event()

    def before_begin(call):
        accepted.set()
        proceed.wait(5)

    engine.before_begin = before_begin
    worker, outcome = _launch(lambda: _budgeted(adapter, _request(), cancelled))
    try:
        assert accepted.wait(3)
        invocation = adapter._invocation
        cancelled.set()
        adapter.reconnect()
        assert threading.Event.is_set(invocation.cancellation)
        proceed.set()
        _assert_finished(worker)
        _assert_code(outcome, "TASK-CANCELLED")
        assert engine.native_starts == 0
        assert not invocation.watcher.is_alive()
    finally:
        cancelled.set()
        proceed.set()
        worker.join(3)


def test_active_cancellation_confirms_close_before_accepting_next(make_adapter):
    adapter, engine = make_adapter()
    running = threading.Event()
    cancelled = threading.Event()

    def operation(call):
        if call["invocation_key"] == "first":
            running.set()
            if not engine.closed.wait(3):
                raise RuntimeError("fake generation was not retired")
        # Deliberately return success even after cancellation: adapter must not.
        return _reply()

    engine.operation = operation
    worker, outcome = _launch(lambda: _budgeted(
        adapter, _request(request_id="first"), cancelled,
    ))
    try:
        assert running.wait(3)
        invocation = adapter._invocation
        cancelled.set()
        _assert_finished(worker)
        _assert_code(outcome, "TASK-CANCELLED")
        assert engine.interrupts == ["first"]
        assert engine.cancel_seen == [True]
        assert engine.native_live is False
        assert not invocation.watcher.is_alive()
        result = adapter.execute(_request(request_id="second"))
        assert result.data["text"] == "answer"
        close_index = next(i for i, action in enumerate(engine.actions) if action[0] == "close")
        next_index = engine.actions.index(("generate", "second"))
        assert close_index < next_index
        assert len(make_adapter.engines) == 1
    finally:
        cancelled.set()
        engine.closed.set()
        worker.join(3)


def test_startup_and_generation_share_exact_absolute_host_deadline(make_adapter, monkeypatch):
    adapter, engine = make_adapter()
    with provider_request_timeout(30, cancellation_check=lambda: False):
        budget = current_provider_request_budget()
        clock = [budget.deadline - 10]
        monkeypatch.setattr(llama, "monotonic", lambda: clock[0])

        def startup(call):
            assert call["cancellation"].budget is budget
            assert call["cancellation"].deadline == budget.deadline
            assert call["runtime"].request_timeout_seconds == pytest.approx(10)
            assert call["runtime"].generation_read_timeout_seconds == pytest.approx(10)
            # Six seconds of startup, followed by five of generation. Neither
            # phase alone exceeds ten, but the one attempt budget is exhausted.
            clock[0] += 6

        def generation(call):
            clock[0] += 5
            return _reply()

        engine.before_begin = startup
        engine.operation = generation
        with pytest.raises(ProviderError) as caught:
            adapter.execute(_request())
    assert caught.value.error.code == "QUEUE-003"
    assert caught.value.error.details == {"timeout_subtype": "total_budget"}
    assert engine.close_calls >= 1
    assert engine.native_live is False


def test_success_with_deadline_stops_and_joins_watcher(make_adapter, monkeypatch):
    adapter, engine = make_adapter()
    cancelled = threading.Event()
    watchers = []

    def operation(call):
        watchers.append(adapter._invocation.watcher)
        return _reply()

    engine.operation = operation
    with provider_request_timeout(30, cancellation_check=cancelled.is_set):
        budget = current_provider_request_budget()
        clock = [budget.deadline - 10]
        monkeypatch.setattr(llama, "monotonic", lambda: clock[0])
        assert adapter.execute(_request()).data["text"] == "answer"
    assert watchers[0].daemon is False
    assert not watchers[0].is_alive()
    assert adapter._invocation is None
    # Both later cancellation and expiry of the old deadline are harmless.
    cancelled.set()
    clock[0] = budget.deadline + 1
    with provider_request_timeout(120, cancellation_check=lambda: False):
        assert adapter.execute(_request(request_id="successor")).data["text"] == "answer"
    assert engine.interrupts == []
    assert all(not thread.is_alive() for thread in watchers)


def test_no_total_deadline_cancels_before_local_chat(make_adapter):
    adapter, engine = make_adapter()
    cancelled = threading.Event()
    cancelled.set()
    with provider_request_timeout(None, cancellation_check=cancelled.is_set):
        with pytest.raises(ProviderError) as caught:
            adapter.execute(_request())
    assert caught.value.error.code == "TASK-CANCELLED"
    assert caught.value.error.module == "TASK"
    assert engine.calls == []
    assert engine.native_starts == 0


def test_no_total_deadline_keeps_finite_fallback_and_interrupts_local_chat(make_adapter):
    adapter, engine = make_adapter()
    running, cancelled = threading.Event(), threading.Event()
    check = cancelled.is_set

    def generate(call):
        running.set()
        assert engine.closed.wait(5)
        return _reply()

    def execute():
        with provider_request_timeout(None, cancellation_check=check):
            assert current_provider_request_budget() is None
            return adapter.execute(_request())

    engine.operation = generate
    timeout = float(adapter.runtime.retry.timeout_seconds)
    before = llama.monotonic()
    worker, outcome = _launch(execute)
    try:
        assert running.wait(3)
        invocation = adapter._invocation
        budget = invocation.cancellation.budget
        assert budget is not None
        assert budget.cancellation_check is check
        assert before + timeout <= budget.deadline <= llama.monotonic() + timeout
        assert invocation.cancellation.deadline == budget.deadline
        cancelled.set()
        _assert_finished(worker)
        _assert_code(outcome, "TASK-CANCELLED")
        assert engine.interrupts == ["request-1"]
        assert engine.cancel_seen == [True]
        assert engine.native_live is False
        assert not invocation.watcher.is_alive()
    finally:
        cancelled.set()
        engine.closed.set()
        worker.join(3)


@pytest.mark.parametrize("outer_timeout, inner_timeout", [(None, 30), (30, None)])
def test_nested_provider_timeout_restores_cancellation(outer_timeout, inner_timeout):
    previous_budget = current_provider_request_budget()
    previous_check = current_provider_cancellation_check()
    outer_check, inner_check = threading.Event().is_set, threading.Event().is_set
    with provider_request_timeout(outer_timeout, cancellation_check=outer_check):
        outer_budget = current_provider_request_budget()
        assert (outer_budget is None) == (outer_timeout is None)
        assert current_provider_cancellation_check() is outer_check
        with provider_request_timeout(inner_timeout):
            nested_budget = current_provider_request_budget()
            assert (nested_budget is None) == (inner_timeout is None)
            assert current_provider_cancellation_check() is None
        assert current_provider_request_budget() is outer_budget
        assert current_provider_cancellation_check() is outer_check
        with pytest.raises(RuntimeError, match="context exit"):
            with provider_request_timeout(inner_timeout, cancellation_check=inner_check):
                inner_budget = current_provider_request_budget()
                assert (inner_budget is None) == (inner_timeout is None)
                assert current_provider_cancellation_check() is inner_check
                raise RuntimeError("context exit")
        assert current_provider_request_budget() is outer_budget
        assert current_provider_cancellation_check() is outer_check
    assert current_provider_request_budget() is previous_budget
    assert current_provider_cancellation_check() is previous_check


@pytest.mark.parametrize("complete_field", [False, None])
def test_unconfirmed_cleanup_fails_closed_and_rejects_restart(make_adapter, complete_field):
    adapter, engine = make_adapter()
    if complete_field is None:
        engine.close_report.pop("cleanup_complete")
    else:
        engine.close_report["cleanup_complete"] = complete_field
    running = threading.Event()
    release = threading.Event()
    cancelled = threading.Event()

    def operation(call):
        running.set()
        release.wait(5)
        return _reply()

    engine.operation = operation
    worker, outcome = _launch(lambda: _budgeted(adapter, _request(), cancelled))
    try:
        assert running.wait(3)
        invocation = adapter._invocation
        cancelled.set()
        assert engine.interrupt_attempted.wait(3)
        release.set()
        _assert_finished(worker)
        _assert_code(outcome, "llm.local.shutdown_incomplete")
        assert not invocation.watcher.is_alive()
        assert adapter.health()["error_code"] == "llm.local.shutdown_incomplete"
        with pytest.raises(ProviderError) as caught:
            adapter.reconnect()
        assert caught.value.error.code == "llm.local.shutdown_incomplete"
        with pytest.raises(ProviderError) as caught:
            adapter.execute(_request(request_id="later"))
        assert caught.value.error.code == "llm.local.shutdown_incomplete"
        assert engine.starts == 1
        assert len(engine.calls) == 1
        assert len(make_adapter.engines) == 1
    finally:
        cancelled.set()
        release.set()
        worker.join(3)


@pytest.mark.parametrize("successor_key", ["new-request", "old-request"])
def test_old_watcher_cannot_close_successor_even_with_reused_request_id(
    make_adapter, monkeypatch, successor_key,
):
    adapter, engine = make_adapter()
    old_accepted = threading.Event()
    old_begin = threading.Event()
    old_watch_gate = threading.Event()
    old_watch_done = threading.Event()
    successor_running = threading.Event()
    successor_release = threading.Event()
    cancelled = threading.Event()
    original_watch = adapter._watch_budget
    old_invocations = []

    def controlled_watch(invocation):
        if not old_invocations:
            old_invocations.append(invocation)
            old_watch_gate.wait(5)
            try:
                original_watch(invocation)
            finally:
                old_watch_done.set()
        else:
            original_watch(invocation)

    def before_begin(call):
        if call["index"] == 1:
            old_accepted.set()
            old_begin.wait(5)

    def operation(call):
        successor_running.set()
        successor_release.wait(5)
        return _reply()

    monkeypatch.setattr(adapter, "_watch_budget", controlled_watch)
    engine.before_begin = before_begin
    engine.operation = operation
    old_worker, old_outcome = _launch(lambda: _budgeted(
        adapter, _request(request_id="old-request"), cancelled,
    ))
    new_worker = None
    try:
        assert old_accepted.wait(3)
        cancelled.set()
        adapter.reconnect()
        close_count = engine.close_calls
        new_worker, new_outcome = _launch(lambda: _budgeted(
            adapter, _request(request_id=successor_key), threading.Event(),
        ))
        assert successor_running.wait(3)
        old_watch_gate.set()
        assert old_watch_done.wait(3)
        assert engine.active_key == successor_key
        assert engine.native_live is True
        assert engine.close_calls == close_count
        assert engine.interrupts == []
        old_begin.set()
        successor_release.set()
        _assert_finished(new_worker)
        _assert_finished(old_worker)
        assert new_outcome["result"].data["text"] == "answer"
        _assert_code(old_outcome, "TASK-CANCELLED")
        assert engine.native_starts == 1
    finally:
        cancelled.set()
        old_watch_gate.set()
        old_begin.set()
        successor_release.set()
        old_worker.join(3)
        if new_worker is not None:
            new_worker.join(3)


def test_conversion_precedence_provenance_usage_and_trusted_budget(
    make_adapter, local_channel,
):
    defaults = {
        "temperature": 0.1, "max_tokens": 20,
        "provider_options": {"temperature": 0.2, "top_p": 0.8},
    }
    model = local_channel.models[0].model_copy(update={"default_parameters": defaults})
    channel = local_channel.model_copy(update={"models": [model]})
    adapter, engine = make_adapter(channel=channel)
    request = _request(
        input={"messages": [
            {"role": "system", "content": [{"type": "text", "text": "system"}]},
            {
                "role": "user",
                "content": [
                    {"type": "text", "text": "alpha"},
                    {"type": "text", "text": "beta"},
                ],
                "context_source_information_id": "local-provenance",
            },
        ]},
        parameters={"temperature": 0.7, "top_p": 0.9, "max_tokens": 7, "stop": ["end"]},
        metadata={"cancelled": True, "timeout_seconds": 0, "resource_root": "not-a-host-root"},
    )
    before = request.model_dump()
    engine.response["data"]["reasoning"] = "reason"
    with provider_request_timeout(30, cancellation_check=lambda: False):
        budget = current_provider_request_budget()
        result = adapter.execute(request)
    call = engine.calls[0]
    assert call["model_id"] == MODEL
    assert call["invocation_key"] == request.request_id
    assert call["channel"] is channel
    assert isinstance(call["cancellation"], threading.Event)
    assert call["cancellation"].budget is budget
    assert call["messages"] == [
        {"role": "system", "content": "system"},
        {"role": "user", "content": "alphabeta"},
    ]
    assert call["parameters"] == {
        "temperature": 0.7, "top_p": 0.9, "max_tokens": 7, "stop": ["end"],
    }
    assert request.model_dump() == before
    assert model.default_parameters == defaults
    assert result.data["text"] == "answer"
    assert result.data["reasoning"] == "reason"
    assert result.data["items"] == [
        {"kind": "reasoning", "text": "reason"}, {"kind": "text", "text": "answer"},
    ]
    assert result.usage.total_tokens == 5
    assert result.artifacts == []


def test_adapter_messages_are_accepted_by_real_server_serializer(make_adapter):
    adapter, engine = make_adapter()
    request = _request(input={"messages": [{
        "role": "user",
        "content": [
            {"type": "text", "text": "alpha"},
            {"type": "text", "text": "beta"},
        ],
        "context_source_information_id": "local-provenance",
    }]})
    before = request.model_dump()
    adapter.execute(request)
    assert _text_only_messages(engine.calls[0]["messages"]) == [
        {"role": "user", "content": "alphabeta"},
    ]
    assert request.model_dump() == before


_SCHEMA = {
    "type": "json_schema", "name": "report", "strict": True,
    "schema": {"type": "object", "properties": {"answer": {"type": "string"}}},
}


@pytest.mark.parametrize("response_format, expected", [
    ("text", {"type": "text"}),
    ("json", {"type": "json_object"}),
    ("json_object", {"type": "json_object"}),
    ({"type": "json_object"}, {"type": "json_object"}),
    (_SCHEMA, {"type": "json_schema", "json_schema": {
        key: deepcopy(_SCHEMA[key]) for key in ("name", "strict", "schema")
    }}),
])
def test_response_format_conversion_is_defensive(make_adapter, response_format, expected):
    adapter, engine = make_adapter()
    request = _request(parameters={"response_format": deepcopy(response_format)})
    adapter.execute(request)
    wire = engine.calls[0]["parameters"]["response_format"]
    assert wire == expected
    if wire["type"] == "json_schema":
        wire["json_schema"]["schema"]["properties"]["answer"]["type"] = "number"
        assert request.parameters.response_format == response_format


@pytest.mark.parametrize("changes", [
    {"stream": True},
    {"route": {"channel_id": "other", "model_id": MODEL}},
    {"route": {"channel_id": "yichen_local", "model_id": "other"}},
    {"operation": Operation.EMBEDDING, "input": {"texts": ["hello"]}},
    {"tools": [{"name": "tool"}]},
    {"input": {"messages": [{
        "role": "assistant", "content": [{"type": "text", "text": "text"}],
        "tool_calls": [{"call_id": "call-1", "name": "tool", "arguments": {}}],
    }]}},
    {"input": {"messages": [{
        "role": "user", "content": [{
            "type": "image", "media": {
                "media_type": "image",
                "sources": [{"kind": MediaSourceType.URL, "value": "https://example.invalid/image.png"}],
            },
        }],
    }]}},
    {"parameters": {"dimensions": 2}},
    {"parameters": {"provider_options": {"top_k": 10}}},
])
def test_unsupported_requests_do_not_reach_engine(make_adapter, changes):
    adapter, engine = make_adapter()
    with pytest.raises(ProviderError) as caught:
        adapter.execute(_request(**changes))
    assert caught.value.error.code == "llm.request_invalid"
    assert engine.calls == []


def test_mixed_input_and_resume_are_rejected(make_adapter):
    adapter, engine = make_adapter()
    request = _request()
    request.input.texts = ["extra"]
    with pytest.raises(ProviderError):
        adapter.execute(request)
    with pytest.raises(ProviderError):
        adapter.execute(_request(), resume_state={"state": "unsupported"})
    assert engine.calls == []


@pytest.mark.parametrize("defaults", [
    {"top_k": 10},
    {"provider_options": []},
    {"temperature": float("nan")},
    {"top_p": float("inf")},
    {"max_tokens": 0},
    {"response_format": {"type": "json_schema", "schema": {}}},
])
def test_invalid_defaults_are_revalidated(make_adapter, local_channel, defaults):
    model = local_channel.models[0].model_copy(update={"default_parameters": defaults})
    adapter, engine = make_adapter(channel=local_channel.model_copy(update={"models": [model]}))
    with pytest.raises(ProviderError) as caught:
        adapter.execute(_request())
    assert caught.value.error.code == "llm.request_invalid"
    assert engine.calls == []


@pytest.mark.parametrize("response", [
    [],
    {"data": {"text": 1}},
    {"data": {"text": "ok", "reasoning": 1}},
    {"data": {"text": "ok", "provider_response_id": {}}},
    {"data": {"text": "ok", "tool_calls": []}},
    {"data": {"text": "ok", "function_call": {}}},
    {"data": {"text": "ok", "finish_reason": "tool_calls"}},
    {"data": {"text": "ok"}, "artifacts": [{}]},
    {"data": {"text": "ok"}, "usage": {"total_tokens": -1}},
    {"data": {"text": "ok"}, "usage": {"total_tokens": True}},
    {"data": {"text": "ok"}, "usage": {"unexpected": 1}},
    {"data": {"text": "ok"}, "unexpected": 1},
])
def test_malformed_and_unsolicited_results_are_rejected(make_adapter, response):
    adapter, engine = make_adapter()
    engine.response = response
    with pytest.raises(ProviderError) as caught:
        adapter.execute(_request())
    assert caught.value.error.code == "llm.local.response_invalid"
    assert caught.value.error.details == {}


def test_shared_and_unexpected_errors_are_sanitized(make_adapter):
    adapter, engine = make_adapter()
    engine.chat_error = LocalLlamaServerError(
        "llm.local.request_failed", "untrusted native diagnostic",
        retryable=True, status_code=503,
    )
    with pytest.raises(ProviderError) as caught:
        adapter.execute(_request())
    assert caught.value.error.code == "llm.local.request_failed"
    assert caught.value.error.retryable is True
    assert caught.value.status_code == 503
    assert "untrusted" not in str(caught.value)
    assert caught.value.error.details == {}
    engine.chat_error = RuntimeError("untrusted native diagnostic")
    with pytest.raises(ProviderError) as caught:
        adapter.execute(_request())
    assert caught.value.error.code == "llm.local.request_failed"
    assert "untrusted" not in str(caught.value)
    engine.health_error = LocalLlamaServerError(
        "llm.local.configuration_invalid", "untrusted asset diagnostic",
    )
    health = adapter.health()
    assert health["status"] == "error"
    assert "untrusted" not in health["error"]


def test_real_never_started_supervisor_and_adapter_close_without_native_start(
    monkeypatch, local_paths, local_channel, local_runtime, artifacts,
):
    sessions = []

    def forbidden_session(*args, **kwargs):
        sessions.append((args, kwargs))
        raise AssertionError("native session must not be constructed")

    supervisor = SharedSupervisor(local_paths.resource_root, session_factory=forbidden_session)
    supervisor.start()
    assert supervisor.close()["cleanup_complete"] is True
    supervisor.start()
    assert supervisor.pid is None
    assert supervisor.close()["cleanup_complete"] is True

    def factory(resource_root, *, model_asset_root=None):
        return SharedSupervisor(
            resource_root, model_asset_root=model_asset_root,
            session_factory=forbidden_session,
        )

    monkeypatch.setattr(llama, "LocalLlamaSupervisor", factory)
    adapter = llama.LocalLlamaAdapter(local_channel, local_runtime, artifacts, paths=local_paths)
    adapter.reconnect()
    adapter.close()
    assert adapter.health()["status"] == "unavailable"
    assert sessions == []


def test_real_supervisor_incomplete_close_is_not_reported_as_no_session_success(tmp_path):
    report = {"stopped": True, "cleanup_complete": False, "pid": 1234}

    class IncompleteSession:
        def close(self):
            return deepcopy(report)

        def native_process_diagnostics(self):
            return {"pid": 1234, "last_close": deepcopy(report)}

    supervisor = SharedSupervisor(tmp_path)
    session = IncompleteSession()
    supervisor._session = session
    with pytest.raises(LocalLlamaServerError) as caught:
        supervisor.close()
    assert caught.value.code == "llm.local.shutdown_incomplete"
    assert supervisor._session is session
    with pytest.raises(LocalLlamaServerError) as caught:
        supervisor.start()
    assert caught.value.code == "llm.local.shutdown_incomplete"
    with pytest.raises(LocalLlamaServerError):
        supervisor.close()


class _RemoteAdapter(ProviderAdapter):
    provider_id = "unit_remote"

    def execute(self, request, progress=None, resume_state=None):
        return ProviderResult(data={"text": "remote-ok"})

    def reconnect(self):
        pass

    def close(self):
        pass


class _Registry:
    def __init__(self):
        self.discoveries = 0

    def discover(self):
        self.discoveries += 1

    def get(self, name):
        assert name == "unit_remote"
        return _RemoteAdapter


@pytest.mark.parametrize("configured", [False, True])
def test_manager_factory_injection_and_remote_usability(
    make_adapter, local_channel, local_runtime, artifacts, local_paths, configured,
):
    remote = ChannelConfig.model_validate({
        "channel_id": "remote", "provider_id": "unit_remote", "adapter": "unit_remote",
        "enabled": True, "models": [{
            "model_id": "remote-model", "provider_model": "remote-model",
            "operations": [Operation.CHAT],
        }],
    })
    registry = _Registry()
    paths = local_paths if configured else None
    manager = LLMManager(
        ChannelsConfig(channels=[local_channel, remote]), local_runtime, artifacts,
        registry=registry, local_llama_paths=paths,
    )
    try:
        adapter = manager._adapters["yichen_local"]
        assert isinstance(adapter, llama.LocalLlamaAdapter)
        assert adapter.paths is paths
        assert manager.local_llama_paths is paths
        assert registry.discoveries == 1
        assert manager.health()["yichen_local"]["status"] == (
            "ready" if configured else "unconfigured"
        )
        request = _request().model_copy(update={
            "route": LLMRoute(channel_id="remote", model_id="remote-model"),
        })
        assert manager.execute(request).data["text"] == "remote-ok"
        assert len(make_adapter.engines) == int(configured)
        assert all(engine.native_starts == 0 for engine in make_adapter.engines)
    finally:
        manager.close()


def test_runtime_forwards_host_paths_without_starting_runtime(
    config_dir, monkeypatch, make_adapter, local_channel, local_paths,
):
    (config_dir / "channels.json").write_text(
        ChannelsConfig(channels=[local_channel]).model_dump_json(indent=2), encoding="utf-8",
    )
    original_manager = runtime_module.LLMManager
    captured = []

    def manager_factory(*args, **kwargs):
        captured.append(kwargs.get("local_llama_paths"))
        return original_manager(*args, **kwargs)

    monkeypatch.setattr(runtime_module, "LLMManager", manager_factory)
    runtime = runtime_module.LLMCoreRuntime(config_dir, local_llama_paths=local_paths)
    try:
        assert runtime.local_llama_paths is local_paths
        assert runtime.manager.local_llama_paths is local_paths
        assert captured == [local_paths]
        assert all(engine.native_starts == 0 for engine in make_adapter.engines)
    finally:
        runtime.manager.close()
