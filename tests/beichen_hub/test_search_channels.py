from __future__ import annotations

import json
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
        assert request()["backend"] == "local_no_api"
        assert request(policy(0, "deepseek_api"))["availability"] == "dormant"
        saved = request({"expected_revision": 1, "mutation_kind": "set_credential", "credential_value": "test-native-key"})
        assert saved["credential_present"] is True
        assert "test-native-key" not in json.dumps(request())
        for headers in ({"X-Yichen-Embed-Token": "wrong"}, {"Forwarded": "for=203.0.113.1"}):
            with pytest.raises(HTTPError) as error:
                request(**headers)
            assert error.value.code in {401, 403}
            error.value.close()
        assert app.search_channels.snapshot()["revision"] == 2
    finally:
        frontend.stop()
