from __future__ import annotations

import json
import threading
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen

import pytest

from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.search_channels import BeichenSearchChannels
from core.web_search import ProviderSearchResult, SearchProviderError


def policy(revision: int, backend: str) -> dict:
    return {"expected_revision": revision, "mutation_kind": "replace_policy",
            "backend": backend, "default_limit": 5, "request_timeout_seconds": 15.0}


def channel_update(revision: int, channel_id: str, **changes) -> dict:
    return {"expected_revision": revision, "mutation_kind": "update_channel", "channel_id": channel_id,
            "enabled": True, "default_limit": 5, "request_timeout_seconds": 15.0, **changes}


def set_primary(revision: int, consumer: str, channel_id: str) -> dict:
    return {"expected_revision": revision, "mutation_kind": "set_primary",
            "consumer": consumer, "channel_id": channel_id}


def rows(snapshot: dict) -> dict:
    return {row["channel_id"]: row for row in snapshot["channels"]}


def configured(path: Path) -> BeichenSearchChannels:
    owner = BeichenSearchChannels(path)
    owner.apply(policy(0, "deepseek_api"))
    owner.apply({"expected_revision": 1, "mutation_kind": "set_credential", "credential_value": "test-key"})
    return owner


def test_defaults_and_independent_owners_never_share_configuration(tmp_path):
    first = configured(tmp_path / "first" / "search_channels.json")
    second = BeichenSearchChannels(tmp_path / "second" / "search_channels.json")
    snapshot = second.snapshot()
    assert snapshot["backend"] == "local_no_api"
    assert snapshot["availability"] == "available"
    assert snapshot["credential_present"] is False
    assert first.snapshot()["credential_present"] is True
    assert "test-key" not in json.dumps(first.snapshot())
    assert "api_key" not in first.snapshot()
    assert BeichenSearchChannels(tmp_path / "first" / "search_channels.json").snapshot() == first.snapshot()


@pytest.mark.parametrize("legacy_backend", ["local_no_api", "deepseek_api"])
def test_nonempty_legacy_file_upgrades_on_first_new_write_preserving_route_and_key(tmp_path, legacy_backend):
    path = tmp_path / "search_channels.json"
    original = {"schema_version": "1.0", "revision": 22, "backend": legacy_backend,
                "default_limit": 7, "request_timeout_seconds": 12.5,
                "api_key": "legacy-key", "credential_generation": 4, "routing_generation": 2}
    path.write_text(json.dumps(original), encoding="utf-8")
    owner = BeichenSearchChannels(path)
    snapshot = owner.snapshot()
    assert json.loads(path.read_bytes()) == original, "the Workbench reader never rewrites Beichen data"
    assert snapshot["revision"] == 22
    assert snapshot["primary"] == {"beichen": legacy_backend, "workbench": legacy_backend}
    assert rows(snapshot)[legacy_backend]["request_timeout_seconds"] == 12.5
    assert rows(snapshot)["deepseek_api"]["credential_present"]
    assert "legacy-key" not in json.dumps(snapshot)

    other = "local_no_api" if legacy_backend == "deepseek_api" else "deepseek_api"
    updated = owner.apply(channel_update(22, other, default_limit=9, request_timeout_seconds=45.0))
    wire = json.loads(path.read_bytes())
    assert wire["schema_version"] == "2.0" and wire["revision"] == 23
    assert "api_key" not in wire["channels"]["local_no_api"]
    assert wire["channels"]["deepseek_api"]["api_key"] == "legacy-key"
    assert wire["channels"]["deepseek_api"]["credential_generation"] == 4
    assert rows(updated)[other]["default_limit"] == 9
    assert rows(updated)[legacy_backend]["default_limit"] == 7
    assert rows(updated)[legacy_backend]["request_timeout_seconds"] == 12.5
    assert updated["primary"] == snapshot["primary"]
    assert BeichenSearchChannels(path).snapshot() == updated
    with pytest.raises(HubRuntimeError, match="搜索设置无效"):
        owner.apply(policy(23, other))
    assert owner.snapshot() == updated


