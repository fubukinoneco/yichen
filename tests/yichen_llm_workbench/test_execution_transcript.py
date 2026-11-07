from __future__ import annotations

import json

from core.yichen_llm_workbench.execution_transcript import (
    MAX_EXECUTION_TRANSCRIPT_BYTES,
    MAX_EXECUTION_TRANSCRIPT_EVENT_BYTES,
    MAX_EXECUTION_TRANSCRIPT_EVENTS,
    ExecutionTranscriptRecorder,
    bounded_execution_transcript,
    transcript_size_bytes,
)


def test_transcript_redacts_keyed_secrets_and_inline_credentials() -> None:
    recorder = ExecutionTranscriptRecorder()

    recorder.emit(
        "tool_call",
        tool_name="probe",
        call_id="call-1",
        content=(
            '{"goal":"safe","private_token":"json-secret"}\n'
            "Authorization: Bearer top-secret api_key=also-secret"
        ),
        payload={
            "arguments": {
                "token": "token-secret",
                "nested": {"password": "password-secret", "query": "safe"},
            }
        },
    )

    encoded = json.dumps(recorder.snapshot(), ensure_ascii=False)
    assert "top-secret" not in encoded
    assert "also-secret" not in encoded
    assert "token-secret" not in encoded
    assert "password-secret" not in encoded
    assert "json-secret" not in encoded
    assert "[REDACTED]" in encoded
    assert '"query": "safe"' in encoded


def test_transcript_bounds_events_and_reserves_the_terminal_outcome() -> None:
    recorder = ExecutionTranscriptRecorder()
    for index in range(MAX_EXECUTION_TRANSCRIPT_EVENTS * 2):
        recorder.emit("message", role="assistant", content=f"{index}:{'界' * 20_000}")
    recorder.terminal("failed", payload={"code": "llm.test_failed"})

    events = recorder.snapshot()

    assert len(events) <= MAX_EXECUTION_TRANSCRIPT_EVENTS
    assert transcript_size_bytes(events) <= MAX_EXECUTION_TRANSCRIPT_BYTES
    assert events[-1]["kind"] == "terminal"
    assert events[-1]["status"] == "failed"
    assert any(event.get("truncated") is True for event in events)
    assert bounded_execution_transcript(events) == events
    final_events = [
        {
            **event,
            "phase": "worker",
            "task_id": "t" * 64,
            "attempt_id": "a" * 128,
        }
        for event in events
    ]
    assert (
        len(json.dumps(final_events, ensure_ascii=False, separators=(",", ":")).encode())
        <= MAX_EXECUTION_TRANSCRIPT_BYTES
    )


def test_high_escape_tool_result_fits_the_final_run_snapshot_envelope() -> None:
    recorder = ExecutionTranscriptRecorder()
    recorder.emit(
        "tool_result",
        tool_name="resource_stage1_fact_read",
        call_id="call-high-escape",
        status="succeeded",
        payload={
            "result": {
                "preview": (r'\\\"nested\\\":' * 20_000),
                "truncated": True,
            }
        },
    )
    recorder.terminal("failed", payload={"code": "llm.test_failed"})

    events = recorder.snapshot()
    assert bounded_execution_transcript(events) == events
    final_events = [
        {
            **event,
            "phase": "worker",
            "task_id": "t" * 64,
            "attempt_id": "a" * 128,
        }
        for event in events
    ]

    assert events[0]["truncated"] is True
    assert events[-1]["kind"] == "terminal"
    assert all(
        len(json.dumps(event, ensure_ascii=False, separators=(",", ":")).encode())
        <= MAX_EXECUTION_TRANSCRIPT_EVENT_BYTES
        for event in final_events
    )
    assert (
        len(json.dumps(final_events, ensure_ascii=False, separators=(",", ":")).encode())
        <= MAX_EXECUTION_TRANSCRIPT_BYTES
    )
