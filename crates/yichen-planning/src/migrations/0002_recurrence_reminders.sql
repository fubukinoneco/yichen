CREATE TABLE yichen_planning.recurrence_series (
    scope_id text NOT NULL REFERENCES yichen_planning.scope_state(scope_id),
    series_id text NOT NULL,
    item_id text NOT NULL,
    state text NOT NULL CHECK (state IN ('active','paused','stopped')),
    revision bigint NOT NULL CHECK (revision > 0),
    payload jsonb NOT NULL,
    PRIMARY KEY (scope_id, series_id),
    UNIQUE (scope_id, item_id),
    FOREIGN KEY (scope_id, item_id) REFERENCES yichen_planning.items(scope_id, item_id)
);

CREATE TABLE yichen_planning.recurrence_segments (
    scope_id text NOT NULL,
    series_id text NOT NULL,
    segment_id bigint NOT NULL CHECK (segment_id > 0),
    effective_from_ms bigint NOT NULL,
    effective_until_ms bigint,
    payload jsonb NOT NULL,
    PRIMARY KEY (scope_id, series_id, segment_id),
    FOREIGN KEY (scope_id, series_id) REFERENCES yichen_planning.recurrence_series(scope_id, series_id),
    CHECK (effective_until_ms IS NULL OR effective_until_ms >= effective_from_ms)
);
CREATE INDEX planning_recurrence_segments_window
    ON yichen_planning.recurrence_segments(scope_id, effective_from_ms, effective_until_ms);

CREATE TABLE yichen_planning.occurrences (
    scope_id text NOT NULL,
    occurrence_id text NOT NULL,
    series_id text NOT NULL,
    original_start_ms bigint NOT NULL,
    actual_start_ms bigint NOT NULL,
    actual_end_ms bigint NOT NULL CHECK (actual_end_ms > actual_start_ms),
    status text NOT NULL CHECK (status IN ('pending','completed','skipped')),
    revision bigint NOT NULL CHECK (revision > 0),
    payload jsonb NOT NULL,
    PRIMARY KEY (scope_id, occurrence_id),
    FOREIGN KEY (scope_id, series_id) REFERENCES yichen_planning.recurrence_series(scope_id, series_id)
);
CREATE INDEX planning_occurrences_window ON yichen_planning.occurrences(scope_id, actual_start_ms, actual_end_ms);
CREATE INDEX planning_occurrences_series ON yichen_planning.occurrences(scope_id, series_id, original_start_ms);

CREATE TABLE yichen_planning.reminders (
    scope_id text NOT NULL REFERENCES yichen_planning.scope_state(scope_id),
    reminder_id text NOT NULL,
    linked_item_id text,
    enabled boolean NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    scanned_through_ms bigint,
    payload jsonb NOT NULL,
    PRIMARY KEY (scope_id, reminder_id),
    FOREIGN KEY (scope_id, linked_item_id) REFERENCES yichen_planning.items(scope_id, item_id)
);
CREATE INDEX planning_reminders_linked ON yichen_planning.reminders(scope_id, linked_item_id)
    WHERE linked_item_id IS NOT NULL;

CREATE TABLE yichen_planning.reminder_notifications (
    scope_id text NOT NULL,
    notification_id text NOT NULL,
    reminder_id text NOT NULL,
    item_id text,
    occurrence_id text,
    due_ms bigint NOT NULL,
    scheduled_due_ms bigint NOT NULL,
    presented_due_ms bigint,
    state text NOT NULL CHECK (state IN ('pending','dismissed','cancelled','missed')),
    revision bigint NOT NULL CHECK (revision > 0),
    payload jsonb NOT NULL,
    PRIMARY KEY (scope_id, notification_id),
    FOREIGN KEY (scope_id, reminder_id) REFERENCES yichen_planning.reminders(scope_id, reminder_id)
);
CREATE INDEX planning_reminder_next_due ON yichen_planning.reminder_notifications(scope_id, due_ms)
    WHERE state = 'pending';
CREATE INDEX planning_reminder_missed ON yichen_planning.reminder_notifications(scope_id, due_ms)
    WHERE state = 'missed';
CREATE INDEX planning_reminder_by_item ON yichen_planning.reminder_notifications(scope_id, item_id, occurrence_id)
    WHERE state = 'pending';

CREATE TABLE yichen_planning.reminder_runtime_state (
    scope_id text PRIMARY KEY REFERENCES yichen_planning.scope_state(scope_id),
    missed_has_more boolean NOT NULL DEFAULT false
);
