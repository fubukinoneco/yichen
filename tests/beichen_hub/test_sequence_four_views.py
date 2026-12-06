"""Owner/admin passive projection, not Workbench denied-visibility coverage.

Production caller filtering, nested admission and owned Skill remain untested.
"""
from __future__ import annotations

import json

import pytest

from core.beichen_hub.contracts import (
    AbilityProtocolCatalogSnapshot, ProtocolInterfaceCard,
    ProtocolInterfaceCatalogSnapshot, ProtocolInterfaceKind, ToolExecutionStatus,
)
from core.beichen_hub.sequence_protocol.four_view_projection import (
    FourViewCallerAccess, SequenceFourViewProjection,
)
from .test_managed_mcp_runtime import make_owner, make_package
from .test_tool_package_lifecycle import owned_runtime  # noqa: F401


def _catalogs():
    protocols = AbilityProtocolCatalogSnapshot.create(generation=1, protocols=[], groups=[])
    interfaces = ProtocolInterfaceCatalogSnapshot.create(
        generation=1, interfaces=[ProtocolInterfaceCard(
            kind=ProtocolInterfaceKind.SKILL, ref_id="synthetic.instruction",
            display_name="Instruction only", version="1",
        )],
    )
    return protocols, interfaces


def _heads(author):
    return tuple(author._read(
        "SELECT package_id, candidate_id, version, revision, withdrawn, accepted_definition_json "
        "FROM heads ORDER BY package_id"
    ))


