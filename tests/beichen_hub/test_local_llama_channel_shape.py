from __future__ import annotations

from contextlib import nullcontext

import pytest
from pydantic import ValidationError

from core.llm_core.channel_registry import (
    ChannelRegistry,
    ChannelRegistryError,
    public_channel,
    supports_registered_channel_role,
    system_managed_channel,
)
from core.llm_core.contracts import (
    CHANNEL_ROLE_OPERATIONS,
    ChannelConfig,
    ChannelsConfig,
    Operation,
)
from core.yichen_llm_workbench.contracts import ChannelConfig as WorkbenchChannelConfig
from core.yichen_llm_workbench.v2.provider_management import ProviderChannelDraft
from core.yichen_llm_workbench.v2.shared_channel_catalog import SharedWorkbenchProviderCatalog


MODEL_ID = "qwen3_5_0_8b_q8_0"


def _model_row(**changes) -> dict:
    return {
        "model_id": MODEL_ID,
        "provider_model": MODEL_ID,
        "operations": ["chat"],
        **changes,
    }


def _local_row() -> dict:
    return {
        "channel_id": "yichen_local",
        "provider_id": "yichen_local",
        "adapter": "llama_cpp",
        "channel_role": "chat",
        "enabled": False,
        "base_url": "local://llama.cpp",
        "auth_kind": "none",
        "api_key": "",
        "credential_ref": "",
        "headers": {},
        "max_concurrent": 1,
        "native_web_search_enabled": False,
        "models": [_model_row()],
    }


@pytest.fixture
def local_channel() -> ChannelConfig:
    return ChannelConfig.model_validate(_local_row())


def test_local_shape_is_plain_canonical_metadata(local_channel) -> None:
    assert "system_managed" not in ChannelConfig.model_fields
    assert "system_managed" not in local_channel.model_dump(mode="json")
    assert len(local_channel.models) == 1
    model = local_channel.models[0]
    assert model.model_id == model.provider_model == MODEL_ID
    assert model.operations == {Operation.CHAT}

    config = ChannelsConfig(channels=[local_channel])
    projected = public_channel(config, local_channel)
    assert projected["channel"]["system_managed"] is True
    assert projected["credential"] is None
    assert projected["routable"] is False
    assert projected["unavailable_reason"] == "channel-unavailable"
    assert SharedWorkbenchProviderCatalog._draft(local_channel) is None
    assert local_channel.enabled is False


def test_enabled_in_memory_shape_projects_to_workbench(local_channel) -> None:
    # Projection-only fixture: no catalog is initialized, written, or published.
    channel = ChannelConfig.model_validate({
        **local_channel.model_dump(mode="json"), "enabled": True,
    })
    draft = SharedWorkbenchProviderCatalog._draft(channel)
    assert isinstance(draft, ProviderChannelDraft)
    assert draft.system_managed is True

    physical = WorkbenchChannelConfig.model_validate({
        **draft.model_dump(mode="python"), "api_key": "",
    })
    assert physical.system_managed is True
    assert physical.channel_id == physical.provider_id == "yichen_local"
    assert physical.base_url == "local://llama.cpp"
    assert len(physical.models) == 1
    assert physical.models[0].model_id == physical.models[0].provider_model == MODEL_ID
    assert {operation.value for operation in physical.models[0].operations} == {"chat"}


@pytest.mark.parametrize("changes", [
    {"channel_id": "other-local"},
    {"channel_id": "yichen_local_builtin"},
    {"provider_id": "other-provider"},
    *({"channel_role": role} for role in CHANNEL_ROLE_OPERATIONS if role != "chat"),
    {"auth_kind": "bearer"},
    {"api_key": "shape-test-value"},
    {"credential_ref": "env:YICHEN_LLM_LLAMA_CPP_TEST"},
    {"headers": {"X-Request-ID": "shape-test"}},
    {"headers": {"Authorization": "shape-test-value"}},
    {"max_concurrent": 0},
    {"max_concurrent": 2},
    {"native_web_search_enabled": True},
])
def test_local_shape_rejects_identity_and_policy_changes(changes) -> None:
    with pytest.raises(ValidationError):
        ChannelConfig.model_validate({**_local_row(), **changes})


@pytest.mark.parametrize("base_url", [
    "",
    "local://other",
    "local://llama.cpp/",
    "local://llama.cpp/path",
    "local://llama.cpp?query=1",
    "local://llama.cpp#fragment",
    "local://user@llama.cpp",
    "LOCAL://llama.cpp",
    "http://127.0.0.1:8080",
    "https://example.invalid/v1",
])
def test_local_shape_rejects_other_urls(base_url) -> None:
    with pytest.raises(ValidationError):
        ChannelConfig.model_validate({**_local_row(), "base_url": base_url})


