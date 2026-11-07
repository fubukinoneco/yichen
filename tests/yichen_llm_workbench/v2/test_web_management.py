from __future__ import annotations

import json
from pathlib import Path

import pytest

from core.yichen_llm_workbench.contracts import (
    WebSearchBackend,
    WebSearchSafeSearch,
    WebSearchTimeRange,
)
from core.yichen_llm_workbench.v2.credential_store import (
    CredentialBootstrapPhase,
    CredentialStore,
    native_search_credential_ref,
)
from core.yichen_llm_workbench.v2.contracts import canonical_sha256
from core.yichen_llm_workbench.v2.desktop_settings_management import (
    DesktopManagedCatalogSnapshotRequest,
    DesktopWebManagementApplyRequest,
    DesktopWebManagementSnapshotRequest,
    apply_web_management_mutation,
)
from core.yichen_llm_workbench.v2.web_management import (
    WEB_CREDENTIAL_MISSING_REASON,
    WebCredentialGenerationConflict,
    WebCredentialState,
    WebManagementAuthority,
    WebManagementAvailability,
    WebManagementError,
    WebManagementRevisionConflict,
    WebPolicySettings,
)


CHANNEL_SECRET = "CHANNEL_TEST_SECRET_1234"
SEARCH_SECRET = "SEARCH_TEST_SECRET_5678"


def _retired_brave_control(tmp_path: Path) -> tuple[WebManagementAuthority, dict[str, object]]:
    control = tmp_path / "v2_control"
    authority = WebManagementAuthority(control)
    channels, search = _legacy_payloads()
    _, initial = authority.bootstrap_from_legacy(channels_payload=channels, search_payload=search)
    secrets = json.loads(authority.credential_store.secrets_path.read_text(encoding="utf-8"))
    secrets["revision"] += 1
    secrets["entries"].append({
        "credential_ref": native_search_credential_ref("brave_api"),
        "scope": "workbench-native-search", "generation": 1,
        "value": SEARCH_SECRET, "source": "user", "updated_at_unix_ms": 1,
    })
    authority.credential_store.secrets_path.write_text(json.dumps(secrets), encoding="utf-8")
    payload = initial.model_dump(mode="json", exclude={"snapshot_sha256"})
    payload.update({
        "revision": 9, "backend": "brave_api",
        "credential_ref": native_search_credential_ref("brave_api"),
        "credential_present": True, "credential_generation": 1,
        "credential_state": "present", "availability": "available", "unavailable_reason": None,
    })
    payload["snapshot_sha256"] = canonical_sha256(payload)
    authority.snapshot_path.write_text(json.dumps(payload), encoding="utf-8")
    return authority, payload


def _legacy_payloads(
    *,
    backend: str = "local_no_api",
    search_secret: str = "",
) -> tuple[dict[str, object], dict[str, object]]:
    return (
        {
            "schema_version": "1.0",
            "channels": [
                {
                    "channel_id": "remote-chat",
                    "provider_id": "fixture",
                    "adapter": "openai_compatible",
                    "auth_kind": "api_key",
                    "api_key": CHANNEL_SECRET,
                    "enabled": True,
                    "models": [],
                }
            ],
        },
        {
            "schema_version": "1.0",
            "backend": backend,
            "api_key": search_secret,
            "default_limit": 9,
            "default_region": "US-EN",
            "default_safesearch": "strict",
            "default_time_range": "week",
            "request_timeout_seconds": 21,
        },
    )


def _write_legacy_source(
    root: Path,
    *,
    backend: str = "local_no_api",
    search_secret: str = "",
) -> tuple[dict[str, object], dict[str, object], dict[str, bytes]]:
    channels, search = _legacy_payloads(
        backend=backend,
        search_secret=search_secret,
    )
    root.mkdir(parents=True)
    (root / "channels.json").write_text(
        json.dumps(channels, ensure_ascii=False, indent=2),
        encoding="utf-8",
    )
    (root / "search.json").write_text(
        json.dumps(search, ensure_ascii=False, indent=2),
        encoding="utf-8",
    )
    before = {
        name: (root / name).read_bytes()
        for name in ("channels.json", "search.json")
    }
    return channels, search, before


