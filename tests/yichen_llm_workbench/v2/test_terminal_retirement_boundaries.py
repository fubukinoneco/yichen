from __future__ import annotations

import time

import pytest

import core.yichen_llm_workbench.v2.kernel as kernel_module
from core.yichen_llm_workbench.contracts import (
    ChannelConfig,
    ChannelsConfig,
    ModelSpec,
    RuntimeConfig,
)
from core.yichen_llm_workbench.providers import ProviderAbortResult
from core.yichen_llm_workbench.runtime import (
    WorkbenchRuntime,
    _invoke_v2_owned_runtime,
    _v2_owned_runtime_provider_factory_is_exact,
)


class _RetirementOwner:
    def __init__(self) -> None:
        self.capability = object()

    def _validate_terminal_retirement_capability(
        self,
        capability: object,
        *,
        component: str,
    ) -> None:
        if capability is not self.capability or component != "runtime":
            raise RuntimeError("retirement capability is foreign")


class _Executor:
    def __init__(self, owner: object, runtime: WorkbenchRuntime) -> None:
        self._production_kernel = owner
        self._runtime = runtime
        self._task_store = object()
        self._effect_queue = object()

    @staticmethod
    def _runtime_submit_scope_is_consumed(*, request: object) -> bool:
        return request is not None


class _ImmediateProvider:
    def execute(self, request, _model):
        return {
            "data": {"text": request.job_id},
            "artifacts": [],
            "usage": None,
        }

    def close(self) -> None:
        return None

    def abort(self) -> ProviderAbortResult:
        return ProviderAbortResult(
            provider_interrupted=True,
            resources_released=True,
            diagnostic="test-provider-retired",
        )


def _runtime(provider_factory) -> WorkbenchRuntime:
    channel = ChannelConfig(
        channel_id="local-test",
        provider_id="local-test",
        adapter="ollama",
        enabled=True,
        base_url="http://127.0.0.1:1",
        auth_kind="none",
        max_concurrent=1,
        models=[
            ModelSpec(
                model_id="chat-model",
                provider_model="chat-model",
                operations={"chat"},
            )
        ],
        options={"api_variant": "native"},
    )
    return WorkbenchRuntime(
        RuntimeConfig(
            worker_threads=1,
            queue_capacity=1,
            completed_job_ttl_seconds=86_400,
        ),
        ChannelsConfig(channels=[channel]),
        provider_factory=provider_factory,
    )


def _wait_for_terminal(
    runtime: WorkbenchRuntime,
    executor: object,
) -> None:
    deadline = time.monotonic() + 2.0
    while time.monotonic() < deadline:
        result = _invoke_v2_owned_runtime(
            runtime,
            executor,
            "provider",
            "poll",
            "retire-job",
            "step-1",
        )
        if result["state"] == "succeeded":
            return
        time.sleep(0.005)
    raise AssertionError("provider job did not reach a terminal state")


