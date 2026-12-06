"""Freeze-only set optimization with synthetic authority, never a native pass."""
from __future__ import annotations

from types import SimpleNamespace

import pytest

from core.beichen_hub.capabilities.scoped_disclosure import contextual_definitions_allowed
from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
from core.beichen_hub.xingshi_migration.capabilities import MIGRATION_NATIVE_OPERATIONS
from core.beichen_hub.xingshi_migration.disclosure import MigrationScopedDisclosure

from .test_xingshi_migration_app_disclosure import owners, owners_factory, _describe, _task_navigation


def test_one_freeze_reads_one_synthetic_snapshot_for_seven_export_definitions(owners):
    runtime, processor, run = owners
    frozen = processor._freeze(run)
    assert len(runtime.native.authorize_requests) == 1
    assert runtime.native.operation_snapshots == 1
    body = runtime.native.authorize_requests[0]
    assert set(body) == {"operation_id", "requested_operations"}
    assert body["operation_id"] == runtime.native.request_value.operation_id
    assert len(body["requested_operations"]) == 7
    assert set(body["requested_operations"]) == set(MIGRATION_NATIVE_OPERATIONS.values())
    assert "xingshi_migration_sources" in _task_navigation(frozen)
    assert not any(tool.name.startswith("xingshi_migration_") for tool in frozen.capability_catalog.tools)
    processor._execute_frozen(run, frozen, "beichen_describe_capability", {"name":"xingshi_migration_sources"})
    assert len(runtime.native.authorize_requests) == 2
    assert runtime.native.operation_snapshots == 1, "Foundation still makes its original scalar check"
    assert runtime.native.authorize_requests[-1]["requested_operation"] == "xingshi.migration.source_catalog"


def test_later_freeze_uses_current_contracted_snapshot_not_previous_set(owners):
    runtime, processor, run = owners
    _describe(owners, "xingshi_migration_capture")
    active = processor._freeze(run)
    assert "xingshi_migration_capture" in {item.name for item in active.capability_catalog.tools}
    reads = runtime.native.operation_snapshots
    runtime.native.phase = "exported"
    contracted = processor._freeze(run)
    assert runtime.native.operation_snapshots == reads + 1
    assert "xingshi_migration_capture" not in _task_navigation(contracted)
    assert "xingshi_migration_capture" not in {item.name for item in contracted.capability_catalog.tools}
    runtime.native.phase = "unknown"
    assert "Task-scoped definitions" not in _task_navigation(processor._freeze(run))


@pytest.mark.parametrize("body", (
    {}, {"requested_operations":[]}, {"requested_operations":["xingshi.migration.status"] * 9},
    {"requested_operations":["xingshi.migration.status"] * 2}, {"requested_operations":[False]},
    {"requested_operations":["xingshi.migration.capture_chunk"]},
    {"requested_operation":"xingshi.migration.status","requested_operations":["xingshi.migration.status"]},
    {"requested_operations":["xingshi.migration.status"],"phase":"drafting"},
))
def test_internal_shape_rejects_empty_duplicate_unknown_overlimit_and_dual_requests(owners, body):
    runtime, _processor, run = owners
    with pytest.raises(SidecarHostGatewayError):
        runtime.bridge.request(str(run.run_state.run_id), "xingshi.migration.authorize", {
            "operation_id":runtime.native.request_value.operation_id, **body,
        })
    assert runtime.native.operation_snapshots == 0


@pytest.mark.parametrize("response", (
    {}, {"allowed_operations":True}, {"allowed_operations":["xingshi.migration.status"] * 2},
    {"allowed_operations":["xingshi.migration.capture_chunk"]}, {"allowed_operations":[False]},
    {"allowed_operations":["xingshi.migration.status","xingshi.migration.source_catalog"]},
))
def test_set_response_must_be_a_unique_subset_of_exact_requested_definitions(owners, response):
    _runtime, _processor, run = owners
    calls = []

    def request(*args):
        calls.append(args)
        return response

    disclosure = MigrationScopedDisclosure(SimpleNamespace(request=request))
    assert disclosure.qualified_definitions(capability_ids=("beichen.xingshi.migration.status",),
        run_id=run.run_state.run_id, root_event=run.root_event) == frozenset()
    assert len(calls) == 1


def test_generic_set_is_optional_and_does_not_infer_authority_from_bad_result(owners):
    _runtime, _processor, run = owners
    definitions = tuple(item for item in _processor._freeze(run).capability_catalog.capabilities
                        if item.capability_id in MIGRATION_NATIVE_OPERATIONS)
    scalar_calls = []

    def scalar(**kwargs):
        scalar_calls.append(kwargs["capability_id"])
        return kwargs["capability_id"].endswith(".status")

    assert contextual_definitions_allowed(scalar, definitions=definitions, run_id=run.run_state.run_id,
        root_event=run.root_event) == frozenset({"beichen.xingshi.migration.status"})
    assert len(scalar_calls) == 7
    scalar.qualified_definitions = lambda **_kwargs: frozenset({"foreign-capability"})
    scalar_calls.clear()
    assert not contextual_definitions_allowed(scalar, definitions=definitions, run_id=run.run_state.run_id, root_event=run.root_event)
    assert not scalar_calls, "an invalid set result must not silently retry scalar qualification"
