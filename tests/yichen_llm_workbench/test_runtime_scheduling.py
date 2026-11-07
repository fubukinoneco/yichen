from __future__ import annotations

import json
import os
import subprocess
import sys
import threading
import time
from collections.abc import Callable
from collections import defaultdict
from pathlib import Path
from typing import Any

import pytest

import core.yichen_llm_workbench.runtime as workbench_runtime_module
from core.yichen_llm_workbench.contracts import (
    ChannelConfig,
    ChannelsConfig,
    ModelSpec,
    RuntimeConfig,
)
from core.yichen_llm_workbench.providers import (
    ProviderAbortResult,
    ProviderExecutionError,
)
from core.yichen_llm_workbench.runtime import WorkbenchRuntime


PROJECT_ROOT = Path(__file__).resolve().parents[2]


def test_bounded_error_message_preserves_validation_tail() -> None:
    helper = workbench_runtime_module._bounded_error_message
    short = "short message"
    assert helper(short) == short

    long_message = (
        "head-" + ("x" * 9_000) + "-tail: $.action.candidates.0.local_key"
    )
    bounded = helper(long_message)
    assert len(bounded) < len(long_message)
    assert bounded.startswith("head-")
    assert bounded.endswith("$.action.candidates.0.local_key")
    assert "...[truncated]..." in bounded


def _channel(channel_id: str, *, max_concurrent: int = 1) -> ChannelConfig:
    return ChannelConfig(
        channel_id=channel_id,
        provider_id=channel_id,
        adapter="ollama",
        enabled=True,
        base_url="http://127.0.0.1:11434",
        auth_kind="none",
        max_concurrent=max_concurrent,
        models=[
            ModelSpec(
                model_id="chat-model",
                provider_model="chat-model",
                operations={"chat"},
            )
        ],
        options={"api_variant": "native"},
    )


def _request(job_id: str, channel_id: str) -> dict[str, Any]:
    return {
        "job_id": job_id,
        "step_id": "step-1",
        "channel_id": channel_id,
        "model_id": "chat-model",
        "operation": "chat",
        "input": {"messages": [{"role": "user", "content": "hello"}]},
        "parameters": {},
    }


class _BlockingProvider:
    def __init__(self, harness: "_SchedulingHarness", channel: ChannelConfig) -> None:
        self._harness = harness
        self._channel = channel

    def execute(self, request: Any, _model: ModelSpec) -> dict[str, Any]:
        channel_id = self._channel.channel_id
        with self._harness.lock:
            self._harness.running[channel_id] += 1
            self._harness.peak[channel_id] = max(
                self._harness.peak[channel_id],
                self._harness.running[channel_id],
            )
            self._harness.started[channel_id].append(request.job_id)
            self._harness.entered[channel_id].set()
        self._harness.release[channel_id].wait(timeout=2)
        with self._harness.lock:
            self._harness.running[channel_id] -= 1
        return {"data": {"text": request.job_id}, "artifacts": [], "usage": None}

    def close(self) -> None:
        return


class _SchedulingHarness:
    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.entered = defaultdict(threading.Event)
        self.release = defaultdict(threading.Event)
        self.running = defaultdict(int)
        self.peak = defaultdict(int)
        self.started: dict[str, list[str]] = defaultdict(list)

    def provider(
        self, channel: ChannelConfig, _runtime: RuntimeConfig
    ) -> _BlockingProvider:
        return _BlockingProvider(self, channel)


class _AbortableProvider:
    def __init__(self) -> None:
        self.entered = threading.Event()
        self.released = threading.Event()
        self.abort_calls = 0
        self._abort_lock = threading.Lock()
        self._abort_result: ProviderAbortResult | None = None

    def execute(self, request: Any, _model: ModelSpec) -> dict[str, Any]:
        self.entered.set()
        self.released.wait(timeout=2)
        return {"data": {"text": request.job_id}, "artifacts": [], "usage": None}

    def abort(self) -> ProviderAbortResult:
        with self._abort_lock:
            if self._abort_result is None:
                self.abort_calls += 1
                self.released.set()
                self._abort_result = ProviderAbortResult(
                    provider_interrupted=True,
                    resources_released=False,
                    diagnostic="llm.test_provider_release_deferred",
                )
            return self._abort_result

    def close(self) -> None:
        return


class _TerminalResourceProvider:
    def __init__(self, *, fail: bool = False, release_succeeds: bool = True) -> None:
        self.fail = fail
        self.release_succeeds = release_succeeds
        self.executed = threading.Event()
        self.abort_calls = 0
        self._abort_lock = threading.Lock()
        self._abort_result: ProviderAbortResult | None = None

    def execute(self, request: Any, _model: ModelSpec) -> dict[str, Any]:
        self.executed.set()
        if self.fail:
            raise RuntimeError("terminal provider failure")
        return {"data": {"text": request.job_id}, "artifacts": [], "usage": None}

    def abort(self) -> ProviderAbortResult:
        with self._abort_lock:
            if self._abort_result is None:
                self.abort_calls += 1
                self._abort_result = ProviderAbortResult(
                    provider_interrupted=True,
                    resources_released=self.release_succeeds,
                    diagnostic=(
                        "llm.test_terminal_release_completed"
                        if self.release_succeeds
                        else "llm.test_terminal_release_failed"
                    ),
                )
            return self._abort_result

    def close(self) -> None:
        return


class _BlockingTerminalAbortProvider(_TerminalResourceProvider):
    def __init__(self) -> None:
        super().__init__(release_succeeds=True)
        self.abort_started = threading.Event()
        self.release_abort = threading.Event()

    def abort(self) -> ProviderAbortResult:
        with self._abort_lock:
            if self._abort_result is None:
                self.abort_calls += 1
                self.abort_started.set()
                self.release_abort.wait(timeout=2)
                self._abort_result = ProviderAbortResult(
                    provider_interrupted=True,
                    resources_released=True,
                    diagnostic="llm.test_terminal_release_completed",
                )
            return self._abort_result


