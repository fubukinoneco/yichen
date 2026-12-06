"""The OCR infrastructure bridge uses real kernel ownership, not a fake task."""
import threading

import httpx
import pytest

from .current_kernel_fixture import current_kernel_fixture
from core.yichen_llm_workbench.contracts import JobRequest, Operation


def request(f):
    registration = f.kernel._provider_routes[0]
    binding = registration.private_route_binding
    job = JobRequest(job_id="ocr-forward-unit", step_id="extract", operation=Operation.CHAT,
        channel_id=binding.channel_id, model_id=binding.model_id,
        definition_fingerprint=binding.definition_fingerprint, required_capabilities=["vision_input"],
        input={"messages": [{"role": "user", "content": "Return visible text."}]})
    return registration.route, job


def response():
    return httpx.Response(200, json={"choices": [{"message": {"role": "assistant", "content": "Visible text"},
        "finish_reason": "stop"}], "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}})


def test_ocr_bridge_is_kernel_issued_and_waits_for_manager_ack(tmp_path, monkeypatch):
    with current_kernel_fixture(tmp_path, monkeypatch, lambda req: response(),
            capabilities=("structured_output", "tool_calling", "vision_input")) as f:
        route, job = request(f)
        assert f.host._application.execute_ocr_chat_inline(route=route, request=job,
            timeout_ms=5000, cancellation=threading.Event()) == "Visible text"
        owner = f.kernel._current_tasks.get(job.job_id)
        assert owner.snapshot().release_ready
        assert f.kernel.coordinator.sessions() == ()
        with pytest.raises(ValueError, match="single-use"):
            f.host._application.execute_ocr_chat_inline(route=route, request=job,
                timeout_ms=5000, cancellation=threading.Event())
        events = f.kernel.journal.read(job.job_id).events
        assert [e.location.kind for e in events].count("model_request") == 1
        assert [e.location.kind for e in events].count("model_response") == 1
        usage = next(e.payload for e in events if e.location.kind == "usage")
        assert usage["provider_usage"]["total_tokens"] == 5
        f.host._application.complete_ocr_chat_inline(task_id="unit")
        assert owner.snapshot().status.value == "retired"


def test_ocr_cancel_before_dispatch_never_calls_transport(tmp_path, monkeypatch):
    with current_kernel_fixture(tmp_path, monkeypatch, lambda req: response(),
            capabilities=("structured_output", "tool_calling", "vision_input")) as f:
        route, job = request(f)
        cancelled = threading.Event()
        cancelled.set()
        with pytest.raises(RuntimeError, match="ocr.cancelled"):
            f.host._application.execute_ocr_chat_inline(route=route, request=job,
                timeout_ms=5000, cancellation=cancelled)
        assert not f.calls
        f.host._application.complete_ocr_chat_inline(task_id="unit")
        assert f.kernel._current_tasks.get(job.job_id).snapshot().status.value == "retired"


def test_changed_credential_generation_cannot_dispatch_cached_secret(tmp_path, monkeypatch):
    with current_kernel_fixture(tmp_path, monkeypatch, lambda req: response(),
            capabilities=("structured_output", "tool_calling", "vision_input")) as f:
        route, job = request(f)
        f.kernel.credential_store.set_channel_secret("external_chat", "replacement-unit-secret")
        with pytest.raises(RuntimeError):
            f.host._application.execute_ocr_chat_inline(route=route, request=job,
                timeout_ms=5000, cancellation=threading.Event())
        assert not f.calls
        owner = f.kernel._current_tasks.get(job.job_id)
        assert owner.snapshot().open_attempt_count == 0
        f.host._application.complete_ocr_chat_inline(task_id="unit")
        assert owner.snapshot().status.value == "retired"
