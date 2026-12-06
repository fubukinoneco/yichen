from types import SimpleNamespace
from pathlib import Path

import pytest

from core.llm_core.config_store import ConfigStore
from core.llm_core.contracts import ChannelConfig
from core.yichen_llm_workbench.v2.model_options import (
    ModelOption,
    ModelOptionUnavailable,
)
from core.yichen_llm_workbench.v2.production_config import (
    _configuration_model_options,
    _model_catalog,
)
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.shared_channel_catalog import (
    SharedWorkbenchProviderCatalog,
)
from tests.beichen_hub.test_furnace_private import _setup, _call, _binding


def test_legal_case_distinct_and_long_routes_keep_distinct_readable_labels(tmp_path):
    long_channel = "c" * 128
    long_model = "m" * 128
    source = {
        "Team-A": ["GPT", "gpt", "unique"],
        "team-a": ["gPt"],
        long_channel: [long_model, "m" * 63 + "X" + "m" * 64],
        "second": [long_model],
    }
    exported = {
        "catalog_generation": 2, "furnace_generation": 3,
        "channel_grants": {channel: "a" * 64 for channel in source},
        "channels": [
            {"channel_id": channel, "provider_id": "ollama", "adapter": "ollama", "channel_role": "chat",
             "enabled": True, "max_concurrent": 1, "auth_kind": "none", "native_web_search_enabled": False,
             "system_managed": False, "credential": None, "protocol": "chat", "options": {},
             "models": [{"model_id": model, "operations": ["chat"], "capabilities": [], "default_parameters": {}}
                        for model in models]}
            for channel, models in source.items()
        ],
    }
    reader = SharedWorkbenchProviderCatalog(tmp_path, furnace=SimpleNamespace(catalog=lambda: exported))
    candidate = reader.capture()
    catalog = _configuration_model_options(candidate.snapshot)
    names = {option.model_option_ref: option.display_name for option in catalog.options}
    assert set(names) == {provider_model_option_ref(channel, model)
                          for channel, models in source.items() for model in models}
    assert len({name.casefold() for name in names.values()}) == len(names)
    assert names[provider_model_option_ref("Team-A", "unique")] == "unique [Team-A]"
    assert all(len(name) <= 160 and " [" in name for name in names.values())
    assert all("m..." in names[provider_model_option_ref(long_channel, model)]
               and " [c" in names[provider_model_option_ref(long_channel, model)] for model in source[long_channel])
    assert all(catalog.resolve_legacy_route(channel, model) == provider_model_option_ref(channel, model)
               for channel, models in source.items() for model in models)
    bindings = {row.model_option_ref: row.private_route_binding for row in catalog.options}
    assert _model_catalog(tuple(candidate.physical.values()), bindings, catalog_revision=2) == catalog


def test_stock_owner_metadata_does_not_poison_model_options(tmp_path, monkeypatch):
    stock = ConfigStore(
        Path(__file__).resolve().parents[3] / "core/llm_core/config"
    ).load_registered_channels()
    ark = ChannelConfig(
        channel_id="fixture_ark",
        provider_id="volcengine",
        adapter="volcengine",
        enabled=True,
        auth_kind="bearer",
        api_key="synthetic-only",
        base_url="https://example.invalid/api/v3",
        models=[
            {
                "model_id": "ark-code-latest",
                "provider_model": "ark-code-latest",
                "operations": ["chat"],
                "capabilities": ["tool_calling", "streaming"],
            }
        ],
    )
    reviewer = ChannelConfig(
        channel_id="yichen_local",
        provider_id="yichen_local",
        adapter="llama_cpp",
        enabled=True,
        auth_kind="none",
        base_url="local://llama.cpp",
        max_concurrent=1,
        models=[
            {
                "model_id": "qwen3_5_0_8b_q8_0",
                "provider_model": "qwen3_5_0_8b_q8_0",
                "operations": ["chat"],
                "capabilities": ["local", "structured_output"],
            }
        ],
    )
    stt = ChannelConfig(
        channel_id="fixture_stt",
        provider_id="openai",
        adapter="openai",
        channel_role="stt",
        enabled=True,
        auth_kind="bearer",
        api_key="synthetic-only",
        base_url="http://127.0.0.1:18080",
        models=[
            {
                "model_id": "fixture_stt",
                "provider_model": "fixture_stt",
                "operations": ["speech_to_text"],
                "capabilities": ["audio_input", "zh-CN"],
            }
        ],
    )
    owner, core, gateway, checkpoint, calls, release = _setup(
        tmp_path, monkeypatch, [*stock.channels, ark, reviewer, stt]
    )
    try:
        exported = _call(owner, _binding("model-catalog", kind="catalog"), "catalog")
        exported.pop("next_cursor")
        exported["furnace_generation"] = 3
        reader = SharedWorkbenchProviderCatalog(
            tmp_path / "unused", furnace=SimpleNamespace(catalog=lambda: exported)
        )
        candidate = reader.capture()
        original = candidate.snapshot.model_dump(mode="json")
        options = _configuration_model_options(candidate.snapshot)
        assert any(
            "zh-CN" in model.capabilities
            for row in candidate.snapshot.channels
            for model in row.channel.models
        )
        assert all(
            "zh-CN" not in option.capabilities and "zh-cn" not in option.capabilities
            for option in options.options
        )
        speech = next(
            option
            for option in options.options
            if option.private_route_binding.channel_id == "gpt_sovits_minimal"
        )
        assert (
            "audio_output" in speech.capabilities and "offline" in speech.capabilities
        )
        assert (
            options.ensure_configurable(speech.model_option_ref, role="text_to_speech")
            == speech
        )
        with pytest.raises(ModelOptionUnavailable):
            options.ensure_configurable(speech.model_option_ref, role="chat")
        transcription = next(
            option
            for option in options.options
            if option.private_route_binding.channel_id == "fixture_stt"
        )
        assert transcription.capabilities == ("audio_input",)
        assert (
            options.ensure_configurable(
                transcription.model_option_ref, role="speech_to_text"
            )
            == transcription
        )
        with pytest.raises(ModelOptionUnavailable):
            options.ensure_configurable(transcription.model_option_ref, role="chat")
        for channel_id, role in (
            ("local_stt", "speech_to_text"),
            ("local_tts", "text_to_speech"),
        ):
            stock_option = next(
                option
                for option in options.options
                if option.private_route_binding.channel_id == channel_id
            )
            assert (
                options.ensure_configurable(stock_option.model_option_ref, role=role)
                == stock_option
            )
            with pytest.raises(ModelOptionUnavailable):
                options.ensure_configurable(stock_option.model_option_ref, role="chat")
        assert any(
            option.private_route_binding.channel_id == "fixture_ark"
            for option in options.options
        )
        assert any(
            option.private_route_binding.channel_id == "yichen_local"
            for option in options.options
        )
        bindings = {
            option.model_option_ref: option.private_route_binding
            for option in options.options
        }
        running = _model_catalog(
            tuple(row.channel for row in candidate.snapshot.channels),
            bindings,
            catalog_revision=candidate.snapshot.catalog_revision,
        )
        assert running == options
        assert candidate.snapshot.model_dump(mode="json") == original
        assert calls.empty()
        with pytest.raises(ValueError, match="invalid capability"):
            ModelOption.model_validate(
                {**speech.model_dump(mode="python"), "capabilities": ("zh-CN",)}
            )
    finally:
        release.set()
        owner.close()
        gateway.stop()