class _RetryableProvider:
    def __init__(self) -> None:
        self.calls = 0

    def execute(self, request: Any, _model: ModelSpec) -> dict[str, Any]:
        self.calls += 1
        if self.calls == 1:
            raise ProviderExecutionError(
                "llm.resource_stage1_host_unavailable",
                "transient host failure",
                retryable=True,
            )
        return {"data": {"text": "ok"}, "artifacts": [], "usage": None}

    def close(self) -> None:
        return


class _CheckpointedFailureProvider:
    def __init__(self) -> None:
        self.calls = 0

    def execute(self, _request: Any, _model: ModelSpec) -> dict[str, Any]:
        self.calls += 1
        raise ProviderExecutionError(
            "llm.tool_timeout",
            "the retained tool session timed out",
            retryable=True,
            usage={
                "input_tokens": 120,
                "output_tokens": 10,
                "total_tokens": 130,
                "provider_calls": 2,
            },
            session_checkpoint_available=True,
            tool_requests_current_step=2,
        )

    def close(self) -> None:
        return


class _NoCheckpointTimeoutProvider:
    def __init__(self, code: str) -> None:
        self.code = code
        self.calls = 0

    def execute(self, _request: Any, _model: ModelSpec) -> dict[str, Any]:
        self.calls += 1
        raise ProviderExecutionError(
            self.code,
            "tool effect may be unknown",
            retryable=True,
        )

    def close(self) -> None:
        return


class _ProtocolCorrectionFailureProvider:
    def execute(self, _request: Any, _model: ModelSpec) -> dict[str, Any]:
        raise ProviderExecutionError(
            "llm.protocol_corrections_exhausted",
            "the model exceeded the protocol correction budget",
            protocol_correction_kinds=(
                "non_protocol",
                "tool_request_invalid",
                "arguments_invalid",
                "finalize_required",
            ),
            protocol_correction_details=(
                {
                    "kind": "non_protocol",
                    "reason_code": "non_protocol_text",
                    "response_len": 12,
                },
                {
                    "kind": "tool_request_invalid",
                    "reason_code": "native_call_id_invalid",
                    "tool_name": "resource_stage1_boundary_write",
                    "response_len": 128,
                },
                {
                    "kind": "arguments_invalid",
                    "reason_code": "schema.required",
                    "tool_name": "resource_stage1_boundary_write",
                    "action_kind": "upsert_candidate_batch",
                    "schema_path": "$/oneOf/0/properties/action/required",
                    "validator": "required",
                    "instance_path": "$.cells.2.source",
                    "actual_type": "array",
                    "expected_rule": "array must contain at least 1 item(s)",
                    "repair_lineage_id": "a" * 32,
                    "actual_value": "PRIVATE_STAGE1_CELL_VALUE",
                    "response_len": 384,
                },
                {
                    "kind": "finalize_required",
                    "reason_code": "finalize_required",
                    "response_len": 80,
                },
            ),
        )

    def close(self) -> None:
        return


class _Stage1HostFailureProvider:
    def execute(self, _request: Any, _model: ModelSpec) -> dict[str, Any]:
        cause = (
            "resource.stage1_host.storage_rejected.invalidrecord"
            ".a.fact_write.i.tool_receipt_revision_mismatch.f.current_revision"
        )
        raise ProviderExecutionError(
            "llm.tool_package_host_failed",
            "the package tool host call failed",
            detail=cause,
        )

    def close(self) -> None:
        return


def _wait_until(predicate: Callable[[], bool], *, timeout: float = 0.5) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(0.005)
    return predicate()


def test_same_channel_backlog_does_not_block_an_idle_channel() -> None:
    harness = _SchedulingHarness()
    channels = ChannelsConfig(channels=[_channel("channel-a"), _channel("channel-b")])
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=2, queue_capacity=1),
        channels,
        provider_factory=harness.provider,
    )
    runtime.start()
    try:
        runtime.submit(_request("a-1", "channel-a"))
        assert harness.entered["channel-a"].wait(timeout=0.5)
        runtime.submit(_request("a-2", "channel-a"))
        submitted = runtime.submit(_request("b-1", "channel-b"))

        assert harness.entered["channel-b"].wait(timeout=0.5)
        assert submitted["resolved_route"]["channel_id"] == "channel-b"
        assert submitted["resolved_route"]["model_id"] == "chat-model"
        assert len(submitted["resolved_route"]["definition_fingerprint"]) == 64
        time.sleep(0.02)
        assert harness.started["channel-a"] == ["a-1"]
        assert harness.peak["channel-a"] == 1
    finally:
        harness.release["channel-a"].set()
        harness.release["channel-b"].set()
        runtime.stop()


def test_retryable_host_failure_is_not_blindly_replayed() -> None:
    provider = _RetryableProvider()
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=2),
        ChannelsConfig(channels=[_channel("channel-a")]),
        provider_factory=lambda _channel, _runtime: provider,
    )
    runtime.start()
    try:
        runtime.submit(_request("retryable-job", "channel-a"))
        assert _wait_until(
            lambda: runtime.poll("retryable-job", "step-1")["state"] == "failed",
            timeout=1.0,
        )
        assert provider.calls == 1
    finally:
        runtime.stop()


def test_checkpointed_failure_is_not_blindly_retried_and_persists_usage() -> None:
    provider = _CheckpointedFailureProvider()
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=1),
        ChannelsConfig(channels=[_channel("channel-a")]),
        provider_factory=lambda _channel, _runtime: provider,
    )
    runtime.start()
    try:
        runtime.submit(_request("checkpointed-failure", "channel-a"))
        assert _wait_until(
            lambda: runtime.poll("checkpointed-failure", "step-1")["state"]
            == "failed"
        )
        error = runtime.poll("checkpointed-failure", "step-1")["error"]

        assert provider.calls == 1
        assert error["session_checkpoint_available"] is True
        assert error["usage"] == {
            "input_tokens": 120,
            "output_tokens": 10,
            "total_tokens": 130,
            "provider_calls": 2,
        }
        assert error["tool_requests_current_step"] == 2
    finally:
        runtime.stop()


