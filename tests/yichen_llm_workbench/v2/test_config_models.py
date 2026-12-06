from __future__ import annotations

import json
import shutil
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace

import pytest
from pydantic import ValidationError

import core.yichen_llm_workbench.v2.control_settings as control_settings_module
from core.yichen_llm_workbench.v2.approval_review import require_approval_model
from core.yichen_llm_workbench.v2.config import (
    DEFAULT_ACTIVE_MAIN_SLOTS,
    DEFAULT_CHILD_SLOTS_PER_MAIN,
    DEFAULT_COMPRESSION_TARGET_TOKENS,
    MAX_CONTEXT_WINDOW_TOKENS,
    MAX_TECHNICAL_SLOT_VALUE,
    MIN_CONTEXT_WINDOW_TOKENS,
    RoleModelDefaults,
    SettingEffectCategory,
    WorkbenchV2Settings,
    migrate_legacy_settings,
)
from core.yichen_llm_workbench.v2.contracts import canonical_sha256
from core.yichen_llm_workbench.v2.control_settings import (
    CONTROL_SETTINGS_AUTHORITY_KIND,
    ControlSettingsError,
    ControlSettingsService,
    SettingsAuthorityExceeded,
    SettingsIdempotencyConflict,
    SettingsModelUnavailable,
    SettingsPatchInvalid,
    SettingsReceiptCapacityExhausted,
    SettingsRevisionConflict,
    WorkbenchV2SettingsStore,
)
from core.yichen_llm_workbench.v2.identity_contracts import DisplayLanguage
from core.yichen_llm_workbench.v2.model_options import (
    ModelHealth,
    ModelOperation,
    ModelOption,
    ModelOptionCatalog,
    ModelOptionUnavailable,
    PrivateRouteBinding,
)
from core.yichen_llm_workbench.v2.name_catalog import NameCatalog
from core.yichen_llm_workbench.v2.production_config import prepare_workbench_v2_configuration
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.shared_channel_catalog import SharedWorkbenchChannelCache
from tests.yichen_llm_workbench.v2.phase_gate import PhaseGate
from core.yichen_llm_workbench.v2.budget import B06ConflictError

from ..channel_fixture import beichen_roots, fixture_search_registry


SHA_A = "a" * 64
SHA_B = "b" * 64
_REVIEWER_REF = "model:local.qwen3_5_0_8b_q8_0"


@pytest.mark.parametrize("patch", [
    {"active_main_slots": 0}, {"active_main_slots": MAX_TECHNICAL_SLOT_VALUE + 1},
    {"unknown-private-field": "private-input"},
])
def test_invalid_settings_patch_has_a_typed_safe_rejection(tmp_path, model_catalog, patch):
    service, store = _service(tmp_path, model_catalog)
    before = store.settings_path.read_bytes()
    with pytest.raises(SettingsPatchInvalid) as rejected:
        service.apply(patch, expected_revision=1)
    assert "private" not in str(rejected.value)
    assert store.settings_path.read_bytes() == before


@pytest.mark.parametrize("failure", [B06ConflictError, RuntimeError])
def test_only_budget_conflict_is_classified_as_settings_authority_exceeded(tmp_path, model_catalog, failure):
    def preflight(_settings):
        raise failure("private-preflight-message")

    service, store = _service(tmp_path, model_catalog, settings_preflight=preflight)
    before = store.settings_path.read_bytes()
    with pytest.raises(ControlSettingsError) as rejected:
        service.apply({"child_slots_per_main": 4}, expected_revision=1)
    assert isinstance(rejected.value, SettingsAuthorityExceeded) is (failure is B06ConflictError)
    assert "private-preflight-message" not in str(rejected.value)
    assert store.settings_path.read_bytes() == before


