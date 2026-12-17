from __future__ import annotations

from datetime import datetime, timezone
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    HubResponse,
    HubResponseKind,
    OutputDeliveryModality,
    ResponseDeliveryStatus,
    ResponseTextItem,
    RuntimeStateConfig,
    RuntimeStateService,
    SameActorConfirmationPolicy,
)
from core.beichen_hub.contracts import response_id_for_emission, utc_now
from core.beichen_hub.errors import HUB_STATE_DATABASE_FAILED, HubRuntimeError
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.connectors import (
    ConnectorRuntimeBridge,
    NapCatQQConnector,
    NapCatQQSettings,
    NapCatReplyConfig,
)
from core.beichen_hub.delivery import ResponseDeliveryService
from core.beichen_hub.experience_journal import (
    ExperienceJournalConfig,
    ExperienceJournalService,
)
from core.beichen_hub.experience_journal.errors import HUB_EXPERIENCE_DATABASE_FAILED
from core.beichen_hub.information_control import (
    GovernanceProjection,
    HostIdentityProjectionPort,
    IdentityProjection,
    InformationCategory,
    InformationControlService,
    InformationDirection,
    ProjectionEvidence,
    ProjectionStatus,
    StructuredInformationPart,
)
from core.beichen_hub.information_control.state import InformationRecordStatus
from core.beichen_hub.information_control.adapters import LegacyHubResponseAdapter
from core.beichen_hub.information_control.self_identity import BEICHEN_SELF_PERSON_ID
from core.beichen_hub.command_router import CommandRoutingProcessor
from core.beichen_hub.sidecar_application import (
    _record_cognition_recovery_information,
)

from .runtime_factories import message_event


