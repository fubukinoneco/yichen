"""OCR public ports on the shipping current host, with controlled physical I/O."""
from __future__ import annotations

import base64
import hashlib
import json
from pathlib import Path
from shutil import copy2
import threading
import time
from concurrent.futures import ThreadPoolExecutor

import httpx
import pytest
from PIL import Image

from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.ocr import PP_OCR_MODEL_ID, WorkbenchOcrRegistry
from core.yichen_llm_workbench.providers import ProviderClient
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway
from core.yichen_llm_workbench.v2.config import atomic_write_json
from core.yichen_llm_workbench.v2.credential_store import CredentialStore
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime
from core.yichen_llm_workbench.v2.task_runtime_kernel import CurrentTaskProductionKernel
from tests.yichen_llm_workbench.v2.test_ocr_tool_adapter import _probe
from tests.yichen_llm_workbench.v2.test_sidecar_runtime import _call


def _ok(runtime, operation, payload):
    response = _call(runtime, operation, payload)
    assert response.failure is None, response.failure
    assert response.completed is not None
    return response.completed


def _assert_cross_language_wire(task, result):
    fixture_path = Path(__file__).resolve().parents[1] / "fixtures/ocr_current_wire.json"
    expected = json.loads(fixture_path.read_text(encoding="utf-8"))[task["execution_kind"]]

    def compare_shape(actual, recorded):
        assert type(actual) is type(recorded)
        if isinstance(actual, dict):
            assert actual.keys() == recorded.keys()
            for key in actual:
                compare_shape(actual[key], recorded[key])
        elif isinstance(actual, list):
            assert len(actual) == len(recorded)
            for value, reference in zip(actual, recorded, strict=True):
                compare_shape(value, reference)

    compare_shape({"task": task, "result": result}, expected)