@pytest.mark.parametrize(
    "code",
    ["llm.tool_timeout", "llm.resource_stage1_host_timeout"],
)
def test_no_checkpoint_tool_or_host_timeout_is_not_blindly_retried(
    code: str,
) -> None:
    provider = _NoCheckpointTimeoutProvider(code)
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=1),
        ChannelsConfig(channels=[_channel("channel-a")]),
        provider_factory=lambda _channel, _runtime: provider,
    )
    runtime.start()
    try:
        runtime.submit(_request("unknown-tool-effect", "channel-a"))
        assert _wait_until(
            lambda: runtime.poll("unknown-tool-effect", "step-1")["state"]
            == "failed"
        )
        assert provider.calls == 1
    finally:
        runtime.stop()


def test_protocol_correction_failure_returns_only_safe_structured_summary() -> None:
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=1),
        ChannelsConfig(channels=[_channel("channel-a")]),
        provider_factory=lambda _channel, _runtime: (
            _ProtocolCorrectionFailureProvider()
        ),
    )
    runtime.start()
    try:
        runtime.submit(_request("protocol-summary", "channel-a"))
        assert _wait_until(
            lambda: runtime.poll("protocol-summary", "step-1")["state"]
            == "failed"
        )
        error = runtime.poll("protocol-summary", "step-1")["error"]

        assert error["retryability"] == "manual"
        assert error["protocol_corrections"] == {
            "count": 4,
            "kinds": [
                "non_protocol",
                "tool_request_invalid",
                "arguments_invalid",
                "finalize_required",
            ],
            "details": [
                {
                    "kind": "non_protocol",
                    "reason_code": "non_protocol_text",
                    "response_len": 12,
                },
                {
                    "kind": "tool_request_invalid",
                    "reason_code": "native_call_id_invalid",
                    "tool_name": "resource_stage1_boundary_write",
                    "response_len": 128,
                },
                {
                    "kind": "arguments_invalid",
                    "reason_code": "schema.required",
                    "tool_name": "resource_stage1_boundary_write",
                    "action_kind": "upsert_candidate_batch",
                    "schema_path": "$/oneOf/0/properties/action/required",
                    "validator": "required",
                    "instance_path": "$.cells.2.source",
                    "actual_type": "array",
                    "expected_rule": "array must contain at least 1 item(s)",
                    "repair_lineage_id": "a" * 32,
                    "response_len": 384,
                },
                {
                    "kind": "finalize_required",
                    "reason_code": "finalize_required",
                    "response_len": 80,
                },
            ],
        }
        assert "PRIVATE_STAGE1_CELL_VALUE" not in json.dumps(
            error,
            ensure_ascii=False,
        )
        assert set(error) == {
            "code",
            "category",
            "message_key",
            "message",
            "retryability",
            "severity",
            "protocol_corrections",
        }
    finally:
        runtime.stop()


def test_stage1_host_failure_preserves_only_the_stable_cause_code() -> None:
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=1),
        ChannelsConfig(channels=[_channel("channel-a")]),
        provider_factory=lambda _channel, _runtime: _Stage1HostFailureProvider(),
    )
    runtime.start()
    try:
        runtime.submit(_request("stage1-host-cause", "channel-a"))
        assert _wait_until(
            lambda: runtime.poll("stage1-host-cause", "step-1")["state"]
            == "failed"
        )
        error = runtime.poll("stage1-host-cause", "step-1")["error"]

        assert error["retryability"] == "manual"
        assert error["cause_code"] == (
            "resource.stage1_host.storage_rejected.invalidrecord"
            ".a.fact_write.i.tool_receipt_revision_mismatch.f.current_revision"
        )
    finally:
        runtime.stop()


def test_global_max_active_jobs_queues_beyond_the_cap() -> None:
    harness = _SchedulingHarness()
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=8, max_active_jobs=2, queue_capacity=8),
        ChannelsConfig(
            channels=[
                _channel("channel-a", max_concurrent=2),
                _channel("channel-b", max_concurrent=2),
            ]
        ),
        provider_factory=harness.provider,
    )
    runtime.start()
    try:
        for job_id in ("a1", "a2", "b1", "b2"):
            channel_id = "channel-a" if job_id.startswith("a") else "channel-b"
            runtime.submit(_request(job_id, channel_id))
        assert _wait_until(
            lambda: sum(harness.running.values()) == 2,
            timeout=1.0,
        )
        assert sum(harness.running.values()) == 2
        harness.release["channel-a"].set()
        harness.release["channel-b"].set()
        assert _wait_until(
            lambda: all(
                runtime.poll(job_id, "step-1")["state"] == "succeeded"
                for job_id in ("a1", "a2", "b1", "b2")
            ),
            timeout=3.0,
        )
        total_started = len(harness.started["channel-a"]) + len(
            harness.started["channel-b"]
        )
        assert total_started == 4
        assert sum(harness.running.values()) == 0
    finally:
        runtime.stop()


def test_channel_capacity_allows_exactly_the_configured_parallelism() -> None:
    harness = _SchedulingHarness()
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=3, queue_capacity=8),
        ChannelsConfig(channels=[_channel("channel-a", max_concurrent=2)]),
        provider_factory=harness.provider,
    )
    runtime.start()
    try:
        runtime.submit(_request("a-1", "channel-a"))
        runtime.submit(_request("a-2", "channel-a"))
        runtime.submit(_request("a-3", "channel-a"))

        assert _wait_until(lambda: harness.peak["channel-a"] == 2)
        time.sleep(0.02)
        assert harness.peak["channel-a"] == 2
        assert len(harness.started["channel-a"]) == 2
    finally:
        harness.release["channel-a"].set()
        runtime.stop()


