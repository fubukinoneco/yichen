from __future__ import annotations

import json
from pathlib import Path

import pytest
from pydantic import ValidationError

from core.yichen_llm_workbench.v2.management_catalog import (
    ManagedCatalogAuthority,
    ManagedCatalogError,
    ManagedCatalogIdempotencyConflict,
    ManagedCatalogRevisionConflict,
    ManagedMCPEntry,
    ManagedMCPToolDeclaration,
    ManagedToolPackageEntry,
    PutMCPMutation,
    PutSkillMutation,
    PutToolPackageMutation,
    RemoveCatalogEntryMutation,
    SetCatalogEntryEnabledMutation,
    ToolPackageProfileBinding,
    catalog_mutation_request_sha256,
)
from core.yichen_llm_workbench.v2.managed_package_declarations import (
    BROWSER_SERVICE_HANDLER_REFS,
    BROWSER_SERVICE_PACKAGE_DIGEST,
    browser_service_managed_package_declaration,
)


SHA_A = "a" * 64
SHA_B = "b" * 64


def test_browser_release_has_exact_executable_catalog_and_attempt_policy():
    repository_root = Path(__file__).resolve().parents[3]
    declaration = browser_service_managed_package_declaration(repository_root)
    entry = declaration.mutation.entry
    assert (entry.package_id, entry.package_version, entry.package_digest) == (
        "browser.service",
        2,
        BROWSER_SERVICE_PACKAGE_DIGEST,
    )
    assert tuple(item.handler_ref for item in entry.profile_bindings) == (
        BROWSER_SERVICE_HANDLER_REFS
    )
    assert len(entry.profile_bindings) == 16
    assert entry.binding_sha256 == declaration.binding.binding_sha256
    assert declaration.binding.executable
    assert all(item.binding_kind == "attempt_profile" for item in entry.profile_bindings)
    profiles = {item.profile_ref: item for item in declaration.profiles}
    assert len(profiles) == 16
    assert all(
        item.profile_ref in profiles
        and profiles[item.profile_ref].profile_sha256 == item.profile_sha256
        and profiles[item.profile_ref].reservation.tool_cost_units == 1
        for item in entry.profile_bindings
    )
    capture = next(
        profiles[item.profile_ref]
        for item in entry.profile_bindings
        if item.handler_ref == "browser_service.capture"
    )
    assert capture.reservation.artifact_bytes >= 8 * 1_048_576
    assert capture.reservation.page_reads == 1


def _tool_entry(*, enabled: bool = True) -> ManagedToolPackageEntry:
    return ManagedToolPackageEntry(
        entry_ref="tool-package.browser.service.v2",
        desired_enabled=enabled,
        package_id="browser.service",
        package_version=2,
        package_digest=SHA_A,
        binding_ref="desktop.browser.service.host.v2",
        binding_sha256="c" * 64,
        profile_bindings=(
            ToolPackageProfileBinding(
                handler_ref="browser.acquire",
                profile_ref="budget.browser.acquire.v1",
                profile_sha256=SHA_B,
            ),
        ),
    )


def test_non_executable_tool_declaration_cannot_claim_attempt_profile():
    declaration = ToolPackageProfileBinding(
        binding_kind="non_executable",
        handler_ref="browser_service.acquire",
    )
    assert declaration.profile_ref is None
    assert declaration.profile_sha256 is None
    with pytest.raises(ValidationError):
        ToolPackageProfileBinding(
            binding_kind="non_executable",
            handler_ref="browser_service.acquire",
            profile_ref="budget.browser.acquire.v1",
            profile_sha256=SHA_B,
        )


def test_tool_package_cannot_mix_executable_and_dormant_handler_declarations():
    payload = _tool_entry().model_dump(mode="json")
    payload["profile_bindings"] = [
        payload["profile_bindings"][0],
        ToolPackageProfileBinding(
            binding_kind="non_executable",
            handler_ref="browser_service.open",
        ).model_dump(mode="json"),
    ]
    with pytest.raises(ValidationError):
        ManagedToolPackageEntry.model_validate(payload)


def _mcp_entry(*, enabled: bool = True) -> ManagedMCPEntry:
    return ManagedMCPEntry(
        entry_ref="mcp.research.readonly",
        desired_enabled=enabled,
        server_ref="mcp-server.research",
        managed_connection_ref="mcp-connection.research.primary",
        credential_ref="credential.mcp.research",
        configuration_ref="mcp-config.research.readonly",
        configuration_sha256=SHA_B,
        tools=(
            ManagedMCPToolDeclaration(
                managed_tool_ref="research.lookup",
                display_name="Research lookup",
                description="Read managed research records.",
                input_schema={"type": "object"},
                output_schema={"type": "object"},
                timeout_ms=10_000,
                required_capability_refs=("network.public.read",),
            ),
        ),
    )


