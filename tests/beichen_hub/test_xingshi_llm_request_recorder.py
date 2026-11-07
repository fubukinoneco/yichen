from types import SimpleNamespace

import pytest

from core.beichen_hub.contracts import TraceCategory, TraceRecord, new_invocation_id, new_run_id
from core.beichen_hub.xingshi_graph.recorder import XingshiRecorder
from core.llm_core import LLMRequest


@pytest.mark.parametrize(
    ("operation", "input_payload", "expected_count"),
    [
        ("text_to_speech", {"text": "local speech"}, 0),
        ("text_to_speech", {"text": "local speech", "messages": []}, 0),
        (
            "speech_to_text",
            {"media": {"media_type": "audio", "sources": [
                {"kind": "local_path", "value": "sample.wav", "mime_type": "audio/wav"},
            ]}},
            0,
        ),
        ("embedding", {"texts": ["embedding input"]}, 0),
        (
            "chat",
            {"messages": [
                {"role": "user", "content": [{"type": "text", "text": "hello"}]},
                {"role": "assistant", "content": [{"type": "text", "text": "hi"}]},
            ]},
            2,
        ),
    ],
)
def test_llm_request_trace_counts_optional_messages_without_recording_input(
    operation, input_payload, expected_count,
) -> None:
    records: list[TraceRecord] = []
    recorder = XingshiRecorder(SimpleNamespace(
        save=records.append, is_xingshi_run=lambda _run_id: False,
    ))  # type: ignore[arg-type]
    request = LLMRequest.model_validate({
        "request_id": "recorder-regression",
        "route": {"channel_id": "local_test", "model_id": "test_model"},
        "operation": operation,
        "input": input_payload,
    })
    run_id, invocation_id = new_run_id(), new_invocation_id()

    recorder.record_llm_request(request, run_id=run_id, invocation_id=invocation_id)

    assert len(records) == 1
    record = records[0]
    assert record.category == TraceCategory.LLM_REQUEST
    assert record.name == "llm.request.submitting"
    assert record.run_id == run_id
    assert record.invocation_id == invocation_id
    assert record.payload == {
        "request_id": request.request_id,
        "trace_id": None,
        "route": {"channel_id": "local_test", "model_id": "test_model"},
        "operation": operation,
        "stream": False,
        "message_count": expected_count,
        "tool_count": 0,
        "tool_names": [],
    }