@pytest.fixture
def current_ocr(tmp_path, monkeypatch):
    data_root = tmp_path / "data"
    config_root = data_root / "config"
    config_root.mkdir(parents=True)
    packaged = Path(__file__).resolve().parents[3] / "core/yichen_llm_workbench/config"
    for name in ("runtime.json", "search.json"):
        copy2(packaged / name, config_root / name)
    atomic_write_json(config_root / "channels.json", {
        "schema_version": "1.0", "channels": [{
            "channel_id": "fixture_chat", "provider_id": "fixture",
            "adapter": "openai", "channel_role": "chat", "enabled": True,
            "system_managed": False, "native_web_search_enabled": False,
            "base_url": "https://ocr.fixture.invalid/v1", "auth_kind": "bearer",
            "max_concurrent": 1, "headers": {},
            "models": [{"model_id": "fixture_vision", "provider_model": "fixture-vision",
                        "operations": ["chat"],
                        "capabilities": ["vision_input", "structured_output", "tool_calling"],
                        "default_parameters": {"temperature": 0.2}}],
            "options": {"api_variant": "openai_chat_completions"},
        }],
    })
    atomic_write_json(config_root / "settings.json", {
        "schema_version": "1.0",
        "default_chat_route": {"channel_id": "fixture_chat", "model_id": "fixture_vision"},
        "default_tool_call_limit": 64, "execution_policy": {},
        "base_prompt": "Complete the supplied task.",
    })
    CredentialStore(data_root / "v2_control").set_channel_secret("fixture_chat", "fixture-not-a-real-key")
    wire = {"requests": [], "status": 200, "text": "Fixture transcription\nSecond line"}

    def handler(request):
        assert str(request.url) == "https://ocr.fixture.invalid/v1/chat/completions"
        wire["requests"].append(json.loads(request.content))
        if "entered" in wire:
            wire["entered"].set()
            assert wire["release"].wait(10)
        if wire["status"] != 200:
            return httpx.Response(wire["status"], json={"error": {"message": "fixture rejection"}})
        return httpx.Response(200, json={"choices": [{
            "message": {"role": "assistant", "content": wire["text"]},
            "finish_reason": "stop",
        }]})

    original_init = ProviderClient.__init__

    def init(client, channel, runtime, **kwargs):
        original_init(client, channel, runtime, transport=httpx.MockTransport(handler), **kwargs)

    monkeypatch.setattr(ProviderClient, "__init__", init)
    # Only the physical OCR availability and inference boundary is controlled.
    # The production owner, task manager, host, current kernel and provider stay real.
    def probe(_registry, model_id, *, policy, **_kwargs):
        assert model_id == PP_OCR_MODEL_ID
        return _probe().model_copy(update={"policy": policy})

    monkeypatch.setattr(WorkbenchOcrRegistry, "freeze_model_for_management", probe)
    monkeypatch.setattr(WorkbenchOcrRegistry, "probe", probe)
    local_calls = []

    def execute(_registry, payload, **_kwargs):
        local_calls.append(payload)
        staged = Path(payload["input_path"])
        assert staged.parent == data_root / "ocr_state" / "inputs"
        assert hashlib.sha256(staged.read_bytes()).hexdigest() == payload["source_sha256"]
        return {
            "request_id": payload["request_id"], "source_sha256": payload["source_sha256"],
            "model_id": PP_OCR_MODEL_ID, "execution_kind": "local_ocr",
            "engine_version": payload["expected_engine_version"],
            "model_revision": payload["expected_model_revision"],
            "model_digest_sha256": payload["model_digest_sha256"],
            "dependency_digest_sha256": payload["dependency_digest_sha256"],
            "pages": [{"page_index": 0, "width": 8, "height": 6,
                       "source_sha256": payload["source_sha256"], "text": "Local fixture",
                       "regions": [], "warnings": []}],
            "wall_time_ms": 1, "peak_rss_bytes": 1024, "resource_limit_enforced": True,
        }

    monkeypatch.setattr(WorkbenchOcrRegistry, "execute", execute)
    kernels = []
    activate = CurrentTaskProductionKernel._activate

    def capture(kernel):
        activate(kernel)
        kernels.append(kernel)

    monkeypatch.setattr(CurrentTaskProductionKernel, "_activate", capture)
    runtime = WorkbenchV2SidecarRuntime(
        WorkbenchRoots.resolve(str(data_root), str(Path(__file__).resolve().parents[3])),
        session_token="current-ocr-fixture-session", host_gateway=SidecarHostGateway(),
    )
    runtime.start()
    source = tmp_path / "not-a-transcription.png"
    Image.new("RGB", (8, 6), color="white").save(source)
    try:
        assert len(kernels) == 1
        assert type(kernels[0]) is CurrentTaskProductionKernel
        yield runtime, source, wire, local_calls, kernels[0]
    finally:
        runtime.stop()
        assert runtime.terminal_zero_active


def _run(runtime, source, *, local=False):
    if not local:
        _ok(runtime, "llm.ocr.settings.update", {"expected_revision": 1, "enabled": False})
    started = _ok(runtime, "llm.ocr.task.start", {
        "request_id": "current-ocr-request", "input_path": str(source.resolve()),
        "source_sha256": hashlib.sha256(source.read_bytes()).hexdigest(),
    })
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        task = _ok(runtime, "llm.ocr.task.status", {"task_id": started["task_id"]})
        if task["state"] in {"succeeded", "failed", "cancelled"} and task["resources_released"]:
            return task
        threading.Event().wait(0.02)
    pytest.fail(f"OCR did not reach released terminal state: {task}")


