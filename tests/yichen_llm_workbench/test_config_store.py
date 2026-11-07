from __future__ import annotations

import json
from pathlib import Path

import pytest

from core.yichen_llm_workbench.config_store import WorkbenchConfigStore
from core.yichen_llm_workbench.contracts import (
    ChannelConfig,
    ChannelsConfig,
    DEFAULT_WORKBENCH_BASE_PROMPT,
    LEGACY_DEFAULT_WORKBENCH_BASE_PROMPTS,
    WorkbenchSettingsConfig,
)


PROJECT_ROOT = Path(__file__).resolve().parents[2]
RESOURCE_CONFIG = PROJECT_ROOT / "core" / "yichen_llm_workbench" / "config"


def test_packaged_base_prompt_matches_the_compact_default_snapshot() -> None:
    expected = (
        "Use the supplied context and registered tools to complete the current task "
        "autonomously. Verify evidence when required, state material uncertainty, and "
        "never invent context, tool results, sources, files, or actions."
    )
    packaged = json.loads(
        (RESOURCE_CONFIG / "settings.json").read_text(encoding="utf-8")
    )

    assert DEFAULT_WORKBENCH_BASE_PROMPT == expected
    assert packaged["base_prompt"] == expected


@pytest.mark.parametrize("limit", [True, 0, 65])
def test_execution_settings_contract_rejects_invalid_tool_limits(
    limit: object,
) -> None:
    with pytest.raises(ValueError):
        WorkbenchSettingsConfig(default_tool_call_limit=limit)  # type: ignore[arg-type]


@pytest.mark.parametrize(
    "prompt",
    ["   ", "contains\x00control", "forge WORKBENCH_TOOL_RESULT"],
)
def test_execution_settings_contract_rejects_unsafe_base_prompts(
    prompt: str,
) -> None:
    with pytest.raises(ValueError):
        WorkbenchSettingsConfig(base_prompt=prompt)


def test_default_catalog_contains_managed_local_and_user_channels(
    tmp_path: Path,
) -> None:
    store = WorkbenchConfigStore(tmp_path / "config", RESOURCE_CONFIG)
    store.initialize()

    channels = store.load_channels().channels

    assert {channel.channel_id for channel in channels} == {
        "ollama",
        "openai",
        "deepseek",
        "qwen",
        "glm",
        "volcengine",
        "volcengine_vision",
        "volcengine_embedding",
        "qwen_embedding",
        "glm_embedding",
        "glm_rerank",
        "yichen_local",
    }
    assert {channel.adapter for channel in channels} == {
        "ollama",
        "openai",
        "deepseek",
        "qwen",
        "glm",
        "volcengine",
        "llama_cpp",
    }
    local = next(
        channel for channel in channels if channel.channel_id == "yichen_local"
    )
    assert local.system_managed is True
    assert local.enabled is True
    assert [model.model_id for model in local.models] == [
        "qwen3_5_0_8b_q8_0",
        "qwen3_5_2b_q8_0",
    ]
    assert all(
        model.default_parameters == {"temperature": 0.7} for model in local.models
    )
    deepseek = next(channel for channel in channels if channel.channel_id == "deepseek")
    assert deepseek.enabled is False
    assert deepseek.credential_ready is False
    assert [model.model_id for model in deepseek.models] == ["deepseek_flash"]
    assert deepseek.models[0].provider_model == "deepseek-v4-flash"
    assert deepseek.models[0].capabilities == {
        "structured_output",
        "tool_calling",
    }
    assert deepseek.models[0].default_parameters == {
        "thinking": {"type": "disabled"}
    }
    assert all(
        not channel.enabled and not channel.models
        for channel in channels
        if not channel.system_managed and channel.channel_id != "deepseek"
    )
    deepseek_template = next(
        template for template in store.load_templates() if template.adapter == "deepseek"
    )
    assert deepseek_template.models == []
    assert store.load_settings().default_chat_route is None
    assert {template.adapter for template in store.load_templates()} == {
        "ollama",
        "openai",
        "deepseek",
        "qwen",
        "glm",
        "volcengine",
    }