def test_saturated_workers_give_a_new_channel_a_turn_before_same_channel_backlog() -> (
    None
):
    harness = _SchedulingHarness()
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=2, queue_capacity=8),
        ChannelsConfig(
            channels=[
                _channel("channel-a"),
                _channel("channel-b"),
                _channel("channel-c"),
            ]
        ),
        provider_factory=harness.provider,
    )
    runtime.start()
    try:
        runtime.submit(_request("a-1", "channel-a"))
        runtime.submit(_request("b-1", "channel-b"))
        assert harness.entered["channel-a"].wait(timeout=0.5)
        assert harness.entered["channel-b"].wait(timeout=0.5)

        runtime.submit(_request("a-2", "channel-a"))
        runtime.submit(_request("c-1", "channel-c"))
        harness.release["channel-a"].set()

        assert harness.entered["channel-c"].wait(timeout=0.5)
        assert harness.started["channel-a"] == ["a-1"]
        harness.release["channel-c"].set()
        assert _wait_until(lambda: harness.started["channel-a"] == ["a-1", "a-2"])
    finally:
        harness.release["channel-a"].set()
        harness.release["channel-b"].set()
        harness.release["channel-c"].set()
        runtime.stop()


def test_reload_cannot_replace_channel_gates_while_jobs_are_active() -> None:
    harness = _SchedulingHarness()
    runtime_config = RuntimeConfig(worker_threads=2, queue_capacity=8)
    runtime = WorkbenchRuntime(
        runtime_config,
        ChannelsConfig(channels=[_channel("channel-a")]),
        provider_factory=harness.provider,
    )
    runtime.start()
    try:
        runtime.submit(_request("a-1", "channel-a"))
        assert harness.entered["channel-a"].wait(timeout=0.5)
        with pytest.raises(RuntimeError, match="reload_busy"):
            runtime.reload(
                runtime_config,
                ChannelsConfig(channels=[_channel("channel-a", max_concurrent=2)]),
            )
    finally:
        harness.release["channel-a"].set()
        runtime.stop()


def test_reload_can_enable_an_inactive_channel_while_another_channel_is_active() -> (
    None
):
    harness = _SchedulingHarness()
    runtime_config = RuntimeConfig(worker_threads=3, queue_capacity=8)
    runtime = WorkbenchRuntime(
        runtime_config,
        ChannelsConfig(
            channels=[
                _channel("channel-a"),
                _channel("channel-b", max_concurrent=1).model_copy(
                    update={"enabled": False}
                ),
            ]
        ),
        provider_factory=harness.provider,
    )
    runtime.start()
    try:
        runtime.submit(_request("a-1", "channel-a"))
        assert harness.entered["channel-a"].wait(timeout=0.5)

        reloaded = runtime.reload(
            runtime_config,
            ChannelsConfig(
                channels=[
                    _channel("channel-a"),
                    _channel("channel-b", max_concurrent=2),
                ]
            ),
        )

        assert reloaded["status"] == "completed"
        runtime.submit(_request("b-1", "channel-b"))
        runtime.submit(_request("b-2", "channel-b"))
        assert _wait_until(
            lambda: len(harness.started["channel-b"]) == 2,
            timeout=1.0,
        )
    finally:
        harness.release["channel-a"].set()
        harness.release["channel-b"].set()
        runtime.stop()


def test_unresolved_default_is_a_stable_retryable_runtime_rejection() -> None:
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=8),
        ChannelsConfig(channels=[_channel("channel-a")]),
    )
    runtime.start()
    try:
        request = _request("default-1", "channel-a")
        request.pop("channel_id")
        request.pop("model_id")
        with pytest.raises(
            RuntimeError,
            match="llm.workbench.default_route_unavailable",
        ):
            runtime.submit(request, default_route=None)
        assert runtime.health()["active_jobs"] == 0
    finally:
        runtime.stop()


def test_route_resolution_has_no_provider_or_queue_side_effect() -> None:
    harness = _SchedulingHarness()
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=8),
        ChannelsConfig(channels=[_channel("channel-a"), _channel("channel-b")]),
        provider_factory=harness.provider,
    )
    runtime.start()
    try:
        default_route = runtime.resolve_route(
            {"operation": "chat"},
            default_route={"channel_id": "channel-a", "model_id": "chat-model"},
        )
        assert default_route["channel_id"] == "channel-a"
        assert default_route["model_id"] == "chat-model"
        assert len(default_route["definition_fingerprint"]) == 64
        explicit_route = runtime.resolve_route(
            {
                "channel_id": "channel-b",
                "model_id": "chat-model",
                "operation": "chat",
            },
            default_route={"channel_id": "channel-a", "model_id": "chat-model"},
        )
        assert explicit_route["channel_id"] == "channel-b"
        assert explicit_route["model_id"] == "chat-model"
        assert runtime.health()["active_jobs"] == 0
        assert dict(harness.started) == {}
    finally:
        runtime.stop()


def test_legacy_two_argument_capability_provider_remains_supported() -> None:
    calls: list[tuple[str, str]] = []

    def effective_capabilities(
        channel: ChannelConfig,
        model: ModelSpec,
    ) -> set[str]:
        calls.append((channel.channel_id, model.model_id))
        return {"legacy_capability"}

    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=1),
        ChannelsConfig(channels=[_channel("channel-a")]),
        effective_capability_provider=effective_capabilities,
        known_capability_provider=lambda: {"legacy_capability"},
    )
    runtime.start()
    try:
        route = runtime.resolve_route(
            {
                "channel_id": "channel-a",
                "model_id": "chat-model",
                "operation": "chat",
                "required_capabilities": ["legacy_capability"],
            },
            default_route=None,
        )
    finally:
        runtime.stop()

    assert route["channel_id"] == "channel-a"
    assert route["model_id"] == "chat-model"
    assert calls == [("channel-a", "chat-model")]


def test_same_job_step_rejects_a_different_request() -> None:
    harness = _SchedulingHarness()
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=2),
        ChannelsConfig(channels=[_channel("channel-a")]),
        provider_factory=harness.provider,
    )
    runtime.start()
    try:
        request = _request("stable-job", "channel-a")
        first = runtime.submit(request)
        assert harness.entered["channel-a"].wait(timeout=0.5)
        assert runtime.submit(dict(request)) == first
        changed = dict(request)
        changed["input"] = {"messages": [{"role": "user", "content": "changed"}]}
        with pytest.raises(RuntimeError, match="llm.workbench.invocation_conflict"):
            runtime.submit(changed)
    finally:
        harness.release["channel-a"].set()
        runtime.stop()


