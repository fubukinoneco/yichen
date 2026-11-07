"""Canonical-action contracts, not native identity or installed-runtime evidence."""

from dataclasses import replace

import pytest

from core.beichen_hub import (
    CapabilityRegistration,
    FoundationCapabilityProvider,
    JsonPersonaStateStore,
    LogicalWorkThreadRef,
    RuntimeStateConfig,
    RuntimeStateService,
    ToolCallItem,
    ToolExecutionStatus,
)
from core.beichen_hub.authz import BeichenAuthorizationCapabilityPolicy
from core.beichen_hub.capabilities import GovernanceCallerBinding
from core.beichen_hub.capabilities.builtins import _DescribeCapabilityHandler
from core.beichen_hub.contracts import CapabilitySideEffect, new_invocation_id, utc_now
from core.beichen_hub.information_control import (
    BEICHEN_GOVERNANCE_AUTHORIZE_CURRENT_OPERATION,
    HostCurrentEffectAuthorizer,
)
from core.beichen_hub.sequence_protocol.package_capabilities import (
    SequencePackageCapabilityProvider,
)

from .test_capability_executor import FunctionHandler, setup_executor


WRITE_ACTIONS = (
    "beichen.sequence.create_protocol",
    "beichen.sequence.register_protocol",
    "beichen.sequence.create_package",
    "beichen.sequence.import_package",
    "beichen.sequence.wrap_package",
    "beichen.sequence.export_package",
)
READ_ACTIONS = (
    "beichen.sequence.validate_protocol",
    "beichen.sequence.inspect_package",
)


def _registrations(tmp_path):
    foundation = FoundationCapabilityProvider(
        JsonPersonaStateStore(tmp_path / "definitions-persona.json"),
        ability_protocol_author=object(),
    )
    return {
        registration.definition.capability_id: registration
        for registration in (
            *foundation.load(),
            *SequencePackageCapabilityProvider(None).load(),
        )
        if registration.definition.capability_id in {*WRITE_ACTIONS, *READ_ACTIONS}
    }


def _arguments(capability_id):
    action = capability_id.rsplit(".", 1)[1]
    if action in {"create_protocol", "create_package"}:
        return {"definition": {
            "protocol_id": "synthetic.action_contract",
            "protocol_name": "Synthetic action contract",
            "version": "1.0.0",
            "description": "No executable owner in this policy-only fixture.",
            "entry_node": "done",
            "nodes": [{"node_id": "done", "node_type": "output", "title": "Done"}],
        }}
    if action in {"register_protocol", "validate_protocol", "inspect_package"}:
        return {"candidate_id": "synthetic_candidate"}
    if action == "import_package":
        return {"attachment_id": "synthetic_attachment"}
    if action == "wrap_package":
        return {"kind": "tool", "ref_id": "synthetic.tool"}
    return {"kind": "candidate", "id": "synthetic_candidate"}


class _CurrentGovernanceBridge:
    def __init__(self):
        self.allowed = False
        self.revision = 7
        self.calls = []

    def request(self, run_id, operation, arguments):
        assert operation == BEICHEN_GOVERNANCE_AUTHORIZE_CURRENT_OPERATION
        assert arguments == {
            "person_id": "PID_SYNTHETIC_CALLER",
            "permission": "workspace.write",
        }
        self.calls.append((run_id, self.allowed, self.revision))
        return {
            "allowed": self.allowed,
            "person_id": arguments["person_id"],
            "permission": arguments["permission"],
            "permission_group_id": "PGR_SYNTHETIC_CURRENT",
            "group_revision": self.revision,
            "governance_revision": self.revision,
        }


def _disclosed_invocation(state, context, definition):
    disclosed = replace(context, invocation_id=new_invocation_id())
    _DescribeCapabilityHandler(
        disclosure_repository=state.capability_disclosures,
    ).execute({"name": definition.capability_id}, disclosed)
    receipts = state.capability_disclosures.list_eligible_definition_receipts(
        run_id=disclosed.run_id,
        logical_work_thread=disclosed.logical_work_thread,
        work_mode_id=disclosed.work_mode.definition.mode_id,
        control_mode=disclosed.control_mode,
        catalog_generation=disclosed.catalog_snapshot.generation,
        catalog_hash=disclosed.catalog_snapshot.catalog_hash,
    )
    receipt = next(item for item in receipts if item.target_id == definition.capability_id)
    # D2 describes a tool in one round; D3 admits its next provider round.
    invocation = replace(disclosed, invocation_id=new_invocation_id())
    grant = state.capability_disclosures.issue_invocation_grant(
        receipt_id=receipt.receipt_id,
        invocation_id=invocation.invocation_id,
        provider_id="synthetic_provider",
        model_id="synthetic_model",
        model_generation=1,
        configuration_revision=1,
    )
    return replace(
        invocation,
        invocation_grants={definition.llm_name: grant},
        provider_invocation_admitted_at=utc_now(),
    )


