"""Transport and broker contract tests; no external network or real models.

Broker unit fixtures supply frozen routes and kernel issuance predicates. Production kernel
admission/issuance is tested separately by the integrated current-task suite.
"""

from __future__ import annotations

import json
import threading
from types import SimpleNamespace

import httpx
import pytest

from core.yichen_llm_workbench.contracts import (
    ChannelConfig, ChannelsConfig, JobRequest, ModelSpec, Operation, RuntimeConfig,
)
from core.yichen_llm_workbench.providers import ProviderClient, ProviderExecutionError
from core.yichen_llm_workbench.runtime import WorkbenchRuntime, _claim_v2_owned_runtime
from core.yichen_llm_workbench.v2 import kernel as kernel_module
from core.yichen_llm_workbench.v2.task_runtime_provider import CurrentTaskProviderAdapter, CurrentProviderSubmissionState
from core.yichen_llm_workbench.v2.task_runtime_state import (
    RuntimeAttemptKind, RuntimeAttemptStatus, RuntimeDataRef, RuntimeTaskRegistry,
    RuntimeValueRef,
)


def channel(adapter="openai", **options):
    return ChannelConfig(
        channel_id="test-channel", provider_id="test-provider", adapter=adapter,
        base_url="https://provider.example/v1", enabled=True,
        auth_kind="bearer", api_key="credential-not-for-journal",
        models=[ModelSpec(model_id="test-model", provider_model="physical-model",
                          operations={Operation.CHAT, Operation.EMBEDDING, Operation.RERANK})],
        options=options,
    )


def request(operation=Operation.CHAT, **changes):
    inputs = {
        Operation.CHAT: {"messages": [{"role": "user", "content": "hello"}]},
        Operation.EMBEDDING: {"texts": ["hello"]},
        Operation.RERANK: {"query": "hello", "documents": ["a", "b"]},
    }
    return JobRequest(**{
        "job_id": "task", "step_id": "attempt", "channel_id": "test-channel",
        "model_id": "test-model", "operation": operation, "input": inputs[operation],
        **changes,
    })


