from __future__ import annotations

import re
from datetime import datetime, timezone

from core.beichen_hub.contracts import (
    ActorKind,
    ActorReference,
    ControlMode,
    EventType,
    ExecutionContext,
    InboundEvent,
    MessagePayload,
    ModelRoute,
    SessionContext,
    SessionScope,
    SourceContext,
    TextContentPart,
    new_event_id,
    new_invocation_id,
    new_run_id,
)
from core.beichen_hub.contracts.context import ContextQuery, ContextRetrievalResult
from core.beichen_hub.information_control import LegacyInboundEventAdapter
from core.beichen_hub.prompting.modules.memory_context import render_memory_context
from core.beichen_hub.state_store.config import RuntimeStateConfig
from core.beichen_hub.state_store.service import RuntimeStateService


UTC = timezone.utc


def _event(timestamp: object = "2026-08-30T12:00:00+08:00") -> InboundEvent:
    standard: dict[str, object] = {
        "information_id": "source-time-test",
        "connector_id": "test.channel",
        "source": {"platform": "test", "channel": "test"},
        "actor": {
            "kind": "user",
            "external_id": "account-1",
            "display_name": "Tester",
        },
        "target": {"kind": "direct_session", "target_id": "session-1"},
    }
    if timestamp is not None:
        standard["timestamp"] = timestamp
    received_at = datetime(2026, 8, 30, 9, 1, tzinfo=UTC)
    return InboundEvent(
        event_id=new_event_id(),
        deduplication_key="timezone-compatibility-event",
        event_type=EventType.MESSAGE,
        occurred_at=datetime(2026, 8, 30, 1, 1, tzinfo=UTC),
        received_at=received_at,
        source=SourceContext(
            adapter="legacy.test",
            instance_id="main",
            module_id="test.channel",
        ),
        actor=ActorReference(
            kind=ActorKind.USER,
            external_id="account-1",
            display_name="Tester",
        ),
        session=SessionContext(
            session_id="session-1",
            scope=SessionScope.DIRECT,
            external_id="session-1",
        ),
        execution=ExecutionContext(
            control_mode=ControlMode.PROJECT,
            model_route=ModelRoute(channel_id="test", model_id="test"),
        ),
        payload=MessagePayload(content=[TextContentPart(text="hello")]),
        raw_payload={"test": True},
        metadata={"standard_information": standard},
    )


def _source_time_extension(normalized):
    return next(
        extension
        for extension in normalized.extensions
        if extension.namespace == "beichen.information"
        and extension.type_name == "source_time"
    )


def test_offset_source_time_is_converted_to_utc_without_assuming_workspace_zone() -> None:
    normalized = LegacyInboundEventAdapter(
        timezone_provider=lambda: "America/New_York"
    ).adapt(_event())
    extension = _source_time_extension(normalized)

    assert normalized.external_time == datetime(2026, 8, 30, 4, 0, tzinfo=UTC)
    assert extension.value == {
        "raw_source_time": "2026-08-30T12:00:00+08:00",
        "resolution": "explicit_offset",
        "sort_basis": "external_time",
    }


def test_naive_source_time_uses_injected_workspace_timezone_and_records_assumption() -> None:
    normalized = LegacyInboundEventAdapter(
        timezone_provider=lambda: "Asia/Shanghai"
    ).adapt(_event("2026-08-30T12:00:00"))
    extension = _source_time_extension(normalized)

    assert normalized.external_time == datetime(2026, 8, 30, 4, 0, tzinfo=UTC)
    assert extension.value == {
        "raw_source_time": "2026-08-30T12:00:00",
        "resolution": "inferred_workspace_timezone",
        "assumed_timezone": "Asia/Shanghai",
        "sort_basis": "external_time",
    }


def test_naive_source_time_defaults_to_explicit_utc_compatibility_zone() -> None:
    normalized = LegacyInboundEventAdapter().adapt(_event("2026-08-30T12:00:00"))
    extension = _source_time_extension(normalized)

    assert normalized.external_time == datetime(2026, 8, 30, 12, 0, tzinfo=UTC)
    assert extension.value["assumed_timezone"] == "Etc/UTC"
    assert extension.value["resolution"] == "inferred_workspace_timezone"


def test_runtime_state_injects_workspace_timezone_into_legacy_adapter(tmp_path) -> None:
    runtime_state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path)),
        timezone_provider=lambda: "Asia/Tokyo",
    )
    normalized = runtime_state.information_adapter.adapt(
        _event("2026-08-30T12:00:00")
    )

    assert normalized.external_time == datetime(2026, 8, 30, 3, 0, tzinfo=UTC)
    assert _source_time_extension(normalized).value["assumed_timezone"] == (
        "Asia/Tokyo"
    )


def test_unparseable_source_time_uses_received_at_and_keeps_raw_value() -> None:
    event = _event("not-a-time")
    normalized = LegacyInboundEventAdapter(
        timezone_provider=lambda: "Asia/Shanghai"
    ).adapt(event)
    extension = _source_time_extension(normalized)

    assert normalized.external_time == event.received_at
    assert normalized.external_time != event.occurred_at
    assert extension.value == {
        "raw_source_time": "not-a-time",
        "resolution": "degraded_received_at",
        "sort_basis": "received_at",
    }


def test_missing_source_time_preserves_legacy_occurred_at_semantics() -> None:
    normalized = LegacyInboundEventAdapter().adapt(_event(None))
    extension = _source_time_extension(normalized)

    assert normalized.external_time == datetime(2026, 8, 30, 1, 1, tzinfo=UTC)
    assert extension.value == {
        "raw_source_time": None,
        "resolution": "event_occurred_at",
        "sort_basis": "external_time",
    }


def test_memory_context_fallback_prints_utc_offset_and_iana_label() -> None:
    query = ContextQuery(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        root_event_id=new_event_id(),
        trigger_event_id=new_event_id(),
        event_type="message",
        source_adapter="test",
        source_instance_id="main",
        actor_kind="user",
        actor_external_id="account-1",
        session_id="session-1",
        session_scope="direct",
    )
    rendered = render_memory_context(ContextRetrievalResult(query=query))

    assert re.search(
        r"当前时间：\n\d{4}-\d{2}-\d{2}T[^\n]+\+00:00 \(Etc/UTC\)",
        rendered,
    )
