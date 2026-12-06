from __future__ import annotations

import json
import ast
import hashlib
import io
from pathlib import Path
import queue
import shutil
import subprocess
import threading
from types import SimpleNamespace
from types import FunctionType
import wave

import pytest
from pydantic import ValidationError

from core.llm_core.artifacts import ArtifactManager
from core.llm_core.config_store import ConfigStore
from core.llm_core.contracts import ChannelConfig, LLMInput, LLMParameters, LLMRequest, LLMRoute, MediaSettings, Operation, RuntimeConfig
from core.llm_core.local_deploy import sovits
from core.llm_core.local_deploy.sovits_contract import MODES, SHARED_FILES, SovitsPaths, effective_options, resolve_package, scan_voices
from core.llm_core.remote_call.base import ProviderError


def channel(**options):
    return ChannelConfig(channel_id="gpt_sovits_minimal", provider_id="gpt_sovits_minimal", adapter="gpt_sovits_minimal",
                         channel_role="tts", enabled=True, models=[{"model_id": "test", "provider_model": "test",
                         "operations": ["text_to_speech"]}], options=options)


def request(**parameters):
    return LLMRequest(route=LLMRoute(channel_id="gpt_sovits_minimal", model_id="test"),
                      operation=Operation.TEXT_TO_SPEECH, input=LLMInput(text="Synthetic contract test"), parameters=LLMParameters(**parameters))


def make_package(root, name="official", voice="official-base"):
    directory = root / name
    directory.mkdir(parents=True)
    (directory / "GPT.ckpt").write_bytes(b"metadata-only synthetic checkpoint")
    (directory / "SoVITS.pth").write_bytes(b"metadata-only synthetic checkpoint")
    with wave.open(str(directory / "reference.wav"), "wb") as wav:
        wav.setnchannels(1)
        wav.setsampwidth(2)
        wav.setframerate(24000)
        wav.writeframes(b"\x00\x00" * 240)
    make_shared(root / "common")
    manifest = {"schema_version": 2, "backend": "minimal_native", "voice_id": voice,
                "model_version": "v2ProPlus", "display_name": "Synthetic voice",
                "weights": {"gpt": "GPT.ckpt", "sovits": "SoVITS.pth"},
                "reference": {"audio": "reference.wav", "text": "Synthetic", "language": "en"}}
    (directory / "voice.json").write_text(json.dumps(manifest), encoding="utf-8")
    return directory


def make_shared(root):
    for relative in SHARED_FILES:
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"metadata-only shared fixture")


class SyntheticWorker:
    alive = True
    def __init__(self):
        self.closed = False
        self.payloads = []

    def infer(self, payload):
        self.payloads.append(payload)
        with wave.open(payload["output_path"], "wb") as wav:
            wav.setnchannels(1)
            wav.setsampwidth(2)
            wav.setframerate(24000)
            wav.writeframes(b"\x01\x00" * 240)
        return {"ok": True, "voice": payload["package"]["voice"], "effective_options": payload["options"], "effective_mode": payload["options"]["mode"]}

    def close(self):
        self.closed = True


def test_detached_voice_combines_bank_weights_with_sealed_framework_metadata(tmp_path):
    paths = SovitsPaths(tmp_path / "data", tmp_path / "resources",
                        model_asset_root=tmp_path / "model-assets")
    voice = make_package(paths.bundled_root, name="official-base")
    descriptor = paths.framework_bundled_root / "official-base/voice.json"
    descriptor.parent.mkdir(parents=True)
    (voice / "voice.json").rename(descriptor)
    config = paths.framework_bundled_root / "common/g2pw/config.py"
    config.parent.mkdir(parents=True)
    (paths.shared_root / "g2pw/config.py").rename(config)

    assert [row["voice_id"] for row in scan_voices(paths)] == ["official-base"]
    result = resolve_package(paths, "official-base", "cpu_fp32")
    assert result["detached_models"]
    assert Path(result["gpt"]) == voice / "GPT.ckpt"
    files = {Path(item[0]) for item in result["fingerprint"]}
    assert {descriptor, config, paths.shared_root / "g2pw/g2pW.onnx"} <= files


