from __future__ import annotations

from dataclasses import replace
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
from types import SimpleNamespace

import pytest

from core.beichen_hub import BeichenApplication, LLMCoreMaintenanceConfig
from core.beichen_hub import sovits_importer as importer
from core.beichen_hub import sovits_importer_worker as importer_worker
from core.beichen_hub.sidecar import SidecarRoots
from core.beichen_hub import sidecar as sidecar_entry
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.llm_core.artifacts import ArtifactManager
from core.llm_core.contracts import MediaSettings, RuntimeConfig
from core.llm_core.local_deploy import sovits, sovits_worker as worker
from core.llm_core.local_deploy.sovits_contract import SovitsPaths
from core.llm_core.local_deploy.sovits_native_weights import safe_torch_version
from core.llm_core.local_deploy.sovits_runtime import SovitsRuntimeError, SovitsStartupBinding, select_environment, select_import_environment
from tests.test_sovits_channel import channel


def _write_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value), encoding="utf-8")


@pytest.fixture
def managed(tmp_path):
    installation = tmp_path / "installation"
    resources = installation / "runtime/beichen-sidecar/_internal"
    resources.mkdir(parents=True)
    build = "b" * 64
    _write_json(installation / "yichen-release-manifest.json", {"build_id": build, "version": "0.1.0"})
    archive = {"name": "synthetic-python.zip", "url": "https://www.python.org/synthetic-never-requested.zip",
               "size_bytes": 1, "sha256": "a" * 64}
    families = [{"family": family, "admission": "admitted", "blockers": [], "supported_program": ">=0.1.0, <0.2.0",
                 "python_abi": "cp310", "python": {"archive": archive, "executable": "python.exe", "expanded_size_bytes": 1, "license": "synthetic"},
                 "wheels": [{"distribution": name, "version": version} for name in ("torch", "torchaudio")], "consumers": ["sovits"]}
                for family, version in (("cpu", "2.10.0+cpu"), ("shared-gpu", "2.10.0+cu130"))]
    lock_path = installation / "runtime/maintenance/dependencies.json"
    _write_json(lock_path, {"schema_version": 1, "platform": "windows-x86_64", "families": families})
    lock_hash = hashlib.sha256(lock_path.read_bytes()).hexdigest()
    digest = hashlib.sha256(str(installation).lower().encode("utf-8")).hexdigest()
    state = installation.parent / ("yc-" + digest[:12])
    _write_json(state / "owner.json", {"schema_version": 1, "installation_root": str(installation), "base_build_id": build})
    base = state / "deps/py" / ("p-" + archive["sha256"][:12] + "-" + "e" * 12)
    base.mkdir(parents=True)
    (base / "python.exe").write_bytes(b"synthetic base Python is never executed")
    _write_json(state / "deps/py/index" / (archive["sha256"] + ".json"), {
        "root_name": base.name, "archive_sha256": archive["sha256"],
        "python_sha256": hashlib.sha256((base / "python.exe").read_bytes()).hexdigest(),
    })
    records = {}
    for family in families:
        env_id = ("c-" if family["family"] == "cpu" else "g-") + lock_hash[:12] + "-" + "a" * 12
        directory = state / "deps/env" / env_id
        python = directory / "Scripts/python.exe"
        python.parent.mkdir(parents=True)
        python.write_bytes(b"synthetic venv Python is never executed")
        site = directory / "Lib/site-packages"
        site.mkdir(parents=True)
        record = {"env_id": env_id, "family": family["family"], "lock_sha256": lock_hash,
                  "python_executable": str(python), "site_packages": str(site), "python_sha256": hashlib.sha256(python.read_bytes()).hexdigest(),
                  "supported_program": family["supported_program"], "packages": family["wheels"]}
        _write_json(directory / "ready.json", record)
        records[family["family"]] = record
    paths = SovitsPaths(tmp_path / "data", resources)
    paths.data_root.mkdir()
    runtime = paths.runtime_root
    (runtime / "minimal").mkdir(parents=True)
    (runtime / "minimal/run_inference.py").write_bytes(b"synthetic reviewed-source placeholder is never executed")
    _write_json(runtime / "runtime.json", {"schema_version": 2, "backend": "minimal_native", "torch_version": "2.10.0+cpu",
                                          "capabilities": {"binary_modes": ["cpu_fp32"], "gpu_binary_available": False}})
    legacy_python = runtime / ("python-runtime/python.exe" if os.name == "nt" else "python-runtime/bin/python3")
    legacy_python.parent.mkdir(parents=True)
    legacy_python.write_bytes(b"synthetic legacy CPU is never executed")
    snapshot = {"schema_version": 1, "installation_root": str(installation), "program_build_id": build, "cpu": None, "gpu": None}
    return SimpleNamespace(paths=paths, snapshot=snapshot, records=records, state=state, base=base, legacy=legacy_python)


