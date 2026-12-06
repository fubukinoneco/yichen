from __future__ import annotations

import io
import json
import queue
import sys
from types import SimpleNamespace

import pytest

from core.llm_core.contracts import DebugConfig, EventType, LLMInput, MediaSettings, RuntimeConfig
from core.llm_core.local_deploy import sovits, sovits_worker
from core.llm_core.local_deploy.sovits_contract import SAFE_EXCEPTION_TYPES, WORKER_FAILURE_STAGES, SovitsPaths
from core.llm_core.remote_call.base import ProviderError
from core.llm_core.runtime import LLMCoreRuntime
from tests.test_sovits_channel import adapter, channel, make_package, make_shared, request as tts_request


PRIVATE = "private-speech-diagnostics-canary"


@pytest.mark.parametrize(("stage", "error", "expected_reason", "expected_type"), [
    ("runtime_validation", RuntimeError("nltk_resources_invalid"), "nltk_resources_invalid", "RuntimeError"),
    ("synthesis", IndexError(PRIVATE), "runtime_or_model_failure", "IndexError"),
    ("audio_write", type("PrivateCustomError", (Exception,), {})(PRIVATE), "runtime_or_model_failure", None),
])
def test_private_worker_failure_receipt_only_reports_safe_diagnostics(
    tmp_path, monkeypatch, stage, error, expected_reason, expected_type,
):
    assert sovits_worker.WORKER_FAILURE_STAGES == WORKER_FAILURE_STAGES
    assert sovits_worker.SAFE_EXCEPTION_TYPES == SAFE_EXCEPTION_TYPES
    package = {"voice": "official-base", "reference_audio": str(tmp_path / PRIVATE),
               "reference_text": PRIVATE, "reference_language": "en"}
    options = {"mode": "cpu_fp32", "num_threads": 4, "text_language": "en", "temperature": 0.7,
               "top_k": 5, "top_p": 1.0, "speed": 1.0, "pause_length": 0.3}
    payload = {"package": package, "options": options, "text": PRIVATE, "output_path": str(tmp_path / "test.wav")}
    out, diagnostic_file = io.StringIO(), io.StringIO()
    monkeypatch.setattr(sys, "argv", ["sovits_worker.py", str(tmp_path)])
    monkeypatch.setattr(sys, "stdin", io.StringIO(json.dumps(payload) + "\n"))
    monkeypatch.setattr(sys, "stdout", out)
    monkeypatch.setattr(sys, "stderr", diagnostic_file)
    monkeypatch.setattr(sys, "addaudithook", lambda hook: None)

    def fail(*args, **kwargs):
        raise error

    if stage == "runtime_validation":
        (tmp_path / "minimal").mkdir()
        (tmp_path / "minimal/run_inference.py").write_text("# not executed", encoding="utf-8")
        monkeypatch.setattr(sovits_worker, "native_runner_code", lambda *args: None)
        monkeypatch.setattr(sovits_worker, "native_manifest", lambda *args: {})
        monkeypatch.setattr(sovits_worker, "nltk_preflight", fail)
        for name in ("OMP_NUM_THREADS", "MKL_NUM_THREADS", "OPENBLAS_NUM_THREADS"):
            monkeypatch.delenv(name, raising=False)
    else:
        infer = fail if stage == "synthesis" else lambda *args, **kwargs: ([], 24000)
        monkeypatch.setattr(sovits_worker, "load_engine", lambda *args, **kwargs: (SimpleNamespace(infer=infer), []))
        monkeypatch.setattr(sovits_worker, "write_audio", fail)

    sovits_worker.main()

    receipt = json.loads(out.getvalue())
    elapsed = receipt["diagnostic"]["elapsed_ms"]
    assert type(elapsed) is int and elapsed >= 0
    diagnostic = {"stage": stage, "elapsed_ms": elapsed}
    if expected_type:
        diagnostic["exception_type"] = expected_type
    assert receipt == {"ok": False, "error": expected_reason, "diagnostic": diagnostic}
    assert PRIVATE not in out.getvalue() and "PrivateCustomError" not in out.getvalue()
    # Stderr is retained only by the existing explicit diagnostic file option.
    assert "traceback" in json.loads(diagnostic_file.getvalue())