def test_queue_capacity_is_global_waiting_capacity_not_running_capacity() -> None:
    harness = _SchedulingHarness()
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=1),
        ChannelsConfig(channels=[_channel("channel-a"), _channel("channel-b")]),
        provider_factory=harness.provider,
    )
    runtime.start()
    try:
        runtime.submit(_request("a-running", "channel-a"))
        assert harness.entered["channel-a"].wait(timeout=0.5)
        runtime.submit(_request("a-waiting", "channel-a"))
        with pytest.raises(RuntimeError, match="llm.workbench.queue_full"):
            runtime.submit(_request("b-rejected", "channel-b"))
    finally:
        harness.release["channel-a"].set()
        runtime.stop()


def test_running_cancellation_is_not_terminal_until_provider_exits() -> None:
    harness = _SchedulingHarness()
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=1),
        ChannelsConfig(channels=[_channel("channel-a")]),
        provider_factory=harness.provider,
    )
    runtime.start()
    request = _request("cancel-running", "channel-a")
    try:
        first = runtime.submit(request)
        assert harness.entered["channel-a"].wait(timeout=0.5)
        runtime.submit(_request("after-cancel", "channel-a"))
        cancelled = runtime.cancel("cancel-running", "step-1")
        assert cancelled["state"] == "pending"
        snapshot = runtime.channel_snapshots()[0]
        assert snapshot["state"] == "running"
        assert snapshot["active_job_ids"] == ["cancel-running"]
        assert runtime.submit(dict(request)) == first
        assert harness.started["channel-a"] == ["cancel-running"]
        harness.release["channel-a"].set()
        deadline = time.monotonic() + 0.5
        while runtime.poll("cancel-running", "step-1")["state"] != "cancelled":
            assert time.monotonic() < deadline
            time.sleep(0.005)
        assert _wait_until(
            lambda: harness.started["channel-a"] == ["cancel-running", "after-cancel"]
        )
        assert runtime.channel_snapshots()[0]["state"] == "idle"
    finally:
        harness.release["channel-a"].set()
        runtime.stop()


def test_cancel_reports_provider_outcome_and_is_idempotent() -> None:
    provider = _AbortableProvider()
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=1),
        ChannelsConfig(channels=[_channel("channel-a")]),
        provider_factory=lambda _channel, _runtime: provider,
    )
    runtime.start()
    try:
        runtime.submit(_request("abort-result", "channel-a"))
        assert provider.entered.wait(timeout=0.5)

        first = runtime.cancel("abort-result", "step-1")
        second = runtime.cancel("abort-result", "step-1")

        assert first["provider_interrupted"] is True
        assert first["resources_released"] is False
        assert first["cancellation_diagnostic"] == "llm.test_provider_release_deferred"
        assert second["provider_interrupted"] is True
        assert second["resources_released"] is False
        assert provider.abort_calls == 1
        assert _wait_until(
            lambda: runtime.poll("abort-result", "step-1")["state"] == "cancelled"
        )
    finally:
        provider.released.set()
        runtime.stop()


def test_runtime_stop_aborts_every_active_provider() -> None:
    providers = [_AbortableProvider(), _AbortableProvider()]
    provider_iterator = iter(providers)
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=2, queue_capacity=2),
        ChannelsConfig(channels=[_channel("channel-a", max_concurrent=2)]),
        provider_factory=lambda _channel, _runtime: next(provider_iterator),
    )
    runtime.start()
    runtime.submit(_request("stop-a", "channel-a"))
    runtime.submit(_request("stop-b", "channel-a"))
    assert all(provider.entered.wait(timeout=0.5) for provider in providers)

    runtime.stop()

    assert [provider.abort_calls for provider in providers] == [1, 1]
    for job_id in ("stop-a", "stop-b"):
        result = runtime.poll(job_id, "step-1")
        assert result["state"] == "cancelled"
        assert result["provider_interrupted"] is True
        assert result["resources_released"] is False


@pytest.mark.parametrize("provider_fails", [False, True])
def test_terminal_cancel_releases_provider_without_changing_terminal_result(
    provider_fails: bool,
) -> None:
    provider = _TerminalResourceProvider(
        fail=provider_fails,
        release_succeeds=False,
    )
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=1),
        ChannelsConfig(channels=[_channel("channel-a")]),
        provider_factory=lambda _channel, _runtime: provider,
    )
    runtime.start()
    expected_state = "failed" if provider_fails else "succeeded"
    try:
        runtime.submit(_request("terminal-cancel", "channel-a"))
        assert _wait_until(
            lambda: runtime.poll("terminal-cancel", "step-1")["state"] == expected_state
        )
        terminal = runtime.poll("terminal-cancel", "step-1")
        assert "provider_interrupted" not in terminal
        assert "resources_released" not in terminal
        terminal_result = (
            terminal["state"],
            terminal["output"],
            terminal["error"],
        )

        first = runtime.cancel("terminal-cancel", "step-1")
        second = runtime.cancel("terminal-cancel", "step-1")

        assert (first["state"], first["output"], first["error"]) == terminal_result
        assert first["provider_interrupted"] is True
        assert first["resources_released"] is False
        assert first["cancellation_diagnostic"] == "llm.test_terminal_release_failed"
        assert second == first
        assert runtime.poll("terminal-cancel", "step-1") == first
        assert provider.abort_calls == 1
    finally:
        runtime.stop()


