"""Opt-in real bundled CPU inference through the normal LLM Core runtime."""

from __future__ import annotations

import json
import os
import queue
import threading
from functools import wraps
from pathlib import Path
from time import monotonic

import pytest

from core.llm_core.contracts import (
    ChannelConfig,
    ChannelsConfig,
    ChatMessage,
    ChatOutput,
    ContentPart,
    DebugConfig,
    EventType,
    LLMInput,
    LLMParameters,
    LLMRequest,
    LLMRoute,
    MediaSettings,
    ModelSpec,
    Operation,
    RetrySettings,
    RuntimeConfig,
    TextOutputItem,
)
from core.llm_core.local_deploy.llama_cpp import LocalLlamaPaths
from core.llm_core.runtime import LLMCoreRuntime
from core.shared.local_llm.server import LocalLlamaServerSession
from core.shared.local_llm.windows_process import process_exists


_MODEL = "qwen3_5_0_8b_q8_0"


def _write_json(path, model):
    path.write_text(
        json.dumps(model.model_dump(mode="json"), indent=2), encoding="utf-8"
    )


def _assert_identity(event, task_id, request):
    assert event.task_id == task_id
    assert event.request_id == request.request_id
    assert event.trace_id == request.trace_id
    assert event.reply_to == request.reply_to
    assert event.route == request.route
    assert event.operation == request.operation
    assert event.attempt == 1
    assert event.event_type != EventType.TASK_FAILED, (
        "Real local CPU task failed",
        event.error.code if event.error is not None else None,
    )


def _completion(runtime, task_id, request, deadline, events):
    while True:
        remaining = deadline - monotonic()
        assert remaining > 0, "Real local CPU tasks exceeded the shared event deadline"
        try:
            event = runtime.get_event(timeout=min(1.0, remaining))
        except queue.Empty:
            continue
        events.append(event)
        _assert_identity(event, task_id, request)
        if event.event_type == EventType.TASK_COMPLETED:
            assert event.error is None
            return event


