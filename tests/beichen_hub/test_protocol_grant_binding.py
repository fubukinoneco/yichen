from __future__ import annotations

from dataclasses import replace
from datetime import datetime, timedelta, timezone
from types import SimpleNamespace

import pytest
from jsonschema import Draft202012Validator

from core.beichen_hub import (
    CapabilitiesConfig,
    CapabilityDefinition,
    CapabilityExecutor,
    CapabilityPolicyDecision,
    CapabilityPolicyOutcome,
    CapabilityRegistration,
    CapabilityRegistry,
    CompositeContextProvider,
    JsonPersonaStateStore,
    LogicalWorkThreadRef,
    PromptManager,
    PromptingConfig,
    RuntimeStateConfig,
    RuntimeStateService,
    StaticCapabilityProvider,
    ToolCallItem,
    ToolExecutionContext,
    ToolExecutionStatus,
    work_mode_scope_key,
)
from core.beichen_hub.capabilities.execution_evidence import (
    ToolExecutionCallerBinding,
    ToolExecutionOriginKind,
)
from core.beichen_hub.contracts import (
    CapabilityProtocolInvocationProjection,
    CapabilityProtocolInvocationTarget,
    ConfirmationGrant,
    ControlMode,
    ModelInvocationBinding,
    canonical_json_hash,
    new_invocation_id,
    new_run_id,
    new_wait_id,
)
from core.beichen_hub.contracts.capability import ProtocolVersionPin, build_protocol_invocation_projection
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.tool_failure_diagnostics import D3OmissionReason, safe_failure_metadata

from .runtime_factories import message_event
from .tool_approval_fixture import PreReviewedApprovals
from core.beichen_hub.capabilities.approval_review import ToolApprovalReviewProvider, ToolApprovalReviews, REVIEW_REQUIRED


ADAPTER_ID = "beichen.sequence.run_protocol"
ADAPTER_NAME = "beichen_sequence_run_protocol"
BROWSER = "browser_automation.execute"
SEARCH = "general_search.search"


class _ProtocolHandler:
    def __init__(self) -> None:
        self.calls = []

    def execute(self, arguments, context):
        del context
        self.calls.append(arguments)
        return {"ok": True, "protocol_id": arguments["protocol_id"]}


class _Recorder:
    def record_tool_execution_request(self, request, *, root_event=None, replayed=False):
        del request, root_event, replayed

    def record_tool_execution_result(self, result, *, root_event=None, internal_error=None):
        del result, root_event, internal_error

    def record_tool_late_result(self, request, payload, *, root_event=None):
        del request, payload, root_event

    def record_process_event(self, payload):
        del payload


class _ProtocolGuard:
    def __init__(self) -> None:
        self.require_confirmation = False

    def evaluate(self, request, definition, context):
        del definition, context
        return CapabilityPolicyDecision(
            outcome=(
                CapabilityPolicyOutcome.REQUIRE_CONFIRMATION
                if self.require_confirmation
                else CapabilityPolicyOutcome.ALLOW
            ),
            code="HUB-CAPABILITY-CONFIRMATION-REQUIRED" if self.require_confirmation else None,
            message="Confirm this protocol call." if self.require_confirmation else None,
            confirmation_subject=(
                request.arguments.get("protocol_id") if self.require_confirmation else None
            ),
        )


