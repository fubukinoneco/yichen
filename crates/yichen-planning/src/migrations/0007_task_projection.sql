-- Validate the existing forest once, before replacing scope-wide read calculations.
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM yichen_planning.items c
        LEFT JOIN yichen_planning.items p ON p.scope_id=c.scope_id AND p.item_id=c.parent_task_id
        WHERE c.kind='task' AND c.parent_task_id IS NOT NULL AND (p.item_id IS NULL OR p.kind<>'task'))
    OR EXISTS (
        WITH RECURSIVE forest AS (
            SELECT scope_id,item_id,1 AS depth FROM yichen_planning.items
            WHERE kind='task' AND parent_task_id IS NULL
            UNION ALL SELECT c.scope_id,c.item_id,p.depth+1
            FROM forest p JOIN yichen_planning.items c
                ON c.scope_id=p.scope_id AND c.parent_task_id=p.item_id AND c.kind='task'
            WHERE p.depth<5000
        ) SELECT 1 FROM yichen_planning.items i WHERE i.kind='task'
            AND NOT EXISTS(SELECT 1 FROM forest f WHERE f.scope_id=i.scope_id AND f.item_id=i.item_id)
    ) THEN
        RAISE EXCEPTION 'Planning task forest is invalid or exceeds maximum depth';
    END IF;
END $$;

CREATE INDEX planning_items_parent_sort ON yichen_planning.items(scope_id,parent_task_id,sort_value,item_id)
    WHERE kind='task';

CREATE TABLE yichen_planning.task_projection (
    scope_id text NOT NULL,
    task_id text NOT NULL,
    child_count bigint NOT NULL CHECK(child_count>=0),
    child_total_leaf_tasks bigint NOT NULL CHECK(child_total_leaf_tasks>=0),
    child_completed_leaf_tasks bigint NOT NULL CHECK(child_completed_leaf_tasks>=0),
    total_leaf_tasks bigint NOT NULL CHECK(total_leaf_tasks>=0),
    completed_leaf_tasks bigint NOT NULL CHECK(completed_leaf_tasks>=0),
    effectively_archived boolean NOT NULL,
    fallback_completed_at_unix_ms bigint,
    PRIMARY KEY(scope_id,task_id),
    FOREIGN KEY(scope_id,task_id) REFERENCES yichen_planning.items(scope_id,item_id) ON DELETE CASCADE,
    CHECK(child_completed_leaf_tasks<=child_total_leaf_tasks),
    CHECK(child_count<>0 OR (child_total_leaf_tasks=0 AND child_completed_leaf_tasks=0)),
    CHECK(completed_leaf_tasks<=total_leaf_tasks)
);

WITH RECURSIVE nodes AS (
    SELECT i.*, (SELECT count(*) FROM yichen_planning.items c
        WHERE c.scope_id=i.scope_id AND c.parent_task_id=i.item_id AND c.kind='task') AS child_count
    FROM yichen_planning.items i WHERE i.kind='task'
), forest AS (
    SELECT n.scope_id,n.item_id,n.archived_at_unix_ms IS NOT NULL AS effectively_archived
    FROM nodes n WHERE n.parent_task_id IS NULL
    UNION ALL SELECT n.scope_id,n.item_id,p.effectively_archived OR n.archived_at_unix_ms IS NOT NULL
    FROM nodes n JOIN forest p ON p.scope_id=n.scope_id AND p.item_id=n.parent_task_id
), contributions AS (
    SELECT scope_id,item_id,parent_task_id,1::bigint AS total,
        (task_status='completed')::integer::bigint AS completed,completed_at_unix_ms AS last_completion
    FROM nodes WHERE child_count=0 AND archived_at_unix_ms IS NULL
    UNION ALL SELECT p.scope_id,p.item_id,p.parent_task_id,c.total,c.completed,c.last_completion
    FROM contributions c JOIN nodes p ON p.scope_id=c.scope_id AND p.item_id=c.parent_task_id
    WHERE p.archived_at_unix_ms IS NULL
), totals AS (
    SELECT scope_id,item_id,sum(total)::bigint AS total,sum(completed)::bigint AS completed,
        max(last_completion) AS last_completion FROM contributions GROUP BY scope_id,item_id
), children AS (
    SELECT n.scope_id,n.parent_task_id,sum(t.total)::bigint AS total,sum(t.completed)::bigint AS completed
    FROM nodes n JOIN totals t USING(scope_id,item_id)
    WHERE n.parent_task_id IS NOT NULL GROUP BY n.scope_id,n.parent_task_id
)
INSERT INTO yichen_planning.task_projection
SELECT n.scope_id,n.item_id,n.child_count,COALESCE(c.total,0),COALESCE(c.completed,0),
    COALESCE(t.total,0),COALESCE(t.completed,0),f.effectively_archived,
    CASE WHEN n.child_count>0 AND NOT f.effectively_archived AND t.total>0 AND t.total=t.completed
        THEN GREATEST(n.created_at_unix_ms,t.last_completion) ELSE NULL END
FROM nodes n JOIN forest f USING(scope_id,item_id)
LEFT JOIN totals t USING(scope_id,item_id)
LEFT JOIN children c ON c.scope_id=n.scope_id AND c.parent_task_id=n.item_id;

