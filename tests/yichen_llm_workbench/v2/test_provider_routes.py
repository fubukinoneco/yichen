from __future__ import annotations

from pydantic import SecretStr

import pytest

from core.yichen_llm_workbench.v2.credential_store import channel_credential_ref
from core.yichen_llm_workbench.v2.contracts import canonical_json_bytes
from core.yichen_llm_workbench.v2.provider_routes import (
    ManagedProviderRouteCatalog,
    ManagedProviderRouteCatalogError,
    build_managed_provider_route_catalog,
    physical_channel_matches_definition,
)


def _catalog_payload() -> dict[str, object]:
    return {
        "schema_version": "2.0",
        "channels": [
            {
                "channel_id": "remote-chat",
                "provider_id": "provider:remote",
                "adapter": "openai",
                "channel_role": "chat",
                "system_managed": False,
                "enabled": True,
                "native_web_search_enabled": False,
                "base_url": "https://example.invalid/v1",
                "auth_kind": "bearer",
                "max_concurrent": 1,
                "headers": {},
                "models": [
                    {
                        "model_id": "flash-chat",
                        "provider_model": "provider-model",
                        "operations": ["chat"],
                        "capabilities": ["structured_output"],
                        "default_parameters": {},
                    }
                ],
                "options": {"api_variant": "openai_chat_completions"},
                "credential_ref": channel_credential_ref("remote-chat"),
                "credential_present": True,
                "credential_generation": 3,
            },
            {
                "channel_id": "disabled-chat",
                "provider_id": "provider:disabled",
                "adapter": "ollama",
                "channel_role": "chat",
                "system_managed": False,
                "enabled": False,
                "native_web_search_enabled": False,
                "base_url": "http://127.0.0.1:11434/api",
                "auth_kind": "none",
                "max_concurrent": 1,
                "headers": {},
                "models": [],
                "options": {"api_variant": "native"},
                "credential_present": False,
                "credential_generation": 0,
            },
        ],
    }


def test_managed_route_builder_keeps_secret_out_and_materializes_one_generation() -> None:
    catalog = build_managed_provider_route_catalog(
        _catalog_payload(),
        existing_model_option_refs={
            ("remote-chat", "flash-chat"): "model:test-fire",
        },
    )
    assert type(catalog) is ManagedProviderRouteCatalog
    [channel] = catalog.channels
    [route] = catalog.routes
    assert route.model_option_ref == "model:test-fire"
    assert route.channel_definition_sha256 == channel.definition_sha256
    assert channel.credential_generation == 3
    assert "secret-value" not in repr(catalog)
    assert "api_key" not in catalog.model_dump_json()

    physical = channel.materialize_physical_channel(
        credential=SecretStr("secret-value"),
    )
    assert physical.api_key == "secret-value"
    assert physical_channel_matches_definition(
        physical,
        channel,
        credential=SecretStr("secret-value"),
    )
    assert not physical_channel_matches_definition(
        physical,
        channel,
        credential=SecretStr("different-secret"),
    )


def test_managed_route_builder_rejects_plaintext_and_unbacked_bearer_route() -> None:
    plaintext = _catalog_payload()
    rows = plaintext["channels"]
    assert isinstance(rows, list)
    rows[0]["api_key"] = "must-not-cross-builder"
    with pytest.raises(ManagedProviderRouteCatalogError, match="secret-free"):
        build_managed_provider_route_catalog(plaintext)

    unbacked = _catalog_payload()
    rows = unbacked["channels"]
    assert isinstance(rows, list)
    rows[0].pop("credential_ref")
    with pytest.raises(ManagedProviderRouteCatalogError, match="credential reference"):
        build_managed_provider_route_catalog(unbacked)


def test_managed_route_catalog_digest_rejects_tampering() -> None:
    catalog = build_managed_provider_route_catalog(_catalog_payload())
    values = catalog.model_dump(mode="json")
    values["catalog_sha256"] = "0" * 64
    with pytest.raises(ValueError, match="catalog digest"):
        ManagedProviderRouteCatalog.model_validate_json(canonical_json_bytes(values))