def test_system_channel_reconciliation_removes_obsolete_512_token_seed(
    tmp_path: Path,
) -> None:
    store = WorkbenchConfigStore(tmp_path / "config", RESOURCE_CONFIG)
    store.initialize()
    persisted = json.loads(store.channels_path.read_text(encoding="utf-8"))
    local = next(
        channel for channel in persisted["channels"] if channel["system_managed"]
    )
    for model in local["models"]:
        model["default_parameters"]["max_tokens"] = 512
    store.channels_path.write_text(
        json.dumps(persisted, ensure_ascii=False),
        encoding="utf-8",
    )

    store.initialize()

    reconciled = next(
        channel for channel in store.load_channels().channels if channel.system_managed
    )
    assert all(
        model.default_parameters == {"temperature": 0.7}
        for model in reconciled.models
    )


def test_existing_identity_adopts_missing_packaged_default_channels_once(
    tmp_path: Path,
) -> None:
    data_config = tmp_path / "existing" / "config"
    data_config.mkdir(parents=True)
    packaged = json.loads(
        (RESOURCE_CONFIG / "channels.json").read_text(encoding="utf-8")
    )
    old_channel_ids = {
        "yichen_local",
        "ollama",
        "openai",
        "deepseek",
        "qwen",
        "glm",
        "volcengine",
    }
    packaged["channels"] = [
        channel
        for channel in packaged["channels"]
        if channel["channel_id"] in old_channel_ids
    ]
    (data_config / "channels.json").write_text(
        json.dumps(packaged),
        encoding="utf-8",
    )
    (data_config / "settings.json").write_text(
        '{"schema_version":"1.0"}',
        encoding="utf-8",
    )

    store = WorkbenchConfigStore(data_config, RESOURCE_CONFIG)
    store.initialize()

    channel_ids = {channel.channel_id for channel in store.load_channels().channels}
    assert channel_ids == {
        "yichen_local",
        "ollama",
        "openai",
        "deepseek",
        "qwen",
        "glm",
        "volcengine",
        "volcengine_vision",
        "volcengine_embedding",
        "qwen_embedding",
        "glm_embedding",
        "glm_rerank",
    }
    marker = json.loads(
        (data_config / "packaged_channel_reconciliation.json").read_text(
            encoding="utf-8"
        )
    )
    assert marker["revision"] == "workbench-default-channels-v2"
    assert set(marker["adopted_channel_ids"]) == {
        "volcengine_vision",
        "volcengine_embedding",
        "qwen_embedding",
        "glm_embedding",
        "glm_rerank",
    }

    store.delete_channel("glm_rerank")
    store.initialize()
    channel_ids = {channel.channel_id for channel in store.load_channels().channels}
    assert "glm_rerank" not in channel_ids


def test_precreated_empty_data_and_config_directories_are_initialized(
    tmp_path: Path,
) -> None:
    data_config = tmp_path / "precreated-by-manager" / "config"
    data_config.mkdir(parents=True)
    store = WorkbenchConfigStore(data_config, RESOURCE_CONFIG)

    store.initialize()

    assert store.channels_path.is_file()
    assert store.runtime_path.is_file()
    assert store.settings_path.is_file()
    assert {channel.channel_id for channel in store.load_channels().channels} == {
        "ollama",
        "openai",
        "deepseek",
        "qwen",
        "glm",
        "volcengine",
        "volcengine_vision",
        "volcengine_embedding",
        "qwen_embedding",
        "glm_embedding",
        "glm_rerank",
        "yichen_local",
    }