def test_supported_rows_edit_and_select_independently_with_no_credential_leak(tmp_path):
    owner = BeichenSearchChannels(tmp_path / "search_channels.json")
    for payload, code in (
        (channel_update(0, "local_no_api", credential_value="isolated-key"), "invalid_request"),
        (channel_update(0, "local_no_api", enabled=False), "channel_in_use"),
        (channel_update(0, "deepseek_api", request_timeout_seconds=float("nan"), credential_value="isolated-key"), "invalid_request"),
        (set_primary(0, "workbench", "deepseek_api"), "channel_unavailable"),
        (set_primary(0, "third_consumer", "local_no_api"), "invalid_request"),
    ):
        with pytest.raises(HubRuntimeError) as error:
            owner.apply(payload)
        assert error.value.code == "hub.search." + code
        assert "isolated-key" not in str(error.value)
    assert owner.snapshot()["revision"] == 0
    saved = owner.apply(channel_update(0, "deepseek_api", credential_value="isolated-key", default_limit=8))
    assert saved["primary"] == {"beichen": "local_no_api", "workbench": "local_no_api"}
    assert {row["availability"] for row in rows(saved).values()} == {"available"}
    assert "isolated-key" not in json.dumps(saved)

    left = owner.apply(set_primary(1, "beichen", "deepseek_api"))
    assert left["primary"] == {"beichen": "deepseek_api", "workbench": "local_no_api"}
    with pytest.raises(HubRuntimeError) as error:
        owner.apply(channel_update(2, "deepseek_api", enabled=False))
    assert error.value.code == "hub.search.channel_in_use"
    right = owner.apply(set_primary(2, "workbench", "deepseek_api"))
    assert right["primary"] == {"beichen": "deepseek_api", "workbench": "deepseek_api"}
    disabled = owner.apply(channel_update(3, "local_no_api", enabled=False))
    assert rows(disabled)["local_no_api"]["availability"] == "disabled"
    with pytest.raises(HubRuntimeError) as error:
        owner.apply(set_primary(4, "workbench", "local_no_api"))
    assert error.value.code == "hub.search.channel_unavailable"
    cleared = owner.apply({"expected_revision": 4, "mutation_kind": "clear_channel_credential", "channel_id": "deepseek_api"})
    assert rows(cleared)["deepseek_api"]["availability"] == "dormant"
    assert cleared["primary"] == right["primary"], "clearing a key is not permission to use the other engine"
    with pytest.raises(HubRuntimeError) as error:
        owner.search(query="fixture")
    assert error.value.code == "hub.search.api_key_missing"