def adapter(tmp_path, monkeypatch, **options):
    paths = SovitsPaths(tmp_path, tmp_path / "readonly-resources")
    root = paths.model_root
    make_package(root)
    make_shared(paths.shared_root)
    result = sovits.GPTSoVITSMinimalAdapter(channel(**options), RuntimeConfig(), ArtifactManager(MediaSettings(artifact_dir=str(tmp_path / "artifacts"))), paths=paths)
    monkeypatch.setattr(result, "_runtime_installed", lambda: True)
    workers = []
    def create():
        worker = SyntheticWorker()
        workers.append(worker)
        return worker
    monkeypatch.setattr(result, "_create_worker", create)
    return result, workers


@pytest.mark.parametrize("mode", MODES)
def test_three_native_modes_pass_exact_parameters_and_reuse_one_worker(tmp_path, monkeypatch, mode):
    instance, workers = adapter(tmp_path, monkeypatch, mode=mode, speed=1.25, temperature=0.7)
    try:
        assert instance.health()["status"] == "not_verified"
        result = instance.execute(request(provider_options={"speed": 1.5}))
        assert result.artifacts[0].sources[0].mime_type == "audio/wav"
        assert result.data["effective_mode"] == mode
        assert workers[0].payloads[0]["options"]["speed"] == 1.5
        assert workers[0].payloads[0]["options"]["temperature"] == 0.7
        assert instance.health()["status"] == "ready"
        instance.execute(request())
        assert len(workers) == 1
    finally:
        instance.close()
    assert workers[0].closed
    assert instance.health()["status"] == "not_verified"


def test_missing_runtime_is_nonretryable_preflight_without_worker_and_recovers(tmp_path, monkeypatch):
    instance, workers = adapter(tmp_path, monkeypatch)
    monkeypatch.setattr(instance, "_runtime_installed", lambda: False)
    try:
        for _ in range(2):
            with pytest.raises(ProviderError) as failure:
                instance.execute(request())
            assert failure.value.error.code == "SOVITS-RUNTIME-MISSING"
            assert failure.value.error.retryable is False
            assert workers == [] and not instance._busy.locked()
            assert instance.health()["status"] == "runtime_missing"
            assert not list(instance.artifacts.artifact_dir.glob("*.wav"))
        monkeypatch.setattr(instance, "_runtime_installed", lambda: True)
        instance.execute(request())
        assert len(workers) == 1 and instance.health()["status"] == "ready"
        assert instance.health()["last_error"] is None
    finally:
        instance.close()


def test_missing_selected_voice_never_chooses_another(tmp_path, monkeypatch):
    instance, workers = adapter(tmp_path, monkeypatch, voice="removed")
    with pytest.raises(ProviderError, match="selected native"):
        instance.execute(request())
    assert not workers


def test_native_pair_and_shared_fingerprint_uses_metadata_without_loading_models(tmp_path):
    directory = make_package(tmp_path)
    result = resolve_package(tmp_path, "official-base", "cpu_fp32")
    files = {Path(item[0]).name for item in result["fingerprint"]}
    assert {"GPT.ckpt", "SoVITS.pth", "config.json", "tokenizer.json"} <= files
    (tmp_path / "common/bert/tokenizer.json").write_bytes(b"changed tokenizer")
    assert resolve_package(tmp_path, "official-base", "cpu_fp32")["fingerprint"] != result["fingerprint"]
    (tmp_path / "common/bert/tokenizer.json").unlink()
    with pytest.raises(ValueError, match="resources are missing"):
        resolve_package(tmp_path, "official-base", "cpu_fp32")


