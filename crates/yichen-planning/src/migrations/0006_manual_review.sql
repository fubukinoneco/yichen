-- Retire purchase plans and their dedicated scaffolding, never ordinary task links or expenses.
DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM yichen_planning.finance_purchases p
        JOIN yichen_planning.items i ON i.scope_id=p.scope_id
            AND i.item_id=p.data->'purchase'->'task_link'->>'task_id'
        WHERE p.data->'purchase'->'task_link'->>'kind'='dedicated'
            AND (i.kind<>'task' OR i.parent_task_id IS NOT NULL OR EXISTS (
                SELECT 1 FROM yichen_planning.items c
                WHERE c.scope_id=i.scope_id AND c.parent_task_id=i.item_id))
    ) THEN
        RAISE EXCEPTION 'Dedicated purchase scaffolding has an unexpected task tree; refusing to delete ordinary tasks';
    END IF;
END $$;

DELETE FROM yichen_planning.operations o USING yichen_planning.finance_purchases p
WHERE o.scope_id=p.scope_id AND o.receipt->'item'->>'item_id'=p.data->'purchase'->'task_link'->>'task_id'
    AND p.data->'purchase'->'task_link'->>'kind'='dedicated';
DELETE FROM yichen_planning.items i USING yichen_planning.finance_purchases p
WHERE i.scope_id=p.scope_id AND i.item_id=p.data->'purchase'->'task_link'->>'task_id'
    AND p.data->'purchase'->'task_link'->>'kind'='dedicated' AND i.kind='task';

DELETE FROM yichen_planning.operations
WHERE receipt->>'action' IN ('purchase_create','purchase_update','purchase_settle')
    OR (receipt->'purchase' IS NOT NULL AND receipt->'purchase'<>'null'::jsonb
        AND (receipt->'record' IS NULL OR receipt->'record'='null'::jsonb));
UPDATE yichen_planning.operations
SET receipt=CASE WHEN receipt->'record' IS NOT NULL AND receipt->'record'<>'null'::jsonb
    THEN jsonb_set(receipt-'purchase'-'task_effect','{record}',(receipt->'record')-'purchase_id')
    ELSE receipt-'purchase'-'task_effect' END
WHERE receipt ? 'purchase' OR receipt ? 'task_effect';
UPDATE yichen_planning.finance_records SET data=data-'purchase_id';
ALTER TABLE yichen_planning.finance_records DROP COLUMN purchase_id CASCADE;
DROP TABLE yichen_planning.finance_purchases;

ALTER TABLE yichen_planning.items ADD COLUMN body text NOT NULL DEFAULT '';
ALTER TABLE yichen_planning.items ADD CONSTRAINT planning_task_body
    CHECK (octet_length(body)<=16384 AND (kind='task' OR body=''));

CREATE TABLE yichen_planning.task_completion_state (
    scope_id text NOT NULL,
    task_id text NOT NULL,
    fingerprint text NOT NULL,
    completed_since_unix_ms bigint,
    PRIMARY KEY(scope_id,task_id),
    FOREIGN KEY(scope_id,task_id) REFERENCES yichen_planning.items(scope_id,item_id) ON DELETE CASCADE,
    CHECK (completed_since_unix_ms IS NULL OR completed_since_unix_ms>0)
);

CREATE TABLE yichen_planning.archive_maintenance (
    scope_id text PRIMARY KEY REFERENCES yichen_planning.scope_state(scope_id),
    as_of_unix_ms bigint NOT NULL CHECK(as_of_unix_ms>0),
    local_date text NOT NULL CHECK(local_date ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}$')
);

ALTER TABLE yichen_planning.occurrences DROP CONSTRAINT occurrences_status_check;
ALTER TABLE yichen_planning.occurrences ADD CONSTRAINT occurrences_status_check
    CHECK(status IN ('pending','skipped','archived','deleted'));
CREATE INDEX planning_occurrences_archive ON yichen_planning.occurrences(scope_id,status,actual_start_ms,occurrence_id);
