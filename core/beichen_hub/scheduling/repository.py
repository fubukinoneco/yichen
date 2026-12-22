from __future__ import annotations

import math
from datetime import datetime, timedelta

from ..contracts import (
    HubRunStatus,
    ScheduleId,
    ScheduleKind,
    ScheduleOccurrence,
    ScheduleOccurrenceStatus,
    ScheduleStatus,
    ScheduledTask,
    occurrence_key_for,
    utc_now,
)
from ..errors import (
    HUB_SCHEDULE_CONFLICT,
    HUB_SCHEDULE_NOT_FOUND,
    HubRuntimeError,
)
from ..xingshi_graph.codec import PayloadCodec
from ..xingshi_graph.sqlite_database import SQLiteDatabase
from .recurrence import calendar_occurrences_between, next_calendar_occurrence


class SQLiteScheduleRepository:
    def __init__(
        self,
        database: SQLiteDatabase,
        codec: PayloadCodec,
    ) -> None:
        self._database = database
        self._codec = codec

    def create(self, task: ScheduledTask) -> ScheduledTask:
        encoded = self._encode_task(task)
        try:
            with self._database.transaction() as connection:
                connection.execute(
                    """
                    INSERT INTO scheduled_tasks(
                        schedule_id, status, kind, next_fire_at, revision,
                        last_run_id, pending_coalesced, payload_codec,
                        payload, payload_sha256, payload_bytes, updated_at
                    ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    """,
                    (
                        task.schedule_id,
                        task.status.value,
                        task.kind.value,
                        task.next_fire_at.isoformat(),
                        task.revision,
                        task.last_run_id,
                        int(task.pending_coalesced),
                        encoded.codec,
                        encoded.payload,
                        encoded.sha256,
                        encoded.uncompressed_bytes,
                        task.updated_at.isoformat(),
                    ),
                )
            return task
        except Exception as exc:
            if self._database.read_one(
                "SELECT 1 FROM scheduled_tasks WHERE schedule_id = ?",
                (task.schedule_id,),
            ):
                raise HubRuntimeError(
                    HUB_SCHEDULE_CONFLICT,
                    "The schedule already exists.",
                ) from exc
            raise

    def get(self, schedule_id: ScheduleId) -> ScheduledTask:
        row = self._database.read_one(
            "SELECT * FROM scheduled_tasks WHERE schedule_id = ?",
            (schedule_id,),
        )
        if row is None:
            raise HubRuntimeError(
                HUB_SCHEDULE_NOT_FOUND,
                "The schedule was not found.",
            )
        return self._decode_task(row)

    def count_tasks(self) -> int:
        row = self._database.read_one(
            "SELECT COUNT(*) AS total FROM scheduled_tasks WHERE status != ?",
            (ScheduleStatus.DELETED.value,),
        )
        return int(row["total"]) if row is not None else 0

    def list_tasks(self, *, limit: int = 100, offset: int = 0) -> list[ScheduledTask]:
        return [
            self._decode_task(row)
            for row in self._database.read_all(
                """
                SELECT * FROM scheduled_tasks
                WHERE status != ?
                ORDER BY
                    CASE status
                        WHEN 'active' THEN 0
                        WHEN 'cancelled' THEN 1
                        ELSE 2
                    END,
                    CASE WHEN status = 'active' THEN next_fire_at END ASC,
                    CASE WHEN status != 'active' THEN updated_at END DESC,
                    schedule_id
                LIMIT ? OFFSET ?
                """,
                (ScheduleStatus.DELETED.value, limit, offset),
            )
        ]

    def cancel(self, schedule_id: ScheduleId) -> ScheduledTask:
        with self._database.transaction() as connection:
            task = self._get_task(connection, schedule_id)
            revokes_live_registration = (
                task.registered_authority is not None
                and task.status == ScheduleStatus.COMPLETED
                and self._has_in_flight(connection, schedule_id)
            )
            if task.status != ScheduleStatus.ACTIVE and not revokes_live_registration:
                return task
            updated = ScheduledTask.model_validate(
                task.model_copy(
                    update={
                        "status": ScheduleStatus.CANCELLED,
                        "revision": task.revision + 1,
                        "updated_at": utc_now(),
                    }
                )
            )
            self._update_task(connection, updated)
            return updated

    def update(self, task: ScheduledTask) -> ScheduledTask:
        with self._database.transaction() as connection:
            stored = self._get_task(connection, task.schedule_id)
            if task.revision != stored.revision + 1:
                raise HubRuntimeError(
                    HUB_SCHEDULE_CONFLICT,
                    "The schedule changed before this update was committed.",
                )
            if stored.registered_authority is not None or task.registered_authority is not None:
                raise HubRuntimeError(
                    HUB_SCHEDULE_CONFLICT,
                    "A registered plan cannot be edited. Stop it and obtain new approval for a replacement plan.",
                )
            if self._has_in_flight(connection, task.schedule_id):
                raise HubRuntimeError(
                    HUB_SCHEDULE_CONFLICT,
                    "The schedule cannot be changed while an occurrence is in flight.",
                )
            self._update_task(connection, task)
        return task

    @staticmethod
    def _has_in_flight(connection, schedule_id: ScheduleId) -> bool:
        return connection.execute(
            "SELECT 1 FROM schedule_occurrences WHERE schedule_id = ? AND status IN (?, ?, ?) LIMIT 1",
            (
                schedule_id,
                ScheduleOccurrenceStatus.CLAIMED.value,
                ScheduleOccurrenceStatus.SUBMITTED.value,
                ScheduleOccurrenceStatus.COALESCED.value,
            ),
        ).fetchone() is not None

    def delete(self, schedule_id: ScheduleId) -> ScheduledTask:
        with self._database.transaction() as connection:
            task = self._get_task(connection, schedule_id)
            if task.status == ScheduleStatus.DELETED:
                return task
            deleted = ScheduledTask.model_validate(
                task.model_copy(
                    update={
                        "status": ScheduleStatus.DELETED,
                        "revision": task.revision + 1,
                        "updated_at": utc_now(),
                    }
                )
            )
            # Keep all occurrences as an audit trail.  Deletion prevents new
            # due work; an already-coalesced occurrence may still finish.
            self._update_task(connection, deleted)
            return deleted

    def list_due(
        self,
        now: datetime,
        *,
        limit: int,
        after: tuple[int, str, str] | None = None,
    ) -> list[ScheduledTask]:
        # Match the mixed DESC/ASC order. An OFFSET would skip the next
        # occurrence when a claim removes a preceding row from the result.
        seek = ""
        cursor = ()
        if after is not None:
            pending, fire_at, schedule_id = after
            seek = """AND (pending_coalesced < ? OR
                (pending_coalesced = ? AND (next_fire_at, schedule_id) > (?, ?)))"""
            cursor = (pending, pending, fire_at, schedule_id)
        rows = self._database.read_all(
            f"""
            SELECT * FROM scheduled_tasks
            WHERE ((status = ? AND next_fire_at <= ?) OR pending_coalesced = 1)
            {seek}
            ORDER BY pending_coalesced DESC, next_fire_at, schedule_id
            LIMIT ?
            """,
            (ScheduleStatus.ACTIVE.value, now.isoformat(), *cursor, limit),
        )
        return [self._decode_task(row) for row in rows]

    def list_startup_due(self, cutoff: datetime) -> list[ScheduledTask]:
        """List every active task already overdue at a startup boundary."""
        rows = self._database.read_all(
            """
            SELECT * FROM scheduled_tasks
            WHERE status = ? AND next_fire_at < ?
            ORDER BY next_fire_at, schedule_id
            """,
            (ScheduleStatus.ACTIVE.value, cutoff.isoformat()),
        )
        return [self._decode_task(row) for row in rows]

    def claim_due(
        self,
        schedule_id: ScheduleId,
        now: datetime,
    ) -> ScheduleOccurrence | None:
        with self._database.transaction() as connection:
            task = self._get_task(connection, schedule_id)
            if (
                task.status != ScheduleStatus.ACTIVE
                or task.next_fire_at > now
            ):
                return None
            occurrence = self._new_occurrence(
                task,
                task.next_fire_at,
                ScheduleOccurrenceStatus.CLAIMED,
                missed_scheduled_for=self._missed_scheduled_for(task, now),
            )
            self._insert_occurrence(connection, occurrence)
            self._update_task(
                connection,
                self._advance_after_due(task, now),
            )
            return occurrence

    def skip_missed_before(
        self,
        schedule_id: ScheduleId,
        *,
        cutoff: datetime,
        now: datetime,
    ) -> ScheduleOccurrence | None:
        """Record one startup-missed occurrence and advance past the gap.

        This is intentionally separate from ``skip_due``: startup recovery
        must not create a coalesced tail, and it must advance an interval or
        calendar rule directly to its first future occurrence.
        """
        with self._database.transaction() as connection:
            task = self._get_task(connection, schedule_id)
            if (
                task.status != ScheduleStatus.ACTIVE
                or task.make_up
                or task.next_fire_at >= cutoff
                or task.created_at > cutoff
            ):
                return None
            # A claim and its task advancement are committed together, but
            # keep this guard for recovery of databases written by an older
            # process.  Never create a second row for an occurrence that may
            # already be in flight (or has already been audited).
            existing = connection.execute(
                """
                SELECT 1 FROM schedule_occurrences
                WHERE schedule_id = ? AND scheduled_for = ?
                LIMIT 1
                """,
                (schedule_id, task.next_fire_at.isoformat()),
            ).fetchone()
            if existing is not None:
                return None
            occurrence = self._new_occurrence(
                task,
                task.next_fire_at,
                ScheduleOccurrenceStatus.SKIPPED,
            )
            self._insert_occurrence(connection, occurrence)
            advanced = self._advance_after_due(task, now)
            self._update_task(
                connection,
                ScheduledTask.model_validate(
                    advanced.model_copy(update={"pending_coalesced": False})
                ),
            )
            return occurrence

    def coalesce_due(
        self,
        schedule_id: ScheduleId,
        now: datetime,
    ) -> ScheduleOccurrence | None:
        with self._database.transaction() as connection:
            task = self._get_task(connection, schedule_id)
            if (
                task.status != ScheduleStatus.ACTIVE
                or task.next_fire_at > now
            ):
                return None
            occurrence = self._new_occurrence(
                task,
                task.next_fire_at,
                ScheduleOccurrenceStatus.COALESCED,
                missed_scheduled_for=self._missed_scheduled_for(task, now),
            )
            self._insert_occurrence(connection, occurrence)
            advanced = self._advance_after_due(task, now)
            self._update_task(
                connection,
                ScheduledTask.model_validate(
                    advanced.model_copy(
                        update={"pending_coalesced": True}
                    )
                ),
            )
            return occurrence

    def skip_due(
        self,
        schedule_id: ScheduleId,
        now: datetime,
    ) -> ScheduleOccurrence | None:
        with self._database.transaction() as connection:
            task = self._get_task(connection, schedule_id)
            if (
                task.status != ScheduleStatus.ACTIVE
                or task.next_fire_at > now
            ):
                return None
            if task.pending_coalesced and task.make_up:
                # Keep one pending occurrence for a make-up plan.  While its
                # original run is still active, later missed periods are
                # appended to that occurrence instead of becoming discarded
                # SKIPPED rows.
                row = connection.execute(
                    """
                    SELECT * FROM schedule_occurrences
                    WHERE schedule_id = ? AND status = ?
                    ORDER BY scheduled_for
                    LIMIT 1
                    """,
                    (
                        schedule_id,
                        ScheduleOccurrenceStatus.COALESCED.value,
                    ),
                ).fetchone()
                if row is not None:
                    stored = ScheduleOccurrence.model_validate(
                        self._decode_payload(row)
                    )
                    values = {
                        item.isoformat(): item
                        for item in stored.missed_scheduled_for
                    }
                    for item in self._missed_scheduled_for(task, now):
                        values[item.isoformat()] = item
                    merged = ScheduleOccurrence.model_validate(
                        stored.model_copy(
                            update={
                                "missed_scheduled_for": [
                                    values[key] for key in sorted(values)
                                ],
                                "updated_at": utc_now(),
                            }
                        )
                    )
                    self._update_occurrence(connection, merged)
                    advanced = self._advance_after_due(task, now)
                    self._update_task(
                        connection,
                        ScheduledTask.model_validate(
                            advanced.model_copy(update={"pending_coalesced": True})
                        ),
                    )
                    return None
            occurrence = self._new_occurrence(
                task,
                task.next_fire_at,
                ScheduleOccurrenceStatus.SKIPPED,
                missed_scheduled_for=self._missed_scheduled_for(task, now),
            )
            self._insert_occurrence(connection, occurrence)
            advanced = self._advance_after_due(task, now)
            self._update_task(
                connection,
                ScheduledTask.model_validate(
                    advanced.model_copy(
                        update={"pending_coalesced": task.pending_coalesced}
                    )
                ),
            )
            return occurrence

    def claim_coalesced(
        self,
        schedule_id: ScheduleId,
    ) -> ScheduleOccurrence | None:
        with self._database.transaction() as connection:
            task = self._get_task(connection, schedule_id)
            if not task.pending_coalesced:
                return None
            row = connection.execute(
                """
                SELECT * FROM schedule_occurrences
                WHERE schedule_id = ? AND status = ?
                ORDER BY scheduled_for
                LIMIT 1
                """,
                (
                    schedule_id,
                    ScheduleOccurrenceStatus.COALESCED.value,
                ),
            ).fetchone()
            if row is None:
                raise HubRuntimeError(
                    HUB_SCHEDULE_CONFLICT,
                    "The coalesced schedule occurrence is missing.",
                )
            occurrence = ScheduleOccurrence.model_validate(
                self._decode_payload(row)
            ).model_copy(
                update={
                    "status": ScheduleOccurrenceStatus.CLAIMED,
                    "updated_at": utc_now(),
                }
            )
            occurrence = ScheduleOccurrence.model_validate(occurrence)
            self._update_occurrence(connection, occurrence)
            updated = ScheduledTask.model_validate(
                task.model_copy(
                    update={
                        "pending_coalesced": False,
                        "revision": task.revision + 1,
                        "updated_at": utc_now(),
                    }
                )
            )
            self._update_task(connection, updated)
            return occurrence

    def mark_submitted(
        self,
        occurrence: ScheduleOccurrence,
        *,
        trigger_event_id: str,
        run_id: str,
    ) -> ScheduleOccurrence:
        with self._database.transaction() as connection:
            stored = self._get_occurrence(
                connection,
                occurrence.occurrence_key,
            )
            if stored.status != ScheduleOccurrenceStatus.CLAIMED:
                if stored.trigger_event_id == trigger_event_id and stored.run_id == run_id:
                    return stored
                raise HubRuntimeError(
                    HUB_SCHEDULE_CONFLICT, "The occurrence is no longer claimed."
                )
            submitted = ScheduleOccurrence.model_validate(
                stored.model_copy(
                    update={
                        "status": ScheduleOccurrenceStatus.SUBMITTED,
                        "trigger_event_id": trigger_event_id,
                        "run_id": run_id,
                        "updated_at": utc_now(),
                    }
                )
            )
            self._update_occurrence(connection, submitted)
            task = self._get_task(connection, submitted.schedule_id)
            self._update_task(
                connection,
                ScheduledTask.model_validate(
                    task.model_copy(
                        update={
                            "last_run_id": run_id,
                            "revision": task.revision + 1,
                            "updated_at": utc_now(),
                        }
                    )
                ),
            )
            return submitted

    def mark_submission_failed(
        self,
        occurrence: ScheduleOccurrence,
        summary: str,
    ) -> ScheduleOccurrence:
        return self._finish_occurrence(
            occurrence.occurrence_key,
            ScheduleOccurrenceStatus.FAILED,
            None,
            summary,
            expected_status=ScheduleOccurrenceStatus.CLAIMED,
        )

    def list_submitted(self) -> list[ScheduleOccurrence]:
        return [
            ScheduleOccurrence.model_validate(self._decode_payload(row))
            for row in self._database.read_all(
                """
                SELECT * FROM schedule_occurrences
                WHERE status = ?
                ORDER BY updated_at
                """,
                (ScheduleOccurrenceStatus.SUBMITTED.value,),
            )
        ]

    def list_claimed(self) -> list[ScheduleOccurrence]:
        """Return claims whose submission result has not been persisted."""
        return [
            ScheduleOccurrence.model_validate(self._decode_payload(row))
            for row in self._database.read_all(
                """
                SELECT * FROM schedule_occurrences
                WHERE status = ?
                ORDER BY updated_at, occurrence_key
                """,
                (ScheduleOccurrenceStatus.CLAIMED.value,),
            )
        ]

    def list_occurrences(
        self,
        schedule_id: ScheduleId,
    ) -> list[ScheduleOccurrence]:
        return [
            ScheduleOccurrence.model_validate(self._decode_payload(row))
            for row in self._database.read_all(
                """
                SELECT * FROM schedule_occurrences
                WHERE schedule_id = ?
                ORDER BY scheduled_for, occurrence_key
                """,
                (schedule_id,),
            )
        ]

    def get_occurrence(self, occurrence_key: str) -> ScheduleOccurrence | None:
        row = self._database.read_one(
            "SELECT * FROM schedule_occurrences WHERE occurrence_key = ?", (occurrence_key,),
        )
        return ScheduleOccurrence.model_validate(self._decode_payload(row)) if row is not None else None

    def latest_occurrences(
        self, schedule_ids: list[ScheduleId] | None = None
    ) -> dict[ScheduleId, ScheduleOccurrence]:
        """Return only the newest occurrence for each visible schedule."""

        if schedule_ids == []:
            return {}
        scope = ""
        if schedule_ids is not None:
            scope = " AND current.schedule_id IN (" + ",".join("?" for _ in schedule_ids) + ")"
        rows = self._database.read_all(
            """
            SELECT current.*
            FROM schedule_occurrences AS current
            WHERE NOT EXISTS (
                SELECT 1
                FROM schedule_occurrences AS newer
                WHERE newer.schedule_id = current.schedule_id
                  AND (
                    newer.scheduled_for > current.scheduled_for
                    OR (
                        newer.scheduled_for = current.scheduled_for
                        AND newer.occurrence_key > current.occurrence_key
                    )
                  )
            )
            """ + scope + " ORDER BY current.schedule_id",
            tuple(schedule_ids or ()),
        )
        return {
            occurrence.schedule_id: occurrence
            for occurrence in (
                ScheduleOccurrence.model_validate(self._decode_payload(row))
                for row in rows
            )
        }

    def mark_run_finished(
        self,
        occurrence_key: str,
        run_status: HubRunStatus,
        summary: str | None,
    ) -> ScheduleOccurrence:
        status = (
            ScheduleOccurrenceStatus.COMPLETED
            if run_status == HubRunStatus.COMPLETED
            else ScheduleOccurrenceStatus.FAILED
        )
        return self._finish_occurrence(
            occurrence_key,
            status,
            run_status,
            summary,
        )

    def mark_script_finished(
        self,
        occurrence_key: str,
        *,
        succeeded: bool,
        summary: str | None,
        receipt: dict | None = None,
    ) -> ScheduleOccurrence:
        return self._finish_occurrence(
            occurrence_key,
            ScheduleOccurrenceStatus.COMPLETED
            if succeeded
            else ScheduleOccurrenceStatus.FAILED,
            None,
            summary,
            receipt=receipt,
        )

    def mark_receipt(
        self,
        occurrence_key: str,
        receipt: dict,
    ) -> ScheduleOccurrence:
        with self._database.transaction() as connection:
            stored = self._get_occurrence(connection, occurrence_key)
            updated = ScheduleOccurrence.model_validate(
                stored.model_copy(
                    update={
                        "receipt": receipt,
                        "updated_at": utc_now(),
                    }
                )
            )
            self._update_occurrence(connection, updated)
            return updated

    def mark_notification_submitted(
        self,
        occurrence_key: str,
        *,
        event_id: str,
        run_id: str | None = None,
    ) -> ScheduleOccurrence:
        with self._database.transaction() as connection:
            stored = self._get_occurrence(connection, occurrence_key)
            updated = ScheduleOccurrence.model_validate(
                stored.model_copy(
                    update={
                        "notification_sent": True,
                        "notification_next_attempt_at": None,
                        "notification_event_id": event_id,
                        "notification_run_id": run_id,
                        "updated_at": utc_now(),
                    }
                )
            )
            self._update_occurrence(connection, updated)
            return updated

    def defer_notification(
        self,
        occurrence_key: str,
        *,
        retry_at: datetime,
    ) -> ScheduleOccurrence:
        with self._database.transaction() as connection:
            stored = self._get_occurrence(connection, occurrence_key)
            updated = ScheduleOccurrence.model_validate(
                stored.model_copy(
                    update={
                        "notification_next_attempt_at": retry_at,
                        "updated_at": utc_now(),
                    }
                )
            )
            self._update_occurrence(connection, updated)
            return updated

    def list_pending_notifications(
        self,
        *,
        limit: int = 100,
    ) -> list[tuple[ScheduledTask, ScheduleOccurrence]]:
        """Find terminal notified occurrences not yet acknowledged as sent."""
        rows = self._database.read_all(
            """
            SELECT * FROM schedule_occurrences
            WHERE notification_pending = 1
              AND status IN (?, ?)
              AND (
                notification_next_attempt_at IS NULL
                OR notification_next_attempt_at <= ?
              )
            ORDER BY updated_at, occurrence_key
            LIMIT ?
            """,
            (
                ScheduleOccurrenceStatus.COMPLETED.value,
                ScheduleOccurrenceStatus.FAILED.value,
                utc_now().isoformat(),
                max(1, int(limit)),
            ),
        )
        result: list[tuple[ScheduledTask, ScheduleOccurrence]] = []
        for row in rows:
            occurrence = ScheduleOccurrence.model_validate(self._decode_payload(row))
            try:
                task = self.get(occurrence.schedule_id)
            except HubRuntimeError:
                continue
            # Notification settings are snapshotted on the occurrence.  A
            # later plan edit must not create or suppress a notification for
            # work that already finished.
            if occurrence.notification_prompt:
                result.append((task, occurrence))
        return result

    def _finish_occurrence(
        self,
        occurrence_key: str,
        status: ScheduleOccurrenceStatus,
        run_status: HubRunStatus | None,
        summary: str | None,
        *,
        receipt: dict | None = None,
        expected_status: ScheduleOccurrenceStatus | None = None,
    ) -> ScheduleOccurrence:
        with self._database.transaction() as connection:
            stored = self._get_occurrence(connection, occurrence_key)
            if expected_status is not None and stored.status != expected_status:
                return stored
            finished = ScheduleOccurrence.model_validate(
                stored.model_copy(
                    update={
                        "status": status,
                        "run_status": run_status,
                        "result_summary": summary,
                        "receipt": receipt if receipt is not None else stored.receipt,
                        "updated_at": utc_now(),
                    }
                )
            )
            self._update_occurrence(connection, finished)
            return finished

    def _advance_after_due(
        self,
        task: ScheduledTask,
        now: datetime,
    ) -> ScheduledTask:
        if task.kind == ScheduleKind.ONCE:
            status = ScheduleStatus.COMPLETED
            next_fire_at = task.next_fire_at
        elif task.kind == ScheduleKind.INTERVAL:
            interval = task.interval_seconds
            if interval is None:
                raise AssertionError("interval schedule lost its interval")
            elapsed = max(
                0.0,
                (now - task.anchor_at).total_seconds(),
            )
            step = math.floor(elapsed / interval) + 1
            next_fire_at = task.anchor_at + timedelta(
                seconds=step * interval
            )
            status = ScheduleStatus.ACTIVE
        else:
            if task.calendar_rule is None:
                raise AssertionError("calendar schedule lost its calendar_rule")
            next_fire_at = next_calendar_occurrence(task.calendar_rule, now)
            status = ScheduleStatus.ACTIVE
        return ScheduledTask.model_validate(
            task.model_copy(
                update={
                    "status": status,
                    "next_fire_at": next_fire_at,
                    "revision": task.revision + 1,
                    "updated_at": utc_now(),
                }
            )
        )

    @staticmethod
    def _new_occurrence(
        task: ScheduledTask,
        scheduled_for: datetime,
        status: ScheduleOccurrenceStatus,
        *,
        missed_scheduled_for: list[datetime] | None = None,
    ) -> ScheduleOccurrence:
        key = occurrence_key_for(task.schedule_id, scheduled_for)
        return ScheduleOccurrence(
            occurrence_key=key,
            schedule_id=task.schedule_id,
            scheduled_for=scheduled_for,
            deduplication_key=f"schedule:{key}",
            status=status,
            plan_revision=task.revision,
            script_sha256=task.script_sha256,
            missed_scheduled_for=missed_scheduled_for or [],
            make_up_instructions=(
                task.make_up_instructions if task.make_up else None
            ),
            notification_prompt=(
                task.notification_prompt if task.notify_beichen else None
            ),
        )

    @staticmethod
    def _missed_scheduled_for(
        task: ScheduledTask,
        now: datetime,
    ) -> list[datetime]:
        if not task.make_up:
            return []
        if task.kind == ScheduleKind.ONCE:
            return [task.next_fire_at]
        if task.kind == ScheduleKind.INTERVAL:
            interval = task.interval_seconds
            if interval is None:
                return [task.next_fire_at]
            values: list[datetime] = []
            current = task.next_fire_at
            while current <= now:
                values.append(current)
                current += timedelta(seconds=interval)
            return values or [task.next_fire_at]
        if task.calendar_rule is None:
            return [task.next_fire_at]
        values = calendar_occurrences_between(
            task.calendar_rule,
            task.next_fire_at,
            now,
        )
        return values or [task.next_fire_at]

    def _get_task(self, connection, schedule_id: ScheduleId) -> ScheduledTask:
        row = connection.execute(
            "SELECT * FROM scheduled_tasks WHERE schedule_id = ?",
            (schedule_id,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_SCHEDULE_NOT_FOUND,
                "The schedule was not found.",
            )
        return self._decode_task(row)

    def _get_occurrence(self, connection, occurrence_key: str):
        row = connection.execute(
            """
            SELECT * FROM schedule_occurrences
            WHERE occurrence_key = ?
            """,
            (occurrence_key,),
        ).fetchone()
        if row is None:
            raise HubRuntimeError(
                HUB_SCHEDULE_CONFLICT,
                "The schedule occurrence was not found.",
            )
        return ScheduleOccurrence.model_validate(self._decode_payload(row))

    def _update_task(self, connection, task: ScheduledTask) -> None:
        encoded = self._encode_task(task)
        connection.execute(
            """
            UPDATE scheduled_tasks SET
                status = ?, kind = ?, next_fire_at = ?, revision = ?,
                last_run_id = ?, pending_coalesced = ?,
                payload_codec = ?, payload = ?, payload_sha256 = ?,
                payload_bytes = ?, updated_at = ?
            WHERE schedule_id = ?
            """,
            (
                task.status.value,
                task.kind.value,
                task.next_fire_at.isoformat(),
                task.revision,
                task.last_run_id,
                int(task.pending_coalesced),
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                task.updated_at.isoformat(),
                task.schedule_id,
            ),
        )

    def _insert_occurrence(
        self,
        connection,
        occurrence: ScheduleOccurrence,
    ) -> None:
        encoded = self._codec.encode(
            occurrence.model_dump(mode="json")
        )
        connection.execute(
            """
            INSERT INTO schedule_occurrences(
                occurrence_key, schedule_id, scheduled_for, status,
                run_id, notification_pending, notification_next_attempt_at,
                payload_codec, payload, payload_sha256, payload_bytes, updated_at
            ) VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            """,
            (
                occurrence.occurrence_key,
                occurrence.schedule_id,
                occurrence.scheduled_for.isoformat(),
                occurrence.status.value,
                occurrence.run_id,
                int(
                    bool(occurrence.notification_prompt)
                    and not occurrence.notification_sent
                ),
                (
                    occurrence.notification_next_attempt_at.isoformat()
                    if occurrence.notification_next_attempt_at is not None
                    else None
                ),
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                occurrence.updated_at.isoformat(),
            ),
        )

    def _update_occurrence(
        self,
        connection,
        occurrence: ScheduleOccurrence,
    ) -> None:
        encoded = self._codec.encode(
            occurrence.model_dump(mode="json")
        )
        connection.execute(
            """
            UPDATE schedule_occurrences SET
                status = ?, run_id = ?, notification_pending = ?,
                notification_next_attempt_at = ?, payload_codec = ?,
                payload = ?, payload_sha256 = ?, payload_bytes = ?, updated_at = ?
            WHERE occurrence_key = ?
            """,
            (
                occurrence.status.value,
                occurrence.run_id,
                int(
                    bool(occurrence.notification_prompt)
                    and not occurrence.notification_sent
                ),
                (
                    occurrence.notification_next_attempt_at.isoformat()
                    if occurrence.notification_next_attempt_at is not None
                    else None
                ),
                encoded.codec,
                encoded.payload,
                encoded.sha256,
                encoded.uncompressed_bytes,
                occurrence.updated_at.isoformat(),
                occurrence.occurrence_key,
            ),
        )

    def _decode_task(self, row) -> ScheduledTask:
        return ScheduledTask.model_validate(self._decode_payload(row))

    def _encode_task(self, task: ScheduledTask):
        # Unregistered plans keep the old strict payload shape, including nulls.
        exclude = {"registered_authority"} if task.registered_authority is None else None
        return self._codec.encode(task.model_dump(mode="json", exclude=exclude))

    def _decode_payload(self, row):
        return self._codec.decode(
            codec=str(row["payload_codec"]),
            payload=bytes(row["payload"]),
            sha256=str(row["payload_sha256"]),
        )