def test_legacy_settings_are_canonicalized_and_partial_updates_preserve_fields(
    tmp_path: Path,
) -> None:
    store = WorkbenchConfigStore(tmp_path / "config", RESOURCE_CONFIG)
    store.initialize()
    legacy = {
        "schema_version": "1.0",
        "default_chat_route": None,
    }
    store.settings_path.write_text(json.dumps(legacy), encoding="utf-8")

    store.initialize()

    migrated = store.load_settings()
    assert migrated.default_tool_call_limit == 64
    assert migrated.base_prompt == DEFAULT_WORKBENCH_BASE_PROMPT
    assert json.loads(store.settings_path.read_text(encoding="utf-8")) == (
        migrated.model_dump(mode="json")
    )

    store.patch_settings(
        default_tool_call_limit=3,
        base_prompt="Use evidence and finish the current task.",
    )
    store.patch_settings(
        default_chat_route={
            "channel_id": "yichen_local",
            "model_id": "qwen3_5_0_8b_q8_0",
        }
    )
    preserved = store.load_settings()
    assert preserved.default_tool_call_limit == 3
    assert preserved.base_prompt == "Use evidence and finish the current task."


def test_only_the_known_builtin_identity_prompt_is_migrated(tmp_path: Path) -> None:
    store = WorkbenchConfigStore(tmp_path / "config", RESOURCE_CONFIG)
    store.initialize()
    (legacy_prompt,) = LEGACY_DEFAULT_WORKBENCH_BASE_PROMPTS
    legacy = store.load_settings().model_copy(update={"base_prompt": legacy_prompt})
    store.settings_path.write_text(
        json.dumps(legacy.model_dump(mode="json")),
        encoding="utf-8",
    )

    store.initialize()

    assert store.load_settings().base_prompt == DEFAULT_WORKBENCH_BASE_PROMPT

    custom_prompt = "Complete this task with my custom evidence policy."
    custom = store.load_settings().model_copy(update={"base_prompt": custom_prompt})
    store.settings_path.write_text(
        json.dumps(custom.model_dump(mode="json")),
        encoding="utf-8",
    )

    store.initialize()

    assert store.load_settings().base_prompt == custom_prompt


def test_legacy_explicit_tool_call_limit_is_not_replaced_by_the_new_default(
    tmp_path: Path,
) -> None:
    store = WorkbenchConfigStore(tmp_path / "config", RESOURCE_CONFIG)
    store.initialize()
    explicit = {
        "schema_version": "1.0",
        "default_chat_route": None,
        "default_tool_call_limit": 24,
    }
    store.settings_path.write_text(json.dumps(explicit), encoding="utf-8")

    store.initialize()

    assert store.load_settings().default_tool_call_limit == 24