def test_terminal_retire_releases_both_roles_and_terminal_cache_without_ttl(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    owner = _RetirementOwner()
    def provider_factory(_channel, _runtime):
        return _ImmediateProvider()
    runtime = _runtime(provider_factory)
    provider_executor = _Executor(owner, runtime)
    child_executor = _Executor(owner, runtime)
    monkeypatch.setattr(
        kernel_module,
        "_kernel_can_claim_provider_runtime",
        lambda candidate, *, runtime: candidate is owner,
    )
    monkeypatch.setattr(
        kernel_module,
        "_kernel_can_issue_provider_components",
        lambda candidate, **_kwargs: candidate is owner,
    )
    monkeypatch.setattr(
        kernel_module,
        "_kernel_can_issue_child_runtime_ingress",
        lambda candidate, **_kwargs: candidate is owner,
    )

    runtime.start()
    runtime._claim_v2_provider_execution(owner)
    runtime._bind_v2_provider_executor(owner, provider_executor)
    runtime._bind_v2_child_executor(owner, child_executor)
    assert _v2_owned_runtime_provider_factory_is_exact(
        runtime,
        owner,
        provider_executor,
        provider_factory,
    )
    with pytest.raises(
        RuntimeError,
        match="llm.workbench.v2_runtime_retirement_not_quiescent",
    ):
        runtime._retire_v2_execution(
            owner,
            provider_executor,
            child_executor,
            _retirement_capability=owner.capability,
        )

    _invoke_v2_owned_runtime(
        runtime,
        provider_executor,
        "provider",
        "submit",
        {
            "job_id": "retire-job",
            "step_id": "step-1",
            "channel_id": "local-test",
            "model_id": "chat-model",
            "operation": "chat",
            "input": {"messages": [{"role": "user", "content": "hello"}]},
            "parameters": {},
        },
    )
    _wait_for_terminal(runtime, provider_executor)
    _invoke_v2_owned_runtime(
        runtime,
        provider_executor,
        "provider",
        "stop",
    )

    assert runtime.health()["running"] is False
    assert runtime._jobs
    assert runtime._runtime_config.completed_job_ttl_seconds == 86_400
    assert runtime._retire_v2_execution(
        owner,
        provider_executor,
        child_executor,
        _retirement_capability=owner.capability,
    ) == 1
    assert runtime._jobs == {}
    assert runtime._v2_provider_kernel_owner is None
    assert runtime._provider_factory is provider_factory

    runtime.start()
    runtime.stop()


def test_v2_terminal_consume_is_private_immediate_and_idempotent(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    owner = _RetirementOwner()
    runtime = _runtime(lambda _channel, _runtime: _ImmediateProvider())
    provider_executor = _Executor(owner, runtime)
    child_executor = _Executor(owner, runtime)
    monkeypatch.setattr(
        kernel_module,
        "_kernel_can_claim_provider_runtime",
        lambda candidate, *, runtime: candidate is owner,
    )
    monkeypatch.setattr(
        kernel_module,
        "_kernel_can_issue_provider_components",
        lambda candidate, **_kwargs: candidate is owner,
    )
    monkeypatch.setattr(
        kernel_module,
        "_kernel_can_issue_child_runtime_ingress",
        lambda candidate, **_kwargs: candidate is owner,
    )

    runtime.start()
    runtime._claim_v2_provider_execution(owner)
    runtime._bind_v2_provider_executor(owner, provider_executor)
    runtime._bind_v2_child_executor(owner, child_executor)
    _invoke_v2_owned_runtime(
        runtime,
        provider_executor,
        "provider",
        "submit",
        {
            "job_id": "retire-job",
            "step_id": "step-1",
            "channel_id": "local-test",
            "model_id": "chat-model",
            "operation": "chat",
            "input": {"messages": [{"role": "user", "content": "hello"}]},
            "parameters": {},
        },
    )
    _wait_for_terminal(runtime, provider_executor)

    consumed = _invoke_v2_owned_runtime(
        runtime,
        provider_executor,
        "provider",
        "consume_terminal",
        "retire-job",
        "step-1",
    )
    assert consumed["consumed"] is True
    assert consumed["already_consumed"] is False
    assert runtime._jobs == {}
    repeated = _invoke_v2_owned_runtime(
        runtime,
        provider_executor,
        "provider",
        "consume_terminal",
        "retire-job",
        "step-1",
    )
    assert repeated["consumed"] is False
    assert repeated["already_consumed"] is True
    with pytest.raises(
        RuntimeError,
        match="llm.workbench.v2_session_scope_invalid",
    ):
        _invoke_v2_owned_runtime(
            runtime,
            child_executor,
            "child",
            "release_session",
            "retire-job",
        )
    assert _invoke_v2_owned_runtime(
        runtime,
        provider_executor,
        "provider",
        "release_session",
        "retire-job",
    )["released"] is True

    _invoke_v2_owned_runtime(
        runtime,
        child_executor,
        "child",
        "submit",
        {
            "job_id": "child-job",
            "step_id": "step-1",
            "channel_id": "local-test",
            "model_id": "chat-model",
            "operation": "chat",
            "input": {"messages": [{"role": "user", "content": "hello"}]},
            "parameters": {},
        },
    )
    deadline = time.monotonic() + 2.0
    while time.monotonic() < deadline:
        child_terminal = _invoke_v2_owned_runtime(
            runtime,
            child_executor,
            "child",
            "poll",
            "child-job",
            "step-1",
        )
        if child_terminal["state"] == "succeeded":
            break
        time.sleep(0.005)
    else:
        raise AssertionError("Child provider job did not reach terminal state")
    with pytest.raises(
        RuntimeError,
        match="llm.workbench.v2_terminal_consume_conflict",
    ):
        _invoke_v2_owned_runtime(
            runtime,
            provider_executor,
            "provider",
            "consume_terminal",
            "child-job",
            "step-1",
        )
    assert _invoke_v2_owned_runtime(
        runtime,
        child_executor,
        "child",
        "consume_terminal",
        "child-job",
        "step-1",
    )["consumed"] is True
    with pytest.raises(
        RuntimeError,
        match="llm.workbench.v2_session_scope_invalid",
    ):
        _invoke_v2_owned_runtime(
            runtime,
            provider_executor,
            "provider",
            "release_session",
            "child-job",
        )
    assert _invoke_v2_owned_runtime(
        runtime,
        child_executor,
        "child",
        "release_session",
        "child-job",
    )["released"] is True
    assert _invoke_v2_owned_runtime(
        runtime,
        child_executor,
        "child",
        "release_session",
        "child-job",
    )["released"] is True

    with pytest.raises(RuntimeError, match="llm.workbench.v2_provider_kernel_owned"):
        runtime.poll("retire-job", "step-1")
    _invoke_v2_owned_runtime(runtime, provider_executor, "provider", "stop")
    assert runtime._retire_v2_execution(
        owner,
        provider_executor,
        child_executor,
        _retirement_capability=owner.capability,
    ) == 0


def test_legacy_terminal_poll_remains_available_until_normal_cleanup() -> None:
    runtime = _runtime(lambda _channel, _runtime: _ImmediateProvider())
    runtime.start()
    runtime.submit(
        {
            "job_id": "legacy-job",
            "step_id": "step-1",
            "channel_id": "local-test",
            "model_id": "chat-model",
            "operation": "chat",
            "input": {"messages": [{"role": "user", "content": "hello"}]},
            "parameters": {},
        }
    )
    deadline = time.monotonic() + 2.0
    while time.monotonic() < deadline:
        terminal = runtime.poll("legacy-job", "step-1")
        if terminal["state"] == "succeeded":
            break
        time.sleep(0.005)
    else:
        raise AssertionError("legacy provider job did not reach terminal state")
    assert runtime.poll("legacy-job", "step-1")["state"] == "succeeded"
    assert runtime._jobs
    runtime.stop()
