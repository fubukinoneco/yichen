from __future__ import annotations

from dataclasses import replace
from pathlib import Path

import pytest

from core.beichen_hub import CapabilityRegistration, ToolCallItem, ToolExecutionStatus
from core.beichen_hub.capabilities.approval_review import ToolApprovalReviewProvider, ToolApprovalReviews, REVIEW_REQUIRED
from core.beichen_hub.capabilities.engineering.directory_access import EngineeringDirectoryAccess, validate_path_spelling
from core.beichen_hub.capabilities.engineering.provider import EngineeringCapabilityProvider
from core.beichen_hub.contracts import (CapabilityPolicyDecision, CapabilityPolicyOutcome, CapabilitySideEffect,
    ConfirmationGrant, ControlMode, new_run_id, new_wait_id, canonical_json_hash)
from core.beichen_hub.errors import HubRuntimeError
from .test_capability_executor import ConfirmationPolicy, FunctionHandler, definition, setup_executor


class Clock:
    now = 0.0
    def __call__(self): return self.now


def authority(_context):
    return {"schema_version":1, "local_core_approver":True, "actor_person_id":"PID_FIXTURE_CORE",
            "read_allowed":True, "write_allowed":True, "automatic_approval_enabled":True,
            "governance_revision":1}


def root_arguments(root, access="read"):
    return {"root":str(root), "access":access, "necessity":"inspect the user's specified directory",
            "planned_operations":"read bounded text files; write only if separately requested",
            "risks_and_boundaries":"only this root and descendants, no managed state, links or other caller"}


def review_arguments(reference):
    return {"review_reference":reference, "necessity":"the exact frozen request is needed",
            "planned_operations":"perform only its declared operation",
            "risks_and_boundaries":"no broader target or implicit write permission",
            "self_review":"checked the current target, necessity, permissions and failure boundary"}


def build(tmp_path, *, auto=True, facts=authority, media=False):
    base = tmp_path / "base"
    base.mkdir()
    outside = tmp_path / "outside"
    outside.mkdir()
    (base / "base.txt").write_text("base", encoding="utf-8")
    (outside / "a.txt").write_text("external", encoding="utf-8")
    clock = Clock()
    leases = EngineeringDirectoryAccess(facts, clock=clock)
    provider = EngineeringCapabilityProvider(project_root=str(base), workspace_root=str(base), directory_access=leases,
        additional_roots=lambda:(str(outside),) if media else ())
    reviews = ToolApprovalReviews()
    registrations = (*provider.load(), *ToolApprovalReviewProvider(reviews).load())
    runtime = setup_executor(tmp_path, registrations, automatic_tool_approval=lambda _context:auto,
        approval_reviews=reviews, execution_outcome_observer=leases.observe_result)
    registry, executor, recorder, catalog, context = runtime
    def call(name, arguments, current=None):
        return executor.execute_ordered([ToolCallItem(tool_name=name,arguments=arguments)],
            catalog=catalog, context=current or context).results[0]
    return base, outside, clock, provider, runtime, call


def grant(call, outside, access="read"):
    arguments = root_arguments(outside, access)
    initial = call("engineering_request_root_access", arguments)
    assert initial.error_code == REVIEW_REQUIRED
    assert initial.output["effect_started"] is False
    reviewed = call("review_tool_approval", review_arguments(initial.output["review_reference"]))
    assert reviewed.status == ToolExecutionStatus.SUCCEEDED
    assert reviewed.output["approved"] is False
    issued = call("engineering_request_root_access", arguments)
    assert issued.status == ToolExecutionStatus.SUCCEEDED
    assert issued.output["restart_revokes"] is True
    return issued


def close(runtime):
    runtime[1].stop()
    runtime[0].stop()


def test_directory_lease_reuses_across_runs_and_only_successful_scoped_use_renews(tmp_path):
    base, outside, clock, _, runtime, call = build(tmp_path)
    try:
        issued = grant(call, outside)
        assert issued.output["read"] is True and issued.output["write"] is False
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).status == ToolExecutionStatus.SUCCEEDED
        clock.now = 590
        later_run = replace(runtime[4], run_id=new_run_id())
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}, later_run).status == ToolExecutionStatus.SUCCEEDED
        clock.now = 1189
        assert call("engineering_fs_read_text", {"path":str(base / "base.txt")}, later_run).status == ToolExecutionStatus.SUCCEEDED
        clock.now = 1190
        result = call("engineering_fs_read_text", {"path":str(outside / "a.txt")}, later_run)
        assert result.error_code == "HUB-ENGINEERING-ROOT-ACCESS-EXPIRED"
        assert result.output["failure"]["stage"] == "directory_access"
        assert result.output["failure"]["reason"] == "lease_expired"
    finally:
        close(runtime)