def test_terminal_cancel_refreshes_retention_and_concurrent_cancel_reuses_receipt(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    provider = _BlockingTerminalAbortProvider()
    runtime = WorkbenchRuntime(
        RuntimeConfig(
            worker_threads=1,
            queue_capacity=1,
            completed_job_ttl_seconds=900,
        ),
        ChannelsConfig(channels=[_channel("channel-a")]),
        provider_factory=lambda _channel, _runtime: provider,
    )
    runtime.start()
    runtime.submit(_request("terminal-retention", "channel-a"))
    assert _wait_until(
        lambda: runtime.poll("terminal-retention", "step-1")["state"] == "succeeded"
    )
    terminal = runtime.poll("terminal-retention", "step-1")
    terminal_result = (
        terminal["state"],
        terminal["output"],
        terminal["error"],
    )
    with runtime._lock:
        record = runtime._jobs["terminal-retention\0step-1"]
        record.updated_at = 1_000.0

    now = [1_899.5]
    monkeypatch.setattr(
        workbench_runtime_module.time,
        "monotonic",
        lambda: now[0],
    )
    first_result: dict[str, Any] = {}
    first_error: list[BaseException] = []

    def cancel_first() -> None:
        try:
            first_result.update(runtime.cancel("terminal-retention", "step-1"))
        except BaseException as error:
            first_error.append(error)

    worker = threading.Thread(target=cancel_first)
    worker.start()
    try:
        assert provider.abort_started.wait(timeout=0.5)
        with runtime._lock:
            assert record.updated_at == 1_899.5

        second = runtime.cancel("terminal-retention", "step-1")

        assert (second["state"], second["output"], second["error"]) == terminal_result
        assert second["provider_interrupted"] is False
        assert second["resources_released"] is False
        assert second["cancellation_diagnostic"] == "llm.provider_abort_in_progress"
        assert provider.abort_calls == 1

        now[0] = 1_899.75
        provider.release_abort.set()
        worker.join(timeout=0.5)
        assert not worker.is_alive()
        assert first_error == []
        assert (
            first_result["state"],
            first_result["output"],
            first_result["error"],
        ) == (terminal_result)
        assert first_result["provider_interrupted"] is True
        assert first_result["resources_released"] is True
        with runtime._lock:
            assert record.updated_at == 1_899.75

        # The original terminal timestamp is now beyond its TTL, but the
        # completed cancellation receipt starts a fresh retention window.
        now[0] = 1_900.1
        with runtime._lock:
            runtime._next_cleanup_at = 0.0
        assert runtime.poll("terminal-retention", "step-1") == first_result

        now[0] = 2_799.751
        with runtime._lock:
            runtime._next_cleanup_at = 0.0
        with pytest.raises(KeyError, match="llm.workbench.invocation_not_found"):
            runtime.poll("terminal-retention", "step-1")
    finally:
        provider.release_abort.set()
        worker.join(timeout=0.5)
        runtime.stop()


def test_runtime_stop_releases_terminal_provider_without_changing_wire_state() -> None:
    provider = _TerminalResourceProvider()
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=1),
        ChannelsConfig(channels=[_channel("channel-a")]),
        provider_factory=lambda _channel, _runtime: provider,
    )
    runtime.start()
    runtime.submit(_request("terminal-stop", "channel-a"))
    assert _wait_until(
        lambda: runtime.poll("terminal-stop", "step-1")["state"] == "succeeded"
    )

    runtime.stop()

    result = runtime.poll("terminal-stop", "step-1")
    assert provider.abort_calls == 1
    assert result["state"] == "succeeded"
    assert "provider_interrupted" not in result
    assert "resources_released" not in result


def test_completed_job_is_retained_at_900_seconds_and_expires_after(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    harness = _SchedulingHarness()
    harness.release["channel-a"].set()
    runtime = WorkbenchRuntime(
        RuntimeConfig(
            worker_threads=1,
            queue_capacity=1,
            completed_job_ttl_seconds=900,
        ),
        ChannelsConfig(channels=[_channel("channel-a")]),
        provider_factory=harness.provider,
    )
    runtime.start()
    try:
        runtime.submit(_request("retention-boundary", "channel-a"))
        assert _wait_until(
            lambda: runtime.poll("retention-boundary", "step-1")["state"] == "succeeded"
        )
        with runtime._lock:
            record = runtime._jobs["retention-boundary\0step-1"]
            record.updated_at = 1_000.0
            runtime._next_cleanup_at = 0.0
        monkeypatch.setattr(
            workbench_runtime_module.time,
            "monotonic",
            lambda: 1_900.0,
        )

        assert runtime.poll("retention-boundary", "step-1")["state"] == "succeeded"

        with runtime._lock:
            runtime._next_cleanup_at = 0.0
        monkeypatch.setattr(
            workbench_runtime_module.time,
            "monotonic",
            lambda: 1_900.001,
        )
        with pytest.raises(KeyError, match="llm.workbench.invocation_not_found"):
            runtime.poll("retention-boundary", "step-1")
    finally:
        runtime.stop()


def test_cancel_during_provider_factory_never_enters_provider() -> None:
    factory_entered = threading.Event()
    release_factory = threading.Event()
    execute_called = threading.Event()
    close_called = threading.Event()

    class _FactoryGatedProvider:
        def execute(self, _request: Any, _model: ModelSpec) -> dict[str, Any]:
            execute_called.set()
            return {"data": {"text": "unexpected"}, "artifacts": [], "usage": None}

        def close(self) -> None:
            close_called.set()

    def provider_factory(
        _channel: ChannelConfig,
        _runtime: RuntimeConfig,
    ) -> _FactoryGatedProvider:
        factory_entered.set()
        if not release_factory.wait(timeout=2):
            raise AssertionError("provider factory was not released")
        return _FactoryGatedProvider()

    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=1),
        ChannelsConfig(channels=[_channel("channel-a")]),
        provider_factory=provider_factory,
    )
    runtime.start()
    try:
        runtime.submit(_request("cancel-in-factory", "channel-a"))
        assert factory_entered.wait(timeout=0.5)
        cancelled = runtime.cancel("cancel-in-factory", "step-1")
        assert cancelled["state"] == "pending"
        release_factory.set()

        deadline = time.monotonic() + 0.5
        while runtime.poll("cancel-in-factory", "step-1")["state"] != "cancelled":
            assert time.monotonic() < deadline
            time.sleep(0.005)

        assert not execute_called.is_set()
        assert close_called.is_set()
        assert runtime.channel_snapshots()[0]["state"] == "idle"
    finally:
        release_factory.set()
        runtime.stop()


