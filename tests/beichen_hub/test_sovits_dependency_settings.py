from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
import io
import json
from pathlib import Path
from threading import Event
from types import SimpleNamespace

import pytest

from core.beichen_hub.application import BeichenApplication
from core.beichen_hub.local_model_management import LocalModelManagementError
from core.beichen_hub.native_frontend import NativePseudoFrontend
from core.beichen_hub.sovits_dependency_settings import SovitsDependencySettings
from core.beichen_hub.sovits_importer import SovitsVoiceImporter
from core.llm_core.local_deploy import sovits
from core.llm_core.local_deploy.sovits_contract import SovitsPaths
from core.llm_core.local_deploy.sovits_runtime import SovitsRuntimeError
from tests.test_sovits_channel import channel, make_package


CHECK = "/api/llm/sovits/dependencies/check"
TOKEN = "synthetic-settings-token"
READY = {"available": True, "modes": ["cpu_fp32", "gpu_fp32", "gpu_fp16"], "missing": [], "code": None}
MISSING = {"available": False, "modes": [], "missing": ["torch", "torchaudio"], "code": "runtime_dependency_missing"}


def _dispatch(monkeypatch, application, method, path, *, token=TOKEN, peer="127.0.0.1", body=None, headers=None):
    frontend = object.__new__(NativePseudoFrontend)
    frontend.application, frontend.host, frontend.access_token = application, "127.0.0.1", TOKEN
    responses = []
    monkeypatch.setattr(frontend, "_json", lambda _handler, data, status=200: responses.append((status, data)))
    encoded = json.dumps(body if body is not None else {}).encode()
    handler = SimpleNamespace(path=path, client_address=(peer, 1), rfile=io.BytesIO(encoded), headers={
        "X-Yichen-Embed-Token": token, "Content-Type": "application/json", "Content-Length": str(len(encoded)),
        **(headers or {}),
    })
    frontend._dispatch(handler, method)
    return responses[0]


def test_only_local_explicit_check_writes_and_saved_receipt_survives_new_application(tmp_path, monkeypatch):
    paths = SovitsPaths(tmp_path / "user", tmp_path / "program")
    private = make_package(paths.model_root, name="own", voice="own-voice")
    old_manifest = (private / "voice.json").read_bytes()
    channels = SimpleNamespace(channels=[channel(voice="own-voice", mode="gpu_fp16", speed=1.25)])
    health_calls = []

    def health_snapshot(*, check_sovits_runtime):
        health_calls.append(check_sovits_runtime)
        return {"channels": {"local_tts": {"status": "ready"}}}

    def make_application():
        application = object.__new__(BeichenApplication)
        application.sovits_paths = paths
        application.sovits_dependency_settings = SovitsDependencySettings(paths)
        application.sovits_importer = SovitsVoiceImporter(paths)
        application.llm_core_runtime = SimpleNamespace(config_store=SimpleNamespace(
            load_channels=lambda: channels, load_channel_templates=lambda: [],
        ), health_snapshot=health_snapshot)
        monkeypatch.setattr(application.sovits_importer, "capabilities", lambda: pytest.fail("GET probed import runtime"))
        monkeypatch.setattr(application.sovits_importer, "status", lambda: {"tasks": [{"state": "preparing"}], "recovery_required": False})
        return application

    calls = []
    results = iter([READY, MISSING])

    def probe(bound_paths):
        assert bound_paths is paths
        calls.append("explicit")
        return next(results)

    monkeypatch.setattr(sovits, "check_runtime_dependencies", probe)
    monkeypatch.setattr(sovits, "runtime_binary_modes", lambda *_: pytest.fail("GET probed runtime modes"))
    app = make_application()
    status, first = _dispatch(monkeypatch, app, "GET", "/api/llm/channels")
    assert status == 200 and first["sovits_dependencies"] is None
    assert first["channels"][0]["local_runtime_binary_modes"] is None
    assert first["runtime"]["channels"]["local_tts"]["status"] == "ready"
    status, imports = _dispatch(monkeypatch, app, "GET", "/api/llm/sovits/imports")
    assert status == 200 and imports["tasks"] == [{"state": "preparing"}]
    assert not imports["capabilities"]["native_pair"]["available"]
    assert not (paths.model_root / ".deps.json").exists()
    for path, options, expected in (
        (CHECK, {"token": "wrong"}, 401),
        (CHECK, {"peer": "10.0.0.12"}, 403),
        (CHECK, {"headers": {"X-Forwarded-For": "127.0.0.1"}}, 403),
        (CHECK, {"headers": {"Origin": "https://foreign.invalid"}}, 403),
        (CHECK + "?python=external", {}, 400),
        (CHECK, {"body": {"path": "external", "available": True}}, 400),
    ):
        assert _dispatch(monkeypatch, app, "POST", path, **options)[0] == expected
    assert calls == []

    assert _dispatch(monkeypatch, app, "POST", CHECK) == (200, {"schema_version": 1, **READY})
    app = make_application()
    status, restored = _dispatch(monkeypatch, app, "GET", "/api/llm/channels")
    assert status == 200 and restored["sovits_dependencies"] == {"schema_version": 1, **READY}
    assert restored["channels"][0]["local_runtime_binary_modes"] == READY["modes"]
    assert restored["channels"][0]["options"] == first["channels"][0]["options"]
    assert health_calls == [False, False] and calls == ["explicit"]
    assert _dispatch(monkeypatch, app, "POST", CHECK) == (200, {"schema_version": 1, **MISSING})
    app = make_application()
    assert app.sovits_dependency_settings.read() == {"schema_version": 1, **MISSING}
    _, imports = _dispatch(monkeypatch, app, "GET", "/api/llm/sovits/imports")
    assert imports["tasks"] == [{"state": "preparing"}] and not imports["capabilities"]["native_pair"]["available"]
    assert calls == ["explicit", "explicit"] and (private / "voice.json").read_bytes() == old_manifest
    assert sorted(item.name for item in paths.model_root.iterdir()) == [".deps.json", "common", "own"]