@pytest.mark.parametrize("failure", ["missing", "uncertain"])
def test_failed_or_unknown_calls_do_not_renew_directory_access(tmp_path, failure):
    _, outside, clock, _, runtime, call = build(tmp_path)
    try:
        grant(call, outside)
        clock.now = 590
        runtime[2].fail_result = failure == "uncertain"
        result = call("engineering_fs_read_text", {"path":str(outside / ("a.txt" if failure == "uncertain" else "missing.txt"))})
        assert result.status != ToolExecutionStatus.SUCCEEDED
        runtime[2].fail_result = False
        clock.now = 601
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).error_code == "HUB-ENGINEERING-ROOT-ACCESS-EXPIRED"
    finally:
        close(runtime)


def test_read_scope_never_grants_write_and_expansion_needs_its_own_review(tmp_path):
    _, outside, _, _, runtime, call = build(tmp_path)
    try:
        grant(call, outside)
        result = call("engineering_fs_write_text", {"path":str(outside / "new.txt"),"content":"not approved"})
        assert result.error_code == "HUB-ENGINEERING-ROOT-READ-ONLY"
        assert result.output["failure"]["stage"] == "directory_access"
        assert result.output["failure"]["reason"] == "lease_read_only"
        assert not (outside / "new.txt").exists()
        grant(call, outside, "read_write")
        assert call("engineering_fs_write_text", {"path":str(outside / "new.txt"),"content":"approved"}).status == ToolExecutionStatus.SUCCEEDED
    finally:
        close(runtime)


def test_live_native_hard_permission_revocation_denies_and_does_not_renew(tmp_path):
    facts = authority(None)
    _, outside, clock, _, runtime, call = build(tmp_path, facts=lambda _:dict(facts))
    try:
        grant(call, outside, "read_write")
        clock.now = 590
        facts["write_allowed"] = False
        assert call("engineering_fs_write_text", {"path":str(outside / "a.txt"),"content":"revoked"}).error_code == "HUB-ENGINEERING-ROOT-CORE-APPROVAL-REQUIRED"
        assert (outside / "a.txt").read_text(encoding="utf-8") == "external"
        facts["write_allowed"] = True
        clock.now = 600
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).error_code == "HUB-ENGINEERING-ROOT-ACCESS-EXPIRED"
    finally:
        close(runtime)


def test_read_directory_request_and_review_do_not_require_file_write_permission(tmp_path):
    facts = authority(None)
    facts["write_allowed"] = False
    _, outside, _, _, runtime, call = build(tmp_path, facts=lambda _:dict(facts))
    try:
        issued = grant(call, outside)
        assert issued.output["write"] is False
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).status == ToolExecutionStatus.SUCCEEDED
        assert call("engineering_request_root_access", root_arguments(outside, "read_write")).status != ToolExecutionStatus.SUCCEEDED
    finally:
        close(runtime)


def test_directory_approval_cannot_be_loaned_to_a_rebound_native_person(tmp_path):
    facts = authority(None)
    _, outside, clock, _, runtime, call = build(tmp_path, facts=lambda _:dict(facts))
    try:
        grant(call, outside)
        clock.now = 590
        facts["actor_person_id"] = "PID_REBOUND_CORE"
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).error_code == "HUB-ENGINEERING-ROOT-ACCESS-REQUIRED"
        facts["actor_person_id"] = "PID_FIXTURE_CORE"
        clock.now = 600
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).error_code == "HUB-ENGINEERING-ROOT-ACCESS-EXPIRED"
        facts["actor_person_id"] = "PID_REBOUND_CORE"
        grant(call, outside)
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).status == ToolExecutionStatus.SUCCEEDED
    finally:
        close(runtime)


