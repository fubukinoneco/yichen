"""Isolated Beichen channel owner and authenticated Workbench cache fixture."""

from dataclasses import replace
from threading import Event

from core.llm_core.channel_registry import ChannelRegistry
from core.llm_core.search_channels import BeichenSearchChannels
from core.yichen_llm_workbench.bootstrap_roots import WorkbenchRoots
from core.yichen_llm_workbench.sidecar_protocol import SidecarRequest
from core.yichen_llm_workbench.v2.config import WorkbenchV2Settings
from core.yichen_llm_workbench.v2.control_settings import ControlSettingsService, WorkbenchV2SettingsStore
from core.yichen_llm_workbench.v2.name_catalog import NameCatalog
from core.yichen_llm_workbench.v2.production_config import _configuration_model_options
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref
from core.yichen_llm_workbench.v2.shared_channel_catalog import SharedWorkbenchChannelCache
from core.yichen_llm_workbench.v2.shared_channel_state import CHANNEL_CACHE_REFRESH


def beichen_roots(tmp_path, *, data_root, resource_root, ocr_runtime_root=None, model_asset_root=None):
    return WorkbenchRoots.resolve(
        str(data_root), str(resource_root),
        ocr_runtime_root=None if ocr_runtime_root is None else str(ocr_runtime_root),
        model_asset_root=None if model_asset_root is None else str(model_asset_root),
        channel_config_root=str(tmp_path / "beichen" / "config" / "llm_core"),
        search_channel_config=str(tmp_path / "beichen" / "search_channels.json"),
        channel_permit_root=str(tmp_path / "system" / "channel-permits"),
    )


def fixture_channel_registry(roots):
    return ChannelRegistry(roots.channel_config_root, channel_permit_root=roots.channel_permit_root)


def fixture_search_registry(roots):
    return BeichenSearchChannels(roots.search_channel_config, channel_permit_root=roots.channel_permit_root)


def seed_fixture_chat(roots, *, capabilities=("structured_output", "tool_calling"), concurrency=4,
                      channel_id="external_chat", model_id="external_model", select=True,
                      base_url="https://example.invalid/v1", secret="unit-only-secret", defaults=None):
    registry = fixture_channel_registry(roots)
    current = registry.initialize()
    adapter = "ollama" if channel_id == "yichen_local" else "openai"
    mutation = {"mutation_kind": "put_channel", "channel": {
        "channel_id": channel_id, "provider_id": channel_id, "adapter": adapter, "enabled": True,
        "channel_role": "chat", "base_url": base_url, "max_concurrent": concurrency,
        "auth_kind": "none" if adapter == "ollama" else "bearer",
        "models": [{"model_id": model_id, "provider_model": model_id.replace('_', '-'),
                    "operations": ["chat"], "capabilities": list(capabilities), "default_parameters": defaults or {}}],
        "options": {"api_variant": "native" if adapter == "ollama" else "openai_chat_completions"},
    }}
    if adapter != "ollama":
        mutation.update(credential_action="set", expected_credential_generation=0, credential_value=secret)
    result = registry.apply({"expected_revision": current.catalog_revision, "mutation": mutation})
    if select:
        seed_fixture_model_choices(roots, provider_model_option_ref(channel_id, model_id))
    return result


def seed_fixture_model_choices(roots, reference, *, child_refs=(), child_slots=1):
    cache = open_fixture_channel_view(roots)._channel_cache
    store = WorkbenchV2SettingsStore(roots.data_root / "v2_control", require_canonical_model_choices=True)
    current = store.initialize(WorkbenchV2Settings())
    service = ControlSettingsService(store, _configuration_model_options(cache.providers.snapshot()), NameCatalog.load_managed())
    patch = {"default_main_model_ref": reference, "allowed_child_model_refs": list(child_refs)}
    if child_refs:
        patch["child_slots_per_main"] = child_slots
    service.apply(patch, expected_revision=current.revision)


def fixture_channel_state(roots, cache, *, status="ready"):
    value = {"state_revision": cache.fence.current().state_revision + 1, "status": status,
             "catalog_revision": None, "channel_grants": {}, "search_revision": None, "search_grant": None}
    if status == "ready":
        owner, search = fixture_channel_registry(roots), fixture_search_registry(roots)
        value.update(owner.safety_projection())
        value.update(search.safety_projection(search.read_configuration()))
    return value


def open_fixture_channel_view(roots):
    """Inject the actual read-only projection into an in-process host fixture."""
    cache = SharedWorkbenchChannelCache(roots.channel_config_root, roots.search_channel_config,
                                        channel_permit_root=roots.channel_permit_root)
    cache.fence.publish(fixture_channel_state(roots, cache))
    cache.publish(cache.capture(timeout_seconds=0))
    return replace(roots, _channel_cache=cache)


def configured_fixture_roots(data_root, resource_root, **settings):
    roots = beichen_roots(data_root.parent, data_root=data_root, resource_root=resource_root)
    if not fixture_channel_registry(roots).store.channels_path.exists():
        seed_fixture_chat(roots, **settings)
    return open_fixture_channel_view(roots)


def publish_fixture_channels(runtime, *, before_start=False, status="ready"):
    roots, cache = runtime._roots, runtime._channel_cache
    value = fixture_channel_state(roots, cache, status=status)
    if before_start:
        return cache.fence.publish(value)
    return runtime.publish_host_channel_state(value)


def refresh_fixture_channels(runtime):
    result = []

    class Responder:
        def complete(self, payload):
            result.append(payload)

        def fail(self, code, **_details):
            result.append(code)

    operation = CHANNEL_CACHE_REFRESH
    runtime.handle(SidecarRequest("fixture-channel-refresh", operation, {}, {
        "schema_version": "2.0", "operation": operation,
    }, 1024), Responder(), Event())
    assert len(result) == 1
    return result[0]


def apply_fixture_channel(runtime, request, *, refresh=True):
    """Publish owner-side setup, never route a Workbench management write."""
    owner = fixture_channel_registry(runtime._roots)
    publish_fixture_channels(runtime, status="recovering")
    try:
        saved = owner.apply({key: value for key, value in request.items()
                             if key in {"expected_revision", "mutation", "caller_idempotency_key"}})
    finally:
        publish_fixture_channels(runtime)
    if refresh:
        status = refresh_fixture_channels(runtime)
        assert isinstance(status, dict) and not status["stale"], status
    return saved