@pytest.mark.parametrize("text,status", [("Fixture transcription\nSecond line", 200), ("", 200), (" \n\t", 200), (None, 400)])
def test_current_ocr_chat_ports_forward_managed_image_and_reject_false_success(current_ocr, text, status):
    runtime, source, wire, local_calls, kernel = current_ocr
    original = source.read_bytes()
    wire.update(text=text, status=status)
    task = _run(runtime, source)
    assert task["execution_kind"] == "chat_forward"
    assert task["frozen_chat_route"]["channel_id"] == "fixture_chat"
    assert not local_calls
    assert len(wire["requests"]) == 1
    outbound = wire["requests"][0]
    assert outbound["model"] == "fixture-vision"
    assert all(key not in outbound for key in ("tools", "tool_choice", "response_format", "max_tokens", "max_output_tokens"))
    content = outbound["messages"][0]["content"]
    image_part = next(part for part in content if part["type"] == "image_url")
    prefix, encoded = image_part["image_url"]["url"].split(",", 1)
    assert prefix == "data:image/png;base64"
    assert base64.b64decode(encoded) == original
    result = _call(runtime, "llm.ocr.task.result", {"task_id": task["task_id"]})
    if status == 200 and text.strip():
        assert task["state"] == "succeeded"
        assert result.failure is None
        assert result.completed["pages"][0]["text"] == text
        assert result.completed["pages"][0]["text"] != source.name
        _assert_cross_language_wire(task, result.completed)
        assert all(key not in result.completed for key in ("config_sha256", "output_sha256", "resource_limit_enforced"))
    else:
        assert task["state"] == "failed"
        assert task["result_available"] is False
        assert result.failure is not None
        assert result.completed is None
        if status == 200:
            assert task["error_code"] == "llm.workbench.ocr.chat_response_invalid"
    assert runtime._host.reconfiguration_live_task_count() == 0
    assert not kernel._ocr_admissions
    assert not list((runtime._roots.data_root / "assets" / "inputs").glob("*"))


def test_current_ocr_local_ports_do_not_call_chat(current_ocr):
    runtime, source, wire, local_calls, kernel = current_ocr
    task = _run(runtime, source, local=True)
    assert task["state"] == "succeeded"
    assert task["execution_kind"] == "local_ocr"
    assert len(local_calls) == 1
    assert wire["requests"] == []
    result = _ok(runtime, "llm.ocr.task.result", {"task_id": task["task_id"]})
    assert result["pages"][0]["text"] == "Local fixture"
    assert result["resource_limit_enforced"] is True
    _assert_cross_language_wire(task, result)
    assert "config_sha256" not in result and "output_sha256" not in result
    assert runtime._host.reconfiguration_live_task_count() == 0
    assert not kernel._ocr_admissions


def test_provider_save_finishes_while_real_ocr_chat_transport_is_inflight(current_ocr):
    runtime, source, wire, _local_calls, kernel = current_ocr
    host, ocr_owner = runtime._host, runtime._ocr_tasks
    entered, release = threading.Event(), threading.Event()
    wire.update(entered=entered, release=release)
    _ok(runtime, "llm.ocr.settings.update", {"expected_revision": 1, "enabled": False})
    started = _ok(runtime, "llm.ocr.task.start", {
        "request_id": "ocr-during-save", "input_path": str(source.resolve()),
        "source_sha256": hashlib.sha256(source.read_bytes()).hexdigest(),
    })
    try:
        assert entered.wait(10)
        snapshot = _ok(runtime, "llm.management.providers.snapshot", {
            "schema_version": "2.0", "operation": "llm.management.providers.snapshot",
        })
        channel = dict(next(row["channel"] for row in snapshot["channels"]
                            if row["channel"]["channel_id"] == "fixture_chat"))
        channel["base_url"] = "https://updated.fixture.invalid/v1"
        payload = {"schema_version": "2.0", "operation": "llm.management.providers.apply",
                   "caller_idempotency_key": "save-during-real-ocr",
                   "expected_revision": snapshot["catalog_revision"],
                   "mutation": {"mutation_kind": "put_channel", "channel": channel}}
        with ThreadPoolExecutor(max_workers=1) as executor:
            pending = executor.submit(_call, runtime, payload["operation"], payload)
            try:
                response = pending.result(timeout=3)
                assert response.failure is None
                assert runtime._host is host and runtime._ocr_tasks is ocr_owner
                assert kernel._provider_runtime.scheduling_diagnostics()["running_jobs"] == 1
                assert len(wire["requests"]) == 1
            finally:
                release.set()
    finally:
        release.set()
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        task = _ok(runtime, "llm.ocr.task.status", {"task_id": started["task_id"]})
        if task["resources_released"]:
            break
        threading.Event().wait(0.02)
    assert task["state"] == "succeeded" and task["resources_released"]
    assert not kernel._ocr_admissions