def test_duplicate_ids_and_path_escape_fail_closed(tmp_path):
    root = tmp_path / "models"
    package = make_package(root)
    with pytest.raises(ValueError):
        resolve_package(root, "official-base", "cpu_fp32", {"audio": "../outside.wav", "text": "x"})
    make_package(root, name="duplicate")
    assert all(row["status"] == "duplicate_id" for row in scan_voices(root))
    with pytest.raises(ValueError, match="duplicate"):
        resolve_package(root, "official-base", "cpu_fp32")
    assert package.is_dir()


def test_bundled_licenses_are_not_voices_and_files_are_retained(tmp_path):
    paths = SovitsPaths(tmp_path / "data", tmp_path / "resources")
    make_package(paths.bundled_root)
    notice = paths.bundled_root / "licenses/gpt/LICENSE.txt"
    notice.parent.mkdir(parents=True)
    notice.write_bytes(b"synthetic retained license")
    before = notice.stat()
    (paths.bundled_root / "broken-voice").mkdir()
    assert {row["voice_id"]: row["status"] for row in scan_voices(paths)} == {
        "official-base": "not_verified", "broken-voice": "needs_preparation"}
    assert notice.read_bytes() == b"synthetic retained license"
    assert notice.stat().st_mtime_ns == before.st_mtime_ns


@pytest.mark.parametrize("layout", ["data", "flat"])
@pytest.mark.parametrize("valid", [True, False])
def test_licenses_named_user_voice_packages_remain_visible(tmp_path, layout, valid):
    paths = SovitsPaths(tmp_path / "data", tmp_path / "resources")
    root = paths.model_root if layout == "data" else tmp_path / "standalone"
    if valid:
        make_package(root, name="licenses", voice="licenses")
    else:
        (root / "licenses").mkdir(parents=True)
    rows = scan_voices(paths if layout == "data" else root)
    assert len(rows) == 1
    assert rows[0]["voice_id"] == "licenses"
    assert rows[0]["status"] == ("not_verified" if valid else "needs_preparation")
    assert (root / "licenses").is_dir()


@pytest.mark.parametrize("options", [{"mode": "gpu_fp8"}, {"top_k": 101}, {"model_root": "C:/private"}, {"speed": float("nan")}, {"num_threads": 0}])
def test_unsupported_and_unsafe_options_rejected(options):
    with pytest.raises(ValidationError):
        channel(**options)


def test_no_credential_or_remote_url_allowed():
    data = channel().model_dump()
    with pytest.raises(ValidationError):
        ChannelConfig.model_validate({**data, "auth_kind": "bearer"})
    with pytest.raises(ValidationError):
        ChannelConfig.model_validate({**data, "base_url": "https://example.com"})


def test_changed_files_invalidate_health_and_retire_worker(tmp_path, monkeypatch):
    instance, workers = adapter(tmp_path, monkeypatch)
    try:
        instance.execute(request())
        model = instance.paths.model_root / "official/GPT.ckpt"
        model.write_bytes(b"changed-model")
        assert instance.health()["status"] == "not_verified"
        instance.execute(request())
        assert len(workers) == 2 and workers[0].closed
    finally:
        instance.close()


def test_config_store_restart_roundtrip_and_old_channel_preserved(tmp_path):
    original = {"channel_id": "local_tts", "provider_id": "local", "adapter": "local_placeholder", "channel_role": "tts", "enabled": False, "models": []}
    (tmp_path / "channels.json").write_text(json.dumps({"schema_version": "1.0", "channels": [original]}))
    store = ConfigStore(tmp_path)
    original_loaded = store.load_channels().channels[0].model_dump()
    configured = channel(mode="gpu_fp16", voice="custom", references={"custom": {"audio": "ref.wav", "text": "reference", "language": "en"}}, speed=1.1)
    store.add_channel(configured)
    loaded = ConfigStore(tmp_path).load_channels()
    assert loaded.channels[0].model_dump() == original_loaded
    assert loaded.channels[1].options == configured.options


def test_native_first_class_top_p_and_top_k_are_effective():
    _, options, _ = effective_options(channel(top_k=11), request(top_p=0.9))
    assert options.top_k == 11 and options.top_p == 0.9