def _json(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8")


def test_owned_mcp_passive_observations_and_withdrawal(owned_runtime, tmp_path):
    runtime = owned_runtime
    owner, client = make_owner(tmp_path)
    runtime.author.binding_resolver.mcp_owner = owner
    definition, _, files = make_package(tmp_path, owner)
    manifest, _ = runtime.author.store.save_tool_candidate(
        definition, materials={key: value for key, value in files.items() if key.startswith("materials/")})
    candidate = "tool_" + manifest.manifest_hash
    protocols, interfaces = _catalogs()
    projection = SequenceFourViewProjection(runtime.author)
    ctx = runtime.fresh()

    def snapshot(**query):
        return projection.snapshot(
            capability_catalog=ctx.catalog_snapshot, protocol_catalog=protocols,
            interface_catalog=interfaces, context=ctx, **query,
        )

    before = (_heads(runtime.author), len(client.outcomes))
    page = snapshot(limit=100)
    assert page["views"]["mcp"] == []
    instruction, = page["views"]["skills"]
    assert instruction["registered"] is False and instruction["executable"] is False
    assert instruction["material_kind"] == "instruction_material"
    assert instruction["material_ref"] is None
    assert instruction["reason_codes"] == ["instruction_material_not_executable"]
    assert (_heads(runtime.author), len(client.outcomes)) == before
    assert client.outcomes == []

    registered = runtime.public("register", {"candidate_id": candidate})
    assert registered.status == ToolExecutionStatus.SUCCEEDED, (registered.error_code, registered.error_message)
    runtime.describe(definition.package_id)
    assert len(client.outcomes) == 1 and not client.outcomes[0].call_started
    ctx = runtime.fresh()
    before = (_heads(runtime.author), len(client.outcomes))
    page = snapshot(limit=100)
    row, = page["views"]["mcp"]
    assert row["package_id"] == definition.package_id
    assert row["candidate_id"] == candidate and row["registration_revision"] == 1
    assert row["material_ref"] is not None and row["registered"] is True
    assert row["qualification"] == "qualified" and row["caller_enabled"] is True
    assert row["connection"] == "not_observed"
    assert row["caller_authorized"] is None and row["execution_adapter_available"] is None
    assert row["executable"] is None
    assert "scoped_caller_not_observed" in row["reason_codes"]

    for allowed, adapter, executable, reason in [
        (True, None, None, None),
        (None, True, None, None),
        (True, True, True, None),
        (False, True, False, "caller_use_denied"),
        (True, False, False, "caller_execution_adapter_unavailable"),
    ]:
        observed = snapshot(caller_access=lambda ref, a=allowed, b=adapter: FourViewCallerAccess(a, b))
        observed_row, = observed["views"]["mcp"]
        assert observed_row["caller_authorized"] is allowed
        assert observed_row["execution_adapter_available"] is adapter
        assert observed_row["executable"] is executable
        assert observed_row["connection"] == "not_observed"
        if reason is not None:
            assert reason in observed_row["reason_codes"]
        assert observed["views"]["skills"] == [instruction]

    def unavailable(ref):
        raise RuntimeError("synthetic observation failure")

    failed, = snapshot(caller_access=unavailable)["views"]["mcp"]
    assert failed["executable"] is None and failed["caller_authorized"] is None
    assert failed["execution_adapter_available"] is None
    assert failed["availability_reason"] == "caller_authority_unavailable"
    assert "synthetic observation failure" not in _json(failed).decode("utf-8")

    for name, items in [("tools", ctx.catalog_snapshot.capabilities), ("abilities", protocols.protocols)]:
        assert len(items) <= 100
        assert page["pages"][name]["total"] == len(items)
        assert _json(page["views"][name]) == _json([item.model_dump(mode="json") for item in items])
    first = snapshot(view="tools", limit=1)
    assert len(first["views"]["tools"]) == 1
    assert first["pages"]["tools"]["next_offset"] == 1
    second = snapshot(view="tools", offset=1, limit=1, expected_snapshot_hash=page["snapshot_hash"])
    assert second["pages"]["tools"]["offset"] == 1
    assert len(second["views"]["tools"]) == 1
    assert first["views"]["tools"] + second["views"]["tools"] == page["views"]["tools"][:2]
    assert all(not first["views"][name] for name in ("abilities", "mcp", "skills"))
    assert (_heads(runtime.author), len(client.outcomes)) == before

    withdrawn = runtime.public("unregister", {"package_id": definition.package_id, "expected_revision": 1})
    assert withdrawn.status == ToolExecutionStatus.SUCCEEDED
    before = (_heads(runtime.author), len(client.outcomes))
    # Keep the original exact context so the accepted-head change alone invalidates the hash.
    with pytest.raises(ValueError, match="^four_view_snapshot_changed$"):
        snapshot(view="mcp", expected_snapshot_hash=page["snapshot_hash"])
    ctx = runtime.fresh()
    withdrawn_page = snapshot(
        view="mcp", caller_access=lambda ref: pytest.fail("withdrawn caller must not be observed"))
    withdrawn_row, = withdrawn_page["views"]["mcp"]
    assert withdrawn_page["snapshot_hash"] != page["snapshot_hash"]
    assert withdrawn_row["package_id"] == definition.package_id
    assert withdrawn_row["registered"] is False and withdrawn_row["executable"] is False
    assert withdrawn_row["previously_registered"] is True
    assert "registered_material_disabled" in withdrawn_row["reason_codes"]
    assert (_heads(runtime.author), len(client.outcomes)) == before


def test_duplicate_interfaces_and_invalid_queries_are_rejected(owned_runtime):
    protocols, interfaces = _catalogs()
    card, = interfaces.interfaces
    with pytest.raises(ValueError, match="duplicate refs"):
        ProtocolInterfaceCatalogSnapshot.create(generation=1, interfaces=[card, card])
    projection = SequenceFourViewProjection(owned_runtime.author)
    ctx = owned_runtime.fresh()
    before = _heads(owned_runtime.author)
    for query in [{"view": "invalid"}, {"offset": True}, {"offset": -1}, {"limit": 0}, {"limit": 101}]:
        with pytest.raises(ValueError, match="four-view queries"):
            projection.snapshot(
                capability_catalog=ctx.catalog_snapshot, protocol_catalog=protocols,
                interface_catalog=interfaces, context=ctx, **query,
            )
    assert _heads(owned_runtime.author) == before
