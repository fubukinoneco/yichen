"""Native worker isolation and the retained G2PW ONNX text frontend only."""
from __future__ import annotations

import io
import json
import os
from types import SimpleNamespace

import pytest

from core.llm_core.local_deploy import sovits_worker as worker
from core.llm_core.local_deploy import sovits


def fake_graph(*, location=None, domain="", functions=()):
    tensors = [] if location is None else [SimpleNamespace(external_data=[SimpleNamespace(key="location", value=location)], data_location=1)]
    return SimpleNamespace(functions=functions, opset_import=[SimpleNamespace(domain=domain)],
        graph=SimpleNamespace(initializer=tensors, sparse_initializer=[],
                              node=[SimpleNamespace(domain=domain, attribute=[], op_type="Identity")]))


@pytest.mark.parametrize("location", ["../escape.bin", "C:/escape.bin", "missing.bin", "unlisted.bin"])
def test_graph_external_data_must_be_a_listed_plain_contained_file(tmp_path, location):
    (tmp_path / "g2pW.onnx").write_bytes(b"synthetic graph never executed")
    (tmp_path / "unlisted.bin").write_bytes(b"not in managed inventory")
    calls = []
    onnx = SimpleNamespace(load=lambda path, **options: calls.append(options) or fake_graph(location=location))
    with pytest.raises(RuntimeError, match="external_tensor_escapes_package"):
        worker.validate_graph_file(onnx, tmp_path, "g2pW.onnx", {"g2pW.onnx"})
    assert calls == [{"load_external_data": False}]


@pytest.mark.parametrize("graph,reason", [(fake_graph(domain="vendor.custom"), "custom_operator_domain_rejected"),
                                         (fake_graph(functions=["function"]), "custom_graph_functions_rejected")])
def test_graph_rejects_custom_code_before_any_session(tmp_path, graph, reason):
    (tmp_path / "g2pW.onnx").write_bytes(b"synthetic")
    onnx = SimpleNamespace(load=lambda *args, **kwargs: graph)
    with pytest.raises(RuntimeError, match=reason):
        worker.validate_graph_file(onnx, tmp_path, "g2pW.onnx", {"g2pW.onnx"})


def test_graph_accepts_listed_external_tensor_without_loading_its_bytes(tmp_path):
    (tmp_path / "g2pW.onnx").write_bytes(b"synthetic")
    (tmp_path / "weights.bin").write_bytes(b"plain external tensor")
    graph = fake_graph(location="weights.bin")
    onnx = SimpleNamespace(load=lambda *args, **kwargs: graph)
    operations, result = worker.validate_graph_file(onnx, tmp_path, "g2pW.onnx", {"g2pW.onnx", "weights.bin"})
    assert operations == {"Identity"} and result is graph


def test_observed_session_receipt_uses_actual_settings_and_only_completed_calls():
    settings = SimpleNamespace()
    session = SimpleNamespace(disable_fallback=lambda: None, get_providers=lambda: ["CPUExecutionProvider"],
                              get_session_options=lambda: settings, run=lambda *args: ["native result"],
                              run_with_iobinding=lambda *args: None)
    ort = SimpleNamespace(InferenceSession=lambda *args, **kwargs: session, SessionOptions=lambda: settings)
    factory, sessions = worker.strict_session_factory(ort, "cpu_fp32", 4, observe=True)
    observed = factory("g2pW.onnx")
    observed.run([], {})
    before = [observed.completed_runs]
    observed.run_with_iobinding("binding")
    receipt = worker.session_receipts(sessions, before)[0]
    assert receipt["completed_runs"] == 2 and receipt["request_runs"] == 1
    assert receipt["providers"] == ["CPUExecutionProvider"] and receipt["intra_op_num_threads"] == 4
    settings.intra_op_num_threads = 7
    assert worker.session_receipts(sessions, before)[0]["intra_op_num_threads"] == 7
    session.run = lambda *args: (_ for _ in ()).throw(RuntimeError("native failure"))
    with pytest.raises(RuntimeError, match="native failure"):
        observed.run([], {})
    assert observed.completed_runs == 2


def test_numerical_thread_caps_precede_optional_bootstrap_imports(tmp_path, monkeypatch):
    (tmp_path / "minimal").mkdir()
    (tmp_path / "minimal/run_inference.py").write_text("# synthetic")
    monkeypatch.setattr(worker, "native_runner_code", lambda *args: compile("", "fixture", "exec"))
    (tmp_path / "runtime.json").write_text(json.dumps({"schema_version": 2, "backend": "minimal_native",
                                                    "runner_sha256": worker.RUNNER_SHA256}))
    for name in ("OMP_NUM_THREADS", "MKL_NUM_THREADS", "OPENBLAS_NUM_THREADS"):
        monkeypatch.setenv(name, "untrusted")
    def fail_before_import(root):
        assert all(os.environ[name] == "4" for name in ("OMP_NUM_THREADS", "MKL_NUM_THREADS", "OPENBLAS_NUM_THREADS"))
        raise RuntimeError("nltk_resources_invalid")
    monkeypatch.setattr(worker, "nltk_preflight", fail_before_import)
    with pytest.raises(RuntimeError, match="nltk_resources_invalid"):
        worker.load_engine({}, {"num_threads": 4}, tmp_path)


def test_worker_diagnostics_are_exclusive_owned_cache_files_and_keep_clean_environment(tmp_path, monkeypatch):
    runtime, cache = tmp_path / "runtime", tmp_path / "cache"
    executable = runtime / ("python-runtime/python.exe" if os.name == "nt" else "python-runtime/bin/python3")
    executable.parent.mkdir(parents=True)
    executable.write_bytes(b"synthetic never executed")
    (runtime / "minimal").mkdir()
    (runtime / "minimal/run_inference.py").write_text("# synthetic")
    cache.mkdir()
    captured = {}
    def start(argv, **kwargs):
        captured.update(kwargs)
        return SimpleNamespace(stdin=io.StringIO(), stdout=io.StringIO(), poll=lambda: 0, wait=lambda timeout: 0)
    monkeypatch.setattr(sovits.subprocess, "Popen", start)
    monkeypatch.setenv("COLOREDLOGS_AUTO_INSTALL", "1")
    monkeypatch.setenv("PYTHONHOME", "untrusted")
    diagnostic = cache / "owned.log"
    process = sovits.SovitsProcess(runtime, cache, diagnostic_path=diagnostic)
    process.close()
    assert diagnostic.exists() and captured["stderr"].closed
    assert "COLOREDLOGS_AUTO_INSTALL" not in captured["env"] and "PYTHONHOME" not in captured["env"]
    with pytest.raises(ValueError, match="new file"):
        sovits.SovitsProcess(runtime, cache, diagnostic_path=diagnostic)
    with pytest.raises(ValueError, match="new file"):
        sovits.SovitsProcess(runtime, cache, diagnostic_path=tmp_path / "outside.log")