def test_legacy_catalog_is_copied_once_and_local_channels_are_rejected(
    tmp_path: Path,
) -> None:
    legacy_path = tmp_path / "legacy.json"
    legacy_path.write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "channels": [
                    {
                        "channel_id": "local_placeholder",
                        "provider_id": "local",
                        "adapter": "local_placeholder",
                        "enabled": True,
                        "base_url": "",
                        "auth_kind": "none",
                        "api_key": "",
                        "max_concurrent": 1,
                        "headers": {},
                        "models": [],
                        "options": {},
                    },
                    {
                        "channel_id": "custom_openai",
                        "provider_id": "openai",
                        "adapter": "openai",
                        "enabled": True,
                        "base_url": "https://example.invalid/v1",
                        "auth_kind": "bearer",
                        "api_key": "sk-test-value",
                        "max_concurrent": 2,
                        "headers": {},
                        "models": [
                            {
                                "model_id": "model-a",
                                "provider_model": "model-a",
                                "operations": ["chat"],
                                "capabilities": [],
                                "default_parameters": {},
                            },
                            {
                                "model_id": "speech-model",
                                "provider_model": "speech-model",
                                "operations": ["text_to_speech"],
                                "capabilities": [],
                                "default_parameters": {},
                            },
                        ],
                        "options": {},
                    },
                    {
                        "channel_id": "local_qwen",
                        "provider_id": "qwen",
                        "adapter": "qwen",
                        "enabled": True,
                        "base_url": "https://example.invalid/v1",
                        "auth_kind": "bearer",
                        "api_key": "must-not-copy",
                        "max_concurrent": 1,
                        "headers": {},
                        "models": [],
                        "options": {},
                    },
                ],
            }
        ),
        encoding="utf-8",
    )
    store = WorkbenchConfigStore(tmp_path / "owned" / "config", RESOURCE_CONFIG)
    store.initialize()
    assert all(
        channel.channel_id != "custom_openai"
        for channel in store.load_channels().channels
    )
    store.initialize(legacy_channels_path=legacy_path)

    first = store.load_channels()
    copied = next(
        channel for channel in first.channels if channel.channel_id == "custom_openai"
    )
    assert copied.api_key == "sk-test-value"
    assert [model.model_id for model in copied.models] == ["model-a"]
    assert all(
        channel.channel_id not in {"local_placeholder", "local_speech", "local_qwen"}
        for channel in first.channels
    )
    assert any(channel.channel_id == "yichen_local" for channel in first.channels)
    marker = json.loads(
        (store.data_config_dir / "legacy_catalog_copy.json").read_text(encoding="utf-8")
    )
    assert marker["copied_channel_ids"] == ["custom_openai"]
    assert marker["rejected"] == [
        {
            "channel_id": "local_placeholder",
            "reason": "local_channel_excluded",
        },
        {"channel_id": "local_qwen", "reason": "local_channel_excluded"},
    ]

    legacy_path.write_text('{"schema_version":"1.0","channels":[]}', encoding="utf-8")
    store.initialize(legacy_channels_path=legacy_path)
    assert any(
        channel.channel_id == "custom_openai"
        for channel in store.load_channels().channels
    )


def test_late_legacy_migration_never_overwrites_existing_workbench_channel(
    tmp_path: Path,
) -> None:
    store = WorkbenchConfigStore(tmp_path / "owned" / "config", RESOURCE_CONFIG)
    store.initialize()
    channels = store.load_channels()
    original = next(
        channel for channel in channels.channels if channel.channel_id == "openai"
    )
    payload = original.model_dump(mode="json")
    payload.pop("native_web_search_enabled", None)
    payload.update(
        {
            "enabled": True,
            "base_url": "https://compatible.example/v1",
            "api_key": "workbench-owned-key",
            "models": [
                {
                    "model_id": "workbench-model",
                    "provider_model": "workbench-model",
                    "operations": ["chat"],
                    "capabilities": [],
                    "default_parameters": {},
                }
            ],
            "options": {"api_variant": "openai_chat_completions"},
        }
    )
    configured = ChannelConfig.model_validate(payload)
    store.replace_channels(
        ChannelsConfig(
            channels=[
                configured if channel.channel_id == "openai" else channel
                for channel in channels.channels
            ]
        )
    )

    legacy_path = tmp_path / "legacy.json"
    legacy_path.write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "channels": [
                    {
                        "channel_id": "openai",
                        "provider_id": "openai",
                        "adapter": "openai",
                        "enabled": False,
                        "base_url": "https://api.openai.com/v1",
                        "auth_kind": "bearer",
                        "api_key": "",
                        "max_concurrent": 1,
                        "headers": {},
                        "models": [],
                        "options": {"api_variant": "responses"},
                    }
                ],
            }
        ),
        encoding="utf-8",
    )

    store.initialize(legacy_channels_path=legacy_path)

    preserved = next(
        channel
        for channel in store.load_channels().channels
        if channel.channel_id == "openai"
    )
    assert preserved.base_url == "https://compatible.example/v1"
    assert preserved.api_key == "workbench-owned-key"
    assert [model.model_id for model in preserved.models] == ["workbench-model"]
    assert preserved.enabled is True
    marker = json.loads(
        (store.data_config_dir / "legacy_catalog_copy.json").read_text(encoding="utf-8")
    )
    assert marker["copied_channel_ids"] == []
    assert marker["rejected"] == [
        {"channel_id": "openai", "reason": "existing_channel_preserved"}
    ]


