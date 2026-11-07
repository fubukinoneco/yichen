from types import SimpleNamespace

import pytest

from core.beichen_hub.agent.runner import _governance_caller_binding
from core.beichen_hub.authz import (
    BeichenAuthorizationCapabilityPolicy,
)
from core.beichen_hub.capabilities import GovernanceCallerBinding
from core.beichen_hub.contracts import (
    CapabilityDefinition,
    CapabilityExposureMode,
    CapabilityPolicyOutcome,
    ToolExecutionRequest,
    canonical_json_hash,
    new_invocation_id,
    new_run_id,
    new_tool_call_id,
)
from core.beichen_hub.xingshi_graph import NotebookV3CapabilityProvider
from core.beichen_hub.xingshi_graph.notebook_v3 import SQLiteNotebookV3Repository
from core.beichen_hub.governance import CORE_ADMIN_GROUP_ID, HardPermission

from .runtime_factories import message_event
from .test_schedule_authority import self_event


def _context(role: str | None = None):
    metadata = {}
    if role is not None:
        # This is deliberately raw legacy input.  It must not control
        # Beichen's own tools or protocol catalog.
        metadata["authorization"] = {"role": role}
    return SimpleNamespace(
        source=SimpleNamespace(
            metadata=metadata
        )
    )


def _definition(capability_id: str) -> CapabilityDefinition:
    return CapabilityDefinition(
        capability_id=capability_id,
        llm_name=capability_id.replace(".", "_"),
        description=capability_id,
    )


def _governed_context(role: str, *, revision: int):
    context = _context(role)
    context.governance_caller_binding = GovernanceCallerBinding(
        run_id="run_governance_test",
        principal_id="PID_01TEST",
        permission_group_id="PGR_01TEST",
        governance_revision=revision,
    )
    return context


def _request(capability_id: str, arguments: dict | None = None) -> ToolExecutionRequest:
    args = arguments or {}
    return ToolExecutionRequest(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        tool_call_id=new_tool_call_id(),
        item_index=0,
        capability_id=capability_id,
        llm_name=capability_id.replace(".", "_"),
        arguments=args,
        arguments_hash=canonical_json_hash(args),
        catalog_generation=1,
        catalog_hash=canonical_json_hash({"test": "catalog"}),
    )


def test_personality_updates_always_use_the_fixed_governance_workflow() -> None:
    policy = BeichenAuthorizationCapabilityPolicy()

    decision = policy.evaluate(
        _request("beichen.personality.update"),
        _definition("beichen.personality.update"),
        _context("secondary_admin"),
    )

    assert decision.outcome == CapabilityPolicyOutcome.DENY
    assert decision.code == "beichen_personality_governance_required"
    assert decision.confirmation_subject is None


def test_core_admin_cannot_bypass_personality_proposal_governance() -> None:
    policy = BeichenAuthorizationCapabilityPolicy()

    decision = policy.evaluate(
        _request("beichen.personality.update"),
        _definition("beichen.personality.update"),
        _context("core_admin"),
    )

    assert decision.outcome == CapabilityPolicyOutcome.DENY
    assert decision.code == "beichen_personality_governance_required"


def test_legacy_authorization_metadata_is_ignored_by_ordinary_capabilities() -> None:
    policy = BeichenAuthorizationCapabilityPolicy()
    for role in (None, "core_admin", "secondary_admin", "user", "restricted_user", "denied", "unknown"):
        decision = policy.evaluate(
            _request("engineering.fs.read_file"),
            _definition("engineering.fs.read_file"),
            _context(role),
        )
        assert decision.outcome == CapabilityPolicyOutcome.ALLOW


@pytest.mark.parametrize(
    "role",
    ["core_admin", "secondary_admin", "user", "restricted_user", "denied"],
)
def test_speaker_role_does_not_gate_ordinary_tools_or_protocols(
    role: str,
) -> None:
    policy = BeichenAuthorizationCapabilityPolicy()
    ordinary = policy.evaluate(
        _request("engineering.fs.read_file"),
        _definition("engineering.fs.read_file"),
        _context(role),
    )
    protocol = policy.evaluate(
        _request(
            "beichen.sequence.run_protocol",
            {"protocol_id": "admin.only"},
        ),
        _definition("beichen.sequence.run_protocol"),
        _context(role),
    )

    assert ordinary.outcome == CapabilityPolicyOutcome.ALLOW
    assert protocol.outcome == CapabilityPolicyOutcome.ALLOW


