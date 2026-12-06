from __future__ import annotations

import json
from datetime import datetime, timedelta, timezone

import pytest
from pydantic import ValidationError

from core.beichen_hub.contracts import (
    ActorKind,
    ActorReference,
    AttachmentContentPart,
    AttachmentLocator,
    AttachmentLocatorKind,
    AttachmentMediaType,
    AttachmentReference,
    ControlMode,
    EventType,
    ExecutionContext,
    InboundEvent,
    MessagePayload,
    ModelRoute,
    SessionContext,
    SessionScope,
    SourceContext,
    SystemEventPayload,
    TextContentPart,
)
from core.beichen_hub.connectors import ConnectorRuntimeBridge, NapCatQQConnector
from core.beichen_hub.information_control import (
    ChannelActor,
    ChannelNormalizedInformation,
    CompletenessStatus,
    GovernanceProjection,
    IdentityProjection,
    IdentityProjectionRequest,
    InformationActorKind,
    InformationCategory,
    InformationDirection,
    LegacyFakeIdentityProjectionPort,
    LegacyInboundEventAdapter,
    ModelProjectionDescription,
    ModelRole,
    NoOpGovernanceProjectionPort,
    NoOpIdentityProjectionPort,
    ProjectionEvidence,
    ProjectionStatus,
    RawEvidenceStatus,
    RuntimeCorrelation,
    build_final_inbound,
    build_final_outbound,
    build_model_visible_information,
    canonical_json_hash,
    inbound_handling_from_extensions,
)
from core.beichen_hub.information_control.ports import GovernanceProjectionRequest


UTC = timezone.utc
OLD_RECEIVED_AT = datetime(2026, 8, 25, 1, 0, tzinfo=UTC)
EXTERNAL_TIME = datetime(2026, 8, 25, 2, 0, tzinfo=UTC)
BOUNDARY_TIME = datetime(2026, 8, 25, 3, 0, tzinfo=UTC)
STANDARDIZED_AT = datetime(2026, 8, 25, 3, 0, 1, tzinfo=UTC)


def _message_event(
    *,
    actor_id: str = "20002",
    display_name: str = "Shared Nickname",
    session_id: str = "qq:group:10001",
    scope: SessionScope = SessionScope.GROUP,
    adapter: str = "napcat.qq.main",
    standard: dict | None = None,
    content: list | None = None,
) -> InboundEvent:
    if standard is None:
        standard = {
            "information_id": "sinfo-stable-42",
            "connector_id": "napcat.qq.main",
            "timestamp": EXTERNAL_TIME.isoformat(),
            "source": {
                "platform": "qq",
                "channel": "onebot_v11_reverse_ws",
                "external_event_id": "42",
                "metadata": {
                    "instance_id": "main",
                    "protocol_family": "onebot_v11",
                },
            },
            "actor": {
                "kind": "user",
                "external_id": actor_id,
                "display_name": display_name,
                "metadata": {
                    "self_id": "30003",
                    "sender": {
                        "nickname": display_name,
                        "private": "must-not-leak",
                    },
                },
            },
            "target": {
                "kind": "group_session",
                "target_id": "10001",
                "address": {"group_id": 10001, "private": "must-not-leak"},
            },
        }
    return InboundEvent(
        deduplication_key=f"legacy:{adapter}:{actor_id}:42",
        event_type=EventType.MESSAGE,
        occurred_at=EXTERNAL_TIME,
        received_at=OLD_RECEIVED_AT,
        source=SourceContext(
            adapter=adapter,
            instance_id="main",
            module_id=standard.get("connector_id", adapter),
            external_event_id="42",
            metadata={"private": "source-secret"},
        ),
        actor=ActorReference(
            kind=ActorKind.USER,
            external_id=actor_id,
            display_name=display_name,
            metadata={"sender": {"private": "actor-secret"}},
        ),
        session=SessionContext(
            session_id=session_id,
            scope=scope,
            external_id="fallback-wrong-target",
            metadata={"private": "session-secret"},
        ),
        execution=ExecutionContext(
            control_mode=ControlMode.PROJECT,
            model_route=ModelRoute(
                channel_id="private-model-route",
                model_id="private-model-id",
                credential_ref="credential-slot-secret",
            ),
        ),
        payload=MessagePayload(
            content=content or [TextContentPart(text="hello")]
        ),
        raw_payload={
            "sender": {"private": "raw-sender-secret"},
            "credential": "raw-credential-secret",
        },
        metadata={"standard_information": standard},
    )


