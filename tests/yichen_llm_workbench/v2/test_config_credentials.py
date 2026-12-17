from __future__ import annotations

import json
from pathlib import Path

import pytest

from core.yichen_llm_workbench.v2.credential_store import (
    LEGACY_PLAINTEXT_MIGRATION_REVISION,
    CredentialMigrationPhase,
    CredentialNotConfigured,
    CredentialStore,
    CredentialStoreError,
    channel_credential_ref,
    native_search_credential_ref,
)


CHANNEL_SECRET = "TEST_ONLY_NOT_A_SECRET"
SEARCH_SECRET = "TEST_ONLY_NOT_A_SECRET"


@pytest.mark.parametrize("backend", ["brave_api", "baidu_html", "bing_rss", "duckduckgo_html", "duckduckgo_lightweight"])
def test_retired_search_backends_cannot_accept_new_credentials(tmp_path: Path, backend: str) -> None:
    store = CredentialStore(tmp_path)
    store.initialize()
    before = store.secrets_path.read_bytes()
    with pytest.raises(CredentialStoreError, match="retired"):
        store.set_native_search_secret(backend, SEARCH_SECRET)
    assert store.secrets_path.read_bytes() == before


def test_deepseek_search_secret_retains_scope_generation_and_clear_contract(tmp_path: Path) -> None:
    store = CredentialStore(tmp_path)
    store.initialize()
    first = store.set_native_search_secret("deepseek_api", "deepseek-secret-1234")
    second = store.set_native_search_secret("deepseek_api", "rotated-secret-5678")
    assert first.credential_ref == second.credential_ref == native_search_credential_ref("deepseek_api")
    assert (first.generation, second.generation) == (1, 2)
    assert store.describe_native_search("brave_api").credential_present is False
    cleared = store.clear_native_search_secret("deepseek_api")
    assert cleared.generation == 3
    assert cleared.credential_present is False


def _legacy_config(tmp_path: Path) -> CredentialStore:
    fixture_path = Path(
        "artifacts/reports/fixtures/llm_workbench_redesign_b00/v1_config_shapes.json"
    )
    fixture = json.loads(fixture_path.read_text(encoding="utf-8"))
    (tmp_path / "channels.json").write_text(
        json.dumps(fixture["channels.json"], ensure_ascii=False),
        encoding="utf-8",
    )
    (tmp_path / "search.json").write_text(
        json.dumps(fixture["search.json"], ensure_ascii=False),
        encoding="utf-8",
    )
    return CredentialStore(tmp_path, clock_ms=lambda: 1_700_000_000_000)


def test_secret_write_replace_clear_returns_only_masked_projection(
    tmp_path: Path,
) -> None:
    store = CredentialStore(tmp_path, clock_ms=lambda: 1_700_000_000_000)
    store.initialize()

    first = store.set_channel_secret("channel-a", "secret-value-1234")
    same = store.set_channel_secret("channel-a", "secret-value-1234")
    replaced = store.set_channel_secret("channel-a", "replacement-9876")

    assert first.credential_present
    assert first.masked_tail == "****1234"
    assert same.generation == first.generation == 1
    assert replaced.generation == 2
    assert replaced.masked_tail == "****9876"
    assert "replacement-9876" not in repr(replaced)
    assert "replacement-9876" not in json.dumps(replaced.model_dump(mode="json"))
    assert (
        store.resolve_for_provider(
            replaced.credential_ref,
            expected_generation=2,
        ).get_secret_value()
        == "replacement-9876"
    )

    cleared = store.clear_channel_secret("channel-a")
    assert not cleared.credential_present
    assert cleared.masked_tail is None
    assert cleared.generation == 3
    with pytest.raises(CredentialNotConfigured):
        store.resolve_for_provider(cleared.credential_ref)


