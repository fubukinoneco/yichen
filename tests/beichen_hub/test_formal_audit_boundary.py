from __future__ import annotations

from datetime import datetime, timezone
from typing import Any

import pytest

from core.beichen_hub import (
    ActorKind,
    ActorReference,
    ControlMode,
    EventType,
    ExecutionContext,
    HubResponse,
    HubResponseKind,
    InboundEvent,
    MessagePayload,
    ModelRoute,
    OutputDeliveryModality,
    ReplyTarget,
    ResponseDeliveryStatus,
    ResponseTextItem,
    RuntimeStateConfig,
    RuntimeStateService,
    SameActorConfirmationPolicy,
    ScheduledTaskTriggerPayload,
    SessionContext,
    SessionScope,
    SourceContext,
    TextContentPart,
)
from core.beichen_hub.contracts import response_id_for_emission
from core.beichen_hub.contracts import ResponseFormalTaskTerminalItem
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.delivery import ResponseDeliveryService
from core.beichen_hub.experience_journal import (
    ExperienceJournalConfig,
    ExperienceJournalService,
)
from core.beichen_hub.information_control import (
    ExtensionVisibility,
    InformationCategory,
    InformationControlService,
    LegacyInboundEventAdapter,
    TextInformationPart,
    StructuredInformationPart,
    InformationDirection,
)
from core.beichen_hub.information_control.adapters import formal_audit_extensions
from core.beichen_hub.information_control.state import InformationRecordStatus


FORMAL_JOB_ID = "xjob-formal-audit-1"
FORMAL_INSTANCE_ID = "formal-analysis-v1"
FORMAL_MODULE_ID = "xingshi_graph"
FORMAL_SOURCE_ADAPTER = "xingshi_formal"
FORMAL_POLICIES = {
    "memory_policy": "audit_only",
    "context_policy": "formal_input_only",
    "tool_policy": "formal_no_tools",
    "formal_job_id": FORMAL_JOB_ID,
}


def _formal_event(
    *,
    body: str = "formal body",
    adapter: str = FORMAL_SOURCE_ADAPTER,
    instance_id: str = FORMAL_INSTANCE_ID,
    module_id: str | None = FORMAL_MODULE_ID,
    source_metadata: dict[str, Any] | None = None,
    event_type: EventType = EventType.SCHEDULED_TASK_TRIGGER,
    actor_kind: ActorKind = ActorKind.SERVICE,
    session_scope: SessionScope = SessionScope.INTERNAL,
    session_external_id: str = FORMAL_JOB_ID,
) -> InboundEvent:
    timestamp = datetime(2026, 9, 1, 1, 0, tzinfo=timezone.utc)
    metadata = dict(FORMAL_POLICIES)
    if source_metadata is not None:
        metadata.update(source_metadata)
    payload = (
        ScheduledTaskTriggerPayload(
            schedule_id="sched_0123456789abcdef0123456789abcdef",
            scheduled_for=timestamp,
            content=[TextContentPart(text=body)],
        )
        if event_type == EventType.SCHEDULED_TASK_TRIGGER
        else MessagePayload(content=[TextContentPart(text=body)])
    )
    return InboundEvent(
        deduplication_key=f"formal-audit:{event_type.value}:{body[:16]}",
        event_type=event_type,
        occurred_at=timestamp,
        source=SourceContext(
            adapter=adapter,
            instance_id=instance_id,
            module_id=module_id,
            external_event_id="formal-audit-external-1",
            metadata=metadata,
        ),
        actor=ActorReference(
            kind=actor_kind,
            external_id="formal-service" if actor_kind == ActorKind.SERVICE else "person-1",
            display_name="Xingshi Formal Analysis",
        ),
        session=SessionContext(
            session_id="formal-audit-session-1",
            scope=session_scope,
            external_id=session_external_id,
            thread_id="formal-step-1",
        ),
        reply_target=ReplyTarget(
            adapter=adapter,
            instance_id=instance_id,
            address={"job_id": FORMAL_JOB_ID},
        ),
        execution=ExecutionContext(
            control_mode=ControlMode.PROJECT,
            model_route=ModelRoute(
                channel_id="formal-channel",
                model_id="formal-model",
            ),
        ),
        payload=payload,
        metadata={"formal_analysis": True},
    )


def _formal_extension(information):
    extensions = tuple(
        extension
        for extension in information.extensions
        if extension.namespace == "beichen.xingshi"
        and extension.type_name == "formal_audit"
    )
    assert len(extensions) == 1
    return extensions[0]