def _assert_source_unchanged(root: Path, before: dict[str, bytes]) -> None:
    assert {
        name: (root / name).read_bytes()
        for name in ("channels.json", "search.json")
    } == before


def test_retired_brave_snapshot_is_verified_revisioned_and_never_reuses_secret(tmp_path: Path) -> None:
    authority, _payload = _retired_brave_control(tmp_path)
    before_secrets = authority.credential_store.secrets_path.read_bytes()

    with pytest.warns(RuntimeWarning, match="reset to 360"):
        migrated = authority.freeze_snapshot()

    assert migrated.backend is WebSearchBackend.LOCAL_NO_API
    assert migrated.revision == 10
    assert migrated.credential_ref is None
    assert migrated.credential_present is False
    assert authority.credential_store.secrets_path.read_bytes() == before_secrets
    assert authority.credential_store.resolve_for_provider(native_search_credential_ref("brave_api")).get_secret_value() == SEARCH_SECRET
    assert authority.credential_store.describe_native_search("deepseek_api").credential_present is False
    frozen_bytes = authority.snapshot_path.read_bytes()
    assert authority.freeze_snapshot() == migrated
    assert authority.snapshot_path.read_bytes() == frozen_bytes
    dormant = authority.replace_policy(WebPolicySettings(backend=WebSearchBackend.DEEPSEEK_API))
    assert dormant.revision == 11
    assert dormant.availability is WebManagementAvailability.DORMANT
    assert dormant.credential_generation == 0


@pytest.mark.parametrize("corruption", ["digest", "foreign_ref", "unknown_backend", "invalid_state"])
def test_retired_snapshot_corruption_fails_without_rewriting(tmp_path: Path, corruption: str) -> None:
    authority, payload = _retired_brave_control(tmp_path)
    if corruption == "digest":
        payload["snapshot_sha256"] = "0" * 64
    else:
        if corruption == "foreign_ref":
            payload["credential_ref"] = native_search_credential_ref("unrelated")
        elif corruption == "unknown_backend":
            payload["backend"] = "unknown_api"
        else:
            payload["credential_state"] = "missing"
        payload["snapshot_sha256"] = canonical_sha256({key: value for key, value in payload.items() if key != "snapshot_sha256"})
    authority.snapshot_path.write_text(json.dumps(payload), encoding="utf-8")
    before = authority.snapshot_path.read_bytes()

    with pytest.raises(WebManagementError, match="snapshot is invalid"):
        authority.freeze_snapshot()

    assert authority.snapshot_path.read_bytes() == before


def test_retired_legacy_brave_seed_keeps_old_secret_only_at_old_ref(tmp_path: Path) -> None:
    channels, search = _legacy_payloads(backend="brave_api", search_secret=SEARCH_SECRET)
    authority = WebManagementAuthority(tmp_path / "v2_control")

    with pytest.warns(RuntimeWarning, match="reset to 360"):
        _bootstrap, snapshot = authority.bootstrap_from_legacy(channels_payload=channels, search_payload=search)

    assert snapshot.backend is WebSearchBackend.LOCAL_NO_API
    copied = json.loads(authority.credential_store.search_path.read_text(encoding="utf-8"))
    assert copied["backend"] == "local_no_api"
    assert copied.get("credential_ref") is None
    assert "api_key" not in copied
    assert authority.credential_store.resolve_for_provider(native_search_credential_ref("brave_api")).get_secret_value() == SEARCH_SECRET
    assert authority.credential_store.describe_native_search("deepseek_api").generation == 0


