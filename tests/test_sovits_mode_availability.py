"""Bounded metadata/adapter tests; workers are synthetic and never load models."""
from __future__ import annotations

import json
from types import SimpleNamespace

import pytest

from tests import test_sovits_channel as existing
from core.beichen_hub import BeichenApplication
from core.llm_core.local_deploy import sovits as candidate
from core.llm_core.remote_call.base import ProviderError


def adapter(tmp_path, monkeypatch, **options):
    monkeypatch.setattr(existing, "sovits", candidate)
    return existing.adapter(tmp_path, monkeypatch, **options)


def runtime_manifest(instance, capabilities):
    root = instance.paths.runtime_root
    root.mkdir(parents=True, exist_ok=True)
    path = root / "runtime.json"
    path.write_text(json.dumps({"schema_version": 2, "backend": "minimal_native", "capabilities": capabilities}), encoding="utf-8")
    return path


@pytest.mark.parametrize("mode", ["gpu_fp32", "gpu_fp16"])
def test_cpu_only_blocks_gpu_before_worker_and_preserves_selection(tmp_path, monkeypatch, mode):
    instance, workers = adapter(tmp_path, monkeypatch, mode=mode)
    runtime_manifest(instance, {"binary_modes": ["cpu_fp32"], "gpu_binary_available": False})
    try:
        health = instance.health()
        assert health["runtime_binary_modes"] == ["cpu_fp32"]
        assert health["status"] == "mode_missing"
        assert health["preflight_error"]["code"] == "SOVITS-CONFIG"
        with pytest.raises(ProviderError, match="selected precision") as failure:
            instance.execute(existing.request())
        assert failure.value.error.code == "SOVITS-CONFIG"
        assert failure.value.error.retryable is False
        assert not workers and not instance._busy.locked()
        assert instance.channel.options["mode"] == mode
        assert not list(instance.artifacts.artifact_dir.glob("*.wav"))
    finally:
        instance.close()


def test_cpu_only_keeps_cpu_usable_and_reuses_worker(tmp_path, monkeypatch):
    instance, workers = adapter(tmp_path, monkeypatch, mode="cpu_fp32")
    runtime_manifest(instance, {"binary_modes": ["cpu_fp32"], "gpu_binary_available": False})
    try:
        assert instance.health()["status"] == "not_verified"
        instance.execute(existing.request())
        instance.execute(existing.request())
        assert len(workers) == 1
        assert instance.health()["status"] == "ready"
    finally:
        instance.close()


@pytest.mark.parametrize("capabilities", [
    None, {}, {"binary_modes": ["cpu_fp32"]},
    {"binary_modes": ["cpu_fp32"], "gpu_binary_available": True},
    {"binary_modes": ["gpu_fp16"], "gpu_binary_available": False},
    {"binary_modes": ["not-a-mode"], "gpu_binary_available": False},
    {"binary_modes": ["cpu_fp32", "cpu_fp32"], "gpu_binary_available": False},
    {"binary_modes": [{"x": 1}], "gpu_binary_available": False},
])
def test_unknown_or_inconsistent_metadata_does_not_invent_gpu_unavailability(tmp_path, monkeypatch, capabilities):
    instance, workers = adapter(tmp_path, monkeypatch, mode="gpu_fp16")
    runtime_manifest(instance, capabilities)
    try:
        assert instance.health()["runtime_binary_modes"] is None
        assert instance.health()["status"] == "not_verified"
        instance.execute(existing.request())
        assert len(workers) == 1 and workers[0].payloads[0]["options"]["mode"] == "gpu_fp16"
    finally:
        instance.close()


@pytest.mark.parametrize("content", ["{", " " * (1024 * 1024 + 1)], ids=["invalid_json", "oversized"])
def test_invalid_or_oversized_manifest_remains_unknown(tmp_path, monkeypatch, content):
    instance, _ = adapter(tmp_path, monkeypatch, mode="gpu_fp16")
    path = runtime_manifest(instance, {})
    path.write_text(content, encoding="utf-8")
    try:
        assert instance.health()["runtime_binary_modes"] is None
    finally:
        instance.close()


def test_declared_gpu_binaries_do_not_claim_actual_cuda_verification(tmp_path, monkeypatch):
    instance, workers = adapter(tmp_path, monkeypatch, mode="gpu_fp16")
    modes = ["cpu_fp32", "gpu_fp32", "gpu_fp16"]
    runtime_manifest(instance, {"binary_modes": modes, "gpu_binary_available": True})
    try:
        health = instance.health()
        assert health["runtime_binary_modes"] == modes
        assert health["verified_inference"] is False and health["effective"] is None
        assert not workers
    finally:
        instance.close()


def test_actual_cuda_unavailable_is_nonretryable_config_error_without_fallback(tmp_path, monkeypatch):
    instance, _ = adapter(tmp_path, monkeypatch, mode="gpu_fp16")
    runtime_manifest(instance, {"binary_modes": ["cpu_fp32", "gpu_fp32", "gpu_fp16"], "gpu_binary_available": True})
    worker = existing.SyntheticWorker()
    calls = []
    def infer(payload):
        calls.append(payload)
        return {"ok": False, "error": "cuda_provider_unavailable"}
    worker.infer = infer
    monkeypatch.setattr(instance, "_create_worker", lambda: worker)
    try:
        with pytest.raises(ProviderError, match="cuda_provider_unavailable") as failure:
            instance.execute(existing.request())
        assert failure.value.error.code == "SOVITS-CONFIG"
        assert failure.value.error.retryable is False
        assert len(calls) == 1 and calls[0]["options"]["mode"] == "gpu_fp16"
        assert worker.closed and not instance._busy.locked()
        assert not list(instance.artifacts.artifact_dir.glob("*.wav"))
    finally:
        instance.close()


@pytest.mark.parametrize("mode", existing.MODES)
def test_existing_unknown_runtime_mode_and_reuse_contract(tmp_path, monkeypatch, mode):
    monkeypatch.setattr(existing, "sovits", candidate)
    existing.test_three_native_modes_pass_exact_parameters_and_reuse_one_worker(tmp_path, monkeypatch, mode)


def test_existing_missing_runtime_recovery_contract(tmp_path, monkeypatch):
    monkeypatch.setattr(existing, "sovits", candidate)
    existing.test_missing_runtime_is_nonretryable_preflight_without_worker_and_recovers(tmp_path, monkeypatch)


def test_existing_mismatched_receipt_contract(tmp_path, monkeypatch):
    monkeypatch.setattr(existing, "sovits", candidate)
    existing.test_busy_and_receipt_mismatch_do_not_publish_artifact(tmp_path, monkeypatch)


def test_disabled_channel_receives_saved_check_modes_without_starting_adapter(tmp_path, monkeypatch):
    instance, workers = adapter(tmp_path, monkeypatch, mode="gpu_fp16")
    runtime_manifest(instance, {"binary_modes": ["cpu_fp32"], "gpu_binary_available": False})
    owner = SimpleNamespace(sovits_paths=instance.paths, _llm_channel_credential_ready=lambda channel: True)
    disabled = instance.channel.model_copy(update={"enabled": False})
    try:
        payload = BeichenApplication._llm_channel_payload(owner, disabled, sovits_dependencies={"modes": ["cpu_fp32"]})
        assert payload["enabled"] is False
        assert payload["local_runtime_binary_modes"] == ["cpu_fp32"]
        assert payload["options"]["mode"] == "gpu_fp16"
        assert not workers
    finally:
        instance.close()