def test_short_secrets_never_echo_their_entire_value_in_mask(tmp_path: Path) -> None:
    projection = CredentialStore(tmp_path).set_channel_secret("short", "abc")

    assert projection.masked_tail == "****"
    assert "abc" not in repr(projection)


@pytest.mark.parametrize(
    "phase",
    list(CredentialMigrationPhase),
)
def test_two_phase_migration_is_idempotent_after_every_crash_point(
    tmp_path: Path,
    phase: CredentialMigrationPhase,
) -> None:
    store = _legacy_config(tmp_path)

    class SimulatedCrash(RuntimeError):
        pass

    def crash_hook(observed: CredentialMigrationPhase) -> None:
        if observed is phase:
            raise SimulatedCrash(phase.value)

    with pytest.raises(SimulatedCrash):
        store.migrate_legacy_plaintext(phase_hook=crash_hook)

    recovered = CredentialStore(
        tmp_path,
        clock_ms=lambda: 1_700_000_000_001,
    ).migrate_legacy_plaintext()
    channels = json.loads((tmp_path / "channels.json").read_text(encoding="utf-8"))
    search = json.loads((tmp_path / "search.json").read_text(encoding="utf-8"))
    secret_store = CredentialStore(tmp_path)

    assert recovered.migration_revision == LEGACY_PLAINTEXT_MIGRATION_REVISION
    assert channels["schema_version"] == "2.0"
    assert search["schema_version"] == "2.0"
    assert all("api_key" not in row for row in channels["channels"])
    assert "api_key" not in search
    assert CHANNEL_SECRET not in json.dumps(channels)
    assert SEARCH_SECRET not in json.dumps(search)
    assert (
        secret_store.resolve_for_provider(
            channel_credential_ref("fixture-channel")
        ).get_secret_value()
        == CHANNEL_SECRET
    )
    assert (
        secret_store.resolve_for_provider(
            native_search_credential_ref("serper")
        ).get_secret_value()
        == SEARCH_SECRET
    )


def test_completed_migration_is_byte_idempotent(tmp_path: Path) -> None:
    store = _legacy_config(tmp_path)
    first = store.migrate_legacy_plaintext()
    before = {
        name: (tmp_path / name).read_bytes()
        for name in ("channels.json", "search.json", "secrets.json")
    }

    second = store.migrate_legacy_plaintext()
    after = {
        name: (tmp_path / name).read_bytes()
        for name in ("channels.json", "search.json", "secrets.json")
    }

    assert not first.already_complete
    assert second.already_complete
    assert before == after
    secrets = json.loads((tmp_path / "secrets.json").read_text(encoding="utf-8"))
    assert secrets["completed_migrations"] == [LEGACY_PLAINTEXT_MIGRATION_REVISION]


def test_migration_preserves_an_unconfigured_credential_as_an_absent_projection(
    tmp_path: Path,
) -> None:
    (tmp_path / "channels.json").write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "channels": [
                    {
                        "channel_id": "not-configured",
                        "auth_kind": "api_key",
                        "api_key": "",
                    }
                ],
            }
        ),
        encoding="utf-8",
    )
    (tmp_path / "search.json").write_text(
        json.dumps({"schema_version": "1.0", "backend": "local_no_api"}),
        encoding="utf-8",
    )

    CredentialStore(tmp_path).migrate_legacy_plaintext()

    channels = json.loads((tmp_path / "channels.json").read_text(encoding="utf-8"))
    row = channels["channels"][0]
    assert "api_key" not in row
    assert row["credential_present"] is False
    assert row["credential_generation"] == 0
    with pytest.raises(CredentialNotConfigured):
        CredentialStore(tmp_path).resolve_for_provider(row["credential_ref"])


