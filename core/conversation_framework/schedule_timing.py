"""Pure recurrence rules for the separately owned workbench scheduler."""

from __future__ import annotations

from datetime import date, datetime, timedelta, timezone
from typing import Annotated, Any, Literal
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

from dateutil.rrule import DAILY, MONTHLY, WEEKLY, YEARLY, rrule
from dateutil.tz import datetime_exists
from pydantic import Field, TypeAdapter, field_validator, model_validator

from .wire import StrictModel

__all__ = [
    "OnceRule", "IntervalRule", "DailyRule", "WeeklyRule", "MonthlyRule",
    "YearlyRule", "CalendarRule", "TimingRule", "validate_timing",
    "next_due", "previous_due",
]

_MAX_MS = 253402300799999
_EPOCH = datetime(1970, 1, 1, tzinfo=timezone.utc)
_MILLISECOND = timedelta(milliseconds=1)
_UnixMs = Annotated[int, Field(ge=0, le=_MAX_MS)]
_Day = Annotated[int, Field(ge=1, le=31)]
# Nearby reverse windows; eight years covers non-leap-century leap-day gaps.
_FREQUENCIES = {
    "daily": (DAILY, 3), "weekly": (WEEKLY, 9),
    "monthly": (MONTHLY, 64), "yearly": (YEARLY, 8 * 366 + 3),
}


class OnceRule(StrictModel):
    kind: Literal["once"]
    at_unix_ms: _UnixMs


class IntervalRule(StrictModel):
    kind: Literal["interval"]
    start_unix_ms: _UnixMs
    interval_seconds: int = Field(ge=60)


class _CalendarBase(StrictModel):
    kind: Literal["calendar"]
    timezone: str
    local_time: str = Field(
        min_length=5, max_length=5, pattern=r"^(?:[01][0-9]|2[0-3]):[0-5][0-9]$"
    )

    @field_validator("timezone")
    @classmethod
    def valid_zone(cls, value: str) -> str:
        try:
            ZoneInfo(value)
        except (ZoneInfoNotFoundError, ValueError) as exc:
            raise ValueError("timezone must be an IANA zone key") from exc
        return value


class DailyRule(_CalendarBase):
    frequency: Literal["daily"]


class WeeklyRule(_CalendarBase):
    frequency: Literal["weekly"]
    weekdays: list[Annotated[int, Field(ge=0, le=6)]] = Field(min_length=1, max_length=7)

    @field_validator("weekdays")
    @classmethod
    def unique_weekdays(cls, value: list[int]) -> list[int]:
        if len(set(value)) != len(value):
            raise ValueError("weekdays must be unique")
        return value


class MonthlyRule(_CalendarBase):
    frequency: Literal["monthly"]
    day: _Day


class YearlyRule(_CalendarBase):
    frequency: Literal["yearly"]
    day: _Day
    month: int = Field(ge=1, le=12)

    @model_validator(mode="after")
    def possible_month_day(self) -> YearlyRule:
        date(2000, self.month, self.day)
        return self


# Separate variants forbid even null unused selectors and serialize cleanly.
CalendarRule = Annotated[
    DailyRule | WeeklyRule | MonthlyRule | YearlyRule, Field(discriminator="frequency")
]
TimingRule = Annotated[OnceRule | IntervalRule | CalendarRule, Field(discriminator="kind")]
_ADAPTER = TypeAdapter(TimingRule)


def validate_timing(value: Any) -> TimingRule:
    """Validate wire fields without coercion or ignored selectors."""
    if isinstance(value, (OnceRule, IntervalRule, _CalendarBase)):
        value = value.model_dump()
    return _ADAPTER.validate_python(value, strict=True)


def _timestamp(value: int) -> int:
    if type(value) is not int or not 0 <= value <= _MAX_MS:
        raise ValueError("timestamp must be an integer in 0..253402300799999")
    return value


def _calendar_due(rule: CalendarRule, stamp: int, forward: bool) -> int | None:
    zone = ZoneInfo(rule.timezone)
    frequency, width = _FREQUENCIES[rule.frequency]
    hour, minute = map(int, rule.local_time.split(":"))
    selectors: dict[str, Any] = dict(byhour=hour, byminute=minute, bysecond=0, wkst=0)
    if isinstance(rule, WeeklyRule):
        selectors["byweekday"] = rule.weekdays
    if isinstance(rule, (MonthlyRule, YearlyRule)):
        selectors["bymonthday"] = rule.day
    if isinstance(rule, YearlyRule):
        selectors["bymonth"] = rule.month
    # Padded UTC calendar dates avoid fold-sensitive wall-time comparisons.
    anchor = (_EPOCH + timedelta(milliseconds=stamp)).replace(
        hour=0, minute=0, second=0, microsecond=0, tzinfo=zone
    )
    floor = _EPOCH.astimezone(zone).replace(
        hour=0, minute=0, second=0, microsecond=0, fold=0
    )
    seed = max(floor, anchor - timedelta(days=2 if forward else width))
    try:
        end = anchor + timedelta(days=2)
    except OverflowError:
        end = datetime.max.replace(tzinfo=zone)
    while True:
        source = iter(rrule(frequency, dtstart=seed, **selectors))
        best: int | None = None
        while True:
            try:
                candidate = next(source).replace(fold=0)
            except (StopIteration, OverflowError, ValueError):
                break  # dateutil can step into year 10000 at exhaustion.
            if not forward and candidate > end:
                break
            due = (candidate - _EPOCH) // _MILLISECOND
            if not 0 <= due <= _MAX_MS or (due <= stamp if forward else due > stamp):
                continue
            try:
                if not datetime_exists(candidate):
                    continue
            except (OverflowError, ValueError):
                continue  # A nonexistent instant may round-trip beyond the ceiling.
            if forward:
                return due
            best = due if best is None else max(best, due)
        if best is not None or forward or seed == floor:
            return best
        end = seed
        seed = max(floor, seed - timedelta(days=width))


def next_due(rule: TimingRule, after_ms: int) -> int | None:
    """Return the first supported occurrence strictly after after_ms."""
    rule = validate_timing(rule)
    after_ms = _timestamp(after_ms)
    if isinstance(rule, OnceRule):
        return rule.at_unix_ms if rule.at_unix_ms > after_ms else None
    if isinstance(rule, IntervalRule):
        step = rule.interval_seconds * 1000
        count = max(0, (after_ms - rule.start_unix_ms) // step + 1)
        due = rule.start_unix_ms + count * step
        return due if due <= _MAX_MS else None
    return _calendar_due(rule, after_ms, True)


def previous_due(rule: TimingRule, at_ms: int) -> int | None:
    """Return the latest supported occurrence at or before at_ms."""
    rule = validate_timing(rule)
    at_ms = _timestamp(at_ms)
    if isinstance(rule, OnceRule):
        return rule.at_unix_ms if rule.at_unix_ms <= at_ms else None
    if isinstance(rule, IntervalRule):
        if at_ms < rule.start_unix_ms:
            return None
        step = rule.interval_seconds * 1000
        return rule.start_unix_ms + ((at_ms - rule.start_unix_ms) // step) * step
    return _calendar_due(rule, at_ms, False)