def _option(
    reference: str,
    display_name: str,
    *,
    channel: str,
    model: str,
    operations: tuple[ModelOperation, ...] = (ModelOperation.CHAT,),
    capabilities: tuple[str, ...] = ("tool_calling",),
    enabled: bool = True,
    health: ModelHealth = ModelHealth.HEALTHY,
) -> ModelOption:
    return ModelOption(
        model_option_ref=reference,
        display_name=display_name,
        operations=operations,
        capabilities=capabilities,
        enabled=enabled,
        health=health,
        fallback_model_option_refs=(),
        private_route_binding=PrivateRouteBinding(
            channel_id=channel,
            provider_id=f"provider-{channel}",
            model_id=model,
            adapter_id="openai-compatible",
            definition_fingerprint=SHA_A if channel.endswith("a") else SHA_B,
            credential_ref=(
                "credential.workbench.channel.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            ),
            credential_generation=3,
        ),
    )


def test_bundled_model_is_only_an_approval_option(tmp_path):

    model_id = "qwen3_5_0_8b_q8_0"
    local_ref, remote_ref = "model:local." + model_id, "model:remote." + model_id
    local = _option(local_ref, "Bundled reviewer", channel="yichen_local", model=model_id,
                    capabilities=("local", "structured_output")).model_copy(update={
        "private_route_binding": PrivateRouteBinding(channel_id="yichen_local", provider_id="yichen_local",
                                                     model_id=model_id, adapter_id="llama_cpp"),
    })
    remote = _option(remote_ref, "Remote Qwen", channel="remote", model=model_id,
                     capabilities=("structured_output", "approval_review_only")).model_copy(update={
        "fallback_model_option_refs": (local_ref,),
    })
    catalog = ModelOptionCatalog(catalog_revision=1, catalog_version="test.v2", source="fixture", options=(local, remote))
    assert require_approval_model(catalog, local_ref) == local
    assert catalog.ensure_configurable(remote_ref, role="chat") == remote
    assert not catalog.resolve(remote_ref, settings_revision=1).fallback_model_option_refs
    with pytest.raises(ModelOptionUnavailable, match="approval review only"):
        catalog.resolve(local_ref, settings_revision=1)
    public = {row.model_option_ref: row.capabilities for row in catalog.public_projection(settings_revision=1).options}
    assert "approval_review_only" in public[local_ref] and "approval_review_only" not in public[remote_ref]

    store = WorkbenchV2SettingsStore(tmp_path)
    store.initialize(WorkbenchV2Settings(default_main_model_ref=remote_ref))
    service = ControlSettingsService(store, catalog, NameCatalog.load_managed())
    for patch in ({"default_main_model_ref": local_ref}, {"role_default_model_refs": {"chat": local_ref}},
                  {"allowed_child_model_refs": [local_ref]}):
        with pytest.raises(SettingsModelUnavailable):
            service.apply(patch, expected_revision=1)
        assert store.load().revision == 1
    service.apply({"default_approval_model_ref": local_ref}, expected_revision=1)
    assert store.load().default_approval_model_ref == local_ref
    assert store.load().default_main_model_ref == remote_ref


def _furnace_channel(channel_id, model_id, adapter, *, enabled=True, operations=("chat",)):
    return {
        "channel_id": channel_id, "provider_id": channel_id, "adapter": adapter,
        "channel_role": "chat", "enabled": enabled, "max_concurrent": 1, "auth_kind": "none",
        "native_web_search_enabled": False, "system_managed": adapter == "llama_cpp",
        "credential": None, "protocol": "other", "options": {}, "models": [{
            "model_id": model_id, "operations": list(operations),
            "capabilities": ["structured_output"], "default_parameters": {},
        }],
    }


def _bundled_reviewer(**kwargs):
    return _furnace_channel("yichen_local", "qwen3_5_0_8b_q8_0", "llama_cpp", **kwargs)


@pytest.fixture
def configuration_roots(tmp_path):
    resources = tmp_path / "resources"
    config = Path("core/yichen_llm_workbench/config")
    shutil.copytree(Path(__file__).resolve().parents[3] / config, resources / config)
    roots = beichen_roots(tmp_path, data_root=tmp_path / "state", resource_root=resources)
    catalog = {}
    cache = SharedWorkbenchChannelCache(
        roots.channel_config_root, roots.search_channel_config,
        channel_permit_root=roots.channel_permit_root,
        furnace=SimpleNamespace(catalog=lambda: catalog),
    )

    def publish(*channels):
        revision = cache.fence.current().state_revision + 1
        grants = {row["channel_id"]: canonical_sha256(row) for row in channels}
        catalog.update(channels=list(channels), catalog_generation=revision,
                       furnace_generation=1, channel_grants=grants)
        search = fixture_search_registry(roots)
        cache.fence.publish({
            "state_revision": revision, "status": "ready", "catalog_revision": revision,
            "channel_grants": grants, **search.safety_projection(search.read_configuration()),
        })
        cache.publish(cache.capture(timeout_seconds=0))

    return replace(roots, _channel_cache=cache), publish


def test_fresh_settings_seed_bundled_reviewer_and_preserve_user_choices(configuration_roots):
    roots, publish = configuration_roots
    publish(_bundled_reviewer(), _furnace_channel("other", "structured", "ollama"))
    state = prepare_workbench_v2_configuration(roots=roots)
    store = state.settings_store
    service = ControlSettingsService(store, state.model_options, state.name_catalog)
    settings = store.load()
    assert settings.default_approval_model_ref == _REVIEWER_REF
    assert settings.revision == 1 and not state.chat_configured and not settings.allowed_child_model_refs
    document = json.loads(store.settings_path.read_text(encoding="utf-8"))
    assert document["canonical_model_choices"] == {"default_approval_model_ref": canonical_sha256(_REVIEWER_REF)}
    with pytest.raises(SettingsModelUnavailable):
        service.apply({"default_main_model_ref": _REVIEWER_REF}, expected_revision=1)

    alternative = provider_model_option_ref("other", "structured")
    for revision, reference in ((1, alternative), (2, None)):
        service.apply({"default_approval_model_ref": reference}, expected_revision=revision)
        original = store.settings_path.read_bytes()
        reopened = prepare_workbench_v2_configuration(roots=roots).settings_store
        assert reopened.load().default_approval_model_ref == reference
        assert reopened.settings_path.read_bytes() == original


@pytest.mark.parametrize("initial_catalog", [
    None,
    _bundled_reviewer(enabled=False),
    _bundled_reviewer(operations=("embedding",)),
    _furnace_channel("yichen_local", "qwen3_5_0_8b_q8_0", "ollama"),
], ids=["unpublished", "disabled", "not-chat", "same-ref-collision"])
def test_unqualified_initial_catalog_does_not_seed_or_backfill(configuration_roots, initial_catalog):
    roots, publish = configuration_roots
    if initial_catalog is not None:
        publish(initial_catalog)
    original = prepare_workbench_v2_configuration(roots=roots).settings_store
    assert original.load().default_approval_model_ref is None
    raw = original.settings_path.read_bytes()

    publish(_bundled_reviewer())
    reopened = prepare_workbench_v2_configuration(roots=roots).settings_store
    assert reopened.load().default_approval_model_ref is None
    assert reopened.settings_path.read_bytes() == raw


def test_saved_bundled_approval_cannot_redirect_to_same_ref_legacy_chat(configuration_roots):
    roots, publish = configuration_roots
    publish(_bundled_reviewer())
    original = prepare_workbench_v2_configuration(roots=roots)
    assert original.settings_store.load().default_approval_model_ref == _REVIEWER_REF
    assert require_approval_model(original.model_options, _REVIEWER_REF).private_route_binding.reviewer_only
    raw = original.settings_store.settings_path.read_bytes()

    publish(_furnace_channel("yichen_local", "qwen3_5_0_8b_q8_0", "ollama"))
    reopened = prepare_workbench_v2_configuration(roots=roots)
    saved = reopened.settings_store.load().default_approval_model_ref
    assert saved == _REVIEWER_REF and reopened.settings_store.settings_path.read_bytes() == raw
    assert not reopened.model_options.ensure_configurable(saved, role="chat").private_route_binding.reviewer_only
    with pytest.raises(ModelOptionUnavailable, match="reserved bundled reviewer reference"):
        require_approval_model(reopened.model_options, saved)


@pytest.fixture
def model_catalog() -> ModelOptionCatalog:
    return ModelOptionCatalog(
        catalog_revision=7,
        catalog_version="managed-2026-08-24",
        source="current-person Workbench managed model options",
        options=(
            _option(
                "model-option.primary",
                "Primary",
                channel="private-channel-a",
                model="private-model-a",
                capabilities=("tool_calling", "vision_input"),
            ),
            _option(
                "model-option.child",
                "Child",
                channel="private-channel-b",
                model="private-model-b",
                health=ModelHealth.DEGRADED,
            ),
            _option(
                "model-option.embedding",
                "Embedding",
                channel="private-channel-c",
                model="private-model-c",
                operations=(ModelOperation.EMBEDDING,),
                capabilities=(),
            ),
            _option(
                "model-option.disabled",
                "Disabled",
                channel="private-channel-d",
                model="private-model-d",
                enabled=False,
                health=ModelHealth.UNAVAILABLE,
            ),
        ),
    )


def _configured_settings() -> WorkbenchV2Settings:
    return WorkbenchV2Settings(
        default_main_model_ref="model-option.primary",
        role_default_model_refs=RoleModelDefaults(
            chat="model-option.primary",
            vision="model-option.primary",
            embedding="model-option.embedding",
        ),
        allowed_child_model_refs=("model-option.primary", "model-option.child"),
    )


def _service(
    tmp_path: Path,
    model_catalog: ModelOptionCatalog,
    *,
    settings_preflight=None,
) -> tuple[ControlSettingsService, WorkbenchV2SettingsStore]:
    store = WorkbenchV2SettingsStore(tmp_path)
    store.initialize(_configured_settings())
    return (
        ControlSettingsService(
            store,
            model_catalog,
            NameCatalog.load_managed(),
            settings_preflight=settings_preflight,
        ),
        store,
    )


def test_v2_defaults_are_adjustable_defaults_not_fixed_tool_limits() -> None:
    settings = WorkbenchV2Settings()

    assert settings.active_main_slots == DEFAULT_ACTIVE_MAIN_SLOTS == 5
    assert settings.child_slots_per_main == DEFAULT_CHILD_SLOTS_PER_MAIN == 3
    assert settings.compression_target_tokens == DEFAULT_COMPRESSION_TARGET_TOKENS == 256_000
    assert settings.agent_name_display_locale is DisplayLanguage.ZH_CN
    assert "default_tool_call_limit" not in WorkbenchV2Settings.model_fields
    assert "tool_budget" not in settings.model_dump(mode="json")

    with pytest.raises(ValidationError):
        WorkbenchV2Settings.model_validate_json(
            json.dumps(
                {
                    **settings.model_dump(mode="json"),
                    "default_tool_call_limit": 64,
                }
            )
        )

    adjusted = WorkbenchV2Settings(
        active_main_slots=37,
        child_slots_per_main=0,
        compression_target_tokens=128_000,
    )
    assert adjusted.active_main_slots == 37
    assert adjusted.child_slots_per_main == 0
    assert adjusted.compression_target_tokens == 128_000
    with pytest.raises(ValidationError):
        WorkbenchV2Settings(
            compression_target_tokens=MIN_CONTEXT_WINDOW_TOKENS - 1
        )
    with pytest.raises(ValidationError):
        WorkbenchV2Settings(compression_target_tokens=256_001)


def test_legacy_settings_read_projects_routes_and_drops_tool_counter() -> None:
    fixture_path = Path(
        "artifacts/reports/fixtures/llm_workbench_redesign_b00/v1_config_shapes.json"
    )
    legacy = json.loads(fixture_path.read_text(encoding="utf-8"))["settings.json"]

    migrated = migrate_legacy_settings(
        legacy,
        route_resolver=lambda channel, model: (
            "model-option.primary"
            if (channel, model) == ("fixture-channel", "fixture-model")
            else None
        ),
    )

    assert migrated.default_main_model_ref == "model-option.primary"
    assert migrated.role_default_model_refs.chat == "model-option.primary"
    assert migrated.allowed_child_model_refs == ()
    assert migrated.revision == 1
    assert "default_tool_call_limit" not in migrated.model_dump(mode="json")


def test_legacy_store_remains_read_only_until_first_revisioned_v2_write(
    tmp_path: Path,
    model_catalog: ModelOptionCatalog,
) -> None:
    fixture_path = Path(
        "artifacts/reports/fixtures/llm_workbench_redesign_b00/v1_config_shapes.json"
    )
    legacy = json.loads(fixture_path.read_text(encoding="utf-8"))["settings.json"]
    settings_path = tmp_path / "settings.json"
    settings_path.write_text(json.dumps(legacy), encoding="utf-8")
    original = settings_path.read_bytes()
    store = WorkbenchV2SettingsStore(
        tmp_path,
        legacy_route_resolver=lambda channel, model: (
            model_catalog.resolve_legacy_route(channel, model)
        ),
    )

    loaded = store.load()
    assert loaded.revision == 1
    assert settings_path.read_bytes() == original

    updated, receipt = store.apply_patch(
        {"active_main_slots": 9},
        expected_revision=1,
    )
    persisted = json.loads(settings_path.read_text(encoding="utf-8"))
    assert updated.revision == receipt.settings_revision == 2
    assert persisted["schema_version"] == "2.0"
    assert persisted["document_kind"] == CONTROL_SETTINGS_AUTHORITY_KIND
    assert persisted["settings"]["revision"] == 2
    assert "default_tool_call_limit" not in persisted


def test_logical_model_projection_never_exposes_private_route(
    model_catalog: ModelOptionCatalog,
) -> None:
    public = model_catalog.public_projection(settings_revision=11)
    serialized = json.dumps(public.model_dump(mode="json"), ensure_ascii=False)

    assert "model-option.primary" in serialized
    for private_value in (
        "private-channel-a",
        "private-model-a",
        "provider-private-channel-a",
        "credential.workbench.channel",
        "definition_fingerprint",
        "private_route_binding",
    ):
        assert private_value not in serialized

    resolved = model_catalog.resolve(
        "model-option.primary",
        settings_revision=11,
    )
    assert resolved.private_route_binding.channel_id == "private-channel-a"
    assert resolved.private_route_binding.model_id == "private-model-a"
    assert resolved.settings_revision == 11
    assert len(resolved.private_route_fingerprint) == 64

    reordered = model_catalog.model_copy(
        update={"options": tuple(reversed(model_catalog.options))}
    )
    assert (
        reordered.resolve("model-option.primary", settings_revision=11)
        .private_route_fingerprint
        == resolved.private_route_fingerprint
    )


def test_private_model_route_accepts_only_workbench_channel_credentials() -> None:
    binding = PrivateRouteBinding(
        channel_id="channel-a",
        provider_id="provider-a",
        model_id="model-a",
        adapter_id="adapter-a",
    )

    with pytest.raises(ValidationError):
        PrivateRouteBinding(
            **{
                **binding.model_dump(mode="python"),
                "credential_ref": (
                    "credential.database.postgres.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                ),
            }
        )
    with pytest.raises(ValidationError):
        PrivateRouteBinding(
            **{
                **binding.model_dump(mode="python"),
                "credential_generation": 1,
            }
        )


def test_disabled_model_option_fails_closed_at_route_resolution(
    model_catalog: ModelOptionCatalog,
) -> None:
    with pytest.raises(ModelOptionUnavailable):
        model_catalog.resolve("model-option.disabled", settings_revision=2)


def test_control_apply_uses_expected_revision_and_reports_effect_boundaries(
    tmp_path: Path,
    model_catalog: ModelOptionCatalog,
) -> None:
    service, store = _service(tmp_path, model_catalog)

    snapshot, receipt = service.apply(
        {
            "active_main_slots": 12,
            "child_slots_per_main": 7,
            "compression_target_tokens": 128_000,
        },
        expected_revision=1,
    )

    assert snapshot.settings.revision == receipt.settings_revision == 2
    effects = {change.field_name: change.effect_category for change in receipt.changes}
    assert effects == {
        "active_main_slots": SettingEffectCategory.NEXT_ACQUISITION,
        "child_slots_per_main": SettingEffectCategory.NEXT_ACQUISITION,
        "compression_target_tokens": SettingEffectCategory.NEXT_TASK,
    }
    assert store.load().active_main_slots == 12

    with pytest.raises(SettingsRevisionConflict) as stale:
        service.apply({"active_main_slots": 13}, expected_revision=1)
    assert stale.value.current_revision == 2
    assert store.load().active_main_slots == 12

    same_snapshot, no_change = service.apply(
        {"active_main_slots": 12},
        expected_revision=2,
    )
    assert not no_change.changed
    assert same_snapshot.settings.revision == 2


def test_control_apply_receipt_replays_across_restart_and_rejects_key_reuse(
    tmp_path: Path,
    model_catalog: ModelOptionCatalog,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(control_settings_module, "MAX_SETTINGS_APPLY_RECEIPTS", 1)
    service, _store = _service(tmp_path, model_catalog)
    command_ref = "control-command:" + "1" * 64
    request_sha256 = "2" * 64

    first, replayed = service.apply_control(
        {"active_main_slots": 11},
        expected_revision=1,
        command_ref=command_ref,
        request_sha256=request_sha256,
        applied_at_unix_ms=1_700_000_000_000,
    )
    assert replayed is False
    assert first.result.settings_revision == 2

    restarted = ControlSettingsService(
        WorkbenchV2SettingsStore(tmp_path),
        model_catalog,
        NameCatalog.load_managed(),
    )
    restarted.apply({"child_slots_per_main": 4}, expected_revision=2)
    replay, replayed = restarted.apply_control(
        {"active_main_slots": 11},
        expected_revision=1,
        command_ref=command_ref,
        request_sha256=request_sha256,
        applied_at_unix_ms=1_800_000_000_000,
    )
    assert replayed is True
    assert replay == first
    assert replay.applied_at_unix_ms == 1_700_000_000_000
    assert restarted.snapshot().settings.revision == 3

    with pytest.raises(SettingsIdempotencyConflict):
        restarted.apply_control(
            {"active_main_slots": 12},
            expected_revision=3,
            command_ref=command_ref,
            request_sha256="3" * 64,
            applied_at_unix_ms=1_800_000_000_001,
        )
    assert restarted.snapshot().settings.active_main_slots == 11

    before_capacity_failure = restarted.snapshot().settings
    with pytest.raises(SettingsReceiptCapacityExhausted):
        restarted.apply_control(
            {"active_main_slots": 12},
            expected_revision=before_capacity_failure.revision,
            command_ref="control-command:" + "4" * 64,
            request_sha256="5" * 64,
            applied_at_unix_ms=1_800_000_000_002,
        )
    assert restarted.snapshot().settings == before_capacity_failure


def test_projection_locale_is_revisioned_but_projection_only(
    tmp_path: Path,
    model_catalog: ModelOptionCatalog,
) -> None:
    service, _store = _service(tmp_path, model_catalog)

    snapshot, receipt = service.apply(
        {"agent_name_display_locale": "en"},
        expected_revision=1,
    )

    assert snapshot.settings.agent_name_display_locale is DisplayLanguage.EN
    assert len(receipt.changes) == 1
    assert receipt.changes[0].field_name == "agent_name_display_locale"
    assert (
        receipt.changes[0].effect_category
        is SettingEffectCategory.PROJECTION_ONLY
    )


def test_control_rejects_unknown_or_disabled_model_refs_without_writing(
    tmp_path: Path,
    model_catalog: ModelOptionCatalog,
) -> None:
    service, store = _service(tmp_path, model_catalog)

    with pytest.raises(SettingsModelUnavailable):
        service.apply(
            {"default_main_model_ref": "model-option.missing"},
            expected_revision=1,
        )
    assert store.load().revision == 1

    with pytest.raises(SettingsModelUnavailable):
        service.apply(
            {"allowed_child_model_refs": ["model-option.disabled"]},
            expected_revision=1,
        )
    assert store.load().revision == 1


def test_control_settings_preflight_rejects_before_apply_writes_and_allows_zero_slots(
    tmp_path: Path,
    model_catalog: ModelOptionCatalog,
) -> None:
    calls: list[tuple[int, int]] = []

    def preflight(settings: WorkbenchV2Settings) -> None:
        calls.append((settings.revision, settings.child_slots_per_main))
        if settings.child_slots_per_main > 0:
            raise ControlSettingsError("Child budget is not available")

    service, store = _service(
        tmp_path,
        model_catalog,
        settings_preflight=preflight,
    )
    before = store.settings_path.read_bytes()

    with pytest.raises(ControlSettingsError, match="Child budget"):
        service.apply({"child_slots_per_main": 4}, expected_revision=1)
    assert store.settings_path.read_bytes() == before
    assert store.load().revision == 1

    with pytest.raises(ControlSettingsError, match="Child budget"):
        service.apply_control(
            {"child_slots_per_main": 5},
            expected_revision=1,
            command_ref="control-command:" + "1" * 64,
            request_sha256="2" * 64,
            applied_at_unix_ms=1_700_000_000_000,
        )
    assert store.settings_path.read_bytes() == before
    assert store.load().revision == 1

    snapshot, receipt = service.apply(
        {"child_slots_per_main": 0},
        expected_revision=1,
    )
    assert snapshot.settings.child_slots_per_main == 0
    assert snapshot.settings.revision == receipt.settings_revision == 2
    assert store.load().child_slots_per_main == 0
    assert calls == [(2, 4), (2, 5), (2, 0)]


def test_control_catalog_and_snapshot_are_secret_and_topology_free(
    tmp_path: Path,
    model_catalog: ModelOptionCatalog,
) -> None:
    service, _store = _service(tmp_path, model_catalog)

    catalog = service.catalog()
    catalog_json = json.dumps(catalog.model_dump(mode="json"))
    snapshot = service.snapshot()
    snapshot_json = json.dumps(snapshot.model_dump(mode="json"), ensure_ascii=False)

    for forbidden in (
        "api_key",
        "credential_ref",
        "channel_id",
        "provider_id",
        "model_id",
        "private_route_binding",
        "private-channel",
    ):
        assert forbidden not in catalog_json
        assert forbidden not in snapshot_json
    assert snapshot.name_catalog.enabled_main_names == 88
    assert snapshot.name_catalog.enabled_child_names > 15
    assert "complete managed IAU 88-constellation" in snapshot.name_catalog.coverage_scope
    descriptors = {item.field_name: item for item in catalog.settings}
    assert descriptors["active_main_slots"].maximum == MAX_TECHNICAL_SLOT_VALUE
    assert descriptors["child_slots_per_main"].maximum == MAX_TECHNICAL_SLOT_VALUE
    assert (
        descriptors["compression_target_tokens"].maximum
        == MAX_CONTEXT_WINDOW_TOKENS
    )
    assert (
        descriptors["compression_target_tokens"].minimum
        == MIN_CONTEXT_WINDOW_TOKENS
        == 1
    )


def test_same_expected_revision_has_exactly_one_writer(
    tmp_path: Path,
    model_catalog: ModelOptionCatalog,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    service, store = _service(tmp_path, model_catalog)
    gate = PhaseGate("settings revision writer")
    original_write = store._write_authority

    def pause_first_write(authority) -> None:
        gate.enter(authority.settings.revision)
        gate.wait_for_release(timeout=5)
        original_write(authority)

    monkeypatch.setattr(store, "_write_authority", pause_first_write)
    gate.install_contender_lock_observer(monkeypatch, store, "_lock")

    def apply(value: int) -> str:
        try:
            service.apply({"active_main_slots": value}, expected_revision=1)
            return "committed"
        except SettingsRevisionConflict:
            return "stale"

    with ThreadPoolExecutor(max_workers=2) as executor:
        first = executor.submit(gate.run_worker, "holder", apply, 20)
        gate.wait_until_entered(timeout=5)
        second = executor.submit(gate.run_worker, "contender", apply, 21)
        try:
            gate.assert_contender_waiting(second, timeout=5)
        finally:
            gate.release()
        outcomes = [gate.join(first, timeout=5), gate.join(second, timeout=5)]

    assert sorted(outcomes) == ["committed", "stale"]
    assert store.load().revision == 2
    assert store.load().active_main_slots in {20, 21}