def test_local_no_api_bootstrap_copies_then_scrubs_without_mutating_source(
    tmp_path: Path,
) -> None:
    source = tmp_path / "legacy"
    control = tmp_path / "v2_control"
    channels, search, before = _write_legacy_source(source)
    authority = WebManagementAuthority(control)

    bootstrap, snapshot = authority.bootstrap_from_legacy(
        channels_payload=channels,
        search_payload=search,
    )

    assert not bootstrap.already_complete
    assert snapshot.revision == 1
    assert snapshot.backend is WebSearchBackend.LOCAL_NO_API
    assert snapshot.default_limit == 9
    assert snapshot.default_region == "us-en"
    assert snapshot.default_safesearch is WebSearchSafeSearch.STRICT
    assert snapshot.default_time_range is WebSearchTimeRange.WEEK
    assert snapshot.request_timeout_seconds == 21.0
    assert snapshot.credential_ref is None
    assert snapshot.credential_present is False
    assert snapshot.credential_generation == 0
    assert snapshot.credential_state is WebCredentialState.NO_CREDENTIAL
    assert snapshot.availability is WebManagementAvailability.AVAILABLE
    assert snapshot.unavailable_reason is None
    assert len(snapshot.snapshot_sha256) == 64
    _assert_source_unchanged(source, before)

    copied_channels = json.loads(
        (control / "channels.json").read_text(encoding="utf-8")
    )
    copied_search = json.loads(
        (control / "search.json").read_text(encoding="utf-8")
    )
    assert copied_channels["schema_version"] == "2.0"
    assert copied_search["schema_version"] == "2.0"
    assert "api_key" not in copied_channels["channels"][0]
    assert "api_key" not in copied_search
    assert CHANNEL_SECRET not in json.dumps(copied_channels)
    assert SEARCH_SECRET not in json.dumps(copied_search)
    assert CHANNEL_SECRET not in repr(snapshot)
    assert CHANNEL_SECRET not in (control / "web_management.json").read_text(
        encoding="utf-8"
    )

    frozen_bytes = {
        name: (control / name).read_bytes()
        for name in (
            "channels.json",
            "search.json",
            "secrets.json",
            "legacy_catalog_bootstrap.json",
            "web_management.json",
        )
    }
    changed_channels = {"malformed_after_one_time_seed": CHANNEL_SECRET}
    changed_search = {"foreign_password_after_one_time_seed": SEARCH_SECRET}
    second, same_snapshot = authority.bootstrap_from_legacy(
        channels_payload=changed_channels,
        search_payload=changed_search,
    )
    assert second.already_complete
    assert same_snapshot == snapshot
    assert frozen_bytes == {
        name: (control / name).read_bytes()
        for name in frozen_bytes
    }


def test_required_credential_absence_is_a_canonical_dormant_snapshot(
    tmp_path: Path,
) -> None:
    channels, search = _legacy_payloads(backend="deepseek_api")
    authority = WebManagementAuthority(tmp_path / "v2_control")

    _, snapshot = authority.bootstrap_from_legacy(
        channels_payload=channels,
        search_payload=search,
    )

    assert snapshot.backend is WebSearchBackend.DEEPSEEK_API
    assert snapshot.credential_ref == native_search_credential_ref("deepseek_api")
    assert snapshot.credential_present is False
    assert snapshot.credential_generation == 0
    assert snapshot.credential_state is WebCredentialState.MISSING
    assert snapshot.availability is WebManagementAvailability.DORMANT
    assert snapshot.unavailable_reason == WEB_CREDENTIAL_MISSING_REASON


def test_local_no_api_rejects_a_secret_before_seed_or_secret_store_write(
    tmp_path: Path,
) -> None:
    control = tmp_path / "v2_control"
    channels, search = _legacy_payloads(
        backend="local_no_api",
        search_secret=SEARCH_SECRET,
    )

    with pytest.raises(WebManagementError) as failed:
        WebManagementAuthority(control).bootstrap_from_legacy(
            channels_payload=channels,
            search_payload=search,
        )

    assert not control.exists()
    assert SEARCH_SECRET not in str(failed.value)