def test_explicit_user_write_confirmation_policy_is_preserved_for_internal_review(tmp_path):
    class WritePolicy:
        def evaluate(self, request, definition, context):
            if definition.side_effect == CapabilitySideEffect.WRITE:
                return ConfirmationPolicy().evaluate(request, definition, context)
            return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.ALLOW)
    _, outside, _, _, runtime, call = build(tmp_path)
    try:
        runtime[1]._policy = WritePolicy()
        grant(call, outside)
        assert [event["capability_id"] for event in runtime[2].approval_decisions] == [
            "beichen.tool_approval.review", "engineering.fs.request_root_access"]
    finally:
        close(runtime)


def test_successful_operation_admitted_before_idle_expiry_renews_on_completion(tmp_path, monkeypatch):
    _, outside, clock, provider, runtime, call = build(tmp_path)
    try:
        grant(call, outside)
        original = provider.files.read_text
        def slow_read(**arguments):
            result = original(**arguments)
            clock.now = 610
            return result
        monkeypatch.setattr(provider.files, "read_text", slow_read)
        clock.now = 590
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).status == ToolExecutionStatus.SUCCEEDED
        monkeypatch.setattr(provider.files, "read_text", original)
        clock.now = 1209
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).status == ToolExecutionStatus.SUCCEEDED
    finally:
        close(runtime)


def test_media_additional_roots_are_read_only_not_process_or_directory_write_authority(tmp_path):
    _, outside, _, provider, runtime, call = build(tmp_path, media=True)
    try:
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).status == ToolExecutionStatus.SUCCEEDED
        assert call("engineering_fs_write_text", {"path":str(outside / "a.txt"),"content":"not permitted"}).error_code == "HUB-ENGINEERING-ROOT-ACCESS-REQUIRED"
        with provider.resolver.operation(runtime[4], process=True):
            with pytest.raises(HubRuntimeError, match="No current directory lease"):
                provider.resolver.resolve(str(outside / "a.txt"), ControlMode.PROJECT)
    finally:
        close(runtime)


def test_directory_scope_rechecks_reparse_boundary_after_the_grant(tmp_path, monkeypatch):
    _, outside, clock, provider, runtime, call = build(tmp_path)
    try:
        grant(call, outside)
        clock.now = 590
        original = provider.resolver._is_reparse_point
        monkeypatch.setattr(type(provider.resolver), "_is_reparse_point", staticmethod(lambda path:path == outside or original(path)))
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).error_code == "HUB-ENGINEERING-REPARSE-POINT-DENIED"
        monkeypatch.setattr(type(provider.resolver), "_is_reparse_point", staticmethod(original))
        clock.now = 600
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).error_code == "HUB-ENGINEERING-ROOT-ACCESS-EXPIRED"
    finally:
        close(runtime)


@pytest.mark.parametrize("change", ["actor", "session", "generation"])
def test_grants_do_not_cross_caller_conversation_or_runtime_generation(tmp_path, change):
    _, outside, _, _, runtime, call = build(tmp_path)
    try:
        grant(call, outside)
        context = runtime[4]
        if change == "actor": context = replace(context, actor=context.actor.model_copy(update={"external_id":"another-person"}))
        if change == "session": context = replace(context, session=context.session.model_copy(update={"session_id":"another-session"}))
        if change == "generation": context = replace(context, runtime_generation=context.runtime_generation+1)
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}, context).error_code == "HUB-ENGINEERING-ROOT-ACCESS-REQUIRED"
    finally:
        close(runtime)


@pytest.mark.parametrize("facts", [None, lambda _:{"local_core_approver":False}, lambda _:True])
def test_no_core_authority_cannot_issue_a_directory_grant(tmp_path, facts):
    _, outside, _, _, runtime, call = build(tmp_path, facts=facts)
    try:
        result = call("engineering_request_root_access", root_arguments(outside))
        assert result.status != ToolExecutionStatus.SUCCEEDED
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).error_code == "HUB-ENGINEERING-ROOT-ACCESS-REQUIRED"
    finally:
        close(runtime)


