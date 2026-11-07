"""Release-level preservation checks; no workbench kernel or live data changes."""
from __future__ import annotations

import json
from pathlib import Path
import shutil
from types import SimpleNamespace

from core.beichen_hub.sidecar_application import _prepare_llm_config
from core.llm_core.config_store import ConfigStore
from core.llm_core.contracts import ChannelConfig
from core.yichen_llm_workbench.config_store import WorkbenchConfigStore
from core.yichen_llm_workbench.contracts import ChannelConfig as WorkbenchChannel


ROOT = Path(__file__).resolve().parents[1]


def change_packaged_defaults(path: Path) -> None:
    payload = json.loads(path.read_text(encoding="utf-8"))
    for channel in payload["channels"]:
        if channel["channel_id"] == "openai":
            channel.pop("native_web_search_enabled", None)
            channel["base_url"] = "https://new-packaged-default.invalid/v1"
            channel["options"] = {"packaged_default_changed": True}
        if channel.get("adapter") == "gpt_sovits_minimal":
            channel["options"]["voice"] = "official-base"
    path.write_text(json.dumps(payload, ensure_ascii=False, indent=2), encoding="utf-8")


def user_chat_payload(channel):
    payload = channel.model_dump(mode="json")
    payload.pop("native_web_search_enabled", None)
    payload.update(enabled=True, base_url="https://user-retained.invalid/v1",
        api_key="isolated-test-key-not-a-real-credential", headers={"X-User-Setting": "keep"},
        models=[{"model_id": "user-chat", "provider_model": "user-chat",
            "operations": ["chat"], "capabilities": [], "default_parameters": {"temperature": 0.37}}],
        options={"api_variant": "openai_chat_completions"})
    return payload


def test_beichen_upgrade_keeps_user_chat_and_voice_when_packaged_defaults_change(tmp_path):
    resource = tmp_path / "resource"
    source = resource / "core/llm_core/config"
    shutil.copytree(ROOT / "core/llm_core/config", source)
    data = tmp_path / "data"
    data.mkdir()
    roots = SimpleNamespace(resource_root=resource, data_root=data)
    target = _prepare_llm_config(roots)
    store = ConfigStore(target)
    channels = store.load_channels().channels
    chat = next(channel for channel in channels if channel.channel_id == "openai")
    store.update_channel("openai", ChannelConfig.model_validate(user_chat_payload(chat)))
    speech = next(channel for channel in channels if channel.adapter == "gpt_sovits_minimal")
    payload = speech.model_dump(mode="json")
    payload["options"].update(voice="user-saved-voice", mode="cpu_fp32", num_threads=3,
        references={"user-saved-voice": {"audio": "references/user.wav", "text": "retained reference", "language": "en"}})
    store.update_channel(speech.channel_id, ChannelConfig.model_validate(payload))
    expected = {channel.channel_id: channel.model_dump(mode="json")
        for channel in store.load_channels().channels if channel.channel_id in {"openai", speech.channel_id}}
    change_packaged_defaults(source / "channels.json")
    for _ in range(2):
        _prepare_llm_config(roots)
        actual = {channel.channel_id: channel.model_dump(mode="json")
            for channel in store.load_channels().channels if channel.channel_id in expected}
        assert actual == expected


def test_workbench_upgrade_and_restart_keep_saved_user_channel(tmp_path):
    source = tmp_path / "resource-config"
    shutil.copytree(ROOT / "core/yichen_llm_workbench/config", source)
    store = WorkbenchConfigStore(tmp_path / "data-config", source)
    store.initialize()
    original = next(channel for channel in store.load_channels().channels if channel.channel_id == "openai")
    store.update_channel("openai", WorkbenchChannel.model_validate(user_chat_payload(original)))
    expected = next(channel.model_dump(mode="json") for channel in store.load_channels().channels
        if channel.channel_id == "openai")
    change_packaged_defaults(source / "channels.json")
    for _ in range(2):
        WorkbenchConfigStore(store.data_config_dir, source).initialize()
        actual = next(channel.model_dump(mode="json") for channel in store.load_channels().channels
            if channel.channel_id == "openai")
        assert actual == expected