CHAT_RESPONSE = {"id": "response-1", "choices": [{
    "message": {"role": "assistant", "content": "done"}, "finish_reason": "stop",
}], "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}}


@pytest.mark.parametrize("operation,response,path", [
    (Operation.CHAT, CHAT_RESPONSE, "chat/completions"),
    (Operation.EMBEDDING, {"data": [{"embedding": [1.0, 0.0]}]}, "embeddings"),
    (Operation.RERANK, {"results": [{"index": 0, "relevance_score": 1.0}]}, "rerank"),
])
def test_observer_receives_adapted_wire_and_original_response_once(operation, response, path):
    seen, outbound = [], []
    raw = json.dumps(response, indent=2).encode()

    def transport(req):
        outbound.append(json.loads(req.content))
        assert req.headers["authorization"] == "Bearer credential-not-for-journal"
        return httpx.Response(200, content=raw, headers={"content-type": "application/json"})

    config = channel()
    client = ProviderClient(config, RuntimeConfig(max_retries=0), transport=httpx.MockTransport(transport))
    client.bind_wire_observer(lambda kind, body: seen.append((kind, body)))
    try:
        client.execute(request(operation), config.models[0])
    finally:
        client.close()
    assert [item[0] for item in seen] == ["model_request", "model_response"]
    assert seen[0][1]["path"] == path
    assert seen[0][1]["body"] == outbound[0]
    assert outbound[0]["model"] == "physical-model"
    assert seen[1][1]["body"]["text"] == raw.decode()
    assert seen[0][1]["transport_call_id"] == seen[1][1]["transport_call_id"]
    assert "credential-not-for-journal" not in json.dumps(seen)


def test_responses_wire_is_not_frozen_messages():
    seen = []
    response = {"id": "r", "output": [{"type": "message", "content": [
        {"type": "output_text", "text": "done"},
    ]}]}
    config = channel(api_variant="responses")
    client = ProviderClient(config, RuntimeConfig(max_retries=0),
                            transport=httpx.MockTransport(lambda req: httpx.Response(200, json=response)))
    client.bind_wire_observer(lambda kind, body: seen.append((kind, body)))
    try:
        client.execute(request(), config.models[0])
    finally:
        client.close()
    wire = seen[0][1]
    assert wire["path"] == "responses"
    assert "input" in wire["body"] and "messages" not in wire["body"]
    assert len(seen) == 2


@pytest.mark.parametrize("failed", [False, True])
def test_ollama_stream_records_raw_chunks_not_synthesized_final(failed):
    lines = [json.dumps({"message": {"content": "a"}, "done": False}),
             json.dumps({"error": "rejected"} if failed else
                        {"message": {"content": "b"}, "done": True, "eval_count": 1})]
    seen = []
    config = channel("ollama", api_variant="native")
    client = ProviderClient(config, RuntimeConfig(max_retries=0), transport=httpx.MockTransport(
        lambda req: httpx.Response(200, text="\n".join(lines) + "\n")))
    client.bind_wire_observer(lambda kind, body: seen.append((kind, body)))
    try:
        if failed:
            with pytest.raises(ProviderExecutionError):
                client.execute(request(), config.models[0])
        else:
            assert client.execute(request(), config.models[0])["data"]["text"] == "ab"
    finally:
        client.close()
    assert len(seen) == 2
    assert seen[1][1]["body"] == {"encoding": "ndjson-lines", "lines": lines}
    assert ("error" in seen[1][1]) is failed


def test_http_rejection_and_retry_have_one_pair_per_physical_call():
    seen, calls = [], []

    def transport(req):
        calls.append(req)
        return httpx.Response(503 if len(calls) == 1 else 200,
                              json={"error": "busy"} if len(calls) == 1 else {"data": [{"embedding": [1]}]})

    config = channel()
    client = ProviderClient(config, RuntimeConfig(max_retries=1), transport=httpx.MockTransport(transport))
    client.bind_wire_observer(lambda kind, body: seen.append((kind, body)))
    try:
        client.execute(request(Operation.EMBEDDING), config.models[0])
    finally:
        client.close()
    assert len(calls) == 2
    assert [kind for kind, _ in seen] == ["model_request", "model_response"] * 2
    assert seen[1][1]["status_code"] == 503
    assert json.loads(seen[1][1]["body"]["text"]) == {"error": "busy"}
    assert seen[0][1]["transport_call_id"] != seen[2][1]["transport_call_id"]


def test_observer_failure_before_send_is_fail_closed():
    calls = []
    config = channel()
    client = ProviderClient(config, RuntimeConfig(max_retries=0), transport=httpx.MockTransport(
        lambda req: calls.append(req) or httpx.Response(200, json=CHAT_RESPONSE)))

    def failed_observer(kind, body):
        raise OSError("journal unavailable")

    client.bind_wire_observer(failed_observer)
    try:
        with pytest.raises(OSError, match="journal unavailable"):
            client.execute(request(), config.models[0])
    finally:
        client.close()
    assert calls == []


@pytest.fixture
def broker(monkeypatch):
    config = channel()
    calls, seen = [], []

    def factory(ch, settings):
        def transport(req):
            calls.append(req)
            return httpx.Response(200, json=CHAT_RESPONSE)
        return ProviderClient(ch, settings, transport=httpx.MockTransport(transport))

    runtime = WorkbenchRuntime(RuntimeConfig(max_retries=0, worker_threads=1, max_active_jobs=1), ChannelsConfig(channels=[config]),
                               provider_factory=factory)
    registry = RuntimeTaskRegistry()

    class Kernel:
        def current_provider_channel_snapshot(self, request):
            assert request.channel_id == config.channel_id
            assert request.model_id == config.models[0].model_id
            assert request.definition_fingerprint == fingerprint
            return config.model_copy(deep=True)

    kernel = Kernel()
    consumed = set()
    monkeypatch.setattr(kernel_module, "_kernel_can_claim_provider_runtime",
                        lambda owner, *, runtime: owner is kernel)
    monkeypatch.setattr(kernel_module, "_kernel_can_issue_current_provider",
                        lambda owner, *, runtime, executor:
                        owner is kernel and executor is kernel.adapter, raising=False)

    def consume(issuer, *, executor, owner, token, request):
        if (issuer is not kernel or executor is not kernel.adapter
                or registry.get(token.execution_id) is not owner
                or owner.snapshot().cancel_ref is not None
                or owner.attempt(token).status is not RuntimeAttemptStatus.DISPATCHED
                or (token.execution_id, token.attempt_id) in consumed):
            return False
        consumed.add((token.execution_id, token.attempt_id))
        return True

    monkeypatch.setattr(kernel_module, "_kernel_consume_current_provider_dispatch", consume, raising=False)
    runtime.start()
    fingerprint = runtime.route_definition_fingerprint(config, config.models[0])
    _claim_v2_owned_runtime(runtime, kernel, "provider")
    adapter = CurrentTaskProviderAdapter(kernel=kernel, host=SimpleNamespace(_runtime=runtime))
    kernel.adapter = adapter
    adapter.bind()
    yield SimpleNamespace(runtime=runtime, adapter=adapter, registry=registry, calls=calls,
                          seen=seen, fingerprint=fingerprint, consumed=consumed, kernel=kernel)
    adapter.stop()
    adapter.retire()


def admitted_attempt(broker, task="task"):
    owner = broker.registry.admit(execution_id=task, command_id="admit:" + task,
                                  admission=RuntimeValueRef("input", ()))
    token = owner.claim_attempt(expected=owner.snapshot().version, command_id="claim",
                                attempt_id="attempt", kind=RuntimeAttemptKind.MODEL,
                                request_ref=RuntimeDataRef("request")).attempt
    owner.mark_dispatched(expected=owner.snapshot().version, command_id="dispatch", token=token)
    req = request(job_id=task, definition_fingerprint=broker.fingerprint)
    return owner, token, req


def terminal(broker, owner, token):
    result = broker.adapter.wait(owner, token, timeout_seconds=5)
    assert result["state"] in {"succeeded", "failed", "cancelled"}
    assert result["physical_finished"] is True
    return result


def test_failed_submit_before_registration_is_proven_not_executed(broker, monkeypatch):
    owner, token, req = admitted_attempt(broker)

    def reject(*args, **kwargs):
        raise RuntimeError("pre-registration rejection")

    monkeypatch.setattr(broker.runtime, "_submit_impl", reject)
    with pytest.raises(RuntimeError, match="pre-registration"):
        broker.adapter.submit(owner, token, req)
    outcome = broker.adapter.submission_outcome(owner, token)
    assert outcome.state is CurrentProviderSubmissionState.NOT_REGISTERED
    assert outcome.execution_started is False
    assert not broker.calls


def test_lost_submit_return_preserves_actual_job_without_wire_observer(broker, monkeypatch):
    owner, token, req = admitted_attempt(broker)
    invoke = broker.adapter._invoke

    def lose_return(operation, *args, **kwargs):
        result = invoke(operation, *args, **kwargs)
        if operation == "submit":
            invoke("wait", token.execution_id, token.attempt_id, timeout_seconds=5)
            raise RuntimeError("submit return lost after physical completion")
        return result

    monkeypatch.setattr(broker.adapter, "_invoke", lose_return)
    with pytest.raises(RuntimeError, match="return lost"):
        broker.adapter.submit(owner, token, req)
    outcome = broker.adapter.submission_outcome(owner, token)
    assert outcome.state is CurrentProviderSubmissionState.REGISTERED
    assert outcome.execution_started and outcome.physical_finished
    assert len(broker.calls) == 1
    assert terminal(broker, owner, token)["output"]["usage"]["total_tokens"] == 5
    broker.adapter.consume_terminal(owner, token)
    with pytest.raises(RuntimeError, match="after terminal consumption"):
        broker.adapter.submission_outcome(owner, token)
    broker.adapter.release_session(owner)


def test_unavailable_registration_query_is_unknown_not_not_executed(broker, monkeypatch):
    owner, token, req = admitted_attempt(broker)
    broker.adapter.submit(owner, token, req)
    invoke = broker.adapter._invoke

    def reject_query(operation, *args, **kwargs):
        if operation == "submission_outcome":
            raise RuntimeError("registration cannot be observed")
        return invoke(operation, *args, **kwargs)

    monkeypatch.setattr(broker.adapter, "_invoke", reject_query)
    outcome = broker.adapter.submission_outcome(owner, token)
    assert outcome.state is CurrentProviderSubmissionState.UNKNOWN
    assert outcome.execution_started is None
    terminal(broker, owner, token)


def test_main_and_child_share_registered_runtime_and_consume_once(broker):
    for task in ("main", "child"):
        owner, token, req = admitted_attempt(broker, task)
        broker.adapter.submit(owner, token, req,
                              wire_observer=lambda kind, body: broker.seen.append((kind, body)))
        assert terminal(broker, owner, token)["state"] == "succeeded"
        with pytest.raises(RuntimeError, match="single-use"):
            broker.adapter.submit(owner, token, req)
        broker.adapter.consume_terminal(owner, token)
        assert broker.adapter.release_session(owner)["released"]
    assert len(broker.calls) == 2 and len(broker.seen) == 4
    assert broker.consumed == {("main", "attempt"), ("child", "attempt")}


def test_direct_runtime_submit_and_cancelled_owner_cannot_dispatch(broker):
    owner, token, req = admitted_attempt(broker)
    with pytest.raises(RuntimeError, match="kernel_owned"):
        broker.runtime.submit(req)
    owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef("cancelled"))
    with pytest.raises(RuntimeError, match="execution_unauthorized"):
        broker.adapter.submit(owner, token, req)
    assert broker.calls == [] and broker.consumed == set()