def test_beichen_and_workbench_use_their_selected_engines_in_parallel(tmp_path, monkeypatch):
    import core.beichen_hub.search_channels as hub_search
    import core.yichen_llm_workbench.search as workbench_search
    from core.llm_core.channel_permit import ChannelPermitUnavailable
    from core.llm_core.channel_registry import ChannelRegistry
    from core.yichen_llm_workbench.contracts import WebSearchRequest
    from core.yichen_llm_workbench.v2.shared_channel_catalog import SharedWorkbenchChannelCache
    from core.yichen_llm_workbench.v2.shared_channel_state import SharedChannelStateError

    entered, release = threading.Event(), threading.Event()
    calls = {}

    def call(backend, query, **options):
        calls[query] = (backend, options.get("api_key", ""), options["limit"], options["timeout_seconds"])
        if query == "parallel-beichen":
            entered.set()
            assert release.wait(5)
        return ProviderSearchResult("deepseek_api" if backend == "deepseek_api" else "so360_html", [
            {"rank": 1, "title": "Source", "url": "https://example.com", "snippet": "Summary"},
        ], False)

    monkeypatch.setattr(hub_search, "search_web", call)
    monkeypatch.setattr(workbench_search, "search_web", call)
    model_owner = ChannelRegistry(tmp_path / "beichen" / "model-catalog")
    model_owner.initialize()
    permits = tmp_path / "beichen" / "physical"
    path = tmp_path / "beichen" / "search_channels.json"
    owner = BeichenSearchChannels(path, channel_permit_root=permits)
    cache = SharedWorkbenchChannelCache(model_owner.store.config_dir, path, channel_permit_root=permits)

    def publish():
        cache.fence.publish({"state_revision": cache.fence.current().state_revision + 1, "status": "ready",
                             **model_owner.safety_projection(), **owner.safety_projection(owner.read_configuration())})

    owner.apply(channel_update(0, "local_no_api", default_limit=3, request_timeout_seconds=4.0))
    owner.apply(channel_update(1, "deepseek_api", credential_value="shared-fixture-key",
                               default_limit=9, request_timeout_seconds=43.0))
    publish()
    cache.publish(cache.capture())
    initial = cache.web.freeze_snapshot()
    service = workbench_search.WebSearchService(cache.web.service_settings(), shared_search_configuration=cache.web,
                                                local_no_api_min_interval_seconds=0, monotonic_clock=lambda: 0.0)
    service.freeze_management_configuration()
    try:
        with owner.execution_permit():
            with pytest.raises(ChannelPermitUnavailable):
                with cache.web.execution_permit(cancelled=None, timeout_seconds=0.05):
                    pytest.fail("the same physical engine admitted concurrent requests")

        owner.apply(set_primary(2, "beichen", "deepseek_api"))
        publish()
        # A change to Beichen must not revoke the old Workbench route, even before cache refresh.
        with ThreadPoolExecutor(max_workers=1) as executor:
            future = executor.submit(owner.search, query="parallel-beichen")
            try:
                assert entered.wait(3)
                parallel = service.search(WebSearchRequest(query="parallel-workbench"))
                assert parallel["backend"] == "local_no_api"
            finally:
                release.set()
            assert future.result(timeout=3)["backend"] == "deepseek_api"
        assert calls["parallel-beichen"] == ("deepseek_api", "shared-fixture-key", 9, 43.0)
        assert calls["parallel-workbench"] == ("local_no_api", "", 3, 4.0)
        cache.publish(cache.capture())
        assert cache.web.freeze_snapshot() == initial

        owner.apply(set_primary(3, "workbench", "deepseek_api"))
        publish()
        with pytest.raises(SharedChannelStateError, match="revoked"):
            with cache.web.execution_permit(cancelled=None, timeout_seconds=1):
                pytest.fail("an old Workbench selection continued dispatching")
        cache.publish(cache.capture())
        owner.apply(set_primary(4, "beichen", "local_no_api"))
        publish()
        assert owner.search(query="next-beichen")["backend"] == "local_no_api"
        switched = service.search(WebSearchRequest(query="next-workbench"))
        assert switched["backend"] == "deepseek_api"
        assert calls["next-beichen"] == ("local_no_api", "", 3, 4.0)
        assert calls["next-workbench"] == ("deepseek_api", "shared-fixture-key", 9, 43.0)
        assert "shared-fixture-key" not in json.dumps(switched)

        owner.apply(set_primary(5, "workbench", "local_no_api"))
        publish()
        owner.apply(set_primary(6, "workbench", "deepseek_api"))
        publish()
        with pytest.raises(SharedChannelStateError, match="revoked"):
            with cache.web.execution_permit(cancelled=None, timeout_seconds=1):
                pytest.fail("switching away and back reactivated a stale grant")
    finally:
        service.close()


def test_mutations_use_revision_and_never_store_key_for_unsaved_channel(tmp_path):
    owner = BeichenSearchChannels(tmp_path / "search_channels.json")
    with pytest.raises(HubRuntimeError) as error:
        owner.apply({"expected_revision": 0, "mutation_kind": "set_credential", "credential_value": "test-key"})
    assert error.value.code == "hub.search.invalid_request"
    selected = owner.apply(policy(0, "deepseek_api"))
    assert selected["availability"] == "dormant"
    with pytest.raises(HubRuntimeError) as error:
        owner.apply(policy(0, "local_no_api"))
    assert error.value.code == "hub.search.revision_conflict"
    for key in ("", "secret\nheader", 123):
        with pytest.raises(HubRuntimeError) as error:
            owner.apply({"expected_revision": 1, "mutation_kind": "set_credential", "credential_value": key})
        assert "secret" not in str(error.value)
    saved = owner.apply({"expected_revision": 1, "mutation_kind": "set_credential", "credential_value": "test-key"})
    assert saved["availability"] == "available"
    cleared = owner.apply({"expected_revision": 2, "mutation_kind": "clear_credential"})
    assert cleared["availability"] == "dormant"
    assert cleared["credential_present"] is False


@pytest.mark.parametrize("extra", [{"url": "https://attacker.example"}, {"api_key": "raw-key"},
                                  {"backend": "brave_api"}, {"default_limit": True},
                                  {"request_timeout_seconds": float("nan")}])
def test_invalid_policy_is_not_silently_normalized(tmp_path, extra):
    owner = BeichenSearchChannels(tmp_path / "search_channels.json")
    with pytest.raises(HubRuntimeError):
        owner.apply({**policy(0, "local_no_api"), **extra})
    assert owner.snapshot()["revision"] == 0


