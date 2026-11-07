"""Reference decoding tests only: no model loading, synthesis, or installed-data writes."""
from __future__ import annotations

import ast
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from types import SimpleNamespace

import pytest

from core.llm_core.local_deploy import sovits_worker as worker


def test_only_runner_bindings_change_and_non_pcm_preserves_both_original_paths(tmp_path):
    path = str(tmp_path / "legacy-reference")
    Path(path).write_bytes(b"not PCM WAV")
    calls = []
    original = SimpleNamespace(load=lambda *args, **kwargs: calls.append((args, kwargs)) or ("legacy", 16000))
    original_tensor = lambda *args: calls.append(args) or ("legacy_tensor", 44100)
    runner = SimpleNamespace(librosa=original, load_audio_equivalent=original_tensor)
    worker.install_reference_audio_readers(runner, {"reference_audio": path}, None)
    assert runner.librosa is not original and original.load is not runner.librosa.load
    assert runner.librosa.load(path, sr=16000) == ("legacy", 16000)
    assert runner.load_audio_equivalent(path, "cpu") == ("legacy_tensor", 44100)
    assert calls == [((path,), {"sr": 16000}), (path, "cpu")]
    with pytest.raises(RuntimeError, match="^native_pair_incompatible$"):
        runner.librosa.load(str(tmp_path / "unbound-reference"), sr=16000)
    assert len(calls) == 2


def test_audio_helper_drift_is_rejected_before_optional_runtime_imports(tmp_path, monkeypatch):
    (tmp_path / "minimal/GPT_SoVITS").mkdir(parents=True)
    (tmp_path / "minimal/run_inference.py").write_bytes(b"fixture")
    (tmp_path / "minimal/GPT_SoVITS/utils.py").write_bytes(b"changed vendor audio semantics")
    (tmp_path / "runtime.json").write_text(json.dumps({"schema_version": 2, "backend": "minimal_native",
        "runner_sha256": worker.RUNNER_SHA256}))
    monkeypatch.setattr(worker, "native_runner_code", lambda *args: compile("", "fixture", "exec"))
    monkeypatch.setattr(worker, "nltk_preflight", lambda root: None)
    monkeypatch.setitem(sys.modules, "torch", None)
    with pytest.raises(RuntimeError, match="^unreviewed_frontend_version$"):
        worker.load_engine({}, {"num_threads": 4}, tmp_path)


def test_runner_drift_is_rejected_and_local_bindings_precede_engine_construction():
    with pytest.raises(RuntimeError, match="^unreviewed_runner_version$"):
        worker.native_runner_code(b"changed runner", "changed.py")
    tree = ast.parse(Path(worker.__file__).read_text(encoding="utf-8"))
    load = next(node for node in tree.body if isinstance(node, ast.FunctionDef) and node.name == "load_engine")
    lines = [ast.unparse(node) for node in load.body]
    binding = next(index for index, line in enumerate(lines) if line == "install_reference_audio_readers(module, package, torch)")
    assert lines[binding - 1] == "exec(code, module.__dict__)"
    assert binding < next(index for index, line in enumerate(lines) if line.startswith("engine = module.GPTSoVITSInference("))


def test_pcm_comparison_in_reviewed_isolated_runtime(tmp_path):
    resource_value = os.environ.get("YICHEN_SOVITS_NATIVE_RESOURCE_ROOT")
    if not resource_value:
        pytest.skip("Set YICHEN_SOVITS_NATIVE_RESOURCE_ROOT for decoding-only comparison using packaged libraries")
    resource = Path(resource_value)
    runtime = resource / "runtime/gpt-sovits-minimal"
    python = runtime / ("python-runtime/python.exe" if os.name == "nt" else "python-runtime/bin/python3")
    assert python.is_file()
    helper = runtime / "minimal/GPT_SoVITS/utils.py"
    assert hashlib.sha256(helper.read_bytes()).hexdigest() == worker.REFERENCE_AUDIO_UTILS_SHA256
    env = {key: value for key, value in os.environ.items() if key.upper() in {"PATH", "SYSTEMROOT", "SYSTEMDRIVE", "WINDIR", "LANG"}}
    for name in ("TEMP", "TMP", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "NUMBA_CACHE_DIR", "MPLCONFIGDIR", "LIBROSA_CACHE_DIR"):
        env[name] = str(tmp_path)
    env.update(HF_HUB_OFFLINE="1", TRANSFORMERS_OFFLINE="1", HF_DATASETS_OFFLINE="1")
    result = subprocess.run([str(python), "-I", "-B", "-X", "utf8=1", "-c", PCM_COMPARISON,
        str(Path(worker.__file__).resolve()), str(runtime), str(tmp_path)], env=env,
        capture_output=True, text=True, encoding="utf-8", timeout=180)
    (tmp_path / "comparison.stdout.log").write_text(result.stdout, encoding="utf-8")
    (tmp_path / "comparison.stderr.log").write_text(result.stderr, encoding="utf-8")
    assert result.returncode == 0, result.stdout + result.stderr
    report = json.loads((tmp_path / "comparison-result.json").read_text(encoding="utf-8"))
    assert report["pcm_core_audio_imports"] is False
    assert len(report["comparisons"]) == (8 if os.name == "nt" else 4)
    assert all(row["arrays_bit_equal"] and row["tensor_bit_equal"] for row in report["comparisons"])
    assert report["legacy_fallbacks"] == ["FLOAT_WAV", "FLAC"]