def test_resolution_freezes_a_configured_but_disabled_default() -> None:
    disabled = _channel("channel-a").model_copy(update={"enabled": False})
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=1),
        ChannelsConfig(channels=[disabled]),
    )
    runtime.start()
    try:
        route = runtime.resolve_route(
            {"operation": "chat"},
            default_route={"channel_id": "channel-a", "model_id": "chat-model"},
        )
        assert route["channel_id"] == "channel-a"
        with pytest.raises(RuntimeError, match="llm.workbench.channel_unavailable"):
            runtime.submit(
                {
                    **_request("disabled-default", "channel-a"),
                    "definition_fingerprint": route["definition_fingerprint"],
                }
            )
    finally:
        runtime.stop()


def test_route_definition_change_rejects_a_frozen_route() -> None:
    runtime_config = RuntimeConfig(worker_threads=1, queue_capacity=1)
    original = _channel("channel-a")
    runtime = WorkbenchRuntime(
        runtime_config,
        ChannelsConfig(channels=[original]),
    )
    runtime.start()
    try:
        route = runtime.resolve_route(
            {
                "channel_id": "channel-a",
                "model_id": "chat-model",
                "operation": "chat",
            }
        )
        changed = original.model_copy(update={"base_url": "http://127.0.0.1:11435"})
        runtime.reload(runtime_config, ChannelsConfig(channels=[changed]))
        with pytest.raises(
            RuntimeError, match="llm.workbench.route_definition_changed"
        ):
            runtime.submit(
                {
                    **_request("frozen-route", "channel-a"),
                    "definition_fingerprint": route["definition_fingerprint"],
                }
            )
    finally:
        runtime.stop()


def test_route_definition_fingerprint_is_stable_across_process_hash_seeds() -> None:
    script = """
from core.yichen_llm_workbench.contracts import ChannelConfig, ModelSpec
from core.yichen_llm_workbench.runtime import _route_definition_fingerprint

model = ModelSpec(
    model_id="stable-model",
    provider_model="stable-model",
    operations={"chat", "embedding", "rerank"},
    capabilities={"tool_calling", "streaming", "web_search"},
)
channel = ChannelConfig(
    channel_id="stable-channel",
    provider_id="ollama",
    adapter="ollama",
    enabled=True,
    base_url="http://127.0.0.1:11434",
    auth_kind="none",
    models=[model],
)
print(_route_definition_fingerprint(channel, model))
"""
    fingerprints = set()
    for seed in ("1", "7", "97"):
        environment = dict(os.environ)
        environment["PYTHONHASHSEED"] = seed
        environment["PYTHONPATH"] = str(PROJECT_ROOT)
        fingerprints.add(
            subprocess.check_output(
                [sys.executable, "-c", script],
                cwd=PROJECT_ROOT,
                env=environment,
                text=True,
            ).strip()
        )

    assert len(fingerprints) == 1


def test_non_chat_default_and_malformed_provider_options_are_rejected() -> None:
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=1),
        ChannelsConfig(channels=[_channel("channel-a")]),
    )
    runtime.start()
    try:
        with pytest.raises(ValueError, match="only chat requests"):
            runtime.resolve_route({"operation": "embedding"})
        request = _request("invalid-options", "channel-a")
        request["parameters"] = {"provider_options": None}
        with pytest.raises(ValueError, match="provider_options must be an object"):
            runtime.submit(request)
    finally:
        runtime.stop()


def test_route_and_submit_validate_controlled_capabilities_with_stable_codes() -> None:
    channel = _channel("channel-a")
    model = channel.models[0].model_copy(
        update={"capabilities": {"reasoning", "structured_output"}}
    )
    channel = channel.model_copy(update={"models": [model]})
    harness = _SchedulingHarness()
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=2),
        ChannelsConfig(channels=[channel]),
        provider_factory=harness.provider,
    )
    runtime.start()
    try:
        route = runtime.resolve_route(
            {
                "channel_id": "channel-a",
                "model_id": "chat-model",
                "operation": "chat",
                "required_capabilities": ["reasoning"],
            }
        )
        with pytest.raises(ValueError, match="sorted and unique"):
            runtime.resolve_route(
                {
                    "channel_id": "channel-a",
                    "model_id": "chat-model",
                    "operation": "chat",
                    "required_capabilities": ["web_search", "reasoning"],
                }
            )
        with pytest.raises(RuntimeError, match="llm.workbench.capability_unknown"):
            runtime.resolve_route(
                {
                    "channel_id": "channel-a",
                    "model_id": "chat-model",
                    "operation": "chat",
                    "required_capabilities": ["future_capability"],
                }
            )
        with pytest.raises(RuntimeError, match="llm.workbench.capability_unknown"):
            runtime.resolve_route(
                {
                    "channel_id": "channel-a",
                    "model_id": "chat-model",
                    "operation": "chat",
                    "required_capabilities": ["browser_automation"],
                }
            )
        with pytest.raises(RuntimeError, match="llm.workbench.capability_unavailable"):
            runtime.submit(
                {
                    **_request("missing-capability", "channel-a"),
                    "definition_fingerprint": route["definition_fingerprint"],
                    "required_capabilities": ["web_search"],
                }
            )
        submitted = runtime.submit(
            {
                **_request("required-capability", "channel-a"),
                "definition_fingerprint": route["definition_fingerprint"],
                "required_capabilities": ["reasoning"],
            }
        )
        assert submitted["resolved_route"] == route
        assert harness.entered["channel-a"].wait(timeout=0.5)
    finally:
        harness.release["channel-a"].set()
        runtime.stop()