@pytest.mark.skipif(
    os.name != "nt"
    or os.environ.get("YICHEN_RUN_BUNDLED_0_8B_CPU_SMOKE") != "1",
    reason=(
        "requires Windows and YICHEN_RUN_BUNDLED_0_8B_CPU_SMOKE=1; "
        "pinned assets must already exist"
    ),
)
def test_bundled_0_8b_cpu_through_llm_core(tmp_path, monkeypatch):
    repo = Path(__file__).resolve().parents[1]
    asset_override = os.environ.get("YICHEN_SMOKE_MODEL_ASSET_ROOT")
    paths = LocalLlamaPaths(
        resource_root=repo,
        model_asset_root=Path(asset_override).resolve() if asset_override else None,
    )
    config, data, artifacts, permits = (
        tmp_path / name for name in ("config", "data", "artifacts", "permits")
    )
    for directory in (config, data, artifacts, permits):
        directory.mkdir()
    _write_json(
        config / "runtime.json",
        RuntimeConfig(
            worker_threads=1,
            input_queue_size=2,
            output_queue_size=0,
            recovery_snapshot_path=str(data / "llm_recovery.json"),
            retry=RetrySettings(
                timeout_seconds=70,
                total_timeout_seconds=70,
                timeout_is_hard_ceiling=True,
                timeout_is_fixed_budget=True,
                max_retries=0,
                max_reconnects=0,
                retry_interval_seconds=0,
            ),
            media=MediaSettings(
                allowed_local_roots=[str(data), str(artifacts)],
                artifact_dir=str(artifacts),
            ),
        ),
    )
    _write_json(
        config / "debug.json",
        DebugConfig(console=False, jsonl_path=str(data / "llm_core.jsonl")),
    )
    _write_json(
        config / "channels.json",
        ChannelsConfig(channels=[ChannelConfig(
            channel_id="yichen_local",
            provider_id="yichen_local",
            adapter="llama_cpp",
            channel_role="chat",
            enabled=True,
            activation_explicit=True,
            base_url="local://llama.cpp",
            auth_kind="none",
            max_concurrent=1,
            options={"context_size": 2048, "threads": 1},
            models=[ModelSpec(
                model_id=_MODEL,
                provider_model=_MODEL,
                operations={Operation.CHAT},
                capabilities={"local", "structured_output"},
                default_parameters={"temperature": 0},
            )],
        )]),
    )

    # Observation only: retain actual sessions, native PIDs and close receipts.
    # In particular, leave asset validation, requests and provider results alone.
    sessions, starts, closed = [], [], []
    pids = set()
    observation_lock = threading.Lock()

    def remember(session):
        pid = session.pid
        with observation_lock:
            sessions.append(session)
            if type(pid) is int and pid > 0:
                pids.add(pid)
        return pid

    original_start = LocalLlamaServerSession.start
    original_close = LocalLlamaServerSession.close

    @wraps(original_start)
    def observed_start(session, *args, **kwargs):
        remember(session)
        try:
            value = original_start(session, *args, **kwargs)
        finally:
            pid = remember(session)
        with observation_lock:
            starts.append((session, pid))
        return value

    @wraps(original_close)
    def observed_close(session, *args, **kwargs):
        remember(session)
        report = original_close(session, *args, **kwargs)
        with observation_lock:
            closed.append((session, dict(report)))
            pid = report.get("pid")
            if type(pid) is int and pid > 0:
                pids.add(pid)
        return report

    monkeypatch.setattr(LocalLlamaServerSession, "start", observed_start)
    monkeypatch.setattr(LocalLlamaServerSession, "close", observed_close)
    baseline_threads = set(threading.enumerate())
    started_at = monotonic()
    deadline = started_at + 150
    runtime = LLMCoreRuntime(
        config,
        local_llama_paths=paths,
        channels_default_available=False,
        channel_permit_root=permits,
    )
    events, requests = [], {}
    try:
        runtime.start()
        for label, prompt, max_tokens, response_format in (
            ("greeting", "Say hello in one short sentence.", 32, None),
            ("json", 'Return only this JSON object: {"ok": true}.', 64,
             {"type": "json_object"}),
        ):
            request = LLMRequest(
                route=LLMRoute(channel_id="yichen_local", model_id=_MODEL),
                operation=Operation.CHAT,
                stream=False,
                input=LLMInput(messages=[ChatMessage(
                    role="user", content=[ContentPart(type="text", text=prompt)],
                )]),
                parameters=LLMParameters(
                    temperature=0,
                    max_tokens=max_tokens,
                    response_format=response_format,
                ),
                trace_id="local-llama-core-cpu-smoke",
                reply_to={"module": "test_local_llama_core_cpu", "case": label},
            )
            assert monotonic() < deadline
            task_id = runtime.submit(request)
            assert task_id and task_id not in requests
            requests[task_id] = request
            event = _completion(runtime, task_id, request, deadline, events)
            text = event.data["text"]
            assert isinstance(text, str) and text.strip()
            # ChatOutput adds convenience fields when serialized to event data.
            output = ChatOutput.model_validate({
                key: value for key, value in event.data.items()
                if key not in {"text", "reasoning", "tool_calls"}
            })
            assert text == "".join(
                item.text for item in output.items if isinstance(item, TextOutputItem)
            )
            assert event.usage is not None
            for count in (
                event.usage.input_tokens,
                event.usage.output_tokens,
                event.usage.total_tokens,
            ):
                assert type(count) is int and count > 0
            if response_format is not None:
                assert isinstance(json.loads(text), dict)

        assert starts, "No actual native server startup completed"
        for session, pid in starts:
            assert session.model_id == _MODEL
            assert session.threads == 1 and session.context_size == 2048
            assert type(pid) is int and pid > 0
        # The real shared server's start path forces CPU execution.
        assert process_exists(starts[-1][1]), "Native CPU server is not alive"
    finally:
        cleanup_errors = []
        try:
            runtime.stop()
        except Exception as error:
            error.add_note("runtime.stop")
            cleanup_errors.append(error)
        for session in {id(item): item for item in sessions}.values():
            try:
                reports = [report for candidate, report in closed if candidate is session]
                assert session.pid is None, "runtime.stop left a native session alive"
                assert reports, "No actual session close receipt was observed"
                assert reports[-1].get("stopped") is True
                assert reports[-1].get("cleanup_complete") is True
            except Exception as error:
                cleanup_errors.append(error)
                try:
                    # Best effort only: never erase a failed runtime cleanup proof.
                    report = session.close()
                    assert report.get("stopped") is True
                    assert report.get("cleanup_complete") is True
                    assert session.pid is None
                except Exception as cleanup_error:
                    cleanup_errors.append(cleanup_error)
        for pid in sorted(pids):
            try:
                assert not process_exists(pid), "Captured native PID survived shutdown"
            except Exception as error:
                cleanup_errors.append(error)
        try:
            assert not [
                thread for thread in threading.enumerate()
                if thread not in baseline_threads
                and thread.name == "llm-core-local-llama-watchdog"
                and thread.is_alive()
            ], "A new core-adapter watchdog survived runtime.stop"
        except Exception as error:
            cleanup_errors.append(error)
        if cleanup_errors:
            # Any original test exception remains the group's exception context.
            raise ExceptionGroup("Real CPU runtime cleanup could not be proved", cleanup_errors)

    # Inspect the public event tail without an unbounded queue wait or loop.
    for _ in range(64):
        try:
            event = runtime.get_event_nowait()
        except queue.Empty:
            break
        events.append(event)
        assert event.task_id in requests
        _assert_identity(event, event.task_id, requests[event.task_id])
    else:
        pytest.fail("Unexpectedly large event tail after runtime.stop")
    assert [
        event.task_id for event in events
        if event.event_type in {EventType.TASK_COMPLETED, EventType.TASK_FAILED}
    ] == list(requests)
    assert monotonic() - started_at <= 180
