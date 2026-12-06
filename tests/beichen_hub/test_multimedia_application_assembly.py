from __future__ import annotations

import json
from pathlib import Path

from core.beichen_hub import BeichenApplication, LLMCoreMaintenanceConfig
from core.beichen_hub.multimedia_toolkit.provider import MultimediaCapabilityProvider
from core.beichen_hub.multimedia_toolkit.runtime import MediaRuntime
from core.llm_core.config_store import ConfigStore


def test_normal_application_assembles_media_and_chart_without_rewriting_channels(
    tmp_path: Path, config_dir: Path,
) -> None:
    channels_path = config_dir / "channels.json"
    channels = json.loads(channels_path.read_text(encoding="utf-8"))
    configured = next(item for item in channels["channels"] if item["models"])
    channel_id = configured["channel_id"]
    configured["enabled"] = False
    channels_path.write_text(json.dumps(channels), encoding="utf-8")
    stored = channels_path.read_bytes()

    app = BeichenApplication(
        project_root=tmp_path,
        core_config_dir=config_dir,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    media = next(provider for provider in app.capability_registry._providers
                 if isinstance(provider, MultimediaCapabilityProvider))
    try:
        assert media.service.cache.root.is_relative_to(tmp_path.resolve())
        assert media.service.runtime.root == MediaRuntime.bundled_program_root() / "runtime" / "media"
        assert not media.service.runtime.root.is_relative_to(tmp_path.resolve())
        assert media.service.transcribe_file.__self__ is app.speech
        assert media.service.model_image_max_bytes <= app.llm_core_runtime.artifacts.settings.max_inline_bytes
        registrations = [item for provider in app.capability_registry._providers
                         if provider.provider_id in {"beichen.multimedia", "beichen.data_chart"}
                         for item in provider.load()]
        identifiers = {item.definition.capability_id for item in registrations}
        assert {"beichen.multimedia.read_media", "beichen.multimedia.read_segments",
                "beichen.multimedia.extract_frames", "beichen.data_chart.render"} <= identifiers
        protocols = [item for provider in app.sequence_protocols._providers for item in provider.load()]
        assert any(item.protocol_id == "beichen.media.reading" for item in protocols)
        normal = app.llm_core_runtime.config_store.load_channels()
        isolated = ConfigStore(config_dir).load_channels()
        assert next(item for item in normal.channels if item.channel_id == channel_id).enabled
        assert not next(item for item in isolated.channels if item.channel_id == channel_id).enabled
        assert channels_path.read_bytes() == stored
    finally:
        media.service.cache.close()
        app.stop()
