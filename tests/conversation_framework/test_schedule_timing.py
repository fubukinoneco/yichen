"""Timing wire contracts and pure recurrence boundaries."""

import json
from datetime import datetime, timedelta, timezone

import pytest
from pydantic import TypeAdapter

from core.conversation_framework.schedule_timing import (
    TimingRule,
    next_due,
    previous_due,
    validate_timing,
)

_MAX_MS = 253402300799999
_EPOCH = datetime(1970, 1, 1, tzinfo=timezone.utc)


def _ms(value: str) -> int:
    return (datetime.fromisoformat(value.replace("Z", "+00:00")) - _EPOCH) // timedelta(
        milliseconds=1
    )


def _calendar(frequency="daily", **fields):
    return {
        "kind": "calendar", "frequency": frequency,
        "timezone": "UTC", "local_time": "12:00", **fields,
    }


@pytest.mark.parametrize("wire", [
    {"kind": "once", "at_unix_ms": _MAX_MS},
    {"kind": "interval", "start_unix_ms": 0, "interval_seconds": 60},
    _calendar(),
    _calendar("weekly", weekdays=[4, 0]),
    _calendar("monthly", day=31),
    _calendar("yearly", month=2, day=29),
])
def test_wire_round_trip(wire):
    rule = validate_timing(wire)
    assert rule.model_dump(mode="json") == wire
    encoded = rule.model_dump_json()
    assert validate_timing(json.loads(encoded)) == rule
    assert TypeAdapter(TimingRule).validate_json(encoded, strict=True) == rule


@pytest.mark.parametrize("instant", [0, 1, _MAX_MS])
def test_once_boundaries_and_exhaustion(instant):
    rule = validate_timing({"kind": "once", "at_unix_ms": instant})
    assert previous_due(rule, instant) == instant
    assert previous_due(rule, _MAX_MS) == instant
    assert next_due(rule, instant) is None
    if instant:
        assert next_due(rule, instant - 1) == instant
        assert previous_due(rule, instant - 1) is None