def test_first_initialization_can_import_same_id_legacy_channel(tmp_path: Path) -> None:
    packaged = json.loads(
        (RESOURCE_CONFIG / "channels.json").read_text(encoding="utf-8")
    )
    legacy_openai = next(
        channel for channel in packaged["channels"] if channel["channel_id"] == "openai"
    )
    legacy_openai.pop("native_web_search_enabled", None)
    legacy_openai.update(
        {
            "enabled": True,
            "base_url": "https://legacy-compatible.example/v1",
            "api_key": "legacy-key",
            "models": [
                {
                    "model_id": "legacy-model",
                    "provider_model": "legacy-model",
                    "operations": ["chat"],
                    "capabilities": [],
                    "default_parameters": {},
                }
            ],
            "options": {"api_variant": "openai_chat_completions"},
        }
    )
    legacy_path = tmp_path / "legacy.json"
    legacy_path.write_text(
        json.dumps({"schema_version": "1.0", "channels": [legacy_openai]}),
        encoding="utf-8",
    )
    store = WorkbenchConfigStore(tmp_path / "fresh" / "config", RESOURCE_CONFIG)

    store.initialize(legacy_channels_path=legacy_path)

    imported = next(
        channel
        for channel in store.load_channels().channels
        if channel.channel_id == "openai"
    )
    assert imported.base_url == "https://legacy-compatible.example/v1"
    assert imported.api_key == "legacy-key"
    assert [model.model_id for model in imported.models] == ["legacy-model"]


def test_existing_identity_receives_local_channel_without_overwriting_remote_default(
    tmp_path: Path,
) -> None:
    data_config = tmp_path / "existing" / "config"
    data_config.mkdir(parents=True)
    packaged_channels = json.loads(
        (RESOURCE_CONFIG / "channels.json").read_text(encoding="utf-8")
    )
    packaged_channels["channels"] = [
        channel
        for channel in packaged_channels["channels"]
        if not channel.get("system_managed")
    ]
    openai = next(
        channel
        for channel in packaged_channels["channels"]
        if channel["channel_id"] == "openai"
    )
    openai.update(
        {
            "enabled": True,
            "api_key": "existing-key",
            "models": [
                {
                    "model_id": "existing-model",
                    "provider_model": "existing-model",
                    "operations": ["chat"],
                    "capabilities": [],
                    "default_parameters": {},
                }
            ],
        }
    )
    (data_config / "channels.json").write_text(
        json.dumps(packaged_channels),
        encoding="utf-8",
    )
    (data_config / "settings.json").write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "default_chat_route": {
                    "channel_id": "openai",
                    "model_id": "existing-model",
                },
            }
        ),
        encoding="utf-8",
    )

    store = WorkbenchConfigStore(data_config, RESOURCE_CONFIG)
    store.initialize()

    channels = store.load_channels().channels
    preserved = next(channel for channel in channels if channel.channel_id == "openai")
    assert preserved.api_key == "existing-key"
    assert [model.model_id for model in preserved.models] == ["existing-model"]
    assert any(channel.system_managed for channel in channels)
    assert store.load_settings().default_chat_route == {
        "channel_id": "openai",
        "model_id": "existing-model",
    }


