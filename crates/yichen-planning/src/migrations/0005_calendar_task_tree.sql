DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM yichen_planning.items WHERE kind='plan') THEN
        RAISE EXCEPTION 'Independent plan records require explicit handling before the calendar/task migration';
    END IF;
    IF EXISTS (SELECT 1 FROM yichen_planning.recurrence_series s
        JOIN yichen_planning.items i ON i.scope_id=s.scope_id AND i.item_id=s.item_id
        WHERE i.kind<>'event') THEN
        RAISE EXCEPTION 'Task recurrence records require explicit handling before the calendar/task migration';
    END IF;
    IF EXISTS (SELECT 1 FROM yichen_planning.items WHERE kind='task' AND schedule IS NOT NULL) THEN
        RAISE EXCEPTION 'Timed task records require explicit handling before the date-only task migration';
    END IF;
    IF EXISTS (SELECT 1 FROM yichen_planning.occurrences WHERE status='completed') THEN
        RAISE EXCEPTION 'Completed task occurrences require explicit handling before event-only recurrence';
    END IF;
END $$;

ALTER TABLE yichen_planning.occurrences DROP CONSTRAINT occurrences_status_check;
ALTER TABLE yichen_planning.occurrences ADD CONSTRAINT occurrences_status_check
    CHECK (status IN ('pending','skipped'));

ALTER TABLE yichen_planning.items ADD COLUMN parent_task_id text;
ALTER TABLE yichen_planning.items ADD COLUMN task_date text;
UPDATE yichen_planning.items SET task_date=deadline_date,
    task_status=CASE WHEN task_status IN ('inbox','in_progress') THEN 'todo' ELSE task_status END;

ALTER TABLE yichen_planning.items DROP COLUMN plan_id;
ALTER TABLE yichen_planning.items DROP COLUMN deadline_date;
ALTER TABLE yichen_planning.items DROP COLUMN estimated_minutes;

DO $$
DECLARE constraint_name text;
BEGIN
    FOR constraint_name IN SELECT conname FROM pg_constraint
        WHERE conrelid='yichen_planning.items'::regclass AND contype='c'
        AND (pg_get_constraintdef(oid) LIKE '%''plan''%'
            OR pg_get_constraintdef(oid) LIKE '%''inbox''%')
    LOOP
        EXECUTE format('ALTER TABLE yichen_planning.items DROP CONSTRAINT %I',constraint_name);
    END LOOP;
END $$;

ALTER TABLE yichen_planning.items ADD CONSTRAINT planning_item_kind CHECK (kind IN ('event','task'));
ALTER TABLE yichen_planning.items ADD CONSTRAINT planning_task_parent
    FOREIGN KEY (scope_id,parent_task_id) REFERENCES yichen_planning.items(scope_id,item_id);
ALTER TABLE yichen_planning.items ADD CONSTRAINT planning_task_facts CHECK (
    (kind='task' AND schedule IS NULL AND task_status IS NOT NULL AND task_status IN ('todo','completed')
        AND ((task_status='completed')=(completed_at_unix_ms IS NOT NULL))
        AND (parent_task_id IS NULL OR parent_task_id<>item_id))
    OR (kind='event' AND schedule IS NOT NULL AND task_status IS NULL
        AND parent_task_id IS NULL AND task_date IS NULL AND completed_at_unix_ms IS NULL)
);
ALTER TABLE yichen_planning.items ADD CONSTRAINT planning_task_date CHECK (
    task_date IS NULL OR task_date ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}$'
);
CREATE INDEX planning_items_parent ON yichen_planning.items(scope_id,parent_task_id,item_id)
    WHERE kind='task';
CREATE INDEX planning_items_task_date ON yichen_planning.items(scope_id,task_date,item_id)
    WHERE task_date IS NOT NULL;