def _assert_formal_audit_only(information, *, derived: bool = False) -> None:
    extension = _formal_extension(information)
    assert extension.version == "1"
    assert extension.visibility == ExtensionVisibility.FACT_ONLY
    assert extension.value == {"job_id": FORMAL_JOB_ID}
    if derived:
        assert all(
            not (
                item.namespace == "beichen.connector"
                and item.type_name == "inbound_handling"
            )
            for item in information.extensions
        )
        assert all(
            "main_prompt_eligible" not in item.value
            for item in information.extensions
        )


def _register_and_prepare(information, runtime_state, event: InboundEvent, lease_id: str):
    submitted = runtime_state.run_repository.register_event(
        event,
        scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    runtime_state.run_repository.claim_for_execution(
        submitted.run_id,
        generation=1,
        lease_id=lease_id,
    )
    return submitted, information.prepare_inbound(event, submitted.run_id)


def test_formal_scheduled_event_preserves_70k_text_in_m01(tmp_path) -> None:
    body = "x" * 70_000
    event = _formal_event(body=body)
    assert event.source.adapter == "xingshi_formal"
    assert event.source.instance_id == "formal-analysis-v1"
    assert event.source.module_id == "xingshi_graph"
    assert event.source.metadata["memory_policy"] == "audit_only"
    assert event.source.metadata["context_policy"] == "formal_input_only"
    assert event.source.metadata["tool_policy"] == "formal_no_tools"
    assert event.source.metadata["formal_job_id"] == event.session.external_id
    assert event.actor.kind == ActorKind.SERVICE
    assert event.session.scope == SessionScope.INTERNAL
    normalized = LegacyInboundEventAdapter().adapt(event)

    assert normalized.category == InformationCategory.AUTOMATION_WAKEUP
    assert normalized.path.ingress_domain.value == "system_internal"
    assert normalized.path.stable_endpoint == "module:xingshi_graph"
    assert normalized.path.activity_scope == f"activity:{FORMAL_JOB_ID}"
    assert len(normalized.content) == 1
    assert isinstance(normalized.content[0], TextInformationPart)
    assert normalized.content[0].text == body
    _assert_formal_audit_only(normalized)

    runtime_state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    journal = ExperienceJournalService(
        config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal"))
    )
    runtime_state.start()
    journal.start()
    try:
        information = InformationControlService(runtime_state.information_control, journal)
        information.start()
        submitted, prepared = _register_and_prepare(
            information,
            runtime_state,
            event,
            "lease-formal-audit-large",
        )

        assert prepared.record.status == InformationRecordStatus.JOURNALED
        assert prepared.final_information.content[0].text == body
        _assert_formal_audit_only(prepared.final_information)
        entry = journal.page(limit=10).items[0]
        snapshot = entry.envelope.content.inline_snapshot
        assert snapshot["content"][0]["text"] == body
        stored = runtime_state.information_control.query(event_id=event.event_id)
        assert stored is not None
        assert stored.status == InformationRecordStatus.JOURNALED
        assert stored.final_information is not None
        assert stored.final_information.final_hash == prepared.final_information.final_hash
    finally:
        journal.stop()
        runtime_state.stop()


@pytest.mark.parametrize(
    ("case", "changes"),
    [
        ("source", {"adapter": "other_source"}),
        ("instance", {"instance_id": "formal-analysis-v2"}),
        ("module", {"module_id": "other_module"}),
        ("job", {"source_metadata": {"formal_job_id": "xjob-other"}}),
        (
            "human",
            {
                "event_type": EventType.MESSAGE,
                "actor_kind": ActorKind.USER,
                "session_scope": SessionScope.DIRECT,
            },
        ),
    ],
)
def test_formal_audit_marker_requires_exact_internal_scheduled_provenance(
    case: str,
    changes: dict[str, Any],
) -> None:
    event = _formal_event(**changes)
    normalized = LegacyInboundEventAdapter().adapt(event)

    assert not any(
        extension.namespace == "beichen.xingshi"
        and extension.type_name == "formal_audit"
        for extension in normalized.extensions
    ), case
    assert formal_audit_extensions(normalized) == ()


def test_formal_audit_marker_propagates_through_service_boundaries(tmp_path) -> None:
    runtime_state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    journal = ExperienceJournalService(
        config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal"))
    )
    runtime_state.start()
    journal.start()
    try:
        delivery = ResponseDeliveryService(runtime_state.response_outbox)
        information = InformationControlService(
            runtime_state.information_control,
            journal,
        )
        delivery.bind_result_observer(information.record_response_delivery_result)
        information.start()

        event = _formal_event()
        submitted, prepared = _register_and_prepare(
            information,
            runtime_state,
            event,
            "lease-formal-audit-flow",
        )
        assert prepared.model_visible_information is None
        _assert_formal_audit_only(prepared.final_information)

        lifecycle = information.record_lifecycle_information(
            event=event,
            run_id=submitted.run_id,
            event_name="formal_audit_boundary",
            observed_at=datetime(2026, 9, 1, 1, 1, tzinfo=timezone.utc),
            data={"job_id": FORMAL_JOB_ID},
            idempotency_key="formal-audit:lifecycle:1",
            step_id="formal-step-1",
        )
        thought = information.record_model_thought(
            event=event,
            run_id=submitted.run_id,
            invocation_id="formal-invocation-1",
            reasoning="provider-exposed formal reasoning",
            provider_channel_id="formal-channel",
            provider_model_id="formal-model",
        )
        assert thought is not None
        _assert_formal_audit_only(lifecycle, derived=True)
        _assert_formal_audit_only(thought, derived=True)

        response = HubResponse(
            response_id=response_id_for_emission(submitted.run_id, "formal-audit:delivered"),
            run_id=submitted.run_id,
            inbound_event_id=event.event_id,
            sequence=1,
            kind=HubResponseKind.FINAL,
            reply_target=event.reply_target,
            items=[ResponseTextItem(text="formal delivered")],
        )
        delivery.publish(response, emission_key="formal-audit:delivered")
        leased = delivery.claim_any(consumer_id="formal-audit-delivery")
        assert leased is not None
        delivered = delivery.ack(
            response.response_id,
            consumer_id=leased.consumer_id,
            lease_id=leased.lease_id,
            output_modality=OutputDeliveryModality.TEXT,
        )
        assert delivered.status == ResponseDeliveryStatus.DELIVERED
        outbound_record = runtime_state.information_control.query(
            response_id=response.response_id
        )
        assert outbound_record is not None
        assert outbound_record.status == InformationRecordStatus.JOURNALED
        assert outbound_record.final_information is not None
        _assert_formal_audit_only(outbound_record.final_information, derived=True)

        dead_letter_response = HubResponse(
            response_id=response_id_for_emission(
                submitted.run_id,
                "formal-audit:dead-letter",
            ),
            run_id=submitted.run_id,
            inbound_event_id=event.event_id,
            sequence=2,
            kind=HubResponseKind.FINAL,
            reply_target=event.reply_target,
            items=[ResponseTextItem(text="formal dead letter")],
        )
        delivery.publish(dead_letter_response, emission_key="formal-audit:dead-letter")
        dead_letter_lease = delivery.claim_any(consumer_id="formal-audit-dead-letter")
        assert dead_letter_lease is not None
        dead_letter = delivery.nack(
            dead_letter_response.response_id,
            consumer_id=dead_letter_lease.consumer_id,
            lease_id=dead_letter_lease.lease_id,
            retryable=False,
            error_code="formal.audit.delivery_failed",
        )
        assert dead_letter.status == ResponseDeliveryStatus.DEAD_LETTER
        dead_letter_record = runtime_state.information_control.query(
            information_id=f"delivery-dead-letter:{dead_letter_response.response_id}"
        )
        assert dead_letter_record is not None
        assert dead_letter_record.status == InformationRecordStatus.JOURNALED
        assert dead_letter_record.final_information is not None
        _assert_formal_audit_only(dead_letter_record.final_information, derived=True)

        for final in (
            lifecycle,
            thought,
            outbound_record.final_information,
            dead_letter_record.final_information,
        ):
            assert final is not None
            stored = runtime_state.information_control.query(
                information_id=final.information_id
            )
            assert stored is not None
            assert stored.status == InformationRecordStatus.JOURNALED
    finally:
        journal.stop()
        runtime_state.stop()


def _formal_terminal_response(event: InboundEvent, run_id: str) -> HubResponse:
    return HubResponse(
        response_id=response_id_for_emission(run_id, "formal-audit:sealed"),
        run_id=run_id, inbound_event_id=event.event_id, sequence=1,
        kind=HubResponseKind.FINAL, reply_target=event.reply_target,
        items=[ResponseFormalTaskTerminalItem(
            beichen_run_id=run_id, formal_run_id="formal-run-1",
            formal_step_id="formal-step-1", proposal_sha256="a" * 64,
        )],
    )


def test_typed_formal_terminal_delivery_is_internal_audit_and_replays_after_restart(tmp_path):
    runtime_state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
    journal = ExperienceJournalService(config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal")))
    runtime_state.start()
    journal.start()
    observed = []
    try:
        information = InformationControlService(runtime_state.information_control, journal)
        information.bind_final_information_observer(lambda final, event_id: observed.append((final, event_id)), strict=True)
        information.start()
        delivery = ResponseDeliveryService(runtime_state.response_outbox)
        delivery.bind_result_observer(information.record_response_delivery_result)
        event = _formal_event(source_metadata={"tool_policy": "formal_long_task"})
        submitted, inbound = _register_and_prepare(information, runtime_state, event, "lease-typed-formal")
        assert inbound.model_visible_information is None
        response = _formal_terminal_response(event, submitted.run_id)
        delivery.publish(response, emission_key="formal-audit:sealed")
        leased = delivery.claim_any(consumer_id="typed-formal-audit")
        assert leased is not None
        result = delivery.ack(response.response_id, consumer_id=leased.consumer_id, lease_id=leased.lease_id)
        assert result.status == ResponseDeliveryStatus.DELIVERED
        record = runtime_state.information_control.query(response_id=response.response_id)
        assert record is not None and record.status == InformationRecordStatus.JOURNALED
        final = record.final_information
        assert final is not None
        _assert_formal_audit_only(final, derived=True)
        assert final.direction == InformationDirection.OUTBOUND
        assert final.path.ingress_domain.value == "system_internal"
        assert final.category == InformationCategory.SYSTEM_NOTIFICATION
        assert len(final.content) == 1 and isinstance(final.content[0], StructuredInformationPart)
        part = final.content[0]
        assert part.content_type == "beichen.xingshi.formal_task_terminal.v1"
        assert part.data == {"beichen_run_id": submitted.run_id, "formal_run_id": "formal-run-1",
                             "formal_step_id": "formal-step-1", "proposal_sha256": "a" * 64,
                             "finish_sealed": True, "business_committed": False}
        assert observed[-1][0].final_hash == final.final_hash
        entries = [entry for entry in journal.page(limit=20).items
                   if entry.envelope.content.inline_snapshot.get("information_id") == str(response.response_id)]
        assert len(entries) == 1
        snapshot = entries[0].envelope.content.inline_snapshot
        assert snapshot["direction"] == "outbound"
        assert snapshot["content"][0]["kind"] == "structured"
        assert information.record_delivered_response(result).final_information.final_hash == final.final_hash
        journal.stop()
        runtime_state.stop()
        runtime_state.start()
        journal.start()
        restored_delivery = ResponseDeliveryService(runtime_state.response_outbox).inspect(response.response_id)
        assert isinstance(restored_delivery.response.items[0], ResponseFormalTaskTerminalItem)
        information = InformationControlService(runtime_state.information_control, journal)
        information.start()
        assert information.record_delivered_response(restored_delivery).final_information.final_hash == final.final_hash
        restored = runtime_state.information_control.query(response_id=response.response_id)
        _assert_formal_audit_only(restored.final_information, derived=True)
        assert len([entry for entry in journal.page(limit=20).items
                    if entry.envelope.content.inline_snapshot.get("information_id") == str(response.response_id)]) == 1
    finally:
        journal.stop()
        runtime_state.stop()


@pytest.mark.parametrize("changes", [
    {"adapter": "other_source"}, {"instance_id": "formal-analysis-v2"},
    {"module_id": "other_module"}, {"source_metadata": {"memory_policy": "normal"}},
    {"event_type": EventType.MESSAGE, "actor_kind": ActorKind.USER, "session_scope": SessionScope.DIRECT},
    {"response_fault": "target_job"}, {"response_fault": "target_adapter"}, {"response_fault": "seal_run"},
])
def test_typed_formal_terminal_is_rejected_for_non_formal_sources(tmp_path, changes):
    runtime_state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
    journal = ExperienceJournalService(config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal")))
    runtime_state.start()
    journal.start()
    try:
        information = InformationControlService(runtime_state.information_control, journal)
        information.start()
        fault = changes.get("response_fault")
        event = _formal_event(**{key: value for key, value in changes.items() if key != "response_fault"})
        submitted, _ = _register_and_prepare(information, runtime_state, event, "lease-reject-typed")
        response = _formal_terminal_response(event, submitted.run_id)
        if fault == "target_job":
            response = response.model_copy(update={"reply_target": response.reply_target.model_copy(update={"address": {"job_id": "another-job"}})})
        elif fault == "target_adapter":
            response = response.model_copy(update={"reply_target": response.reply_target.model_copy(update={"adapter": "other_source"})})
        elif fault == "seal_run":
            response = response.model_copy(update={"items": [response.items[0].model_copy(update={"beichen_run_id": "run_" + "9" * 32})]})
        delivery = ResponseDeliveryService(runtime_state.response_outbox)
        delivery.publish(response, emission_key="formal-audit:sealed")
        leased = delivery.claim_any(consumer_id="rejected-typed")
        assert leased is not None
        result = delivery.ack(response.response_id, consumer_id=leased.consumer_id, lease_id=leased.lease_id)
        with pytest.raises(ValueError, match="matching internal formal source"):
            information.record_delivered_response(result)
        assert runtime_state.information_control.query(response_id=response.response_id) is None
        assert not [entry for entry in journal.page(limit=20).items
                    if entry.envelope.content.inline_snapshot.get("information_id") == str(response.response_id)]
    finally:
        journal.stop()
        runtime_state.stop()
