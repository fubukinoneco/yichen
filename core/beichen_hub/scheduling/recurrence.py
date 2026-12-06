"""Small, calendar-aware recurrence helpers for persistent schedules.

The schedule table stores the next UTC instant, while this module keeps the
user's rule in local calendar terms.  That distinction is important for DST
and for dates such as the 31st of a month: an absent local date is skipped,
never silently moved to a neighbouring date.
"""

from __future__ import annotations

from datetime import date, datetime, time, timedelta, timezone
from enum import StrEnum
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

from pydantic import AliasChoices, Field, field_validator, model_validator

from ..contracts.common import ContractModel, ensure_utc


class CalendarFrequency(StrEnum):
    DAILY = "daily"
    WEEKLY = "weekly"
    MONTHLY = "monthly"
    YEARLY = "yearly"


class CalendarRule(ContractModel):
    """A deliberately small local-calendar recurrence definition.

    ``local_time`` is a 24-hour ``HH:MM`` or ``HH:MM:SS`` value.  ``time`` is
    accepted as an input alias because it is the natural name used by the
    schedule tool; the canonical stored field remains ``local_time``.
    Weekly rules use ISO weekday numbers (Monday=0, Sunday=6).  Monthly and
    yearly rules retain their requested day and skip periods in which that day
    does not exist.
    """

    frequency: CalendarFrequency
    timezone: str = Field(default="UTC", min_length=1, max_length=128)
    local_time: str = Field(
        default="00:00",
        min_length=5,
        max_length=8,
        validation_alias=AliasChoices("local_time", "time"),
    )
    weekdays: tuple[int, ...] = Field(default=(), min_length=0, max_length=7)
    weekday: int | None = Field(default=None, ge=0, le=6)
    day: int | None = Field(default=None, ge=1, le=31)
    month: int | None = Field(default=None, ge=1, le=12)

    @field_validator("timezone")
    @classmethod
    def validate_timezone(cls, value: str) -> str:
        value = value.strip()
        if not value:
            raise ValueError("calendar timezone cannot be blank")
        try:
            ZoneInfo(value)
        except (ZoneInfoNotFoundError, ValueError) as exc:
            raise ValueError("calendar timezone must be an IANA timezone") from exc
        return value

    @field_validator("local_time")
    @classmethod
    def validate_local_time(cls, value: str) -> str:
        value = value.strip()
        if len(value) not in (5, 8):
            raise ValueError("calendar local_time must be HH:MM or HH:MM:SS")
        try:
            parsed = time.fromisoformat(value)
        except ValueError as exc:
            raise ValueError("calendar local_time must be HH:MM or HH:MM:SS") from exc
        if parsed.tzinfo is not None:
            raise ValueError("calendar local_time cannot contain a timezone")
        return parsed.isoformat(timespec="seconds" if len(value) == 8 else "minutes")

    @field_validator("weekdays")
    @classmethod
    def validate_weekdays(cls, value: tuple[int, ...]) -> tuple[int, ...]:
        if any(isinstance(item, bool) or item < 0 or item > 6 for item in value):
            raise ValueError("calendar weekdays must use Monday=0 through Sunday=6")
        return tuple(sorted(set(value)))

    @model_validator(mode="after")
    def validate_rule(self) -> "CalendarRule":
        if self.frequency == CalendarFrequency.DAILY:
            if self.weekdays or self.weekday is not None or self.day is not None or self.month is not None:
                raise ValueError("daily calendar rules cannot include date selectors")
        elif self.frequency == CalendarFrequency.WEEKLY:
            selected = self.weekdays or (() if self.weekday is None else (self.weekday,))
            if not selected:
                raise ValueError("weekly calendar rules require weekdays")
            if self.day is not None or self.month is not None:
                raise ValueError("weekly calendar rules cannot include month/day")
        elif self.frequency == CalendarFrequency.MONTHLY:
            if self.day is None or self.weekday is not None or self.weekdays or self.month is not None:
                raise ValueError("monthly calendar rules require only day")
        elif self.frequency == CalendarFrequency.YEARLY:
            if self.month is None or self.day is None or self.weekday is not None or self.weekdays:
                raise ValueError("yearly calendar rules require month and day")
        return self

    @property
    def zone(self) -> ZoneInfo:
        return ZoneInfo(self.timezone)

    @property
    def local_clock(self) -> time:
        return time.fromisoformat(self.local_time)

    @property
    def selected_weekdays(self) -> tuple[int, ...]:
        if self.weekdays:
            return self.weekdays
        if self.weekday is not None:
            return (self.weekday,)
        return ()


# The name is intentionally exported as a synonym for callers that describe
# the value as a schedule instead of a rule.
CalendarSchedule = CalendarRule


def next_calendar_occurrence(
    rule: CalendarRule,
    after: datetime,
    *,
    inclusive: bool = False,
) -> datetime:
    """Return the next valid UTC occurrence after ``after``.

    The bounded search is sufficient for all supported rules: daily/weekly
    need at most eight days, monthly at most 32, and yearly at most eight
    years (to cover a leap-day rule).  A rule with no valid date in the search
    window is rejected instead of inventing a shifted date.
    """

    after_utc = ensure_utc(after)
    local_after = after_utc.astimezone(rule.zone)
    start_day = local_after.date()
    if rule.frequency == CalendarFrequency.YEARLY:
        max_days = 366 * 8 + 2
    elif rule.frequency == CalendarFrequency.MONTHLY:
        max_days = 366
    elif rule.frequency == CalendarFrequency.WEEKLY:
        max_days = 14
    else:
        max_days = 3

    for offset in range(max_days + 1):
        candidate_day = start_day + timedelta(days=offset)
        if not _date_matches(rule, candidate_day):
            continue
        candidate_local = datetime.combine(candidate_day, rule.local_clock).replace(
            tzinfo=rule.zone
        )
        candidate_utc = candidate_local.astimezone(timezone.utc)
        if candidate_utc > after_utc or (inclusive and candidate_utc == after_utc):
            return candidate_utc
    raise ValueError("calendar rule has no valid occurrence in its search window")


def calendar_occurrences_between(
    rule: CalendarRule,
    start: datetime,
    end: datetime,
) -> list[datetime]:
    """Return valid occurrences in ``[start, end]`` in chronological order."""

    start_utc = ensure_utc(start)
    end_utc = ensure_utc(end)
    if end_utc < start_utc:
        return []
    result: list[datetime] = []
    cursor = start_utc
    while True:
        try:
            value = next_calendar_occurrence(rule, cursor, inclusive=True)
        except ValueError:
            break
        if value > end_utc:
            break
        if result and value <= result[-1]:
            break
        result.append(value)
        cursor = value + timedelta(microseconds=1)
    return result


def _date_matches(rule: CalendarRule, candidate: date) -> bool:
    if rule.frequency == CalendarFrequency.DAILY:
        return True
    if rule.frequency == CalendarFrequency.WEEKLY:
        return candidate.weekday() in rule.selected_weekdays
    if rule.frequency == CalendarFrequency.MONTHLY:
        return rule.day is not None and candidate.day == rule.day
    return (
        rule.month is not None
        and rule.day is not None
        and candidate.month == rule.month
        and candidate.day == rule.day
    )
