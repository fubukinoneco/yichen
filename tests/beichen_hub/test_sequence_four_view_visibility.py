"""Host-filtered disclosure projection; not runtime execution authorization."""
from __future__ import annotations

import json
import sqlite3
from types import SimpleNamespace

import pytest

import core.beichen_hub.sequence_protocol.four_view_projection as projection_module
from core.beichen_hub.capabilities.tool_package_contracts import (
    OwnerBindingResolution, OwnerEffectProfile, ToolBinding, ToolBindingKind,
    ToolPackageDefinition,
)
from core.beichen_hub.contracts import (
    AbilityProtocolCatalogSnapshot, CapabilityCatalogSnapshot, CapabilityDefinition,
    CapabilitySideEffect, ControlMode, ProtocolInterfaceCard,
    ProtocolInterfaceCatalogSnapshot, ProtocolInterfaceKind, ToolExecutionStatus,
    canonical_json_hash,
)
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.sequence_protocol.four_view_projection import (
    FourViewVisibility, SequenceFourViewProjection,
)
from .test_managed_mcp_runtime import make_owner, make_package
from .test_tool_package_lifecycle import owned_runtime  # noqa: F401


_NAMES = ("tools", "abilities", "mcp", "skills")
_SCHEMA = {"type": "object", "properties": {}, "additionalProperties": False}


