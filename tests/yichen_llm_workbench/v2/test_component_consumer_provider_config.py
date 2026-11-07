from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

import httpx
import pytest

from core.yichen_llm_workbench.v2.control_settings import WorkbenchV2SettingsStore
from core.yichen_llm_workbench.v2.credential_store import CredentialStore
from tests.fixtures import component_consumer_provider_config as fixture


SECRET = "sk-test-only-component-83679"
OTHER_SECRET = "sk-unselected-test-only-28479"
PERSON_ID = "3" * 64


@pytest.fixture
def owned(tmp_path, monkeypatch):
    workspace = tmp_path / "owned-workspace"
    workspace.mkdir()
    monkeypatch.setattr(fixture, "_WORKSPACE_ROOT", workspace)
    calls = []

    def no_provider(*args, **kwargs):
        calls.append(True)
        raise AssertionError("bootstrap must never dispatch a provider request")

    monkeypatch.setattr(httpx.Client, "request", no_provider)
    monkeypatch.setattr(httpx.AsyncClient, "request", no_provider)
    yield workspace
    assert calls == []


def _source(workspace: Path, *, missing_key: bool = False) -> Path:
    source = workspace / "synthetic-source/config/llm_core"
    source.mkdir(parents=True)
    selected = {
        "channel_id": fixture.CHANNEL_ID, "provider_id": fixture.CHANNEL_ID,
        "adapter": fixture.CHANNEL_ID, "channel_role": "chat", "enabled": True,
        "base_url": fixture.BASE_URL, "auth_kind": "bearer",
        "api_key": "" if missing_key else SECRET, "max_concurrent": 1,
        "headers": {}, "options": {"api_variant": "openai_chat_completions"},
        "models": [{"model_id": fixture.MODEL_ID, "provider_model": fixture.MODEL_ID,
                    "operations": ["chat"], "capabilities": ["tool_calling"]},
                   {"model_id": "unselected-model", "provider_model": "unselected-model",
                    "operations": ["chat"], "capabilities": []}],
    }
    unselected = {
        "channel_id": "unselected", "provider_id": "openai", "adapter": "openai",
        "channel_role": "chat", "enabled": False, "auth_kind": "bearer",
        "api_key": OTHER_SECRET, "base_url": "https://unselected.invalid/v1", "models": [],
    }
    (source / "channels.json").write_text(
        json.dumps({"schema_version": "1.0", "channels": [selected, unselected]}),
        encoding="utf-8",
    )
    return source


def _data_root(workspace: Path, name: str) -> Path:
    root = workspace / "runtime_state" / f"component-task-fixture-{name}" / "host-data"
    root.mkdir(parents=True)
    return root


def _arguments(operation: str, source: Path, data_root: Path, *extra: str) -> list[str]:
    return [operation, "--source-config", str(source), "--fixture-data-root", str(data_root),
            "--fixture-person-id", PERSON_ID, *extra]


def _assert_no_fixture_secret(data_root: Path) -> None:
    for item in data_root.rglob("*"):
        if item.is_file():
            content = item.read_bytes()
            assert SECRET.encode() not in content
            assert OTHER_SECRET.encode() not in content