def test_parent_scope_does_not_mask_git_or_managed_state_when_workspace_equals_project(tmp_path):
    base, _, _, provider, runtime, call = build(tmp_path)
    try:
        grant(call, tmp_path, "read_write")
        for target in (base / ".git" / "config", base / provider.config.managed_state_directory / "state.txt"):
            result = call("engineering_fs_write_text", {"path":str(target),"content":"must not write","create_parents":True})
            assert result.error_code == "HUB-ENGINEERING-MANAGED-STATE-DENIED"
            assert not target.exists()
    finally:
        close(runtime)


def test_review_is_bound_to_the_original_frozen_request_without_executing_it(tmp_path):
    reviews = ToolApprovalReviews()
    handler = FunctionHandler(lambda arguments, context:{"value":arguments["value"]})
    registrations = (CapabilityRegistration(definition=definition("test.reviewed","test_reviewed"), handler=handler, guard=ConfirmationPolicy()),
                     *ToolApprovalReviewProvider(reviews).load())
    runtime = setup_executor(tmp_path, registrations, automatic_tool_approval=lambda _:True, approval_reviews=reviews)
    registry, executor, recorder, catalog, context = runtime
    def call(name, arguments, ctx=context):
        return executor.execute_ordered([ToolCallItem(tool_name=name,arguments=arguments)],catalog=catalog,context=ctx).results[0]
    try:
        initial = call("test_reviewed", {"value":1})
        assert initial.error_code == REVIEW_REQUIRED and handler.calls == 0
        reference = initial.output["review_reference"]
        other = replace(context, runtime_generation=context.runtime_generation+1)
        assert call("review_tool_approval", review_arguments(reference), other).status == ToolExecutionStatus.FAILED
        assert call("review_tool_approval", review_arguments(reference)).status == ToolExecutionStatus.SUCCEEDED
        assert handler.calls == 0
        assert call("test_reviewed", {"value":2}).error_code == REVIEW_REQUIRED
        assert call("test_reviewed", {"value":1}).status == ToolExecutionStatus.SUCCEEDED
        assert handler.calls == 1
        assert len(recorder.requests) == 5
        assert recorder.approval_decisions[-1]["review_reference"] == reference
        assert recorder.approval_decisions[-1]["approval_mode"] == "automatic"
        assert recorder.approval_decisions[-1]["effect_started"] is False
    finally:
        close(runtime)


def test_approval_audit_failure_prevents_the_handler_and_lease(tmp_path):
    _, outside, _, _, runtime, call = build(tmp_path)
    try:
        initial = call("engineering_request_root_access", root_arguments(outside))
        reference = initial.output["review_reference"]
        call("review_tool_approval", review_arguments(reference))
        runtime[2].fail_approval = True
        denied = call("engineering_request_root_access", root_arguments(outside))
        assert denied.error_code == "HUB-CAPABILITY-APPROVAL-AUDIT-UNAVAILABLE"
        assert denied.output["effect_started"] is False
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).status != ToolExecutionStatus.SUCCEEDED
    finally:
        close(runtime)


def test_formal_debug_only_approval_audit_fails_closed_without_affecting_allowed_tools(tmp_path):
    reviews = ToolApprovalReviews()
    handler = FunctionHandler(lambda arguments, context:{"value":arguments["value"]})
    registrations = (
        CapabilityRegistration(definition=definition("test.approved","test_approved"), handler=handler, guard=ConfirmationPolicy()),
        CapabilityRegistration(definition=definition("test.free","test_free"), handler=handler),
        *ToolApprovalReviewProvider(reviews).load())
    runtime = setup_executor(tmp_path, registrations, automatic_tool_approval=lambda _:True, approval_reviews=reviews)
    registry, executor, recorder, catalog, base = runtime
    source = base.source.model_copy(update={"adapter":"xingshi_formal"})
    context = replace(base, source=source, root_event=base.root_event.model_copy(update={"source":source}))
    def call(name, arguments):
        return executor.execute_ordered([ToolCallItem(tool_name=name, arguments=arguments)], catalog=catalog, context=context).results[0]
    try:
        first = call("test_approved", {"value":1})
        assert first.error_code == REVIEW_REQUIRED
        assert call("review_tool_approval", review_arguments(first.output["review_reference"])).status == ToolExecutionStatus.SUCCEEDED
        denied = call("test_approved", {"value":1})
        assert denied.error_code == "HUB-CAPABILITY-APPROVAL-AUDIT-UNAVAILABLE"
        assert denied.output["effect_started"] is False and not handler.calls
        assert not recorder.approval_decisions
        assert call("test_free", {"value":1}).status == ToolExecutionStatus.SUCCEEDED
        assert handler.calls == 1
    finally:
        close(runtime)