def _identity() -> IdentityProjection:
    return IdentityProjection(
        status=ProjectionStatus.RESOLVED,
        revision="identity-r7",
        evidence=(
            ProjectionEvidence(
                provider="module-four.identity",
                evidence_id="binding-7",
                revision="7",
            ),
        ),
        canonical_subject_id="person-7",
        canonical_display_name="Person Seven",
    )


def _governance() -> GovernanceProjection:
    return GovernanceProjection(
        status=ProjectionStatus.RESOLVED,
        revision="governance-r9",
        evidence=(
            ProjectionEvidence(
                provider="module-four.governance",
                evidence_id="snapshot-9",
                revision="9",
            ),
        ),
        administrative_identity=False,
        dynamic_groups=("ordinary-user",),
        allowed_scopes=("conversation.reply",),
        denied_scopes=("system.admin",),
    )


def test_channel_path_is_exactly_three_levels_and_excludes_group_speaker() -> None:
    adapter = LegacyInboundEventAdapter()
    first = adapter.adapt(_message_event(actor_id="20002"))
    second = adapter.adapt(_message_event(actor_id="20003"))

    assert first.path.model_dump() == {
        "ingress_domain": "external_channel",
        "stable_endpoint": "qq:30003",
        "activity_scope": "group:10001",
    }
    assert len(type(first.path).model_fields) == 3
    assert first.path == second.path
    assert first.path.path_key == second.path.path_key
    assert first.path.canonical_hash == second.path.canonical_hash
    assert first.actor.channel_account_id != second.actor.channel_account_id
    assert first.actor.channel_account_id == "20002"
    assert first.actor.display_name_snapshot == "Shared Nickname"
    assert second.actor.channel_account_id == "20003"
    assert second.actor.display_name_snapshot == "Shared Nickname"


def test_legacy_adapter_uses_stable_whitelist_and_does_not_leak_legacy_fields() -> None:
    event = _message_event()
    normalized = LegacyInboundEventAdapter().adapt(event)
    serialized = json.dumps(normalized.model_dump(mode="json"), ensure_ascii=False)

    assert normalized.information_id == "sinfo-stable-42"
    assert normalized.target.target_id == "10001"
    assert normalized.external_time == EXTERNAL_TIME
    assert normalized.queued_at is None
    assert normalized.raw_evidence.status == RawEvidenceStatus.LEGACY_EPHEMERAL
    assert normalized.raw_evidence.sha256 == canonical_json_hash(event.raw_payload)
    assert normalized.completeness.status == CompletenessStatus.COMPLETE
    assert normalized.completeness.reasons == ()
    assert "received_at" not in type(normalized).model_fields
    assert "sent_at" not in type(normalized).model_fields
    for forbidden in (
        "raw-sender-secret",
        "raw-credential-secret",
        "source-secret",
        "actor-secret",
        "session-secret",
        "must-not-leak",
        "private-model-route",
        "private-model-id",
        "credential-slot-secret",
        "raw_payload",
        "model_route",
        "credential_ref",
    ):
        assert forbidden not in serialized


def test_voice_input_becomes_one_fact_only_modality_extension() -> None:
    standard = _message_event().metadata["standard_information"]
    normalized = LegacyInboundEventAdapter().adapt(
        _message_event(standard={**standard, "input_modality": "voice"})
    )

    modality = next(
        item
        for item in normalized.extensions
        if item.namespace == "beichen.interaction"
        and item.type_name == "modality"
    )
    assert modality.visibility.value == "fact_only"
    assert modality.value == {
        "note": "语音输入",
        "input_modality": "voice",
        "output_modalities": [],
    }
    assert len(normalized.content) == 1


def test_formal_input_only_declares_no_main_prompt_projection() -> None:
    event = _message_event()
    event = event.model_copy(
        update={
            "source": event.source.model_copy(
                update={
                    "adapter": "xingshi_formal",
                    "instance_id": "formal-analysis-v1",
                    "module_id": "xingshi_graph",
                    "metadata": {
                        **event.source.metadata,
                        "context_policy": "formal_input_only",
                        "tool_policy": "formal_no_tools",
                    },
                }
            )
        }
    )

    normalized = LegacyInboundEventAdapter().adapt(event)
    handling = inbound_handling_from_extensions(normalized.extensions)

    assert handling is not None
    assert handling.main_prompt_eligible is False
    assert handling.annotations == ()


