import json
from pathlib import Path

import pytest

from core.yichen_llm_workbench.v2.config import (
    RoleModelDefaults,
    WorkbenchV2Settings,
    atomic_write_json,
)
from core.yichen_llm_workbench.v2.control_settings import WorkbenchV2SettingsStore
from core.yichen_llm_workbench.v2.credential_store import channel_credential_ref
from core.yichen_llm_workbench.v2.provider_management import (
    ProviderCatalogApplyRequest,
    ProviderCatalogAuthority,
    ProviderCatalogCredentialConflict,
    ProviderCatalogIdempotencyConflict,
    ProviderCatalogMutationDisposition,
    ProviderCatalogPartialCommitError,
    ProviderCatalogPutChannelMutation,
    ProviderCatalogRemoveChannelMutation,
    ProviderCatalogRevisionConflict,
    ProviderCatalogSetCredentialMutation,
    ProviderCatalogSetEnabledMutation,
    ProviderCatalogSnapshotRequest,
    ProviderChannelDraft,
    ProviderManagementError,
    provider_catalog_request_sha256,
    provider_model_option_ref,
)


def _local_channel() -> dict[str, object]:
    return {
        "channel_id": "yichen_local",
        "provider_id": "yichen_local",
        "adapter": "llama_cpp",
        "channel_role": "chat",
        "system_managed": True,
        "enabled": True,
        "native_web_search_enabled": False,
        "base_url": "local://llama.cpp",
        "auth_kind": "none",
        "max_concurrent": 1,
        "headers": {},
        "models": [
            {
                "model_id": "qwen3_5_0_8b_q8_0",
                "provider_model": "qwen3_5_0_8b_q8_0",
                "operations": ["chat"],
                "capabilities": ["local", "structured_output"],
                "default_parameters": {},
            }
        ],
        "options": {"context_size": 16384, "threads": 1},
        "credential_present": False,
        "credential_generation": 0,
    }


def _external_channel(*, enabled: bool = False) -> dict[str, object]:
    return {
        "channel_id": "volcengine_test",
        "provider_id": "volcengine",
        "adapter": "volcengine",
        "channel_role": "chat",
        "system_managed": False,
        "enabled": enabled,
        "native_web_search_enabled": False,
        "base_url": "https://ark.cn-beijing.volces.com/api/v3",
        "auth_kind": "bearer",
        "max_concurrent": 1,
        "headers": {},
        "models": [
            {
                "model_id": "ark_code_latest",
                "provider_model": "ark-code-latest",
                "operations": ["chat"],
                "capabilities": ["structured_output", "tool_calling"],
                "default_parameters": {},
            }
        ],
        "options": {"api_variant": "openai_chat_completions"},
        "credential_ref": channel_credential_ref("volcengine_test"),
        "credential_present": False,
        "credential_generation": 0,
    }


def _seed(root: Path) -> ProviderCatalogAuthority:
    atomic_write_json(
        root / "channels.json",
        {
            "schema_version": "2.0",
            "channels": [_local_channel(), _external_channel()],
        },
    )
    authority = ProviderCatalogAuthority(root, clock_ms=lambda: 1_777_400_000_000)
    snapshot = authority.initialize()
    assert snapshot.catalog_revision == 1
    return authority


def _request(
    *,
    revision: int,
    mutation: object,
    key: str,
) -> ProviderCatalogApplyRequest:
    return ProviderCatalogApplyRequest(
        operation="llm.management.providers.apply",
        caller_idempotency_key=key,
        expected_revision=revision,
        mutation=mutation,
    )


def _apply(
    authority: ProviderCatalogAuthority,
    request: ProviderCatalogApplyRequest,
    *,
    nonce: str,
):
    return authority.apply_mutation(
        request,
        command_ref="provider-command:" + nonce * 64,
        request_sha256=provider_catalog_request_sha256(request),
        applied_at_unix_ms=1_777_400_000_001,
    )


