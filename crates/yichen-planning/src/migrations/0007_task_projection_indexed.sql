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

-- The preceding non-concurrent index holds the source write-conflict lock.
-- Keep helpers session-local, fresh and narrow; never copy task bodies or paths.
CREATE TEMP TABLE yichen_planning_v7_nodes (
    scope_id text NOT NULL,
    item_id text NOT NULL,
    parent_task_id text,
    archived boolean NOT NULL,
    task_status text NOT NULL,
    completed_at_unix_ms bigint,
    created_at_unix_ms bigint NOT NULL,
    child_count bigint NOT NULL DEFAULT 0 CHECK(child_count>=0),
    child_total_leaf_tasks bigint NOT NULL DEFAULT 0 CHECK(child_total_leaf_tasks>=0),
    child_completed_leaf_tasks bigint NOT NULL DEFAULT 0 CHECK(child_completed_leaf_tasks>=0),
    total_leaf_tasks bigint NOT NULL DEFAULT 0 CHECK(total_leaf_tasks>=0),
    completed_leaf_tasks bigint NOT NULL DEFAULT 0 CHECK(completed_leaf_tasks>=0),
    last_completion bigint,
    PRIMARY KEY(scope_id,item_id),
    CHECK(child_completed_leaf_tasks<=child_total_leaf_tasks),
    CHECK(completed_leaf_tasks<=total_leaf_tasks)
) ON COMMIT DROP;
CREATE INDEX yichen_planning_v7_nodes_parent ON pg_temp.yichen_planning_v7_nodes(scope_id,parent_task_id);
INSERT INTO pg_temp.yichen_planning_v7_nodes(scope_id,item_id,parent_task_id,archived,task_status,
    completed_at_unix_ms,created_at_unix_ms)
SELECT scope_id,item_id,parent_task_id,archived_at_unix_ms IS NOT NULL,task_status,
    completed_at_unix_ms,created_at_unix_ms FROM yichen_planning.items WHERE kind='task';
UPDATE pg_temp.yichen_planning_v7_nodes n SET child_count=c.children
FROM (SELECT scope_id,parent_task_id,count(*) AS children FROM pg_temp.yichen_planning_v7_nodes
    WHERE parent_task_id IS NOT NULL GROUP BY scope_id,parent_task_id) c
WHERE n.scope_id=c.scope_id AND n.item_id=c.parent_task_id;

CREATE TEMP TABLE yichen_planning_v7_queue (
    visit_sequence bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    scope_id text NOT NULL,
    item_id text NOT NULL,
    depth integer NOT NULL CHECK(depth BETWEEN 1 AND 5000),
    effectively_archived boolean NOT NULL,
    UNIQUE(scope_id,item_id)
) ON COMMIT DROP;

DO $$
DECLARE entry record; previous_sequence bigint:=0; visited bigint:=0; expected bigint;
BEGIN
    IF EXISTS(SELECT 1 FROM pg_temp.yichen_planning_v7_nodes c
        LEFT JOIN pg_temp.yichen_planning_v7_nodes p ON p.scope_id=c.scope_id AND p.item_id=c.parent_task_id
        WHERE c.parent_task_id IS NOT NULL AND p.item_id IS NULL) THEN
        RAISE EXCEPTION 'Planning task forest contains an invalid task parent';
    END IF;
    SELECT count(*) INTO expected FROM pg_temp.yichen_planning_v7_nodes;
    INSERT INTO pg_temp.yichen_planning_v7_queue(scope_id,item_id,depth,effectively_archived)
    SELECT scope_id,item_id,1,archived FROM pg_temp.yichen_planning_v7_nodes WHERE parent_task_id IS NULL;
    LOOP
        SELECT q.visit_sequence,q.scope_id,q.item_id,q.depth,q.effectively_archived INTO entry
        FROM pg_temp.yichen_planning_v7_queue q WHERE q.visit_sequence>previous_sequence
        ORDER BY q.visit_sequence LIMIT 1;
        EXIT WHEN NOT FOUND;
        IF entry.depth=5000 AND EXISTS(SELECT 1 FROM pg_temp.yichen_planning_v7_nodes c
            WHERE c.scope_id=entry.scope_id AND c.parent_task_id=entry.item_id) THEN
            RAISE EXCEPTION 'Planning task forest exceeds maximum depth';
        END IF;
        INSERT INTO pg_temp.yichen_planning_v7_queue(scope_id,item_id,depth,effectively_archived)
        SELECT c.scope_id,c.item_id,entry.depth+1,entry.effectively_archived OR c.archived
        FROM pg_temp.yichen_planning_v7_nodes c
        WHERE c.scope_id=entry.scope_id AND c.parent_task_id=entry.item_id;
        previous_sequence:=entry.visit_sequence;
        visited:=visited+1;
    END LOOP;
    IF visited<>expected THEN
        RAISE EXCEPTION 'Planning task forest is disconnected or cyclic';
    END IF;