def test_hard_effect_reauthorizes_frozen_binding_and_rejects_stale_revision() -> None:
    observed = []

    def authorize(binding, permission):
        observed.append((binding, permission))
        return SimpleNamespace(
            allowed=binding.governance_revision == 7,
            code="stale_governance_binding",
            reason="The frozen governance binding is stale.",
        )

    policy = BeichenAuthorizationCapabilityPolicy(effect_authorizer=authorize)
    definition = CapabilityDefinition(
        capability_id="engineering.fs.write_text",
        llm_name="engineering_fs_write_text",
        description="write",
        canonical_action_ref=HardPermission.WORKSPACE_WRITE.value,
    )
    stale = policy.evaluate(
        _request(definition.capability_id),
        definition,
        _governed_context("core_admin", revision=6),
    )
    fresh = policy.evaluate(
        _request(definition.capability_id),
        definition,
        _governed_context("denied", revision=7),
    )

    assert stale.outcome == CapabilityPolicyOutcome.DENY
    assert stale.code == "stale_governance_binding"
    assert fresh.outcome == CapabilityPolicyOutcome.ALLOW
    assert [item[1] for item in observed] == [
        HardPermission.WORKSPACE_WRITE,
        HardPermission.WORKSPACE_WRITE,
    ]


def test_core_plan_request_uses_current_person_authority_not_beichen_switch() -> None:
    person_calls = []
    beichen_calls = []
    policy = BeichenAuthorizationCapabilityPolicy(
        effect_authorizer=lambda binding, permission: person_calls.append(
            (binding, permission)
        )
        or True,
        beichen_effect_authorizer=lambda permission: beichen_calls.append(
            permission
        )
        or True,
    )
    definition = CapabilityDefinition(
        capability_id="beichen.schedule.create",
        llm_name="beichen_schedule_create",
        description="create a free plan",
        canonical_action_ref=HardPermission.AUTOMATION_MANAGE.value,
    )

    event = message_event("plan:core-request")
    context = _governed_context("user", revision=9)
    context.governance_caller_binding = GovernanceCallerBinding(
        run_id="run_governance_test", principal_id="PID_01TEST",
        permission_group_id=CORE_ADMIN_GROUP_ID, governance_revision=9,
    )
    context.run_id = context.governance_caller_binding.run_id
    context.root_event = event
    context.event_id, context.source, context.actor, context.session = (
        event.event_id, event.source, event.actor, event.session,
    )
    decision = policy.evaluate(
        _request(definition.capability_id),
        definition,
        context,
    )

    assert decision.outcome == CapabilityPolicyOutcome.ALLOW
    assert person_calls == [(context.governance_caller_binding, HardPermission.AUTOMATION_MANAGE)]
    assert beichen_calls == []


def test_trusted_free_plan_run_reauthorizes_beichen_for_later_hard_effects() -> None:
    context = _context("secondary_admin")
    event = self_event()
    context.root_event = event
    context.event_id, context.source, context.actor, context.session = (
        event.event_id, event.source, event.actor, event.session,
    )
    observed = []
    policy = BeichenAuthorizationCapabilityPolicy(
        beichen_effect_authorizer=lambda permission: observed.append(permission)
        or True
    )
    definition = CapabilityDefinition(
        capability_id="engineering.fs.write_text",
        llm_name="engineering_fs_write_text",
        description="write",
        canonical_action_ref=HardPermission.WORKSPACE_WRITE.value,
    )

    decision = policy.evaluate(
        _request(definition.capability_id),
        definition,
        context,
    )

    assert decision.outcome == CapabilityPolicyOutcome.ALLOW
    assert observed == [HardPermission.WORKSPACE_WRITE]


def test_trusted_free_plan_run_is_beichen_not_the_old_speaker_for_ordinary_tools() -> None:
    context = _context("restricted_user")
    event = self_event()
    context.root_event = event
    context.event_id, context.source, context.actor, context.session = (
        event.event_id, event.source, event.actor, event.session,
    )
    definition = CapabilityDefinition(
        capability_id="engineering.fs.read_file",
        llm_name="engineering_fs_read_file",
        description="read",
    )

    decision = BeichenAuthorizationCapabilityPolicy().evaluate(
        _request(definition.capability_id),
        definition,
        context,
    )

    assert decision.outcome == CapabilityPolicyOutcome.ALLOW


def test_ordinary_read_has_no_new_governance_gate() -> None:
    calls = []
    policy = BeichenAuthorizationCapabilityPolicy(
        effect_authorizer=lambda binding, permission: calls.append(
            (binding, permission)
        )
    )

    decision = policy.evaluate(
        _request("beichen.health.check"),
        _definition("beichen.health.check"),
        _governed_context("core_admin", revision=3),
    )

    assert decision.outcome == CapabilityPolicyOutcome.ALLOW
    assert calls == []