def test_snapshot_migrates_same_secret_free_channels_document_once(tmp_path: Path) -> None:
    authority = _seed(tmp_path)

    snapshot = authority.snapshot()
    raw = json.loads((tmp_path / "channels.json").read_text(encoding="utf-8"))
    external = next(
        item for item in snapshot.channels if item.channel.channel_id == "volcengine_test"
    )

    assert snapshot.catalog_revision == 1
    assert raw["provider_catalog_revision"] == 1
    assert raw["provider_catalog_sha256"] == snapshot.catalog_sha256
    assert raw["provider_catalog_apply_receipts"] == []
    assert external.credential is not None
    assert external.credential.credential_present is False
    assert external.credential.masked_tail is None
    assert all("api_key" not in row for row in raw["channels"])
    assert ProviderCatalogSnapshotRequest(
        operation="llm.management.providers.snapshot"
    ).schema_version == "2.0"


def test_retired_2b_reconciliation_clears_settings_refs(tmp_path: Path) -> None:
    local = _local_channel()
    local["models"][0].update(
        model_id="qwen3_5_2b_q8_0", provider_model="qwen3_5_2b_q8_0",
    )
    atomic_write_json(tmp_path / "channels.json", {
        "schema_version": "2.0", "channels": [local],
    })
    reference = provider_model_option_ref("yichen_local", "qwen3_5_2b_q8_0")
    store = WorkbenchV2SettingsStore(tmp_path)
    store.initialize(WorkbenchV2Settings(
        default_main_model_ref=reference, default_approval_model_ref=reference,
        role_default_model_refs=RoleModelDefaults(chat=reference),
        allowed_child_model_refs=(reference,),
    ))
    authority = ProviderCatalogAuthority(tmp_path)
    assert authority._reconcile_retired_bundled_chat_models() == frozenset({reference})
    settings = store.load()
    assert settings.revision == 2
    assert settings.default_main_model_ref is None
    assert settings.default_approval_model_ref is None
    assert settings.role_default_model_refs == RoleModelDefaults()
    assert settings.allowed_child_model_refs == ()
    assert authority.snapshot().channels == ()


def test_reconciliation_preserves_pinned_08b_in_mixed_catalog(tmp_path: Path) -> None:
    local = _local_channel()
    local["models"].append({
        **local["models"][0], "model_id": "qwen3_5_2b_q8_0",
        "provider_model": "qwen3_5_2b_q8_0",
    })
    atomic_write_json(tmp_path / "channels.json", {
        "schema_version": "2.0", "channels": [local, _external_channel()],
    })
    authority = ProviderCatalogAuthority(tmp_path)
    before = authority.initialize()
    receipt = _apply(authority, _request(
        revision=before.catalog_revision, key="before-retirement",
        mutation=ProviderCatalogSetEnabledMutation(channel_id="volcengine_test", enabled=False),
    ), nonce="a").receipt
    reference = provider_model_option_ref("yichen_local", "qwen3_5_0_8b_q8_0")
    store = WorkbenchV2SettingsStore(tmp_path)
    store.initialize(WorkbenchV2Settings(
        default_main_model_ref=reference, default_approval_model_ref=reference,
        role_default_model_refs=RoleModelDefaults(chat=reference),
        allowed_child_model_refs=(reference,),
    ))
    settings_before = store.settings_path.read_bytes()
    expected = before.route_payload()
    for row in expected["channels"]:
        row["models"] = [
            model for model in row["models"] if model["model_id"] != "qwen3_5_2b_q8_0"
        ]
    assert authority._reconcile_retired_bundled_chat_models() == frozenset({
        provider_model_option_ref("yichen_local", "qwen3_5_2b_q8_0"),
    })
    after = authority.snapshot()
    assert after.route_payload() == expected
    assert after.catalog_revision == before.catalog_revision + 1
    assert authority._reconcile_retired_bundled_chat_models() == frozenset()
    assert authority.snapshot() == after
    assert store.settings_path.read_bytes() == settings_before
    raw = json.loads(authority.channels_path.read_text(encoding="utf-8"))
    assert raw["provider_catalog_apply_receipts"] == [receipt.model_dump(mode="json")]