END $$;

DO $$
DECLARE entry record; current_node record; total_value bigint; completed_value bigint; last_value bigint;
BEGIN
    -- The cursor retains only immutable keys. Fetch accumulators anew after all
    -- descendants have contributed; prefetching complete rows would use stale sums.
    FOR entry IN SELECT q.scope_id,q.item_id FROM pg_temp.yichen_planning_v7_queue q ORDER BY q.visit_sequence DESC LOOP
        SELECT n.* INTO current_node FROM pg_temp.yichen_planning_v7_nodes n
        WHERE n.scope_id=entry.scope_id AND n.item_id=entry.item_id;
        IF NOT FOUND THEN RAISE EXCEPTION 'Planning task rollup node is missing'; END IF;
        IF current_node.archived THEN
            total_value:=0; completed_value:=0; last_value:=NULL;
        ELSIF current_node.child_count=0 THEN
            IF current_node.child_total_leaf_tasks<>0 OR current_node.child_completed_leaf_tasks<>0 THEN
                RAISE EXCEPTION 'Planning task leaf has child contributions';
            END IF;
            total_value:=1;
            completed_value:=CASE WHEN current_node.task_status='completed' THEN 1 ELSE 0 END;
            last_value:=current_node.completed_at_unix_ms;
        ELSE
            total_value:=current_node.child_total_leaf_tasks;
            completed_value:=current_node.child_completed_leaf_tasks;
            last_value:=current_node.last_completion;
        END IF;
        IF total_value<0 OR completed_value<0 OR completed_value>total_value THEN
            RAISE EXCEPTION 'Planning task rollup counts are inconsistent';
        END IF;
        UPDATE pg_temp.yichen_planning_v7_nodes SET total_leaf_tasks=total_value,
            completed_leaf_tasks=completed_value,last_completion=last_value
        WHERE scope_id=entry.scope_id AND item_id=entry.item_id;
        IF current_node.parent_task_id IS NOT NULL THEN
            UPDATE pg_temp.yichen_planning_v7_nodes SET
                child_total_leaf_tasks=child_total_leaf_tasks+total_value,
                child_completed_leaf_tasks=child_completed_leaf_tasks+completed_value,
                last_completion=GREATEST(last_completion,last_value)
            WHERE scope_id=entry.scope_id AND item_id=current_node.parent_task_id;
            IF NOT FOUND THEN RAISE EXCEPTION 'Planning task rollup parent is missing'; END IF;
        END IF;
    END LOOP;
END $$;

INSERT INTO yichen_planning.task_projection
SELECT n.scope_id,n.item_id,n.child_count,n.child_total_leaf_tasks,n.child_completed_leaf_tasks,
    n.total_leaf_tasks,n.completed_leaf_tasks,q.effectively_archived,
    CASE WHEN n.child_count>0 AND NOT q.effectively_archived AND n.total_leaf_tasks>0 AND n.total_leaf_tasks=n.completed_leaf_tasks
        THEN GREATEST(n.created_at_unix_ms,n.last_completion) ELSE NULL END
FROM pg_temp.yichen_planning_v7_nodes n JOIN pg_temp.yichen_planning_v7_queue q USING(scope_id,item_id);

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