def _bound(fixture, *, cpu=False, gpu=False):
    value = {**fixture.snapshot, "cpu": fixture.records["cpu"] if cpu else None, "gpu": fixture.records["shared-gpu"] if gpu else None}
    binding = SovitsStartupBinding.read(json.dumps(value), fixture.paths.resource_root)
    assert binding.error is None
    return replace(fixture.paths, runtime_binding=binding)


@pytest.mark.parametrize("raw_kind", ["omitted", "empty"])
def test_cpu_keeps_safe_legacy_when_no_shared_environment_was_selected(managed, raw_kind):
    paths = (replace(managed.paths, runtime_binding=SovitsStartupBinding.read(None, managed.paths.resource_root))
             if raw_kind == "omitted" else _bound(managed))
    selected = select_environment(paths, "cpu_fp32")
    assert selected.python_executable == managed.legacy and not selected.managed
    assert selected.family == "cpu" and selected.torch_version == "2.10.0+cpu"
    for mode in ("gpu_fp32", "gpu_fp16"):
        with pytest.raises(SovitsRuntimeError, match="runtime_environment_missing"):
            select_environment(paths, mode)


def test_all_modes_and_import_use_one_immutable_managed_environment(managed, monkeypatch):
    paths = _bound(managed, cpu=True, gpu=True)
    expected_gpu = Path(managed.records["shared-gpu"]["python_executable"])
    _write_json(managed.state / "deps/cpu.json", {"pending": {"python_executable": "never-read"}})
    monkeypatch.setenv("YICHEN_DEPENDENCY_SNAPSHOT", "untrusted-parent-value-never-read")
    with monkeypatch.context() as patch:
        patch.setattr(Path, "read_text", lambda *_, **__: pytest.fail("selection must not reread pending, ready or environment text"))
        assert select_environment(paths, "cpu_fp32").python_executable == expected_gpu
        assert select_environment(paths, "gpu_fp32").python_executable == expected_gpu
        assert select_environment(paths, "gpu_fp16").python_executable == expected_gpu
        assert select_import_environment(paths).python_executable == expected_gpu
    assert sovits.runtime_binary_modes(paths) == ["cpu_fp32", "gpu_fp32", "gpu_fp16"]


@pytest.mark.skipif(os.name != "nt", reason="Rust canonical Windows paths are verbatim")
def test_rust_verbatim_installation_uses_its_exact_state_digest_and_index(managed):
    installation = "\\\\?\\" + managed.snapshot["installation_root"]
    digest = hashlib.sha256(installation.lower().encode("utf-8")).hexdigest()
    state = Path(installation).parent / ("yc-" + digest[:12])
    assert os.path.samefile(state.parent, managed.state.parent) and not state.exists()
    shutil.copytree(managed.state, state)
    _write_json(state / "owner.json", {"schema_version": 1, "installation_root": installation, "base_build_id": managed.snapshot["program_build_id"]})
    original = managed.records["cpu"]
    record = {**original,
              "python_executable": str(state / Path(original["python_executable"]).relative_to(managed.state)),
              "site_packages": str(state / Path(original["site_packages"]).relative_to(managed.state))}
    _write_json(Path(record["python_executable"]).parent.parent / "ready.json", record)
    snapshot = {**managed.snapshot, "installation_root": installation, "cpu": record}
    binding = SovitsStartupBinding.read(json.dumps(snapshot), managed.paths.resource_root)
    assert binding.error is None
    selected = select_environment(replace(managed.paths, runtime_binding=binding), "cpu_fp32")
    assert selected.python_executable == Path(record["python_executable"])
    assert os.path.samefile(selected.base_root.parent, state / "deps/py")


