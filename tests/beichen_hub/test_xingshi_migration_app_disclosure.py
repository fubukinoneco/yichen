"""Original disclosure owners and synthetic authority contract; no native/PG/provider."""
from __future__ import annotations

from pathlib import Path
from dataclasses import replace

import pytest

from core.beichen_hub import ToolCallItem, ToolExecutionStatus
from core.beichen_hub.contracts import (
    CapabilityDefinition, CapabilityExposureMode, ControlMode, PromptModuleId,
    ToolExecutionRequest, canonical_json_hash, new_run_id, new_tool_call_id, utc_now,
)
from core.beichen_hub.errors import (
    HUB_CAPABILITY_CATALOG_MISMATCH, HUB_CAPABILITY_IDEMPOTENCY_CONFLICT,
    HUB_CAPABILITY_UNKNOWN, HubRuntimeError,
)
from core.beichen_hub.xingshi_migration.request import (
    HOST_SCOPE_METADATA, build_migration_request_event, trusted_migration_request,
)

from .migration_disclosure_factories import make_owners
from .runtime_factories import message_event


ARGUMENTS = {
    "xingshi_migration_sources": {},
    "xingshi_migration_read": {"material_id": "1" * 64, "offset": 0, "maximum_bytes": 64},
    "xingshi_migration_capture": {"source_id": "1" * 64, "expected_revision": 1},
    "xingshi_migration_material": {
        "logical_name": "pure-synthetic-note", "media_type": "text/plain", "revision": "synthetic-v1",
        "content": "synthetic passive material", "expected_revision": 1,
    },
    "xingshi_migration_guide": {"text": "synthetic passive guide", "expected_revision": 1},
    "xingshi_migration_seal": {"expected_revision": 1},
    "xingshi_migration_status": {},
}


@pytest.fixture
def owners_factory(tmp_path, monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[1] / "fixtures"))
    from xingshi_migration_app_processor import MigrationProcessor

    created = []

    def create(**kwargs):
        owners = make_owners(tmp_path / str(len(created)), MigrationProcessor, **kwargs)
        created.append(owners)
        return owners

    try:
        yield create
    finally:
        for runtime, _processor, _run in reversed(created):
            runtime.executor.stop()
            runtime.registry.stop()
            runtime.state.stop()


@pytest.fixture
def owners(owners_factory):
    return owners_factory()


def _describe(owners, name):
    runtime, processor, run = owners
    frozen = processor._freeze(run)
    assert name not in {item.name for item in frozen.capability_catalog.tools}
    result = processor._execute_frozen(run, frozen, "beichen_describe_capability", {"name": name})
    receipts = runtime.state.capability_disclosures.list_eligible_definition_receipts(
        run_id=run.run_state.run_id, logical_work_thread=run.logical_work_thread,
        work_mode_id=frozen.work_mode.definition.mode_id, control_mode=frozen.control_mode,
        catalog_generation=frozen.capability_catalog.generation, catalog_hash=frozen.capability_catalog.catalog_hash,
    )
    matching = [item for item in receipts if item.llm_name == name]
    assert len(matching) == 1
    receipt = matching[0]
    assert receipt.origin_invocation_id == frozen.invocation_id
    assert receipt.definition_hash == CapabilityDefinition.model_validate(result["definition"]).definition_hash
    return frozen, receipt


def _receipts(owners, frozen):
    runtime, _processor, run = owners
    return runtime.state.capability_disclosures.list_eligible_definition_receipts(
        run_id=run.run_state.run_id, logical_work_thread=run.logical_work_thread,
        work_mode_id=frozen.work_mode.definition.mode_id, control_mode=frozen.control_mode,
        catalog_generation=frozen.capability_catalog.generation, catalog_hash=frozen.capability_catalog.catalog_hash,
    )


def _denied_description(owners, frozen, name, *, context=None):
    runtime, processor, run = owners
    return runtime.executor.execute_ordered(
        [ToolCallItem(tool_name="beichen_describe_capability", arguments={"name": name}, provider_call_id="pure-denied-description")],
        catalog=frozen.capability_catalog,
        context=context or processor._execution_context(run, frozen, "beichen_describe_capability"),
    ).results[0]


def _task_navigation(frozen):
    return "\n".join(item.rendered_content for item in frozen.modules if item.module_id == PromptModuleId.TOOL_NAVIGATION)