def test_rotation_advances_generation_and_snapshot_without_mutating_old_freeze(
    tmp_path: Path,
) -> None:
    control = tmp_path / "v2_control"
    channels, search = _legacy_payloads(
        backend="deepseek_api",
        search_secret=SEARCH_SECRET,
    )
    authority = WebManagementAuthority(control)
    _, initial = authority.bootstrap_from_legacy(
        channels_payload=channels,
        search_payload=search,
    )

    rotated = authority.rotate_credential("ROTATED_SEARCH_SECRET_9012")
    same = authority.rotate_credential("ROTATED_SEARCH_SECRET_9012")
    cleared = authority.clear_credential()

    assert initial.revision == 1
    assert initial.credential_generation == 1
    assert initial.credential_present is True
    assert initial.availability is WebManagementAvailability.AVAILABLE
    assert rotated.revision == 2
    assert rotated.credential_generation == 2
    assert rotated.snapshot_sha256 != initial.snapshot_sha256
    assert same == rotated
    assert cleared.revision == 3
    assert cleared.credential_generation == 3
    assert cleared.credential_present is False
    assert cleared.availability is WebManagementAvailability.DORMANT
    assert initial.credential_generation == 1
    assert initial.revision == 1
    for public_value in (
        repr(initial),
        repr(rotated),
        repr(cleared),
        json.dumps(rotated.model_dump(mode="json")),
        (control / "web_management.json").read_text(encoding="utf-8"),
    ):
        assert SEARCH_SECRET not in public_value
        assert "ROTATED_SEARCH_SECRET_9012" not in public_value


def test_direct_secret_commit_is_reconciled_on_next_management_freeze(
    tmp_path: Path,
) -> None:
    control = tmp_path / "v2_control"
    channels, search = _legacy_payloads(backend="deepseek_api")
    store = CredentialStore(control, clock_ms=lambda: 1_700_000_000_000)
    authority = WebManagementAuthority(control, credential_store=store)
    _, missing = authority.bootstrap_from_legacy(
        channels_payload=channels,
        search_payload=search,
    )

    store.set_native_search_secret("deepseek_api", SEARCH_SECRET)
    recovered = WebManagementAuthority(
        control,
        credential_store=CredentialStore(control),
    ).freeze_snapshot()

    assert missing.revision == 1
    assert missing.availability is WebManagementAvailability.DORMANT
    assert recovered.revision == 2
    assert recovered.credential_present is True
    assert recovered.credential_generation == 1
    assert recovered.availability is WebManagementAvailability.AVAILABLE


def test_policy_replacement_is_revisioned_and_old_snapshot_remains_frozen(
    tmp_path: Path,
) -> None:
    channels, search = _legacy_payloads()
    authority = WebManagementAuthority(tmp_path / "v2_control")
    _, initial = authority.bootstrap_from_legacy(
        channels_payload=channels,
        search_payload=search,
    )
    replacement = WebPolicySettings(
        backend=WebSearchBackend.DEEPSEEK_API,
        default_limit=4,
        default_region="GB-EN",
        default_safesearch=WebSearchSafeSearch.OFF,
        default_time_range=WebSearchTimeRange.MONTH,
        request_timeout_seconds=12.0,
    )

    dormant = authority.replace_policy(replacement)
    replay = authority.replace_policy(replacement)

    assert initial.backend is WebSearchBackend.LOCAL_NO_API
    assert initial.availability is WebManagementAvailability.AVAILABLE
    assert dormant.revision == initial.revision + 1
    assert dormant.backend is WebSearchBackend.DEEPSEEK_API
    assert dormant.default_region == "gb-en"
    assert dormant.availability is WebManagementAvailability.DORMANT
    assert replay == dormant
    staging_path = tmp_path / "v2_control" / "search.json"
    staging = json.loads(staging_path.read_text(encoding="utf-8"))
    staging["default_limit"] = 20
    staging["default_region"] = "jp-ja"
    staging_path.write_text(json.dumps(staging), encoding="utf-8")
    assert WebManagementAuthority(tmp_path / "v2_control").freeze_snapshot() == dormant


