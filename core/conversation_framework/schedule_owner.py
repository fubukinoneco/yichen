"""Bounded CONTROL-only schedule ownership; no authorization or dispatch."""

from __future__ import annotations

from collections.abc import Callable
from threading import RLock
from typing import Annotated, Literal
from uuid import uuid4

from pydantic import Field, JsonValue, TypeAdapter

from .contracts import FrameworkError
from .schedule_contracts import (
    UNRESOLVED_OUTCOMES, ControlReceipt, MutationResult, ObjectId,
    OccurrenceRecord, OwnerKey, Revision, ScheduleDefinition, ScheduleRecord,
    ScheduleState, UnixMs, occurrence_id_for, operation_key,
)
from .schedule_store import ScheduleStateStore
from .schedule_timing import OnceRule, next_due, previous_due
from .schedule_models import ModelScheduleDefinition, ScheduleSource
from .storage import canonical, digest

_ID = TypeAdapter(ObjectId)
_REVISION = TypeAdapter(Revision)
_CLOCK = TypeAdapter(UnixMs)
_BOOL = TypeAdapter(bool)
_CLAIM_LIMIT = TypeAdapter(Annotated[int, Field(strict=True, ge=1, le=128)])
_OUTCOME = TypeAdapter(Literal[
    "claimed", "accepted", "unknown", "rejected", "completed", "failed",
    "cancelled", "missed",
])
_MAX_OCCURRENCES = 1024
_ARCHIVE_BATCH = 16
# No transition returns to claimed. Accepted work cannot subsequently be
# classified as never dispatched. Unknown requires explicit reconciliation;
# it cannot be converted into another dispatchable claim or acceptance.
_TRANSITIONS = {
    "claimed": frozenset({
        "accepted", "unknown", "rejected", "completed", "failed", "cancelled",
        "missed",
    }),
    "accepted": frozenset({"unknown", "completed", "failed", "cancelled"}),
    "unknown": frozenset({
        "rejected", "completed", "failed", "cancelled", "missed",
    }),
}


def _random_id() -> str:
    return uuid4().hex


def _due(definition: ScheduleDefinition, now: int, *, model_request: bool = False) -> int | None:
    if not definition.enabled:
        return None
    rule = definition.timing
    if model_request and isinstance(rule, OnceRule) and rule.at_unix_ms <= now:
        raise FrameworkError("schedule_time_not_future")
    return now if previous_due(rule, now) == now else next_due(rule, now)


def latest_occurrences(state: ScheduleState) -> dict[str, OccurrenceRecord]:
    """Latest hot occurrence of each live schedule, not an archive scan."""
    def order(item):
        return item.claimed_at_unix_ms, item.schedule.revision, item.due_unix_ms, item.occurrence_id

    latest = {}
    for item in state.occurrences.values():
        uid = item.schedule.schedule_id
        if uid in state.schedules and (uid not in latest or order(item) > order(latest[uid])):
            latest[uid] = item
    return latest