def test_credential_rotation_is_cas_redacted_and_replay_checks_real_secret(
    tmp_path: Path,
) -> None:
    authority = _seed(tmp_path)
    secret = "TEST_ONLY_PROVIDER_SECRET_9876"
    request = _request(
        revision=1,
        key="set-volcengine-test-key",
        mutation=ProviderCatalogSetCredentialMutation(
            channel_id="volcengine_test",
            expected_credential_generation=0,
            credential_value=secret,
        ),
    )

    result = _apply(authority, request, nonce="a")
    replay = _apply(authority, request, nonce="a")
    persisted = (tmp_path / "channels.json").read_text(encoding="utf-8")

    assert result.disposition is ProviderCatalogMutationDisposition.APPLIED
    assert result.snapshot.catalog_revision == 2
    assert result.receipt.credential_generation == 1
    assert secret not in repr(result)
    assert secret not in persisted
    assert replay.disposition is ProviderCatalogMutationDisposition.REPLAYED
    assert replay.receipt == result.receipt

    conflicting = _request(
        revision=1,
        key="set-volcengine-test-key",
        mutation=ProviderCatalogSetCredentialMutation(
            channel_id="volcengine_test",
            expected_credential_generation=0,
            credential_value="TEST_ONLY_PROVIDER_SECRET_DIFFERENT",
        ),
    )
    with pytest.raises(ProviderCatalogIdempotencyConflict):
        _apply(authority, conflicting, nonce="a")


def test_credential_preflight_is_read_only_and_idempotent_write_keeps_revision(
    tmp_path: Path,
) -> None:
    authority = _seed(tmp_path)
    first = _request(
        revision=1,
        key="set-first-secret",
        mutation=ProviderCatalogSetCredentialMutation(
            channel_id="volcengine_test",
            expected_credential_generation=0,
            credential_value="TEST_ONLY_PROVIDER_SECRET_0001",
        ),
    )
    before = (tmp_path / "channels.json").read_bytes()
    snapshot, receipt, replayed = authority.preflight_mutation(
        first,
        command_ref="provider-command:" + "b" * 64,
        request_sha256=provider_catalog_request_sha256(first),
    )

    assert snapshot.catalog_revision == 1
    assert receipt is None
    assert replayed is False
    assert (tmp_path / "channels.json").read_bytes() == before
    _apply(authority, first, nonce="b")

    repeated = _request(
        revision=2,
        key="set-same-secret",
        mutation=ProviderCatalogSetCredentialMutation(
            channel_id="volcengine_test",
            expected_credential_generation=1,
            credential_value="TEST_ONLY_PROVIDER_SECRET_0001",
        ),
    )
    result = _apply(authority, repeated, nonce="0")

    assert result.disposition is ProviderCatalogMutationDisposition.NO_CHANGE
    assert result.snapshot.catalog_revision == 2
    assert result.receipt.changed is False
    assert authority.snapshot().catalog_revision == 2


def test_enable_requires_configured_credential_then_exposes_second_route(
    tmp_path: Path,
) -> None:
    authority = _seed(tmp_path)
    enable_without_credential = _request(
        revision=1,
        key="enable-without-secret",
        mutation=ProviderCatalogSetEnabledMutation(
            channel_id="volcengine_test",
            enabled=True,
        ),
    )
    with pytest.raises(ProviderManagementError, match="lacks a credential"):
        _apply(authority, enable_without_credential, nonce="b")

    set_credential = _request(
        revision=1,
        key="set-before-enable",
        mutation=ProviderCatalogSetCredentialMutation(
            channel_id="volcengine_test",
            expected_credential_generation=0,
            credential_value="TEST_ONLY_PROVIDER_SECRET_1234",
        ),
    )
    _apply(authority, set_credential, nonce="c")
    enable = _request(
        revision=2,
        key="enable-after-secret",
        mutation=ProviderCatalogSetEnabledMutation(
            channel_id="volcengine_test",
            enabled=True,
        ),
    )
    result = _apply(authority, enable, nonce="d")
    routes = result.snapshot.route_catalog()

    assert result.disposition is ProviderCatalogMutationDisposition.APPLIED
    assert {route.model_option_ref for route in routes.routes} == {
        provider_model_option_ref("yichen_local", "qwen3_5_0_8b_q8_0"),
        provider_model_option_ref("volcengine_test", "ark_code_latest"),
    }


