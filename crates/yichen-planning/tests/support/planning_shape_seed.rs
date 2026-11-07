pub const SHAPE_V6_SEED_SQL: &str = "INSERT INTO yichen_planning.scope_state VALUES('shape-deep',0),('shape-star',0);
            INSERT INTO yichen_planning.items(scope_id,item_id,kind,title,notes,task_status,parent_task_id,
                created_at_unix_ms,updated_at_unix_ms,revision,sort_value)
            SELECT 'shape-deep','deep-'||n,'task','synthetic deep','','todo',
                CASE WHEN n=1 THEN NULL ELSE 'deep-'||(n-1) END,
                1790841600000,1790841600000,1,9223372036854775807
                FROM generate_series(1,5000) n ORDER BY n;
            INSERT INTO yichen_planning.items(scope_id,item_id,kind,title,notes,task_status,parent_task_id,
                created_at_unix_ms,updated_at_unix_ms,revision,sort_value)
            SELECT 'shape-star','star-'||n,'task','synthetic star','','todo',
                CASE WHEN n=1 THEN NULL ELSE 'star-1' END,
                1790841600000,1790841600000,1,9223372036854775807
                FROM generate_series(1,5000) n ORDER BY n";