def test_foreign_owner_cannot_observe_bound_attempt(broker):
    owner, token, req = admitted_attempt(broker)
    broker.adapter.submit(owner, token, req)
    other = RuntimeTaskRegistry().admit(execution_id="task", command_id="admit",
                                        admission=RuntimeValueRef("other", ()))
    with pytest.raises(RuntimeError, match="matching submitted attempt"):
        broker.adapter.poll(other, token)
    assert terminal(broker, owner, token)["state"] == "succeeded"
    broker.adapter.consume_terminal(owner, token)
    broker.adapter.release_session(owner)


def test_local_server_observer_records_post_adaptation_wire(monkeypatch):
    from core.yichen_llm_workbench.local_deploy.server import LocalLlamaServerSession

    seen, outbound, finished = [], [], []
    session = object.__new__(LocalLlamaServerSession)
    session.model_id = "local-model"
    session.generation_read_timeout_seconds = 5
    session._ensure_running = lambda: None
    session._finish_request = lambda *args: finished.append(args)

    def transport(req):
        outbound.append(json.loads(req.content))
        return httpx.Response(200, json=CHAT_RESPONSE)

    with httpx.Client(base_url="http://127.0.0.1:12345", transport=httpx.MockTransport(transport)) as client:
        session._require_client = lambda: client
        result = session.chat([{"role": "user", "content": "hi"}], {"temperature": 0.3},
                              wire_observer=lambda kind, body: seen.append((kind, body)))
    assert result["data"]["text"] == "done"
    assert len(seen) == 2 and len(finished) == 1
    assert seen[0][1]["body"] == outbound[0]
    assert outbound[0]["stream"] is False
    assert outbound[0]["model"] == "local-model"
    assert json.loads(seen[1][1]["body"]["text"]) == CHAT_RESPONSE