-- Existing v6 clocks and operation receipts are immutable during this migration.
-- A missing v6 clock cannot prove continuous completion, so begin it conservatively now.
INSERT INTO yichen_planning.task_completion_state(scope_id,task_id,fingerprint,completed_since_unix_ms)
SELECT p.scope_id,p.task_id,'projection-v7',
    CASE WHEN NOT p.effectively_archived AND p.total_leaf_tasks>0 AND p.total_leaf_tasks=p.completed_leaf_tasks
        THEN GREATEST(i.created_at_unix_ms,(extract(epoch FROM statement_timestamp())*1000)::bigint) ELSE NULL END
FROM yichen_planning.task_projection p JOIN yichen_planning.items i
    ON i.scope_id=p.scope_id AND i.item_id=p.task_id
ON CONFLICT(scope_id,task_id) DO NOTHING;

CREATE TABLE yichen_planning.task_projection_guard (
    scope_id text PRIMARY KEY REFERENCES yichen_planning.scope_state(scope_id),
    dirty boolean NOT NULL
);
INSERT INTO yichen_planning.task_projection_guard SELECT DISTINCT scope_id,false FROM yichen_planning.task_projection;

-- This is an invalidation fence, not a second projection implementation. Unsupported SQL
-- writes fail closed on subsequent reads; supported writers clear it in the same transaction.
CREATE FUNCTION yichen_planning.guard_task_projection() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE owner_scope text; parent_kind text; invalid boolean; ancestor_depth integer; branch_depth integer;
BEGIN
    owner_scope:=CASE WHEN TG_OP='DELETE' THEN OLD.scope_id ELSE NEW.scope_id END;
    IF TG_OP='UPDATE' AND (OLD.scope_id,OLD.item_id,OLD.kind) IS DISTINCT FROM (NEW.scope_id,NEW.item_id,NEW.kind) THEN
        RAISE EXCEPTION 'Planning item identity and kind are immutable';
    END IF;
    IF (TG_OP='DELETE' AND OLD.kind<>'task') OR (TG_OP<>'DELETE' AND NEW.kind<>'task') THEN
        RETURN CASE WHEN TG_OP='DELETE' THEN OLD ELSE NEW END;
    END IF;
    PERFORM 1 FROM yichen_planning.scope_state WHERE scope_id=owner_scope FOR UPDATE;
    IF TG_OP<>'DELETE' AND (TG_OP='INSERT' OR NEW.parent_task_id IS DISTINCT FROM OLD.parent_task_id) THEN
        IF NEW.parent_task_id IS NOT NULL THEN
            SELECT kind INTO parent_kind FROM yichen_planning.items
                WHERE scope_id=owner_scope AND item_id=NEW.parent_task_id;
            IF parent_kind IS DISTINCT FROM 'task' THEN RAISE EXCEPTION 'Planning task parent is not a task'; END IF;
        END IF;
        -- Bound the walk by depth, not a growing copied path. Keep the exact
        -- parent lookup parameterized instead of joining a whole scope per step.
        WITH RECURSIVE ancestors AS (
            SELECT item_id,parent_task_id,1 AS depth
            FROM yichen_planning.items WHERE scope_id=owner_scope AND item_id=NEW.parent_task_id AND kind='task'
            UNION ALL SELECT p.item_id,p.parent_task_id,a.depth+1
            FROM ancestors a CROSS JOIN LATERAL (
                SELECT item_id,parent_task_id FROM yichen_planning.items
                WHERE scope_id=owner_scope AND item_id=a.parent_task_id AND kind='task' LIMIT 1
            ) p
            WHERE a.item_id<>NEW.item_id AND a.depth<5000
        ) SELECT COALESCE(bool_or(item_id=NEW.item_id),false),COALESCE(max(depth),0)
            INTO invalid,ancestor_depth FROM ancestors;
        IF invalid OR ancestor_depth>=5000 THEN RAISE EXCEPTION 'Planning task cycle or excessive depth'; END IF;
        branch_depth:=1;
        IF TG_OP='UPDATE' THEN
            WITH RECURSIVE branch AS (
                SELECT NEW.item_id AS item_id,1 AS depth
                UNION ALL SELECT c.item_id,p.depth+1 FROM branch p JOIN yichen_planning.items c
                    ON c.scope_id=owner_scope AND c.parent_task_id=p.item_id AND c.kind='task' WHERE p.depth<=5000
            ) SELECT max(depth) INTO branch_depth FROM branch;
        END IF;
        IF ancestor_depth+branch_depth>5000 THEN RAISE EXCEPTION 'Planning task excessive depth'; END IF;
    END IF;
    INSERT INTO yichen_planning.task_projection_guard VALUES(owner_scope,true)
        ON CONFLICT(scope_id) DO UPDATE SET dirty=true;
    RETURN CASE WHEN TG_OP='DELETE' THEN OLD ELSE NEW END;
END $$;
CREATE TRIGGER planning_task_projection_guard BEFORE INSERT OR UPDATE OR DELETE ON yichen_planning.items
    FOR EACH ROW EXECUTE FUNCTION yichen_planning.guard_task_projection();
