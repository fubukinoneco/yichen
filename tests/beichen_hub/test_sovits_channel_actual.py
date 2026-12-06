"""Opt-in CPU acceptance through the existing Beichen speech/channel gateway."""
from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
from time import perf_counter
import wave

import pytest

from core.beichen_hub import HubRuntimeConfig
from core.beichen_hub.llm_gateway import LLMCoreGateway
from core.beichen_hub.speech import BeichenSpeechService
from core.llm_core.contracts import ChannelConfig, ChannelsConfig, DebugConfig, MediaSettings, RuntimeConfig
from core.llm_core.local_deploy.sovits_contract import SovitsPaths
from core.llm_core.runtime import LLMCoreRuntime


def test_packaged_cpu_channel_synthesizes_through_beichen_speech_service(tmp_path):
    resource = os.environ.get("YICHEN_SOVITS_NATIVE_RESOURCE_ROOT")
    reference = os.environ.get("YICHEN_SOVITS_NATIVE_REFERENCE_WAV")
    transcript = os.environ.get("YICHEN_SOVITS_NATIVE_REFERENCE_TEXT")
    if not resource or not reference or not transcript:
        pytest.skip("explicit installed CPU resources and approved reference required")
    paths = SovitsPaths(tmp_path / "data", Path(resource).resolve(strict=True))
    paths.data_root.mkdir()
    destination = paths.reference_root("official-base", create=True) / "acceptance.wav"
    shutil.copyfile(Path(reference).resolve(strict=True), destination)
    config = tmp_path / "config"
    config.mkdir()
    artifacts = tmp_path / "artifacts"
    channel = ChannelConfig(channel_id="cpu-acceptance", provider_id="gpt_sovits_minimal",
        adapter="gpt_sovits_minimal", channel_role="tts", enabled=True,
        models=[{"model_id": "native", "provider_model": "native", "operations": ["text_to_speech"]}],
        options={"voice": "official-base", "mode": "cpu_fp32", "num_threads": 4,
            "references": {"official-base": {"audio": "references/acceptance.wav",
                "text": transcript, "language": "zh"}}})
    runtime_config = RuntimeConfig(worker_threads=1,
        recovery_snapshot_path=str(tmp_path / "recovery.json"),
        retry={"max_retries": 0, "max_reconnects": 0, "timeout_seconds": 120},
        media=MediaSettings(artifact_dir=str(artifacts), allowed_local_roots=[str(paths.data_root), str(artifacts)]))
    for name, model in {
        "runtime": runtime_config, "debug": DebugConfig(console=False, jsonl_path=None),
        "channels": ChannelsConfig(channels=[channel]),
    }.items():
        (config / f"{name}.json").write_text(model.model_dump_json(indent=2), encoding="utf-8")
    runtime = LLMCoreRuntime(config, sovits_paths=paths)
    gateway = LLMCoreGateway(hub_config=HubRuntimeConfig(), core_runtime=runtime)
    speech = BeichenSpeechService(gateway=gateway, runtime=runtime,
        data_root=paths.data_root, timeout_seconds=120)
    receipts = []
    worker = None
    try:
        gateway.start()
        for index, text in enumerate(("你好。", "今天很好。"), start=1):
            started = perf_counter()
            media = speech.synthesize(text, channel_id="cpu-acceptance", model_id="native")
            assert media.media_type == "audio"
            source = next(item for item in media.sources if item.kind.value == "local_path")
            output = Path(source.value).resolve(strict=True)
            assert output.is_relative_to(artifacts.resolve())
            with wave.open(str(output), "rb") as audio:
                assert (audio.getnchannels(), audio.getsampwidth(), audio.getframerate()) == (1, 2, 32000)
                assert audio.getnframes() > 0 and any(audio.readframes(audio.getnframes()))
            health = runtime.health_snapshot()["channels"]["cpu-acceptance"]
            assert health["status"] == "ready"
            effective = health["effective"]
            assert effective["effective_mode"] == "cpu_fp32"
            assert effective["torch_version"] == "2.10.0+cpu"
            assert effective["engine_loads"] == 1 and effective["request_index"] == index
            assert effective["engine_reused"] is (index > 1)
            receipts.append({"output": str(output), "seconds": perf_counter() - started,
                "effective": effective})
            current = runtime.manager._adapters["cpu-acceptance"]._worker
            if worker is None:
                worker = current
            assert worker is current and worker.alive
    finally:
        gateway.stop()
        (tmp_path / "receipts.json").write_text(json.dumps(receipts, ensure_ascii=False, indent=2), encoding="utf-8")
    assert len(receipts) == 2
    assert worker is not None and not worker.alive and not worker.reader.is_alive()