@pytest.mark.parametrize("change", ["python_hash", "lock_hash", "package_version", "audio_build", "ready", "site_scope", "program", "owner"])
def test_tampered_snapshot_never_becomes_a_legacy_fallback(managed, change):
    value = {**managed.snapshot, "cpu": dict(managed.records["cpu"])}
    record = value["cpu"]
    if change == "python_hash":
        record["python_sha256"] = "0" * 64
    elif change == "lock_hash":
        record["lock_sha256"] = "0" * 64
    elif change == "package_version":
        record["packages"] = [{"distribution": "torch", "version": "2.10.0"}]
    elif change == "audio_build":
        record["packages"] = [record["packages"][0], {"distribution": "torchaudio", "version": "2.10.0+cu128"}]
    elif change == "ready":
        ready = Path(record["python_executable"]).parent.parent / "ready.json"
        _write_json(ready, {**record, "supported_program": "different"})
    elif change == "site_scope":
        record["site_packages"] = str(managed.base)
    elif change == "program":
        value["program_build_id"] = "c" * 64
    else:
        _write_json(managed.state / "owner.json", {"schema_version": 1, "installation_root": "wrong"})
    binding = SovitsStartupBinding.read(json.dumps(value), managed.paths.resource_root)
    assert binding.error is not None
    paths = replace(managed.paths, runtime_binding=binding)
    assert sovits.runtime_binary_modes(paths) == []
    for mode in ("cpu_fp32", "gpu_fp16"):
        with pytest.raises(SovitsRuntimeError, match=binding.error):
            select_environment(paths, mode)
    capability = importer.SovitsVoiceImporter(paths).capabilities()["native_pair"]
    assert capability["available"] is False and capability["code"] == "model.inference_runtime_incompatible"


@pytest.mark.parametrize("raw", ["", "{", "{}", "[]", " " * (16 * 1024 + 1),
                                "[" * 1500 + "]" * 1500,
                                '{"schema_version":1,"unavailable":"maintenance.dependencies.startup_snapshot_unavailable"}',
                                '{"schema_version":1,"schema_version":1}'])
def test_invalid_or_oversized_snapshot_is_a_module_error_not_a_bootstrap_exception(managed, raw):
    binding = SovitsStartupBinding.read(raw, managed.paths.resource_root)
    assert binding.error == "runtime_snapshot_invalid"
    assert not binding.cpu and not binding.gpu


def test_program_only_release_requires_shared_environment_even_with_old_python_present(managed):
    _write_json(managed.paths.runtime_root / "sovits-source.json", {"fixture": "program-only"})
    assert managed.legacy.is_file()
    old = _bound(managed, cpu=True)
    with pytest.raises(SovitsRuntimeError, match="runtime_environment_missing"):
        select_import_environment(old)
    assert sovits.runtime_binary_modes(old) == []
    paths = _bound(managed, gpu=True)
    assert sovits.runtime_binary_modes(paths) == ["cpu_fp32", "gpu_fp32", "gpu_fp16"]
    assert select_environment(paths, "cpu_fp32") == select_environment(paths, "gpu_fp32")
    assert select_environment(paths, "gpu_fp32").python_executable == Path(managed.records["shared-gpu"]["python_executable"])


def test_short_slot_requires_its_full_release_identity_and_exact_selector(managed):
    value = {**managed.snapshot, "gpu": managed.records["shared-gpu"]}
    installation = Path(value["installation_root"])
    build = value["program_build_id"]
    release = {"build_id": build, "activation": {"startup_protocol": 2}}
    for slot_name in (build[:16], "c" * 16):
        slot = installation / ".r" / slot_name
        resources = slot / "runtime/beichen-sidecar/_internal"
        resources.mkdir(parents=True)
        _write_json(slot / "yichen-release-manifest.json", release)
        lock = slot / "runtime/maintenance/dependencies.json"
        lock.parent.mkdir()
        lock.write_bytes((installation / "runtime/maintenance/dependencies.json").read_bytes())
        binding = SovitsStartupBinding.read(json.dumps(value), resources)
        if slot_name == build[:16]:
            assert binding.error is None and binding.gpu.family == "shared-gpu"
            _write_json(slot / "yichen-release-manifest.json", {**release, "build_id": build[:16] + "c" * 48})
            binding = SovitsStartupBinding.read(json.dumps(value), resources)
        assert binding.error == "runtime_snapshot_program_mismatch"