@pytest.mark.parametrize("mode", ["cpu_int8_mixed", "cpu_int4"])
def test_legacy_sovits_config_is_readable_but_never_executable(tmp_path, monkeypatch, mode):
    other = {"channel_id": "local_tts", "provider_id": "local", "adapter": "local_placeholder",
             "channel_role": "tts", "enabled": False, "models": []}
    legacy = channel().model_dump(mode="json")
    legacy["options"].update(mode=mode, noise_scale=0.5)
    (tmp_path / "channels.json").write_text(json.dumps({"schema_version": "1.0", "channels": [other, legacy]}))
    loaded = ConfigStore(tmp_path).load_channels()
    assert loaded.channels[0].channel_id == "local_tts"
    assert loaded.channels[1].options["mode"] == mode
    assert "noise_scale" not in loaded.channels[1].options
    instance, workers = adapter(tmp_path, monkeypatch, mode=mode)
    with pytest.raises(ProviderError):
        instance.execute(request())
    assert not workers and not instance._busy.locked()
    assert "noise_scale" not in channel(mode="cpu_fp32").options


def test_busy_and_receipt_mismatch_do_not_publish_artifact(tmp_path, monkeypatch):
    instance, workers = adapter(tmp_path, monkeypatch)
    instance._busy.acquire()
    with pytest.raises(ProviderError, match="previous inference"):
        instance.execute(request())
    instance._busy.release()
    worker = SyntheticWorker()
    original = worker.infer
    def wrong(payload):
        receipt = original(payload)
        receipt["effective_mode"] = "gpu_fp16"
        return receipt
    worker.infer = wrong
    monkeypatch.setattr(instance, "_create_worker", lambda: worker)
    with pytest.raises(ProviderError, match="did not match"):
        instance.execute(request())
    assert worker.closed
    assert list((tmp_path / "artifacts").glob("*.wav")) == []


@pytest.mark.parametrize("host,peer,payload,headers,expected,code", [
    ("127.0.0.1", "127.0.0.1", {}, {}, 401, None),
    ("0.0.0.0", "127.0.0.1", {}, {"X-Yichen-Embed-Token": "local-token"}, 403, "model.local_desktop_required"),
    ("127.0.0.1", "192.0.2.1", {}, {"X-Yichen-Embed-Token": "local-token"}, 403, "model.local_desktop_required"),
    ("127.0.0.1", "127.0.0.1", {"path": "C:/"}, {"X-Yichen-Embed-Token": "local-token"}, 400, "model.directory_request_invalid"),
    ("127.0.0.1", "127.0.0.1", {}, {"X-Yichen-Embed-Token": "local-token", "X-Forwarded-For": "192.0.2.1"}, 403, "model.local_desktop_required"),
], ids=["missing-token", "non-loopback-host", "remote-peer", "host-path-payload", "forwarded-peer"])
def test_model_directory_management_is_native_only(monkeypatch, host, peer, payload, headers, expected, code):
    from core.beichen_hub.native_frontend import NativePseudoFrontend
    frontend = object.__new__(NativePseudoFrontend)
    frontend.host, frontend.access_token = host, "local-token"
    frontend.embedded = True
    responses = []
    monkeypatch.setattr(frontend, "_json", lambda handler, data, status=200: responses.append((status, data)))
    body = json.dumps(payload).encode("utf-8")
    handler = SimpleNamespace(path="/api/llm/sovits/open-model-directory", client_address=(peer, 1),
                              headers={"Content-Type": "application/json", "Content-Length": str(len(body)), **headers},
                              rfile=io.BytesIO(body))
    frontend._dispatch(handler, "POST")
    assert responses[0][0] == expected
    if code is not None:
        assert responses[0][1]["error"] == code