def test_transport_error_is_recorded_without_credential_bearing_exception_text():
    seen = []

    def transport(req):
        raise httpx.ConnectError("url?api_key=credential-not-for-journal", request=req)

    config = channel()
    client = ProviderClient(config, RuntimeConfig(max_retries=0), transport=httpx.MockTransport(transport))
    client.bind_wire_observer(lambda kind, body: seen.append((kind, body)))
    try:
        with pytest.raises(ProviderExecutionError):
            client.execute(request(), config.models[0])
    finally:
        client.close()
    assert len(seen) == 2
    assert seen[1][1]["error"]["code"] == "llm.provider_unreachable"
    assert seen[1][1]["body_complete"] is False
    assert "credential-not-for-journal" not in json.dumps(seen)


def test_retirement_rejects_running_runtime(broker):
    with pytest.raises(RuntimeError, match="not_quiescent"):
        broker.adapter.retire()


def test_cancellation_waits_for_physical_cleanup_and_preserves_late_usage(broker, monkeypatch):
    started, finish = threading.Event(), threading.Event()

    def execute(client, req, model):
        started.set()
        assert finish.wait(5)
        return {"data": {"text": "late"}, "usage": {"input_tokens": 7, "output_tokens": 3}, "artifacts": []}

    monkeypatch.setattr(ProviderClient, "execute", execute)
    owner, token, req = admitted_attempt(broker)
    broker.adapter.submit(owner, token, req)
    try:
        assert started.wait(5)
        owner.request_cancel(command_id="cancel", reason_ref=RuntimeDataRef("cancel"))
        result = broker.adapter.cancel(owner, token)
        assert result["physical_finished"] is False
        assert broker.adapter.wait(owner, token, timeout_seconds=0.01)["state"] == "pending"
        with pytest.raises(RuntimeError, match="terminal"):
            broker.adapter.consume_terminal(owner, token)
    finally:
        finish.set()
    result = terminal(broker, owner, token)
    assert result["state"] == "cancelled"
    assert result["late_output"]["usage"] == {"input_tokens": 7, "output_tokens": 3}
    broker.adapter.consume_terminal(owner, token)
    broker.adapter.release_session(owner)


def test_queued_cancellation_sets_completion_without_physical_dispatch(broker, monkeypatch):
    started, finish = threading.Event(), threading.Event()

    def execute(client, req, model):
        started.set()
        assert finish.wait(5)
        return {"data": {"text": "done"}, "usage": {}, "artifacts": []}

    monkeypatch.setattr(ProviderClient, "execute", execute)
    first_owner, first_token, first_req = admitted_attempt(broker, "first")
    second_owner, second_token, second_req = admitted_attempt(broker, "second")
    broker.adapter.submit(first_owner, first_token, first_req)
    try:
        assert started.wait(5)
        broker.adapter.submit(second_owner, second_token, second_req)
        broker.adapter.cancel(second_owner, second_token)
        second_result = terminal(broker, second_owner, second_token)
        assert second_result["state"] == "cancelled"
        assert "late_output" not in second_result
        broker.adapter.consume_terminal(second_owner, second_token)
        broker.adapter.release_session(second_owner)
    finally:
        finish.set()
    terminal(broker, first_owner, first_token)
    broker.adapter.consume_terminal(first_owner, first_token)
    broker.adapter.release_session(first_owner)