def test_remove_rejects_a_current_v2_settings_reference(tmp_path: Path) -> None:
    authority = _seed(tmp_path)
    set_credential = _request(
        revision=1,
        key="set-before-settings",
        mutation=ProviderCatalogSetCredentialMutation(
            channel_id="volcengine_test",
            expected_credential_generation=0,
            credential_value="TEST_ONLY_PROVIDER_SECRET_5678",
        ),
    )
    _apply(authority, set_credential, nonce="e")
    enable = _request(
        revision=2,
        key="enable-before-settings",
        mutation=ProviderCatalogSetEnabledMutation(
            channel_id="volcengine_test",
            enabled=True,
        ),
    )
    _apply(authority, enable, nonce="f")
    external_ref = provider_model_option_ref("volcengine_test", "ark_code_latest")
    WorkbenchV2SettingsStore(tmp_path).initialize(
        WorkbenchV2Settings(
            default_main_model_ref=external_ref,
            role_default_model_refs=RoleModelDefaults(chat=external_ref),
        )
    )
    before = (tmp_path / "channels.json").read_bytes()
    remove = _request(
        revision=3,
        key="remove-configured-route",
        mutation=ProviderCatalogRemoveChannelMutation(channel_id="volcengine_test"),
    )

    with pytest.raises(ProviderManagementError, match="remove a configured"):
        _apply(authority, remove, nonce="0")

    assert (tmp_path / "channels.json").read_bytes() == before


def test_non_chat_channel_is_preserved_but_cannot_be_enabled_as_a_v2_route(
    tmp_path: Path,
) -> None:
    authority = _seed(tmp_path)
    vision = ProviderChannelDraft(
        channel_id="volcengine_vision_test",
        provider_id="volcengine",
        adapter="volcengine",
        channel_role="vision",
        enabled=False,
        native_web_search_enabled=False,
        base_url="https://ark.cn-beijing.volces.com/api/v3",
        auth_kind="bearer",
        max_concurrent=1,
        headers={},
        models=(),
        options={"api_variant": "openai_chat_completions"},
    )
    put = _request(
        revision=1,
        key="put-non-chat",
        mutation=ProviderCatalogPutChannelMutation(channel=vision),
    )
    _apply(authority, put, nonce="1")
    enable = _request(
        revision=2,
        key="enable-non-chat",
        mutation=ProviderCatalogSetEnabledMutation(
            channel_id="volcengine_vision_test",
            enabled=True,
        ),
    )

    with pytest.raises(ProviderManagementError, match="non-chat"):
        _apply(authority, enable, nonce="2")


def _channel_save(authority, *, key="unified-save", **changes):
    draft = next(item.channel for item in authority.snapshot().channels
                 if item.channel.channel_id == "volcengine_test")
    channel = draft.model_copy(update=changes.pop("channel_updates", {}))
    return _request(
        revision=authority.snapshot().catalog_revision, key=key,
        mutation=ProviderCatalogPutChannelMutation(channel=channel, **changes),
    )


@pytest.mark.parametrize("new_channel", [False, True])
def test_channel_save_commits_definition_enablement_and_secret_once(tmp_path, new_channel):
    authority = _seed(tmp_path)
    secret = "TEST_ONLY_UNIFIED_KEY_9876"
    request = _channel_save(
        authority, channel_updates={"enabled": True, **(
            {"channel_id": "brand_new"} if new_channel else {})},
        credential_action="set", expected_credential_generation=0, credential_value=secret,
    )
    before = {path.name: path.read_bytes() for path in tmp_path.glob("*.json")}
    authority.preflight_mutation(request, command_ref="provider-command:" + "1" * 64,
                                request_sha256=provider_catalog_request_sha256(request))
    assert {path.name: path.read_bytes() for path in tmp_path.glob("*.json")} == before
    result = _apply(authority, request, nonce="1")
    projection = next(item for item in result.snapshot.channels
                      if item.channel.channel_id == request.mutation.channel.channel_id)
    assert projection.channel.enabled
    assert projection.credential.generation == 1
    assert projection.credential.credential_present
    assert result.snapshot.catalog_revision == 2
    assert result.receipt.credential_generation == 1
    assert _apply(authority, request, nonce="1").disposition is ProviderCatalogMutationDisposition.REPLAYED
    assert secret not in (tmp_path / "channels.json").read_text(encoding="utf-8")
    assert secret not in repr(result)
    changed_secret = _request(revision=1, key=request.caller_idempotency_key,
        mutation=ProviderCatalogPutChannelMutation(
            channel=request.mutation.channel, credential_action="set",
            expected_credential_generation=0, credential_value="different-fixture-key"))
    with pytest.raises(ProviderCatalogIdempotencyConflict):
        _apply(authority, changed_secret, nonce="1")


