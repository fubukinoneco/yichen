CREATE SCHEMA IF NOT EXISTS yichen_planning;

CREATE TABLE yichen_planning.scope_state (
    scope_id text PRIMARY KEY CHECK (octet_length(scope_id) BETWEEN 1 AND 128),
    change_cursor bigint NOT NULL CHECK (change_cursor >= 0)
);

CREATE TABLE yichen_planning.items (
    scope_id text NOT NULL REFERENCES yichen_planning.scope_state(scope_id),
    item_id text NOT NULL CHECK (octet_length(item_id) BETWEEN 1 AND 128),
    kind text NOT NULL CHECK (kind IN ('event', 'task', 'plan')),
    title text NOT NULL CHECK (octet_length(title) BETWEEN 1 AND 1024),
    notes text NOT NULL CHECK (octet_length(notes) <= 16384),
    schedule jsonb,
    task_status text CHECK (task_status IN ('inbox', 'todo', 'in_progress', 'completed')),
    plan_id text,
    deadline_date text,
    estimated_minutes bigint CHECK (estimated_minutes > 0 AND estimated_minutes <= 4294967295),
    completed_at_unix_ms bigint,
    archived_at_unix_ms bigint,
    created_at_unix_ms bigint NOT NULL CHECK (created_at_unix_ms > 0),
    updated_at_unix_ms bigint NOT NULL CHECK (updated_at_unix_ms >= created_at_unix_ms),
    revision bigint NOT NULL CHECK (revision > 0),
    schedule_start_date text,
    schedule_end_date text,
    schedule_start_ms bigint,
    schedule_end_ms bigint,
    sort_value bigint NOT NULL,
    PRIMARY KEY (scope_id, item_id),
    FOREIGN KEY (scope_id, plan_id) REFERENCES yichen_planning.items(scope_id, item_id),
    CHECK (archived_at_unix_ms IS NULL OR archived_at_unix_ms >= created_at_unix_ms),
    CHECK (completed_at_unix_ms IS NULL OR completed_at_unix_ms >= created_at_unix_ms),
    CHECK ((kind = 'task' AND task_status IS NOT NULL AND
            ((task_status = 'completed') = (completed_at_unix_ms IS NOT NULL))) OR
           (kind <> 'task' AND task_status IS NULL AND plan_id IS NULL AND deadline_date IS NULL
            AND estimated_minutes IS NULL AND completed_at_unix_ms IS NULL)),
    CHECK ((kind = 'event' AND schedule IS NOT NULL) OR kind = 'task' OR
           (kind = 'plan' AND schedule IS NULL)),
    CHECK ((schedule IS NULL AND schedule_start_date IS NULL AND schedule_end_date IS NULL
            AND schedule_start_ms IS NULL AND schedule_end_ms IS NULL) OR
           (schedule IS NOT NULL AND schedule->>'kind' = 'all_day'
            AND schedule_start_date IS NOT NULL AND schedule_end_date IS NOT NULL AND schedule_end_date > schedule_start_date
            AND schedule_start_ms IS NULL AND schedule_end_ms IS NULL) OR
           (schedule IS NOT NULL AND schedule->>'kind' = 'timed'
            AND schedule_start_date IS NULL AND schedule_end_date IS NULL
            AND schedule_start_ms IS NOT NULL AND schedule_end_ms IS NOT NULL AND schedule_end_ms > schedule_start_ms)),
    CHECK (schedule IS NULL OR (jsonb_typeof(schedule) = 'object' AND schedule ? 'kind'
                               AND schedule->>'kind' IN ('all_day', 'timed')) IS TRUE)
);

CREATE INDEX planning_items_sort ON yichen_planning.items(scope_id, sort_value, item_id);
CREATE INDEX planning_items_all_day ON yichen_planning.items(scope_id, schedule_start_date, schedule_end_date)
    WHERE schedule_start_date IS NOT NULL AND archived_at_unix_ms IS NULL;
CREATE INDEX planning_items_timed ON yichen_planning.items(scope_id, schedule_start_ms, schedule_end_ms)
    WHERE schedule_start_ms IS NOT NULL AND archived_at_unix_ms IS NULL;
CREATE INDEX planning_items_deadline ON yichen_planning.items(scope_id, deadline_date)
    WHERE deadline_date IS NOT NULL AND archived_at_unix_ms IS NULL;
CREATE INDEX planning_items_plan ON yichen_planning.items(scope_id, plan_id, task_status)
    WHERE plan_id IS NOT NULL AND archived_at_unix_ms IS NULL;

CREATE TABLE yichen_planning.operations (
    scope_id text NOT NULL REFERENCES yichen_planning.scope_state(scope_id),
    mutation_id text NOT NULL CHECK (octet_length(mutation_id) BETWEEN 1 AND 128),
    request_hash bytea NOT NULL CHECK (octet_length(request_hash) = 32),
    receipt jsonb NOT NULL,
    PRIMARY KEY (scope_id, mutation_id)
);