class ScheduleOwner:
    """Host-only CONTROL policy, not an authentication or authorization boundary.

    OwnerKey is metadata, NOT authentication or a permission grant. The caller
    must freshly authenticate the owner and required rights on EVERY call,
    including reads and exact operation replays. Malformed arguments use the
    supplied strict model/type validators. Generation conflicts are not retried.

    Occurrence methods are CONTROL metadata, never execution or a grant. The
    host must supply a freshly authenticated identity to EVERY actual effect
    and call current_claim_denial immediately beforehand. No denial is not an
    authorization grant. The effect must use the claimed definition snapshot.

    Only newly committed claims are returned, never recovered unresolved work.
    Storage-unknown failures propagate without retry: stop, reopen the store,
    inspect durable metadata and explicitly reconcile without retrying an
    effect. Never automatically dispatch recovered claimed/accepted/unknown
    occurrences. Receipts must contain bounded result metadata, not grants,
    credentials or authentication proofs.
    """

    def __init__(
        self, store: ScheduleStateStore, *, now_ms: Callable[[], int],
        new_id: Callable[[], str] = _random_id,
    ) -> None:
        self._store = store
        self._now_ms = now_ms
        self._new_id = new_id
        self._lock = RLock()

    def list(self, owner: OwnerKey) -> tuple[str, ...]:
        owner = OwnerKey.model_validate(owner)
        with self._lock:
            state = self._store.snapshot()
            return tuple(sorted(
                key for key, record in state.schedules.items() if record.owner == owner
            ))

    def inspect(self, owner: OwnerKey, schedule_id: str) -> ScheduleRecord:
        owner = OwnerKey.model_validate(owner)
        schedule_id = _ID.validate_python(schedule_id)
        with self._lock:
            return self._find(self._store.snapshot(), owner, schedule_id)

    def create(
        self, owner: OwnerKey, operation_id: str, definition: ScheduleDefinition | ModelScheduleDefinition, *,
        source: ScheduleSource | None = None,
    ) -> MutationResult:
        return self._mutate(
            owner, operation_id, "create", definition=definition, source=source,
        )

    def update(
        self, owner: OwnerKey, operation_id: str, schedule_id: str,
        expected_revision: int, definition: ScheduleDefinition | ModelScheduleDefinition,
    ) -> MutationResult:
        return self._mutate(
            owner, operation_id, "update",
            schedule_id=_ID.validate_python(schedule_id),
            expected_revision=_REVISION.validate_python(expected_revision),
            definition=definition,
        )

    def set_enabled(
        self, owner: OwnerKey, operation_id: str, schedule_id: str,
        expected_revision: int, enabled: bool, *, model_request: bool = False,
    ) -> MutationResult:
        return self._mutate(
            owner, operation_id, "set_enabled",
            schedule_id=_ID.validate_python(schedule_id),
            expected_revision=_REVISION.validate_python(expected_revision),
            enabled=_BOOL.validate_python(enabled, strict=True),
            model_request=model_request,
        )

    def remove(
        self, owner: OwnerKey, operation_id: str, schedule_id: str,
        expected_revision: int,
    ) -> MutationResult:
        return self._mutate(
            owner, operation_id, "remove",
            schedule_id=_ID.validate_python(schedule_id),
            expected_revision=_REVISION.validate_python(expected_revision),
        )

    def claim_due(
        self, owner: OwnerKey, now_ms: int, limit: int = 32, *,
        active_window_start_ms: int | None = None,
    ) -> list[OccurrenceRecord]:
        """Atomically persist and return at most limit NEW detached claims.

        limit is a strict integer in 1..128. Time must not precede this owner's
        current schedule or unresolved occurrence timestamps. One unresolved
        occurrence blocks its schedule across ALL revisions, including after
        restart; this is not a retry queue.

        now_ms and any non-None active_window_start_ms are strict UnixMs values.
        An active window must start at or before now. None is a cold/restart tick:
        skip discards older slots but permits a slot exactly at now. With an
        active window, skip selects the latest due slot in the inclusive range
        [active_window_start_ms, now_ms]; older downtime slots are skipped.
        latest is unchanged: it selects the latest slot at or before now,
        independently of the active window. Neither policy goes before the
        persisted cursor. Skipped ranges only advance the cursor, without
        materializing an unbounded missed history. On a claim or skip the cursor
        becomes strictly after now, or None if exhausted.

        The host must supply only its last successful continuous-poll boundary,
        never a persisted restart timestamp. If batch-limited, keep that boundary
        unchanged until the eligible backlog is drained. The inclusive lower
        bound preserves a slot exactly at the previous boundary left unclaimed
        because of the limit; the durable cursor prevents duplicate claims.

        The batch, including skipped cursors, commits once before anything is
        returned. At hot capacity only immutable settled occurrences can be
        archived, verified and removed in the same hot commit as new claims.
        Insufficient capacity or an uncertain archive write never advances a
        cursor or returns a claim. Returned claims still require the host's
        fresh authentication and just-before-effect denial check.
        """
        owner = OwnerKey.model_validate(owner)
        now = _CLOCK.validate_python(now_ms)
        limit = _CLAIM_LIMIT.validate_python(limit)
        window_start = (
            now if active_window_start_ms is None
            else _CLOCK.validate_python(active_window_start_ms)
        )
        if window_start > now:
            raise ValueError("active_window_start_ms must not exceed now_ms")
        with self._lock:
            state = self._store.snapshot()
            records = [
                record for record in state.schedules.values()
                if record.owner == owner
            ]
            if any(now < record.updated_at_unix_ms for record in records) or any(
                item.schedule.owner == owner
                and item.outcome in UNRESOLVED_OUTCOMES
                and now < item.updated_at_unix_ms
                for item in state.occurrences.values()
            ):
                raise FrameworkError("schedule_clock_regressed")

            unresolved = {
                item.schedule.schedule_id for item in state.occurrences.values()
                if item.outcome in UNRESOLVED_OUTCOMES
            }
            candidates = sorted(
                (
                    record for record in records
                    if record.definition.enabled
                    and record.schedule_id not in unresolved
                    and record.next_due_unix_ms is not None
                    and record.next_due_unix_ms <= now
                ),
                key=lambda record: (record.next_due_unix_ms, record.schedule_id),
            )
            claimed_ids: list[str] = []
            changed = False
            for record in candidates:
                if len(claimed_ids) >= limit:
                    break
                cursor = record.next_due_unix_ms
                assert cursor is not None
                rule = record.definition.timing
                latest = previous_due(rule, now)
                if (
                    previous_due(rule, cursor) != cursor
                    or latest is None
                    or latest < cursor
                ):
                    raise FrameworkError("schedule_state_invalid")
                due = (
                    latest
                    if record.definition.missed_policy == "latest" or latest >= window_start
                    else None
                )
                following = next_due(rule, now)
                if following is not None and following <= now:
                    raise FrameworkError("schedule_state_invalid")

                if due is not None:
                    occurrence_id = occurrence_id_for(record, due)
                    if (occurrence_id in state.occurrences
                            or self._store.archived(owner, occurrence_id) is not None):
                        raise FrameworkError("schedule_occurrence_conflict")
                    state.occurrences[occurrence_id] = OccurrenceRecord(
                        occurrence_id=occurrence_id,
                        schedule=record,
                        due_unix_ms=due,
                        claimed_at_unix_ms=now,
                        updated_at_unix_ms=now,
                        outcome="claimed",
                        receipt={},
                    )
                    claimed_ids.append(occurrence_id)

                # Replace the current row, never the occurrence's historical
                # snapshot. Cursor movement does not revise the definition.
                state.schedules[record.schedule_id] = ScheduleRecord.model_validate({
                    **record.model_dump(mode="python"),
                    "next_due_unix_ms": following,
                    "updated_at_unix_ms": now,
                })
                changed = True

            if not changed:
                return []
            if len(state.occurrences) > _MAX_OCCURRENCES:
                overflow = len(state.occurrences) - _MAX_OCCURRENCES
                settled = sorted(
                    (item for item in state.occurrences.values() if item.outcome not in UNRESOLVED_OUTCOMES),
                    key=lambda item: (item.updated_at_unix_ms, item.occurrence_id),
                )
                if len(settled) < overflow:
                    raise FrameworkError("schedule_capacity")
                # Keep the latest receipt for a live schedule in the hot projection
                # unless it is actually needed for capacity, not just batch headroom.
                live_latest = {item.occurrence_id for item in latest_occurrences(state).values()}
                archived = [item for item in settled if item.occurrence_id not in live_latest][:max(overflow, _ARCHIVE_BATCH)]
                if len(archived) < overflow:
                    archived.extend([item for item in settled if item.occurrence_id in live_latest][:overflow - len(archived)])
                self._store.retain_settled(state.generation, archived)
                for item in archived:
                    del state.occurrences[item.occurrence_id]
            committed = self._store.commit(state.generation, state)
            return [committed.occurrences[key] for key in claimed_ids]

    def record_outcome(
        self, owner: OwnerKey, occurrence_id: str, expected_outcome: str,
        outcome: str, receipt: dict[str, JsonValue], now_ms: int,
    ) -> OccurrenceRecord:
        """CAS an observed outcome and return detached durable metadata.

        claimed may become accepted, unknown, or terminal. accepted may become
        unknown/completed/failed/cancelled. unknown may only become terminal by
        explicit reconciliation. There are no same-state updates or transitions
        back to claimed, and terminal states are absorbing.

        An identical terminal outcome AND canonical JSON receipt is an
        idempotent replay, even with the original expected_outcome or an older
        valid clock; it performs no write and preserves the original timestamp.
        Otherwise expected_outcome must match and the transition must be legal.
        A changing outcome requires time at least the occurrence's and any
        surviving current schedule's updated timestamp.

        This records observations, not permission to perform an effect. Edits
        and removal do not prevent reconciliation of a historical occurrence.
        The snapshot and control receipts are never changed. A transition
        replaces the current outcome receipt; terminal receipts are immutable.
        No generation or storage-unknown failure is automatically retried.
        """
        owner = OwnerKey.model_validate(owner)
        occurrence_id = _ID.validate_python(occurrence_id)
        expected_outcome = _OUTCOME.validate_python(expected_outcome)
        outcome = _OUTCOME.validate_python(outcome)
        now = _CLOCK.validate_python(now_ms)
        with self._lock:
            state = self._store.snapshot()
            prior = self._retained(state, owner, occurrence_id)
            if prior is None or prior.schedule.owner != owner:
                raise FrameworkError("schedule_occurrence_not_found")

            # Validate/copy the bounded JSON receipt before comparing a replay.
            # Keep the existing timestamp until clock/CAS checks have passed.
            candidate = OccurrenceRecord.model_validate({
                **prior.model_dump(mode="python"),
                "outcome": outcome,
                "receipt": receipt,
            })
            if prior.outcome not in UNRESOLVED_OUTCOMES:
                if (
                    prior.outcome == outcome
                    and canonical(prior.receipt) == canonical(candidate.receipt)
                ):
                    return prior
                raise FrameworkError("schedule_occurrence_conflict")
            if (
                prior.outcome != expected_outcome
                or outcome not in _TRANSITIONS[prior.outcome]
            ):
                raise FrameworkError("schedule_occurrence_conflict")

            current = state.schedules.get(prior.schedule.schedule_id)
            if now < prior.updated_at_unix_ms or (
                current is not None and now < current.updated_at_unix_ms
            ):
                raise FrameworkError("schedule_clock_regressed")
            state.occurrences[occurrence_id] = OccurrenceRecord.model_validate({
                **candidate.model_dump(mode="python"),
                "updated_at_unix_ms": now,
            })
            return self._store.commit(
                state.generation, state,
            ).occurrences[occurrence_id]

    def current_claim_denial(
        self, owner: OwnerKey, occurrence_id: str,
    ) -> str | None:
        """Return a generic local denial, or None (NEVER an authorization grant).

        The host must freshly authenticate and check immediately before the
        initial effect, using the claimed snapshot rather than a new definition.
        Missing, foreign, non-claimed, paused, removed or revised claims all give
        the same denial. accepted/unknown are not invitations to redispatch.
        Storage errors propagate and must also stop effects.

        This read neither reserves the current revision nor closes a race with
        later edits. The host owns any required effect/edit serialization. It
        must not use this check to redispatch recovered unresolved occurrences.
        """
        owner = OwnerKey.model_validate(owner)
        occurrence_id = _ID.validate_python(occurrence_id)
        with self._lock:
            state = self._store.snapshot()
            occurrence = state.occurrences.get(occurrence_id)
            if (
                occurrence is None
                or occurrence.schedule.owner != owner
                or occurrence.outcome != "claimed"
            ):
                return "schedule_claim_denied"
            current = state.schedules.get(occurrence.schedule.schedule_id)
            if (
                current is None
                or current.owner != owner
                or not current.definition.enabled
                or current.revision != occurrence.schedule.revision
                or current.definition != occurrence.schedule.definition
            ):
                return "schedule_claim_denied"
            return None

    def _unresolved_page(
        self, owner: OwnerKey, *, after: str | None, limit: int,
    ) -> list[OccurrenceRecord]:
        """One circular page of detached metadata for observation, never dispatch."""
        owner = OwnerKey.model_validate(owner)
        limit = _CLAIM_LIMIT.validate_python(limit)
        if after is not None:
            after = _ID.validate_python(after)
        with self._lock:
            items = sorted(
                (item for item in self._store.snapshot().occurrences.values()
                 if item.schedule.owner == owner and item.outcome in UNRESOLVED_OUTCOMES),
                key=lambda item: item.occurrence_id,
            )
            if after is None:
                return items[:limit]
            later = [item for item in items if item.occurrence_id > after]
            return (later + items[:len(items) - len(later)])[:limit]

    def _retained(self, state: ScheduleState, owner: OwnerKey, occurrence_id: str) -> OccurrenceRecord | None:
        hot = state.occurrences.get(occurrence_id)
        if hot is not None and hot.schedule.owner != owner:
            return None
        saved = self._store.archived(owner, occurrence_id)
        if hot is not None and saved is not None and canonical(hot.model_dump(mode="json")) != canonical(
            saved.model_dump(mode="json")
        ):
            raise FrameworkError("schedule_archive_conflict")
        return hot if hot is not None else saved

    def _occurrence(self, owner: OwnerKey, occurrence_id: str) -> OccurrenceRecord:
        owner = OwnerKey.model_validate(owner)
        occurrence_id = _ID.validate_python(occurrence_id)
        with self._lock:
            item = self._retained(self._store.snapshot(), owner, occurrence_id)
            if item is None:
                raise FrameworkError("schedule_occurrence_not_found")
            return item

    def _occurrence_page(
        self, owner: OwnerKey, *, after: str | None = None, limit: int = 32,
    ) -> tuple[list[OccurrenceRecord], str | None]:
        """Private owner-scoped diagnostics; never used to redispatch an occurrence."""
        owner = OwnerKey.model_validate(owner)
        limit = _CLAIM_LIMIT.validate_python(limit)
        if after is not None:
            after = _ID.validate_python(after)
        with self._lock:
            state = self._store.snapshot()
            hot = sorted((item for item in state.occurrences.values() if item.schedule.owner == owner
                          and (after is None or item.occurrence_id > after)),
                         key=lambda item: item.occurrence_id)[:limit + 1]
            archived = self._store.archived_page(owner, after=after, limit=limit + 1)
            by_id = {item.occurrence_id: item for item in hot}
            for item in archived:
                live = state.occurrences.get(item.occurrence_id)
                if live is not None and canonical(live.model_dump(mode="json")) != canonical(
                    item.model_dump(mode="json")
                ):
                    raise FrameworkError("schedule_archive_conflict")
                by_id[item.occurrence_id] = item
            ids = sorted(by_id)[:limit + 1]
            return [by_id[uid] for uid in ids[:limit]], ids[limit - 1] if len(ids) > limit else None

    def _has_enabled(self, owner: OwnerKey) -> bool:
        owner = OwnerKey.model_validate(owner)
        with self._lock:
            return any(row.owner == owner and row.definition.enabled
                       for row in self._store.snapshot().schedules.values())

    @staticmethod
    def _find(
        state: ScheduleState, owner: OwnerKey, schedule_id: str,
    ) -> ScheduleRecord:
        record = state.schedules.get(schedule_id)
        if record is None or record.owner != owner:
            raise FrameworkError("schedule_not_found")
        return record

    def _mutate(
        self, owner: OwnerKey, operation_id: str, command: str, *,
        schedule_id: str | None = None, expected_revision: int | None = None,
        definition: ScheduleDefinition | ModelScheduleDefinition | None = None, enabled: bool | None = None,
        source: ScheduleSource | None = None, model_request: bool = False,
    ) -> MutationResult:
        owner = OwnerKey.model_validate(owner)
        key = operation_key(owner, operation_id)
        if isinstance(definition, ModelScheduleDefinition):
            model_request = True
            definition = ModelScheduleDefinition.model_validate(definition)
        elif definition is not None:
            definition = ScheduleDefinition.model_validate(definition)
        fingerprint = digest({
            "command": command,
            "schedule_id": schedule_id,
            "expected_revision": expected_revision,
            "definition": (
                definition.model_dump(mode="json") if definition is not None else None
            ),
            "enabled": enabled,
            **({} if source is None else {"source": source.model_dump(mode="json")}),
        })
        with self._lock:
            state = self._store.snapshot()
            prior = state.operations.get(key)
            if prior is not None:
                if prior.fingerprint != fingerprint:
                    raise FrameworkError("schedule_operation_conflict")
                # The snapshot is detached. Do not consult the current row or clock.
                return prior.result

            record = None
            if command != "create":
                assert schedule_id is not None
                record = self._find(state, owner, schedule_id)
                if record.revision != expected_revision:
                    raise FrameworkError("schedule_revision_conflict")

            now = _CLOCK.validate_python(self._now_ms())
            if record is not None and now < record.updated_at_unix_ms:
                raise FrameworkError("schedule_clock_regressed")
            if len(state.operations) >= 2048 or (
                command == "create" and len(state.schedules) >= 128
            ):
                raise FrameworkError("schedule_capacity")

            if isinstance(definition, ModelScheduleDefinition):
                # Pin a relative delay to the commit clock, not the model or approval clock.
                try:
                    definition = definition.resolve(now)
                except ValueError:
                    raise FrameworkError("schedule_request_invalid") from None

            changed = True
            if command == "create":
                assert definition is not None
                due = _due(definition, now, model_request=model_request)
                schedule_id = _ID.validate_python(self._new_id())
                if (
                    schedule_id in state.schedules
                    or any(
                        item.schedule.schedule_id == schedule_id
                        for item in state.occurrences.values()
                    )
                    or any(
                        item.result.schedule_id == schedule_id
                        for item in state.operations.values()
                    )
                ):
                    raise FrameworkError("schedule_id_conflict")
                record = ScheduleRecord(
                    schedule_id=schedule_id, owner=owner, revision=1,
                    definition=definition, next_due_unix_ms=due,
                    created_at_unix_ms=now, updated_at_unix_ms=now, source=source,
                )
            elif command == "remove":
                assert record is not None
                # Occurrences and all previous control receipts are untouched.
                del state.schedules[record.schedule_id]
            else:
                assert record is not None
                if command == "set_enabled":
                    definition = ScheduleDefinition.model_validate({
                        **record.definition.model_dump(mode="python"),
                        "enabled": enabled,
                    })
                assert definition is not None
                changed = definition != record.definition
                if (model_request and command == "set_enabled" and enabled and not changed
                        and record.next_due_unix_ms is None):
                    _due(definition, now, model_request=True)
                if changed:
                    due = record.next_due_unix_ms
                    if (
                        definition.timing != record.definition.timing
                        or definition.enabled != record.definition.enabled
                    ):
                        due = _due(definition, now, model_request=model_request)
                    record = ScheduleRecord.model_validate({
                        **record.model_dump(mode="python"),
                        "revision": record.revision + 1,
                        "definition": definition,
                        "next_due_unix_ms": due,
                        "updated_at_unix_ms": now,
                    })

            assert record is not None
            removed = command == "remove"
            if not removed:
                state.schedules[record.schedule_id] = record
            result = MutationResult(
                schedule_id=record.schedule_id,
                revision=record.revision + (1 if removed else 0),
                changed=changed, removed=removed,
                next_due_unix_ms=None if removed else record.next_due_unix_ms,
            )
            state.operations[key] = ControlReceipt(
                owner=owner, operation_id=operation_id,
                fingerprint=fingerprint, result=result,
            )
            # Only the store advances generation; its return value is detached.
            return self._store.commit(state.generation, state).operations[key].result
