from __future__ import annotations

import hashlib
import importlib
import io
import json
import os
from pathlib import Path
import sys
import threading
import time
import types

import httpx
import pytest

from core.yichen_llm_workbench.assets import WorkbenchAssetManager

from core.yichen_llm_workbench.ocr import (
    DEEPSEEK_OCR_DEPENDENCY_MODULES,
    DEEPSEEK_OCR_MODEL_ID,
    DEFAULT_MAX_INPUT_BYTES,
    DEFAULT_MAX_OUTPUT_BYTES,
    DEFAULT_MAX_RSS_BYTES,
    OCR_LOCAL_CHANNEL_ID,
    OCR_PROTOCOL,
    OcrExecutionPolicy,
    OcrExecuteRequest,
    OcrModelDescriptor,
    OcrWorkerMaterializationLease,
    OcrWorkerDispatchState,
    PP_OCR_MODEL_ID,
    WorkbenchOcrError,
    WorkbenchOcrRegistry,
)
from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
from core.yichen_llm_workbench.ocr_chat_forward import execute_ocr_chat_forward
from core.yichen_llm_workbench import ocr as ocr_module
from core.yichen_llm_workbench import ocr_tasks as ocr_tasks_module
from core.yichen_llm_workbench import ocr_worker
from core.yichen_llm_workbench.ocr_worker import _set_torch_inference_mode
from core.yichen_llm_workbench.ocr_credentials import (
    OcrContentCredentialStore,
    OcrCredentialError,
    OcrCredentialSpec,
    OcrCredentialView,
)
from core.yichen_llm_workbench.contracts import (
    ChannelConfig,
    ChannelsConfig,
    JobRequest,
    ModelSpec,
    RuntimeConfig,
)
from core.yichen_llm_workbench.providers import ProviderClient
from core.yichen_llm_workbench.runtime import WorkbenchRuntime


PROJECT_ROOT = Path(__file__).resolve().parents[2]