def test_model_directory_projection_contains_no_absolute_paths(tmp_path, monkeypatch):
    from core.beichen_hub.application import BeichenApplication
    from core.llm_core.local_deploy import sovits_contract
    root = tmp_path / "model-root"
    make_package(root)
    monkeypatch.setattr(sovits_contract, "scan_voices", lambda path: scan_voices(root))
    app = object.__new__(BeichenApplication)
    app.sovits_paths = SovitsPaths(tmp_path, tmp_path / "readonly-resources")
    payload = app._llm_channel_payload(channel())
    assert payload["display_name"] == "GPT-SoVITS Minimal Native Inference"
    assert payload["local_voice_catalog"][0]["reference"]["audio"] == "reference.wav"
    assert str(tmp_path) not in json.dumps(payload)


def test_cancellation_retires_worker_and_rejects_late_audio(tmp_path, monkeypatch):
    instance, _ = adapter(tmp_path, monkeypatch)
    started, cancelled = threading.Event(), threading.Event()
    worker = SyntheticWorker()
    original = worker.infer
    def blocked(payload):
        started.set()
        assert cancelled.wait(3)
        return original(payload)
    worker.infer = blocked
    worker.close = cancelled.set
    monkeypatch.setattr(instance, "_create_worker", lambda: worker)
    errors = []
    def run():
        try:
            instance.execute(request())
        except ProviderError as exc:
            errors.append(exc.error.code)
    thread = threading.Thread(target=run)
    thread.start()
    assert started.wait(3)
    instance.close()
    thread.join(3)
    assert not thread.is_alive()
    assert errors == ["SOVITS-CANCELLED"]
    assert list((tmp_path / "artifacts").glob("*.wav")) == []


def test_timeout_releases_slot_for_next_request(tmp_path, monkeypatch):
    instance, _ = adapter(tmp_path, monkeypatch)
    worker = SyntheticWorker()
    def timed_out(payload):
        raise queue.Empty
    worker.infer = timed_out
    monkeypatch.setattr(instance, "_create_worker", lambda: worker)
    with pytest.raises(ProviderError) as raised:
        instance.execute(request())
    assert raised.value.error.code == "SOVITS-TIMEOUT"
    assert worker.closed and not instance._busy.locked()
    monkeypatch.setattr(instance, "_create_worker", SyntheticWorker)
    try:
        assert instance.execute(request()).artifacts
    finally:
        instance.close()


@pytest.mark.parametrize("mode", ["cpu_fp32"])
def test_cpu_mode_forces_auxiliary_sessions_off_cuda(mode):
    from core.llm_core.local_deploy.sovits_worker import strict_session_factory
    captured = []
    session = SimpleNamespace(disable_fallback=lambda: captured.append("disabled"), get_providers=lambda: ["CPUExecutionProvider"])
    def create(*args, **kwargs):
        captured.append(kwargs)
        return session
    ort = SimpleNamespace(InferenceSession=create, SessionOptions=SimpleNamespace)
    factory, sessions = strict_session_factory(ort, mode, 3)
    factory("model.onnx", providers=["CUDAExecutionProvider", "CPUExecutionProvider"])
    assert captured[0]["providers"] == ["CPUExecutionProvider"]
    assert captured[0]["sess_options"].intra_op_num_threads == 3
    assert captured[1] == "disabled"
    assert sessions == [(session, False)]


def test_gpu_session_rejects_constructor_fallback_but_allows_deliberate_cpu():
    from core.llm_core.local_deploy.sovits_worker import strict_session_factory
    session = SimpleNamespace(disable_fallback=lambda: None, get_providers=lambda: ["CPUExecutionProvider"])
    ort = SimpleNamespace(InferenceSession=lambda *a, **k: session, SessionOptions=SimpleNamespace)
    factory, sessions = strict_session_factory(ort, "gpu_fp16", 4)
    with pytest.raises(RuntimeError, match="cuda_session_fell_back"):
        factory("model.onnx", providers=[("CUDAExecutionProvider", {}), "CPUExecutionProvider"])
    assert not sessions
    assert factory("auxiliary.onnx", providers=["CPUExecutionProvider"]) is session