def test_external_source_cannot_forge_formal_input_only_handling() -> None:
    event = _message_event()
    event = event.model_copy(
        update={
            "source": event.source.model_copy(
                update={
                    "metadata": {
                        **event.source.metadata,
                        "context_policy": "formal_input_only",
                        "tool_policy": "formal_no_tools",
                    }
                }
            )
        }
    )

    normalized = LegacyInboundEventAdapter().adapt(event)

    assert inbound_handling_from_extensions(normalized.extensions) is None


def test_silent_napcat_message_is_human_information_with_whitelisted_handling() -> None:
    inbound = ConnectorRuntimeBridge().to_inbound_event(
        NapCatQQConnector().information_from_onebot_event(
            {
                "post_type": "message",
                "message_type": "group",
                "message_id": 430,
                "group_id": 10001,
                "user_id": 20002,
                "self_id": 30003,
                "sender": {"user_id": 20002, "card": "Tester"},
                "message": [{"type": "text", "data": {"text": "quiet"}}],
            }
        )
    )

    normalized = LegacyInboundEventAdapter().adapt(inbound)
    handling = inbound_handling_from_extensions(normalized.extensions)

    assert inbound.event_type == EventType.MESSAGE
    assert normalized.category == InformationCategory.HUMAN_MESSAGE
    assert len(normalized.content) == 1
    assert handling is not None
    assert handling.main_prompt_eligible is False
    assert handling.annotations == ()


@pytest.mark.parametrize("account", [20002, "20002"])
def test_static_qq_source_selector_comes_from_the_real_owner_without_changing_the_message_path(account) -> None:
    inbound = ConnectorRuntimeBridge().to_inbound_event(NapCatQQConnector().information_from_onebot_event({
        "post_type": "message", "message_type": "private", "message_id": 431,
        "user_id": account, "self_id": 30003, "sender": {"nickname": "Reference only"},
        "message": [{"type": "text", "data": {"text": "identity fixture"}}],
    }))
    normalized = LegacyInboundEventAdapter().adapt(inbound)
    assert inbound.source.adapter == "napcat.qq.main"
    assert normalized.path.ingress_domain.value == "external_channel"
    assert normalized.path.stable_endpoint == "qq:30003"
    assert normalized.actor.channel_account_id == "20002"


def test_custom_channel_cannot_claim_qq_identity_by_platform_label_or_adapter_substring() -> None:
    event = _message_event(adapter="custom.qq")
    normalized = LegacyInboundEventAdapter().adapt(event)
    assert normalized.path.stable_endpoint != "qq:30003"
    assert normalized.path.stable_endpoint == "napcat.qq.main:main"


def test_legacy_adapter_preserves_attachment_type_but_not_private_locator() -> None:
    attachment = AttachmentReference(
        media_type=AttachmentMediaType.IMAGE,
        filename="C:/private/cache/photo.png",
        mime_type="image/png",
        size_bytes=123,
        locators=[
            AttachmentLocator(
                kind=AttachmentLocatorKind.LOCAL_PATH,
                value="C:/private/cache/token/photo.png",
                temporary=True,
            )
        ],
    )
    normalized = LegacyInboundEventAdapter().adapt(
        _message_event(
            content=[AttachmentContentPart(attachment=attachment)]
        )
    )

    part = normalized.content[0]
    assert part.kind == "attachment"
    assert part.media_type == "image"
    assert part.durable_reference == f"legacy-attachment:{attachment.attachment_id}"
    assert part.filename == "photo.png"
    assert "C:/private" not in json.dumps(normalized.model_dump(mode="json"))
    assert normalized.completeness.status == CompletenessStatus.COMPLETE
    assert normalized.raw_evidence.status == RawEvidenceStatus.LEGACY_EPHEMERAL


@pytest.mark.parametrize("damage", ["unknown_part", "empty_content", "missing_actor"])
def test_legacy_normalization_does_not_accept_missing_or_unknown_information(damage) -> None:
    event = _message_event(standard={})
    if damage == "missing_actor":
        event = event.model_copy(update={"actor": event.actor.model_copy(update={"external_id": ""})})
    else:
        content = [object()] if damage == "unknown_part" else []
        event = event.model_copy(update={"payload": event.payload.model_copy(update={"content": content})})
    with pytest.raises((TypeError, ValidationError)):
        LegacyInboundEventAdapter().adapt(event)