def _json(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


def _tool(capability_id, description="Original tool definition"):
    return CapabilityDefinition(
        capability_id=capability_id, llm_name=capability_id.replace(".", "_"),
        description=description,
    )


def _capabilities(items, *, generation=1, packages=()):
    return CapabilityCatalogSnapshot.create(
        generation=generation, work_mode_id=1, control_mode=ControlMode.WORKSPACE,
        capabilities=list(items), packages=list(packages), provider_capability_ids=[],
    )


def _protocols(*, generation=1):
    return AbilityProtocolCatalogSnapshot.create(generation=generation, protocols=[], groups=[])


def _interfaces(*cards, generation=1):
    return ProtocolInterfaceCatalogSnapshot.create(generation=generation, interfaces=list(cards))


def _card(ref_id, description="Instruction text"):
    return ProtocolInterfaceCard(
        kind=ProtocolInterfaceKind.SKILL, ref_id=ref_id, display_name=ref_id,
        description=description, version="1",
    )


def _visibility(*, capability=lambda _: False, ability=lambda _: False,
                owned=lambda _: False, instruction=lambda _: False):
    return FourViewVisibility(
        capability_definition=capability, ability_protocol=ability,
        owned_definition=owned, instruction_card=instruction,
    )


def _snapshot(projection, capabilities, *, protocols=None, interfaces=None, **query):
    return projection.snapshot(
        capability_catalog=capabilities,
        protocol_catalog=_protocols() if protocols is None else protocols,
        interface_catalog=_interfaces() if interfaces is None else interfaces,
        **query,
    )


def _unexpected(*args, **kwargs):
    pytest.fail("Denied material must not be resolved or observed")


def _registered_mcp(runtime, tmp_path):
    owner, _ = make_owner(tmp_path)
    runtime.author.binding_resolver.mcp_owner = owner
    definition, _, files = make_package(tmp_path, owner)
    manifest, _ = runtime.author.store.save_tool_candidate(
        definition,
        materials={key: value for key, value in files.items() if key.startswith("materials/")},
    )
    result = runtime.public("register", {"candidate_id": "tool_" + manifest.manifest_hash})
    assert result.status == ToolExecutionStatus.SUCCEEDED, (result.error_code, result.error_message)
    runtime.describe(definition.package_id)
    context = runtime.fresh()
    registration = next(
        item for item in runtime.author.load()
        if item.definition.capability_id == definition.package_id
    )
    return definition, manifest, registration, context


def test_denied_catalog_changes_do_not_change_visible_payload_counts_or_hash():
    projection = SequenceFourViewProjection(SimpleNamespace(load=lambda: ()))
    left, right = _tool("test.a_visible"), _tool("test.z_visible")
    denied = _tool("test.m_denied", "Denied original")
    capabilities_a = _capabilities([right, denied, left], generation=4)
    capabilities_b = _capabilities([
        left, right, _tool("test.b_denied", "New denied row"),
        denied.model_copy(update={"description": "Changed denied content"}),
    ], generation=41)
    instruction = _card("visible.instruction")
    hidden_card = _card("denied.instruction")
    interfaces_a = _interfaces(instruction, hidden_card, generation=5)
    interfaces_b = _interfaces(
        instruction, hidden_card.model_copy(update={"description": "Changed denied card"}),
        _card("another.denied_instruction"), generation=51,
    )
    protocols_a, protocols_b = _protocols(generation=6), _protocols(generation=61)
    policy = _visibility(
        capability=lambda item: item.capability_id in {left.capability_id, right.capability_id},
        instruction=lambda item: item.ref_id == instruction.ref_id,
    )

    def snapshot(capabilities, protocols, interfaces, **query):
        return _snapshot(
            projection, capabilities, protocols=protocols, interfaces=interfaces,
            trusted_visibility=policy, **query,
        )

    first = snapshot(capabilities_a, protocols_a, interfaces_a)
    changed_denied = snapshot(capabilities_b, protocols_b, interfaces_b)
    assert first == changed_denied
    assert "generations" not in first
    assert first["visibility"] == "caller_filtered"
    assert first["views"]["tools"] == [left.model_dump(mode="json"), right.model_dump(mode="json")]
    assert first["pages"]["tools"]["total"] == 2
    row, = first["views"]["skills"]
    assert row["material_kind"] == "instruction_material"
    assert row["executable"] is False and row["execution_adapter_available"] is False
    assert row["registered"] is False and row["material_ref"] is None
    for forbidden in (denied.capability_id, hidden_card.ref_id,
                      capabilities_a.catalog_hash, protocols_a.catalog_hash, interfaces_a.catalog_hash):
        assert forbidden not in _json(first)

    page = snapshot(capabilities_b, protocols_b, interfaces_b, view="tools", offset=1, limit=1,
                    expected_snapshot_hash=first["snapshot_hash"])
    assert page["views"]["tools"] == [right.model_dump(mode="json")]
    assert page["pages"] == {"tools": {"offset": 1, "limit": 1, "total": 2, "next_offset": None}}
    assert page["snapshot_hash"] == first["snapshot_hash"]
    assert all(not page["views"][name] for name in ("abilities", "mcp", "skills"))
    end = snapshot(capabilities_b, protocols_b, interfaces_b, view="tools", offset=2, limit=1)
    assert end["views"]["tools"] == [] and end["pages"]["tools"]["total"] == 2

    # The changed allowed row is outside this page: hashing only the page would
    # incorrectly accept the old traversal pin.
    allowed_changed = _capabilities([
        left, right.model_copy(update={"description": "Changed visible definition"}), denied,
    ], generation=99)
    changed = snapshot(allowed_changed, protocols_b, interfaces_b, view="tools", limit=1)
    assert changed["views"]["tools"] == [left.model_dump(mode="json")]
    assert changed["snapshot_hash"] != first["snapshot_hash"]
    with pytest.raises(ValueError, match="^four_view_snapshot_changed$"):
        snapshot(allowed_changed, protocols_b, interfaces_b, view="tools", limit=1,
                 expected_snapshot_hash=first["snapshot_hash"])


class _ProtocolRow:
    """Dump-only boundary double; do not guess the unsupplied summary constructor."""

    def __init__(self, protocol_id, payload, *, forbidden_dump=False):
        self.protocol_id = protocol_id
        self.payload = payload
        self.forbidden_dump = forbidden_dump

    def model_dump(self, *, mode):
        assert mode == "json"
        if self.forbidden_dump:
            pytest.fail("Denied ability must be filtered before serialization")
        return self.payload


def _protocol_boundary(rows, generation):
    return SimpleNamespace(
        protocols=rows, generation=generation,
        catalog_hash=canonical_json_hash({"generation": generation,
                                         "ids": [row.protocol_id for row in rows]}),
    )


def test_ability_filter_preserves_original_opaque_dump_and_ignores_denied_rows():
    projection = SequenceFourViewProjection(SimpleNamespace(load=lambda: ()))
    payload = {"protocol_id": "ability.visible", "opaque_original_pin": {"hash": "c" * 64}}
    allowed = _ProtocolRow("ability.visible", payload)
    denied_a = _ProtocolRow("ability.denied", {"denied": "original"}, forbidden_dump=True)
    denied_b = _ProtocolRow("ability.denied_changed", {"denied": "changed"}, forbidden_dump=True)
    policy = _visibility(ability=lambda item: item.protocol_id == allowed.protocol_id)
    first = _snapshot(
        projection, _capabilities([]), protocols=_protocol_boundary([allowed, denied_a], 1),
        trusted_visibility=policy,
    )
    second = _snapshot(
        projection, _capabilities([], generation=10),
        protocols=_protocol_boundary([allowed, denied_b], 100), trusted_visibility=policy,
    )
    assert first == second
    assert first["views"]["abilities"] == [payload]
    assert first["pages"]["abilities"]["total"] == 1
    changed = _ProtocolRow(allowed.protocol_id, {**payload, "opaque_original_pin": {"hash": "d" * 64}})
    third = _snapshot(
        projection, _capabilities([]), protocols=_protocol_boundary([changed, denied_b], 101),
        trusted_visibility=policy,
    )
    assert third["snapshot_hash"] != first["snapshot_hash"]


@pytest.mark.parametrize("observation", [
    False, None, 0, 1, "true",
    ValueError("observation_detail_must_not_be_returned"),
    KeyError("observation_detail_must_not_be_returned"),
    RuntimeError("observation_detail_must_not_be_returned"),
    sqlite3.OperationalError("observation_detail_must_not_be_returned"),
    HubRuntimeError("TEST-VISIBILITY", "observation_detail_must_not_be_returned"),
])
def test_unknown_truthy_or_failed_callbacks_deny_without_public_reasons(observation):
    projection = SequenceFourViewProjection(SimpleNamespace(load=lambda: ()))
    capabilities = _capabilities([_tool("test.denied")])
    protocols = _protocol_boundary([
        _ProtocolRow("ability.denied", {}, forbidden_dump=True),
    ], 1)
    interfaces = _interfaces(_card("denied.instruction"))

    def observe(_):
        if isinstance(observation, BaseException):
            raise observation
        return observation

    result = _snapshot(
        projection, capabilities, protocols=protocols, interfaces=interfaces,
        trusted_visibility=_visibility(
            capability=observe, ability=observe, owned=observe, instruction=observe,
        ),
    )
    denied = _snapshot(
        projection, capabilities, protocols=protocols, interfaces=interfaces,
        trusted_visibility=_visibility(),
    )
    assert result == denied
    assert all(result["views"][name] == [] for name in _NAMES)
    assert all(result["pages"][name]["total"] == 0 for name in _NAMES)
    assert "observation_detail_must_not_be_returned" not in _json(result)


def test_visibility_is_an_explicit_host_callback_adapter_not_input_flags():
    projection = SequenceFourViewProjection(SimpleNamespace(load=lambda: ()))
    with pytest.raises(TypeError, match="host-installed"):
        _snapshot(projection, _capabilities([]), trusted_visibility={"capability_definition": True})
    with pytest.raises(TypeError, match="host-installed"):
        FourViewVisibility(
            capability_definition=True, ability_protocol=lambda _: True,
            owned_definition=lambda _: True, instruction_card=lambda _: True,
        )


def test_mcp_stable_package_gate_also_hides_accepted_tool_alias_without_observation(
    owned_runtime, tmp_path, monkeypatch,
):
    runtime = owned_runtime
    definition, manifest, registration, context = _registered_mcp(runtime, tmp_path)
    alias = CapabilityDefinition.model_validate({
        **registration.definition.model_dump(mode="json"),
        "capability_id": "test.accepted_material_alias", "llm_name": "accepted_material_alias",
    })
    ordinary = _tool("test.ordinary")
    capabilities = _capabilities(
        [registration.definition, alias, ordinary], packages=context.catalog_snapshot.packages,
    )
    # Use the real owned handler; only the accepted registration envelope is
    # replaced at the supplied load() boundary. No handler constructor is guessed.
    monkeypatch.setattr(runtime.author, "load", lambda: (
        SimpleNamespace(handler=registration.handler, definition=alias),
    ))
    monkeypatch.setattr(projection_module, "material_execution_ref", _unexpected)
    monkeypatch.setattr(runtime.author.binding_resolver, "resolve", _unexpected)
    projection = SequenceFourViewProjection(runtime.author)
    previous = None
    for observation in (False, None, 1, "true", RuntimeError("not_for_output"),
                        sqlite3.OperationalError("not_for_output")):
        seen = []

        def owned(item, value=observation):
            seen.append((item.binding.kind, item.package_id))
            if isinstance(value, BaseException):
                raise value
            return value

        page = _snapshot(
            projection, capabilities, caller_access=_unexpected,
            trusted_visibility=_visibility(capability=lambda _: True, owned=owned),
        )
        assert seen == [(ToolBindingKind.MCP, definition.package_id)]
        assert page["views"]["mcp"] == []
        assert page["views"]["tools"] == [ordinary.model_dump(mode="json")]
        assert page["pages"]["tools"]["total"] == 1
        assert definition.package_id not in _json(page)
        assert alias.capability_id not in _json(page)
        assert manifest.manifest_hash not in _json(page)
        assert "not_for_output" not in _json(page)
        if previous is not None:
            assert page == previous
        previous = page


class _PassiveSkillOwner:
    """Test implementation of the supplied finite ToolBindingResolver contract."""

    def __init__(self):
        self.resolutions = []

    def resolve(self, *, definition, manifest, materials, context):
        self.resolutions.append(definition.package_id)
        return OwnerBindingResolution(
            references_resolved=True, owner_available=True, execution_admissible=True,
            effect_profile=OwnerEffectProfile(side_effect=CapabilitySideEffect.NONE),
            handler=self,
        )

    def execute(self, arguments, context):
        pytest.fail("Projection tests must not execute a Skill")


def test_owned_skill_and_instruction_cards_are_filtered_before_material_observation(
    owned_runtime, monkeypatch,
):
    runtime = owned_runtime
    owner = _PassiveSkillOwner()
    runtime.author.binding_resolver.skill_owner = owner
    definition = ToolPackageDefinition(
        package_id="user.tools.visibility_skill", version="1", llm_name="user_tool_visibility_skill",
        display_name="Owned visibility Skill", description="Projection test material",
        input_schema=_SCHEMA, output_schema=_SCHEMA,
        binding=ToolBinding(
            kind=ToolBindingKind.SKILL, ref_id="synthetic.owned_visibility_skill", version="1",
            material_path="materials/visibility/SKILL.md",
        ),
    )
    manifest, _ = runtime.author.store.save_tool_candidate(
        definition, materials={"materials/visibility/SKILL.md": b"# Passive test Skill\n"},
    )
    result = runtime.public("register", {"candidate_id": "tool_" + manifest.manifest_hash})
    assert result.status == ToolExecutionStatus.SUCCEEDED, (result.error_code, result.error_message)
    context = runtime.fresh()
    before = len(owner.resolutions)
    monkeypatch.setattr(projection_module, "material_execution_ref", _unexpected)
    monkeypatch.setattr(runtime.author.binding_resolver, "resolve", _unexpected)
    visible_card = _card("visible.instruction")
    page = _snapshot(
        SequenceFourViewProjection(runtime.author), context.catalog_snapshot, context=context,
        interfaces=_interfaces(visible_card, _card(definition.binding.ref_id)),
        caller_access=_unexpected,
        trusted_visibility=_visibility(
            capability=lambda _: True, owned=lambda _: False,
            instruction=lambda card: card.ref_id == visible_card.ref_id,
        ),
    )
    assert len(owner.resolutions) == before
    assert definition.package_id not in _json(page)
    assert definition.binding.ref_id not in _json(page)
    row, = page["views"]["skills"]
    assert page["pages"]["skills"]["total"] == 1
    assert row["material_kind"] == "instruction_material" and row["executable"] is False
    assert row["registered"] is False and row["execution_adapter_available"] is False
    assert row["material_ref"] is None


def test_withdrawal_of_denied_registration_and_global_generations_do_not_change_snapshot(
    owned_runtime, tmp_path,
):
    runtime = owned_runtime
    definition, _, registration, context = _registered_mcp(runtime, tmp_path)
    projection = SequenceFourViewProjection(runtime.author)
    card = _card("visible.instruction")
    policy = _visibility(
        capability=lambda _: True,
        owned=lambda item: item.package_id != definition.package_id,
        instruction=lambda _: True,
    )
    before = _snapshot(
        projection, context.catalog_snapshot, context=context,
        protocols=_protocols(generation=10), interfaces=_interfaces(card, generation=11),
        trusted_visibility=policy,
    )
    result = runtime.public("unregister", {
        "package_id": definition.package_id, "expected_revision": registration.handler.revision,
    })
    assert result.status == ToolExecutionStatus.SUCCEEDED, (result.error_code, result.error_message)
    context = runtime.fresh()
    after = _snapshot(
        projection, context.catalog_snapshot, context=context,
        protocols=_protocols(generation=100), interfaces=_interfaces(card, generation=110),
        trusted_visibility=policy, expected_snapshot_hash=before["snapshot_hash"],
    )
    assert before == after


def test_registration_observation_failures_never_fall_back_or_publish_global_error_status(
    owned_runtime, tmp_path, monkeypatch,
):
    runtime = owned_runtime
    definition, manifest, _, context = _registered_mcp(runtime, tmp_path)
    projection = SequenceFourViewProjection(runtime.author)
    baseline = _snapshot(
        projection, context.catalog_snapshot, context=context,
        trusted_visibility=_visibility(capability=lambda _: True),
    )
    all_denied = _snapshot(
        projection, context.catalog_snapshot, context=context, trusted_visibility=_visibility(),
    )
    allow = _visibility(capability=lambda _: True, owned=lambda _: True)

    def candidate_failure(*args, **kwargs):
        raise ValueError("not_for_output " + manifest.manifest_hash)

    with monkeypatch.context() as patch:
        patch.setattr(projection_module, "load_tool_candidate", candidate_failure)
        patch.setattr(projection_module, "material_execution_ref", _unexpected)
        failed_candidate = _snapshot(
            projection, context.catalog_snapshot, context=context, caller_access=_unexpected,
            trusted_visibility=allow,
        )
    assert failed_candidate == baseline
    assert definition.package_id not in _json(failed_candidate)

    def registration_failure():
        raise sqlite3.OperationalError("not_for_output " + definition.package_id)

    with monkeypatch.context() as patch:
        patch.setattr(runtime.author, "load", registration_failure)
        failed_catalog = _snapshot(
            projection, context.catalog_snapshot, context=context, caller_access=_unexpected,
            trusted_visibility=allow,
        )
        legacy = _snapshot(projection, context.catalog_snapshot, context=context)
    assert failed_catalog == all_denied
    assert failed_catalog["views"]["tools"] == []
    assert failed_catalog["views"]["mcp"] == []
    assert failed_catalog["availability_reason"] is None
    assert failed_catalog["view_status"] == {name: "ready" for name in _NAMES}
    assert "generations" not in failed_catalog
    assert "not_for_output" not in _json(failed_catalog)
    assert "registered_material_catalog_unavailable" not in _json(failed_catalog)
    # The opt-in branch must not change legacy owner/admin error observations.
    assert legacy["view_status"]["mcp"] == legacy["view_status"]["skills"] == "unavailable"
    assert legacy["availability_reason"] == "registered_material_catalog_unavailable"
    assert "generations" in legacy


def test_default_owner_snapshot_keeps_original_byte_shape_and_global_hash_formula():
    projection = SequenceFourViewProjection(SimpleNamespace(load=lambda: ()))
    capabilities = _capabilities([_tool("test.b_original"), _tool("test.a_original")], generation=7)
    protocols, interfaces = _protocols(generation=8), _interfaces(generation=9)
    status = {name: "ready" for name in _NAMES}
    expected = {
        "schema_version": "1.0",
        "generations": {"tools": 7, "abilities": 8, "interfaces": 9},
        "view_status": status,
        "availability_reason": None,
        "views": {
            "tools": [item.model_dump(mode="json") for item in capabilities.capabilities],
            "abilities": [], "mcp": [], "skills": [],
        },
        "snapshot_hash": canonical_json_hash({
            "tools": capabilities.catalog_hash, "abilities": protocols.catalog_hash,
            "interfaces": interfaces.catalog_hash, "owned_heads": [], "view_status": status,
        }),
        "pages": {
            name: {"offset": 0, "limit": 100, "total": 2 if name == "tools" else 0,
                   "next_offset": None}
            for name in _NAMES
        },
    }
    actual = _snapshot(projection, capabilities, protocols=protocols, interfaces=interfaces)
    assert _json(actual).encode("utf-8") == _json(expected).encode("utf-8")
    explicit_default = _snapshot(
        projection, capabilities, protocols=protocols, interfaces=interfaces,
        trusted_visibility=None,
    )
    assert _json(explicit_default).encode("utf-8") == _json(expected).encode("utf-8")