def test_host_roots_survive_runtime_reload_without_resource_writes(tmp_path):
    from core.llm_core.contracts import DebugConfig
    from core.llm_core.runtime import LLMCoreRuntime
    data, resource = tmp_path / "data", tmp_path / "resources"
    data.mkdir()
    resource.mkdir()
    config = data / "config/llm_core"
    config.mkdir(parents=True)
    media = MediaSettings(artifact_dir=str(data / "artifacts"), allowed_local_roots=[str(data)])
    (config / "runtime.json").write_text(RuntimeConfig(media=media).model_dump_json())
    (config / "debug.json").write_text(DebugConfig(console=False, jsonl_path=None).model_dump_json())
    (config / "channels.json").write_text(json.dumps({"schema_version": "1.0", "channels": [channel().model_dump(mode="json")]}))
    paths = SovitsPaths(data, resource)
    runtime = LLMCoreRuntime(config, sovits_paths=paths)
    try:
        before = runtime.manager._adapters["gpt_sovits_minimal"]
        runtime.reload_repair()
        after = runtime.manager._adapters["gpt_sovits_minimal"]
        assert before is not after and after.paths is paths
        assert after.paths.model_root == data / "models/gpt-sovits-minimal"
        assert after.paths.runtime_root == resource / "runtime/gpt-sovits-minimal"
        assert not list(resource.iterdir())
    finally:
        runtime.manager.close()


def test_unconfigured_host_roots_never_fall_back_to_source_tree(tmp_path):
    instance = sovits.GPTSoVITSMinimalAdapter(channel(), RuntimeConfig(), ArtifactManager(MediaSettings(artifact_dir=str(tmp_path))))
    assert instance.health()["status"] == "runtime_missing"
    with pytest.raises(ProviderError) as raised:
        instance.execute(request())
    assert raised.value.error.code == "SOVITS-CONFIG"


def test_model_directory_open_uses_host_data_root(tmp_path, monkeypatch):
    from core.beichen_hub.native_frontend import NativePseudoFrontend
    import sys
    frontend = object.__new__(NativePseudoFrontend)
    frontend.host, frontend.access_token, frontend.embedded = "127.0.0.1", "local-token", True
    paths = SovitsPaths(tmp_path, tmp_path / "readonly-resources")
    frontend.application = SimpleNamespace(sovits_paths=paths)
    opened, responses = [], []
    monkeypatch.setattr(frontend, "_json", lambda handler, data, status=200: responses.append((status, data)))
    if sys.platform == "win32":
        monkeypatch.setattr(sovits.os, "startfile", opened.append)
    else:
        monkeypatch.setattr(subprocess, "Popen", lambda argv: opened.append(argv[-1]))
    handler = SimpleNamespace(path="/api/llm/sovits/open-model-directory", client_address=("127.0.0.1", 1),
                              headers={"Content-Type": "application/json", "Content-Length": "2", "X-Yichen-Embed-Token": "local-token"},
                              rfile=io.BytesIO(b"{}"))
    frontend._dispatch(handler, "POST")
    assert responses == [(200, {"opened": True})]
    assert opened == [str(paths.model_root)]
    assert not paths.resource_root.exists()


def test_model_parent_reparse_point_rejected(tmp_path, monkeypatch):
    import stat
    paths = SovitsPaths(tmp_path, tmp_path / "resources")
    (tmp_path / "models").mkdir()
    original = Path.lstat
    def linked(path, *args, **kwargs):
        result = original(path, *args, **kwargs)
        if path == tmp_path / "models":
            return SimpleNamespace(st_mode=result.st_mode, st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT)
        return result
    monkeypatch.setattr(Path, "lstat", linked)
    with pytest.raises(ValueError, match="must not contain links"):
        paths.data_directory("models", create=True)