PCM_COMPARISON = r'''
import hashlib, importlib.util, json, os, sys
from pathlib import Path
from types import SimpleNamespace
source, runtime, output = map(Path, sys.argv[1:])
spec = importlib.util.spec_from_file_location("tested_worker", source)
worker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(worker)
worker.configure_managed_windows_import_paths(runtime)
import numpy as np
import soundfile as sf
import torch
import librosa
import soxr
report = {"versions": {"numpy": np.__version__, "soundfile": sf.__version__,
                      "soxr": soxr.__version__, "librosa": librosa.__version__}, "comparisons": []}
cases = (("PCM_U8", 1, 8000, 101), ("PCM_16", 2, 16000, 103),
         ("PCM_24", 2, 44100, 107), ("PCM_32", 1, 48000, 109))
observed = []
for path_form in (("ordinary", "verbatim_deep") if os.name == "nt" else ("ordinary",)):
    directory = output / path_form
    if path_form == "verbatim_deep":
        directory = directory / ("deep-managed-" * 10) / ("reference-audio-" * 7)
        directory = Path(chr(92) * 2 + "?" + chr(92) + str(directory))
    directory.mkdir(parents=True)
    for subtype, channels, rate, frames in cases:
        path = directory / (subtype + ".wav")
        signal = np.sin(np.arange(frames, dtype=np.float32) * .13) * .37
        if channels == 2:
            signal = np.stack((signal, signal * -.3 + .1), axis=1)
        sf.write(str(path), signal, rate, subtype=subtype)
        before = hashlib.sha256(path.read_bytes()).hexdigest()
        def forbidden_fallback(*args, **kwargs):
            raise AssertionError("PCM must not call original librosa audio")
        runner = SimpleNamespace(librosa=SimpleNamespace(load=forbidden_fallback), load_audio_equivalent=forbidden_fallback)
        worker.install_reference_audio_readers(runner, {"reference_audio": str(path)}, torch)
        samples, sr = runner.librosa.load(str(path), sr=16000)
        tensor, native_sr = runner.load_audio_equivalent(str(path), torch.device("cpu"))
        assert sr == 16000 and samples.dtype == np.float32
        assert tensor.dtype == torch.float32 and tensor.device.type == "cpu"
        assert tensor.shape == (channels, frames) and native_sr == rate
        observed.append((path, path_form, subtype, channels, rate, frames, before, samples, tensor.numpy()))
report["pcm_core_audio_imports"] = "librosa.core.audio" in sys.modules
assert report["pcm_core_audio_imports"] is False
original_librosa_id = id(librosa)
for path, form, subtype, channels, rate, frames, before, samples, tensor in observed:
    expected, sr = librosa.load(str(path), sr=16000)
    expected_native, native_sr = librosa.load(str(path), sr=None, mono=False)
    if expected_native.ndim == 1:
        expected_native = expected_native[None, :]
    np.testing.assert_array_equal(samples, expected)
    np.testing.assert_array_equal(tensor, expected_native)
    assert sr == 16000 and native_sr == rate and id(librosa) == original_librosa_id
    assert len(samples) == int(np.ceil(frames * (16000. / rate)))
    assert hashlib.sha256(path.read_bytes()).hexdigest() == before
    report["comparisons"].append({"path_form": form, "subtype": subtype, "channels": channels, "native_rate": rate,
                                  "output_frames": len(samples), "arrays_bit_equal": True, "tensor_bit_equal": True})
report["legacy_fallbacks"] = []
for kind, suffix, subtype in (("FLOAT_WAV", ".wav", "FLOAT"), ("FLAC", ".flac", "PCM_16")):
    path = output / (kind + suffix)
    sf.write(str(path), np.array([.1, -.2, .3], dtype=np.float32), 16000, subtype=subtype)
    calls = []
    def legacy_load(filename, **kwargs):
        calls.append("load")
        return librosa.load(filename, **kwargs)
    def legacy_tensor(filename, device):
        calls.append("tensor")
        samples, rate = librosa.load(filename, sr=None, mono=False)
        return torch.from_numpy(samples[None, :]).to(device), rate
    runner = SimpleNamespace(librosa=SimpleNamespace(load=legacy_load), load_audio_equivalent=legacy_tensor)
    worker.install_reference_audio_readers(runner, {"reference_audio": str(path)}, torch)
    samples, rate = runner.librosa.load(str(path), sr=16000)
    tensor, native_rate = runner.load_audio_equivalent(str(path), torch.device("cpu"))
    assert calls == ["load", "tensor"] and rate == native_rate == 16000
    np.testing.assert_array_equal(samples, tensor.numpy()[0])
    report["legacy_fallbacks"].append(kind)
with (output / "comparison-result.json").open("x", encoding="utf-8") as file:
    json.dump(report, file, indent=2)
print(json.dumps(report))
'''