@pytest.mark.parametrize("family,mode", [("cpu", "cpu_fp32"), ("shared-gpu", "cpu_fp32"),
                                         ("shared-gpu", "gpu_fp16"), ("shared-gpu", "gpu_fp32")])
def test_import_and_inference_spawn_the_same_pinned_environment_without_running_a_model(managed, monkeypatch, family, mode):
    paths = _bound(managed, cpu=family == "cpu", gpu=family == "shared-gpu")
    if family == "shared-gpu":
        managed.legacy.unlink()
    calls = []

    class Process:
        returncode = 1

        def __init__(self, args, **kwargs):
            calls.append((args, kwargs))
            self.stdin, self.stdout = io.StringIO(), io.StringIO()
            if "validate" in args:
                job = Path(args[8])
                _write_json(job / "result.json", {"ok": False, "code": "model.native_pair_incompatible"})

        def poll(self):
            return self.returncode

        def wait(self, timeout=None):
            return self.returncode

    monkeypatch.setattr(importer.subprocess, "Popen", Process)
    monkeypatch.setenv("CUDA_VISIBLE_DEVICES", "2")
    owner = importer.SovitsVoiceImporter(paths)
    task = owner.begin({"kind": "native_pair", "files": [
        {"slot": "gpt", "file_name": "synthetic.ckpt", "size_bytes": 1},
        {"slot": "sovits", "file_name": "synthetic.pth", "size_bytes": 1}]})
    for slot in ("gpt", "sovits"):
        owner.upload({"task_id": task["task_id"], "slot": slot, "offset": 0, "content_base64": "eA=="})
    owner.complete(task["task_id"])
    owner._tasks[task["task_id"]].thread.join(timeout=5)
    assert owner.status()["tasks"][0]["error"] == "model.native_pair_incompatible"
    adapter = sovits.GPTSoVITSMinimalAdapter(channel(mode="cpu_fp32"), RuntimeConfig(),
                                           ArtifactManager(MediaSettings(artifact_dir=str(paths.data_root / "artifacts"))), paths=paths)
    adapter._launch_mode = mode
    process = adapter._create_worker()
    process.close()
    owner.stop()
    assert len(calls) == 2
    selected = select_environment(paths, adapter._launch_mode)
    assert select_import_environment(paths) == selected
    assert all(Path(args[0]) == selected.python_executable and args[-8:] == selected.arguments() for args, _ in calls)
    assert all(kwargs["env"]["HF_HUB_OFFLINE"] == "1" for _, kwargs in calls)
    assert calls[0][0][7] == str(paths.runtime_root) and calls[1][0][6] == str(paths.runtime_root)
    assert calls[0][1]["env"]["CUDA_VISIBLE_DEVICES"] == "-1"
    assert calls[1][1]["env"].get("CUDA_VISIBLE_DEVICES") == ("-1" if mode == "cpu_fp32" else None)
    assert os.environ["CUDA_VISIBLE_DEVICES"] == "2"


@pytest.mark.parametrize("problem", ["missing_index", "root_name", "archive_hash", "python_hash", "hardlink"])
def test_real_rust_base_index_binding_is_required_and_tampering_never_falls_back(managed, problem):
    index = managed.state / "deps/py/index" / ("a" * 64 + ".json")
    receipt = json.loads(index.read_text(encoding="utf-8"))
    if problem == "missing_index":
        index.unlink()
    elif problem == "root_name":
        _write_json(index, {**receipt, "root_name": "../unowned"})
    elif problem == "archive_hash":
        _write_json(index, {**receipt, "archive_sha256": "c" * 64})
    elif problem == "python_hash":
        _write_json(index, {**receipt, "python_sha256": "0" * 64})
    else:
        os.link(managed.base / "python.exe", managed.base / "synthetic-alias.exe")
    value = {**managed.snapshot, "cpu": managed.records["cpu"]}
    binding = SovitsStartupBinding.read(json.dumps(value), managed.paths.resource_root)
    assert binding.error is not None
    with pytest.raises(SovitsRuntimeError):
        select_import_environment(replace(managed.paths, runtime_binding=binding))