@pytest.fixture
def case(tmp_path, request):
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "isolated-runtime"))
    )
    state.start()
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    handler = _ProtocolHandler()
    guard = _ProtocolGuard()
    reviews = ToolApprovalReviews() if getattr(request, "param", None) == "unreviewed" else PreReviewedApprovals()
    registry = CapabilityRegistry(
        providers=(
            StaticCapabilityProvider(
                "protocol-binding-test",
                (
                    CapabilityRegistration(
                        definition=CapabilityDefinition(
                            capability_id="beichen.list_capabilities",
                            llm_name="beichen_list_capabilities",
                            description="List capability cards.",
                            foundational=True,
                        ),
                        handler=handler,
                    ),
                    CapabilityRegistration(
                        definition=CapabilityDefinition(
                            capability_id=ADAPTER_ID,
                            llm_name=ADAPTER_NAME,
                            description="Run an exactly disclosed protocol.",
                            input_schema={
                                "type": "object",
                                "properties": {
                                    "protocol_id": {"type": "string", "minLength": 1},
                                    "input": {"type": "object"},
                                },
                                "required": ["protocol_id"],
                                "additionalProperties": False,
                            },
                        ),
                        handler=handler,
                        guard=guard,
                    ),
                ),
            ),
            ToolApprovalReviewProvider(reviews),
        ),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    event = message_event("protocol-binding:isolated")
    work_mode = persona.resolve_work_mode(work_mode_scope_key(event))
    catalog = registry.snapshot(work_mode, ControlMode.PROJECT)
    adapter = next(item for item in catalog.capabilities if item.capability_id == ADAPTER_ID)
    run_id = new_run_id()
    thread = LogicalWorkThreadRef()
    binding = ModelInvocationBinding(
        channel_id="channel-a", model_id="model-a", configuration_revision=3
    )
    manager = PromptManager(
        config=PromptingConfig(),
        persona_store=persona,
        context_retriever=CompositeContextProvider(),
        tool_navigation_provider=registry,
        disclosure_repository=state.capability_disclosures,
    )
    executor = CapabilityExecutor(registry=registry, recorder=_Recorder(),
        repository=state.tool_executions, approval_reviews=reviews)
    executor.start()

    def issue(protocol_id, **overrides):
        options = {
            "protocol_id": protocol_id,
            # Shape-only unit fixture, not an accepted public author/runtime pin.
            "protocol_pin": ProtocolVersionPin(ref_id=protocol_id, version="fixture-1", definition_hash="a" * 64),
            "catalog_generation": catalog.generation,
            "catalog_hash": catalog.catalog_hash,
            "work_mode": work_mode,
            "control_mode": ControlMode.PROJECT,
            "run_id": run_id,
            "invocation_id": new_invocation_id(),
            "logical_work_thread": thread,
        }
        options.update(overrides)
        return state.capability_disclosures.issue_protocol_receipt(**options)

    def freeze(invocation_id=None):
        return manager.freeze(
            root_event=event,
            trigger_event=event,
            run_id=run_id,
            invocation_id=invocation_id or new_invocation_id(),
            logical_work_thread=thread,
            model_binding=binding,
            runtime_generation=11,
        )

    def context(frozen, *, grant=None, invocation_id=None):
        invocation_id = invocation_id or frozen.invocation_id
        if grant is None:
            grant = state.capability_disclosures.lookup_invocation_grant(
                invocation_id=invocation_id, llm_name=ADAPTER_NAME
            )
        return ToolExecutionContext(
            run_id=run_id,
            invocation_id=invocation_id,
            event_id=event.event_id,
            source=event.source,
            actor=event.actor,
            session=event.session,
            control_mode=ControlMode.PROJECT,
            work_mode=work_mode,
            work_mode_scope_key=work_mode_scope_key(event),
            catalog_snapshot=frozen.capability_catalog,
            reply_target=event.reply_target,
            cancellation_check=lambda: False,
            logical_work_thread=thread,
            runtime_generation=11,
            model_generation=11,
            root_event=event,
            caller_binding=ToolExecutionCallerBinding(
                origin_kind=ToolExecutionOriginKind.MODEL,
                run_id=run_id,
                invocation_id=invocation_id,
                source_adapter=event.source.adapter,
                source_instance_id=event.source.instance_id,
                logical_thread_id=thread.thread_id,
                logical_thread_generation=thread.generation,
                thread_bound=True,
            ),
            invocation_grants={ADAPTER_NAME: grant} if grant is not None else {},
            provider_invocation_admitted_at=datetime.now(timezone.utc),
            model_configuration_revision=3,
        )

    def execute(frozen, calls, *, actual_context=None):
        return executor.execute_ordered(
            calls, catalog=frozen.capability_catalog,
            context=actual_context or context(frozen),
        )

    yield SimpleNamespace(
        state=state, persona=persona, registry=registry, adapter=adapter,
        handler=handler, guard=guard, executor=executor, catalog=catalog,
        event=event, run_id=run_id, thread=thread, work_mode=work_mode,
        issue=issue, freeze=freeze, context=context, execute=execute, reviews=reviews,
    )
    executor.stop()
    registry.stop()
    state.stop()


def _call(protocol_id, *, value=None):
    return ToolCallItem(
        tool_name=ADAPTER_NAME,
        arguments={"protocol_id": protocol_id, "input": value or {}},
        provider_call_id=new_invocation_id(),
    )


def _projection(case, frozen):
    grant = case.state.capability_disclosures.lookup_invocation_grant(
        invocation_id=frozen.invocation_id, llm_name=ADAPTER_NAME
    )
    assert grant is not None
    assert isinstance(grant.invocation_projection, CapabilityProtocolInvocationProjection)
    return grant, grant.invocation_projection


@pytest.mark.parametrize("case", ["unreviewed"], indirect=True)
def test_review_required_cannot_revive_closed_d3_and_retry_uses_a_new_provider_call(case):
    case.guard.require_confirmation = True
    case.issue(BROWSER)
    frozen = case.freeze()
    original = _call(BROWSER)
    first = case.execute(frozen, [original]).results[0]
    assert first.error_code == REVIEW_REQUIRED and not case.handler.calls
    # The runner closes the original invocation before asking the model for its next turn.
    case.state.capability_disclosures.revoke_invocation(frozen.invocation_id)
    review_definition = case.registry.resolve(case.catalog, "review_tool_approval").definition
    case.state.capability_disclosures.issue_definition_receipt(definition=review_definition,
        catalog_generation=case.catalog.generation, catalog_hash=case.catalog.catalog_hash,
        work_mode=case.work_mode, control_mode=ControlMode.PROJECT, run_id=case.run_id,
        invocation_id=frozen.invocation_id, logical_work_thread=case.thread)
    review_frozen = case.freeze()
    review_grant = case.state.capability_disclosures.lookup_invocation_grant(
        invocation_id=review_frozen.invocation_id, llm_name="review_tool_approval")
    assert review_grant is not None
    review_context = replace(case.context(review_frozen), invocation_grants={"review_tool_approval":review_grant})
    reviewed = case.execute(review_frozen, [ToolCallItem(tool_name="review_tool_approval", arguments={
        "review_reference":first.output["review_reference"],
        "necessity":"Check the already disclosed protocol target.",
        "planned_operations":"Retry only the exact original target.",
        "risks_and_boundaries":"Do not reuse or revive the consumed D3 grant.",
        "self_review":"The retry must pass normal admission with a new provider call."},
        provider_call_id=new_invocation_id())], actual_context=review_context).results[0]
    assert reviewed.status == ToolExecutionStatus.SUCCEEDED and not case.handler.calls
    replay = case.execute(frozen, [original]).results[0]
    assert replay.error_code == REVIEW_REQUIRED and not case.handler.calls
    reused = _call(BROWSER).model_copy(update={"provider_call_id":original.provider_call_id})
    denied = case.execute(frozen, [reused]).results[0]
    assert denied.status == ToolExecutionStatus.DENIED and not case.handler.calls
    fresh = case.freeze()
    pending = case.execute(fresh, [_call(BROWSER)]).results[0]
    assert pending.status == ToolExecutionStatus.CONFIRMATION_REQUIRED and not case.handler.calls


@pytest.mark.parametrize("old_state", ["issued", "promoted", "used"])
def test_shared_adapter_freezes_all_targets_and_dispatches_actual_protocol(case, old_state):
    browser = case.issue(BROWSER)
    if old_state != "issued":
        old = case.freeze()
        if old_state == "used":
            result = case.execute(old, [_call(BROWSER, value={"url": "https://example.com"})])
            assert result.results[0].status == ToolExecutionStatus.SUCCEEDED
        case.state.capability_disclosures.revoke_invocation(old.invocation_id)
    search = case.issue(SEARCH)
    frozen = case.freeze()
    grant, projection = _projection(case, frozen)
    assert {item.protocol_id: item.definition_receipt_id for item in projection.protocol_targets} == {
        BROWSER: browser.receipt_id, SEARCH: search.receipt_id,
    }
    provider_tool = next(tool for tool in frozen.capability_catalog.tools if tool.name == ADAPTER_NAME)
    assert provider_tool == projection.provider_tool
    assert provider_tool.parameters["properties"]["protocol_id"]["enum"] == [BROWSER, SEARCH]
    assert provider_tool.parameters["properties"]["input"] == {"type": "object"}
    for receipt in (browser, search):
        row = case.state._database.read_one(
            "SELECT status FROM capability_definition_receipts WHERE receipt_id = ?",
            (receipt.receipt_id,),
        )
        assert row["status"] == "promoted"
    results = case.execute(
        frozen, [_call(SEARCH, value={"query": "harness"}), _call(BROWSER, value={"url": "https://example.com"})]
    ).results
    assert [result.status for result in results] == [ToolExecutionStatus.SUCCEEDED] * 2
    assert [call["protocol_id"] for call in case.handler.calls[-2:]] == [SEARCH, BROWSER]
    durable = case.state.capability_disclosures.lookup_invocation_grant(
        invocation_id=grant.invocation_id, llm_name=ADAPTER_NAME
    )
    assert durable.used_count == 2


def test_same_invocation_retry_keeps_original_targets_without_late_disclosure(case):
    case.issue(BROWSER)
    first = case.freeze()
    original, projection = _projection(case, first)
    case.issue(SEARCH)
    retried = case.freeze(first.invocation_id)
    retry_grant, retry_projection = _projection(case, retried)
    assert retry_grant.grant_id == original.grant_id
    assert retry_projection == projection
    assert retried.capability_catalog.tools == first.capability_catalog.tools
    denied = case.execute(retried, [_call(SEARCH)]).results[0]
    assert denied.status == ToolExecutionStatus.DENIED
    assert case.handler.calls == []
    later = case.freeze()
    assert [target.protocol_id for target in _projection(case, later)[1].protocol_targets] == [BROWSER, SEARCH]


@pytest.mark.parametrize("mutation", ["revoked", "exhausted", "expired", "unpromoted", "wrong_scope"])
def test_same_invocation_retry_never_reissues_invalid_frozen_authority(case, mutation):
    receipt = case.issue(BROWSER)
    frozen = case.freeze()
    grant, _ = _projection(case, frozen)
    with case.state._database.transaction() as connection:
        if mutation == "revoked":
            connection.execute("UPDATE capability_invocation_grants SET status = 'revoked' WHERE grant_id = ?", (grant.grant_id,))
        elif mutation == "exhausted":
            connection.execute("UPDATE capability_invocation_grants SET status = 'consumed', used_count = max_uses WHERE grant_id = ?", (grant.grant_id,))
        elif mutation == "expired":
            expired = receipt.issued_at + timedelta(microseconds=1)
            connection.execute("UPDATE capability_definition_receipts SET expires_at = ? WHERE receipt_id = ?", (expired.isoformat(), receipt.receipt_id))
        elif mutation == "unpromoted":
            connection.execute("UPDATE capability_definition_receipts SET status = 'issued' WHERE receipt_id = ?", (receipt.receipt_id,))
        else:
            connection.execute("UPDATE capability_definition_receipts SET origin_run_id = ? WHERE receipt_id = ?", (new_run_id(), receipt.receipt_id))
    retried = case.freeze(frozen.invocation_id)
    assert ADAPTER_ID not in retried.capability_catalog.provider_capability_ids
    assert case.state._database.read_one("SELECT COUNT(*) AS count FROM capability_invocation_grants")["count"] == 1


@pytest.mark.parametrize("arguments", [
    {}, {"protocol_id": "unknown.protocol"}, {"protocol_id": [BROWSER]},
    {"protocol_id": BROWSER, "input": "not an object"},
    {"protocol_id": BROWSER, "unpublished_argument": True},
])
def test_missing_unknown_or_wrong_shape_calls_fail_before_execution(case, arguments):
    case.issue(BROWSER)
    frozen = case.freeze()
    grant, projection = _projection(case, frozen)
    assert list(Draft202012Validator(projection.provider_tool.parameters).iter_errors(arguments))
    result = case.execute(frozen, [ToolCallItem(
        tool_name=ADAPTER_NAME, arguments=arguments, provider_call_id=new_invocation_id()
    )]).results[0]
    assert result.status == ToolExecutionStatus.DENIED
    assert result.error_code == "HUB-CAPABILITY-CATALOG-MISMATCH"
    assert case.handler.calls == []
    assert case.state.capability_disclosures.lookup_invocation_grant(
        invocation_id=grant.invocation_id, llm_name=ADAPTER_NAME
    ).used_count == 0


@pytest.mark.parametrize("wrong_scope", ["run", "thread", "catalog", "self_promote", "expired"])
def test_protocol_receipts_outside_exact_scope_are_not_projected(case, wrong_scope):
    invocation_id = new_invocation_id()
    overrides = {
        "run": {"run_id": new_run_id()},
        "thread": {"logical_work_thread": LogicalWorkThreadRef()},
        "catalog": {"catalog_hash": "f" * 64},
        "self_promote": {"invocation_id": invocation_id},
        "expired": {"ttl": timedelta(microseconds=1)},
    }[wrong_scope]
    case.issue(BROWSER, **overrides)
    frozen = case.freeze(invocation_id)
    assert ADAPTER_ID not in frozen.capability_catalog.provider_capability_ids
    assert frozen.capability_catalog.d3_omissions == (
        {ADAPTER_ID: D3OmissionReason.SAME_INVOCATION} if wrong_scope == "self_promote" else {}
    )
    assert case.state.capability_disclosures.lookup_invocation_grant(
        invocation_id=invocation_id, llm_name=ADAPTER_NAME
    ) is None


@pytest.mark.parametrize("wrong_target", ["cross_scope", "wrong_id", "missing", "self_promote"])
def test_issue_transaction_rejects_mixed_or_unknown_protocol_targets(case, wrong_target):
    anchor = case.issue(BROWSER)
    invocation_id = new_invocation_id()
    second = case.issue(SEARCH, **(
        {"run_id": new_run_id()} if wrong_target == "cross_scope" else
        {"invocation_id": invocation_id} if wrong_target == "self_promote" else {}
    ))
    targets = [
        CapabilityProtocolInvocationTarget(protocol_id=BROWSER, definition_receipt_id=anchor.receipt_id,
                                           protocol_pin=anchor.protocol_pin),
        CapabilityProtocolInvocationTarget(
            protocol_id="wrong.protocol" if wrong_target == "wrong_id" else SEARCH,
            definition_receipt_id="capd2_" + "f" * 32 if wrong_target == "missing" else second.receipt_id,
            protocol_pin=second.protocol_pin.model_copy(update={
                "ref_id": "wrong.protocol" if wrong_target == "wrong_id" else SEARCH}),
        ),
    ]
    projection = build_protocol_invocation_projection(definition=case.adapter, targets=targets)
    with pytest.raises(HubRuntimeError):
        case.state.capability_disclosures.issue_invocation_grant(
            receipt_id=anchor.receipt_id, invocation_id=invocation_id,
            provider_id="channel-a", model_id="model-a", model_generation=11,
            configuration_revision=3, invocation_definition=case.adapter,
            invocation_projection=projection,
        )
    assert case.state._database.read_one("SELECT COUNT(*) AS count FROM capability_invocation_grants")["count"] == 0


def test_repeated_protocol_disclosure_deduplicates_only_equivalent_target(case):
    case.issue(BROWSER)
    case.issue(BROWSER)
    case.issue(SEARCH)
    frozen = case.freeze()
    _, projection = _projection(case, frozen)
    assert [target.protocol_id for target in projection.protocol_targets] == [BROWSER, SEARCH]


def test_protocol_projection_is_bounded_and_pending_targets_remain_eligible(case):
    for index in range(9):
        case.issue(f"example.protocol{index}")
    first = case.freeze()
    assert len(_projection(case, first)[1].protocol_targets) == 8
    later = case.freeze()
    assert "example.protocol8" in {
        target.protocol_id for target in _projection(case, later)[1].protocol_targets
    }


def test_frozen_provider_schema_must_match_the_grant_not_a_broad_adapter(case):
    case.issue(BROWSER)
    frozen = case.freeze()
    broad = frozen.capability_catalog.with_provider_tool_projection(
        capability_id=ADAPTER_ID, tool=case.adapter.to_tool_definition()
    )
    broad_view = frozen.model_copy(update={"capability_catalog": broad})
    result = case.execute(broad_view, [_call(BROWSER)]).results[0]
    assert result.status == ToolExecutionStatus.DENIED
    assert case.handler.calls == []


@pytest.mark.parametrize("mutation", ["unpromoted", "wrong_id", "wrong_scope", "missing", "revoked", "exhausted"])
def test_execution_revalidates_selected_d2_and_durable_grant(case, mutation):
    browser = case.issue(BROWSER)
    search = case.issue(SEARCH)
    frozen = case.freeze()
    grant, _ = _projection(case, frozen)
    context = case.context(frozen, grant=grant)
    with case.state._database.transaction() as connection:
        if mutation == "unpromoted":
            connection.execute("UPDATE capability_definition_receipts SET status = 'issued' WHERE receipt_id = ?", (search.receipt_id,))
        elif mutation == "wrong_id":
            connection.execute("UPDATE capability_definition_receipts SET target_id = ? WHERE receipt_id = ?", (BROWSER, search.receipt_id))
        elif mutation == "wrong_scope":
            connection.execute("UPDATE capability_definition_receipts SET origin_run_id = ? WHERE receipt_id = ?", (new_run_id(), search.receipt_id))
        elif mutation == "missing":
            connection.execute("DELETE FROM capability_definition_receipts WHERE receipt_id = ?", (search.receipt_id,))
        elif mutation == "exhausted":
            connection.execute("UPDATE capability_invocation_grants SET status = 'consumed', used_count = max_uses WHERE grant_id = ?", (grant.grant_id,))
        else:
            connection.execute("UPDATE capability_invocation_grants SET status = 'revoked' WHERE grant_id = ?", (grant.grant_id,))
    assert browser.receipt_id != search.receipt_id
    result = case.execute(frozen, [_call(SEARCH)], actual_context=context).results[0]
    assert result.status == ToolExecutionStatus.DENIED
    assert result.error_code == "HUB-CAPABILITY-IDEMPOTENCY-CONFLICT"
    assert safe_failure_metadata(result.output) == {
        "failure_stage": "invocation_grant",
        "failure_reason": {
            "wrong_id": "definition_invalid", "wrong_scope": "scope_mismatch", "exhausted": "grant_use_limit",
        }.get(mutation, "unknown"),
    }
    assert case.handler.calls == []


@pytest.mark.parametrize("mismatch", ["expired", "other_run_and_expired"])
def test_grant_expiry_is_only_reported_for_the_current_scope(case, mismatch):
    case.issue(BROWSER)
    frozen = case.freeze()
    grant, _ = _projection(case, frozen)
    context = case.context(frozen, grant=grant)
    if mismatch == "other_run_and_expired":
        foreign = grant.model_copy(update={"run_id": new_run_id()})
        context = replace(context, invocation_grants={ADAPTER_NAME: foreign})
    result = case.execute(frozen, [_call(BROWSER)], actual_context=replace(
        context, provider_invocation_admitted_at=grant.expires_at,
    )).results[0]
    assert result.status == ToolExecutionStatus.DENIED
    assert result.error_code == "HUB-CAPABILITY-CATALOG-MISMATCH"
    assert safe_failure_metadata(result.output) == {
        "failure_stage": "invocation_grant",
        "failure_reason": "grant_expired" if mismatch == "expired" else "scope_mismatch",
    }
    assert case.handler.calls == []


def _confirmed_context(case, context, call):
    used = False
    grant = ConfirmationGrant(
        run_id=context.run_id, interaction_id=new_wait_id(), tool_call_id=call.tool_call_id,
        capability_id=ADAPTER_ID, arguments_hash=canonical_json_hash(call.arguments),
        catalog_generation=context.catalog_snapshot.generation,
        catalog_hash=context.catalog_snapshot.catalog_hash,
        work_mode_id=context.work_mode.definition.mode_id,
        control_mode=context.control_mode, session_id=context.session.session_id,
        run_revision=1,
    )

    def consume(request):
        nonlocal used
        matches = (
            not used and request.run_id == grant.run_id
            and request.tool_call_id == grant.tool_call_id
            and request.capability_id == grant.capability_id
            and request.arguments_hash == grant.arguments_hash
        )
        if matches:
            used = True
        return matches

    return replace(context, confirmation_grant=grant, consume_confirmation_grant=consume)


def _resume(case, frozen, context, calls, index):
    prepared = case.executor.reopen_confirmation_batch(
        calls, confirmation_index=index, catalog=frozen.capability_catalog, context=context
    )
    return case.executor.execute_ordered(
        calls, catalog=frozen.capability_catalog, context=context,
        prepared_requests=prepared, prepared_from_index=index,
    )


def test_each_protocol_can_receive_its_own_one_shot_confirmation(case):
    case.issue(BROWSER)
    case.issue(SEARCH)
    frozen = case.freeze()
    case.guard.require_confirmation = True
    calls = [_call(SEARCH), _call(BROWSER)]
    context = case.context(frozen)
    first = case.execute(frozen, calls, actual_context=context)
    assert first.results[0].status == ToolExecutionStatus.CONFIRMATION_REQUIRED
    assert case.handler.calls == []
    case.state.capability_disclosures.revoke_invocation(context.invocation_id)
    confirmed = _confirmed_context(case, context, calls[0])
    second = _resume(case, frozen, confirmed, calls, 0)
    assert [result.status for result in second.results] == [
        ToolExecutionStatus.SUCCEEDED, ToolExecutionStatus.CONFIRMATION_REQUIRED,
    ]
    final = _resume(case, frozen, _confirmed_context(case, context, calls[1]), calls, 1)
    assert [result.status for result in final.results] == [ToolExecutionStatus.SUCCEEDED] * 2
    assert [call["protocol_id"] for call in case.handler.calls] == [SEARCH, BROWSER]
    assert ADAPTER_ID not in case.freeze(context.invocation_id).capability_catalog.provider_capability_ids


def test_confirmation_cannot_authorize_an_originally_skipped_undisclosed_target(case):
    case.issue(BROWSER)
    frozen = case.freeze()
    case.guard.require_confirmation = True
    calls = [_call(BROWSER), _call(SEARCH)]
    context = case.context(frozen)
    first = case.execute(frozen, calls, actual_context=context)
    assert first.results[0].status == ToolExecutionStatus.CONFIRMATION_REQUIRED
    resumed = _resume(case, frozen, _confirmed_context(case, context, calls[0]), calls, 0)
    assert resumed.results[1].status == ToolExecutionStatus.DENIED
    assert resumed.results[1].error_code == "HUB-CAPABILITY-CATALOG-MISMATCH"
    assert [call["protocol_id"] for call in case.handler.calls] == [BROWSER]


@pytest.mark.parametrize("mutation", [
    "revoked", "unpromoted", "target", "target_kind", "run_scope", "thread_scope",
    "catalog_scope", "missing", "expired_before_admission", "missing_admission",
])
def test_confirmation_revalidates_exact_selected_d2_without_reviving_d3(case, mutation):
    case.issue(BROWSER)
    selected = case.issue(SEARCH)
    frozen = case.freeze()
    grant, _ = _projection(case, frozen)
    case.guard.require_confirmation = True
    calls = [_call(SEARCH)]
    context = case.context(frozen)
    initial = case.execute(frozen, calls, actual_context=context)
    assert initial.results[0].status == ToolExecutionStatus.CONFIRMATION_REQUIRED
    case.state.capability_disclosures.revoke_invocation(context.invocation_id)
    with case.state._database.transaction() as connection:
        if mutation in {"revoked", "unpromoted"}:
            status = "revoked" if mutation == "revoked" else "issued"
            connection.execute("UPDATE capability_definition_receipts SET status = ? WHERE receipt_id = ?", (status, selected.receipt_id))
        elif mutation == "target":
            connection.execute("UPDATE capability_definition_receipts SET target_id = ? WHERE receipt_id = ?", (BROWSER, selected.receipt_id))
        elif mutation == "target_kind":
            connection.execute("UPDATE capability_definition_receipts SET target_kind = 'tool', target_id = ?, definition_hash = ? WHERE receipt_id = ?", (ADAPTER_ID, case.adapter.definition_hash, selected.receipt_id))
        elif mutation == "run_scope":
            connection.execute("UPDATE capability_definition_receipts SET origin_run_id = ? WHERE receipt_id = ?", (new_run_id(), selected.receipt_id))
        elif mutation == "thread_scope":
            connection.execute("UPDATE capability_definition_receipts SET logical_work_thread_id = ? WHERE receipt_id = ?", (LogicalWorkThreadRef().thread_id, selected.receipt_id))
        elif mutation == "catalog_scope":
            connection.execute("UPDATE capability_definition_receipts SET catalog_hash = ? WHERE receipt_id = ?", ("f" * 64, selected.receipt_id))
        elif mutation == "missing":
            connection.execute("DELETE FROM capability_definition_receipts WHERE receipt_id = ?", (selected.receipt_id,))
        elif mutation == "expired_before_admission":
            deadline = selected.issued_at + timedelta(microseconds=1)
            assert deadline < context.provider_invocation_admitted_at
            connection.execute("UPDATE capability_definition_receipts SET expires_at = ? WHERE receipt_id = ?", (deadline.isoformat(), selected.receipt_id))
    if mutation == "missing_admission":
        context = replace(context, provider_invocation_admitted_at=None)
    resumed = _resume(case, frozen, _confirmed_context(case, context, calls[0]), calls, 0)
    assert resumed.results[0].status == ToolExecutionStatus.DENIED
    assert "Describe the protocol again" in resumed.results[0].error_message
    assert safe_failure_metadata(resumed.results[0].output) == {
        "failure_stage": "invocation_grant",
        "failure_reason": {
            "target": "definition_invalid", "target_kind": "definition_invalid",
            "run_scope": "scope_mismatch", "thread_scope": "scope_mismatch", "catalog_scope": "scope_mismatch",
            "expired_before_admission": "definition_expired", "missing_admission": "admission_evidence_missing",
        }.get(mutation, "unknown"),
    }
    assert case.handler.calls == []
    row = case.state._database.read_one(
        "SELECT status, used_count FROM capability_invocation_grants WHERE grant_id = ?",
        (grant.grant_id,),
    )
    assert row["status"] == "revoked"
    assert row["used_count"] == 1


def test_confirmation_allows_d2_ttl_expiry_only_after_original_admission(case):
    case.issue(BROWSER)
    selected = case.issue(SEARCH)
    frozen = case.freeze()
    grant, _ = _projection(case, frozen)
    case.guard.require_confirmation = True
    calls = [_call(SEARCH)]
    context = case.context(frozen)
    initial = case.execute(frozen, calls, actual_context=context)
    assert initial.results[0].status == ToolExecutionStatus.CONFIRMATION_REQUIRED
    deadline = context.provider_invocation_admitted_at + timedelta(microseconds=1)
    assert selected.issued_at < deadline < datetime.now(timezone.utc)
    with case.state._database.transaction() as connection:
        connection.execute("UPDATE capability_definition_receipts SET expires_at = ? WHERE receipt_id = ?", (deadline.isoformat(), selected.receipt_id))
    case.state.capability_disclosures.revoke_invocation(context.invocation_id)
    resumed = _resume(case, frozen, _confirmed_context(case, context, calls[0]), calls, 0)
    assert resumed.results[0].status == ToolExecutionStatus.SUCCEEDED
    assert [call["protocol_id"] for call in case.handler.calls] == [SEARCH]
    row = case.state._database.read_one(
        "SELECT status, used_count FROM capability_invocation_grants WHERE grant_id = ?",
        (grant.grant_id,),
    )
    assert row["status"] == "revoked"
    assert row["used_count"] == 1


def test_confirmation_pending_persists_exact_provider_admission(case):
    from core.beichen_hub.agent.runner import AgentRunner
    from core.beichen_hub.contracts import AgentPendingConfirmation

    case.issue(BROWSER)
    frozen = case.freeze()
    case.guard.require_confirmation = True
    calls = [_call(BROWSER)]
    context = case.context(frozen)
    batch = case.execute(frozen, calls, actual_context=context)
    runner = AgentRunner.__new__(AgentRunner)
    runner.config = SimpleNamespace(interaction_timeout_seconds=900)
    pending = runner._confirmation_pending(
        context, calls, batch, session=SimpleNamespace(transcript=[]),
        catalog=frozen.capability_catalog, work_mode=case.work_mode,
        confirmation_index=0, run_revision=1,
        provider_invocation_admitted_at=context.provider_invocation_admitted_at,
    )
    restored = AgentPendingConfirmation.model_validate_json(pending.model_dump_json())
    assert restored.provider_invocation_admitted_at == context.provider_invocation_admitted_at


def test_legacy_single_target_storage_remains_readable_but_new_issue_freeze_and_confirmation_fail_closed(case):
    receipt = case.issue(BROWSER)
    invocation_id = new_invocation_id()
    issued = case.freeze(invocation_id)
    original, _ = _projection(case, issued)
    # Simulate rows persisted by a pre-pin release, not new pinless authority.
    with case.state._database.transaction() as connection:
        connection.execute(
            "UPDATE capability_definition_receipts SET invocation_target_json=NULL, invocation_target_sha256=NULL WHERE receipt_id=?",
            (receipt.receipt_id,),
        )
        connection.execute(
            "UPDATE capability_invocation_grants SET invocation_projection_json=NULL, invocation_projection_sha256=NULL WHERE grant_id=?",
            (original.grant_id,),
        )
    legacy = case.state.capability_disclosures.lookup_invocation_grant(
        invocation_id=invocation_id, llm_name=ADAPTER_NAME,
    )
    assert legacy.grant_id == original.grant_id and legacy.invocation_projection is None
    with pytest.raises(HubRuntimeError, match="exact content-pinned D2 projection"):
        case.state.capability_disclosures.issue_invocation_grant(
            receipt_id=receipt.receipt_id, invocation_id=new_invocation_id(),
            provider_id="channel-a", model_id="model-a", model_generation=11,
            configuration_revision=3, invocation_definition=case.adapter,
        )
    assert case.state._database.read_one("SELECT COUNT(*) AS count FROM capability_invocation_grants")["count"] == 1
    frozen = case.freeze(invocation_id)
    assert ADAPTER_ID not in frozen.capability_catalog.provider_capability_ids
    legacy_view = frozen.model_copy(update={"capability_catalog": case.catalog})
    context = case.context(legacy_view, grant=legacy, invocation_id=invocation_id)
    unknown = case.execute(legacy_view, [_call(SEARCH)], actual_context=context).results[0]
    assert unknown.status == ToolExecutionStatus.DENIED
    case.guard.require_confirmation = True
    calls = [_call(BROWSER)]
    initial = case.execute(legacy_view, calls, actual_context=context)
    assert initial.results[0].status == ToolExecutionStatus.CONFIRMATION_REQUIRED
    resumed = _resume(case, legacy_view, _confirmed_context(case, context, calls[0]), calls, 0)
    assert resumed.results[0].status == ToolExecutionStatus.DENIED
    assert "Describe the protocol again" in resumed.results[0].error_message
    assert case.handler.calls == []


def test_protocol_projection_survives_persistent_restart_and_strict_execution(case):
    case.issue(BROWSER)
    case.issue(SEARCH)
    frozen = case.freeze()
    original, projection = _projection(case, frozen)
    case.state.stop()
    restored = RuntimeStateService(config=case.state.config)
    restored.start()
    executor = CapabilityExecutor(
        registry=case.registry, recorder=_Recorder(), repository=restored.tool_executions
    )
    executor.start()
    try:
        loaded = restored.capability_disclosures.lookup_invocation_grant(
            invocation_id=original.invocation_id, llm_name=ADAPTER_NAME
        )
        assert loaded == original
        assert loaded.invocation_projection == projection
        result = executor.execute_ordered(
            [_call(SEARCH, value={"query": "isolated"})],
            catalog=frozen.capability_catalog, context=case.context(frozen, grant=loaded),
        ).results[0]
        assert result.status == ToolExecutionStatus.SUCCEEDED
    finally:
        executor.stop()
        restored.stop()


def test_corrupt_protocol_projection_checksum_is_denied_before_handler(case):
    case.issue(BROWSER)
    frozen = case.freeze()
    grant, _ = _projection(case, frozen)
    with case.state._database.transaction() as connection:
        connection.execute(
            "UPDATE capability_invocation_grants SET invocation_projection_sha256 = ? WHERE grant_id = ?",
            ("f" * 64, grant.grant_id),
        )
    with pytest.raises(HubRuntimeError):
        case.state.capability_disclosures.lookup_invocation_grant(
            invocation_id=grant.invocation_id, llm_name=ADAPTER_NAME
        )
    result = case.execute(frozen, [_call(BROWSER)], actual_context=case.context(frozen, grant=grant)).results[0]
    assert result.status == ToolExecutionStatus.DENIED
    assert case.handler.calls == []