def test_channel_save_keep_rotation_clear_and_cas(tmp_path):
    authority = _seed(tmp_path)
    first = _channel_save(authority, credential_action="set", expected_credential_generation=0,
                          credential_value="fixture-first-key", channel_updates={"enabled": True})
    _apply(authority, first, nonce="1")
    same = _channel_save(authority, credential_action="set", expected_credential_generation=1,
                         credential_value="fixture-first-key")
    assert _apply(authority, same, nonce="2").disposition is ProviderCatalogMutationDisposition.NO_CHANGE
    keep = _channel_save(authority, channel_updates={"max_concurrent": 2})
    result = _apply(authority, keep, nonce="3")
    assert result.snapshot.catalog_revision == 3
    assert authority.credential_store.describe_channel("volcengine_test").generation == 1
    stale_generation = _channel_save(authority, credential_action="set", expected_credential_generation=0,
                                     credential_value="fixture-second-key")
    with pytest.raises(ProviderCatalogCredentialConflict):
        _apply(authority, stale_generation, nonce="4")
    with pytest.raises(ProviderCatalogRevisionConflict):
        _apply(authority, first, nonce="5")
    rotate = _channel_save(authority, credential_action="set", expected_credential_generation=1,
                           credential_value="fixture-second-key")
    _apply(authority, rotate, nonce="6")
    invalid_clear = _channel_save(authority, credential_action="clear", expected_credential_generation=2)
    with pytest.raises(ProviderManagementError, match="lacks a credential"):
        _apply(authority, invalid_clear, nonce="7")
    clear = _channel_save(authority, credential_action="clear", expected_credential_generation=2,
                          channel_updates={"enabled": False})
    result = _apply(authority, clear, nonce="8")
    assert result.receipt.credential_generation == 3
    assert not authority.credential_store.describe_channel("volcengine_test").credential_present
    assert _apply(authority, clear, nonce="8").disposition is ProviderCatalogMutationDisposition.REPLAYED


@pytest.mark.parametrize("invalid", ["secret", "settings", "receipt-capacity"])
def test_channel_save_prevalidates_before_any_secret_write(tmp_path, monkeypatch, invalid):
    authority = _seed(tmp_path)
    request = _channel_save(authority, credential_action="set", expected_credential_generation=0,
                            credential_value="invalid whitespace" if invalid == "secret" else "fixture-key",
                            channel_updates={"enabled": True})
    if invalid == "settings":
        WorkbenchV2SettingsStore(tmp_path).initialize(WorkbenchV2Settings(
            default_main_model_ref="model:missing", role_default_model_refs=RoleModelDefaults(chat="model:missing")))
    if invalid == "receipt-capacity":
        monkeypatch.setattr("core.yichen_llm_workbench.v2.provider_management.MAX_PROVIDER_CATALOG_RECEIPTS", 0)
    before = {path.name: path.read_bytes() for path in tmp_path.glob("*.json")}
    with pytest.raises(ProviderManagementError):
        _apply(authority, request, nonce="1")
    assert {path.name: path.read_bytes() for path in tmp_path.glob("*.json")} == before


def test_channel_save_reports_partial_commit_not_rollback(tmp_path, monkeypatch):
    authority = _seed(tmp_path)
    request = _channel_save(authority, credential_action="set", expected_credential_generation=0,
                            credential_value="fixture-key", channel_updates={"enabled": True})
    def fail(_payload):
        raise ProviderManagementError("injected catalog failure")
    monkeypatch.setattr(authority, "_write_payload_locked", fail)
    with pytest.raises(ProviderCatalogPartialCommitError):
        _apply(authority, request, nonce="1")
    assert authority.credential_store.describe_channel("volcengine_test").generation == 1
    raw = json.loads((tmp_path / "channels.json").read_text(encoding="utf-8"))
    assert raw["provider_catalog_apply_receipts"] == []
    assert "fixture-key" not in json.dumps(raw)
