"""New lifecycle writes reuse the original current M4 and disclosure boundary."""
from dataclasses import replace

import pytest

from core.beichen_hub import (
    CapabilityRegistration, FoundationCapabilityProvider, JsonPersonaStateStore,
    LogicalWorkThreadRef, RuntimeStateConfig, RuntimeStateService, ToolCallItem,
    ToolExecutionStatus,
)
from core.beichen_hub.authz import BeichenAuthorizationCapabilityPolicy
from core.beichen_hub.capabilities.provider import GovernanceCallerBinding
from core.beichen_hub.capabilities.tool_package_provider import tool_package_registrations
from core.beichen_hub.contracts import CapabilitySideEffect
from core.beichen_hub.information_control import HostCurrentEffectAuthorizer

from .test_capability_executor import FunctionHandler, setup_executor
from .test_sequence_workspace_write_authorization import _CurrentGovernanceBridge, _disclosed_invocation


def _definitions(root):
    foundation = FoundationCapabilityProvider(JsonPersonaStateStore(root / "persona.json"),
        ability_protocol_author=object())
    return {item.definition.capability_id: item.definition
            for item in (*foundation.load(), *tool_package_registrations(object()))}


@pytest.mark.parametrize("identifier,arguments", [
    ("beichen.sequence.unregister_protocol", {"protocol_id": "synthetic.accepted", "expected_revision": 1}),
    ("beichen.tools.prepare_package", {"candidate_id": "tool_synthetic"}),
])
@pytest.mark.parametrize("adapter", ["native_frontend", "napcat"])
def test_new_lifecycle_writes_recheck_current_workspace_permission_after_d3(tmp_path, identifier, arguments, adapter):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
    state.start()
    definition = _definitions(tmp_path)[identifier]
    assert definition.side_effect == CapabilitySideEffect.WRITE and definition.canonical_action_ref == "workspace.write"
    bridge, handler = _CurrentGovernanceBridge(), FunctionHandler(lambda arguments, context: {"contract": True})
    registry, executor, _, catalog, context = setup_executor(tmp_path,
        [CapabilityRegistration(definition=definition, handler=handler)],
        policy=BeichenAuthorizationCapabilityPolicy(effect_authorizer=HostCurrentEffectAuthorizer(bridge).authorize_tool),
        repository=state.tool_executions, automatic_tool_approval=lambda: True)
    context = replace(context, logical_work_thread=LogicalWorkThreadRef(), runtime_generation=1,
        model_configuration_revision=1,
        source=context.source.model_copy(update={"adapter": adapter, "metadata": {"role": "core_admin"}}),
        governance_caller_binding=GovernanceCallerBinding(run_id=context.run_id, principal_id="PID_SYNTHETIC_CALLER",
            permission_group_id="PGR_SYNTHETIC_FROZEN", governance_revision=7))
    try:
        for allowed, revision in ((False, 7), (True, 8), (False, 9)):
            bridge.allowed, bridge.revision = allowed, revision
            admitted = _disclosed_invocation(state, context, definition)
            result = executor.execute_ordered([ToolCallItem(tool_name=definition.llm_name,
                arguments=arguments, provider_call_id=f"synthetic-lifecycle:{revision}")],
                catalog=catalog, context=admitted).results[0]
            assert result.status == (ToolExecutionStatus.SUCCEEDED if allowed else ToolExecutionStatus.DENIED), result
            if not allowed:
                assert result.error_code == "beichen_governance_effect_denied"
        assert handler.calls == 1
        assert bridge.calls == [(context.run_id, False, 7), (context.run_id, True, 8), (context.run_id, False, 9)]
    finally:
        executor.stop()
        registry.stop()
        state.stop()


def test_protocol_inspection_keeps_its_read_only_action(tmp_path):
    definition = _definitions(tmp_path)["beichen.sequence.inspect_protocol"]
    assert definition.side_effect == CapabilitySideEffect.READ and definition.canonical_action_ref is None
    bridge, handler = _CurrentGovernanceBridge(), FunctionHandler(lambda arguments, context: {"execution_authorized": False})
    registry, executor, _, catalog, context = setup_executor(tmp_path,
        [CapabilityRegistration(definition=definition, handler=handler)],
        policy=BeichenAuthorizationCapabilityPolicy(effect_authorizer=HostCurrentEffectAuthorizer(bridge).authorize_tool))
    try:
        result = executor.execute_ordered([ToolCallItem(tool_name=definition.llm_name,
            arguments={"protocol_id": "synthetic.accepted", "version": "1"})],
            catalog=catalog, context=context).results[0]
        assert result.status == ToolExecutionStatus.SUCCEEDED and not result.output["execution_authorized"]
        assert handler.calls == 1 and bridge.calls == []
    finally:
        executor.stop()
        registry.stop()
