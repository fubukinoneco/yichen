from __future__ import annotations

from typing import Any

import pytest

from core.beichen_hub import (
    CapabilitiesConfig,
    CapabilityDefinition,
    CapabilityOverride,
    CapabilityRegistration,
    CapabilityRegistry,
    ControlMode,
    FoundationCapabilityProvider,
    JsonPersonaStateStore,
    StaticCapabilityProvider,
)
from core.beichen_hub.errors import (
    HUB_CAPABILITY_CATALOG_STALE,
    HUB_CAPABILITY_REGISTRY_INVALID,
    HubRuntimeError,
)
from core.beichen_hub.capabilities.packages import (
    BECHEN_CAPABILITY_PACKAGES,
    D0_CAPABILITY_IDS,
    DATA_CHART_PACKAGE_ID,
    EXTERNAL_CLI_PACKAGE_ID,
    MULTIMEDIA_PACKAGE_ID,
    NOTE_TOOLS_GROUP,
    WORKBENCH_CONTROL_GROUP,
    metadata_for_capability,
)
from core.beichen_hub.contracts import (
    CapabilityAccessProfile,
    CapabilityExposureMode,
    CapabilitySideEffect,
)


class EchoHandler:
    def execute(self, arguments, context) -> Any:
        del context
        return arguments


class MutableProvider:
    provider_id = "test.mutable"

    def __init__(self) -> None:
        self.invalid = False

    def load(self) -> tuple[CapabilityRegistration, ...]:
        first = registration("project.echo", "project_echo")
        if not self.invalid:
            return (first,)
        return (
            first,
            registration("project.echo", "project_echo_second"),
        )


def registration(
    capability_id: str,
    llm_name: str,
    *,
    foundational: bool = False,
) -> CapabilityRegistration:
    return CapabilityRegistration(
        definition=CapabilityDefinition(
            capability_id=capability_id,
            llm_name=llm_name,
            description=f"Capability {capability_id}",
            foundational=foundational,
        ),
        handler=EchoHandler(),
    )


def test_behavior_tree_is_bounded_and_compat_entries_stay_hidden() -> None:
    roots = [
        item.package_id for item in BECHEN_CAPABILITY_PACKAGES
        if item.parent_package_id is None
    ]
    assert sum(root.startswith("beichen.behavior.") for root in roots) == 8
    assert sorted(root for root in roots if not root.startswith("beichen.behavior.")) == sorted(
        (DATA_CHART_PACKAGE_ID, MULTIMEDIA_PACKAGE_ID, NOTE_TOOLS_GROUP, WORKBENCH_CONTROL_GROUP)
    )
    assert [p.parent_package_id for p in BECHEN_CAPABILITY_PACKAGES
            if p.package_id == EXTERNAL_CLI_PACKAGE_ID] == ["beichen.behavior.creation"]
    for package in BECHEN_CAPABILITY_PACKAGES:
        children = [
            item for item in BECHEN_CAPABILITY_PACKAGES
            if item.parent_package_id == package.package_id
        ]
        assert len(children) <= 8
    assert len(D0_CAPABILITY_IDS) == 6
    assert "beichen.sequence.read_guide" in D0_CAPABILITY_IDS
    assert {
        capability_id for capability_id in D0_CAPABILITY_IDS
        if capability_id.startswith("beichen.yichen.")
    } == {"beichen.yichen.current_capabilities"}

    protocol_source = CapabilityDefinition(
        capability_id="beichen.sequence.run_protocol",
        llm_name="beichen_sequence_run_protocol",
        description="Run one ability protocol.",
        foundational=True,
        side_effect=CapabilitySideEffect.READ,
        timeout_seconds=195.0,
    )
    protocol = metadata_for_capability(protocol_source)
    transformed_protocol = CapabilityDefinition.model_validate(
        {
            **protocol_source.model_dump(mode="python"),
            **protocol,
        }
    )
    assert protocol["exposure_mode"] == CapabilityExposureMode.COMPAT_ALIAS
    assert protocol["side_effect"] == CapabilitySideEffect.EXTERNAL
    assert protocol["access_profile"] == CapabilityAccessProfile.EFFECTFUL
    assert protocol["foundational"] is False
    assert transformed_protocol.timeout_seconds == 195.0

    get_task = metadata_for_capability(
        CapabilityDefinition(
            capability_id="beichen.yichen.get_task",
            llm_name="yichen_get_task",
            description="Retired task lookup.",
        )
    )
    assert get_task["exposure_mode"] == CapabilityExposureMode.DISABLED
    assert get_task["enabled"] is False
    assert get_task["llm_callable"] is False

    current = metadata_for_capability(
        CapabilityDefinition(
            capability_id="beichen.yichen.current_capabilities",
            llm_name="yichen_current_capabilities",
            description="Projected authorized registry.",
        )
    )
    assert current["exposure_mode"] == CapabilityExposureMode.DISCOVERABLE
    assert current["foundational"] is True

    governed = metadata_for_capability(
        CapabilityDefinition(
            capability_id="engineering.write_file",
            llm_name="engineering_write_file",
            description="Write a workspace file.",
            side_effect=CapabilitySideEffect.WRITE,
            canonical_action_ref="workspace.write",
        )
    )
    assert governed["canonical_action_ref"] == "workspace.write"

    row_restore = metadata_for_capability(
        CapabilityDefinition(
            capability_id="beichen.xingshi.restore_row",
            llm_name="xingshi_restore_row",
            description="Restore one authoritative Xingshi row.",
            access_profile=CapabilityAccessProfile.REPAIR_ONLY,
            side_effect=CapabilitySideEffect.ADMINISTRATIVE,
            canonical_action_ref="system.maintenance",
        )
    )
    assert row_restore["package_id"] == "beichen.behavior.memory.maintenance"
    assert row_restore["access_profile"] == CapabilityAccessProfile.REPAIR_ONLY
    assert row_restore["canonical_action_ref"] == "system.maintenance"

    basic_store_recover = metadata_for_capability(
        CapabilityDefinition(
            capability_id="beichen.xingshi.basic_store_recover",
            llm_name="xingshi_basic_store_recover",
            description="Recover the formal basic store.",
            access_profile=CapabilityAccessProfile.REPAIR_ONLY,
            side_effect=CapabilitySideEffect.ADMINISTRATIVE,
            canonical_action_ref="system.maintenance",
        )
    )
    assert (
        basic_store_recover["package_id"]
        == "beichen.behavior.memory.maintenance"
    )
    assert basic_store_recover["access_profile"] == CapabilityAccessProfile.REPAIR_ONLY