@pytest.mark.parametrize("name", tuple(ARGUMENTS))
def test_all_original_migration_tools_use_describe_then_next_invocation(owners_factory, name):
    owners = owners_factory(kind="export")
    runtime, processor, run = owners
    description, receipt = _describe(owners, name)
    invocation = processor._freeze(run)
    assert invocation.invocation_id != description.invocation_id
    assert name in {item.name for item in invocation.capability_catalog.tools}
    grant = runtime.state.capability_disclosures.lookup_invocation_grant(invocation_id=invocation.invocation_id, llm_name=name)
    assert grant is not None
    assert grant.definition_receipt_id == receipt.receipt_id
    assert grant.definition_hash == receipt.definition_hash
    assert grant.invocation_id != receipt.origin_invocation_id
    assert grant.run_id == run.run_state.run_id
    assert (grant.logical_work_thread_id, grant.logical_work_thread_generation) == (
        run.logical_work_thread.thread_id, run.logical_work_thread.generation,
    )
    assert (grant.catalog_generation, grant.catalog_hash) == (
        invocation.capability_catalog.generation, invocation.capability_catalog.catalog_hash,
    )
    assert grant.control_mode == ControlMode.WORKSPACE
    assert grant.work_mode_id == invocation.work_mode.definition.mode_id
    assert (grant.provider_id, grant.model_id, grant.model_generation, grant.configuration_revision) == (
        "synthetic_no_provider", "deterministic_fixture", 1, 1,
    )
    assert CapabilityDefinition.model_validate(
        next(item for item in invocation.capability_catalog.capabilities if item.llm_name == name)
    ).exposure_mode == CapabilityExposureMode.CONTEXTUAL
    runtime.native.current = False
    result = runtime.executor.execute_ordered([ToolCallItem(tool_name=name, arguments=ARGUMENTS[name], provider_call_id="pure-parser-call")],
        catalog=invocation.capability_catalog, context=processor._execution_context(run, invocation, name)).results[0]
    assert result.status == ToolExecutionStatus.DENIED
    assert result.error_code == "xingshi.migration.run_unbound", "The original native guard still requalifies every execution"


def test_same_invocation_definition_still_denied_by_original_execution_owner(owners):
    runtime, processor, run = owners
    name = "xingshi_migration_sources"
    description, receipt = _describe(owners, name)
    same_invocation = runtime.prompt_manager.freeze(
        root_event=run.root_event, trigger_event=run.root_event, run_id=run.run_state.run_id,
        invocation_id=description.invocation_id, logical_work_thread=run.logical_work_thread,
        model_binding=description.model_binding, runtime_generation=run.generation,
    )
    assert name not in {item.name for item in same_invocation.capability_catalog.tools}
    grant = runtime.state.capability_disclosures.issue_invocation_grant(
        receipt_id=receipt.receipt_id, invocation_id=description.invocation_id,
        provider_id="synthetic_no_provider", model_id="deterministic_fixture", model_generation=1, configuration_revision=1,
    )
    context = processor._execution_context(run, description, name)
    request = ToolExecutionRequest(
        run_id=run.run_state.run_id, invocation_id=description.invocation_id,
        tool_call_id=new_tool_call_id(), provider_call_id="pure-negative-parser-call", item_index=0,
        capability_id=grant.capability_id, llm_name=name, arguments={}, arguments_hash=canonical_json_hash({}),
        catalog_generation=grant.catalog_generation, catalog_hash=grant.catalog_hash, runtime_generation=1,
    )
    with pytest.raises(HubRuntimeError) as denied:
        runtime.state.tool_executions.reserve_granted(
            request, binding=context.execution_caller_binding(), grant=grant, admitted_at=utc_now(),
        )
    assert denied.value.code == HUB_CAPABILITY_IDEMPOTENCY_CONFLICT


@pytest.mark.parametrize("kind, names", (
    ("export", {"sources", "read", "capture", "material", "guide", "seal", "status"}),
))
def test_first_freeze_lists_only_native_qualified_names_and_issues_no_receipt(owners_factory, kind, names):
    owners = owners_factory(kind=kind)
    _runtime, processor, run = owners
    frozen = processor._freeze(run)
    navigation = _task_navigation(frozen)
    assert not _receipts(owners, frozen)
    for name in ARGUMENTS:
        assert (name in navigation) == (name.removeprefix("xingshi_migration_") in names)
    assert not any(item.name in ARGUMENTS for item in frozen.capability_catalog.tools)


@pytest.mark.parametrize("case", ("no_owner", "ordinary_message", "forged_operation", "foreign_run"))
def test_routing_shape_or_message_cannot_supply_disclosure_authority(owners_factory, case):
    owners = owners_factory(disclosure_enabled=case != "no_owner")
    runtime, processor, run = owners
    if case == "ordinary_message":
        run.root_event = message_event("ordinary-not-migration", control_mode=ControlMode.WORKSPACE)
    elif case == "forged_operation":
        forged_request = runtime.native.request_value.model_copy(update={"operation_id": "d" * 64, "request_id": "e" * 32})
        event = build_migration_request_event(forged_request)
        run.root_event = event.model_copy(update={"source": event.source.model_copy(update={"metadata": {
            **event.source.metadata, HOST_SCOPE_METADATA: runtime.native.scope,
        }})})
        assert trusted_migration_request(run.root_event) is not None, "Canonical shape is not native authority"
    elif case == "foreign_run":
        run.run_state.run_id = new_run_id()
    calls_before = len(runtime.native.calls)
    frozen = processor._freeze(run)
    assert "Task-scoped definitions" not in _task_navigation(frozen)
    assert not _receipts(owners, frozen)
    result = _denied_description(owners, frozen, "xingshi_migration_sources")
    assert result.error_code == HUB_CAPABILITY_UNKNOWN
    assert not _receipts(owners, frozen)
    assert not any(item.name in ARGUMENTS for item in processor._freeze(run).capability_catalog.tools)
    if case != "forged_operation":
        assert len(runtime.native.calls) == calls_before