@pytest.mark.parametrize("phase", tuple(CredentialBootstrapPhase))
def test_bootstrap_recovers_after_every_durable_phase_and_is_fail_closed_until_then(
    tmp_path: Path,
    phase: CredentialBootstrapPhase,
) -> None:
    source = tmp_path / "legacy"
    control = tmp_path / "v2_control"
    channels, search, before = _write_legacy_source(
        source,
        backend="deepseek_api",
        search_secret=SEARCH_SECRET,
    )

    class SimulatedCrash(RuntimeError):
        pass

    def crash(observed: CredentialBootstrapPhase) -> None:
        if observed is phase:
            raise SimulatedCrash(phase.value)

    with pytest.raises(SimulatedCrash):
        WebManagementAuthority(control).bootstrap_from_legacy(
            channels_payload=channels,
            search_payload=search,
            phase_hook=crash,
        )

    with pytest.raises(WebManagementError):
        WebManagementAuthority(control).freeze_snapshot()

    _, recovered = WebManagementAuthority(control).bootstrap_from_legacy(
        channels_payload=channels,
        search_payload=search,
    )
    assert recovered.credential_present is True
    assert recovered.credential_generation == 1
    assert recovered.availability is WebManagementAvailability.AVAILABLE
    _assert_source_unchanged(source, before)
    assert SEARCH_SECRET not in repr(recovered)
    assert SEARCH_SECRET not in (control / "web_management.json").read_text(
        encoding="utf-8"
    )


def test_unexplained_partial_seed_fails_before_any_secret_write(
    tmp_path: Path,
) -> None:
    control = tmp_path / "v2_control"
    channels, search = _legacy_payloads(
        backend="deepseek_api",
        search_secret=SEARCH_SECRET,
    )

    class SimulatedCrash(RuntimeError):
        pass

    with pytest.raises(SimulatedCrash):
        WebManagementAuthority(control).bootstrap_from_legacy(
            channels_payload=channels,
            search_payload=search,
            phase_hook=lambda phase: (
                (_ for _ in ()).throw(SimulatedCrash())
                if phase is CredentialBootstrapPhase.CHANNELS_COPIED
                else None
            ),
        )

    copied = json.loads((control / "channels.json").read_text(encoding="utf-8"))
    copied["channels"][0]["enabled"] = False
    (control / "channels.json").write_text(
        json.dumps(copied),
        encoding="utf-8",
    )
    with pytest.raises(WebManagementError) as failed:
        WebManagementAuthority(control).bootstrap_from_legacy(
            channels_payload=channels,
            search_payload=search,
        )

    assert not (control / "secrets.json").exists()
    assert SEARCH_SECRET not in str(failed.value)
    assert CHANNEL_SECRET not in str(failed.value)


def test_tampered_snapshot_and_invalid_secret_fail_without_plaintext_echo(
    tmp_path: Path,
) -> None:
    control = tmp_path / "v2_control"
    channels, search = _legacy_payloads(backend="deepseek_api")
    authority = WebManagementAuthority(control)
    authority.bootstrap_from_legacy(
        channels_payload=channels,
        search_payload=search,
    )
    rejected = "PRIVATE_REJECTED_SENTINEL "

    with pytest.raises(WebManagementError) as invalid:
        authority.rotate_credential(rejected)
    assert rejected not in str(invalid.value)
    assert rejected not in repr(invalid.value)

    payload = json.loads(
        (control / "web_management.json").read_text(encoding="utf-8")
    )
    payload["default_limit"] = 3
    (control / "web_management.json").write_text(
        json.dumps(payload),
        encoding="utf-8",
    )
    with pytest.raises(WebManagementError, match="snapshot is invalid"):
        WebManagementAuthority(control).freeze_snapshot()