def test_native_and_internal_events_receive_reasonable_fixed_paths() -> None:
    native_standard = {
        "information_id": "native-info-1",
        "connector_id": "native.interaction.main",
        "source": {"platform": "native", "channel": "native_web"},
        "actor": {
            "kind": "user",
            "external_id": "person-1",
            "display_name": "Native User",
        },
        "target": {"kind": "direct_session", "target_id": "conversation-abc"},
    }
    native = LegacyInboundEventAdapter().adapt(
        _message_event(
            actor_id="person-1",
            session_id="native-session",
            scope=SessionScope.DIRECT,
            adapter="native_frontend",
            standard=native_standard,
        )
    )
    assert native.path.model_dump() == {
        "ingress_domain": "yichen_native",
        "stable_endpoint": "beichen-global",
        "activity_scope": "conversation:conversation-abc",
    }

    internal_event = InboundEvent(
        deduplication_key="workbench:task:7",
        event_type=EventType.SYSTEM_EVENT,
        occurred_at=EXTERNAL_TIME,
        source=SourceContext(
            adapter="workbench",
            instance_id="main",
            module_id="llm.workbench",
        ),
        actor=ActorReference(
            kind=ActorKind.SERVICE,
            external_id="workbench-service",
            display_name="Workbench",
        ),
        session=SessionContext(
            session_id="task-7",
            scope=SessionScope.TASK,
            external_id="task-7",
        ),
        payload=SystemEventPayload(
            event_name="delegation.completed",
            data={"status": "completed"},
        ),
    )
    internal = LegacyInboundEventAdapter().adapt(internal_event)
    assert internal.path.model_dump() == {
        "ingress_domain": "system_internal",
        "stable_endpoint": "module:llm.workbench",
        "activity_scope": "task:task-7",
    }


def test_identity_fake_uses_stable_account_binding_not_nickname() -> None:
    normalized = LegacyInboundEventAdapter().adapt(_message_event(actor_id="account-a"))
    bound = _identity()
    port = LegacyFakeIdentityProjectionPort(
        {
            (
                normalized.path.ingress_domain.value,
                normalized.path.stable_endpoint,
                "account-a",
            ): bound
        }
    )
    same_name_other_account = normalized.actor.model_copy(
        update={"channel_account_id": "account-b"}
    )

    assert (
        port.resolve_identity(
            IdentityProjectionRequest(
                run_id="run_" + "a" * 32,
                path=normalized.path,
                actor=normalized.actor,
            )
        )
        == bound
    )
    unresolved = port.resolve_identity(
        IdentityProjectionRequest(
            run_id="run_" + "b" * 32,
            path=normalized.path,
            actor=same_name_other_account,
        )
    )
    assert unresolved.status == ProjectionStatus.UNRESOLVED
    assert unresolved.canonical_subject_id is None


def test_noop_projection_ports_are_explicitly_unavailable_with_evidence() -> None:
    normalized = LegacyInboundEventAdapter().adapt(_message_event())
    identity_request = IdentityProjectionRequest(
        run_id="run_" + "c" * 32,
        path=normalized.path,
        actor=normalized.actor,
    )
    identity = NoOpIdentityProjectionPort().resolve_identity(identity_request)
    governance = NoOpGovernanceProjectionPort().project_governance(
        GovernanceProjectionRequest(
            run_id="run_" + "c" * 32,
            path=normalized.path,
            actor=normalized.actor,
            identity=identity,
            category=normalized.category,
            direction=normalized.direction,
        )
    )

    assert identity.status == ProjectionStatus.UNAVAILABLE
    assert identity.revision and identity.evidence
    assert governance.status == ProjectionStatus.UNAVAILABLE
    assert governance.revision and governance.evidence
    assert governance.administrative_identity is None


def test_scheduling_reads_only_channel_path(monkeypatch: pytest.MonkeyPatch) -> None:
    from core.beichen_hub.coordinator import scheduling_key_for_event

    adapter = LegacyInboundEventAdapter()
    event = _message_event()
    expected = adapter.adapt(event).path.path_key

    def unexpected_adaptation(*_args, **_kwargs):
        raise AssertionError("routing must not normalize or hash the message body")

    monkeypatch.setattr(adapter, "adapt", unexpected_adaptation)
    assert scheduling_key_for_event(event, adapter=adapter) == expected