def test_worker_response_is_lossless_ascii_json_under_legacy_windows_codec(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    payload = {"text": "É龘😀"}
    buffer = io.BytesIO()
    stream = io.TextIOWrapper(buffer, encoding="cp936", errors="strict")
    monkeypatch.setattr(sys, "stdout", stream)

    ocr_worker._response(payload)
    stream.flush()

    encoded = buffer.getvalue().decode("ascii")
    assert json.loads(encoded) == payload


@pytest.mark.skipif(os.name != "nt", reason="Windows native error mode")
def test_worker_suppresses_native_crash_dialogs_without_losing_existing_flags() -> None:
    import ctypes
    from ctypes import wintypes

    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.GetErrorMode.argtypes = []
    kernel32.GetErrorMode.restype = wintypes.UINT
    kernel32.SetErrorMode.argtypes = [wintypes.UINT]
    kernel32.SetErrorMode.restype = wintypes.UINT
    previous = int(kernel32.GetErrorMode())
    try:
        assert ocr_worker._suppress_windows_native_error_dialogs() is True
        current = int(kernel32.GetErrorMode())
        assert current & previous == previous
        assert current & ocr_worker._WINDOWS_NATIVE_ERROR_MODE == (
            ocr_worker._WINDOWS_NATIVE_ERROR_MODE
        )
    finally:
        kernel32.SetErrorMode(previous)


@pytest.mark.skipif(os.name != "nt", reason="Windows process metrics contract")
def test_worker_reports_peak_rss_on_windows() -> None:
    peak = ocr_worker._peak_rss_bytes()
    assert isinstance(peak, int)
    assert peak > 0


def test_native_worker_exit_codes_are_classified_without_guessing_memory() -> None:
    assert (
        ocr_module._worker_exit_error_code(0xC0000005)
        == "llm.workbench.ocr.worker_native_crash"
    )
    assert (
        ocr_module._worker_exit_error_code(0xC0000017)
        == "llm.workbench.ocr.resource_limit_exceeded"
    )
    assert (
        ocr_module._worker_exit_error_code(17)
        == "llm.workbench.ocr.worker_failed"
    )


def test_worker_exchange_reports_typed_dispatch_boundary(tmp_path: Path) -> None:
    missing = WorkbenchOcrRegistry(
        tmp_path,
        worker_script=tmp_path / "missing-worker.py",
        credential_store=OcrContentCredentialStore(
            tmp_path / "missing-credentials",
            (),
        ),
    )
    with pytest.raises(WorkbenchOcrError) as before_dispatch:
        missing._exchange({}, timeout_ms=1_000, max_output_bytes=1_024)
    assert (
        before_dispatch.value.worker_dispatch_state
        is OcrWorkerDispatchState.NOT_STARTED
    )

    worker = tmp_path / "failed-worker.py"
    worker.write_text("raise SystemExit(7)\n", encoding="utf-8")
    started = WorkbenchOcrRegistry(
        tmp_path,
        worker_program=sys.executable,
        worker_script=worker,
        credential_store=OcrContentCredentialStore(
            tmp_path / "started-credentials",
            (),
        ),
    )
    with pytest.raises(WorkbenchOcrError) as after_dispatch:
        started._exchange({}, timeout_ms=1_000, max_output_bytes=1_024)
    assert (
        after_dispatch.value.worker_dispatch_state
        is OcrWorkerDispatchState.STARTED
    )


def test_frozen_management_probe_never_uses_live_credential_resolver(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    credential = types.SimpleNamespace(
        model_digest_sha256="a" * 64,
        dependency_digest_sha256="b" * 64,
        source_revision="fixture-revision",
        dependency_versions={"paddleocr": "fixture"},
    )

    class _FrozenCredentials:
        def __init__(self) -> None:
            self.frozen_calls = 0

        def prepare_frozen_now(self, model_id: str):
            assert model_id == PP_OCR_MODEL_ID

        def view_frozen(self, model_id: str):
            assert model_id == PP_OCR_MODEL_ID
            return types.SimpleNamespace(
                state="ready",
                reason_code=None,
                credential=credential,
            )

        def credential_for_frozen_execution(self, model_id: str, *_digests: str):
            assert model_id == PP_OCR_MODEL_ID
            self.frozen_calls += 1
            return credential

        def credential_for_execution(self, *_args: object):
            raise AssertionError("frozen management started the live preparer")

        def execution_environment(self, selected: object) -> dict[str, str]:
            assert selected is credential
            return {}

    credentials = _FrozenCredentials()
    registry = WorkbenchOcrRegistry(
        tmp_path,
        credential_store=credentials,
    )
    monkeypatch.setattr(
        registry,
        "_exchange",
        lambda *_args, **_kwargs: {
            "ok": True,
            "capability": {
                "engine_id": PP_OCR_MODEL_ID,
                "device": "cpu",
                "engine_version": "fixture-engine",
                "model_revision": credential.source_revision,
                "model_digest_sha256": credential.model_digest_sha256,
                "dependency_digest_sha256": credential.dependency_digest_sha256,
                "credential_dependency_versions": credential.dependency_versions,
                "availability": "available",
            },
        },
    )

    descriptor = registry.freeze_model_for_management(
        PP_OCR_MODEL_ID,
        policy=_default_policy(),
        checked_at_unix_ms=1,
    )

    assert descriptor.availability == "available"
    assert credentials.frozen_calls == 1


def test_frozen_catalog_projects_probe_snapshot_without_blocking_followup_reads(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    credential = types.SimpleNamespace(
        model_digest_sha256="a" * 64,
        dependency_digest_sha256="b" * 64,
        source_revision="fixture-revision",
        dependency_versions={"paddleocr": "fixture"},
    )

    class Credentials:
        current = OcrCredentialView("ready", None, credential)

        def view_frozen(self, model_id: str):
            return self.current if model_id == PP_OCR_MODEL_ID else OcrCredentialView(
                "preparing", "llm.workbench.ocr.model_preparing", None
            )

        def credential_for_frozen_execution(self, *_args):
            return self.current.credential

        def execution_environment(self, _credential):
            return {}

        def update_snapshot_pins(self, _pins):
            pass

    credentials = Credentials()
    registry = WorkbenchOcrRegistry(tmp_path, credential_store=credentials)
    entered, release = threading.Event(), threading.Event()
    calls = []
    fail_probe = False

    def exchange(request, **_kwargs):
        calls.append(request["operation"])
        entered.set()
        assert release.wait(3), "test did not release the explicit probe"
        if fail_probe:
            raise WorkbenchOcrError("llm.workbench.ocr.worker_failed")
        return {"ok": True, "capability": {
            "engine_id": PP_OCR_MODEL_ID, "device": "cpu",
            "engine_version": "fixture-engine",
            "model_revision": credential.source_revision,
            "model_digest_sha256": credential.model_digest_sha256,
            "dependency_digest_sha256": credential.dependency_digest_sha256,
            "credential_dependency_versions": credential.dependency_versions,
            "availability": "available",
        }}

    monkeypatch.setattr(registry, "_exchange", exchange)
    manager = WorkbenchOcrTaskManager(
        tmp_path / "tasks", registry, frozen_registry=True, owns_registry=False
    )
    manager.start()
    results = []
    probe = threading.Thread(target=lambda: results.append(registry.probe(
        PP_OCR_MODEL_ID, policy=_default_policy(), checked_at_unix_ms=7,
        frozen_only=True,
    )))
    try:
        initial = manager.catalog()
        assert initial["models"][0]["reason_code"] == "llm.workbench.ocr.probe_required"
        assert initial["models"][1]["reason_code"] == "llm.workbench.ocr.model_preparing"
        assert calls == []
        probe.start()
        assert entered.wait(1)
        read_done = threading.Event()
        reads = []

        def read_pages():
            reads.append(manager.catalog())
            reads.append(manager.settings_snapshot())
            read_done.set()

        reader = threading.Thread(target=read_pages)
        reader.start()
        try:
            assert read_done.wait(1), "catalog blocked the following settings read"
            assert calls == ["probe"]
            assert not release.is_set()
        finally:
            release.set()
            reader.join(3)
        probe.join(3)
        assert results[0].availability == "available"
        available = manager.catalog({"checked_at_unix_ms": 123})["models"][0]
        assert available["availability"] == "available"
        assert available["checked_at_unix_ms"] == 123
        assert "1970-01-01 00:00:00 UTC" in available["detail"]
        assert registry._probe_snapshots[PP_OCR_MODEL_ID][1].checked_at_unix_ms == 7
        assert calls == ["probe"]
        # Policy comes from current settings, not the older capability probe.
        policy = _default_policy().model_copy(update={"timeout_ms": 1234})
        projected = registry.catalog(policies={PP_OCR_MODEL_ID: policy}, frozen_only=True)
        assert projected["models"][0]["policy"]["timeout_ms"] == 1234
        manager.update_settings({"expected_revision": reads[1]["revision"], "enabled": False})
        assert manager.settings_snapshot()["enabled"] is False
        fail_probe = True
        # The existing public policy action also supports explicit detection with unchanged values.
        current = available["policy"]
        refreshed = manager.update_policy({
            "model_id": PP_OCR_MODEL_ID,
            "expected_revision": current["policy_revision"],
            **{key: value for key, value in current.items() if key != "policy_revision"},
        })
        assert refreshed["policy"]["policy_revision"] == current["policy_revision"] + 1
        assert manager.catalog()["models"][0]["reason_code"] == "llm.workbench.ocr.worker_failed"
        credentials.current = OcrCredentialView(
            "unavailable", "llm.workbench.ocr.model_snapshot_changed", None
        )
        stale = manager.catalog()["models"][0]
        assert stale["availability"] == "unavailable"
        assert stale["reason_code"] == "llm.workbench.ocr.model_snapshot_changed"
        assert calls == ["probe", "probe"]
    finally:
        release.set()
        if probe.ident is not None:
            probe.join(3)
        manager.stop()


def test_worker_exchange_cancellation_before_spawn_is_not_started(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    worker = tmp_path / "worker.py"
    worker.write_text("raise SystemExit(0)\n", encoding="utf-8")
    registry = WorkbenchOcrRegistry(
        tmp_path,
        worker_program=sys.executable,
        worker_script=worker,
        credential_store=OcrContentCredentialStore(tmp_path / "credentials", ()),
    )
    spawn_calls = 0

    def forbidden_spawn(*_args: object, **_kwargs: object):
        nonlocal spawn_calls
        spawn_calls += 1
        raise AssertionError("cancelled OCR reached worker spawn")

    monkeypatch.setattr(ocr_module.subprocess, "Popen", forbidden_spawn)
    cancelled = types.SimpleNamespace(is_set=lambda: True)
    with pytest.raises(WorkbenchOcrError) as failure:
        registry._exchange(
            {},
            timeout_ms=1_000,
            max_output_bytes=1_024,
            cancelled=cancelled,
        )

    assert failure.value.code == "llm.workbench.ocr.cancelled"
    assert failure.value.worker_dispatch_state is OcrWorkerDispatchState.NOT_STARTED
    assert spawn_calls == 0


def test_worker_spawn_or_reap_uncertainty_stays_unknown(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    worker = tmp_path / "failed-worker.py"
    worker.write_text("raise SystemExit(7)\n", encoding="utf-8")
    registry = WorkbenchOcrRegistry(
        tmp_path,
        worker_program=sys.executable,
        worker_script=worker,
        credential_store=OcrContentCredentialStore(tmp_path / "credentials", ()),
    )

    def spawn_failed(*_args: object, **_kwargs: object):
        raise OSError("spawn status unavailable")

    monkeypatch.setattr(ocr_module.subprocess, "Popen", spawn_failed)
    with pytest.raises(WorkbenchOcrError) as spawn_failure:
        registry._exchange({}, timeout_ms=1_000, max_output_bytes=1_024)
    assert (
        spawn_failure.value.worker_dispatch_state
        is OcrWorkerDispatchState.UNKNOWN
    )

    monkeypatch.undo()
    monkeypatch.setattr(
        ocr_module,
        "_terminate_and_reap_ocr_worker",
        lambda *_args, **_kwargs: False,
    )
    with pytest.raises(WorkbenchOcrError) as reap_failure:
        registry._exchange({}, timeout_ms=1_000, max_output_bytes=1_024)
    assert reap_failure.value.code == "llm.workbench.ocr.worker_outcome_unknown"
    assert (
        reap_failure.value.worker_dispatch_state
        is OcrWorkerDispatchState.UNKNOWN
    )


MODEL_DIGEST = "a" * 64
DEPENDENCY_DIGEST = "b" * 64


def _default_policy() -> OcrExecutionPolicy:
    return OcrExecutionPolicy(
        policy_revision=1,
        timeout_ms=120_000,
        max_input_bytes=DEFAULT_MAX_INPUT_BYTES,
        max_output_bytes=DEFAULT_MAX_OUTPUT_BYTES,
        max_rss_bytes=DEFAULT_MAX_RSS_BYTES,
    )


def _fixture_worker(path: Path) -> Path:
    path.write_text(
        f"""
import hashlib
import json
import os
from pathlib import Path
import sys
import time

request = json.load(sys.stdin)
if request["operation"] == "probe":
    time.sleep(float(os.environ.get("YICHEN_OCR_FIXTURE_PROBE_SLEEP", "0")))
    print(json.dumps({{
        "ok": True,
        "resource_limit_enforced": True,
        "capability": {{
            "engine_id": "pp-ocrv5-mobile-cpu",
            "availability": "available",
            "device": "cpu",
            "engine_version": "fixture-1",
            "model_revision": "fixture-revision",
            "model_digest_sha256": os.environ.get("YICHEN_OCR_MODEL_CONTENT_SHA256", "{MODEL_DIGEST}"),
            "dependency_digest_sha256": os.environ.get("YICHEN_OCR_DEPENDENCY_CONTENT_SHA256", "{DEPENDENCY_DIGEST}"),
            "credential_dependency_versions": json.loads(os.environ.get("YICHEN_OCR_DEPENDENCY_VERSIONS_JSON", "{{}}")),
            "supports_pdf": False,
            "reason_code": None,
            "detail": "fixture available",
        }},
    }}, separators=(",", ":")))
else:
    invocation = request["invocation"]
    data = Path(invocation["input_path"]).read_bytes()
    source_sha256 = hashlib.sha256(data).hexdigest()
    if source_sha256 != invocation["source_sha256"]:
        print(json.dumps({{"ok": False, "code": "llm.workbench.ocr.source_changed"}}))
        raise SystemExit(0)
    time.sleep(float(os.environ.get("YICHEN_OCR_FIXTURE_SLEEP", "0")))
    page = {{
        "page_index": 0,
        "width": 10,
        "height": 10,
        "source_sha256": source_sha256,
        "text": "fixture",
        "regions": [{{
            "region_id": "region-0",
            "order": 0,
            "polygon": [{{"x": 0, "y": 0}}, {{"x": 10, "y": 0}}, {{"x": 10, "y": 10}}],
            "text": "fixture",
            "confidence": 1.0,
        }}],
        "warnings": [],
    }}
    result = {{
        "experiment_id": invocation["experiment_id"],
        "source_sha256": source_sha256,
        "engine_id": "pp-ocrv5-mobile-cpu",
        "engine_version": invocation["expected_engine_version"],
        "model_revision": invocation.get("expected_model_revision"),
        "model_digest_sha256": invocation["model_digest_sha256"],
        "dependency_digest_sha256": invocation["dependency_digest_sha256"],
        "pages": [page],
        "wall_time_ms": 1,
        "peak_rss_bytes": 268435456,
    }}
    print(json.dumps({{
        "ok": True,
        "resource_limit_enforced": True,
        "result": result,
    }}, separators=(",", ":")))
""".strip(),
        encoding="utf-8",
    )
    return path


def _registry(
    tmp_path: Path,
    worker: Path,
    *,
    prepare: bool = True,
) -> WorkbenchOcrRegistry:
    detector = tmp_path / "fixture-model-detector"
    recognizer = tmp_path / "fixture-model-recognizer"
    detector.mkdir(exist_ok=True)
    recognizer.mkdir(exist_ok=True)
    (detector / "weights.bin").write_bytes(b"detector-model")
    (recognizer / "weights.bin").write_bytes(b"recognizer-model")
    credentials = OcrContentCredentialStore(
        tmp_path / "fixture-credentials",
        (
            OcrCredentialSpec(
                model_id=PP_OCR_MODEL_ID,
                model_path_environments=(
                    "YICHEN_PP_OCRV5_DET_MODEL_DIR",
                    "YICHEN_PP_OCRV5_REC_MODEL_DIR",
                ),
                revision_environment="YICHEN_PP_OCRV5_MODEL_REVISION",
                dependency_modules=(),
                configured_model_roots=(detector, recognizer),
                configured_revision="fixture-revision",
            ),
        ),
        runtime_paths=(sys.executable, worker),
        check_interval_seconds=3600,
    )
    if prepare:
        ready = credentials.prepare_now(PP_OCR_MODEL_ID)
        assert ready.state == "ready"
    return WorkbenchOcrRegistry(
        tmp_path,
        worker_program=sys.executable,
        worker_script=worker,
        credential_store=credentials,
    )


def _tracked_execution_request(
    registry: WorkbenchOcrRegistry,
    image: Path,
) -> OcrExecuteRequest:
    credential = registry._credentials.view_frozen(PP_OCR_MODEL_ID).credential
    assert credential is not None
    values = {
        "request_id": "ocr-tracked-worker",
        "model_id": PP_OCR_MODEL_ID,
        "input_path": str(image.resolve()),
        "source_sha256": hashlib.sha256(image.read_bytes()).hexdigest(),
        "expected_engine_version": "fixture-1",
        "expected_model_revision": credential.source_revision,
        "model_digest_sha256": credential.model_digest_sha256,
        "dependency_digest_sha256": credential.dependency_digest_sha256,
        "policy_revision": 1,
        "timeout_ms": 1_000,
        "max_input_bytes": DEFAULT_MAX_INPUT_BYTES,
        "max_output_bytes": DEFAULT_MAX_OUTPUT_BYTES,
        "max_rss_bytes": DEFAULT_MAX_RSS_BYTES,
        "continuation_hint": None,
    }
    return OcrExecuteRequest.model_validate(values)


def test_tracked_worker_unknown_reconcile_reaps_without_promoting_volatile_output(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    registry = _registry(tmp_path, worker)
    image = tmp_path / "source.png"
    image.write_bytes(b"fixture-image")
    request = _tracked_execution_request(registry, image)
    releases: list[str] = []
    lease = OcrWorkerMaterializationLease(lambda: releases.append("released"))
    original_reap = ocr_module._terminate_and_reap_ocr_worker
    original_popen = ocr_module.subprocess.Popen
    reap_calls = 0
    spawn_calls = 0

    def uncertain_first_reap(*args: object, **kwargs: object) -> bool:
        nonlocal reap_calls
        reap_calls += 1
        if reap_calls == 1:
            return False
        return original_reap(*args, **kwargs)

    def counted_popen(*args: object, **kwargs: object):
        nonlocal spawn_calls
        spawn_calls += 1
        return original_popen(*args, **kwargs)

    monkeypatch.setattr(
        ocr_module,
        "_terminate_and_reap_ocr_worker",
        uncertain_first_reap,
    )
    monkeypatch.setattr(ocr_module.subprocess, "Popen", counted_popen)

    with pytest.raises(WorkbenchOcrError) as unknown:
        registry.execute(
            request.model_dump(mode="json"),
            attempt_fence_sha256="f" * 64,
            materialization_lease=lease,
        )

    assert unknown.value.worker_dispatch_state is OcrWorkerDispatchState.UNKNOWN
    assert registry.active_worker_count == 1
    assert lease.registry_owned is True
    assert releases == []
    assert spawn_calls == 1
    assert reap_calls == 1

    result = registry.reconcile_execution(
        request_id=request.request_id,
        attempt_fence_sha256="f" * 64,
    )

    # The worker emitted a complete response before its first reap became
    # uncertain, but no durable backend receipt exists for that output.
    assert result is None
    assert registry.active_worker_count == 0
    assert lease.released is True
    assert releases == ["released"]
    assert reap_calls == 2
    assert spawn_calls == 1


def test_content_credential_stop_is_idempotent_before_start(tmp_path: Path) -> None:
    store = OcrContentCredentialStore(tmp_path / "credentials", ())

    store.stop()
    store.stop()


def test_frozen_credential_miss_does_not_start_or_schedule_preparation(
    tmp_path: Path,
) -> None:
    store = OcrContentCredentialStore(
        tmp_path / "credentials",
        (
            OcrCredentialSpec(
                model_id=PP_OCR_MODEL_ID,
                model_path_environments=(),
                revision_environment="YICHEN_TEST_PP_REVISION",
                dependency_modules=(),
                configured_model_roots=(),
            ),
        ),
    )
    initial_view = store._views[PP_OCR_MODEL_ID]

    with pytest.raises(OcrCredentialError) as caught:
        store.credential_for_frozen_execution(
            PP_OCR_MODEL_ID,
            "a" * 64,
            "b" * 64,
        )

    assert caught.value.code == "llm.workbench.ocr.model_snapshot_changed"
    assert store._thread is None
    assert store._pending == set()
    assert store._views[PP_OCR_MODEL_ID] == initial_view


def test_ocr_credentials_are_lazy_and_pp_has_preparation_priority(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    specs = tuple(
        OcrCredentialSpec(
            model_id=model_id,
            model_path_environments=(),
            revision_environment=f"YICHEN_TEST_{index}",
            dependency_modules=(),
            configured_model_roots=(),
        )
        for index, model_id in enumerate((PP_OCR_MODEL_ID, DEEPSEEK_OCR_MODEL_ID))
    )
    store = OcrContentCredentialStore(tmp_path / "credentials", specs)
    prepared: list[str] = []
    monkeypatch.setattr(store, "_prepare_or_validate", prepared.append)
    store.start()
    try:
        time.sleep(0.05)
        assert prepared == []
        with store._lock:
            store._pending.update((DEEPSEEK_OCR_MODEL_ID, PP_OCR_MODEL_ID))
            store._wake.set()
        deadline = time.monotonic() + 2
        while len(prepared) < 2 and time.monotonic() < deadline:
            time.sleep(0.01)
        assert prepared == [PP_OCR_MODEL_ID, DEEPSEEK_OCR_MODEL_ID]
    finally:
        store.stop()


def test_frozen_registry_uses_embedded_sidecar_worker_mode(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    executable = tmp_path / "llm-workbench-sidecar.exe"
    executable.write_bytes(b"fixture")
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(sys, "executable", str(executable))
    monkeypatch.delenv("YICHEN_LLM_WORKBENCH_OCR_PYTHON", raising=False)
    monkeypatch.delenv("YICHEN_LLM_WORKBENCH_OCR_WORKER", raising=False)

    registry = WorkbenchOcrRegistry(
        tmp_path,
        credential_store=OcrContentCredentialStore(tmp_path / "credentials", ()),
    )

    assert registry.worker_script is None
    assert registry.worker_command == (str(executable.resolve()), "--ocr-worker")


def test_frozen_registry_passes_packaged_ocr_runtime_to_worker(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    executable = tmp_path / "llm-workbench-sidecar.exe"
    executable.write_bytes(b"fixture")
    runtime_root = tmp_path / "ocr-runtime"
    python_runtime = runtime_root / "python-runtime"
    python_runtime.mkdir(parents=True)
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(sys, "executable", str(executable))
    monkeypatch.delenv("YICHEN_LLM_WORKBENCH_OCR_PYTHON", raising=False)
    monkeypatch.delenv("YICHEN_LLM_WORKBENCH_OCR_WORKER", raising=False)

    registry = WorkbenchOcrRegistry(
        tmp_path,
        ocr_runtime_root=runtime_root,
        credential_store=OcrContentCredentialStore(tmp_path / "credentials", ()),
    )

    assert registry.worker_command == (
        str(executable.resolve()),
        "--ocr-worker",
        "--ocr-runtime-root",
        str(runtime_root.resolve()),
    )


def test_registry_maps_packaged_ocr_models_from_asset_root(tmp_path: Path) -> None:
    asset_root = tmp_path / "model-assets"
    registry = WorkbenchOcrRegistry(
        tmp_path,
        model_asset_root=asset_root,
        worker_script=tmp_path / "missing-worker.py",
    )

    specs = registry._credentials._specs
    assert specs[PP_OCR_MODEL_ID].configured_model_roots == (
        asset_root.resolve() / "models" / "ocr" / "pp-ocrv5" / "det",
        asset_root.resolve() / "models" / "ocr" / "pp-ocrv5" / "rec",
    )
    assert specs[DEEPSEEK_OCR_MODEL_ID].configured_model_roots == (
        asset_root.resolve() / "models" / "ocr" / "deepseek-ocr",
    )


def test_registry_passes_packaged_font_to_offline_ocr_worker(tmp_path: Path) -> None:
    runtime_root = tmp_path / "ocr-runtime"
    (runtime_root / "python-runtime").mkdir(parents=True)
    font = runtime_root / "assets" / "fonts" / "NotoSansSC-VF.ttf"
    font.parent.mkdir(parents=True)
    font.write_bytes(b"fixture-font")
    license_name = "LICENSE-NOTO-CJK-OFL-1.1.txt"
    (font.parent / license_name).write_text("fixture-license", encoding="utf-8")
    (font.parent / "font-manifest.json").write_text(
        json.dumps(
            {
                "font_file": font.name,
                "license_spdx": "OFL-1.1",
                "license_file": license_name,
            }
        ),
        encoding="utf-8",
    )
    worker = tmp_path / "font-worker.py"
    worker.write_text(
        """
import json
import os
import sys

json.load(sys.stdin)
print(json.dumps({
    "font": os.environ.get("PADDLE_PDX_LOCAL_FONT_FILE_PATH"),
    "pythonpath": os.environ.get("PYTHONPATH"),
    "no_user_site": os.environ.get("PYTHONNOUSERSITE"),
    "hf_offline": os.environ.get("HF_HUB_OFFLINE"),
    "transformers_offline": os.environ.get("TRANSFORMERS_OFFLINE"),
    "paddlex_source_check_disabled": os.environ.get(
        "PADDLE_PDX_DISABLE_MODEL_SOURCE_CHECK"
    ),
}))
""".strip(),
        encoding="utf-8",
    )
    registry = WorkbenchOcrRegistry(
        tmp_path,
        ocr_runtime_root=runtime_root,
        worker_program=sys.executable,
        worker_script=worker,
        credential_store=OcrContentCredentialStore(tmp_path / "credentials", ()),
    )

    response = registry._exchange(
        {"operation": "probe"},
        timeout_ms=5_000,
        max_output_bytes=4_096,
    )

    assert response == {
        "font": str(font.resolve()),
        "pythonpath": str((runtime_root / "python-runtime").resolve()),
        "no_user_site": "1",
        "hf_offline": "1",
        "transformers_offline": "1",
        "paddlex_source_check_disabled": "True",
    }


def test_pp_worker_identifies_packaged_v5_mobile_models(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    detector = tmp_path / "det"
    recognizer = tmp_path / "rec"
    detector.mkdir()
    recognizer.mkdir()
    image = tmp_path / "input.png"
    image.write_bytes(b"fixture-image")
    captured: dict[str, object] = {}

    class _Prediction:
        json = {"res": {"rec_polys": [], "rec_texts": [], "rec_scores": []}}

    class _PaddleOCR:
        def __init__(self, **kwargs: object) -> None:
            captured.update(kwargs)

        def predict(self, input_path: str) -> list[_Prediction]:
            assert input_path == str(image)
            return [_Prediction()]

    monkeypatch.setenv("YICHEN_PP_OCRV5_DET_MODEL_DIR", str(detector))
    monkeypatch.setenv("YICHEN_PP_OCRV5_REC_MODEL_DIR", str(recognizer))
    monkeypatch.setitem(sys.modules, "paddleocr", type("Module", (), {"PaddleOCR": _PaddleOCR}))
    monkeypatch.setattr(ocr_worker, "_image_size", lambda _: (10, 20))

    width, height, regions, warnings = ocr_worker._run_pp(image)

    assert captured["text_detection_model_name"] == "PP-OCRv5_mobile_det"
    assert captured["text_recognition_model_name"] == "PP-OCRv5_mobile_rec"
    assert captured["text_detection_model_dir"] == str(detector.resolve())
    assert captured["text_recognition_model_dir"] == str(recognizer.resolve())
    assert (width, height, regions) == (10, 20, [])
    assert warnings == ["llm.workbench.ocr.no_text_detected"]


def _wait_for_state(
    manager: WorkbenchOcrTaskManager,
    task_id: str,
    expected: set[str],
    *,
    timeout: float = 5.0,
) -> dict[str, object]:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        snapshot = manager.status({"task_id": task_id})
        if snapshot["state"] in expected:
            return snapshot
        time.sleep(0.02)
    raise AssertionError(f"OCR task did not reach {expected}")


def _unavailable_descriptor(
    descriptor: OcrModelDescriptor,
    reason_code: str,
) -> OcrModelDescriptor:
    payload = descriptor.model_dump(mode="json")
    payload.update(
        {
            "availability": "unavailable",
            "engine_version": None,
            "model_revision": None,
            "model_digest_sha256": None,
            "dependency_digest_sha256": None,
            "reason_code": reason_code,
            "detail": reason_code,
        }
    )
    return OcrModelDescriptor.model_validate(payload)


def test_registry_catalog_never_exposes_deployment_paths(tmp_path: Path) -> None:
    registry = WorkbenchOcrRegistry(
        tmp_path,
        worker_script=tmp_path / "missing-worker.py",
    )

    catalog = registry.catalog({"checked_at_unix_ms": 10})

    assert catalog["protocol"] == OCR_PROTOCOL
    assert {model["model_id"] for model in catalog["models"]} == {
        PP_OCR_MODEL_ID,
        DEEPSEEK_OCR_MODEL_ID,
    }
    for model in catalog["models"]:
        assert model["channel_id"] == OCR_LOCAL_CHANNEL_ID
        assert model["availability"] == "unavailable"
        assert model["config"]["offline_only"] is True
        assert model["config"]["downloads_allowed"] is False
        assert model["policy"]["policy_revision"] == 1
    encoded = json.dumps(catalog)
    assert "MODEL_DIR" not in encoded
    assert "model_path" not in encoded


def test_pp_probe_allows_cold_start_beyond_the_old_ten_second_cap(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    registry = _registry(tmp_path, worker)
    monkeypatch.setenv("YICHEN_OCR_FIXTURE_PROBE_SLEEP", "10.1")

    started = time.monotonic()
    cold = registry.probe(
        PP_OCR_MODEL_ID,
        policy=_default_policy(),
        checked_at_unix_ms=10,
    )
    elapsed = time.monotonic() - started

    assert elapsed >= 10
    assert cold.availability == "available"
    monkeypatch.delenv("YICHEN_OCR_FIXTURE_PROBE_SLEEP")
    healthy = registry.probe(
        PP_OCR_MODEL_ID,
        policy=cold.policy,
        checked_at_unix_ms=11,
    )
    assert healthy.availability == "available"


@pytest.mark.parametrize(
    "code",
    [
        "llm.workbench.ocr.worker_timed_out",
        "llm.workbench.ocr.worker_failed",
        "llm.workbench.ocr.worker_response_invalid",
        "llm.workbench.ocr.model_snapshot_changed",
    ],
)
def test_probe_preserves_stable_worker_failure_reason(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, code: str
) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    registry = _registry(tmp_path, worker)

    def fail_exchange(*_args: object, **_kwargs: object) -> dict[str, object]:
        raise WorkbenchOcrError(code)

    monkeypatch.setattr(registry, "_exchange", fail_exchange)
    descriptor = registry.probe(
        PP_OCR_MODEL_ID,
        policy=_default_policy(),
        checked_at_unix_ms=10,
    )

    assert descriptor.availability == "unavailable"
    assert descriptor.reason_code == code


def test_execute_request_uses_structured_config_without_a_digest(
    tmp_path: Path,
) -> None:
    image = tmp_path / "page.png"
    image.write_bytes(b"fixture")
    request = OcrExecuteRequest(
        request_id="ocr-request-1",
        model_id=PP_OCR_MODEL_ID,
        input_path=str(image.resolve()),
        source_sha256=hashlib.sha256(image.read_bytes()).hexdigest(),
        expected_engine_version="fixture-1",
        expected_model_revision="fixture-revision",
        model_digest_sha256=MODEL_DIGEST,
        dependency_digest_sha256=DEPENDENCY_DIGEST,
        policy_revision=1,
        timeout_ms=1_000,
        max_input_bytes=DEFAULT_MAX_INPUT_BYTES,
        max_output_bytes=DEFAULT_MAX_OUTPUT_BYTES,
        max_rss_bytes=DEFAULT_MAX_RSS_BYTES,
    )

    payload = request.model_dump(mode="json")
    assert "config_sha256" not in payload
    assert payload["timeout_ms"] == 1_000
    assert payload["model_digest_sha256"] == MODEL_DIGEST


def test_task_manager_stages_source_and_persists_frozen_result(tmp_path: Path) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    image = tmp_path / "page.png"
    original = b"fixture-image"
    image.write_bytes(original)
    source_sha256 = hashlib.sha256(original).hexdigest()
    state_root = tmp_path / "ocr-state"
    manager = WorkbenchOcrTaskManager(state_root, _registry(tmp_path, worker))
    manager.start()
    try:
        started = manager.start_task(
            {
                "request_id": "ocr-request-fixture",
                "model_id": PP_OCR_MODEL_ID,
                "input_path": str(image.resolve()),
                "source_sha256": source_sha256,
            }
        )
        image.write_bytes(b"changed-after-admission")
        completed = _wait_for_state(manager, started["task_id"], {"succeeded"})
        result = manager.result({"task_id": started["task_id"]})

        assert completed["result_available"] is True
        assert len(completed["frozen_execution"]["model_digest_sha256"]) == 64
        assert len(completed["frozen_execution"]["dependency_digest_sha256"]) == 64
        assert result["source_sha256"] == source_sha256
        assert result["pages"][0]["text"] == "fixture"
        assert str(image.resolve()) not in json.dumps(completed)
    finally:
        manager.stop()

    reopened = WorkbenchOcrTaskManager(state_root, _registry(tmp_path, worker))
    reopened.start()
    try:
        recovered = reopened.status({"task_id": started["task_id"]})
        assert recovered["state"] == "succeeded"
        recovered_result = reopened.result({"task_id": started["task_id"]})
        assert recovered_result["pages"][0]["text"] == "fixture"
        assert "output_sha256" not in recovered_result
    finally:
        reopened.stop()


def test_task_manager_weekly_check_prunes_only_records_older_than_seven_days(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    image = tmp_path / "page.png"
    image.write_bytes(b"fixture-image")
    source_sha256 = hashlib.sha256(image.read_bytes()).hexdigest()
    state_root = tmp_path / "ocr-state"
    manager = WorkbenchOcrTaskManager(
        state_root,
        _registry(tmp_path, worker),
        poll_interval_seconds=0.01,
    )
    manager.start()
    try:
        task_ids = []
        for request_id in ("ocr-retention-expired", "ocr-retention-boundary"):
            started = manager.start_task(
                {
                    "request_id": request_id,
                    "model_id": PP_OCR_MODEL_ID,
                    "input_path": str(image.resolve()),
                    "source_sha256": source_sha256,
                }
            )
            _wait_for_state(manager, started["task_id"], {"succeeded"})
            task_ids.append(started["task_id"])

        fixed_now = int(time.time() * 1_000)
        seven_days_ms = 7 * 86_400_000
        with manager._lock:
            expired = manager._tasks[task_ids[0]]
            boundary = manager._tasks[task_ids[1]]
            expired.updated_at_unix_ms = fixed_now - seven_days_ms - 1
            boundary.updated_at_unix_ms = fixed_now - seven_days_ms
            manager._persist_task_locked(expired)
            manager._persist_task_locked(boundary)
            manager._next_retention_check_monotonic = 0.0
        monkeypatch.setattr(ocr_tasks_module, "_now_ms", lambda: fixed_now)
        manager._wake.set()

        deadline = time.monotonic() + 5
        while time.monotonic() < deadline:
            try:
                manager.status({"task_id": task_ids[0]})
            except KeyError as error:
                assert error.args == ("llm.workbench.ocr.task_not_found",)
                break
            time.sleep(0.01)
        else:
            raise AssertionError("weekly OCR retention check did not run")

        assert manager.status({"task_id": task_ids[1]})["state"] == "succeeded"
        assert not manager._task_path(task_ids[0]).exists()
        assert not manager._result_path(task_ids[0]).exists()
    finally:
        manager.stop()


def test_capacity_pressure_preserves_recent_terminal_and_rejects_new_task(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(ocr_tasks_module, "MAX_RETAINED_TASKS", 1)
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    image = tmp_path / "page.png"
    image.write_bytes(b"fixture-image")
    source_sha256 = hashlib.sha256(image.read_bytes()).hexdigest()
    manager = WorkbenchOcrTaskManager(
        tmp_path / "ocr-state",
        _registry(tmp_path, worker),
    )
    manager.start()
    try:
        first = manager.start_task(
            {
                "request_id": "ocr-retention-recent",
                "model_id": PP_OCR_MODEL_ID,
                "input_path": str(image.resolve()),
                "source_sha256": source_sha256,
            }
        )
        completed = _wait_for_state(manager, first["task_id"], {"succeeded"})

        with pytest.raises(WorkbenchOcrError) as failure:
            manager.start_task(
                {
                    "request_id": "ocr-retention-capacity-rejected",
                    "model_id": PP_OCR_MODEL_ID,
                    "input_path": str(image.resolve()),
                    "source_sha256": source_sha256,
                }
            )

        assert failure.value.code == "llm.workbench.ocr.task_capacity_full"
        assert manager.status({"task_id": first["task_id"]}) == completed
        assert manager.result({"task_id": first["task_id"]})["pages"][0][
            "text"
        ] == "fixture"
    finally:
        manager.stop()


def test_retention_never_removes_an_old_running_task(tmp_path: Path) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    image = tmp_path / "page.png"
    image.write_bytes(b"fixture-image")
    source_sha256 = hashlib.sha256(image.read_bytes()).hexdigest()
    manager = WorkbenchOcrTaskManager(
        tmp_path / "ocr-state",
        _registry(tmp_path, worker),
    )
    manager.start()
    try:
        started = manager.start_task(
            {
                "request_id": "ocr-retention-running",
                "model_id": PP_OCR_MODEL_ID,
                "input_path": str(image.resolve()),
                "source_sha256": source_sha256,
            }
        )
        _wait_for_state(manager, started["task_id"], {"succeeded"})
        with manager._lock:
            record = manager._tasks[started["task_id"]]
            record.state = "running"
            record.completed_at_unix_ms = None
            record.result_store_sha256 = None
            record.updated_at_unix_ms = (
                int(time.time() * 1_000) - 8 * 86_400_000
            )
            manager._prune_locked()

        assert manager.status({"task_id": started["task_id"]})["state"] == "running"
        assert manager._task_path(started["task_id"]).exists()
    finally:
        manager.stop()


def test_fresh_credential_task_waits_then_freezes_submitted_policy(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    image = tmp_path / "page.png"
    image.write_bytes(b"fixture-image")
    registry = _registry(tmp_path, worker, prepare=False)
    preparation_gate = threading.Event()
    original_prepare = registry._credentials._prepare

    def controlled_prepare(*args: object, **kwargs: object) -> object:
        assert preparation_gate.wait(5)
        return original_prepare(*args, **kwargs)

    monkeypatch.setattr(registry._credentials, "_prepare", controlled_prepare)
    state_root = tmp_path / "ocr-state"
    manager = WorkbenchOcrTaskManager(
        state_root,
        registry,
        poll_interval_seconds=0.01,
    )
    manager.start()
    try:
        started = manager.start_task(
            {
                "request_id": "ocr-request-fresh-credential",
                "model_id": PP_OCR_MODEL_ID,
                "input_path": str(image.resolve()),
                "source_sha256": hashlib.sha256(image.read_bytes()).hexdigest(),
            }
        )
        assert started["state"] == "queued"
        assert started["frozen_execution"] is None
        assert started["attempt_count"] == 0

        task_state = json.loads(
            next((state_root / "tasks").glob("*.json")).read_text(encoding="utf-8")
        )
        assert task_state["pending_policy"]["policy_revision"] == 1
        assert task_state["preparation_deadline_unix_ms"] == (
            task_state["created_at_unix_ms"] + 120_000
        )
        manager.update_policy(
            {
                "model_id": PP_OCR_MODEL_ID,
                "expected_revision": 1,
                "timeout_ms": 90_000,
                "max_input_bytes": DEFAULT_MAX_INPUT_BYTES,
                "max_output_bytes": DEFAULT_MAX_OUTPUT_BYTES,
                "max_rss_bytes": DEFAULT_MAX_RSS_BYTES,
            }
        )
        preparation_gate.set()
        completed = _wait_for_state(manager, started["task_id"], {"succeeded"})

        assert completed["attempt_count"] == 1
        assert completed["frozen_execution"]["policy"]["policy_revision"] == 1
        assert completed["frozen_execution"]["policy"]["timeout_ms"] == 120_000
        assert "config_sha256" not in completed
        assert manager.result({"task_id": started["task_id"]})["pages"][0][
            "text"
        ] == "fixture"
    finally:
        preparation_gate.set()
        manager.stop()


def test_pending_credential_permanent_error_is_terminal_without_execution(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    image = tmp_path / "page.png"
    image.write_bytes(b"fixture-image")
    registry = _registry(tmp_path, worker)
    ready = registry.probe(PP_OCR_MODEL_ID, policy=_default_policy())
    preparing = _unavailable_descriptor(
        ready,
        "llm.workbench.ocr.model_preparing",
    )
    permanent = _unavailable_descriptor(
        ready,
        "llm.workbench.ocr.python_dependency_missing",
    )
    probe_calls = 0
    execute_calls = 0

    def probe(*_args: object, **_kwargs: object) -> OcrModelDescriptor:
        nonlocal probe_calls
        probe_calls += 1
        return preparing if probe_calls == 1 else permanent

    def execute(*_args: object, **_kwargs: object) -> dict[str, object]:
        nonlocal execute_calls
        execute_calls += 1
        raise AssertionError("permanently unavailable OCR must not execute")

    monkeypatch.setattr(registry, "probe", probe)
    monkeypatch.setattr(registry, "execute", execute)
    manager = WorkbenchOcrTaskManager(
        tmp_path / "ocr-state",
        registry,
        poll_interval_seconds=0.01,
    )
    manager.start()
    try:
        started = manager.start_task(
            {
                "request_id": "ocr-request-permanent-after-preparing",
                "model_id": PP_OCR_MODEL_ID,
                "input_path": str(image.resolve()),
                "source_sha256": hashlib.sha256(image.read_bytes()).hexdigest(),
            }
        )
        failed = _wait_for_state(manager, started["task_id"], {"failed"})

        assert failed["error_code"] == "llm.workbench.ocr.python_dependency_missing"
        assert failed["frozen_execution"] is None
        assert failed["started_at_unix_ms"] is None
        assert failed["attempt_count"] == 0
        assert probe_calls >= 2
        assert execute_calls == 0
        task_state = json.loads(
            next((tmp_path / "ocr-state" / "tasks").glob("*.json")).read_text(
                encoding="utf-8"
            )
        )
        assert task_state["pending_policy"] is None
        assert task_state["preparation_deadline_unix_ms"] is None
    finally:
        manager.stop()


def test_pending_credential_uses_the_submitted_timeout(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    image = tmp_path / "page.png"
    image.write_bytes(b"fixture-image")
    registry = _registry(tmp_path, worker)
    manager = WorkbenchOcrTaskManager(
        tmp_path / "ocr-state",
        registry,
        poll_interval_seconds=0.01,
    )
    manager.start()
    try:
        policy = manager.update_policy(
            {
                "model_id": PP_OCR_MODEL_ID,
                "expected_revision": 1,
                "timeout_ms": 30,
                "max_input_bytes": DEFAULT_MAX_INPUT_BYTES,
                "max_output_bytes": DEFAULT_MAX_OUTPUT_BYTES,
                "max_rss_bytes": DEFAULT_MAX_RSS_BYTES,
            }
        )["policy"]
        ready = registry.probe(
            PP_OCR_MODEL_ID,
            policy=OcrExecutionPolicy.model_validate(policy),
        )
        preparing = _unavailable_descriptor(
            ready,
            "llm.workbench.ocr.model_preparing",
        )
        monkeypatch.setattr(registry, "probe", lambda *_args, **_kwargs: preparing)

        started = manager.start_task(
            {
                "request_id": "ocr-request-preparation-timeout",
                "model_id": PP_OCR_MODEL_ID,
                "input_path": str(image.resolve()),
                "source_sha256": hashlib.sha256(image.read_bytes()).hexdigest(),
            }
        )
        failed = _wait_for_state(manager, started["task_id"], {"failed"})

        assert failed["error_code"] == (
            "llm.workbench.ocr.model_preparation_timed_out"
        )
        assert failed["attempt_count"] == 0
        assert failed["frozen_execution"] is None
    finally:
        manager.stop()


def test_restart_rejects_a_corrupted_persisted_result(tmp_path: Path) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    image = tmp_path / "page.png"
    image.write_bytes(b"fixture-image")
    state_root = tmp_path / "ocr-state"
    manager = WorkbenchOcrTaskManager(state_root, _registry(tmp_path, worker))
    manager.start()
    try:
        started = manager.start_task(
            {
                "request_id": "ocr-request-corrupt-result",
                "model_id": PP_OCR_MODEL_ID,
                "input_path": str(image.resolve()),
                "source_sha256": hashlib.sha256(image.read_bytes()).hexdigest(),
            }
        )
        _wait_for_state(manager, started["task_id"], {"succeeded"})
    finally:
        manager.stop()

    result_name = f"{hashlib.sha256(started['task_id'].encode()).hexdigest()}.json"
    (state_root / "results" / result_name).write_bytes(b"{}")
    reopened = WorkbenchOcrTaskManager(state_root, _registry(tmp_path, worker))
    reopened.start()
    try:
        recovered = reopened.status({"task_id": started["task_id"]})
        assert recovered["state"] == "failed"
        assert recovered["error_code"] == "llm.workbench.ocr.result_corrupt"
        assert recovered["result_available"] is False
    finally:
        reopened.stop()


def test_running_task_fails_without_replay_after_workbench_restart(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    image = tmp_path / "page.png"
    image.write_bytes(b"fixture-image")
    source_sha256 = hashlib.sha256(image.read_bytes()).hexdigest()
    state_root = tmp_path / "ocr-state"
    monkeypatch.setenv("YICHEN_OCR_FIXTURE_SLEEP", "2")
    manager = WorkbenchOcrTaskManager(
        state_root,
        _registry(tmp_path, worker),
        runtime_instance_ref="runtime:first-ocr-instance",
    )
    manager.start()
    started = manager.start_task(
        {
            "request_id": "ocr-request-recovery",
            "model_id": PP_OCR_MODEL_ID,
            "input_path": str(image.resolve()),
            "source_sha256": source_sha256,
        }
    )
    _wait_for_state(manager, started["task_id"], {"running"})
    manager.stop()

    monkeypatch.setenv("YICHEN_OCR_FIXTURE_SLEEP", "0")
    reopened = WorkbenchOcrTaskManager(
        state_root,
        _registry(tmp_path, worker),
        runtime_instance_ref="runtime:second-ocr-instance",
    )
    reopened.start()
    try:
        interrupted = reopened.status({"task_id": started["task_id"]})
        assert interrupted["state"] == "failed"
        assert interrupted["error_code"] == (
            "llm.workbench.ocr.interrupted_by_restart"
        )
        assert interrupted["attempt_count"] == 1
        assert interrupted["result_available"] is False
        replacement = reopened.start_task(
            {
                "request_id": "ocr-request-recovery",
                "model_id": PP_OCR_MODEL_ID,
                "input_path": str(image.resolve()),
                "source_sha256": source_sha256,
            }
        )
        assert replacement["task_id"] != started["task_id"]
        assert _wait_for_state(reopened, replacement["task_id"], {"succeeded"})[
            "state"
        ] == "succeeded"
    finally:
        reopened.stop()


def test_running_task_can_be_cancelled_and_result_stays_unavailable(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    image = tmp_path / "page.png"
    image.write_bytes(b"fixture-image")
    monkeypatch.setenv("YICHEN_OCR_FIXTURE_SLEEP", "2")
    manager = WorkbenchOcrTaskManager(
        tmp_path / "ocr-state",
        _registry(tmp_path, worker),
    )
    manager.start()
    try:
        started = manager.start_task(
            {
                "request_id": "ocr-request-cancel",
                "model_id": PP_OCR_MODEL_ID,
                "input_path": str(image.resolve()),
                "source_sha256": hashlib.sha256(image.read_bytes()).hexdigest(),
            }
        )
        running = _wait_for_state(manager, started["task_id"], {"running"})
        cancelling = manager.cancel(
            {
                "task_id": started["task_id"],
                "expected_revision": running["revision"],
            }
        )
        assert cancelling["state"] == "cancelling"
        cancelled = _wait_for_state(manager, started["task_id"], {"cancelled"})
        assert cancelled["error_code"] == "llm.workbench.ocr.cancelled"
        with pytest.raises(WorkbenchOcrError) as caught:
            manager.result({"task_id": started["task_id"]})
        assert caught.value.code == "llm.workbench.ocr.result_not_ready"
    finally:
        manager.stop()


def test_policy_update_is_revisioned_and_persists(
    tmp_path: Path,
) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    state_root = tmp_path / "ocr-state"
    manager = WorkbenchOcrTaskManager(state_root, _registry(tmp_path, worker))
    manager.start()
    try:
        updated = manager.update_policy(
            {
                "model_id": PP_OCR_MODEL_ID,
                "expected_revision": 1,
                "timeout_ms": 90_000,
                "max_input_bytes": 32 * 1024 * 1024,
                "max_output_bytes": 2 * 1024 * 1024,
                "max_rss_bytes": 2 * 1024 * 1024 * 1024,
            }
        )
        assert updated["policy"]["policy_revision"] == 2
        with pytest.raises(WorkbenchOcrError) as caught:
            manager.update_policy(
                {
                    "model_id": PP_OCR_MODEL_ID,
                    "expected_revision": 1,
                    "timeout_ms": 90_000,
                    "max_input_bytes": 32 * 1024 * 1024,
                    "max_output_bytes": 2 * 1024 * 1024,
                    "max_rss_bytes": 2 * 1024 * 1024 * 1024,
                }
            )
        assert caught.value.code == "llm.workbench.ocr.policy_conflict"
    finally:
        manager.stop()

    reopened = WorkbenchOcrTaskManager(state_root, _registry(tmp_path, worker))
    reopened.start()
    try:
        catalog = reopened.catalog({"checked_at_unix_ms": 10})
        pp = next(model for model in catalog["models"] if model["model_id"] == PP_OCR_MODEL_ID)
        assert pp["policy"]["policy_revision"] == 2
        assert pp["policy"]["timeout_ms"] == 90_000
    finally:
        reopened.stop()


def test_v1_ocr_settings_migrate_enabled_by_default(tmp_path: Path) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    state_root = tmp_path / "ocr-state"
    state_root.mkdir()
    policy = _default_policy().model_dump(mode="json")
    (state_root / "policies.json").write_text(
        json.dumps(
            {
                "schema_version": 1,
                "policies": {
                    PP_OCR_MODEL_ID: policy,
                    DEEPSEEK_OCR_MODEL_ID: policy,
                },
                "default_engine_id": None,
            }
        ),
        encoding="utf-8",
    )
    manager = WorkbenchOcrTaskManager(state_root, _registry(tmp_path, worker))
    manager.start()
    try:
        assert manager.settings_snapshot() == {
            "protocol": OCR_PROTOCOL,
            "revision": 1,
            "enabled": True,
        }
    finally:
        manager.stop()
    persisted = json.loads((state_root / "policies.json").read_text(encoding="utf-8"))
    assert persisted["schema_version"] == 2
    assert persisted["enabled"] is True
    assert persisted["settings_revision"] == 1


def test_retired_deepseek_cpu_policy_migrates_to_gpu_without_execution_alias(
    tmp_path: Path,
) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    state_root = tmp_path / "ocr-state"
    state_root.mkdir()
    retired_policy = _default_policy().model_dump(mode="json")
    retired_policy.update(
        {
            "policy_revision": 7,
            "timeout_ms": 240_000,
            "max_rss_bytes": 4 * 1024 * 1024 * 1024,
        }
    )
    (state_root / "policies.json").write_text(
        json.dumps(
            {
                "schema_version": 2,
                "policies": {
                    PP_OCR_MODEL_ID: _default_policy().model_dump(mode="json"),
                    "deepseek-ocr-cpu-experiment": retired_policy,
                },
                "default_engine_id": "deepseek-ocr-cpu-experiment",
                "settings_revision": 3,
                "enabled": True,
            }
        ),
        encoding="utf-8",
    )
    manager = WorkbenchOcrTaskManager(state_root, _registry(tmp_path, worker))
    manager.start()
    try:
        assert manager.default_engine_snapshot()["default_engine_id"] == (
            DEEPSEEK_OCR_MODEL_ID
        )
        catalog = manager.catalog({"checked_at_unix_ms": 10})
        deepseek = next(
            model
            for model in catalog["models"]
            if model["model_id"] == DEEPSEEK_OCR_MODEL_ID
        )
        assert deepseek["policy"]["policy_revision"] == 7
        assert deepseek["policy"]["timeout_ms"] == 240_000
        assert deepseek["policy"]["max_rss_bytes"] == 16 * 1024**3
    finally:
        manager.stop()

    persisted = json.loads((state_root / "policies.json").read_text(encoding="utf-8"))
    assert set(persisted["policies"]) == {
        PP_OCR_MODEL_ID,
        DEEPSEEK_OCR_MODEL_ID,
    }
    assert persisted["default_engine_id"] == DEEPSEEK_OCR_MODEL_ID


def test_ocr_default_engine_rejects_unavailable_model(tmp_path: Path) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    manager = WorkbenchOcrTaskManager(tmp_path / "ocr-state", _registry(tmp_path, worker))
    manager.start()
    try:
        assert manager.default_engine_snapshot()["default_engine_id"] == PP_OCR_MODEL_ID
        with pytest.raises(WorkbenchOcrError) as caught:
            manager.set_default_engine({"model_id": DEEPSEEK_OCR_MODEL_ID})
        assert caught.value.code == "llm.workbench.ocr.model_unavailable"
        assert manager.default_engine_snapshot()["default_engine_id"] == PP_OCR_MODEL_ID
    finally:
        manager.stop()


def test_disabled_ocr_freezes_chat_route_and_preserves_unicode_hint(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    route_fingerprint = "c" * 64
    forwarded: list[dict[str, object]] = []
    completion_observations: list[tuple[str, str, str]] = []
    completion_seen = threading.Event()

    def resolve_route(_payload: dict[str, object]) -> dict[str, str]:
        return {
            "channel_id": "remote-channel",
            "model_id": "chat-model",
            "definition_fingerprint": route_fingerprint,
        }

    def forward(
        payload: dict[str, object], _cancelled: object
    ) -> dict[str, object]:
        forwarded.append(payload)
        source_sha256 = str(payload["source_sha256"])
        return {
            "request_id": payload["request_id"],
            "source_sha256": source_sha256,
            "model_id": "chat-model",
            "execution_kind": "chat_forward",
            "engine_version": "workbench-chat-forward.v1",
            "model_revision": route_fingerprint,
            "model_digest_sha256": None,
            "dependency_digest_sha256": None,
            "pages": [
                {
                    "page_index": 0,
                    "width": 10,
                    "height": 10,
                    "source_sha256": source_sha256,
                    "text": "转发识别结果",
                    "regions": [],
                    "warnings": ["llm.workbench.ocr.chat_forward"],
                }
            ],
            "wall_time_ms": 1,
            "peak_rss_bytes": None,
        }

    registry = _registry(tmp_path, worker)

    def reject_local_probe(*_args: object, **_kwargs: object) -> object:
        raise AssertionError("disabled OCR must use the frozen chat-forward route")

    monkeypatch.setattr(registry, "probe", reject_local_probe)

    def complete_transport(task_id: str) -> None:
        snapshot = manager.status({"task_id": task_id})
        persisted = manager.result({"task_id": task_id})
        completion_observations.append(
            (task_id, str(snapshot["state"]), str(persisted["execution_kind"]))
        )
        completion_seen.set()

    manager = WorkbenchOcrTaskManager(
        tmp_path / "ocr-state",
        registry,
        chat_route_resolver=resolve_route,
        chat_forward_executor=forward,
        chat_forward_completer=complete_transport,
    )
    image = tmp_path / "page.png"
    image.write_bytes(b"fixture-image")
    hint = "上一页结尾提示一二三四五六七八九十"
    manager.start()
    try:
        manager.update_settings({"expected_revision": 1, "enabled": False})
        started = manager.start_task(
            {
                "request_id": "ocr-forward-route-freeze",
                "input_path": str(image.resolve()),
                "source_sha256": hashlib.sha256(image.read_bytes()).hexdigest(),
                "continuation_hint": hint,
            }
        )
        assert started["execution_kind"] == "chat_forward"
        assert started["frozen_execution"] is None
        assert started["frozen_chat_route"] == {
            "channel_id": "remote-channel",
            "model_id": "chat-model",
            "definition_fingerprint": route_fingerprint,
        }
        completed = _wait_for_state(manager, started["task_id"], {"succeeded"})
        assert completed["frozen_chat_route"] == started["frozen_chat_route"]
        result = manager.result({"task_id": started["task_id"]})
        assert result["execution_kind"] == "chat_forward"
        assert result["pages"][0]["text"] == "转发识别结果"
        assert forwarded[0]["continuation_hint"] == hint
        assert forwarded[0]["route"] == started["frozen_chat_route"]
        assert "config_sha256" not in forwarded[0]
        assert "config_sha256" not in result
        assert "output_sha256" not in result
        assert "resource_limit_enforced" not in result
        assert completion_seen.wait(timeout=1)
        assert completion_observations == [
            (started["task_id"], "succeeded", "chat_forward")
        ]
    finally:
        manager.stop()


def test_chat_forward_transport_release_retries_from_durable_task_after_restart(
    tmp_path: Path,
) -> None:
    state_root = tmp_path / "ocr-state-release-retry"
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    registry = _registry(tmp_path, worker)
    route_fingerprint = "d" * 64
    first_release_attempt = threading.Event()

    def resolve_route(_payload: dict[str, object]) -> dict[str, str]:
        return {
            "channel_id": "remote-channel",
            "model_id": "chat-model",
            "definition_fingerprint": route_fingerprint,
        }

    def forward(payload: dict[str, object], _cancelled: object) -> dict[str, object]:
        source_sha256 = str(payload["source_sha256"])
        return {
            "request_id": payload["request_id"],
            "source_sha256": source_sha256,
            "model_id": "chat-model",
            "execution_kind": "chat_forward",
            "engine_version": "workbench-chat-forward.v1",
            "model_revision": route_fingerprint,
            "model_digest_sha256": None,
            "dependency_digest_sha256": None,
            "pages": [{
                "page_index": 0,
                "width": 10,
                "height": 10,
                "source_sha256": source_sha256,
                "text": "durable before release",
                "regions": [],
                "warnings": ["llm.workbench.ocr.chat_forward"],
            }],
            "wall_time_ms": 1,
            "peak_rss_bytes": None,
        }

    def fail_release(_task_id: str) -> None:
        first_release_attempt.set()
        raise RuntimeError("simulated transport release failure")

    first = WorkbenchOcrTaskManager(
        state_root,
        registry,
        chat_route_resolver=resolve_route,
        chat_forward_executor=forward,
        chat_forward_completer=fail_release,
    )
    image = tmp_path / "release-retry.png"
    image.write_bytes(b"fixture-image")
    first.start()
    try:
        first.update_settings({"expected_revision": 1, "enabled": False})
        started = first.start_task({
            "request_id": "ocr-forward-release-retry",
            "input_path": str(image.resolve()),
            "source_sha256": hashlib.sha256(image.read_bytes()).hexdigest(),
        })
        completed = _wait_for_state(first, started["task_id"], {"succeeded"})
        assert completed["resources_released"] is False
        assert first_release_attempt.wait(timeout=1)
        assert first.health()["status"] == "healthy"
    finally:
        first.stop()

    released = threading.Event()
    second = WorkbenchOcrTaskManager(
        state_root,
        registry,
        chat_forward_completer=lambda _task_id: released.set(),
    )
    second.start()
    try:
        assert released.wait(timeout=1)
        deadline = time.monotonic() + 1
        while time.monotonic() < deadline:
            snapshot = second.status({"task_id": started["task_id"]})
            if snapshot["resources_released"] is True:
                break
            time.sleep(0.01)
        else:
            raise AssertionError("durable OCR transport release was not cleared")
        assert second.result({"task_id": started["task_id"]})["pages"][0][
            "text"
        ] == "durable before release"
    finally:
        second.stop()


def test_failed_chat_forward_is_durable_before_release_and_restart_never_resends(
    tmp_path: Path,
) -> None:
    state_root = tmp_path / "ocr-state-failed-release-retry"
    worker = _fixture_worker(tmp_path / "fixture_ocr_worker.py")
    registry = _registry(tmp_path, worker)
    route_fingerprint = "e" * 64
    forward_calls = 0
    first_release_attempt = threading.Event()

    def resolve_route(_payload: dict[str, object]) -> dict[str, str]:
        return {
            "channel_id": "remote-channel",
            "model_id": "chat-model",
            "definition_fingerprint": route_fingerprint,
        }

    def fail_forward(
        _payload: dict[str, object], _cancelled: object
    ) -> dict[str, object]:
        nonlocal forward_calls
        forward_calls += 1
        raise RuntimeError("llm.test_vision_failed")

    def fail_release(task_id: str) -> None:
        snapshot = first.status({"task_id": task_id})
        assert snapshot["state"] == "failed"
        assert snapshot["error_code"] == "llm.test_vision_failed"
        assert snapshot["resources_released"] is False
        first_release_attempt.set()
        raise RuntimeError("simulated transport release failure")

    first = WorkbenchOcrTaskManager(
        state_root,
        registry,
        chat_route_resolver=resolve_route,
        chat_forward_executor=fail_forward,
        chat_forward_completer=fail_release,
    )
    image = tmp_path / "failed-release-retry.png"
    image.write_bytes(b"fixture-image")
    first.start()
    try:
        first.update_settings({"expected_revision": 1, "enabled": False})
        started = first.start_task({
            "request_id": "ocr-forward-failed-release-retry",
            "input_path": str(image.resolve()),
            "source_sha256": hashlib.sha256(image.read_bytes()).hexdigest(),
        })
        completed = _wait_for_state(first, started["task_id"], {"failed"})
        assert completed["error_code"] == "llm.test_vision_failed"
        assert completed["resources_released"] is False
        assert first_release_attempt.wait(timeout=1)
        assert forward_calls == 1
    finally:
        first.stop()

    released = threading.Event()

    def forbidden_forward(
        _payload: dict[str, object], _cancelled: object
    ) -> dict[str, object]:
        raise AssertionError("durable failed OCR task must not resend the provider")

    second = WorkbenchOcrTaskManager(
        state_root,
        registry,
        chat_forward_executor=forbidden_forward,
        chat_forward_completer=lambda _task_id: released.set(),
    )
    second.start()
    try:
        assert released.wait(timeout=1)
        deadline = time.monotonic() + 1
        while time.monotonic() < deadline:
            snapshot = second.status({"task_id": started["task_id"]})
            if snapshot["resources_released"] is True:
                break
            time.sleep(0.01)
        else:
            raise AssertionError("failed OCR transport release was not cleared")
        assert snapshot["state"] == "failed"
        assert snapshot["error_code"] == "llm.test_vision_failed"
        assert forward_calls == 1
    finally:
        second.stop()


def test_embedded_ocr_manager_does_not_stop_assembly_owned_registry(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    registry = _registry(tmp_path, _fixture_worker(tmp_path / "fixture_ocr_worker.py"))
    original_start = registry.start
    original_stop = registry.stop
    start_calls = 0
    stop_calls = 0

    def record_start() -> None:
        nonlocal start_calls
        start_calls += 1

    def record_stop() -> None:
        nonlocal stop_calls
        stop_calls += 1

    monkeypatch.setattr(registry, "start", record_start)
    monkeypatch.setattr(registry, "stop", record_stop)
    manager = WorkbenchOcrTaskManager(
        tmp_path / "ocr-state",
        registry,
        owns_registry=False,
        frozen_registry=True,
    )
    manager.start()
    manager.stop()
    assert start_calls == 0
    assert stop_calls == 0
    original_start()
    original_stop()


def test_ocr_forward_requires_normal_image_capability() -> None:
    binding = {
        "asset_id": "image-1",
        "handle": {
            "handle_id": "handle-1",
            "kind": "image",
            "mime_type": "image/png",
            "display_name": "page.png",
            "size_bytes": 10,
            "sha256": "a" * 64,
            "expires_at_unix_ms": int(time.time() * 1_000) + 60_000,
        },
    }
    payload = {
        "job_id": "ocr-forward",
        "step_id": "extract",
        "channel_id": "remote-channel",
        "model_id": "chat-model",
        "operation": "chat",
        "required_capabilities": [],
        "input": {
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "extract"},
                        {"type": "asset_ref", "asset_id": "image-1"},
                    ],
                }
            ],
            "asset_bindings": [binding],
        },
    }

    ordinary = JobRequest.model_validate(payload)
    formerly_bypassed = JobRequest.model_validate(
        payload,
        context={"allow_ocr_chat_forward": True},
    )

    assert ordinary.required_capabilities == ["vision_input"]
    assert formerly_bypassed.required_capabilities == ["vision_input"]

    executed = False

    class CaptureProvider:
        def execute(self, request: JobRequest, _model: ModelSpec) -> dict[str, object]:
            nonlocal executed
            executed = bool(request.input.get("asset_bindings"))
            return {"data": {"text": "fixture"}, "artifacts": [], "usage": None}

        def close(self) -> None:
            return

        def abort(self) -> object:
            return None

    channel = ChannelConfig(
        channel_id="remote-channel",
        provider_id="remote-provider",
        adapter="ollama",
        enabled=True,
        base_url="http://127.0.0.1:11434",
        auth_kind="none",
        max_concurrent=1,
        models=[
            ModelSpec(
                model_id="chat-model",
                provider_model="chat-model",
                operations={"chat"},
                capabilities=set(),
            )
        ],
        options={"api_variant": "native"},
    )
    runtime = WorkbenchRuntime(
        RuntimeConfig(worker_threads=1, queue_capacity=2),
        ChannelsConfig(channels=[channel]),
        provider_factory=lambda _channel, _runtime: CaptureProvider(),
    )
    runtime.start()
    try:
        with pytest.raises(RuntimeError, match="llm.workbench.capability_unavailable"):
            runtime.submit(ordinary)
        with pytest.raises(RuntimeError, match="llm.workbench.capability_unavailable"):
            runtime.submit(formerly_bypassed)
        assert executed is False
    finally:
        runtime.stop()


def test_chat_forward_reuses_managed_image_binding_and_ordinary_chat(
    tmp_path: Path,
) -> None:
    from PIL import Image

    data_root = tmp_path / "data"
    managed_input_root = data_root / "ocr_state" / "inputs"
    managed_input_root.mkdir(parents=True)
    source_path = managed_input_root / "managed.png"
    Image.new("RGB", (4, 3), color="white").save(source_path)
    source = source_path.read_bytes()
    captured: list[JobRequest] = []

    def execute_chat(
        request: JobRequest,
        timeout_ms: int,
        cancellation: threading.Event,
    ) -> str:
        assert timeout_ms == 5_000
        assert not cancellation.is_set()
        captured.append(request)
        [resolved] = request.input["_resolved_asset_bindings"]
        assert Path(resolved["sandbox_path"]).read_bytes() == source
        return "fixture transcription"

    result = execute_ocr_chat_forward(
        {
            "task_id": "ocr-managed-chat",
            "request_id": "ocr-managed-chat-request",
            "input_path": str(source_path),
            "source_sha256": hashlib.sha256(source).hexdigest(),
            "source_size_bytes": len(source),
            "continuation_hint": None,
            "timeout_ms": 5_000,
            "route": {
                "channel_id": "remote-channel",
                "model_id": "vision-chat-model",
                "definition_fingerprint": "b" * 64,
            },
        },
        threading.Event(),
        data_root=data_root,
        asset_manager=WorkbenchAssetManager(data_root / "assets"),
        chat_executor=execute_chat,
    )

    assert result["execution_kind"] == "chat_forward"
    assert result["pages"][0]["text"] == "fixture transcription"
    [request] = captured
    assert request.operation.value == "chat"
    assert request.required_capabilities == ["vision_input"]
    assert request.parameters == {
        "response_format": None,
        "tools": None,
        "tool_choice": None,
    }
    assert "asset_ref" in json.dumps(request.input["messages"])
    assert "config_sha256" not in result
    assert "output_sha256" not in result
    assert "resource_limit_enforced" not in result
    assert not any((data_root / "assets" / "inputs").iterdir())


def test_chat_forward_clears_model_defaults_before_ordinary_chat_transport(
    tmp_path: Path,
) -> None:
    from PIL import Image

    data_root = tmp_path / "data"
    managed_input_root = data_root / "ocr_state" / "inputs"
    managed_input_root.mkdir(parents=True)
    source_path = managed_input_root / "managed.png"
    Image.new("RGB", (4, 3), color="white").save(source_path)
    source = source_path.read_bytes()
    asset_manager = WorkbenchAssetManager(data_root / "assets")
    model = ModelSpec(
        model_id="vision-chat-model",
        provider_model="vision-chat-model",
        operations={"chat"},
        default_parameters={
            "temperature": 0.2,
        },
    ).model_copy(
        update={
            # Simulate a legacy model definition that still carries native
            # structure controls and output caps.
            "default_parameters": {
                "temperature": 0.2,
                "response_format": {"type": "json_object"},
                "tools": [
                    {"type": "function", "function": {"name": "legacy"}}
                ],
                "tool_choice": "required",
                "max_tokens": 4096,
                "max_output_tokens": 4096,
                "num_predict": 4096,
            },
        }
    )

    def handler(request: httpx.Request) -> httpx.Response:
        outbound = json.loads(request.content)
        assert outbound["model"] == "vision-chat-model"
        assert outbound["temperature"] == 0.2
        assert all(
            key not in outbound
            for key in (
                "response_format",
                "tools",
                "tool_choice",
                "max_tokens",
                "max_output_tokens",
                "num_predict",
            )
        )
        return httpx.Response(
            200,
            json={
                "choices": [
                    {
                        "message": {
                            "role": "assistant",
                            "content": "fixture transcription",
                        },
                        "finish_reason": "stop",
                    }
                ]
            },
        )

    channel = ChannelConfig(
        channel_id="remote-channel",
        provider_id="remote-provider",
        adapter="openai",
        enabled=True,
        base_url="https://compatible.example/v1",
        auth_kind="bearer",
        api_key="sk-test",
        max_concurrent=1,
        models=[ModelSpec(
            model_id="vision-chat-model",
            provider_model="vision-chat-model",
            operations={"chat"},
        )],
        options={"api_variant": "openai_chat_completions"},
    ).model_copy(update={"models": [model]})
    client = ProviderClient(
        channel,
        RuntimeConfig(),
        transport=httpx.MockTransport(handler),
        asset_manager=asset_manager,
    )

    def execute_chat(
        request: JobRequest,
        timeout_ms: int,
        cancellation: threading.Event,
    ) -> str:
        assert timeout_ms == 5_000
        assert not cancellation.is_set()
        assert request.operation.value == "chat"
        assert request.parameters == {
            "response_format": None,
            "tools": None,
            "tool_choice": None,
        }
        client.bind_asset_context(request)
        response = client.execute(request, model)
        return str(response["data"]["text"])

    try:
        result = execute_ocr_chat_forward(
            {
                "task_id": "ocr-managed-chat-defaults",
                "request_id": "ocr-managed-chat-defaults-request",
                "input_path": str(source_path),
                "source_sha256": hashlib.sha256(source).hexdigest(),
                "source_size_bytes": len(source),
                "continuation_hint": None,
                "timeout_ms": 5_000,
                "route": {
                    "channel_id": "remote-channel",
                    "model_id": "vision-chat-model",
                    "definition_fingerprint": "b" * 64,
                },
            },
            threading.Event(),
            data_root=data_root,
            asset_manager=asset_manager,
            chat_executor=execute_chat,
        )
    finally:
        client.close()

    assert result["execution_kind"] == "chat_forward"
    assert result["pages"][0]["text"] == "fixture transcription"
    assert not any((data_root / "assets" / "inputs").iterdir())


def test_pp_ignores_hint_while_deepseek_receives_it(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    from PIL import Image

    image = tmp_path / "page.asset"
    Image.new("RGB", (10, 10), "white").save(image, format="PNG")
    source_sha256 = hashlib.sha256(image.read_bytes()).hexdigest()
    captured_pp: list[Path] = []
    capability = {
        "availability": "available",
        "engine_version": "fixture-1",
        "model_revision": "fixture-revision",
        "model_digest_sha256": MODEL_DIGEST,
        "dependency_digest_sha256": DEPENDENCY_DIGEST,
    }
    monkeypatch.setattr(ocr_worker, "_capability", lambda *_args: capability)

    def recognize(path: Path) -> tuple[int, int, list, list]:
        captured_pp.append(path)
        assert path.suffix == ".png"
        assert path.read_bytes() == image.read_bytes()
        return 10, 10, [], []

    monkeypatch.setattr(
        ocr_worker,
        "_run_pp",
        recognize,
    )
    invocation = {
        "experiment_id": "pp-hint",
        "input_path": str(image.resolve()),
        "source_sha256": source_sha256,
        "expected_engine_version": "fixture-1",
        "expected_model_revision": "fixture-revision",
        "model_digest_sha256": MODEL_DIGEST,
        "dependency_digest_sha256": DEPENDENCY_DIGEST,
        "max_input_bytes": 1024,
        "continuation_hint": "这段不应进入 PP",
    }
    pp_result = ocr_worker._execute(
        {"engine": ocr_worker.PP_ENGINE, "invocation": invocation},
        True,
    )
    assert pp_result["ok"] is True
    assert pp_result["result"]["source_sha256"] == source_sha256
    assert len(captured_pp) == 1

    prompt: dict[str, str] = {}

    class FakeTorchModule:
        def train(self, _mode: bool) -> "FakeTorchModule":
            return self

        def to(self, **kwargs: object) -> "FakeTorchModule":
            prompt["device"] = str(kwargs["device"])
            return self

        def infer(self, _tokenizer: object, **kwargs: object) -> str:
            assert kwargs["eval_mode"] is True
            assert kwargs["save_results"] is False
            prompt["value"] = str(kwargs["prompt"])
            return "text"

    class FakeAutoModel:
        @staticmethod
        def from_pretrained(*_args: object, **_kwargs: object) -> FakeTorchModule:
            return FakeTorchModule()

    class FakeAutoTokenizer:
        @staticmethod
        def from_pretrained(*_args: object, **_kwargs: object) -> object:
            return object()

    torch_module = types.ModuleType("torch")
    torch_nn_module = types.ModuleType("torch.nn")
    torch_nn_module.Module = FakeTorchModule
    torch_module.bfloat16 = object()
    torch_module.device = lambda value: value
    torch_module.cuda = type(
        "Cuda",
        (),
        {
            "is_available": staticmethod(lambda: True),
            "device_count": staticmethod(lambda: 1),
            "is_bf16_supported": staticmethod(lambda: True),
            "set_device": staticmethod(lambda _device: None),
        },
    )()
    transformers_module = types.ModuleType("transformers")
    transformers_module.AutoModel = FakeAutoModel
    transformers_module.AutoTokenizer = FakeAutoTokenizer
    monkeypatch.setitem(sys.modules, "torch", torch_module)
    monkeypatch.setitem(sys.modules, "torch.nn", torch_nn_module)
    monkeypatch.setitem(sys.modules, "transformers", transformers_module)
    model_dir = tmp_path / "deepseek"
    model_dir.mkdir()
    monkeypatch.setenv("YICHEN_DEEPSEEK_OCR_MODEL_DIR", str(model_dir))
    monkeypatch.setattr(ocr_worker, "_image_size", lambda _path: (10, 10))

    ocr_worker._run_deepseek(image, "上页末尾")

    assert "上页末尾" in prompt["value"]
    assert prompt["device"] == "cuda:0"


def test_pp_accepts_opaque_tiff_as_a_single_page(tmp_path: Path) -> None:
    from PIL import Image

    image = tmp_path / "wrong.jpg"
    Image.new("RGB", (10, 20), "white").save(image, format="TIFF")
    path = ocr_worker._stage_verified_image(tmp_path, image.read_bytes(), ocr_worker.PP_ENGINE)

    assert path.suffix == ".png"
    with Image.open(path) as decoded:
        assert decoded.format == "PNG"
        assert decoded.size == (10, 20)


def test_resource_manager_has_no_direct_ocr_subprocess_bypass() -> None:
    source = (
        PROJECT_ROOT
        / "apps"
        / "yichen-desktop"
        / "src-tauri"
        / "src"
        / "resource_manager.rs"
    ).read_text(encoding="utf-8")

    assert "WorkbenchStage3OcrHost" in source
    assert ".ocr_port_for_actor(person_id)" in source
    assert "SubprocessStage3OcrHost" not in source
    assert "resource_stage3_ocr_worker.py" not in source
    assert "YICHEN_STAGE3_OCR_WORKER" not in source


def test_deepseek_inference_mode_requires_a_torch_module() -> None:
    class FakeTorchModule:
        def __init__(self) -> None:
            self.modes: list[bool] = []

        def train(self, mode: bool = True) -> "FakeTorchModule":
            self.modes.append(mode)
            return self

    model = FakeTorchModule()
    assert _set_torch_inference_mode(model, FakeTorchModule) is model
    assert model.modes == [False]

    with pytest.raises(RuntimeError, match="not a Torch module"):
        _set_torch_inference_mode(object(), FakeTorchModule)


def test_deepseek_dependency_fence_covers_remote_model_imports() -> None:
    assert set(DEEPSEEK_OCR_DEPENDENCY_MODULES) == {
        "torch",
        "torchvision",
        "transformers",
        "PIL",
        "numpy",
        "einops",
        "addict",
        "easydict",
        "requests",
        "tqdm",
        "safetensors",
        "tokenizers",
        "huggingface_hub",
        "accelerate",
        "psutil",
    }
    assert set(ocr_worker.DEEPSEEK_DEPENDENCIES) == set(
        DEEPSEEK_OCR_DEPENDENCY_MODULES
    )


def test_deepseek_grounding_output_is_normalized_without_broken_asset_paths() -> None:
    raw = (
        "# Heading\n"
        "<|ref|>text<|/ref|><|det|>[[1,2,3,4]]<|/det|>body\n"
        "<|ref|>image<|/ref|><|det|>[[5,6,7,8]]<|/det|>\n"
        "a \\coloneqq b"
    )

    normalized = ocr_worker._normalize_deepseek_markdown(raw)

    assert "<|ref|>" not in normalized
    assert "<|det|>" not in normalized
    assert "[image 1]" in normalized
    assert "images/" not in normalized
    assert "a := b" in normalized


def test_deepseek_cuda_oom_has_a_stable_resource_error(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    class FakeCudaOutOfMemoryError(Exception):
        pass

    fake_torch = types.ModuleType("torch")
    fake_torch.OutOfMemoryError = FakeCudaOutOfMemoryError
    fake_torch.cuda = type(
        "Cuda",
        (),
        {"OutOfMemoryError": FakeCudaOutOfMemoryError},
    )()
    monkeypatch.setitem(sys.modules, "torch", fake_torch)

    assert ocr_worker._is_cuda_out_of_memory(FakeCudaOutOfMemoryError()) is True
    assert ocr_worker._is_cuda_out_of_memory(RuntimeError("other")) is False


def test_content_credential_executes_from_managed_model_snapshot(
    tmp_path: Path,
) -> None:
    source = tmp_path / "source-model"
    source.mkdir()
    weights = source / "weights.bin"
    weights.write_bytes(b"trusted-model")
    worker = tmp_path / "worker.py"
    worker.write_text("print('worker')\n", encoding="utf-8")
    store = OcrContentCredentialStore(
        tmp_path / "credentials",
        (
            OcrCredentialSpec(
                model_id=PP_OCR_MODEL_ID,
                model_path_environments=("YICHEN_TEST_MODEL_DIR",),
                revision_environment="YICHEN_TEST_MODEL_REVISION",
                dependency_modules=(),
                configured_model_roots=(source,),
                configured_revision="revision-1",
            ),
        ),
        runtime_paths=(sys.executable, worker),
        check_interval_seconds=3600,
        snapshot_grace_seconds=0,
    )
    try:
        ready = store.prepare_now(PP_OCR_MODEL_ID)
        assert ready.state == "ready"
        assert ready.credential is not None
        credential = ready.credential
        environment = store.execution_environment(credential)
        managed = Path(environment["YICHEN_TEST_MODEL_DIR"])
        assert managed != source.resolve()
        assert (managed / "weights.bin").read_bytes() == b"trusted-model"

        original = weights.stat()
        weights.write_bytes(b"changed-model")
        os.utime(
            weights,
            ns=(original.st_atime_ns, original.st_mtime_ns),
        )
        frozen = store.credential_for_execution(
            PP_OCR_MODEL_ID,
            credential.model_digest_sha256,
            credential.dependency_digest_sha256,
        )
        assert frozen == credential
        assert (managed / "weights.bin").read_bytes() == b"trusted-model"

        os.utime(
            weights,
            ns=(original.st_atime_ns, original.st_mtime_ns + 1_000_000_000),
        )
        store.update_snapshot_pins(
            {(PP_OCR_MODEL_ID, credential.model_digest_sha256)}
        )
        updated = store.prepare_now(PP_OCR_MODEL_ID)
        assert updated.credential is not None
        assert (
            updated.credential.model_digest_sha256
            != credential.model_digest_sha256
        )
        assert (
            store.credential_for_execution(
                PP_OCR_MODEL_ID,
                credential.model_digest_sha256,
                credential.dependency_digest_sha256,
            )
            == credential
        )
        old_snapshot = managed.parent
        store.update_snapshot_pins(set())
        store.prepare_now(PP_OCR_MODEL_ID)
        assert not old_snapshot.exists()
    finally:
        store.stop()


@pytest.mark.skipif(os.name != "nt", reason="Windows extended paths only")
def test_content_credential_normalizes_windows_extended_snapshot_paths(
    tmp_path: Path,
) -> None:
    source = tmp_path / "source-model"
    source.mkdir()
    (source / "weights.bin").write_bytes(b"trusted-model")
    worker = tmp_path / "worker.py"
    worker.write_text("print('worker')\n", encoding="utf-8")
    extended_root = Path(f"\\\\?\\{tmp_path / 'credentials'}")
    store = OcrContentCredentialStore(
        extended_root,
        (
            OcrCredentialSpec(
                model_id=PP_OCR_MODEL_ID,
                model_path_environments=("YICHEN_TEST_MODEL_DIR",),
                revision_environment="YICHEN_TEST_MODEL_REVISION",
                dependency_modules=(),
                configured_model_roots=(source,),
                configured_revision="revision-1",
            ),
        ),
        runtime_paths=(sys.executable, worker),
        check_interval_seconds=3600,
    )
    try:
        ready = store.prepare_now(PP_OCR_MODEL_ID)
        assert ready.state == "ready"
        assert ready.credential is not None
        assert store.validate_binding(ready.credential)
        assert not str(
            store.execution_environment(ready.credential)[
                "YICHEN_TEST_MODEL_DIR"
            ]
        ).startswith(("\\\\?\\", "\\\\.\\"))
        assert (
            store.credential_for_execution(
                PP_OCR_MODEL_ID,
                ready.credential.model_digest_sha256,
                ready.credential.dependency_digest_sha256,
            )
            == ready.credential
        )
    finally:
        store.stop()


def test_dependency_content_change_rotates_only_dependency_credential(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    source = tmp_path / "source-model"
    source.mkdir()
    (source / "weights.bin").write_bytes(b"model")
    packages = tmp_path / "packages"
    dependency = packages / "fixture_ocr_dependency"
    dependency.mkdir(parents=True)
    dependency_file = dependency / "__init__.py"
    dependency_file.write_text("VALUE = 1\n", encoding="utf-8")
    dist_info = packages / "fixture_ocr_dependency-1.0.dist-info"
    dist_info.mkdir()
    (dist_info / "METADATA").write_text(
        "Metadata-Version: 2.1\n"
        "Name: fixture-ocr-dependency\n"
        "Version: 1.0\n",
        encoding="utf-8",
    )
    (dist_info / "top_level.txt").write_text(
        "fixture_ocr_dependency\n",
        encoding="utf-8",
    )
    (dist_info / "RECORD").write_text(
        "fixture_ocr_dependency/__init__.py,,\n"
        "fixture_ocr_dependency-1.0.dist-info/METADATA,,\n"
        "fixture_ocr_dependency-1.0.dist-info/top_level.txt,,\n"
        "fixture_ocr_dependency-1.0.dist-info/RECORD,,\n",
        encoding="utf-8",
    )
    worker = tmp_path / "worker.py"
    worker.write_text("print('worker')\n", encoding="utf-8")
    monkeypatch.syspath_prepend(str(packages))
    importlib.invalidate_caches()

    store = OcrContentCredentialStore(
        tmp_path / "credentials",
        (
            OcrCredentialSpec(
                model_id=PP_OCR_MODEL_ID,
                model_path_environments=("YICHEN_TEST_MODEL_DIR",),
                revision_environment="YICHEN_TEST_MODEL_REVISION",
                dependency_modules=("fixture_ocr_dependency",),
                configured_model_roots=(source,),
                configured_revision="revision-1",
            ),
        ),
        runtime_paths=(sys.executable, worker),
        check_interval_seconds=3600,
    )
    try:
        first = store.prepare_now(PP_OCR_MODEL_ID)
        assert first.credential is not None
        assert first.credential.dependency_versions == {
            "fixture-ocr-dependency": "1.0"
        }
        original_dependency = dependency_file.stat()
        dependency_file.write_text("VALUE = 2\n", encoding="utf-8")
        os.utime(
            dependency_file,
            ns=(
                original_dependency.st_atime_ns,
                original_dependency.st_mtime_ns,
            ),
        )
        with pytest.raises(
            OcrCredentialError,
            match="llm.workbench.ocr.dependency_snapshot_changed",
        ):
            store.verify_execution_content(first.credential)
        os.utime(
            dependency_file,
            ns=(
                original_dependency.st_atime_ns,
                original_dependency.st_mtime_ns + 1_000_000_000,
            ),
        )
        second = store.prepare_now(PP_OCR_MODEL_ID)
        assert second.credential is not None
        assert (
            second.credential.model_digest_sha256
            == first.credential.model_digest_sha256
        )
        assert (
            second.credential.dependency_digest_sha256
            != first.credential.dependency_digest_sha256
        )
    finally:
        store.stop()


def test_explicit_dependency_runtime_is_path_authoritative_and_stable(
    tmp_path: Path,
) -> None:
    source = tmp_path / "source-model"
    source.mkdir()
    (source / "weights.bin").write_bytes(b"model")
    packages = tmp_path / "python-runtime"
    paddle = packages / "paddle"
    paddle.mkdir(parents=True)
    (paddle / "__init__.py").write_text(
        "VERSION = 'fixture'\n",
        encoding="utf-8",
    )
    module_only = packages / "fixture_module_only"
    module_only.mkdir()
    (module_only / "__init__.py").write_text(
        "VALUE = 1\n",
        encoding="utf-8",
    )
    dist_info = packages / "paddlepaddle-3.0.0.dist-info"
    dist_info.mkdir()
    (dist_info / "METADATA").write_text(
        "Metadata-Version: 2.1\n"
        "Name: paddlepaddle\n"
        "Version: 3.0.0\n",
        encoding="utf-8",
    )
    (dist_info / "top_level.txt").write_text(
        "paddle\n",
        encoding="utf-8",
    )
    (dist_info / "RECORD").write_text(
        "paddle/__init__.py,,\n"
        "paddlepaddle-3.0.0.dist-info/METADATA,,\n"
        "paddlepaddle-3.0.0.dist-info/top_level.txt,,\n"
        "paddlepaddle-3.0.0.dist-info/RECORD,,\n",
        encoding="utf-8",
    )
    worker = tmp_path / "worker.py"
    worker.write_text("print('worker')\n", encoding="utf-8")
    initial_sys_path = tuple(sys.path)

    store = OcrContentCredentialStore(
        tmp_path / "credentials",
        (
            OcrCredentialSpec(
                model_id=PP_OCR_MODEL_ID,
                model_path_environments=("YICHEN_TEST_MODEL_DIR",),
                revision_environment="YICHEN_TEST_MODEL_REVISION",
                dependency_modules=("paddle", "fixture_module_only"),
                configured_model_roots=(source,),
                configured_revision="revision-1",
            ),
        ),
        runtime_paths=(sys.executable, worker),
        dependency_sys_paths=(packages,),
        check_interval_seconds=3600,
    )
    try:
        ready = store.prepare_now(PP_OCR_MODEL_ID)
        assert ready.state == "ready"
        assert ready.credential is not None
        assert ready.credential.dependency_distributions == (
            "paddlepaddle",
        )
        assert ready.credential.dependency_versions == {
            "paddlepaddle": "3.0.0"
        }
        assert store.validate_binding(ready.credential)
        repeated = store.prepare_now(PP_OCR_MODEL_ID)
        assert repeated.credential == ready.credential
        assert tuple(sys.path) == initial_sys_path
    finally:
        store.stop()


def test_credential_runtime_drift_and_model_quota_fail_closed(
    tmp_path: Path,
) -> None:
    source = tmp_path / "source-model"
    source.mkdir()
    (source / "weights.bin").write_bytes(b"model-bytes")
    worker = tmp_path / "worker.py"
    worker.write_text("print('worker-v1')\n", encoding="utf-8")
    spec = OcrCredentialSpec(
        model_id=PP_OCR_MODEL_ID,
        model_path_environments=("YICHEN_TEST_MODEL_DIR",),
        revision_environment="YICHEN_TEST_MODEL_REVISION",
        dependency_modules=(),
        configured_model_roots=(source,),
        configured_revision="revision-1",
    )
    store = OcrContentCredentialStore(
        tmp_path / "credentials",
        (spec,),
        runtime_paths=(sys.executable, worker),
        check_interval_seconds=3600,
    )
    try:
        ready = store.prepare_now(PP_OCR_MODEL_ID)
        assert ready.credential is not None
        original_worker = worker.stat()
        worker.write_text("print('worker-v2')\n", encoding="utf-8")
        os.utime(
            worker,
            ns=(original_worker.st_atime_ns, original_worker.st_mtime_ns),
        )
        assert (
            store.credential_for_execution(
                PP_OCR_MODEL_ID,
                ready.credential.model_digest_sha256,
                ready.credential.dependency_digest_sha256,
            )
            == ready.credential
        )
        with pytest.raises(
            OcrCredentialError,
            match="llm.workbench.ocr.dependency_snapshot_changed",
        ):
            store.verify_execution_content(ready.credential)
    finally:
        store.stop()

    quota_root = tmp_path / "quota-credentials"
    interrupted = quota_root / "staging" / "interrupted-import"
    interrupted.mkdir(parents=True)
    (interrupted / "partial.bin").write_bytes(b"partial")
    quota_store = OcrContentCredentialStore(
        quota_root,
        (spec,),
        runtime_paths=(sys.executable, worker),
        max_managed_model_bytes=1,
        check_interval_seconds=3600,
    )
    try:
        unavailable = quota_store.prepare_now(PP_OCR_MODEL_ID)
        assert not interrupted.exists()
        assert unavailable.state == "unavailable"
        assert (
            unavailable.reason_code
            == "llm.workbench.ocr.model_snapshot_quota_exceeded"
        )
    finally:
        quota_store.stop()