@pytest.mark.parametrize("failure", ("expiry", "scope_changed", "revoked", "timeout"))
def test_old_receipt_does_not_survive_failed_current_native_qualification(owners, failure):
    runtime, processor, run = owners
    _description, _receipt = _describe(owners, "xingshi_migration_sources")
    if failure == "timeout":
        runtime.native.timeout = True
    elif failure == "revoked":
        runtime.native.current = False
    else:
        runtime.native.failure_code = f"xingshi.migration.{'operation_expired' if failure == 'expiry' else 'scope_changed'}"
    frozen = processor._freeze(run)
    assert not any(item.name in ARGUMENTS for item in frozen.capability_catalog.tools)
    assert "Task-scoped definitions" not in _task_navigation(frozen)
    assert _denied_description(owners, frozen, "xingshi_migration_sources").error_code == HUB_CAPABILITY_UNKNOWN


@pytest.mark.parametrize("kind, forbidden", (
    ("export", "prepare_memory"),
))
def test_native_operation_kind_restricts_both_description_and_promotion(owners_factory, kind, forbidden):
    owners = owners_factory(kind=kind)
    _runtime, processor, run = owners
    frozen = processor._freeze(run)
    name = f"xingshi_migration_{forbidden}"
    assert name not in _task_navigation(frozen)
    assert _denied_description(owners, frozen, name).error_code == HUB_CAPABILITY_UNKNOWN
    assert not _receipts(owners, frozen)


def test_phase_shrink_removes_write_definitions_and_old_provider_grant_cannot_execute(owners):
    runtime, processor, run = owners
    _description, _receipt = _describe(owners, "xingshi_migration_capture")
    active = processor._freeze(run)
    assert "xingshi_migration_capture" in {item.name for item in active.capability_catalog.tools}
    runtime.native.phase = "exported"
    next_invocation = processor._freeze(run)
    assert "xingshi_migration_capture" not in {item.name for item in next_invocation.capability_catalog.tools}
    assert "xingshi_migration_capture" not in _task_navigation(next_invocation)
    assert "xingshi_migration_sources" in _task_navigation(next_invocation)
    assert "xingshi_migration_status" in _task_navigation(next_invocation)
    assert _denied_description(owners, next_invocation, "xingshi_migration_capture").error_code == HUB_CAPABILITY_UNKNOWN
    result = runtime.executor.execute_ordered(
        [ToolCallItem(tool_name="xingshi_migration_capture", arguments=ARGUMENTS["xingshi_migration_capture"], provider_call_id="pure-phase-shrink")],
        catalog=active.capability_catalog, context=processor._execution_context(run, active, "xingshi_migration_capture"),
    ).results[0]
    assert result.error_code == "xingshi.migration.run_unbound"


@pytest.mark.parametrize("phase", ("registered", "failed", "uncertain"))
def test_non_drafting_invalid_states_keep_only_original_status_contract(owners, phase):
    runtime, processor, run = owners
    runtime.native.phase = phase
    frozen = processor._freeze(run)
    navigation = _task_navigation(frozen)
    assert "xingshi_migration_status" in navigation
    assert "xingshi_migration_sources" not in navigation
    assert "xingshi_migration_material" not in navigation
    assert _denied_description(owners, frozen, "xingshi_migration_sources").error_code == HUB_CAPABILITY_UNKNOWN


def test_foundation_context_mismatch_does_not_call_disclosure_owner(owners):
    runtime, processor, run = owners
    frozen = processor._freeze(run)
    context = processor._execution_context(run, frozen, "beichen_describe_capability")
    calls_before = len(runtime.native.calls)
    mismatched = replace(context, event_id="evt_foreign")
    result = _denied_description(owners, frozen, "xingshi_migration_sources", context=mismatched)
    assert result.error_code == HUB_CAPABILITY_UNKNOWN
    assert len(runtime.native.calls) == calls_before
    assert not _receipts(owners, frozen)


@pytest.mark.parametrize("drift", ("model_generation", "model_configuration_revision"))
def test_contextual_grant_keeps_original_model_binding_checks(owners, drift):
    runtime, processor, run = owners
    _describe(owners, "xingshi_migration_sources")
    frozen = processor._freeze(run)
    context = processor._execution_context(run, frozen, "xingshi_migration_sources")
    result = runtime.executor.execute_ordered(
        [ToolCallItem(tool_name="xingshi_migration_sources", arguments={}, provider_call_id="pure-model-drift")],
        catalog=frozen.capability_catalog, context=replace(context, **{drift: 2}),
    ).results[0]
    assert result.error_code == HUB_CAPABILITY_CATALOG_MISMATCH
