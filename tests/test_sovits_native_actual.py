"""Opt-in local native inference; never stages, downloads or converts weights."""
from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
from time import perf_counter
import wave

import pytest

from core.llm_core.artifacts import ArtifactManager
from core.llm_core.contracts import ChannelConfig, LLMInput, LLMParameters, LLMRequest, LLMRoute, MediaSettings, Operation, RuntimeConfig
from core.llm_core.local_deploy.sovits import GPTSoVITSMinimalAdapter
from core.llm_core.local_deploy.sovits_contract import SovitsPaths
from core.llm_core.remote_call.base import ProviderError


def test_native_cpu_two_requests_reuse_engine_and_reject_missing_reference(tmp_path):
    resource = os.environ.get("YICHEN_SOVITS_NATIVE_RESOURCE_ROOT")
    reference = os.environ.get("YICHEN_SOVITS_NATIVE_REFERENCE_WAV")
    transcript = os.environ.get("YICHEN_SOVITS_NATIVE_REFERENCE_TEXT")
    if not resource or not reference or not transcript:
        pytest.skip("explicit isolated native runtime and approved reference required")
    source = Path(reference)
    with wave.open(str(source), "rb") as audio:
        assert audio.getsampwidth() == 2 and audio.getnchannels() == 1
        assert audio.getnframes() > 0 and audio.getcomptype() == "NONE"
    paths = SovitsPaths(tmp_path / "data", Path(resource).resolve())
    paths.data_root.mkdir()
    destination = paths.reference_root("official-base", create=True) / "test.wav"
    shutil.copyfile(source, destination)
    channel = ChannelConfig(channel_id="native-actual", provider_id="gpt_sovits_minimal",
        adapter="gpt_sovits_minimal", channel_role="tts", enabled=True,
        models=[{"model_id": "test", "provider_model": "test", "operations": ["text_to_speech"]}],
        options={"voice": "official-base", "mode": "cpu_fp32", "num_threads": 4,
                 "references": {"official-base": {"audio": "references/test.wav", "text": transcript, "language": "zh"}}})
    adapter = GPTSoVITSMinimalAdapter(channel, RuntimeConfig(),
        ArtifactManager(MediaSettings(artifact_dir=str(tmp_path / "artifacts"))), paths=paths,
        diagnostic_path=paths.data_directory("cache", create=True) / "worker-diagnostics.jsonl")
    def request(text):
        return LLMRequest(route=LLMRoute(channel_id="native-actual", model_id="test"),
                          operation=Operation.TEXT_TO_SPEECH, input=LLMInput(text=text), parameters=LLMParameters())
    worker = None
    receipts = []
    try:
        for index, text in enumerate(("你好。", "今天很好。"), start=1):
            started = perf_counter()
            result = adapter.execute(request(text))
            elapsed_seconds = perf_counter() - started
            assert result.data["effective_mode"] == "cpu_fp32"
            receipt = {**adapter.health()["effective"], "adapter_execute_elapsed_seconds": elapsed_seconds}
            receipts.append(receipt)
            assert receipt["backend"] == "minimal_native"
            assert receipt["effective_mode"] == "cpu_fp32"
            assert receipt["engine_loads"] == 1 and receipt["request_index"] == index
            assert receipt["engine_reused"] is (index > 1)
            assert receipt["torch_version"] == "2.10.0+cpu"
            assert receipt["detected_precision"] == "float32"
            if worker is None:
                worker = adapter._worker
            assert adapter._worker is worker and worker.alive
        assert receipts[0]["worker_pid"] == receipts[1]["worker_pid"]
        wavs = list((tmp_path / "artifacts").glob("*.wav"))
        assert len(wavs) == 2
        for path in wavs:
            with wave.open(str(path), "rb") as audio:
                assert (audio.getframerate(), audio.getnchannels(), audio.getsampwidth()) == (32000, 1, 2)
                assert audio.getnframes() > 0 and any(audio.readframes(audio.getnframes()))
        assert adapter.health()["status"] == "ready"
        channel.options["references"] = {}
        with pytest.raises(ProviderError) as error:
            adapter.execute(request("不应执行。"))
        assert error.value.error.code == "SOVITS-REFERENCE-MISSING"
        assert not error.value.error.retryable and not adapter._busy.locked()
        assert len(list((tmp_path / "artifacts").glob("*.wav"))) == 2
    finally:
        adapter.close()
        (tmp_path / "receipts.json").write_text(json.dumps(receipts, ensure_ascii=False, indent=2), encoding="utf-8")
    assert worker is not None and not worker.alive and not worker.reader.is_alive()