def test_parent_environment_is_ignored_and_bad_snapshot_does_not_prevent_application_construction(tmp_path, monkeypatch):
    monkeypatch.setenv("YICHEN_DEPENDENCY_SNAPSHOT", "untrusted-parent-value-never-read")
    roots = SidecarRoots(tmp_path / "data", tmp_path / "resources")
    runtime = SidecarApplicationRuntime(roots)
    assert runtime._dependency_snapshot is None
    config = tmp_path / "config"
    shutil.copytree(Path(__file__).resolve().parents[1] / "core/llm_core/config", config)
    application = BeichenApplication(project_root=roots.data_root, resource_root=roots.resource_root, core_config_dir=config,
                                     sovits_dependency_snapshot="{}", maintenance_config=LLMCoreMaintenanceConfig(enabled=False))
    try:
        assert application.sovits_paths.runtime_binding.error == "runtime_snapshot_invalid"
        assert application.sovits_importer.paths is application.sovits_paths
        assert application.llm_core_runtime.sovits_paths is application.sovits_paths
    finally:
        application.stop()


@pytest.mark.parametrize("mode", ["normal", "repair"])
def test_native_sidecar_argument_carries_the_exact_snapshot_without_reading_parent_environment(tmp_path, monkeypatch, mode):
    raw = '{"schema_version":1,"unavailable":"maintenance.dependencies.startup_snapshot_unavailable"}'
    captured = []
    monkeypatch.setenv("YICHEN_DEPENDENCY_SNAPSHOT", "untrusted-parent-value-never-read")
    monkeypatch.setattr(sidecar_entry, "_run_supervised_stdio", lambda roots, arguments: captured.append(arguments))
    assert sidecar_entry.main(["--supervised-stdio", "--data-root", str(tmp_path / "data"), "--resource-root", str(tmp_path / "resources"),
                               "--worker-mode", mode, "--dependency-snapshot", raw]) == 0
    assert len(captured) == 1 and captured[0].dependency_snapshot == raw and captured[0].worker_mode == mode
    runtime = SidecarApplicationRuntime(SidecarRoots(tmp_path / "data", tmp_path / "resources"), dependency_snapshot=raw)
    monkeypatch.setenv("YICHEN_DEPENDENCY_SNAPSHOT", "later-parent-value-never-read")
    assert runtime._dependency_snapshot == raw


@pytest.mark.skipif(os.name != "nt", reason="Windows pinned venv import paths")
def test_managed_venv_import_locations_are_exact_and_reject_an_unrelated_base(managed, monkeypatch):
    selected = select_environment(_bound(managed, cpu=True), "cpu_fp32")
    for relative in ("DLLs", "Lib"):
        (managed.base / relative).mkdir(exist_ok=True)
    original = [str(managed.base / "python310.zip"), str(managed.base / "DLLs"), str(managed.base / "Lib"),
                str(managed.base), str(selected.site_packages)]
    fake_sys = SimpleNamespace(executable=str(selected.python_executable), prefix=str(selected.python_executable.parent.parent),
                               base_prefix=str(managed.base), version_info=SimpleNamespace(major=3, minor=10), path=list(original))
    monkeypatch.setattr(worker, "sys", fake_sys)
    environment = worker.managed_runtime_arguments(selected.arguments())
    worker.configure_managed_windows_import_paths(managed.paths.runtime_root, environment)
    assert fake_sys.path == ["\\\\?\\" + path for path in original]
    before = list(fake_sys.path)
    fake_sys.base_prefix = str(managed.paths.runtime_root / "python-runtime")
    with pytest.raises(RuntimeError, match="runtime_version_mismatch"):
        worker.configure_managed_windows_import_paths(managed.paths.runtime_root, environment)
    assert fake_sys.path == before