def _apply(authority, mutation, *, revision, command, now=1):
    request_sha256 = catalog_mutation_request_sha256(
        expected_revision=revision,
        mutation=mutation,
    )
    return authority.apply_mutation(
        mutation,
        expected_revision=revision,
        command_ref=command,
        request_sha256=request_sha256,
        applied_at_unix_ms=now,
    )


def test_catalog_tool_package_cas_and_runtime_availability_are_separate(tmp_path):
    authority = ManagedCatalogAuthority(tmp_path)
    initial = authority.initialize()
    mutation = PutToolPackageMutation(entry=_tool_entry())
    current, receipt, replayed = _apply(
        authority, mutation, revision=initial.catalog_revision,
        command="control.catalog.put.browser.v2",
    )
    assert not replayed
    assert receipt.changed
    assert current.catalog_revision == 2
    assert current.entries == (_tool_entry(),)
    payload = json.loads(authority.catalog_path.read_text(encoding="utf-8"))
    serialized = json.dumps(payload, sort_keys=True)
    assert "runtime_available" not in serialized
    assert "availability" not in serialized
    assert authority.catalog_path.parent == tmp_path.resolve() / "v2_control"

    with pytest.raises(ManagedCatalogRevisionConflict):
        _apply(
            authority, PutMCPMutation(entry=_mcp_entry()), revision=1,
            command="control.catalog.put.stale",
        )


def test_idempotency_replays_after_restart_and_conflicts_on_changed_request(tmp_path):
    authority = ManagedCatalogAuthority(tmp_path)
    authority.initialize()
    mutation = PutToolPackageMutation(entry=_tool_entry())
    snapshot, receipt, replayed = _apply(
        authority, mutation, revision=1, command="control.catalog.idempotent",
    )
    assert not replayed
    restarted = ManagedCatalogAuthority(tmp_path)
    replay_snapshot, replay_receipt, replayed = _apply(
        restarted, mutation, revision=1, command="control.catalog.idempotent", now=999,
    )
    assert replayed
    assert replay_snapshot == snapshot
    assert replay_receipt == receipt

    changed = PutToolPackageMutation(entry=_tool_entry(enabled=False))
    changed_digest = catalog_mutation_request_sha256(
        expected_revision=1, mutation=changed,
    )
    with pytest.raises(ManagedCatalogIdempotencyConflict):
        restarted.apply_mutation(
            changed, expected_revision=1, command_ref="control.catalog.idempotent",
            request_sha256=changed_digest, applied_at_unix_ms=2,
        )


def test_skill_content_is_immutable_deduplicated_and_verified_on_restart(tmp_path):
    authority = ManagedCatalogAuthority(tmp_path)
    authority.initialize()
    mutation = PutSkillMutation(
        entry_ref="skill.research.summarize",
        desired_enabled=True,
        skill_ref="research.summarize",
        display_name="Research summary",
        description="Create a sourced research summary.",
        content_utf8="# Research summary\n\nUse canonical artifacts and cite sources.\n",
    )
    snapshot, first_receipt, _ = _apply(
        authority, mutation, revision=1, command="control.catalog.skill.put",
    )
    entry = snapshot.entries[0]
    asset_path = authority.skill_asset_root / f"{entry.content_sha256}.md"
    assert asset_path.read_text(encoding="utf-8") == mutation.content_utf8

    same_snapshot, second_receipt, _ = _apply(
        authority, mutation, revision=2, command="control.catalog.skill.put.same",
    )
    assert same_snapshot == snapshot
    assert first_receipt.changed
    assert not second_receipt.changed
    assert second_receipt.catalog_revision == 2
    assert ManagedCatalogAuthority(tmp_path).load_snapshot() == snapshot
    asset_path.write_text("corrupted", encoding="utf-8")
    with pytest.raises(ManagedCatalogError, match="does not match"):
        ManagedCatalogAuthority(tmp_path).load_snapshot()


@pytest.mark.parametrize(
    "content",
    (
        "#!/usr/bin/env python\nprint('no')\n",
        "<script>alert('no')</script>",
        "api_key = plaintext-secret",
        "-----BEGIN " "PRIVATE KEY-----\nsecret",
    ),
)
def test_skill_rejects_executable_or_plaintext_secret_material(content):
    with pytest.raises(ValidationError):
        PutSkillMutation(
            entry_ref="skill.invalid",
            desired_enabled=True,
            skill_ref="invalid",
            display_name="Invalid",
            description="Invalid managed Skill content.",
            content_utf8=content,
        )