def test_manual_approval_consumes_only_the_original_reviewed_target_confirmation(tmp_path):
    _, outside, _, _, runtime, call = build(tmp_path, auto=False)
    registry, executor, recorder, catalog, context = runtime
    try:
        arguments = root_arguments(outside)
        first = call("engineering_request_root_access", arguments)
        call("review_tool_approval", review_arguments(first.output["review_reference"]))
        target = ToolCallItem(tool_name="engineering_request_root_access", arguments=arguments)
        pending = executor.execute_ordered([target], catalog=catalog, context=context).results[0]
        assert pending.status == ToolExecutionStatus.CONFIRMATION_REQUIRED
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).status != ToolExecutionStatus.SUCCEEDED
        grant_record = ConfirmationGrant(run_id=context.run_id, interaction_id=new_wait_id(),
            tool_call_id=target.tool_call_id, capability_id="engineering.fs.request_root_access",
            arguments_hash=canonical_json_hash(arguments), catalog_generation=catalog.generation,
            catalog_hash=catalog.catalog_hash, work_mode_id=context.work_mode.definition.mode_id,
            control_mode=context.control_mode, session_id=context.session.session_id, run_revision=1)
        consumed = []
        def consume(request):
            if consumed or request.tool_call_id != target.tool_call_id or request.arguments_hash != grant_record.arguments_hash:
                return False
            consumed.append(request.execution_id)
            return True
        authorized = replace(context, confirmation_grant=grant_record, consume_confirmation_grant=consume)
        prepared = executor.reopen_confirmation_batch([target], confirmation_index=0, catalog=catalog, context=authorized)
        result = executor.execute_ordered([target], catalog=catalog, context=authorized,
            prepared_requests=prepared, prepared_from_index=0).results[0]
        assert result.status == ToolExecutionStatus.SUCCEEDED and len(consumed) == 1
        assert recorder.approval_decisions[-1]["approval_mode"] == "human"
        assert recorder.approval_decisions[-1]["review_reference"] == first.output["review_reference"]
        assert recorder.approval_decisions[-1]["decision_id"] == f"{result.execution_id}:approval"
        replay = executor.execute_ordered([target], catalog=catalog, context=authorized).results[0]
        assert replay.status == ToolExecutionStatus.SUCCEEDED
        assert len(consumed) == 1 and len(recorder.approval_decisions) == 1
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).status == ToolExecutionStatus.SUCCEEDED
    finally:
        close(runtime)


def test_old_pending_without_review_and_a_same_actor_answer_cannot_execute(tmp_path):
    _, outside, _, _, runtime, call = build(tmp_path)
    try:
        arguments = root_arguments(outside)
        context = replace(runtime[4], confirmation_grant=object(), consume_confirmation_grant=lambda _:True)
        result = call("engineering_request_root_access", arguments, context)
        assert result.error_code == REVIEW_REQUIRED
        assert call("engineering_fs_read_text", {"path":str(outside / "a.txt")}).status != ToolExecutionStatus.SUCCEEDED
    finally:
        close(runtime)


def test_read_lease_does_not_enable_process_scope_or_full_system_mode(tmp_path):
    _, outside, _, provider, runtime, call = build(tmp_path)
    try:
        grant(call, outside)
        with provider.resolver.operation(runtime[4], process=True):
            with pytest.raises(HubRuntimeError, match="No current directory lease"):
                provider.resolver.resolve(str(outside / "a.txt"), ControlMode.PROJECT)
        with provider.resolver.operation(runtime[4]):
            with pytest.raises(HubRuntimeError):
                provider.resolver.resolve(str(outside / "a.txt"), ControlMode.FULL_SYSTEM)
    finally:
        close(runtime)


@pytest.mark.parametrize("value", ["../parent", "C:relative", "\\\\server\\share", "\\\\?\\C:\\escape", "/tmp/../escape", "/tmp/file:stream"])
def test_path_spelling_rejects_traversal_devices_unc_and_streams(value):
    with pytest.raises(HubRuntimeError):
        validate_path_spelling(value)