def test_real_schema_bootstrap_and_normal_cleanup_keep_source_and_feedback_unchanged(
    owned, capsys,
) -> None:
    source = _source(owned)
    source_bytes = (source / "channels.json").read_bytes()
    data_root = _data_root(owned, "normal")
    assert fixture.main(_arguments("prepare", source, data_root)) == 0
    feedback_text = capsys.readouterr()
    feedback = json.loads(feedback_text.out)
    assert feedback["ok"] is True and feedback["status"] == "configured"
    assert feedback["channel_id"] == fixture.CHANNEL_ID
    assert feedback["model_id"] == fixture.MODEL_ID
    assert feedback["credential_generation"] == 1
    assert SECRET not in feedback_text.out + feedback_text.err
    assert OTHER_SECRET not in feedback_text.out + feedback_text.err
    location = fixture.capture_provider_fixture(source, data_root, PERSON_ID)
    original = CredentialStore(location.control_root)
    assert original.resolve_for_provider(
        feedback["credential_ref"], expected_generation=1,
    ).get_secret_value() == SECRET
    catalog = json.loads((location.control_root / "channels.json").read_text(encoding="utf-8"))
    assert [row["channel_id"] for row in catalog["channels"]] == [fixture.CHANNEL_ID]
    assert [row["model_id"] for row in catalog["channels"][0]["models"]] == [fixture.MODEL_ID]
    settings = WorkbenchV2SettingsStore(location.control_root).load()
    assert settings.default_main_model_ref == feedback["model_option_ref"]
    assert settings.role_default_model_refs.chat == feedback["model_option_ref"]
    assert settings.allowed_child_model_refs == (feedback["model_option_ref"],)
    for item in data_root.rglob("*"):
        if item.is_file() and item.name != "secrets.json":
            assert SECRET.encode() not in item.read_bytes()
        if item.is_file():
            assert OTHER_SECRET.encode() not in item.read_bytes()
    owned_temp = location.control_root / ".secrets.json.owned123.tmp"
    owned_temp.write_text(SECRET, encoding="utf-8")
    sibling = data_root.parent / "outside-control"
    sibling.mkdir()
    outside_temp = sibling / ".secrets.json.outside123.tmp"
    outside_temp.write_text("outside control sentinel", encoding="utf-8")
    assert fixture.main(_arguments("cleanup", source, data_root, "--runtime-never-started")) == 0
    cleanup_text = capsys.readouterr()
    cleanup = json.loads(cleanup_text.out)
    assert cleanup["method"] == "original_store_cleared"
    assert cleanup["secret_temps_removed"] == 1
    assert not original.describe_channel(fixture.CHANNEL_ID).credential_present
    assert not owned_temp.exists() and outside_temp.exists()
    assert SECRET not in cleanup_text.out + cleanup_text.err
    _assert_no_fixture_secret(data_root)
    assert (source / "channels.json").read_bytes() == source_bytes


@pytest.mark.parametrize("failure_point", ("secret_persisted", "settings_persisted"))
def test_partial_write_failure_cleans_only_owned_credentials_and_reports_fixed_codes(
    owned, monkeypatch, capsys, failure_point,
) -> None:
    source = _source(owned)
    source_bytes = (source / "channels.json").read_bytes()
    data_root = _data_root(owned, failure_point)
    reached = []
    if failure_point == "secret_persisted":
        write = CredentialStore._write

        def fail_after_secret(self, document):
            write(self, document)
            if any(entry.value is not None for entry in document.entries):
                reached.append(failure_point)
                (self.config_dir / ".secrets.json.failed123.tmp").write_text(SECRET, encoding="utf-8")
                raise RuntimeError(SECRET)

        monkeypatch.setattr(CredentialStore, "_write", fail_after_secret)
    else:
        initialize = WorkbenchV2SettingsStore.initialize

        def fail_after_settings(self, initial=None):
            initialize(self, initial)
            reached.append(failure_point)
            raise RuntimeError(SECRET)

        monkeypatch.setattr(WorkbenchV2SettingsStore, "initialize", fail_after_settings)
    assert fixture.main(_arguments("prepare", source, data_root)) == 1
    captured = capsys.readouterr()
    feedback = json.loads(captured.out)
    assert reached == [failure_point]
    assert feedback["code"] == "provider_fixture.initialization_failed"
    assert feedback["cleanup_complete"] is True
    assert feedback["stage"] == (
        "catalog_apply" if failure_point == "secret_persisted" else "settings_initialize"
    )
    assert SECRET not in captured.out + captured.err
    assert OTHER_SECRET not in captured.out + captured.err
    _assert_no_fixture_secret(data_root)
    assert (source / "channels.json").read_bytes() == source_bytes


def test_missing_source_key_never_creates_a_fixture_credential_or_echoes_input(owned, capsys) -> None:
    source = _source(owned, missing_key=True)
    source_bytes = (source / "channels.json").read_bytes()
    data_root = _data_root(owned, "missing-key")
    assert fixture.main(_arguments("prepare", source, data_root)) == 1
    captured = capsys.readouterr()
    assert json.loads(captured.out)["cleanup_complete"] is True
    assert SECRET not in captured.out + captured.err
    assert OTHER_SECRET not in captured.out + captured.err
    _assert_no_fixture_secret(data_root)
    assert (source / "channels.json").read_bytes() == source_bytes