def test_ordinary_action_ref_is_limited_to_the_fixed_hard_permissions() -> None:
    with pytest.raises(ValueError, match="hard-effect action"):
        CapabilityDefinition(
            capability_id="test.unknown_effect",
            llm_name="test_unknown_effect",
            description="unknown",
            canonical_action_ref="vendor.unreviewed_effect",
        )

    alias = CapabilityDefinition(
        capability_id="test.compat_alias",
        llm_name="test_compat_alias",
        description="compat",
        exposure_mode=CapabilityExposureMode.COMPAT_ALIAS,
        canonical_action_ref="vendor.legacy_capability",
    )
    assert alias.canonical_action_ref == "vendor.legacy_capability"


def test_wired_hard_effect_fails_closed_without_governance_binding() -> None:
    policy = BeichenAuthorizationCapabilityPolicy(
        effect_authorizer=lambda binding, permission: True
    )
    definition = CapabilityDefinition(
        capability_id="engineering.fs.write_text",
        llm_name="engineering_fs_write_text",
        description="write",
        canonical_action_ref=HardPermission.WORKSPACE_WRITE.value,
    )

    decision = policy.evaluate(
        _request(definition.capability_id),
        definition,
        _context("core_admin"),
    )

    assert decision.outcome == CapabilityPolicyOutcome.DENY
    assert decision.code == "beichen_governance_authorization_unavailable"


def test_hard_effect_never_falls_back_when_governance_is_not_composed() -> None:
    definition = CapabilityDefinition(
        capability_id="engineering.fs.write_text",
        llm_name="engineering_fs_write_text",
        description="write",
        canonical_action_ref=HardPermission.WORKSPACE_WRITE.value,
    )

    decision = BeichenAuthorizationCapabilityPolicy().evaluate(
        _request(definition.capability_id),
        definition,
        _governed_context("core_admin", revision=1),
    )

    assert decision.outcome == CapabilityPolicyOutcome.DENY
    assert decision.code == "beichen_governance_authorization_unavailable"


def test_governance_binding_comes_only_from_resolved_model_information() -> None:
    identity = SimpleNamespace(
        status=SimpleNamespace(value="resolved"),
        canonical_subject_id="PID_M2_CANONICAL",
        permission_group_id="PGR_M4_GROUP",
        canonical_display_name="display name must not become authority",
    )
    governance = SimpleNamespace(
        status=SimpleNamespace(value="resolved"),
        governance_revision=11,
    )
    context = SimpleNamespace(
        run_state=SimpleNamespace(run_id="run_binding_test"),
        model_visible_information=SimpleNamespace(
            identity=identity,
            governance=governance,
        )
    )

    binding = _governance_caller_binding(context)

    assert binding == GovernanceCallerBinding(
        run_id="run_binding_test",
        principal_id="PID_M2_CANONICAL",
        permission_group_id="PGR_M4_GROUP",
        governance_revision=11,
    )
    identity.status = SimpleNamespace(value="unresolved")
    assert _governance_caller_binding(context) is None


def test_notebook_v3_tools_are_beichen_self_management_not_speaker_permissions(
    tmp_path,
) -> None:
    repository = SQLiteNotebookV3Repository(tmp_path / "notebook.sqlite3")
    repository.start()
    try:
        definitions = {
            item.definition.capability_id: item.definition
            for item in NotebookV3CapabilityProvider(repository).load()
        }
        assert set(definitions) == {
            f"xsy.notebook.{operation}"
            for operation in (
                "ledger_write",
                "ledger_query",
                "ledger_clear",
                "active_note_read",
                "active_note_set",
                "active_note_clear",
                "active_note_history",
            )
        }
        policy = BeichenAuthorizationCapabilityPolicy()

        for capability_id, definition in definitions.items():
            request = _request(capability_id)
            assert (
                policy.evaluate(
                    request,
                    definition,
                    _context("core_admin"),
                ).outcome
                == CapabilityPolicyOutcome.ALLOW
            )
            assert (
                policy.evaluate(
                    request,
                    definition,
                    _context("secondary_admin"),
                ).outcome
                == CapabilityPolicyOutcome.ALLOW
            )
            assert (
                policy.evaluate(
                    request,
                    definition,
                    _context("user"),
                ).outcome
                == CapabilityPolicyOutcome.ALLOW
            )
            assert (
                policy.evaluate(
                    request,
                    definition,
                    _context("restricted_user"),
                ).outcome
                == CapabilityPolicyOutcome.ALLOW
            )
            assert (
                policy.evaluate(
                    request,
                    definition,
                    _context("denied"),
                ).outcome
                == CapabilityPolicyOutcome.ALLOW
            )
    finally:
        repository.stop()