def test_search_uses_only_selected_owner_key_and_preserves_result_shape(tmp_path, monkeypatch):
    import core.beichen_hub.search_channels as module

    calls = []

    def execute(backend, query, **kwargs):
        calls.append((backend, query, kwargs))
        return ProviderSearchResult("deepseek_api" if backend == "deepseek_api" else "so360_html", [
            {"rank": 1, "title": "Source", "url": "https://example.com", "snippet": "Summary"}], False)

    monkeypatch.setattr(module, "search_web", execute)
    owner = configured(tmp_path / "search_channels.json")
    result = owner.search(query="example", limit=3)
    assert calls[0] == ("deepseek_api", "example", {"limit": 3, "api_key": "test-key", "timeout_seconds": 15.0})
    assert result["top_5"] == [{"title": "Source", "href": "https://example.com", "body": "Summary"}]
    assert result["is_mock"] is False
    owner.apply(policy(2, "local_no_api"))
    owner.search(query="example")
    assert calls[1][0] == "local_no_api"
    assert calls[1][2]["api_key"] == ""


def test_provider_failure_never_falls_back_or_reports_fake_empty_results(tmp_path, monkeypatch):
    import core.beichen_hub.search_channels as module

    calls = []

    def fail(backend, *_args, **_kwargs):
        calls.append(backend)
        raise SearchProviderError("insufficient_balance")

    monkeypatch.setattr(module, "search_web", fail)
    owner = configured(tmp_path / "search_channels.json")
    with pytest.raises(HubRuntimeError) as error:
        owner.search(query="example")
    assert error.value.code == "hub.search.insufficient_balance"
    assert calls == ["deepseek_api"]
    assert "test-key" not in str(error.value)


def test_write_failure_preserves_existing_file_and_cleans_own_staging(tmp_path, monkeypatch):
    import core.beichen_hub.search_channels as module

    path = tmp_path / "search_channels.json"
    owner = configured(path)
    before = path.read_bytes()

    def fail(*_args):
        raise PermissionError("test failure")

    monkeypatch.setattr(module.os, "replace", fail)
    with pytest.raises(HubRuntimeError) as error:
        owner.apply(policy(2, "local_no_api"))
    assert error.value.code == "hub.search.configuration_write_failed"
    assert path.read_bytes() == before
    assert list(tmp_path.glob(".search-channels-*.tmp")) == []


def test_corrupt_configuration_fails_without_reset_or_secret_diagnostics(tmp_path):
    path = tmp_path / "search_channels.json"
    content = json.dumps({"backend": "unknown", "api_key": "never-disclose-this"})
    path.write_text(content, encoding="utf-8")
    owner = BeichenSearchChannels(path)
    with pytest.raises(HubRuntimeError) as error:
        owner.snapshot()
    assert "never-disclose-this" not in str(error.value)
    assert path.read_text(encoding="utf-8") == content


def test_native_settings_require_local_authenticated_ui_and_redact_key(tmp_path):
    from core.beichen_hub import BeichenApplication, LLMCoreMaintenanceConfig

    app = BeichenApplication(project_root=tmp_path, maintenance_config=LLMCoreMaintenanceConfig(enabled=False))
    token = "a" * 64
    frontend = app.create_native_frontend(port=0, access_token=token)
    frontend.start()

    def request(payload=None, **headers):
        data = None if payload is None else json.dumps(payload).encode("utf-8")
        request_headers = {"X-Yichen-Embed-Token": token, "Content-Type": "application/json", **headers}
        req = Request(frontend.url + "/api/search/channels", data=data, headers=request_headers)
        with urlopen(req, timeout=5) as response:
            return json.loads(response.read())

    try:
        assert rows(request())["deepseek_api"]["availability"] == "dormant"
        saved = request(channel_update(0, "deepseek_api", credential_value="test-native-key"))
        assert rows(saved)["deepseek_api"]["credential_present"] is True
        assert request(set_primary(1, "beichen", "deepseek_api"))["primary"] == {
            "beichen": "deepseek_api", "workbench": "local_no_api",
        }
        assert "test-native-key" not in json.dumps(request())
        for headers in ({"X-Yichen-Embed-Token": "wrong"}, {"Forwarded": "for=203.0.113.1"}):
            with pytest.raises(HTTPError) as error:
                request(**headers)
            assert error.value.code in {401, 403}
            error.value.close()
        assert app.search_channels.snapshot()["revision"] == 2
    finally:
        frontend.stop()