@pytest.mark.parametrize("changes", [
    {"model_id": "other-model"},
    {"provider_model": "other-model"},
    {"provider_model": "qwen3_5_2b_q8_0"},
    {"model_id": "qwen3_5_2b_q8_0", "provider_model": "qwen3_5_2b_q8_0"},
])
def test_local_shape_rejects_other_model_selectors(changes) -> None:
    with pytest.raises(ValidationError):
        ChannelConfig.model_validate({**_local_row(), "models": [_model_row(**changes)]})


@pytest.mark.parametrize("operations", [
    [],
    *[[operation.value] for operation in Operation if operation != Operation.CHAT],
    ["chat", "embedding"],
    ["unknown"],
])
def test_local_shape_requires_chat_only(operations) -> None:
    with pytest.raises(ValidationError):
        ChannelConfig.model_validate({
            **_local_row(), "models": [_model_row(operations=operations)],
        })


@pytest.mark.parametrize("models", [[], [_model_row(), _model_row()]])
def test_local_shape_requires_exactly_one_model(models) -> None:
    with pytest.raises(ValidationError):
        ChannelConfig.model_validate({**_local_row(), "models": models})


@pytest.mark.parametrize("base_url", [
    "local://llama.cpp",
    "local://other",
    "https://user@example.invalid/v1",
    "https://example.invalid/v1?query=1",
    "https://example.invalid/v1#fragment",
    "http://example.invalid/v1",
])
def test_local_url_exception_does_not_relax_remote_validation(base_url) -> None:
    row = {
        **_local_row(), "channel_id": "remote", "provider_id": "openai",
        "adapter": "openai", "auth_kind": "bearer",
        "base_url": "https://example.invalid/v1",
    }
    remote = ChannelConfig.model_validate(row)
    assert system_managed_channel(remote.channel_id, remote.adapter) is False
    with pytest.raises(ValidationError):
        ChannelConfig.model_validate({**row, "base_url": base_url})


@pytest.mark.parametrize("role", [
    *CHANNEL_ROLE_OPERATIONS, "speech_to_text", "text_to_speech", "unknown",
])
def test_local_role_visibility_is_chat_only(role) -> None:
    assert supports_registered_channel_role("llama_cpp", role) is (role == "chat")
    assert supports_registered_channel_role("openai", "chat") is True
    assert supports_registered_channel_role("openai", "vision") is True
    assert supports_registered_channel_role("openai", "rerank") is False


@pytest.mark.parametrize("adapter", [
    "llama_cpp", "local_placeholder", "local_speech", "gpt_sovits_minimal",
])
def test_local_and_existing_protected_adapters_remain_system_managed(adapter) -> None:
    assert system_managed_channel("yichen_local", adapter) is True
    assert system_managed_channel("managed-ocr-shape-test", "openai") is True


def _denial_registry(config: ChannelsConfig) -> ChannelRegistry:
    # Only the store methods evidenced before apply's denial guards are needed.
    # Avoid constructor initialization or any persistent catalog writes.
    class GuardStore:
        def channel_transaction(self):
            return nullcontext()

        def load_registered_channels(self):
            return config

        @staticmethod
        def credential_generation(current, channel_id):
            return current.credential_generations.get(channel_id, 0)

    registry = ChannelRegistry.__new__(ChannelRegistry)
    registry.store = GuardStore()
    return registry


@pytest.mark.parametrize("kind", [
    "put_channel", "set_enabled", "remove_channel", "set_credential", "clear_credential",
])
def test_registry_apply_protects_existing_local_channel(local_channel, kind) -> None:
    config = ChannelsConfig(channels=[local_channel])
    registry = _denial_registry(config)
    mutation = {"mutation_kind": kind, "channel_id": local_channel.channel_id}
    if kind == "put_channel":
        incoming = public_channel(config, local_channel)["channel"]
        mutation = {
            "mutation_kind": kind, "channel": {**incoming, "system_managed": False},
        }
    elif kind == "set_enabled":
        mutation["enabled"] = True
    elif kind in {"set_credential", "clear_credential"}:
        mutation["expected_credential_generation"] = 0
        if kind == "set_credential":
            mutation["credential_value"] = "shape-test-value"

    with pytest.raises(ChannelRegistryError) as error:
        registry.apply({"expected_revision": config.catalog_revision, "mutation": mutation})
    assert error.value.code == "beichen.channels.system_channel_read_only"
    assert config.channels == [local_channel]
    assert local_channel.enabled is False


@pytest.mark.parametrize("system_managed", [None, False, True])
def test_role_visibility_does_not_allow_public_local_creation(local_channel, system_managed) -> None:
    config = ChannelsConfig(channels=[])
    registry = _denial_registry(config)
    incoming = public_channel(config, local_channel)["channel"]
    if system_managed is None:
        del incoming["system_managed"]
    else:
        incoming["system_managed"] = system_managed

    with pytest.raises(ChannelRegistryError) as error:
        registry.apply({
            "expected_revision": config.catalog_revision,
            "mutation": {"mutation_kind": "put_channel", "channel": incoming},
        })
    expected = "system_channel_read_only" if system_managed is True else "channel_operation_unsupported"
    assert error.value.code == "beichen.channels." + expected
    assert config.channels == []
