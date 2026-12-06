"""Real Python diagnostic producer fixtures for the Rust typed consumer.

Only in-memory test repositories are used; no runtime, provider, or database starts.
"""
from __future__ import annotations

import json
from collections.abc import Callable

from core.beichen_hub.contracts import (
    ToolExecutionRequest, ToolExecutionResult, ToolExecutionStatus, TraceCategory,
    TraceRecord, canonical_json_hash, new_invocation_id, new_tool_call_id, utc_now,
)
from core.beichen_hub.personality_model import (
    PersonalityModelReadFailure, PersonalityModelReadStatus, PersonalityModelSnapshot,
)
from core.beichen_hub.responsibility.contracts import (
    BudgetDimension, BudgetRenewalDecision, BudgetRenewalOutcome, BudgetRenewalRecord,
    BudgetRenewalRequest,
)
from core.beichen_hub.xingshi_graph.recorder import XingshiRecorder
from core.llm_core.contracts import ChannelsConfig
from tests.beichen_hub.test_conversation_budget_diagnostics import (
    _BudgetReader, _account, _application, _channel,
)
from tests.beichen_hub.test_conversation_diagnostics import (
    _record, _request, _Responder, _sidecar, _TraceCapture,
)


_DEFAULT = object()
_MISSING = object()


def _pair(record, *, dataset="weekly_journals", action="create", refs=_DEFAULT,
          replayed=False, status=ToolExecutionStatus.SUCCEEDED, mutation_id=None):
    arguments = {"dataset": dataset, "action": action,
        "payload": {"content": "PRIVATE-JOURNAL-CONTENT"}, "reason": "PRIVATE-REASON"}
    if refs is not _MISSING:
        arguments["source_refs"] = [] if refs is _DEFAULT else refs
    request = ToolExecutionRequest(
        run_id=record.state.run_id, invocation_id=new_invocation_id(),
        tool_call_id=new_tool_call_id(), item_index=0,
        capability_id="beichen.xingshi.mutate_business", llm_name="xingshi_mutate_business",
        arguments=arguments, arguments_hash=canonical_json_hash(arguments),
        catalog_generation=1, catalog_hash="0" * 64,
    )
    result = ToolExecutionResult(
        execution_id=request.execution_id, run_id=request.run_id,
        invocation_id=request.invocation_id, tool_call_id=request.tool_call_id, item_index=0,
        capability_id=request.capability_id, llm_name=request.llm_name, status=status,
        output={"dataset": dataset, "action": action,
            "disposition": {"create": "created", "update": "updated", "delete": "deleted"}[action],
            "record_id": "PRIVATE-JOURNAL-ID", "content": "PRIVATE-RESULT-CONTENT",
            **({"mutation_id": mutation_id} if mutation_id is not None else {})},
        error_code=None if status == ToolExecutionStatus.SUCCEEDED else "test.failed",
        error_message=None if status == ToolExecutionStatus.SUCCEEDED else "PRIVATE-FAILURE",
        confirmation_subject="PRIVATE-CONFIRMATION" if status == ToolExecutionStatus.CONFIRMATION_REQUIRED else None,
        catalog_generation=1, catalog_hash="0" * 64, started_at=utc_now(), finished_at=utc_now(),
    )
    capture = _TraceCapture()
    recorder = XingshiRecorder(capture)
    recorder.record_tool_execution_request(request, root_event=record.root_event, replayed=replayed)
    recorder.record_tool_execution_result(result, root_event=record.root_event)
    assert len(capture.records) == 2
    return capture.records


def _diagnose(record, chronological=(), *, account=_DEFAULT,
              configure: Callable | None = None, owner="person-01"):
    run_id = str(record.state.run_id) if record is not None else "run-unobserved"
    account = _account(run_id) if account is _DEFAULT else account
    reader = _BudgetReader(account)
    application = _application(reader)
    sidecar, repository, traces = _sidecar(record, tuple(reversed(chronological)))
    application.native_connector = sidecar.application.native_connector
    application.runtime_state.run_repository = repository
    application.xingshi_graph = traces
    if configure is not None:
        configure(application)
    sidecar.application = application
    responder = _Responder()
    sidecar._handle_conversation_diagnostics(_request("conversation-b3", owner=owner), responder)
    assert responder.failure is None and responder.result is not None
    assert reader.reads == ([] if record is None or owner != "person-01" else [run_id])
    assert reader.unexpected_accesses == []
    assert "PRIVATE-" not in json.dumps(responder.result)
    if account is not None and not isinstance(account, Exception):
        assert account.account_id not in json.dumps(responder.result)
    return responder.result