def test_sequence_owner_definitions_map_only_actual_writes(tmp_path):
    registrations = _registrations(tmp_path)
    assert set(registrations) == {*WRITE_ACTIONS, *READ_ACTIONS}
    for capability_id in WRITE_ACTIONS:
        definition = registrations[capability_id].definition
        assert definition.side_effect == CapabilitySideEffect.WRITE
        assert definition.canonical_action_ref == "workspace.write"
    for capability_id in READ_ACTIONS:
        definition = registrations[capability_id].definition
        assert definition.side_effect == CapabilitySideEffect.READ
        assert definition.canonical_action_ref is None


@pytest.mark.parametrize("capability_id", WRITE_ACTIONS)
@pytest.mark.parametrize("source_adapter", ["native_frontend", "napcat"])
def test_disclosed_write_rechecks_current_m4_not_channel_or_role(
    tmp_path, capability_id, source_adapter,
):
    state = RuntimeStateService(config=RuntimeStateConfig(
        data_directory=str(tmp_path / "runtime"),
    ))
    state.start()
    definition = _registrations(tmp_path)[capability_id].definition
    handler = FunctionHandler(lambda arguments, context: {"policy_contract": True})
    bridge = _CurrentGovernanceBridge()
    policy = BeichenAuthorizationCapabilityPolicy(
        effect_authorizer=HostCurrentEffectAuthorizer(bridge).authorize_tool,
    )
    registry, executor, _, catalog, context = setup_executor(
        tmp_path,
        [CapabilityRegistration(definition=definition, handler=handler)],
        policy=policy,
        repository=state.tool_executions,
        automatic_tool_approval=lambda: True,
    )
    context = replace(
        context,
        logical_work_thread=LogicalWorkThreadRef(),
        runtime_generation=1,
        model_configuration_revision=1,
        source=context.source.model_copy(update={
            "adapter": source_adapter,
            "metadata": {"authorization": {"role": "core_admin"}},
        }),
        governance_caller_binding=GovernanceCallerBinding(
            run_id=context.run_id,
            principal_id="PID_SYNTHETIC_CALLER",
            permission_group_id="PGR_SYNTHETIC_FROZEN",
            governance_revision=7,
        ),
    )
    try:
        # D3 and automatic confirmation do not substitute for current authority.
        for allowed, revision, status in (
            (False, 7, ToolExecutionStatus.DENIED),
            (True, 8, ToolExecutionStatus.SUCCEEDED),
            (False, 9, ToolExecutionStatus.DENIED),
        ):
            bridge.allowed, bridge.revision = allowed, revision
            invocation = _disclosed_invocation(state, context, definition)
            result = executor.execute_ordered(
                [ToolCallItem(
                    tool_name=definition.llm_name,
                    arguments=_arguments(capability_id),
                    provider_call_id=f"synthetic_call_{revision}",
                )],
                catalog=catalog,
                context=invocation,
            ).results[0]
            assert result.status == status, result
            if not allowed:
                assert result.error_code == "beichen_governance_effect_denied"
        assert handler.calls == 1
        assert bridge.calls == [(context.run_id, False, 7),
                                (context.run_id, True, 8),
                                (context.run_id, False, 9)]

        missing = _disclosed_invocation(
            state, replace(context, governance_caller_binding=None), definition,
        )
        bridge.allowed = True
        result = executor.execute_ordered(
            [ToolCallItem(tool_name=definition.llm_name,
                          arguments=_arguments(capability_id),
                          provider_call_id="synthetic_missing_identity")],
            catalog=catalog, context=missing,
        ).results[0]
        assert result.status == ToolExecutionStatus.DENIED
        assert result.error_code == "beichen_governance_authorization_unavailable"
        assert handler.calls == 1
        assert len(bridge.calls) == 3
    finally:
        executor.stop()
        registry.stop()
        state.stop()


@pytest.mark.parametrize("capability_id", READ_ACTIONS)
def test_sequence_reads_do_not_gain_a_workspace_write_gate(tmp_path, capability_id):
    definition = _registrations(tmp_path)[capability_id].definition
    handler = FunctionHandler(lambda arguments, context: {"policy_contract": True})
    bridge = _CurrentGovernanceBridge()
    registry, executor, _, catalog, context = setup_executor(
        tmp_path,
        [CapabilityRegistration(definition=definition, handler=handler)],
        policy=BeichenAuthorizationCapabilityPolicy(
            effect_authorizer=HostCurrentEffectAuthorizer(bridge).authorize_tool,
        ),
    )
    try:
        result = executor.execute_ordered(
            [ToolCallItem(tool_name=definition.llm_name,
                          arguments=_arguments(capability_id))],
            catalog=catalog, context=context,
        ).results[0]
        assert result.status == ToolExecutionStatus.SUCCEEDED, result
        assert handler.calls == 1
        assert bridge.calls == []
    finally:
        executor.stop()
        registry.stop()