@pytest.mark.skipif(os.name != "nt", reason="Windows pinned frontend import paths")
def test_g2p_loader_uses_pinned_site_packages_not_legacy_or_another_environment(managed):
    selected = select_environment(_bound(managed, cpu=True), "cpu_fp32")
    package = selected.site_packages / "g2p_en"
    package.mkdir()
    (package / "g2p.py").write_bytes(b"synthetic source is never executed")
    loader = worker.SafeFrontendLoader(managed.paths.runtime_root / "minimal", selected.site_packages)
    assert loader.find_spec("g2p_en.g2p", [str(package)]).loader is loader
    with pytest.raises(RuntimeError, match="unreviewed_frontend_version"):
        loader.find_spec("g2p_en.g2p", [str(managed.paths.runtime_root / "python-runtime/Lib/site-packages/g2p_en")])


@pytest.mark.parametrize("actual", ["2.10.0", "2.10.0+cu130", "2.10.0+cpu.unreviewed"])
def test_importer_rejects_any_nonexact_locked_torch_version_before_weight_loading(managed, monkeypatch, actual):
    selected = select_environment(_bound(managed, cpu=True), "cpu_fp32")
    environment = worker.managed_runtime_arguments(selected.arguments())
    job = managed.paths.data_root / "package"
    _write_json(job / "voice.json", {"schema_version": 2, "backend": "minimal_native", "model_version": "v2ProPlus",
                                    "weights": {"gpt": "GPT.ckpt", "sovits": "SoVITS.pth"}})
    guards = SimpleNamespace(configure_managed_windows_import_paths=lambda *args: None,
                             runtime_file=lambda root, relative: root / relative,
                             native_weights_module=lambda: SimpleNamespace(safe_torch_version=lambda value: None))
    monkeypatch.setattr(importer_worker, "_guards", lambda: guards)
    monkeypatch.setitem(__import__("sys").modules, "torch", SimpleNamespace(__version__=actual))
    with pytest.raises(ValueError, match="model.inference_runtime_incompatible"):
        importer_worker.validate_package(job, managed.paths.runtime_root, environment)


def test_gpu_only_import_validation_accepts_exact_locked_torch_without_probing_cuda(managed, monkeypatch):
    paths = _bound(managed, gpu=True)
    managed.legacy.unlink()
    selected = select_import_environment(paths)
    assert selected.family == "shared-gpu" and selected.torch_version == "2.10.0+cu130"
    environment = worker.managed_runtime_arguments(selected.arguments())
    job = managed.paths.data_root / "package"
    _write_json(job / "voice.json", {"schema_version": 2, "backend": "minimal_native", "model_version": "v2ProPlus",
                                    "weights": {"gpt": "GPT.ckpt", "sovits": "SoVITS.pth"}})
    reads = []

    def read_weights(torch, path, *, sovits=False):
        reads.append((path.name, sovits))
        return {"fixture": path.name}

    weights = SimpleNamespace(safe_torch_version=safe_torch_version, read_weights=read_weights,
                              checkpoint=lambda value, torch: value, validate_pair=lambda gpt, sovits: None)
    guards = SimpleNamespace(configure_managed_windows_import_paths=lambda *args: None,
                             runtime_file=lambda root, relative: root / relative, native_weights_module=lambda: weights)
    monkeypatch.setattr(importer_worker, "_guards", lambda: guards)
    monkeypatch.setitem(__import__("sys").modules, "torch", SimpleNamespace(__version__="2.10.0+cu130", set_num_threads=lambda count: None,
        cuda=SimpleNamespace(is_available=lambda: pytest.fail("weight validation must not require a GPU device"))))
    importer_worker.validate_package(job, paths.runtime_root, environment)
    assert reads == [("GPT.ckpt", False), ("SoVITS.pth", True)]