def test_typed_entries_reject_paths_commands_keys_and_caller_permissions():
    tool_payload = _tool_entry().model_dump(mode="json")
    tool_payload["executable_path"] = "C:\\browser.exe"
    with pytest.raises(ValidationError):
        ManagedToolPackageEntry.model_validate(tool_payload)

    mcp_payload = _mcp_entry().model_dump(mode="json")
    mcp_payload["command"] = "node server.js"
    with pytest.raises(ValidationError):
        ManagedMCPEntry.model_validate(mcp_payload)

    mcp_payload = _mcp_entry().model_dump(mode="json")
    mcp_payload["api_key"] = "plaintext"
    with pytest.raises(ValidationError):
        ManagedMCPEntry.model_validate(mcp_payload)

    mcp_payload = _mcp_entry().model_dump(mode="json")
    mcp_payload["caller_permission_refs"] = ["caller.admin"]
    with pytest.raises(ValidationError):
        ManagedMCPEntry.model_validate(mcp_payload)

    with pytest.raises(ValidationError):
        ManagedMCPEntry(
            **{
                **_mcp_entry().model_dump(mode="json"),
                "managed_connection_ref": "C:/managed/server",
            }
        )


def test_mcp_enable_and_remove_are_semantic_catalog_mutations(tmp_path):
    authority = ManagedCatalogAuthority(tmp_path)
    authority.initialize()
    snapshot, _, _ = _apply(
        authority, PutMCPMutation(entry=_mcp_entry(enabled=False)), revision=1,
        command="control.catalog.mcp.put",
    )
    assert snapshot.entries[0].desired_enabled is False

    snapshot, _, _ = _apply(
        authority,
        SetCatalogEntryEnabledMutation(
            entry_ref="mcp.research.readonly", desired_enabled=True,
        ),
        revision=2, command="control.catalog.mcp.enable",
    )
    assert snapshot.catalog_revision == 3
    assert snapshot.entries[0].desired_enabled is True

    snapshot, _, _ = _apply(
        authority,
        RemoveCatalogEntryMutation(entry_ref="mcp.research.readonly"),
        revision=3, command="control.catalog.mcp.remove",
    )
    assert snapshot.catalog_revision == 4
    assert snapshot.entries == ()


def test_failed_catalog_commit_preserves_the_previous_snapshot(tmp_path, monkeypatch):
    authority = ManagedCatalogAuthority(tmp_path)
    initial = authority.initialize()
    mutation = PutToolPackageMutation(entry=_tool_entry())

    def fail_write(*_args, **_kwargs):
        raise ManagedCatalogError("injected atomic write failure")

    monkeypatch.setattr(
        "core.yichen_llm_workbench.v2.management_catalog.atomic_write_json",
        fail_write,
    )
    with pytest.raises(ManagedCatalogError, match="injected"):
        _apply(
            authority, mutation, revision=1,
            command="control.catalog.atomic.failure",
        )
    monkeypatch.undo()
    assert ManagedCatalogAuthority(tmp_path).load_snapshot() == initial


def test_preflight_is_read_only_and_replays_only_an_exact_durable_command(tmp_path):
    authority = ManagedCatalogAuthority(tmp_path)
    initial = authority.initialize()
    mutation = PutSkillMutation(
        entry_ref="skill.preflight",
        desired_enabled=True,
        skill_ref="skill.preflight",
        display_name="Preflight",
        description="Read-only mutation preflight.",
        content_utf8="# Preflight\n\nNo asset is committed before zero-active.\n",
    )
    request_sha256 = catalog_mutation_request_sha256(
        expected_revision=1, mutation=mutation,
    )
    before = authority.catalog_path.read_bytes()
    snapshot, receipt, replayed = authority.preflight_mutation(
        mutation,
        expected_revision=1,
        command_ref="control.catalog.preflight",
        request_sha256=request_sha256,
    )
    assert snapshot == initial and receipt is None and replayed is False
    assert authority.catalog_path.read_bytes() == before
    assert not authority.skill_asset_root.exists()

    applied, durable, _ = _apply(
        authority, mutation, revision=1, command="control.catalog.preflight",
    )
    replay_snapshot, replay_receipt, replayed = ManagedCatalogAuthority(
        tmp_path
    ).preflight_mutation(
        mutation,
        expected_revision=1,
        command_ref="control.catalog.preflight",
        request_sha256=request_sha256,
    )
    assert replayed and replay_snapshot == applied and replay_receipt == durable

    changed = PutSkillMutation(
        **{**mutation.model_dump(mode="json"), "content_utf8": "# Changed"}
    )
    with pytest.raises(ManagedCatalogIdempotencyConflict):
        authority.preflight_mutation(
            changed,
            expected_revision=1,
            command_ref="control.catalog.preflight",
            request_sha256=catalog_mutation_request_sha256(
                expected_revision=1, mutation=changed,
            ),
        )