def test_cleanup_waits_for_actual_owned_process_exit_and_never_kills_it(owned) -> None:
    source = _source(owned)
    data_root = _data_root(owned, "runtime-exit")
    prepared = fixture.prepare_provider_fixture(source, data_root, PERSON_ID)
    child = subprocess.Popen(
        [sys.executable, "-c", "import sys; sys.stdout.write('ready\\n'); sys.stdout.flush(); sys.stdin.read(1)"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
    )
    try:
        with pytest.raises(fixture.ProviderFixtureFailure) as error:
            fixture.cleanup_provider_fixture(prepared.location, exited_pids=(child.pid,))
        assert error.value.code == "provider_fixture.runtime_not_stopped"
        assert child.poll() is None
        assert CredentialStore(prepared.location.control_root).describe_channel(fixture.CHANNEL_ID).credential_present
        output, _ = child.communicate(b"x", timeout=10)
        assert child.returncode == 0
        assert output in (b"ready\n", b"ready\r\n")
        result = fixture.cleanup_provider_fixture(prepared.location, exited_pids=(child.pid,))
        assert result["status"] == "cleaned"
        _assert_no_fixture_secret(data_root)
    finally:
        if child.poll() is None:
            child.communicate(b"x", timeout=10)


def test_damaged_secret_cleanup_is_exact_directory_only_and_root_reuse_is_refused(owned) -> None:
    source = _source(owned)
    data_root = _data_root(owned, "damaged")
    prepared = fixture.prepare_provider_fixture(source, data_root, PERSON_ID)
    secrets_path = prepared.location.control_root / "secrets.json"
    original_secret_bytes = secrets_path.read_bytes()
    with pytest.raises(fixture.ProviderFixtureFailure) as reuse:
        fixture.prepare_provider_fixture(source, data_root, PERSON_ID)
    assert reuse.value.code == "provider_fixture.root_in_use"
    assert secrets_path.read_bytes() == original_secret_bytes
    secrets_path.write_text("damaged " + SECRET, encoding="utf-8")
    temp = prepared.location.control_root / ".secrets.json.damaged123.tmp"
    temp.write_text(SECRET, encoding="utf-8")
    source_temp = source / ".secrets.json.source123.tmp"
    source_temp.write_text("synthetic source evidence", encoding="utf-8")
    result = fixture.cleanup_provider_fixture(prepared.location, runtime_never_started=True)
    assert result["method"] == "damaged_secret_file_removed"
    assert not secrets_path.exists() and not temp.exists() and source_temp.exists()
    _assert_no_fixture_secret(data_root)


def test_cleanup_rejects_source_overlap_outside_root_and_link_candidates_before_deletion(
    owned, monkeypatch,
) -> None:
    source = _source(owned)
    data_root = _data_root(owned, "boundary")
    prepared = fixture.prepare_provider_fixture(source, data_root, PERSON_ID)
    for target in (source, owned / "outside/host-data", data_root / "child"):
        with pytest.raises(fixture.ProviderFixtureFailure) as error:
            fixture.capture_provider_fixture(source, target, PERSON_ID)
        assert error.value.code == "provider_fixture.path_invalid"
    with pytest.raises(fixture.ProviderFixtureFailure) as overlap:
        fixture.capture_provider_fixture(data_root / "source", data_root, PERSON_ID)
    assert overlap.value.code == "provider_fixture.path_invalid"
    temp = prepared.location.control_root / ".secrets.json.link123.tmp"
    temp.write_text(SECRET, encoding="utf-8")
    check = fixture._check_existing_path

    def reject_link_candidate(path, *, regular_file=False):
        if path == temp:
            raise fixture.ProviderFixtureFailure("provider_fixture.path_invalid")
        return check(path, regular_file=regular_file)

    with monkeypatch.context() as patch:
        patch.setattr(fixture, "_check_existing_path", reject_link_candidate)
        with pytest.raises(fixture.ProviderFixtureFailure) as invalid:
            fixture.cleanup_provider_fixture(prepared.location, runtime_never_started=True)
        assert invalid.value.code == "provider_fixture.path_invalid"
    assert temp.exists()
    assert CredentialStore(prepared.location.control_root).describe_channel(fixture.CHANNEL_ID).credential_present
    fixture.cleanup_provider_fixture(prepared.location, runtime_never_started=True)


def test_argument_failure_feedback_does_not_echo_untrusted_values(capsys) -> None:
    assert fixture.main([SECRET]) == 1
    captured = capsys.readouterr()
    assert json.loads(captured.out)["code"] == "provider_fixture.arguments_invalid"
    assert SECRET not in captured.out + captured.err
    assert fixture.main(["--help"]) == 1
    help_output = capsys.readouterr()
    assert len(help_output.out.splitlines()) == 1 and not help_output.err
    assert json.loads(help_output.out)["code"] == "provider_fixture.arguments_invalid"