def test_registry_maps_internal_ids_and_filters_work_mode(tmp_path) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    persona.set_capability_enabled(
        1,
        "tool",
        "project.echo",
        False,
    )
    registry = CapabilityRegistry(
        providers=(
            FoundationCapabilityProvider(persona),
            StaticCapabilityProvider(
                "test",
                (registration("project.echo", "project_echo"),),
            ),
        ),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    try:
        mode = persona.resolve_work_mode("scope")
        snapshot = registry.snapshot(mode, ControlMode.PROJECT)
        ids = {
            definition.capability_id
            for definition in snapshot.capabilities
        }
        assert "project.echo" not in ids
        assert {
            "beichen.switch_work_mode",
            "beichen.list_capabilities",
            "beichen.describe_capability",
        } <= ids
        assert registry.resolve(
            snapshot,
            "beichen_switch_work_mode",
        ).definition.capability_id == "beichen.switch_work_mode"
    finally:
        registry.stop()


def test_system_override_can_disable_foundational_capability(
    tmp_path,
) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(FoundationCapabilityProvider(persona),),
        persona_store=persona,
        config=CapabilitiesConfig(
            overrides={
                "beichen.list_capabilities": CapabilityOverride(
                    enabled=False
                )
            }
        ),
    )
    registry.start()
    try:
        snapshot = registry.snapshot(
            persona.resolve_work_mode("scope"),
            ControlMode.PROJECT,
        )
        assert "beichen.list_capabilities" not in {
            item.capability_id for item in snapshot.capabilities
        }
    finally:
        registry.stop()


def test_failed_reload_preserves_previous_generation(tmp_path) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    provider = MutableProvider()
    registry = CapabilityRegistry(
        providers=(provider,),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    try:
        mode = persona.resolve_work_mode("scope")
        before = registry.snapshot(mode, ControlMode.PROJECT)
        provider.invalid = True
        with pytest.raises(HubRuntimeError) as captured:
            registry.reload()
        assert captured.value.code == HUB_CAPABILITY_REGISTRY_INVALID
        after = registry.snapshot(mode, ControlMode.PROJECT)
        assert after.generation == before.generation
        assert after.catalog_hash == before.catalog_hash
        assert registry.health()["status"] == "degraded"
    finally:
        registry.stop()


def test_old_generation_is_retained_then_expires(tmp_path) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(
            StaticCapabilityProvider(
                "test",
                (registration("project.echo", "project_echo"),),
            ),
        ),
        persona_store=persona,
        config=CapabilitiesConfig(generation_history_limit=2),
    )
    registry.start()
    try:
        mode = persona.resolve_work_mode("scope")
        first = registry.snapshot(mode, ControlMode.PROJECT)
        registry.reload()
        registry.resolve(first, "project_echo")
        registry.reload()
        with pytest.raises(HubRuntimeError) as captured:
            registry.resolve(first, "project_echo")
        assert captured.value.code == HUB_CAPABILITY_CATALOG_STALE
        assert captured.value.details["failure"]["stage"] == "catalog"
        assert captured.value.details["failure"]["reason"] == "catalog_generation_unavailable"
    finally:
        registry.stop()