def test_user_rotation_after_phase_one_wins_over_stale_legacy_plaintext(
    tmp_path: Path,
) -> None:
    store = _legacy_config(tmp_path)

    class SimulatedCrash(RuntimeError):
        pass

    with pytest.raises(SimulatedCrash):
        store.migrate_legacy_plaintext(
            phase_hook=lambda phase: (
                (_ for _ in ()).throw(SimulatedCrash())
                if phase is CredentialMigrationPhase.SECRETS_PERSISTED
                else None
            )
        )

    rotated = store.set_channel_secret("fixture-channel", "USER_ROTATED_KEY_9876")
    assert rotated.generation == 2
    store.migrate_legacy_plaintext()

    assert (
        store.resolve_for_provider(
            channel_credential_ref("fixture-channel")
        ).get_secret_value()
        == "USER_ROTATED_KEY_9876"
    )
    channels = json.loads((tmp_path / "channels.json").read_text(encoding="utf-8"))
    assert channels["channels"][0]["credential_generation"] == 2
    assert channels["channels"][0]["credential_present"] is True


def test_completed_catalog_projections_follow_rotation_clear_and_restart_repair(
    tmp_path: Path,
) -> None:
    store = _legacy_config(tmp_path)
    store.migrate_legacy_plaintext()

    channel = store.set_channel_secret("fixture-channel", "ROTATED_CHANNEL_4321")
    search = store.set_native_search_secret("serper", "ROTATED_SEARCH_8765")
    channels_payload = json.loads(
        (tmp_path / "channels.json").read_text(encoding="utf-8")
    )
    search_payload = json.loads(
        (tmp_path / "search.json").read_text(encoding="utf-8")
    )

    assert channels_payload["channels"][0]["credential_ref"] == channel.credential_ref
    assert channels_payload["channels"][0]["credential_generation"] == 2
    assert channels_payload["channels"][0]["credential_present"] is True
    assert search_payload["credential_ref"] == search.credential_ref
    assert search_payload["credential_generation"] == 2
    assert search_payload["credential_present"] is True
    assert "ROTATED_" not in json.dumps(channels_payload)
    assert "ROTATED_" not in json.dumps(search_payload)

    cleared = store.clear_channel_secret("fixture-channel")
    assert cleared.generation == 3

    # Model the only cross-file crash window: the secret authority committed,
    # but a stale channel projection survived. Startup must advance, never roll
    # the secret authority back or mint another generation.
    channels_payload["channels"][0]["credential_generation"] = 2
    channels_payload["channels"][0]["credential_present"] = True
    (tmp_path / "channels.json").write_text(
        json.dumps(channels_payload),
        encoding="utf-8",
    )

    restarted = CredentialStore(tmp_path)
    document = restarted.initialize()
    repaired = json.loads(
        (tmp_path / "channels.json").read_text(encoding="utf-8")
    )["channels"][0]

    assert document.revision == 5
    assert repaired["credential_generation"] == 3
    assert repaired["credential_present"] is False
    assert repaired["credential_ref"] == cleared.credential_ref


def test_catalog_projection_newer_than_secret_authority_fails_closed(
    tmp_path: Path,
) -> None:
    store = _legacy_config(tmp_path)
    store.migrate_legacy_plaintext()
    channels = json.loads((tmp_path / "channels.json").read_text(encoding="utf-8"))
    channels["channels"][0]["credential_generation"] = 99
    (tmp_path / "channels.json").write_text(
        json.dumps(channels),
        encoding="utf-8",
    )

    with pytest.raises(CredentialStoreError, match="newer than"):
        CredentialStore(tmp_path).initialize()

    assert json.loads(
        (tmp_path / "channels.json").read_text(encoding="utf-8")
    )["channels"][0]["credential_generation"] == 99


def test_browser_module_database_and_mcp_refs_are_rejected(tmp_path: Path) -> None:
    store = CredentialStore(tmp_path)
    store.initialize()

    for unowned in (
        "credential.browser.cookie.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "credential.module.tool-package.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "credential.database.postgres.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "credential.mcp.server.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ):
        with pytest.raises(CredentialStoreError):
            store.describe_ref(unowned)