@pytest.mark.parametrize(("failure", "code", "reason", "retryable"), [
    ("timeout", "SOVITS-TIMEOUT", "worker_response_timeout", True),
    ("untrusted_receipt", "SOVITS-INFERENCE", "runtime_or_model_failure", False),
])
def test_warm_worker_failure_details_are_bounded_and_worker_is_retired(
    tmp_path, monkeypatch, failure, code, reason, retryable,
):
    instance, workers = adapter(tmp_path, monkeypatch)
    try:
        instance.execute(tts_request())
        worker = workers[0]
        if failure == "timeout":
            def infer(payload):
                raise queue.Empty
        else:
            def infer(payload):
                return {"ok": False, "error": PRIVATE, "diagnostic": {
                    "stage": PRIVATE, "exception_type": PRIVATE, "elapsed_ms": True,
                    "text_chars": PRIVATE, "worker_state": PRIVATE,
                }}
        worker.infer = infer
        request = tts_request()
        with pytest.raises(ProviderError) as raised:
            instance.execute(request)
        error = raised.value.error
        assert error.code == code and error.retryable is retryable
        assert error.details == {
            "stage": "worker_exchange", "worker_state": "warm", "text_chars": len(request.input.text),
            "reason": reason, "elapsed_ms": error.details["elapsed_ms"],
        }
        assert type(error.details["elapsed_ms"]) is int and error.details["elapsed_ms"] >= 0
        assert PRIVATE not in error.model_dump_json()
        assert worker.closed and not instance._busy.locked()
        assert len(list(instance.artifacts.artifact_dir.glob("*.wav"))) == 1
    finally:
        instance.close()


@pytest.mark.parametrize(("stdout", "expected"), [
    ("", {"reason": "worker_exited", "worker_exit_code": 3221225477, "stage": "worker_exchange"}),
    ("{" + " " * 65536, {"reason": "worker_protocol", "stage": "worker_exchange"}),
    (json.dumps({"ok": False, "error": "runtime_or_model_failure", "diagnostic": {
        "stage": "synthesis", "exception_type": "IndexError", "elapsed_ms": 123, "message": PRIVATE,
    }}) + "\n", {"reason": "runtime_or_model_failure", "stage": "synthesis",
                 "exception_type": "IndexError", "worker_elapsed_ms": 123}),
], ids=["worker-exited", "oversized-protocol", "worker-error"])
def test_sovits_worker_failure_reaches_existing_terminal_event_and_jsonl(tmp_path, monkeypatch, stdout, expected):
    config = tmp_path / "config"
    config.mkdir()
    log = tmp_path / "llm_core.jsonl"
    media = MediaSettings(artifact_dir=str(tmp_path / "artifacts"))
    (config / "runtime.json").write_text(RuntimeConfig(media=media).model_dump_json(), encoding="utf-8")
    (config / "debug.json").write_text(DebugConfig(console=False, jsonl_path=str(log)).model_dump_json(), encoding="utf-8")
    (config / "channels.json").write_text(json.dumps({"schema_version": "1.0", "channels": [
        channel().model_dump(mode="json"),
    ]}), encoding="utf-8")
    paths = SovitsPaths(tmp_path / "data", tmp_path / "resources")
    make_package(paths.model_root)
    make_shared(paths.shared_root)
    runner = paths.runtime_root / "minimal/run_inference.py"
    runner.parent.mkdir(parents=True)
    runner.touch()
    python = paths.runtime_root / ("python-runtime/python.exe" if sovits.os.name == "nt" else "python-runtime/bin/python3")
    python.parent.mkdir(parents=True)
    python.touch()
    runtime = LLMCoreRuntime(config, sovits_paths=paths)
    instance = runtime.manager._adapters[channel().channel_id]
    monkeypatch.setattr(instance, "_runtime_installed", lambda: True)
    monkeypatch.setattr(instance, "_create_worker", lambda: sovits.SovitsProcess(paths.runtime_root, tmp_path))

    def popen(argv, **kwargs):
        assert kwargs["stderr"] == sovits.subprocess.DEVNULL
        return SimpleNamespace(stdin=io.StringIO(), stdout=io.StringIO(stdout),
                               poll=lambda: 3221225477, wait=lambda timeout: 3221225477)

    monkeypatch.setattr(sovits.subprocess, "Popen", popen)
    request = tts_request().model_copy(update={"input": LLMInput(text=PRIVATE), "trace_id": "a" * 32})
    runtime.start()
    try:
        task_id = runtime.submit(request)
        event = runtime.get_event(timeout=5)
        while event.event_type not in {EventType.TASK_FAILED, EventType.TASK_COMPLETED}:
            event = runtime.get_event(timeout=5)
        assert event.event_type == EventType.TASK_FAILED and event.task_id == task_id
        error = event.error
        assert error is not None and error.code == "SOVITS-INFERENCE" and not error.retryable
        assert error.message == "local inference unavailable: runtime_or_model_failure"
        assert error.details == {
            **expected, "worker_state": "cold", "text_chars": len(PRIVATE), "elapsed_ms": error.details["elapsed_ms"],
        }
        assert type(error.details["elapsed_ms"]) is int and error.details["elapsed_ms"] >= 0
        lines = log.read_text(encoding="utf-8")
        [row] = [row for line in lines.splitlines() if (row := json.loads(line))["code"] == error.code]
        assert row["details"] == error.details
        assert (row["task_id"], row["request_id"], row["trace_id"]) == (task_id, request.request_id, request.trace_id)
        assert PRIVATE not in lines and "traceback" not in lines
        assert PRIVATE not in event.model_dump_json() and not event.artifacts
    finally:
        runtime.stop()