def test_explicit_dependency_probe_uses_shared_python_but_does_not_require_a_gpu(managed, monkeypatch):
    paths = _bound(managed, gpu=True)
    selected = select_import_environment(paths)
    calls = []

    def run(args, **kwargs):
        calls.append((args, kwargs))
        return SimpleNamespace(returncode=0, stdout=b'{"ok":true,"error":null,"missing":[]}')

    monkeypatch.setattr(sovits.subprocess, "run", run)
    assert sovits.check_runtime_dependencies(paths) == {
        "available": True, "modes": ["cpu_fp32", "gpu_fp32", "gpu_fp16"], "code": None, "missing": []}
    (args, kwargs), = calls
    assert Path(args[0]) == selected.python_executable and args[-8:] == selected.arguments()
    assert json.loads(args[args.index("--check-dependencies") + 1]) == [list(item) for item in selected.packages]
    assert kwargs["env"]["CUDA_VISIBLE_DEVICES"] == "-1" and kwargs["env"]["HF_HUB_OFFLINE"] == "1"
    assert kwargs["timeout"] == 20 * 60
    assert kwargs["cwd"] == paths.data_directory("cache")
    assert "YICHEN_SOVITS_DEPENDENCY_PROGRESS" not in kwargs["env"]


def test_explicit_probe_refuses_bad_binding_and_changed_interpreter_before_spawn(managed, monkeypatch):
    monkeypatch.setattr(sovits.subprocess, "run", lambda *_, **__: pytest.fail("no trusted environment to start"))
    paths = _bound(managed, gpu=True)
    _write_json(paths.runtime_root / "sovits-source.json", {"fixture": True})
    assert sovits.check_runtime_dependencies(_bound(managed, cpu=True))["code"] == "runtime_environment_missing"
    site = Path(managed.records["shared-gpu"]["site_packages"])
    site.rmdir()
    assert sovits.check_runtime_dependencies(paths)["code"] == "runtime_environment_missing"
    site.mkdir()
    Path(managed.records["shared-gpu"]["python_executable"]).write_bytes(b"changed after startup")
    assert sovits.check_runtime_dependencies(paths)["code"] == "runtime_environment_invalid"


def test_probe_distinguishes_known_missing_from_timeout_or_invalid_receipt(managed, monkeypatch):
    paths = _bound(managed, gpu=True)
    missing = b'{"ok":false,"error":"runtime_dependency_missing","missing":["torch"]}'
    monkeypatch.setattr(sovits.subprocess, "run", lambda *_, **__: SimpleNamespace(returncode=12, stdout=missing))
    assert sovits.check_runtime_dependencies(paths) == {
        "available": False, "modes": [], "missing": ["torch"], "code": "runtime_dependency_missing"}
    for bogus in (missing.replace(b'"torch"', b'"C:/private"'), missing.replace(b'"torch"', b'"unlisted"'), b'{}'):
        monkeypatch.setattr(sovits.subprocess, "run", lambda *_, **__: SimpleNamespace(returncode=12, stdout=bogus))
        with pytest.raises(SovitsRuntimeError, match="runtime_probe_failed"):
            sovits.check_runtime_dependencies(paths)

    def timeout(*args, **kwargs):
        raise sovits.subprocess.TimeoutExpired(args[0], kwargs["timeout"])

    monkeypatch.setattr(sovits.subprocess, "run", timeout)
    with pytest.raises(SovitsRuntimeError, match="runtime_probe_timeout"):
        sovits.check_runtime_dependencies(paths)