@pytest.mark.parametrize("backend", ["baidu_baike_business", "百度百科业务"])
def test_baidu_baike_business_key_is_rejected_before_any_secret_write(
    tmp_path: Path,
    backend: str,
) -> None:
    (tmp_path / "channels.json").write_text(
        json.dumps({"schema_version": "1.0", "channels": []}),
        encoding="utf-8",
    )
    (tmp_path / "search.json").write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "backend": backend,
                "api_key": "BUSINESS_KEY_MUST_STAY_EXTERNAL",
            }
        ),
        encoding="utf-8",
    )
    before = (tmp_path / "search.json").read_bytes()

    with pytest.raises(CredentialStoreError):
        CredentialStore(tmp_path).migrate_legacy_plaintext()

    assert not (tmp_path / "secrets.json").exists()
    assert (tmp_path / "search.json").read_bytes() == before


def test_nested_cookie_or_module_token_fails_preflight_without_partial_write(
    tmp_path: Path,
) -> None:
    (tmp_path / "channels.json").write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "channels": [
                    {
                        "channel_id": "bad-channel",
                        "auth_kind": "bearer",
                        "api_key": "VALID_CHANNEL_KEY",
                        "options": {"browser_cookie": "OUT_OF_SCOPE"},
                    }
                ],
            }
        ),
        encoding="utf-8",
    )
    (tmp_path / "search.json").write_text(
        json.dumps({"schema_version": "1.0", "backend": "local_no_api"}),
        encoding="utf-8",
    )

    with pytest.raises(CredentialStoreError):
        CredentialStore(tmp_path).migrate_legacy_plaintext()

    assert not (tmp_path / "secrets.json").exists()
    channels = json.loads((tmp_path / "channels.json").read_text(encoding="utf-8"))
    assert channels["channels"][0]["api_key"] == "VALID_CHANNEL_KEY"


def test_nested_access_key_fails_closed_as_an_out_of_scope_secret(
    tmp_path: Path,
) -> None:
    (tmp_path / "channels.json").write_text(
        json.dumps(
            {
                "schema_version": "1.0",
                "channels": [
                    {
                        "channel_id": "bad-channel",
                        "auth_kind": "bearer",
                        "api_key": "VALID_CHANNEL_KEY",
                        "options": {"access_key": "OUT_OF_SCOPE"},
                    }
                ],
            }
        ),
        encoding="utf-8",
    )
    (tmp_path / "search.json").write_text(
        json.dumps({"schema_version": "1.0", "backend": "local_no_api"}),
        encoding="utf-8",
    )

    with pytest.raises(CredentialStoreError):
        CredentialStore(tmp_path).migrate_legacy_plaintext()

    assert not (tmp_path / "secrets.json").exists()


def test_credential_errors_and_public_projection_never_include_plaintext(
    tmp_path: Path,
) -> None:
    store = CredentialStore(tmp_path)
    projection = store.set_native_search_secret("serper", "PRIVATE_SEARCH_KEY_4321")

    with pytest.raises(CredentialNotConfigured) as stale:
        store.resolve_for_provider(
            projection.credential_ref,
            expected_generation=999,
        )

    assert "PRIVATE_SEARCH_KEY_4321" not in str(stale.value)
    assert "PRIVATE_SEARCH_KEY_4321" not in repr(projection)


def test_invalid_secret_errors_never_render_rejected_plaintext(tmp_path: Path) -> None:
    store = CredentialStore(tmp_path)
    rejected = "PRIVATE_SENTINEL_" + ("x" * 8_300)

    with pytest.raises(CredentialStoreError) as invalid:
        store.set_channel_secret("fixture-channel", rejected)

    assert "PRIVATE_SENTINEL_" not in str(invalid.value)
    assert "PRIVATE_SENTINEL_" not in repr(invalid.value)
    assert not (tmp_path / "secrets.json").exists()