def _desktop_settings_authority(tmp_path: Path) -> WebManagementAuthority:
    authority = WebManagementAuthority(tmp_path / "v2_control")
    authority.bootstrap_from_legacy(
        channels_payload={"schema_version": "1.0", "channels": []},
        search_payload={
            "schema_version": "1.0",
            "backend": "local_no_api",
            "api_key": "",
            "default_limit": 8,
            "default_region": "cn-zh",
            "default_safesearch": "moderate",
            "default_time_range": None,
            "request_timeout_seconds": 15,
        },
    )
    return authority


def test_desktop_settings_requests_are_fixed_operations() -> None:
    DesktopManagedCatalogSnapshotRequest.model_validate(
        {
            "schema_version": "2.0",
            "operation": "llm.management.catalog.snapshot",
        }
    )
    DesktopWebManagementSnapshotRequest.model_validate(
        {
            "schema_version": "1.0",
            "operation": "llm.management.web.snapshot",
        }
    )
    with pytest.raises(ValueError):
        DesktopWebManagementSnapshotRequest.model_validate(
            {
                "schema_version": "1.0",
                "operation": "llm.management.web.snapshot",
                "forward_operation": "llm.control.apply",
            }
        )


def test_web_policy_apply_uses_the_authoritative_revision_cas(tmp_path: Path) -> None:
    authority = _desktop_settings_authority(tmp_path)
    request = DesktopWebManagementApplyRequest.model_validate(
        {
            "schema_version": "1.0",
            "operation": "llm.management.web.apply",
            "expected_revision": 1,
            "mutation": {
                "mutation_kind": "replace_policy",
                "backend": "deepseek_api",
                "default_limit": 12,
                "default_region": "us-en",
                "default_safesearch": "strict",
                "default_time_range": "week",
                "request_timeout_seconds": 20,
            },
        }
    )

    disposition, snapshot = apply_web_management_mutation(authority, request)

    assert disposition == "applied"
    assert snapshot.revision == 2
    assert snapshot.backend is WebSearchBackend.DEEPSEEK_API
    assert snapshot.credential_present is False
    with pytest.raises(WebManagementRevisionConflict):
        apply_web_management_mutation(authority, request)


def test_web_credential_apply_preserves_generation_cas_and_secret_projection(
    tmp_path: Path,
) -> None:
    authority = _desktop_settings_authority(tmp_path)
    _, deepseek = apply_web_management_mutation(
        authority,
        DesktopWebManagementApplyRequest.model_validate(
            {
                "schema_version": "1.0",
                "operation": "llm.management.web.apply",
                "expected_revision": 1,
                "mutation": {
                    "mutation_kind": "replace_policy",
                    "backend": "deepseek_api",
                    "default_limit": 8,
                    "default_region": "cn-zh",
                    "default_safesearch": "moderate",
                    "default_time_range": None,
                    "request_timeout_seconds": 15,
                },
            }
        ),
    )
    set_request = DesktopWebManagementApplyRequest.model_validate(
        {
            "schema_version": "1.0",
            "operation": "llm.management.web.apply",
            "expected_revision": deepseek.revision,
            "mutation": {
                "mutation_kind": "set_credential",
                "expected_credential_generation": deepseek.credential_generation,
                "credential_value": "DESKTOP_SEARCH_SECRET_9012",
            },
        }
    )

    _, configured = apply_web_management_mutation(authority, set_request)

    assert configured.credential_present is True
    assert configured.credential_generation == 1
    assert "DESKTOP_SEARCH_SECRET_9012" not in configured.model_dump_json()
    stale = set_request.model_copy(
        update={
            "expected_revision": configured.revision,
            "mutation": set_request.mutation.model_copy(
                update={"expected_credential_generation": 0}
            ),
        }
    )
    with pytest.raises(WebCredentialGenerationConflict):
        apply_web_management_mutation(authority, stale)