def test_worker_probe_checks_locked_metadata_and_fixed_imports_without_loading_weights(managed, monkeypatch):
    paths = _bound(managed, gpu=True)
    selected = select_import_environment(paths)
    environment = worker.managed_runtime_arguments(selected.arguments())
    calls = []
    monkeypatch.setenv("CUDA_VISIBLE_DEVICES", "-1")
    monkeypatch.setattr(worker, "native_runner_code", lambda *args: None)
    monkeypatch.setattr(worker, "native_manifest", lambda root: {})
    monkeypatch.setattr(worker, "check_reference_helper", lambda root: None)
    monkeypatch.setattr(worker, "managed_frontend_import_paths", lambda root: [])
    def check_nltk(root, *, verify_loaded):
        assert not verify_loaded
        calls.append("nltk")

    monkeypatch.setattr(worker, "nltk_preflight", check_nltk)
    monkeypatch.setattr(worker, "load_engine", lambda *_, **__: pytest.fail("probe cannot load models"))
    monkeypatch.setattr(worker.importlib.util, "find_spec", lambda _: object())
    installed = dict(selected.packages)
    monkeypatch.setattr(worker.importlib.metadata, "version", installed.get)

    def import_module(name):
        calls.append(name)
        return SimpleNamespace(__version__=installed.get(name), get_available_providers=lambda: ["CPUExecutionProvider"],
                               cuda=SimpleNamespace(is_available=lambda: pytest.fail("probe cannot require a GPU")))

    monkeypatch.setattr(worker.importlib, "import_module", import_module)
    packages = [list(item) for item in selected.packages]
    stages = []
    assert worker.dependency_probe(paths.runtime_root, environment, packages, report_stage=stages.append) == {
        "ok": True, "error": None, "missing": []}
    assert stages == ["program_resources", "locked_packages", "module_presence",
                      *("import_" + name for _, name in worker.CHECK_IMPORTS), "binary_checks", "text_resources"]
    assert calls == [*(name for _, name in worker.CHECK_IMPORTS), "nltk"]
    calls.clear()
    installed["torchaudio"] = "2.10.0+cpu"
    assert worker.dependency_probe(paths.runtime_root, environment, packages) == {
        "ok": False, "error": "runtime_dependency_missing", "missing": ["torchaudio"]}
    assert calls == []


@pytest.mark.parametrize("with_progress", [False, True])
def test_probe_stdio_progress_is_opt_in_without_changing_final_receipt(tmp_path, monkeypatch, capsys, with_progress):
    monkeypatch.setattr(worker.sys, "argv", ["worker", str(tmp_path), "--check-dependencies", "[]"])
    monkeypatch.setattr(worker.sys, "addaudithook", lambda _: None)
    monkeypatch.delenv("YICHEN_SOVITS_DEPENDENCY_PROGRESS", raising=False)
    if with_progress:
        monkeypatch.setenv("YICHEN_SOVITS_DEPENDENCY_PROGRESS", "1")

    def probe(*args, report_stage):
        report_stage("program_resources")
        print("untrusted import output")
        return {"ok": True, "error": None, "missing": []}

    monkeypatch.setattr(worker, "dependency_probe", probe)
    assert worker.main() == 0
    lines = [json.loads(line) for line in capsys.readouterr().out.splitlines()]
    assert lines[-1] == {"ok": True, "error": None, "missing": []}
    assert lines[:-1] == ([{"stage": "program_resources"}] if with_progress else [])


def test_worker_cuda_build_accepts_only_explicit_cpu_mask_and_gpu_never_falls_back(monkeypatch):
    monkeypatch.delenv("CUDA_VISIBLE_DEVICES", raising=False)
    with pytest.raises(RuntimeError, match="runtime_version_mismatch"):
        worker.launch_cuda("cpu_fp32", "2.10.0+cu128")
    monkeypatch.setenv("CUDA_VISIBLE_DEVICES", "-1")
    assert worker.launch_cuda("cpu_fp32", "2.10.0+cu128") is False
    assert worker.launch_cuda("gpu_fp32", "2.10.0+cu128") is True
    with pytest.raises(RuntimeError, match="runtime_version_mismatch"):
        worker.launch_cuda("gpu_fp32", "2.10.0+cpu")
    with pytest.raises(RuntimeError, match="runtime_version_mismatch"):
        worker.verify_torch_build(SimpleNamespace(__version__="2.10.0+cu128"),
                                  SimpleNamespace(__version__="2.10.0+cpu"), "2.10.0+cu128")


def test_lightweight_health_never_checks_runtime_dependencies(managed, monkeypatch):
    paths = _bound(managed, gpu=True)
    adapter = sovits.GPTSoVITSMinimalAdapter(channel(mode="cpu_fp32"), RuntimeConfig(),
                                            ArtifactManager(MediaSettings(artifact_dir=str(paths.data_root / "artifacts"))), paths=paths)
    monkeypatch.setattr(adapter, "_runtime_installed", lambda: pytest.fail("cache-only health checked dependencies"))
    monkeypatch.setattr(adapter, "_runtime_binary_modes", lambda: pytest.fail("cache-only health looked up the environment"))
    state = adapter.health(check_runtime=False)
    assert state["runtime_binary_modes"] is None and not state["verified_inference"]