def test_probe_busy_does_not_block_passive_read_or_write_a_second_result(tmp_path, monkeypatch):
    settings = SovitsDependencySettings(SovitsPaths(tmp_path, tmp_path / "program"))
    started, release = Event(), Event()

    def held(_paths):
        started.set()
        assert release.wait(3)
        return READY

    monkeypatch.setattr(sovits, "check_runtime_dependencies", held)
    with ThreadPoolExecutor(max_workers=1) as pool:
        future = pool.submit(settings.check)
        try:
            assert started.wait(3)
            assert settings.read() is None
            with pytest.raises(LocalModelManagementError) as error:
                settings.check()
            assert error.value.code == "model.dependency_check_busy"
        finally:
            release.set()
        assert future.result(timeout=3) == {"schema_version": 1, **READY}


def test_unknown_probe_and_failed_commit_keep_previous_receipt(tmp_path, monkeypatch):
    paths = SovitsPaths(tmp_path, tmp_path / "program")
    settings = SovitsDependencySettings(paths)
    monkeypatch.setattr(sovits, "check_runtime_dependencies", lambda _: READY)
    settings.check()
    path = paths.model_root / ".deps.json"
    before = path.read_bytes()

    def timeout(_paths):
        raise SovitsRuntimeError("runtime_probe_timeout")

    monkeypatch.setattr(sovits, "check_runtime_dependencies", timeout)
    with pytest.raises(LocalModelManagementError) as error:
        settings.check()
    assert error.value.code == "model.dependency_check_timeout" and path.read_bytes() == before

    def denied(*_):
        raise OSError("private-fixture-path")

    monkeypatch.setattr(sovits, "check_runtime_dependencies", lambda _: MISSING)
    with monkeypatch.context() as scoped:
        scoped.setattr("core.beichen_hub.sovits_dependency_settings.os.replace", denied)
        with pytest.raises(LocalModelManagementError) as error:
            settings.check()
    assert error.value.code == "model.dependency_check_save_failed"
    assert "private-fixture-path" not in str(error.value)
    assert path.read_bytes() == before and list(paths.model_root.iterdir()) == [path]


@pytest.mark.parametrize("raw", [b"{}", b"{" * (40 * 1024 + 1), json.dumps({**READY, "schema_version": True}).encode(),
    json.dumps({**MISSING, "schema_version": 1, "missing": ["C:/private/file"]}).encode()],
    ids=["empty", "oversized", "boolean-version", "unsafe-label"])
def test_malformed_or_oversized_receipt_is_not_a_saved_unlock(tmp_path, monkeypatch, raw):
    paths = SovitsPaths(tmp_path, tmp_path / "program")
    path = paths.data_directory("models", create=True) / ".deps.json"
    path.write_bytes(raw)
    monkeypatch.setattr(sovits, "check_runtime_dependencies", lambda _: pytest.fail("invalid cache started an implicit check"))
    assert SovitsDependencySettings(paths).read() is None
    assert path.read_bytes() == raw


def test_settings_owner_declares_exact_paths_and_source_snapshots():
    from tools.architecture.check_release_schema_matrix import PERSISTENT_CATALOG_PATH, source_snapshot, validate_catalog_coverage, validate_persistent_catalog

    catalog = validate_persistent_catalog(json.loads(PERSISTENT_CATALOG_PATH.read_text(encoding="utf-8")))
    validate_catalog_coverage(catalog)
    owner = next(item for item in catalog["owners"] if item["owner"] == "yichen.models")
    leaf = next(item for item in owner["leaves"] if item["leaf_id"] == "sovits-deps")
    assert leaf["parent"] == "sovits-voice"
    assert leaf["root_binding"]["paths"] == ["models/gpt-sovits-minimal/.deps-{id}.tmp", "models/gpt-sovits-minimal/.deps.json"]
    workspace = Path(__file__).resolve().parents[2]
    for binding in catalog["source_bindings"]:
        if binding["source_id"] in leaf["codec_bindings"]:
            assert source_snapshot(workspace / binding["path"], binding["selector"]) == {
                key: binding[key] for key in ("sha256", "value") if key in binding
            }