def test_implicit_route_falls_back_to_an_available_capability_match() -> None:
    default_channel = _channel("default-channel")
    structured_channel = _channel("structured-channel").model_copy(
        update={
            "models": [
                _channel("structured-channel").models[0].model_copy(
                    update={"capabilities": {"structured_output"}}
                )
            ]
        }
    )
    harness = _SchedulingHarness()
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=2),
        ChannelsConfig(channels=[structured_channel, default_channel]),
        provider_factory=harness.provider,
    )
    runtime.start()
    default_route = {
        "channel_id": "default-channel",
        "model_id": "chat-model",
    }
    try:
        resolved = runtime.resolve_route(
            {
                "operation": "chat",
                "required_capabilities": ["structured_output"],
            },
            default_route=default_route,
        )
        assert resolved["channel_id"] == "structured-channel"
        request = _request("structured-component", "default-channel")
        request.pop("channel_id")
        request.pop("model_id")
        request["required_capabilities"] = ["structured_output"]
        submitted = runtime.submit(request, default_route=default_route)
        assert submitted["resolved_route"]["channel_id"] == "structured-channel"
        assert harness.entered["structured-channel"].wait(timeout=0.5)
    finally:
        harness.release["structured-channel"].set()
        runtime.stop()


def test_implicit_route_is_default_first_and_skips_unavailable_matches() -> None:
    def with_capability(channel_id: str) -> ChannelConfig:
        channel = _channel(channel_id)
        return channel.model_copy(
            update={
                "models": [
                    channel.models[0].model_copy(
                        update={"capabilities": {"web_search"}}
                    )
                ]
            }
        )

    default_channel = with_capability("default-channel")
    fallback_channel = with_capability("fallback-channel")
    harness = _SchedulingHarness()
    blocked = {"default-channel"}
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=2),
        ChannelsConfig(channels=[fallback_channel, default_channel]),
        provider_factory=harness.provider,
        route_availability_checker=lambda channel, _model: (
            "llm.test.route_blocked" if channel.channel_id in blocked else None
        ),
    )
    runtime.start()
    default_route = {
        "channel_id": "default-channel",
        "model_id": "chat-model",
    }
    try:
        request = _request("search-component", "default-channel")
        request.pop("channel_id")
        request.pop("model_id")
        request["required_capabilities"] = ["web_search"]
        submitted = runtime.submit(request, default_route=default_route)
        assert submitted["resolved_route"]["channel_id"] == "fallback-channel"
        assert harness.entered["fallback-channel"].wait(timeout=0.5)
    finally:
        harness.release["fallback-channel"].set()
        runtime.stop()


def test_explicit_route_never_falls_back_for_missing_capability() -> None:
    default_channel = _channel("default-channel")
    fallback_channel = _channel("fallback-channel")
    fallback_channel = fallback_channel.model_copy(
        update={
            "models": [
                fallback_channel.models[0].model_copy(
                    update={"capabilities": {"structured_output"}}
                )
            ]
        }
    )
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=2),
        ChannelsConfig(channels=[fallback_channel, default_channel]),
    )
    runtime.start()
    try:
        request = _request("explicit-component", "default-channel")
        request["required_capabilities"] = ["structured_output"]
        with pytest.raises(
            RuntimeError, match="llm.workbench.capability_unavailable"
        ):
            runtime.submit(
                request,
                default_route={
                    "channel_id": "fallback-channel",
                    "model_id": "chat-model",
                },
            )
    finally:
        runtime.stop()


def test_implicit_route_reports_the_default_first_unavailability_reason() -> None:
    default_channel = _channel("default-channel")
    fallback_channel = _channel("fallback-channel").model_copy(
        update={"enabled": False}
    )
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=2),
        ChannelsConfig(channels=[fallback_channel, default_channel]),
        route_availability_checker=lambda channel, _model: (
            "llm.test.default_blocked"
            if channel.channel_id == "default-channel"
            else None
        ),
    )
    runtime.start()
    try:
        request = _request("implicit-unavailable", "default-channel")
        request.pop("channel_id")
        request.pop("model_id")
        with pytest.raises(RuntimeError, match="llm.test.default_blocked"):
            runtime.submit(
                request,
                default_route={
                    "channel_id": "default-channel",
                    "model_id": "chat-model",
                },
            )
    finally:
        runtime.stop()


def test_submit_rechecks_dynamic_route_availability_before_acceptance() -> None:
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=1),
        ChannelsConfig(channels=[_channel("channel-a")]),
        route_availability_checker=lambda _channel, _model: "llm.local.model_missing",
    )
    runtime.start()
    try:
        route = runtime.resolve_route(
            {
                "channel_id": "channel-a",
                "model_id": "chat-model",
                "operation": "chat",
            }
        )
        with pytest.raises(RuntimeError, match="llm.local.model_missing"):
            runtime.submit(
                {
                    **_request("missing-local-model", "channel-a"),
                    "definition_fingerprint": route["definition_fingerprint"],
                }
            )
        assert runtime.health()["active_jobs"] == 0
    finally:
        runtime.stop()


def test_external_model_definition_material_participates_in_the_route_fence() -> None:
    definition = {"model_revision": "revision-a", "file_sha256": "a" * 64}
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=1),
        ChannelsConfig(channels=[_channel("channel-a")]),
        route_definition_material_provider=lambda _channel, _model: dict(definition),
    )
    runtime.start()
    try:
        first = runtime.resolve_route(
            {
                "channel_id": "channel-a",
                "model_id": "chat-model",
                "operation": "chat",
            }
        )
        definition["model_revision"] = "revision-b"
        second = runtime.resolve_route(
            {
                "channel_id": "channel-a",
                "model_id": "chat-model",
                "operation": "chat",
            }
        )

        assert second["definition_fingerprint"] != first["definition_fingerprint"]
        with pytest.raises(
            RuntimeError, match="llm.workbench.route_definition_changed"
        ):
            runtime.submit(
                {
                    **_request("stale-external-definition", "channel-a"),
                    "definition_fingerprint": first["definition_fingerprint"],
                }
            )
    finally:
        runtime.stop()
