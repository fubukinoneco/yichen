from datetime import datetime, timedelta, timezone

import pytest
from pydantic import TypeAdapter, ValidationError

from core.beichen_hub.contracts import (
    EventId,
    new_attachment_id,
    new_event_id,
    new_execution_id,
    new_invocation_id,
    new_response_id,
    new_run_id,
    new_schedule_id,
    new_snapshot_id,
    new_tool_call_id,
    new_wait_id,
)
from core.beichen_hub.contracts.common import ensure_utc


def test_prefixed_ids_are_stable_and_valid() -> None:
    values = {
        "att_": new_attachment_id(),
        "evt_": new_event_id(),
        "resp_": new_response_id(),
        "run_": new_run_id(),
        "inv_": new_invocation_id(),
        "call_": new_tool_call_id(),
        "exec_": new_execution_id(),
        "wait_": new_wait_id(),
        "sched_": new_schedule_id(),
        "snap_": new_snapshot_id(),
    }
    for prefix, value in values.items():
        assert value.startswith(prefix)
        assert len(value) == len(prefix) + 32

    assert TypeAdapter(EventId).validate_python(values["evt_"]) == values["evt_"]
    with pytest.raises(ValidationError):
        TypeAdapter(EventId).validate_python("run_" + "a" * 32)


def test_datetime_requires_timezone_and_normalizes_to_utc() -> None:
    with pytest.raises(ValueError, match="timezone"):
        ensure_utc(datetime(2026, 1, 1))

    local = datetime(
        2026,
        1,
        1,
        8,
        tzinfo=timezone(timedelta(hours=8)),
    )
    normalized = ensure_utc(local)
    assert normalized.tzinfo == timezone.utc
    assert normalized.hour == 0