def test_interval_integer_arithmetic_and_exhaustion():
    rule = validate_timing({
        "kind": "interval", "start_unix_ms": 60001, "interval_seconds": 60,
    })
    assert next_due(rule, 0) == 60001
    assert previous_due(rule, 60000) is None
    assert next_due(rule, 60001) == 120001
    assert next_due(rule, 120000) == 120001
    assert previous_due(rule, 120000) == 60001
    assert previous_due(rule, 120001) == 120001
    assert previous_due(rule, _MAX_MS) == 60001 + ((_MAX_MS - 60001) // 60000) * 60000
    assert next_due(rule, _MAX_MS) is None
    edge = validate_timing({
        "kind": "interval", "start_unix_ms": _MAX_MS, "interval_seconds": 10**30,
    })
    assert next_due(edge, _MAX_MS - 1) == _MAX_MS
    assert previous_due(edge, _MAX_MS) == _MAX_MS
    assert next_due(edge, _MAX_MS) is None


@pytest.mark.parametrize("wire,at,previous,following", [
    (_calendar(), "2024-01-01T12:00:00Z",
     "2024-01-01T12:00:00Z", "2024-01-02T12:00:00Z"),
    (_calendar(), "2024-01-01T11:59:59.999Z",
     "2023-12-31T12:00:00Z", "2024-01-01T12:00:00Z"),
    (_calendar("weekly", weekdays=[0, 2]), "2024-01-01T12:00:00Z",
     "2024-01-01T12:00:00Z", "2024-01-03T12:00:00Z"),
    (_calendar("weekly", weekdays=[6]), "2024-01-01T00:00:00Z",
     "2023-12-31T12:00:00Z", "2024-01-07T12:00:00Z"),
    (_calendar("monthly", day=31), "2024-03-30T12:00:00Z",
     "2024-01-31T12:00:00Z", "2024-03-31T12:00:00Z"),
    (_calendar("monthly", day=31), "2024-03-31T12:00:00Z",
     "2024-03-31T12:00:00Z", "2024-05-31T12:00:00Z"),
    (_calendar("yearly", month=2, day=29), "2096-02-29T12:00:00Z",
     "2096-02-29T12:00:00Z", "2104-02-29T12:00:00Z"),
    (_calendar("yearly", month=2, day=29), "2104-02-28T12:00:00Z",
     "2096-02-29T12:00:00Z", "2104-02-29T12:00:00Z"),
])
def test_calendar_recurrences(wire, at, previous, following):
    rule = validate_timing(wire)
    assert previous_due(rule, _ms(at)) == _ms(previous)
    assert next_due(rule, _ms(at)) == _ms(following)


def test_new_york_spring_gap_is_skipped():
    rule = validate_timing(_calendar(timezone="America/New_York", local_time="02:30"))
    before = _ms("2024-03-09T07:30:00Z")
    following = _ms("2024-03-11T06:30:00Z")
    assert next_due(rule, before) == following
    assert previous_due(rule, _ms("2024-03-10T07:30:00Z")) == before
    assert previous_due(rule, following - 1) == before
    assert previous_due(rule, following) == following


def test_new_york_fall_uses_first_fold_only_and_is_stateless():
    rule = validate_timing(_calendar(timezone="America/New_York", local_time="01:30"))
    first = _ms("2024-11-03T05:30:00Z")
    following = _ms("2024-11-04T06:30:00Z")
    assert next_due(rule, first - 1) == first
    assert next_due(rule, first) == following
    # Second-fold 01:15 is later in UTC than first-fold 01:30.
    assert previous_due(rule, _ms("2024-11-03T06:15:00Z")) == first
    assert previous_due(rule, _ms("2024-11-03T06:30:00Z")) == first
    assert next_due(rule, _ms("2024-11-03T06:00:00Z")) == following
    assert next_due(rule, first) == following


@pytest.mark.parametrize("zone,clock,first", [
    ("UTC", "12:00", 43200000),
    ("America/New_York", "23:00", 14400000),
    ("Asia/Tokyo", "09:00", 0),
])
def test_calendar_domain_start_and_past_before_first(zone, clock, first):
    rule = validate_timing(_calendar(timezone=zone, local_time=clock))
    assert previous_due(rule, first) == first
    if first:
        assert previous_due(rule, 0) is None
        assert previous_due(rule, first - 1) is None
        assert next_due(rule, 0) == first
    else:
        assert next_due(rule, 0) == 86400000


@pytest.mark.parametrize("wire", [
    _calendar(local_time="23:59"),
    _calendar("weekly", weekdays=list(range(7)), local_time="23:59"),
    _calendar("monthly", day=31, local_time="23:59"),
    _calendar("yearly", month=12, day=31, local_time="23:59"),
])
def test_calendar_datetime_ceiling(wire):
    rule = validate_timing(wire)
    last = _MAX_MS - 59999
    assert previous_due(rule, _MAX_MS) == last
    assert next_due(rule, last - 1) == last
    assert next_due(rule, last) is None
    assert next_due(rule, _MAX_MS) is None


@pytest.mark.parametrize("zone,last", [
    ("America/New_York", "9999-12-31T04:59:00Z"),
    ("Pacific/Kiritimati", "9999-12-31T09:59:00Z"),
])
def test_timezone_conversion_at_ceiling(zone, last):
    rule = validate_timing(_calendar(timezone=zone, local_time="23:59"))
    assert previous_due(rule, _MAX_MS) == _ms(last)
    assert next_due(rule, _MAX_MS) is None


@pytest.mark.parametrize("bad", [
    -1, _MAX_MS + 1, True, False, 0.0, "0", None,
    float("nan"), float("inf"), float("-inf"),
])
def test_timestamp_validation_is_strict(bad):
    with pytest.raises(ValueError):
        validate_timing({"kind": "once", "at_unix_ms": bad})
    with pytest.raises(ValueError):
        validate_timing({"kind": "interval", "start_unix_ms": bad, "interval_seconds": 60})
    rule = validate_timing({"kind": "once", "at_unix_ms": 0})
    for operation in (next_due, previous_due):
        with pytest.raises(ValueError):
            operation(rule, bad)


@pytest.mark.parametrize("bad", [59, True, False, 60.0, "60", float("nan"), float("inf")])
def test_interval_seconds_are_strict_and_at_least_sixty(bad):
    with pytest.raises(ValueError):
        validate_timing({"kind": "interval", "start_unix_ms": 0, "interval_seconds": bad})


@pytest.mark.parametrize("bad", [[], [0, 0], [-1], [7], [True], [0.0], ["0"], None, (0, 1)])
def test_weekdays_are_strict_unique_and_nonempty(bad):
    with pytest.raises(ValueError):
        validate_timing(_calendar("weekly", weekdays=bad))


@pytest.mark.parametrize("fields", [
    {"kind": "unknown"},
    {"frequency": "hourly"},
    {"weekdays": [0]},
    {"weekdays": None},
    {"day": 1},
    {"month": 1},
    {"frequency": "weekly"},
    {"frequency": "weekly", "weekdays": [0], "day": None},
    {"frequency": "monthly"},
    {"frequency": "monthly", "day": 1, "month": None},
    {"frequency": "monthly", "day": 0},
    {"frequency": "monthly", "day": 32},
    {"frequency": "monthly", "day": True},
    {"frequency": "monthly", "day": 1.0},
    {"frequency": "monthly", "day": float("nan")},
    {"frequency": "yearly", "day": 1},
    {"frequency": "yearly", "month": 2, "day": 30},
    {"frequency": "yearly", "month": 4, "day": 31},
    {"frequency": "yearly", "month": 0, "day": 1},
    {"frequency": "yearly", "month": 13, "day": 1},
    {"frequency": "yearly", "month": True, "day": 1},
    {"frequency": "yearly", "month": 1, "day": 1, "weekdays": None},
    {"timezone": "Invalid/Zone"},
    {"timezone": "../UTC"},
    {"timezone": True},
    {"local_time": "24:00"},
    {"local_time": "1:00"},
    {"local_time": "12:60"},
    {"local_time": "12:00\n"},
    {"local_time": False},
    {"unused": 1},
])
def test_invalid_calendar_selectors_and_wire_fields(fields):
    with pytest.raises(ValueError):
        validate_timing(_calendar(**fields))
