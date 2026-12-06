from __future__ import annotations

import json
from types import SimpleNamespace

import pytest

from core.beichen_hub.application import BeichenApplication
from core.beichen_hub.channel_mutations import (
    CHANNEL_AUTHORITY_PARENT, CHANNEL_PAUSE_OPERATION, CHANNEL_READY_OPERATION, BeichenChannelMutations,
)
from core.llm_core.config_store import ConfigStore, ConfigStoreError
from core.llm_core.contracts import ChannelConfig
from core.llm_core.search_channels import BeichenSearchChannels


def settings(api_key="native-old-key"):
    return {
        "channel_id": "native", "provider_id": "openai", "adapter": "openai",
        "base_url": "https://example.invalid/v1", "auth_kind": "bearer", "api_key": api_key,
        "models": [{"model_id": "native-model", "provider_model": "native-model", "operations": ["chat"]}],
    }


class Gateway:
    def __init__(self, store, *, reject_pause=False):
        self.store = store
        self.reject_pause = reject_pause
        self.events = []

    def request(self, *, parent_request_id, operation, payload, timeout_seconds):
        assert parent_request_id == CHANNEL_AUTHORITY_PARENT and timeout_seconds == 3.0
        self.events.append((operation, payload, self.store.load_registered_channels().catalog_revision))
        if operation == CHANNEL_PAUSE_OPERATION:
            return {"mutation_id": payload["mutation_id"], "paused": not self.reject_pause}
        assert operation == CHANNEL_READY_OPERATION
        return {"mutation_id": payload["mutation_id"], "accepted": True}


def owners(tmp_path, *, reject_pause=False):
    store = ConfigStore(tmp_path / "canonical" / "config", channel_permit_root=tmp_path / "permits")
    store.initialize_channels()
    store.add_channel(ChannelConfig.model_validate(settings()))
    search = BeichenSearchChannels(tmp_path / "canonical" / "search_channels.json", channel_permit_root=tmp_path / "permits")
    gateway = Gateway(store, reject_pause=reject_pause)
    owner = BeichenChannelMutations(gateway, store, search)
    store.bind_channel_mutations(owner)
    search.bind_channel_mutations(owner)
    return store, search, gateway, owner


def test_canonical_write_and_search_use_one_correlated_pause_and_readback(tmp_path):
    store, search, gateway, owner = owners(tmp_path)
    search.apply({"expected_revision": 0, "mutation_kind": "replace_policy", "backend": "deepseek_api",
                  "default_limit": 3, "request_timeout_seconds": 12.0})
    search.apply({"expected_revision": 1, "mutation_kind": "set_credential", "credential_value": "native-search-private"})
    before = owner.current_publication()
    store.update_channel("native", ChannelConfig.model_validate(settings("native-new-key")), expected_revision=2)
    assert [event[0] for event in gateway.events] == [CHANNEL_PAUSE_OPERATION, CHANNEL_READY_OPERATION] * 3
    for pause, ready in zip(gateway.events[::2], gateway.events[1::2], strict=True):
        assert pause[1]["mutation_id"] == ready[1]["mutation_id"]
        assert "native-search-private" not in json.dumps(ready[1])
        assert "native-new-key" not in json.dumps(ready[1])
    latest = owner.current_publication()
    assert latest["search_grant"] == before["search_grant"]
    assert latest["channel_grants"]["native"] != before["channel_grants"]["native"]
    assert gateway.events[-2][2] == 2 and gateway.events[-1][2] == 3


def test_unconfirmed_pause_prevents_both_durable_writes(tmp_path):
    store, search, gateway, _owner = owners(tmp_path, reject_pause=True)
    before = store.channels_path.read_bytes()
    with pytest.raises(ConfigStoreError, match="no change was written"):
        store.delete_channel("native")
    with pytest.raises(Exception, match="原设置未被替换"):
        search.apply({"expected_revision": 0, "mutation_kind": "replace_policy", "backend": "deepseek_api",
                      "default_limit": 3, "request_timeout_seconds": 12.0})
    assert store.channels_path.read_bytes() == before
    assert not (tmp_path / "canonical" / "search_channels.json").exists()
    assert [event[0] for event in gateway.events] == [CHANNEL_PAUSE_OPERATION] * 2


def test_native_ui_rollback_never_publishes_unactivated_catalog(tmp_path):
    store, _search, gateway, owner = owners(tmp_path)
    before = owner.current_publication()
    calls = []

    def reload():
        calls.append(store.load_registered_channels().channels[0].api_key)
        if len(calls) == 1:
            raise RuntimeError("runtime rejected the staged change")
        return {}

    app = object.__new__(BeichenApplication)
    app.llm_core_runtime = SimpleNamespace(config_store=store, reload_repair=reload)
    with pytest.raises(ValueError, match="prior catalog was restored"):
        app.save_llm_channel(settings("native-new-key"))
    assert calls == ["native-new-key", "native-old-key"]
    assert [event[0] for event in gateway.events] == [CHANNEL_PAUSE_OPERATION, CHANNEL_READY_OPERATION]
    assert owner.current_publication()["catalog_revision"] == before["catalog_revision"] + 2
    assert store.load_registered_channels().channels[0].api_key == "native-old-key"