def _policy_case(change):
    _, record = _record("conversation-b3")
    return _diagnose(record, _pair(record), configure=change)


def _max_tokens(application, value):
    application.llm_core_runtime.channels_config = ChannelsConfig(channels=[_channel(max_tokens=value)])


def _usage_review_renewals(application):
    reader = application.runtime_state.responsibilities
    account = reader.account
    requested = {BudgetDimension.MODEL_INVOCATIONS: 1}
    renewals = []
    for reason, outcome, approved in (
        ("settled_usage_budget_review", BudgetRenewalOutcome.APPROVED, requested),
        ("unchanged_usage_review_limit", BudgetRenewalOutcome.REJECTED, {}),
    ):
        request = BudgetRenewalRequest(
            account_id=account.account_id, run_id=account.owner_id,
            requested=requested, progress_signature="b" * 64,
            progress_summary="PRIVATE-SUMMARY",
        )
        renewals.append(BudgetRenewalRecord(
            request=request,
            decision=BudgetRenewalDecision(
                renewal_id=request.renewal_id, outcome=outcome,
                reason_codes=(reason,), approved=approved,
            ),
        ))
    reader.renewals = tuple(renewals)


def fixtures():
    result = {"not_found": _diagnose(None)}
    result["usage_review_budget_renewals"] = _policy_case(_usage_review_renewals)
    _, record = _record("conversation-b3")
    result["foreign_owner"] = _diagnose(record, _pair(record), owner="foreign-owner")
    assert result["foreign_owner"] == result["not_found"]

    _, record = _record("conversation-b3")
    pair = _pair(record, mutation_id="gateway-" + "c" * 32)
    call, returned = pair
    assert call.payload["arguments_hash"] != "a" * 64
    assert returned.payload["result_sha256"] != "b" * 64
    model = TraceRecord(category=TraceCategory.LLM_EVENT, name="llm.task_completed",
        source_component="beichen.llm_gateway", run_id=record.state.run_id,
        invocation_id=call.invocation_id, payload={"attempt": 2, "sequence": 9,
            "usage": {"input_tokens": 31, "output_tokens": 7, "total_tokens": 38,
                "provider_usage": {"private": "PRIVATE-USAGE"}}, "data": {"private": "PRIVATE-MODEL"}})
    result["recorded_progress"] = _diagnose(record, [model, call, returned])

    for name, options in (
        ("found_full", {}), ("monthly_update", {"dataset": "monthly_journals", "action": "update"}),
        ("yearly_delete", {"dataset": "yearly_journals", "action": "delete"}),
        ("missing_refs", {"refs": _MISSING}), ("invalid_refs", {"refs": [True]}),
        ("nonempty_refs", {"refs": ["PRIVATE-SOURCE-REFERENCE"]}),
        ("replayed", {"replayed": True}), ("failed_result", {"status": ToolExecutionStatus.FAILED}),
        ("confirmation_result", {"status": ToolExecutionStatus.CONFIRMATION_REQUIRED}),
        ("unknown_journal_status", {"status": ToolExecutionStatus.DENIED}),
    ):
        _, record = _record("conversation-b3")
        result[name] = _diagnose(record, _pair(record, **options))

    for name, account in (("account_unavailable", RuntimeError("PRIVATE-READ-ERROR")),
                          ("account_not_observed", None)):
        _, record = _record("conversation-b3")
        result[name] = _diagnose(record, _pair(record), account=account)

    _, record = _record("conversation-b3")
    sparse = _account(str(record.state.run_id)).model_copy(update={
        name: {} for name in ("hard_limits", "granted", "reserved", "consumed", "overrun")})
    result["sparse_empty_account"] = _diagnose(record, _pair(record), account=sparse)
    _, record = _record("conversation-b3")
    all_dimensions = _account(str(record.state.run_id)).model_copy(update={
        name: {dimension: amount for dimension in BudgetDimension}
        for name, amount in (("hard_limits", 10), ("granted", 8), ("reserved", 2),
                             ("consumed", 6), ("overrun", 0))})
    result["all_budget_dimensions"] = _diagnose(record, _pair(record), account=all_dimensions)

    for name in ("trace_truncated", "tool_truncated", "identity_conflict", "dataset_conflict",
                 "invalid_request_metadata", "duplicate_call", "missing_result"):
        _, record = _record("conversation-b3")
        pair = _pair(record)
        chronological = pair
        if name == "trace_truncated":
            chronological = [TraceRecord(category=TraceCategory.RUNTIME_EVENT, name="fixture.tick",
                source_component="test", run_id=record.state.run_id, payload={}) for _ in range(130)] + pair
        elif name == "tool_truncated":
            chronological = [_pair(record)[0] for _ in range(32)] + pair
        elif name == "identity_conflict":
            chronological = [pair[0], pair[1].model_copy(update={
                "payload": {**pair[1].payload, "llm_name": "other_tool"}})]
        elif name == "dataset_conflict":
            chronological = [pair[0], pair[1].model_copy(update={"payload": {**pair[1].payload,
                "journal_mutation_result": {**pair[1].payload["journal_mutation_result"], "dataset": "monthly_journals"}}})]
        elif name == "invalid_request_metadata":
            chronological = [pair[0].model_copy(update={"payload": {**pair[0].payload,
                "journal_mutation_request": {**pair[0].payload["journal_mutation_request"], "source_ref_count": False}}}), pair[1]]
        elif name == "duplicate_call":
            chronological = [pair[0], pair[0], pair[1]]
        elif name == "missing_result":
            chronological = [pair[0]]
        result[name] = _diagnose(record, chronological)

    def no_policy(application):
        application.module01_runtime_settings.side_effect = RuntimeError("PRIVATE-SETTINGS-ERROR")
    result["policy_unavailable"] = _policy_case(no_policy)

    def zero_revision_nullable_retry(application):
        settings = application.module01_runtime_settings.return_value
        application.module01_runtime_settings.return_value = settings.model_copy(update={"revision": 0})
        runtime = application.llm_core_runtime.runtime_config
        application.llm_core_runtime.runtime_config = runtime.model_copy(update={
            "retry": runtime.retry.model_copy(update={"total_timeout_seconds": None})})
    result["zero_policy_revision_nullable_retry"] = _policy_case(zero_revision_nullable_retry)
    for name, value in (("zero_max_tokens", 0), ("negative_max_tokens", -5), ("null_max_tokens", None)):
        result[name] = _policy_case(lambda application, value=value: _max_tokens(application, value))

    def no_personality(application):
        application.personality_model.snapshot.return_value = PersonalityModelSnapshot(
            status=PersonalityModelReadStatus.MISSING, state=None,
            failure_reason=PersonalityModelReadFailure.FILE_MISSING)
    result["missing_personality"] = _policy_case(no_personality)

    for name, value in result.items():
        if name in {"not_found", "foreign_owner"}:
            assert value["journal_mutations"] == [] and "budget" not in value
            continue
        assert value["tools"][-1]["tool_id"] is None
        rows = value["journal_mutations"]
        assert rows
        if name in {"replayed", "trace_truncated", "tool_truncated", "identity_conflict",
                    "dataset_conflict", "invalid_request_metadata", "duplicate_call", "missing_result"}:
            assert all(not row["complete_evidence"] and not row["explicit_empty_source_refs_succeeded"] for row in rows)
    assert result["failed_result"]["journal_mutations"][0]["complete_evidence"] is True
    assert result["unknown_journal_status"]["journal_mutations"][0]["complete_evidence"] is True
    assert result["unknown_journal_status"]["journal_mutations"][0]["result_status"] is None
    assert result["found_full"]["journal_mutations"][0]["explicit_empty_source_refs_succeeded"] is True
    return result


if __name__ == "__main__":
    print(json.dumps(fixtures(), allow_nan=False, separators=(",", ":")))