def test_existing_reserved_id_collision_preserves_user_channel_and_uses_fallback_id(
    tmp_path: Path,
) -> None:
    data_config = tmp_path / "collision" / "config"
    data_config.mkdir(parents=True)
    (data_config / "channels.json").write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "channels": [
                    {
                        "channel_id": "yichen_local",
                        "provider_id": "openai-compatible",
                        "adapter": "openai",
                        "enabled": True,
                        "base_url": "https://compatible.example/v1",
                        "auth_kind": "bearer",
                        "api_key": "preserved-key",
                        "max_concurrent": 1,
                        "headers": {},
                        "models": [
                            {
                                "model_id": "user-model",
                                "provider_model": "user-model",
                                "operations": ["chat"],
                                "capabilities": [],
                                "default_parameters": {},
                            }
                        ],
                        "options": {"api_variant": "openai_chat_completions"},
                    }
                ],
            }
        ),
        encoding="utf-8",
    )
    (data_config / "settings.json").write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "default_chat_route": {
                    "channel_id": "yichen_local",
                    "model_id": "user-model",
                },
            }
        ),
        encoding="utf-8",
    )

    store = WorkbenchConfigStore(data_config, RESOURCE_CONFIG)
    store.initialize()

    channels = store.load_channels().channels
    user_channel = next(
        channel
        for channel in channels
        if channel.channel_id == "yichen_local" and not channel.system_managed
    )
    local_channel = next(channel for channel in channels if channel.system_managed)
    assert user_channel.api_key == "preserved-key"
    assert local_channel.channel_id == "yichen_local_builtin"
    assert store.load_settings().default_chat_route == {
        "channel_id": "yichen_local",
        "model_id": "user-model",
    }

    store.save_settings(
        WorkbenchSettingsConfig(
            default_chat_route={
                "channel_id": "yichen_local_builtin",
                "model_id": "qwen3_5_0_8b_q8_0",
            }
        )
    )
    store.delete_channel("yichen_local")
    store.initialize()

    local_channel = next(
        channel for channel in store.load_channels().channels if channel.system_managed
    )
    assert local_channel.channel_id == "yichen_local_builtin"
    assert store.load_settings().default_chat_route == {
        "channel_id": "yichen_local_builtin",
        "model_id": "qwen3_5_0_8b_q8_0",
    }


def test_missing_settings_do_not_select_the_experimental_local_fallback(
    tmp_path: Path,
) -> None:
    data_config = tmp_path / "collision-without-settings" / "config"
    data_config.mkdir(parents=True)
    (data_config / "channels.json").write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "channels": [
                    {
                        "channel_id": "yichen_local",
                        "provider_id": "openai-compatible",
                        "adapter": "openai",
                        "enabled": True,
                        "base_url": "https://compatible.example/v1",
                        "auth_kind": "bearer",
                        "api_key": "preserved-key",
                        "max_concurrent": 1,
                        "headers": {},
                        "models": [
                            {
                                "model_id": "user-model",
                                "provider_model": "user-model",
                                "operations": ["chat"],
                                "capabilities": [],
                                "default_parameters": {},
                            }
                        ],
                        "options": {"api_variant": "openai_chat_completions"},
                    }
                ],
            }
        ),
        encoding="utf-8",
    )

    store = WorkbenchConfigStore(data_config, RESOURCE_CONFIG)
    store.initialize()

    local_channel = next(
        channel for channel in store.load_channels().channels if channel.system_managed
    )
    assert local_channel.channel_id == "yichen_local_builtin"
    assert store.load_settings().default_chat_route is None


def test_missing_packaged_default_stays_unselected_after_reconciliation(
    tmp_path: Path,
) -> None:
    data_config = tmp_path / "adopt-default" / "config"
    data_config.mkdir(parents=True)
    packaged_channels = json.loads(
        (RESOURCE_CONFIG / "channels.json").read_text(encoding="utf-8")
    )
    packaged_channels["channels"] = [
        channel
        for channel in packaged_channels["channels"]
        if not channel.get("system_managed")
    ]
    (data_config / "channels.json").write_text(
        json.dumps(packaged_channels),
        encoding="utf-8",
    )
    (data_config / "settings.json").write_text(
        '{"schema_version":"1.0","default_chat_route":null}',
        encoding="utf-8",
    )
    store = WorkbenchConfigStore(data_config, RESOURCE_CONFIG)

    store.initialize()
    assert store.load_settings().default_chat_route is None

    store.save_settings(WorkbenchSettingsConfig(default_chat_route=None))
    store.initialize()
    assert store.load_settings().default_chat_route is None