def test_worker_launch_uses_standalone_python_private_cache_and_no_secrets(tmp_path, monkeypatch):
    runtime, cache = tmp_path / "runtime", tmp_path / "cache"
    executable = runtime / ("python-runtime/python.exe" if sovits.os.name == "nt" else "python-runtime/bin/python3")
    executable.parent.mkdir(parents=True)
    executable.write_bytes(b"synthetic-not-executed")
    (runtime / "minimal").mkdir()
    (runtime / "minimal/run_inference.py").write_text("# synthetic")
    captured = {}
    def start(argv, **kwargs):
        captured.update(argv=argv, **kwargs)
        return SimpleNamespace(stdin=io.StringIO(), stdout=io.StringIO(), poll=lambda: 0, wait=lambda timeout: 0)
    monkeypatch.setattr(sovits.subprocess, "Popen", start)
    monkeypatch.setenv("USER_API_KEY", "must-not-leak")
    monkeypatch.setenv("TORCHINDUCTOR_CACHE_DIR", "unowned-global-cache")
    for name in ("USERNAME", "USER", "LOGNAME", "LNAME"):
        monkeypatch.delenv(name, raising=False)
    worker = sovits.SovitsProcess(runtime, cache)
    worker.close()
    assert captured["argv"][:3] == [str(executable), "-I", "-B"]
    assert captured["argv"][3:5] == ["-X", "utf8=1"]
    assert "USER_API_KEY" not in captured["env"]
    assert captured["env"]["NUMBA_CACHE_DIR"] == str(cache)
    assert captured["env"]["TORCHINDUCTOR_CACHE_DIR"] == str(cache / "torch-inductor")
    assert not {"USERNAME", "USER", "LOGNAME", "LNAME"} & captured["env"].keys()
    assert captured["env"]["NLTK_DATA"] == str(runtime / "nltk_data")


@pytest.mark.parametrize("name", ["english", "g2pw.g2pw"])
def test_frozen_frontend_adapter_never_reads_pickle_or_executes_dictionary(name, monkeypatch):
    from core.llm_core.local_deploy import sovits_worker as worker
    source = b'''import pickle
def cache_dict(value, path):
    pickle.dump(value, path)
def get_dict():
    return pickle.load("untrusted")
def get_namedict():
    return pickle.load("untrusted")
def read_dict():
    return eval("__import__('os').system('never execute')")
'''
    monkeypatch.setitem(worker.FRONTEND_SOURCES, name, ("synthetic.py", hashlib.sha256(source).hexdigest()))
    code = worker.safe_frontend_code(source, "synthetic.py", name)
    functions = {item.co_name: item for item in code.co_consts if hasattr(item, "co_name")}
    expected = {"hello": ["HH"]}
    scope = {"read_dict_new": lambda: expected, "hot_reload_hot": lambda value: value,
             "read_dict": lambda: expected, "_safe_literal_eval": ast.literal_eval}
    assert FunctionType(functions["get_dict"], scope)() == expected
    assert FunctionType(functions["cache_dict"], scope)("untrusted") is None
    if name == "english":
        assert FunctionType(functions["get_namedict"], scope)() == {}
    with pytest.raises((ValueError, SyntaxError)):
        FunctionType(functions["read_dict"], scope)()
    with pytest.raises(RuntimeError, match="unreviewed_frontend_version"):
        worker.safe_frontend_code(source + b"# changed", "synthetic.py", name)


def test_worker_is_explicit_frozen_data_not_a_main_runtime_import():
    from core.llm_core.local_deploy import sovits_worker
    from core.llm_core.local_deploy.sovits_contract import SAFE_FAILURES
    assert sovits_worker.SAFE_FAILURES == SAFE_FAILURES
    root = Path(__file__).resolve().parents[1]
    spec = (root / "tools/sidecar/beichen-sidecar.spec").read_text()
    assert '(str(project_root / "core/llm_core/local_deploy/sovits_worker.py"), "core/llm_core/local_deploy")' in spec
    assert 'filter=lambda name: name != "core.llm_core.local_deploy.sovits_worker"' in spec
    assert "from .sovits_worker import" not in Path(sovits.__file__).read_text()