def test_final_inbound_hash_is_stable_and_not_recalculated_on_read(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    normalized = LegacyInboundEventAdapter().adapt(_message_event())
    kwargs = {
        "received_at": BOUNDARY_TIME,
        "experience_order": 17,
        "standardized_at": STANDARDIZED_AT,
        "identity": _identity(),
        "governance": _governance(),
        "source_revision": "legacy-source-r1",
        "runtime": RuntimeCorrelation(run_id="run-17", step_id="step-1"),
    }
    first = build_final_inbound(normalized, **kwargs)
    second = build_final_inbound(normalized, **kwargs)

    assert first.final_hash == second.final_hash
    assert first.received_at == BOUNDARY_TIME
    assert first.sent_at is None
    assert first.observed_at is None
    assert first.received_at != OLD_RECEIVED_AT

    stored = first.model_dump(mode="json")

    def unexpected_hash(_value):
        raise AssertionError("reading accepted information must not recalculate its hash")

    monkeypatch.setattr(
        "core.beichen_hub.information_control.contracts.canonical_json_hash",
        unexpected_hash,
    )
    restored = type(first).model_validate(stored)
    assert restored == first


def test_final_outbound_uses_sent_boundary_and_beichen_display_name() -> None:
    inbound = LegacyInboundEventAdapter().adapt(_message_event())
    outbound = inbound.model_copy(
        update={
            "direction": InformationDirection.OUTBOUND,
            "category": InformationCategory.BEICHEN_EXPRESSION,
            "actor": ChannelActor(
                kind=InformationActorKind.BEICHEN,
                channel_account_id="beichen",
                display_name_snapshot="legacy bot name",
            ),
        }
    )
    final = build_final_outbound(
        outbound,
        sent_at=BOUNDARY_TIME,
        experience_order=18,
        standardized_at=STANDARDIZED_AT,
        identity=_identity(),
        governance=_governance(),
        source_revision="outbox-r4",
    )

    assert final.sent_at == BOUNDARY_TIME
    assert final.received_at is None
    assert final.observed_at is None
    assert final.actor.display_name_snapshot == "我"
    with pytest.raises(ValueError, match="inbound builder"):
        build_final_inbound(
            outbound,
            received_at=BOUNDARY_TIME,
            experience_order=19,
            standardized_at=STANDARDIZED_AT,
            identity=_identity(),
            governance=_governance(),
            source_revision="outbox-r4",
        )


def test_primary_contracts_are_strict_frozen_and_model_projection_is_described() -> None:
    normalized = LegacyInboundEventAdapter().adapt(_message_event())
    final = build_final_inbound(
        normalized,
        received_at=BOUNDARY_TIME,
        experience_order=20,
        standardized_at=STANDARDIZED_AT,
        identity=_identity(),
        governance=_governance(),
        source_revision="legacy-source-r1",
    )
    description = ModelProjectionDescription(
        projection_version="context-v1",
        purpose="primary-chat",
        selected_part_ids=tuple(part.part_id for part in final.content),
        source_revisions=(final.identity.revision, final.governance.revision),
        limitations=("raw-evidence-excluded",),
    )
    visible = build_model_visible_information(
        projection_id="projection-20",
        source=final,
        role=ModelRole.USER,
        actor_display_name=final.actor.display_name_snapshot,
        content=final.content,
        projection=description,
    )

    assert visible.schema_version == "1.0"
    assert visible.source_final_hash == final.final_hash
    assert "projection_hash" not in visible.model_dump()
    assert visible.path == final.path
    assert visible.boundary_at == final.received_at
    assert visible.identity == final.identity
    assert visible.governance == final.governance
    assert visible.handling_label is None
    assert visible.projection.selected_part_ids == tuple(
        part.part_id for part in visible.content
    )
    with pytest.raises(ValidationError):
        build_model_visible_information(
            projection_id="projection-unsafe-label",
            source=final,
            role=ModelRole.USER,
            content=final.content,
            projection=description,
            handling_label="unsafe",  # type: ignore[arg-type]
        )
    with pytest.raises(ValidationError):
        ChannelNormalizedInformation.model_validate(
            {**normalized.model_dump(mode="json"), "metadata": {"anything": True}}
        )
    with pytest.raises(ValidationError):
        normalized.information_id = "changed"


def test_canonical_hash_normalizes_timezone_and_mapping_order() -> None:
    left = {
        "z": datetime(2026, 8, 25, 11, 0, tzinfo=timezone(timedelta(hours=8))),
        "a": {"second": 2, "first": 1},
    }
    right = {
        "a": {"first": 1, "second": 2},
        "z": datetime(2026, 8, 25, 3, 0, tzinfo=UTC),
    }
    assert canonical_json_hash(left) == canonical_json_hash(right)