@pytest.mark.parametrize("self_echo, mapped", [(True, True), (True, False), (False, True)])
def test_registered_beichen_self_sender_is_journaled_without_governance_or_reply(
    tmp_path, self_echo: bool, mapped: bool,
) -> None:
    class Bridge:
        def __init__(self) -> None:
            self.calls = []

        def request(self, run_id, operation, payload):
            self.calls.append((run_id, operation, payload))
            if not mapped:
                return {"status": "unresolved"}
            group = "PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP"
            return {
                "status": "resolved", "account_key": "exact-account", "record_id": BEICHEN_SELF_PERSON_ID,
                "person_id": BEICHEN_SELF_PERSON_ID, "permission_group_id": group, "revision": 1,
                "person_profile": {
                    "record_id": BEICHEN_SELF_PERSON_ID, "person_id": BEICHEN_SELF_PERSON_ID,
                    "permission_group_id": group, "revision": 1, "occurred_week": "system_bootstrap",
                    "objective_identity_attributes": {"display_name": "北辰"},
                    "channel_identity_index": {"exact-account": "30003"},
                    "objective_relationships": [], "subjective_relationships": [], "subjective_affinity": 0,
                    "knowledge_and_experiences": [], "long_term_summary": "通信身份",
                    "person_relationships": [], "temporary_notes": "我自己",
                },
            }

    class NoGovernance:
        def project_governance(self, request):
            raise AssertionError("a self account must not project human authority")

    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
    journal = ExperienceJournalService(config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal")))
    bridge = Bridge()
    connector = NapCatQQConnector(settings=NapCatQQSettings())
    event = ConnectorRuntimeBridge().to_inbound_event(connector.information_from_onebot_event({
        "post_type": "message", "message_type": "private", "message_id": 90,
        "user_id": 30003, "self_id": 30003 if self_echo else 40004,
        "sender": {"user_id": 30003, "nickname": "not authentication evidence"},
        "message": [{"type": "text", "data": {"text": "self-communication test"}}],
    }))
    state.start()
    journal.start()
    try:
        service = InformationControlService(
            state.information_control, journal, identity_port=HostIdentityProjectionPort(bridge),
            governance_port=NoGovernance(),
        )
        service.start()
        submitted = state.run_repository.register_event(
            event, scheduling_key=scheduling_key_for_event(event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        state.run_repository.claim_for_execution(submitted.run_id, generation=1, lease_id="self-echo")
        prepared = service.prepare_inbound(event, submitted.run_id)
        assert prepared.record.status == InformationRecordStatus.JOURNALED
        assert len(bridge.calls) == 1
        assert bridge.calls[0][2]["channel_account_id"] == "30003"
        assert prepared.final_information.path.stable_endpoint == ("qq:30003" if self_echo else "qq:40004")
        assert prepared.final_information.identity.canonical_subject_id == (
            BEICHEN_SELF_PERSON_ID if mapped else None
        )
        assert prepared.final_information.identity.canonical_display_name == ("我自己" if mapped else None)
        assert prepared.final_information.governance.status == ProjectionStatus.NOT_REQUESTED
        if self_echo:
            assert not event.direct_user_interaction and prepared.model_visible_information is None
        else:
            assert prepared.model_visible_information is not None
        assert CommandRoutingProcessor._is_silent_event(SimpleNamespace(
            trigger_event=event, model_visible_information=prepared.model_visible_information,
        ))
    finally:
        journal.stop()
        state.stop()


def test_received_and_sent_boundaries_are_durable_before_projection(tmp_path) -> None:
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
        information.bind_delivered_source(
            lambda: delivery.list_delivered(limit=100)
        )
        information.start()

        event = message_event("information-service-boundary")
        submitted = runtime_state.run_repository.register_event(
            event,
            scheduling_key=scheduling_key_for_event(event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        admitted = runtime_state.information_control.query(event_id=event.event_id)
        assert admitted is not None
        assert admitted.status == InformationRecordStatus.ADMITTED
        assert admitted.boundary_at is None
        with pytest.raises(HubRuntimeError):
            information.project_journaled_root(event.event_id, submitted.run_id)

        claimed_run = runtime_state.run_repository.claim_for_execution(
            submitted.run_id,
            generation=1,
            lease_id="lease-information-service",
        )
        prepared = information.prepare_inbound(event, submitted.run_id)
        assert prepared.record.status == InformationRecordStatus.JOURNALED
        assert prepared.final_information.received_at == claimed_run.state.started_at
        assert prepared.model_visible_information.boundary_at == (
            claimed_run.state.started_at
        )
        assert prepared.record.journal_receipt is not None
        assert information.project_journaled_root(event.event_id, submitted.run_id) == prepared.model_visible_information
        with pytest.raises(HubRuntimeError):
            information.project_journaled_root(event.event_id, "unrelated-run")
        assert information.prepare_inbound(event, submitted.run_id).record == (
            prepared.record
        )

        emission_key = "final:information-service"
        response = HubResponse(
            response_id=response_id_for_emission(submitted.run_id, emission_key),
            run_id=submitted.run_id,
            inbound_event_id=event.event_id,
            sequence=1,
            kind=HubResponseKind.FINAL,
            reply_target=event.reply_target,
            items=[ResponseTextItem(text="已经处理完成。")],
        )
        delivery.publish(response, emission_key=emission_key)
        leased = delivery.claim_any(consumer_id="test-delivery")
        assert leased is not None
        delivered = delivery.ack(
            response.response_id,
            consumer_id="test-delivery",
            lease_id=leased.lease_id,
            output_modality=OutputDeliveryModality.TEXT_AND_VOICE,
        )
        assert delivered.sent_at is not None
        assert delivered.terminal_at == delivered.sent_at
        assert (
            delivery.inspect(response.response_id).output_modality
            == OutputDeliveryModality.TEXT_AND_VOICE
        )

        outbound = information.record_delivered_response(delivered)
        assert outbound is not None
        assert outbound.record.status == InformationRecordStatus.JOURNALED
        assert outbound.final_information.sent_at == delivered.sent_at
        assert outbound.final_information.actor.display_name_snapshot == "我"
        assert outbound.final_information.experience_order > (
            prepared.final_information.experience_order
        )
        assert outbound.record.journal_receipt is not None
        assert outbound.final_information.extensions[-1].value == {
            "note": "语音、文字同时回复",
            "input_modality": None,
            "output_modalities": ["text", "voice"],
        }
    finally:
        journal.stop()
        runtime_state.stop()


def test_silent_napcat_input_is_journaled_without_identity_governance_or_mvi(
    tmp_path,
) -> None:
    class CountingIdentityPort:
        def __init__(self) -> None:
            self.calls = []

        def resolve_identity(self, request):
            self.calls.append(request)
            raise AssertionError("silent QQ input must not query identity")

    class CountingGovernancePort:
        def __init__(self) -> None:
            self.calls = []

        def project_governance(self, request):
            self.calls.append(request)
            raise AssertionError("silent QQ input must not query governance")

    runtime_state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    journal = ExperienceJournalService(
        config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal"))
    )
    identity_port = CountingIdentityPort()
    governance_port = CountingGovernancePort()
    runtime_state.start()
    journal.start()
    try:
        connector = NapCatQQConnector(
            settings=NapCatQQSettings(
                reply=NapCatReplyConfig(refused_qq_ids=["20002"])
            )
        )
        event = ConnectorRuntimeBridge().to_inbound_event(
            connector.information_from_onebot_event(
                {
                    "post_type": "message",
                    "message_type": "group",
                    "message_id": 501,
                    "group_id": 10001,
                    "user_id": 20002,
                    "self_id": 30003,
                    "sender": {"user_id": 20002, "card": "Tester"},
                    "message": [
                        {"type": "at", "data": {"qq": "30003"}},
                        {"type": "text", "data": {"text": "answer me"}},
                    ],
                }
            )
        )
        information = InformationControlService(
            runtime_state.information_control,
            journal,
            identity_port=identity_port,
            governance_port=governance_port,
        )
        information.start()

        submitted = runtime_state.run_repository.register_event(
            event,
            scheduling_key=scheduling_key_for_event(event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        runtime_state.run_repository.claim_for_execution(
            submitted.run_id,
            generation=1,
            lease_id="lease-information-silent-qq",
        )
        prepared = information.prepare_inbound(event, submitted.run_id)

        assert prepared.final_information.category == InformationCategory.HUMAN_MESSAGE
        assert prepared.final_information.identity.status == ProjectionStatus.NOT_REQUESTED
        assert prepared.final_information.governance.status == (
            ProjectionStatus.NOT_REQUESTED
        )
        assert prepared.model_visible_information is None
        with pytest.raises(HubRuntimeError):
            information.project_journaled_root(event.event_id, submitted.run_id)
        assert identity_port.calls == []
        assert governance_port.calls == []
        assert prepared.final_information.extensions[0].value == {
            "main_prompt_eligible": False,
            "annotations": [
                {
                    "code": "reply_trigger_suppressed",
                    "note": "已拒收",
                    "reason": "qq_refused_id",
                    "policy_revision": "napcat.reply-decision@1",
                }
            ],
        }
        stored = journal.page(limit=10).items[0]
        assert stored.envelope.content.inline_snapshot["extensions"][0]["value"] == {
            "main_prompt_eligible": False,
            "annotations": [
                {
                    "code": "reply_trigger_suppressed",
                    "note": "已拒收",
                    "reason": "qq_refused_id",
                    "policy_revision": "napcat.reply-decision@1",
                }
            ],
        }
    finally:
        journal.stop()
        runtime_state.stop()


def test_governance_query_requires_resolved_identity_permission_group(tmp_path) -> None:
    class IdentityPort:
        def __init__(self) -> None:
            self.calls = []

        def resolve_identity(self, request):
            self.calls.append(request)
            return IdentityProjection(
                status=ProjectionStatus.RESOLVED,
                revision="identity-test:v1",
                evidence=(
                    ProjectionEvidence(
                        provider="test.identity",
                        evidence_id=request.actor.channel_account_id,
                    ),
                ),
                canonical_subject_id=f"person:{request.actor.channel_account_id}",
                permission_group_id=(
                    "group:known"
                    if request.actor.channel_account_id == "with-group"
                    else None
                ),
            )

    class GovernancePort:
        def __init__(self) -> None:
            self.calls = []

        def project_governance(self, request):
            self.calls.append(request)
            return GovernanceProjection(
                status=ProjectionStatus.RESOLVED,
                revision="governance-test:v1",
                evidence=(
                    ProjectionEvidence(
                        provider="test.governance",
                        evidence_id=request.identity.permission_group_id or "missing",
                    ),
                ),
                administrative_identity=False,
            )

    runtime_state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    journal = ExperienceJournalService(
        config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal"))
    )
    identity_port = IdentityPort()
    governance_port = GovernancePort()
    runtime_state.start()
    journal.start()
    try:
        information = InformationControlService(
            runtime_state.information_control,
            journal,
            identity_port=identity_port,
            governance_port=governance_port,
        )
        information.start()

        def prepare(deduplication_key: str, actor_id: str):
            event = message_event(deduplication_key, actor_id=actor_id)
            submitted = runtime_state.run_repository.register_event(
                event,
                scheduling_key=scheduling_key_for_event(event),
                confirmation_policy=SameActorConfirmationPolicy(),
            )
            runtime_state.run_repository.claim_for_execution(
                submitted.run_id,
                generation=1,
                lease_id=f"lease-{actor_id}",
            )
            return submitted, information.prepare_inbound(event, submitted.run_id)

        without_group_run, without_group = prepare(
            "information-service-no-group",
            "without-group",
        )
        with_group_run, with_group = prepare(
            "information-service-with-group",
            "with-group",
        )

        assert without_group.model_visible_information is not None
        assert without_group.final_information.governance.status == (
            ProjectionStatus.NOT_REQUESTED
        )
        assert with_group.model_visible_information is not None
        assert with_group.final_information.governance.status == ProjectionStatus.RESOLVED
        assert [request.run_id for request in identity_port.calls] == [
            without_group_run.run_id,
            with_group_run.run_id,
        ]
        assert len(governance_port.calls) == 1
        assert governance_port.calls[0].identity.permission_group_id == "group:known"
    finally:
        journal.stop()
        runtime_state.stop()


def test_lifecycle_information_is_a_durable_idempotent_internal_experience(
    tmp_path,
) -> None:
    runtime_state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    journal = ExperienceJournalService(
        config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal"))
    )
    runtime_state.start()
    journal.start()
    try:
        information = InformationControlService(
            runtime_state.information_control,
            journal,
        )
        information.start()
        event = message_event("information-service-lifecycle")
        submitted = runtime_state.run_repository.register_event(
            event,
            scheduling_key=scheduling_key_for_event(event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        claimed = runtime_state.run_repository.claim_for_execution(
            submitted.run_id,
            generation=1,
            lease_id="lease-information-lifecycle",
        )
        information.prepare_inbound(event, submitted.run_id)
        observed_at = utc_now()

        first = information.record_lifecycle_information(
            event=event,
            run_id=submitted.run_id,
            event_name="model_result_unknown",
            observed_at=observed_at,
            data={"effect_status": "unknown", "run_revision": claimed.state.revision},
            idempotency_key=f"lifecycle:{submitted.run_id}:unknown:1",
            step_id="invocation-unknown-1",
        )
        replay = information.record_lifecycle_information(
            event=event,
            run_id=submitted.run_id,
            event_name="model_result_unknown",
            observed_at=observed_at,
            data={"effect_status": "unknown", "run_revision": claimed.state.revision},
            idempotency_key=f"lifecycle:{submitted.run_id}:unknown:1",
            step_id="invocation-unknown-1",
        )

        assert first == replay
        assert first.observed_at == observed_at
        assert first.runtime.run_id == submitted.run_id
        assert first.runtime.step_id == "invocation-unknown-1"
        stored = runtime_state.information_control.query(
            information_id=first.information_id
        )
        assert stored is not None
        assert stored.status == InformationRecordStatus.JOURNALED
        assert stored.journal_receipt is not None
    finally:
        journal.stop()
        runtime_state.stop()


def test_repair_evidence_import_is_idempotent_canonical_m01_information(
    tmp_path,
) -> None:
    runtime_state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    journal = ExperienceJournalService(
        config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal"))
    )
    runtime_state.start()
    journal.start()
    try:
        information = InformationControlService(
            runtime_state.information_control,
            journal,
        )
        observed = []
        information.bind_final_information_observer(
            lambda final, event_id: observed.append((final, event_id))
        )
        information.start()
        payload = {
            "sequence": 1,
            "evidence_id": "repair-request-1:user",
            "request_id": "repair-request-1",
            "person_id": "person-1",
            "session_id": "repair-session-1",
            "source_instance_id": "beichen-global",
            "activity_scope": "conversation:repair-a1",
            "actor_external_id": "person-1",
            "role": "user",
            "kind": "user_message",
            "text": "请检查记忆库。",
            "code": None,
            "occurred_at_unix_ms": 1_700_000_000_000,
        }

        first = information.record_repair_evidence(**payload)
        replay = information.record_repair_evidence(**payload)

        assert replay == first
        assert first.category == InformationCategory.REPAIR_EVENT
        assert first.direction == InformationDirection.INTERNAL
        assert first.observed_at == datetime.fromtimestamp(
            1_700_000_000, tz=timezone.utc
        )
        assert first.actor.channel_account_id == "beichen.recovery.repair_shell"
        assert len(first.content) == 1
        content = first.content[0]
        assert isinstance(content, StructuredInformationPart)
        assert content.content_type == "beichen.recovery.repair_evidence"
        assert content.data["repair_entry_id"] == "repair-request-1:user"
        stored = runtime_state.information_control.query(
            information_id=first.information_id
        )
        assert stored is not None
        assert stored.status == InformationRecordStatus.JOURNALED
        assert stored.journal_receipt is not None
        assert [event_id for _, event_id in observed] == [
            "repair-request-1:user",
            "repair-request-1:user",
        ]
    finally:
        journal.stop()
        runtime_state.stop()


def test_provider_exposed_thought_is_optional_structured_and_journaled(
    tmp_path,
) -> None:
    runtime_state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    journal = ExperienceJournalService(
        config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal"))
    )
    runtime_state.start()
    journal.start()
    try:
        information = InformationControlService(
            runtime_state.information_control,
            journal,
        )
        information.start()
        event = message_event("information-service-thought")
        submitted = runtime_state.run_repository.register_event(
            event,
            scheduling_key=scheduling_key_for_event(event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        runtime_state.run_repository.claim_for_execution(
            submitted.run_id,
            generation=1,
            lease_id="lease-information-thought",
        )
        information.prepare_inbound(event, submitted.run_id)
        source_only = journal.page(limit=100)
        assert len(source_only.items) == 1

        assert information.record_model_thought(
            event=event,
            run_id=submitted.run_id,
            invocation_id="invocation-thought-empty",
            reasoning=None,
            provider_channel_id="provider-channel",
            provider_model_id="provider-model",
        ) is None
        assert information.record_model_thought(
            event=event,
            run_id=submitted.run_id,
            invocation_id="invocation-thought-whitespace",
            reasoning=" \n\t ",
            provider_channel_id="provider-channel",
            provider_model_id="provider-model",
        ) is None
        assert len(journal.page(limit=100).items) == 1

        observed_at = utc_now()
        first = information.record_model_thought(
            event=event,
            run_id=submitted.run_id,
            invocation_id="invocation-thought-1",
            reasoning="  provider exposed reasoning  ",
            provider_channel_id="provider-channel",
            provider_model_id="provider-model",
            provider_response_id="provider-response-1",
            observed_at=observed_at,
        )
        assert first is not None
        assert first.category == InformationCategory.BEICHEN_THOUGHT
        assert first.direction == InformationDirection.INTERNAL
        assert first.runtime.run_id == submitted.run_id
        assert first.runtime.step_id == "invocation-thought-1"
        assert first.observed_at == observed_at
        assert len(first.content) == 1
        part = first.content[0]
        assert isinstance(part, StructuredInformationPart)
        assert part.content_type == "beichen.model.thought.v1"
        assert part.data == {
            "text": "provider exposed reasoning",
            "representation": "provider_unspecified",
            "completeness": "provider_unspecified",
            "provider": {
                "channel_id": "provider-channel",
                "model_id": "provider-model",
                "response_id": "provider-response-1",
            },
        }

        replay = information.record_model_thought(
            event=event,
            run_id=submitted.run_id,
            invocation_id="invocation-thought-1",
            reasoning="provider exposed reasoning",
            provider_channel_id="provider-channel",
            provider_model_id="provider-model",
            provider_response_id="provider-response-1",
            observed_at=utc_now(),
        )
        assert replay == first

        changed = information.record_model_thought(
            event=event,
            run_id=submitted.run_id,
            invocation_id="invocation-thought-1",
            reasoning="different provider exposed reasoning",
            provider_channel_id="provider-channel",
            provider_model_id="provider-model",
            observed_at=utc_now(),
        )
        assert changed is not None
        assert changed.information_id != first.information_id

        entries = journal.page(limit=100).items
        thought_entries = [
            entry
            for entry in entries
            if getattr(entry, "envelope", None) is not None
            and entry.envelope.kind == "assimilation.beichen_thought"
        ]
        assert len(thought_entries) == 2
        assert thought_entries[0].envelope.content.inline_snapshot["category"] == (
            "beichen_thought"
        )
    finally:
        journal.stop()
        runtime_state.stop()


@pytest.mark.parametrize("output_kind", ["tool", "reply"])
def test_host_thought_witness_and_boundary_survive_actual_m01_envelope(tmp_path, output_kind):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
    journal = ExperienceJournalService(config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal")))
    state.start()
    journal.start()
    try:
        information = InformationControlService(state.information_control, journal)
        information.start()
        event = message_event("host-thought-witness")
        submitted = state.run_repository.register_event(event, scheduling_key=scheduling_key_for_event(event), confirmation_policy=SameActorConfirmationPolicy())
        state.run_repository.claim_for_execution(submitted.run_id, generation=1, lease_id="host-thought-lease")
        information.prepare_inbound(event, submitted.run_id)
        thought = information.record_model_thought(
            event=event, run_id=submitted.run_id, invocation_id="host-invocation",
            reasoning="Complete provider reasoning", provider_channel_id="channel", provider_model_id="model",
            host_output_kind=output_kind, host_tool_names=("actual_tool",),
        )
        entry = next(item for item in journal.page(limit=100).items if item.envelope.content.inline_snapshot["information_id"] == thought.information_id)
        final = entry.envelope.content.inline_snapshot
        binding = final["content"][0]["data"]["host_output_binding"]
        assert binding["run_id"] == final["runtime"]["run_id"] == submitted.run_id
        assert binding["invocation_id"] == final["runtime"]["step_id"] == "host-invocation"
        assert binding["output_kind"] == output_kind
        assert binding["requested_tool_names"] == (["actual_tool"] if output_kind == "tool" else [])
        assert final["source_proof"]["normalization_version"] == "beichen-thought-v1"
        assert final["observed_at"] and not final["received_at"] and not final["sent_at"]
        assert entry.envelope.received_at.isoformat().startswith(final["observed_at"].replace("Z", "+00:00"))
    finally:
        journal.stop()
        state.stop()


def test_legacy_memory_projection_failure_does_not_block_m01_input(tmp_path) -> None:
    runtime_state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    journal = ExperienceJournalService(
        config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal"))
    )
    runtime_state.start()
    journal.start()
    try:
        information = InformationControlService(
            runtime_state.information_control,
            journal,
        )

        def broken_projection(_information, _event_id) -> None:
            raise RuntimeError("legacy projection unavailable")

        information.bind_final_information_observer(broken_projection)
        information.start()
        event = message_event("information-service-projection-isolation")
        submitted = runtime_state.run_repository.register_event(
            event,
            scheduling_key=scheduling_key_for_event(event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        runtime_state.run_repository.claim_for_execution(
            submitted.run_id,
            generation=1,
            lease_id="lease-information-projection-isolation",
        )

        prepared = information.prepare_inbound(event, submitted.run_id)

        assert prepared.record.status == InformationRecordStatus.JOURNALED
        assert information.health()["projection_error_count"] == 1
        assert information.health()["last_projection_error"] == "RuntimeError"
        assert information.health()["pending_final_information_observations"] == 0
    finally:
        journal.stop()
        runtime_state.stop()


def test_strict_active_recovery_observer_propagates_cache_write_failure(
    tmp_path,
) -> None:
    runtime_state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    journal = ExperienceJournalService(
        config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal"))
    )
    runtime_state.start()
    journal.start()
    try:
        information = InformationControlService(
            runtime_state.information_control,
            journal,
        )

        class ActiveFailingCache:
            @staticmethod
            def is_active() -> bool:
                return True

            @staticmethod
            def record_message(**_payload) -> bool:
                raise RuntimeError("recovery cache write failed")

        cache = ActiveFailingCache()
        information.bind_final_information_observer(
            lambda final, event_id: _record_cognition_recovery_information(
                cache,  # type: ignore[arg-type]
                final,
                event_id,
            ),
            strict=True,
        )
        information.start()
        event = message_event("information-service-strict-recovery-observer")
        submitted = runtime_state.run_repository.register_event(
            event,
            scheduling_key=scheduling_key_for_event(event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        runtime_state.run_repository.claim_for_execution(
            submitted.run_id,
            generation=1,
            lease_id="lease-information-strict-recovery-observer",
        )

        with pytest.raises(RuntimeError, match="recovery cache write failed"):
            information.prepare_inbound(event, submitted.run_id)

        stored = runtime_state.information_control.query(event_id=event.event_id)
        assert stored is not None
        assert stored.status == InformationRecordStatus.JOURNALED
        assert information.health()["projection_error_count"] == 1
        assert information.health()["last_projection_error"] == "RuntimeError"
        assert information.health()["pending_final_information_observations"] == 1
    finally:
        journal.stop()
        runtime_state.stop()


def test_delivered_reply_recovery_projection_retries_before_next_inbound(
    tmp_path,
) -> None:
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

        class FlakyActiveCache:
            def __init__(self) -> None:
                self.fail_assistant = True
                self.scopes: dict[str, dict[str, str]] = {}
                self.recorded_roles: list[str] = []

            @staticmethod
            def is_active() -> bool:
                return True

            def record_message(self, **payload) -> bool:
                role = str(payload["role"])
                if role == "assistant" and self.fail_assistant:
                    raise RuntimeError("recovery cache assistant write failed")
                if role == "user":
                    self.scopes[str(payload["source_event_id"])] = {
                        "source_instance_id": str(payload["source_instance_id"]),
                        "activity_scope": str(payload["activity_scope"]),
                        "actor_external_id": str(payload["actor_external_id"]),
                        "request_id": str(payload["request_id"]),
                    }
                self.recorded_roles.append(role)
                return True

            def scope_for_source_event(self, event_id: str):
                return self.scopes.get(event_id)

        cache = FlakyActiveCache()
        information.bind_final_information_observer(
            lambda final, event_id: _record_cognition_recovery_information(
                cache,  # type: ignore[arg-type]
                final,
                event_id,
            ),
            strict=True,
        )
        information.bind_delivered_source(
            lambda: delivery.list_terminal(limit=100)
        )
        delivery.bind_result_observer(information.record_response_delivery_result)
        information.start()

        event = message_event("information-service-outbound-recovery-retry")
        submitted = runtime_state.run_repository.register_event(
            event,
            scheduling_key=scheduling_key_for_event(event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        runtime_state.run_repository.claim_for_execution(
            submitted.run_id,
            generation=1,
            lease_id="lease-information-outbound-recovery-retry",
        )
        information.prepare_inbound(event, submitted.run_id)

        emission_key = "final:information-outbound-recovery-retry"
        response = HubResponse(
            response_id=response_id_for_emission(submitted.run_id, emission_key),
            run_id=submitted.run_id,
            inbound_event_id=event.event_id,
            sequence=1,
            kind=HubResponseKind.FINAL,
            reply_target=event.reply_target,
            items=[ResponseTextItem(text="已经交付，但缓存暂时不可写。")],
        )
        delivery.publish(response, emission_key=emission_key)
        leased = delivery.claim_any(consumer_id="outbound-recovery-delivery")
        assert leased is not None
        result = delivery.ack(
            response.response_id,
            consumer_id=leased.consumer_id,
            lease_id=leased.lease_id,
            output_modality=OutputDeliveryModality.TEXT,
        )

        assert result.status == ResponseDeliveryStatus.DELIVERED
        assert delivery.inspect(response.response_id).status == (
            ResponseDeliveryStatus.DELIVERED
        )
        assert information.health()["pending_final_information_observations"] == 1
        assert delivery.health()["projection_error_count"] == 1

        cache.fail_assistant = False
        next_event = message_event("information-service-next-inbound-after-reply")
        next_submitted = runtime_state.run_repository.register_event(
            next_event,
            scheduling_key=scheduling_key_for_event(next_event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        runtime_state.run_repository.claim_for_execution(
            next_submitted.run_id,
            generation=1,
            lease_id="lease-information-next-inbound-after-reply",
        )
        information.prepare_inbound(next_event, next_submitted.run_id)

        assert information.health()["pending_final_information_observations"] == 0
        assert cache.recorded_roles.count("assistant") == 1
        assert delivery.inspect(response.response_id).status == (
            ResponseDeliveryStatus.DELIVERED
        )
        assert delivery.claim_any(consumer_id="must-not-redeliver") is None
    finally:
        journal.stop()
        runtime_state.stop()


def test_pending_m01_reconciliation_drains_more_than_one_page() -> None:
    class PendingRepository:
        def __init__(self) -> None:
            from types import SimpleNamespace
            self.pending = [SimpleNamespace(experience_order=index) for index in range(1, 1_002)]

        def list_pending_journal(self, *, limit: int, after_experience_order: int = 0):
            return tuple(item for item in self.pending if item.experience_order > after_experience_order)[:limit]

    repository = PendingRepository()
    information = InformationControlService(repository, object())  # type: ignore[arg-type]

    def close_record(record):
        assert repository.pending[0] == record
        repository.pending.pop(0)

    information._ensure_journaled = close_record  # type: ignore[method-assign]

    assert information.reconcile_pending_journal(limit=1_000) == 1_001
    assert repository.pending == []


def test_poisoned_pending_keeps_full_final_and_isolates_independent_recovery(tmp_path) -> None:
    runtime = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
    journal = ExperienceJournalService(config=ExperienceJournalConfig(
        data_directory=str(tmp_path / "journal"), max_inline_payload_bytes=4096,
        max_logical_payload_bytes=8192,
    ))
    runtime.start()
    journal.start()
    try:
        information = InformationControlService(runtime.information_control, journal)
        event = message_event("poison-isolation")
        submitted = runtime.run_repository.register_event(event, scheduling_key=scheduling_key_for_event(event), confirmation_policy=SameActorConfirmationPolicy())
        runtime.run_repository.claim_for_execution(submitted.run_id, generation=1, lease_id="poison-lease")
        information.prepare_inbound(event, submitted.run_id)
        watermark = journal.repository.high_watermark()
        common = {"event": event, "run_id": submitted.run_id, "provider_channel_id": "test", "provider_model_id": "test", "observed_at": utc_now()}
        text = "\u4e2d" * 10000
        with pytest.raises(HubRuntimeError):
            information.record_model_thought(**common, invocation_id="poisoned", reasoning=text)
        poison = runtime.information_control.list_pending_journal()[0]
        assert poison.status == InformationRecordStatus.JOURNAL_PENDING
        assert poison.final_information is not None
        assert poison.final_information.content[0].data["text"] == text
        original_append = journal.append
        journal.append = lambda _request: (_ for _ in ()).throw(RuntimeError("transient independent failure"))
        with pytest.raises(RuntimeError):
            information.record_model_thought(**common, invocation_id="short", reasoning="short")
        journal.append = original_append
        assert information.reconcile_pending_journal(limit=1) == 1
        remaining = runtime.information_control.list_pending_journal()
        assert len(remaining) == 1 and remaining[0].information_id == poison.information_id
        assert remaining[0].status == InformationRecordStatus.JOURNAL_PENDING
        assert remaining[0].error_code == "HUB-EXPERIENCE-PAYLOAD-TOO-LARGE"
        assert information.health()["journal_delivery"]["pending_count"] == 1
        assert information.reconcile_pending_journal(limit=1) == 0
        assert journal.repository.high_watermark() == watermark + 1
    finally:
        journal.stop()
        runtime.stop()


def test_dead_letter_delivery_is_journaled_with_stable_terminal_boundary(
    tmp_path,
) -> None:
    runtime_root = tmp_path / "runtime"
    journal_root = tmp_path / "journal"
    runtime_state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(runtime_root))
    )
    journal = ExperienceJournalService(
        config=ExperienceJournalConfig(data_directory=str(journal_root))
    )
    restarted_runtime = None
    restarted_journal = None
    runtime_state.start()
    journal.start()
    try:
        delivery = ResponseDeliveryService(runtime_state.response_outbox)
        information = InformationControlService(
            runtime_state.information_control,
            journal,
        )
        information.bind_delivered_source(
            lambda: delivery.list_terminal(limit=100)
        )
        delivery.bind_result_observer(information.record_response_delivery_result)
        information.start()

        event = message_event("information-service-dead-letter")
        submitted = runtime_state.run_repository.register_event(
            event,
            scheduling_key=scheduling_key_for_event(event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        runtime_state.run_repository.claim_for_execution(
            submitted.run_id,
            generation=1,
            lease_id="lease-information-dead-letter",
        )
        information.prepare_inbound(event, submitted.run_id)

        emission_key = "final:information-dead-letter"
        response = HubResponse(
            response_id=response_id_for_emission(submitted.run_id, emission_key),
            run_id=submitted.run_id,
            inbound_event_id=event.event_id,
            sequence=1,
            kind=HubResponseKind.FINAL,
            reply_target=event.reply_target,
            items=[ResponseTextItem(text="交付失败边界测试。")],
        )
        delivery.publish(response, emission_key=emission_key)
        leased = delivery.claim_any(consumer_id="dead-letter-delivery")
        assert leased is not None
        result = delivery.nack(
            response.response_id,
            consumer_id=leased.consumer_id,
            lease_id=leased.lease_id,
            retryable=False,
            error_code="adapter.send_failed",
        )
        assert result.sent_at is None
        assert result.terminal_at is not None

        information_id = f"delivery-dead-letter:{response.response_id}"
        recorded = runtime_state.information_control.query(
            information_id=information_id
        )
        assert recorded is not None
        assert recorded.status == InformationRecordStatus.JOURNALED
        assert recorded.boundary_at == result.terminal_at
        assert recorded.final_information is not None
        assert recorded.final_information.observed_at == result.terminal_at
        assert recorded.journal_receipt is not None
        final_hash = recorded.final_hash
        journal_receipt = recorded.journal_receipt

        runtime_state.stop()
        journal.stop()

        restarted_runtime = RuntimeStateService(
            config=RuntimeStateConfig(data_directory=str(runtime_root))
        )
        restarted_journal = ExperienceJournalService(
            config=ExperienceJournalConfig(data_directory=str(journal_root))
        )
        restarted_runtime.start()
        restarted_journal.start()
        restarted_delivery = ResponseDeliveryService(
            restarted_runtime.response_outbox
        )
        inspected = restarted_delivery.inspect(response.response_id)
        assert inspected.status == ResponseDeliveryStatus.DEAD_LETTER
        assert inspected.sent_at is None
        assert inspected.terminal_at == result.terminal_at

        restarted_information = InformationControlService(
            restarted_runtime.information_control,
            restarted_journal,
        )
        restarted_information.bind_delivered_source(
            lambda: restarted_delivery.list_terminal(limit=100)
        )
        restarted_information.start()
        recovered = restarted_runtime.information_control.query(
            information_id=information_id
        )
        assert recovered is not None
        assert recovered.status == InformationRecordStatus.JOURNALED
        assert recovered.boundary_at == result.terminal_at
        assert recovered.final_information is not None
        assert recovered.final_information.observed_at == result.terminal_at
        assert recovered.final_hash == final_hash
        assert recovered.journal_receipt == journal_receipt
        assert restarted_information.health()["reconciled_delivered_responses"] == 1

        assert restarted_information.reconcile_delivered_responses() == 1
        reconciled_again = restarted_runtime.information_control.query(
            information_id=information_id
        )
        assert reconciled_again == recovered
    finally:
        if restarted_journal is not None:
            restarted_journal.stop()
        if restarted_runtime is not None:
            restarted_runtime.stop()
        journal.stop()
        runtime_state.stop()


def test_startup_reconciles_delivery_acknowledged_before_projection(tmp_path) -> None:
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
        event = message_event("information-service-recovery")
        submitted = runtime_state.run_repository.register_event(
            event,
            scheduling_key=scheduling_key_for_event(event),
            confirmation_policy=SameActorConfirmationPolicy(),
        )
        runtime_state.run_repository.claim_for_execution(
            submitted.run_id,
            generation=1,
            lease_id="lease-information-recovery",
        )
        information.prepare_inbound(event, submitted.run_id)

        emission_key = "final:information-recovery"
        response = HubResponse(
            response_id=response_id_for_emission(submitted.run_id, emission_key),
            run_id=submitted.run_id,
            inbound_event_id=event.event_id,
            sequence=1,
            kind=HubResponseKind.FINAL,
            reply_target=event.reply_target,
            items=[ResponseTextItem(text="恢复边界测试。")],
        )
        delivery.publish(response, emission_key=emission_key)
        leased = delivery.claim_any(consumer_id="recovery-delivery")
        assert leased is not None
        delivery.ack(
            response.response_id,
            consumer_id="recovery-delivery",
            lease_id=leased.lease_id,
        )
        assert runtime_state.information_control.query(
            response_id=response.response_id
        ) is None

        restarted = InformationControlService(
            runtime_state.information_control,
            journal,
        )
        restarted.bind_delivered_source(
            lambda: delivery.list_delivered(limit=100)
        )
        restarted.start()
        recovered = runtime_state.information_control.query(
            response_id=response.response_id
        )
        assert recovered is not None
        assert recovered.status == InformationRecordStatus.JOURNALED
        assert restarted.health()["reconciled_delivered_responses"] == 1
    finally:
        journal.stop()
        runtime_state.stop()


def _terminal_delivery_fixture(runtime_state, journal, *, count: int):
    delivery = ResponseDeliveryService(runtime_state.response_outbox)
    information = InformationControlService(runtime_state.information_control, journal)
    event = message_event("information-service-terminal-reconciliation")
    run = runtime_state.run_repository.register_event(
        event, scheduling_key=scheduling_key_for_event(event),
        confirmation_policy=SameActorConfirmationPolicy(),
    )
    runtime_state.run_repository.claim_for_execution(run.run_id, generation=1, lease_id="terminal-recovery")
    inbound = information.prepare_inbound(event, run.run_id)
    for index in range(count):
        emission_key = f"terminal-recovery:{index}"
        response = HubResponse(
            response_id=response_id_for_emission(run.run_id, emission_key),
            run_id=run.run_id,
            inbound_event_id=event.event_id,
            sequence=index + 1,
            kind=HubResponseKind.FINAL,
            reply_target=event.reply_target,
            items=[ResponseTextItem(text=f"Delivered result {index}")],
        )
        delivery.publish(response, emission_key=emission_key)
        lease = delivery.claim_any(consumer_id="test-terminal-reconciliation")
        assert lease is not None
        delivery.ack(response.response_id, consumer_id=lease.consumer_id, lease_id=lease.lease_id)
    return delivery, inbound.final_information


@pytest.mark.parametrize("status,bad_index", [("conflict", 0), ("failed", 1)])
def test_startup_isolates_one_blocked_delivered_projection(tmp_path, status, bad_index) -> None:
    runtime_state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
    journal = ExperienceJournalService(config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal")))
    runtime_state.start()
    journal.start()
    try:
        delivery, inbound = _terminal_delivery_fixture(runtime_state, journal, count=3)
        terminal = list(delivery.iter_terminal(batch_size=1))
        bad = terminal[bad_index]
        assert bad.response is not None and bad.sent_at is not None
        channel = LegacyHubResponseAdapter().adapt(
            bad.response, source_information=inbound, output_modality=bad.output_modality,
        )
        records = runtime_state.information_control
        outbound = records.register_outbound_boundary(
            channel, response_id=bad.response_id, run_id=bad.response.run_id, sent_at=bad.sent_at,
        )
        mark_blocked = records.mark_conflict if status == "conflict" else records.mark_failed
        blocked = mark_blocked(
            outbound.information_id, expected_revision=outbound.revision,
            error_code="test.stored_projection_failure", error_message="Existing projection evidence.",
        )
        watermark = journal.repository.high_watermark()
        for _ in range(2):
            restarted = InformationControlService(records, journal)
            restarted.bind_delivered_source(lambda: delivery.iter_terminal(batch_size=1))
            restarted.start()
            assert restarted.health()["ready"]
            assert restarted.health()["reconciled_delivered_responses"] == 2
            assert restarted.health()["delivery_reconciliation_blocked_count"] == 1
            assert restarted.health()["blocked_delivery_projections"] == [{
                "response_id": bad.response_id,
                "information_id": blocked.information_id,
                "error_code": "test.stored_projection_failure",
            }]
            assert records.query(response_id=bad.response_id) == blocked
            assert blocked.journal_receipt is None
            for result in terminal:
                assert delivery.inspect(result.response_id) == result
                if result != bad:
                    assert records.query(response_id=result.response_id).status == InformationRecordStatus.JOURNALED
            assert journal.repository.high_watermark() == watermark + 2
            assert delivery.claim_any(consumer_id="no-resend") is None
            restarted.stop()
    finally:
        journal.stop()
        runtime_state.stop()


@pytest.mark.parametrize("unavailable", ["outbox", "journal"])
def test_startup_does_not_mask_delivery_database_failure(tmp_path, monkeypatch, unavailable) -> None:
    runtime_state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
    journal = ExperienceJournalService(config=ExperienceJournalConfig(data_directory=str(tmp_path / "journal")))
    runtime_state.start()
    journal.start()
    try:
        delivery, _ = _terminal_delivery_fixture(runtime_state, journal, count=1)
        restarted = InformationControlService(runtime_state.information_control, journal)
        restarted.bind_delivered_source(lambda: delivery.iter_terminal(batch_size=1))
        error_code = HUB_STATE_DATABASE_FAILED if unavailable == "outbox" else HUB_EXPERIENCE_DATABASE_FAILED

        def fail(*args, **kwargs):
            raise HubRuntimeError(error_code, "Database unavailable")

        if unavailable == "outbox":
            monkeypatch.setattr(runtime_state.response_outbox, "list_terminal", fail)
        else:
            monkeypatch.setattr(journal, "append", fail)
        with pytest.raises(HubRuntimeError) as exc:
            restarted.start()
        assert exc.value.code == error_code
        assert not restarted.health()["ready"]
    finally:
        journal.stop()
        runtime_state.stop()
