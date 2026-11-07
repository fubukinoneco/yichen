use super::*;

// Identical committed v6 facts feed the immutable reference and current bodies.
// These are new synthetic rows, not copied data or rewritten migration history.
pub(super) fn seed_rollup_cases(probe: &mut Client) -> Result<(), Value> {
    probe.batch_execute("INSERT INTO yichen_planning.scope_state VALUES
        ('b4-rollup-a',0),('b4-rollup-b',0),('b4-empty-scope',0);
        INSERT INTO yichen_planning.items(scope_id,item_id,kind,title,body,notes,task_status,parent_task_id,
            completed_at_unix_ms,archived_at_unix_ms,created_at_unix_ms,updated_at_unix_ms,revision,sort_value)
        SELECT scope_id,item_id,'task',item_id,'owned full body','owned full notes',
            CASE WHEN completed_offset IS NULL THEN 'todo' ELSE 'completed' END,parent_task_id,
            1790841600000+completed_offset,CASE WHEN archived THEN 1790841600900 ELSE NULL END,
            1790841600000+created_offset,1790841600900,1,9223372036854775807
        FROM (VALUES
            ('b4-rollup-a','root',NULL::text,NULL::bigint,false,0::bigint),
            ('b4-rollup-a','done','root',100,false,0),
            ('b4-rollup-a','todo','root',NULL,false,0),
            ('b4-rollup-a','archived-leaf','root',120,true,0),
            ('b4-rollup-a','archived-branch','root',NULL,true,0),
            ('b4-rollup-a','hidden-done','archived-branch',130,false,0),
            ('b4-rollup-a','all-archived',NULL,NULL,false,0),
            ('b4-rollup-a','closed-one','all-archived',140,true,0),
            ('b4-rollup-a','closed-two','all-archived',NULL,true,0),
            ('b4-rollup-a','completed-root',NULL,NULL,false,300),
            ('b4-rollup-a','completed-early','completed-root',100,false,0),
            ('b4-rollup-a','completed-late','completed-root',200,false,0),
            ('b4-rollup-a','later-root',NULL,NULL,false,0),
            ('b4-rollup-a','later-leaf','later-root',500,false,0),
            ('b4-rollup-a','archived-root',NULL,160,true,0),
            ('b4-rollup-a','hidden-internal','archived-root',NULL,false,0),
            ('b4-rollup-a','hidden-leaf','hidden-internal',170,false,0),
            ('b4-rollup-b','root',NULL,NULL,true,0),
            ('b4-rollup-b','done','root',NULL,false,0),
            ('b4-rollup-b','todo','root',180,false,0)
        ) s(scope_id,item_id,parent_task_id,completed_offset,archived,created_offset)")
        .map_err(|error| db_error("rollup_seed", &error))
}

pub(super) fn helpers_absent(probe: &mut Client) -> Result<bool, Value> {
    probe
        .query_one(
            "SELECT NOT EXISTS(SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
        WHERE c.relname IN ('yichen_planning_v7_nodes','yichen_planning_v7_nodes_parent',
            'yichen_planning_v7_queue','yichen_planning_v7_queue_visit_sequence_seq')
            AND (n.nspname LIKE 'pg_temp_%' OR n.nspname IN ('public','yichen_planning')))",
            &[],
        )
        .map_err(|error| db_error("temporary_helpers", &error))?
        .try_get(0)
        .map_err(|error| db_error("temporary_helpers", &error))
}

fn source_parts(value: &Value) -> Value {
    json!({"items":value["items"],"scopes":value["scopes"],"receipts":value["receipts"]})
}

fn projection_snapshot(probe: &mut Client) -> Result<Value, Value> {
    probe.query_one("SELECT jsonb_build_object(
        'projection',(SELECT jsonb_agg(to_jsonb(p) ORDER BY scope_id,task_id) FROM yichen_planning.task_projection p),
        'guard',(SELECT jsonb_agg(to_jsonb(g) ORDER BY scope_id) FROM yichen_planning.task_projection_guard g),
        'columns',(SELECT jsonb_agg(jsonb_build_array(c.relname,a.attnum,a.attname,
            format_type(a.atttypid,a.atttypmod),a.attnotnull) ORDER BY c.relname,a.attnum)
            FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid JOIN pg_namespace n ON n.oid=c.relnamespace
            WHERE n.nspname='yichen_planning' AND c.relname IN ('task_projection','task_projection_guard')
                AND a.attnum>0 AND NOT a.attisdropped),
        'constraints',(SELECT jsonb_agg(jsonb_build_array(c.relname,x.conname,pg_get_constraintdef(x.oid)) ORDER BY c.relname,x.conname)
            FROM pg_constraint x JOIN pg_class c ON c.oid=x.conrelid JOIN pg_namespace n ON n.oid=c.relnamespace
            WHERE n.nspname='yichen_planning' AND c.relname IN ('task_projection','task_projection_guard')),
        'indexes',(SELECT jsonb_agg(jsonb_build_array(indexname,indexdef) ORDER BY indexname) FROM pg_indexes
            WHERE schemaname='yichen_planning' AND (tablename IN ('task_projection','task_projection_guard')
                OR indexname='planning_items_parent_sort')),
        'function',pg_get_functiondef('yichen_planning.guard_task_projection()'::regprocedure),
        'trigger',(SELECT pg_get_triggerdef(oid) FROM pg_trigger WHERE tgrelid='yichen_planning.items'::regclass
            AND tgname='planning_task_projection_guard' AND NOT tgisinternal))", &[])
        .map_err(|error| db_error("projection_snapshot", &error))?.try_get(0)
        .map_err(|error| db_error("projection_snapshot", &error))
}

fn rollup_oracle(probe: &mut Client) -> Result<bool, Value> {
    probe.query_one("WITH expected(scope_id,task_id,child_count,child_total,child_completed,total,completed,archived,fallback_offset) AS (VALUES
        ('projection-v6','v6-root',2::bigint,1::bigint,1::bigint,1::bigint,1::bigint,false,10::bigint),
        ('projection-v6','v6-leaf',0,0,0,1,1,false,NULL),
        ('projection-v6','v6-archived',1,1,1,0,0,true,NULL),
        ('projection-v6','v6-hidden',0,0,0,1,1,true,NULL),
        ('projection-v6','v6-missing-clock',0,0,0,1,1,false,NULL),
        ('b4-rollup-a','root',4,2,1,2,1,false,NULL),
        ('b4-rollup-a','done',0,0,0,1,1,false,NULL),
        ('b4-rollup-a','todo',0,0,0,1,0,false,NULL),
        ('b4-rollup-a','archived-leaf',0,0,0,0,0,true,NULL),
        ('b4-rollup-a','archived-branch',1,1,1,0,0,true,NULL),
        ('b4-rollup-a','hidden-done',0,0,0,1,1,true,NULL),
        ('b4-rollup-a','all-archived',2,0,0,0,0,false,NULL),
        ('b4-rollup-a','closed-one',0,0,0,0,0,true,NULL),
        ('b4-rollup-a','closed-two',0,0,0,0,0,true,NULL),
        ('b4-rollup-a','completed-root',2,2,2,2,2,false,300),
        ('b4-rollup-a','completed-early',0,0,0,1,1,false,NULL),
        ('b4-rollup-a','completed-late',0,0,0,1,1,false,NULL),
        ('b4-rollup-a','later-root',1,1,1,1,1,false,500),
        ('b4-rollup-a','later-leaf',0,0,0,1,1,false,NULL),
        ('b4-rollup-a','archived-root',1,1,1,0,0,true,NULL),
        ('b4-rollup-a','hidden-internal',1,1,1,1,1,true,NULL),
        ('b4-rollup-a','hidden-leaf',0,0,0,1,1,true,NULL),
        ('b4-rollup-b','root',2,2,1,0,0,true,NULL),
        ('b4-rollup-b','done',0,0,0,1,0,true,NULL),
        ('b4-rollup-b','todo',0,0,0,1,1,true,NULL))
        SELECT (SELECT count(*) FROM expected)=25 AND (SELECT count(*) FROM yichen_planning.task_projection)=25
            AND NOT EXISTS(SELECT 1 FROM expected e FULL JOIN yichen_planning.task_projection p USING(scope_id,task_id)
                WHERE e.task_id IS NULL OR p.task_id IS NULL OR
                (p.child_count,p.child_total_leaf_tasks,p.child_completed_leaf_tasks,p.total_leaf_tasks,
                    p.completed_leaf_tasks,p.effectively_archived,p.fallback_completed_at_unix_ms)
                IS DISTINCT FROM (e.child_count,e.child_total,e.child_completed,e.total,e.completed,e.archived,
                    1790841600000+e.fallback_offset))", &[])
        .map_err(|error| db_error("rollup_oracle", &error))?.try_get(0)
        .map_err(|error| db_error("rollup_oracle", &error))
}

fn new_clocks_conservative(probe: &mut Client, floor: i64) -> Result<bool, Value> {
    probe.query_one("SELECT (SELECT count(*) FROM yichen_planning.task_completion_state)=25
        AND count(*)=21 AND COALESCE(bool_and(CASE WHEN NOT p.effectively_archived
            AND p.total_leaf_tasks>0 AND p.total_leaf_tasks=p.completed_leaf_tasks
            THEN c.completed_since_unix_ms IS NOT NULL AND c.completed_since_unix_ms>=GREATEST(i.created_at_unix_ms,$1)
                AND c.completed_since_unix_ms<=(extract(epoch FROM clock_timestamp())*1000)::bigint+1
            ELSE c.completed_since_unix_ms IS NULL END),false)
        FROM yichen_planning.task_completion_state c JOIN yichen_planning.task_projection p
            ON p.scope_id=c.scope_id AND p.task_id=c.task_id
        JOIN yichen_planning.items i ON i.scope_id=p.scope_id AND i.item_id=p.task_id
        WHERE c.fingerprint='projection-v7'", &[&floor])
        .map_err(|error| db_error("conservative_clocks", &error))?.try_get(0)
        .map_err(|error| db_error("conservative_clocks", &error))
}

pub(super) fn clock_floor(probe: &mut Client) -> Result<i64, Value> {
    probe
        .query_one(
            "SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint",
            &[],
        )
        .map_err(|error| db_error("clock_floor", &error))?
        .try_get(0)
        .map_err(|error| db_error("clock_floor", &error))
}

fn legacy_set(set: &MigrationSet) -> Result<MigrationSet, Value> {
    let legacy = MigrationDefinition::new(7, LEGACY_V7_SQL)
        .map_err(|error| runtime_error("legacy_definition", &error))?;
    require(
        legacy.checksum() == LEGACY_V7_SHA256,
        "legacy_definition",
        "complete_original_v7_identity_required",
    )?;
    let mut definitions = set.migrations()[..6].to_vec();
    definitions.push(legacy);
    MigrationSet::new(set.module().clone(), definitions)
        .map_err(|error| runtime_error("legacy_set", &error))
}

fn mismatch<T>(result: &Result<T, PostgresRuntimeError>) -> bool {
    matches!(result,Err(error) if error.kind()==PostgresRuntimeErrorKind::MigrationHistoryMismatch)
}

fn record_fields(history: &History) -> Value {
    json!(history.iter().map(|(version,checksum,at)|json!({"version":version,"checksum":checksum,"applied_at":at})).collect::<Vec<_>>())
}

pub(super) fn reference_and_history_contracts(
    manager: &PostgresProcessManager,
    set: &MigrationSet,
    fault: &MigrationSet,
    current: &mut Client,
    original_business: &Value,
    current_floor: i64,
    report: &mut Value,
) -> Result<(), Value> {
    let legacy_set = legacy_set(set)?;
    let current_projection = projection_snapshot(current)?;
    let current_business = business_snapshot(current)?;
    let current_clock_contract = new_clocks_conservative(current, current_floor)?;
    require(
        source_parts(original_business) == source_parts(&current_business)
            && rollup_oracle(current)?
            && current_clock_contract
            && helpers_absent(current)?,
        "current_rollup_contract",
        "indexed_projection_or_source_conservative_clock_contract_failed",
    )?;
    report["current_projection_matches_explicit_25_row_oracle"] = json!(true);
    report["current_source_items_scopes_receipts_preserved"] = json!(true);
    report["current_missing_clocks_conservative"] = json!(true);
    report["current_temporary_helpers_absent"] = json!(true);

    report["v6_setup_apply_call_count"] = json!(2);
    let (catalog, target) = fresh_v6(manager, set, "a")?;
    let mut reference = catalog
        .connect(&target)
        .map_err(|error| runtime_error("reference_connect", &error))?;
    let original = planning_projection::seed_v6_fixture(&mut reference);
    seed_rollup_cases(&mut reference)?;
    let before = business_snapshot(&mut reference)?;
    require(
        before == *original_business,
        "reference_seed",
        "equivalent_original_committed_v6_facts_required",
    )?;
    let before_history = history(&mut reference, &legacy_set, 6)?;
    let floor = clock_floor(&mut reference)?;
    report["legacy_reference_standard_apply_call_count"] = json!(1);
    let applied = catalog
        .apply_migrations(&target, &legacy_set)
        .map_err(|error| runtime_error("legacy_reference_apply", &error))?;
    require(
        applied.previous_version == 6
            && applied.current_version == 7
            && applied.applied_versions == [7],
        "legacy_reference_apply",
        "immutable_original_v7_must_be_genuinely_executed",
    )?;
    let installed = history(&mut reference, &legacy_set, 7)?;
    require(
        installed.starts_with(&before_history),
        "reference_history",
        "original_six_records_must_remain_unchanged",
    )?;
    let reference_service = PostgresPlanningService::new(
        catalog
            .connect(&target)
            .map_err(|error| runtime_error("reference_service", &error))?,
    );
    planning_projection::assert_v6_fixture(&reference_service, &mut reference, &original);
    drop(reference_service);
    let reference_projection = projection_snapshot(&mut reference)?;
    let after = business_snapshot(&mut reference)?;
    let clocks_valid = new_clocks_conservative(&mut reference, floor)?;
    let equivalent = current_projection == reference_projection
        && rollup_oracle(&mut reference)?
        && source_parts(&before) == source_parts(&after)
        && clocks_valid
        && helpers_absent(&mut reference)?;
    report["immutable_reference_execution_checksum"] = json!(legacy_set.migrations()[6].checksum());
    report["reference_projection_schema_guard_sha256"] = json!(digest(&reference_projection)?);
    report["current_projection_schema_guard_sha256"] = json!(digest(&current_projection)?);
    report["immutable_reference_projection_schema_guard_equivalence_passed"] = json!(equivalent);
    report["reference_nonempty_clocks_receipt_and_conservative_backfill_passed"] = json!(clocks_valid);
    require(
        equivalent,
        "reference_equivalence",
        "original_and_indexed_permanent_projection_schema_guard_and_source_contract_required",
    )?;

    reference
        .batch_execute(
            "CREATE SEQUENCE yichen_planning.b4_completion_marker START 1;
        SELECT nextval('yichen_planning.b4_completion_marker');",
        )
        .map_err(|error| db_error("legacy_skip_marker", &error))?;
    let unchanged_business = business_snapshot(&mut reference)?;
    let unchanged_projection = projection_snapshot(&mut reference)?;
    let strict = MigrationSet::new(set.module().clone(), set.migrations().to_vec())
        .map_err(|error| runtime_error("strict_set", &error))?;
    report["legacy_strict_status_call_count"] = json!(1);
    let strict_status = catalog.migration_status(&target, &strict);
    report["legacy_strict_apply_call_count"] = json!(1);
    let strict_apply = catalog.apply_migrations(&target, &strict);
    let strict_refused = mismatch(&strict_status) && mismatch(&strict_apply);
    report["default_strict_set_refuses_genuine_legacy_history"] = json!(strict_refused);
    require(
        strict_refused,
        "legacy_strict_history",
        "no_global_or_implicit_checksum_alias_permitted",
    )?;
    report["legacy_compatible_status_call_count"] = json!(1);
    let status = catalog
        .migration_status(&target, fault)
        .map_err(|error| runtime_error("legacy_compatible_status", &error))?;
    report["legacy_compatible_apply_call_count"] = json!(1);
    let skipped = catalog
        .apply_migrations(&target, fault)
        .map_err(|error| runtime_error("legacy_compatible_apply", &error))?;
    let final_history = history(&mut reference, &legacy_set, 7)?;
    let final_marker = marker(&mut reference)?;
    let legacy_skip = status.current_version == 7
        && status.target_version == 7
        && status.pending_versions.is_empty()
        && skipped.previous_version == 7
        && skipped.current_version == 7
        && skipped.applied_versions.is_empty()
        && installed == final_history
        && unchanged_business == business_snapshot(&mut reference)?
        && unchanged_projection == projection_snapshot(&mut reference)?
        && final_marker == 1;
    report["legacy_history_before"] = record_fields(&installed);
    report["legacy_history_after"] = record_fields(&final_history);
    report["legacy_marker_after_strict_refusal_and_compatible_skip"] = json!(final_marker);
    report["legacy_checksum_applied_at_business_and_fault_hook_skip_passed"] = json!(legacy_skip);
    require(
        legacy_skip,
        "legacy_compatible_skip",
        "accepted_original_v7_must_not_be_rerun_rewritten_or_normalized",
    )?;
    drop(reference);

    report["v6_setup_apply_call_count"] = json!(3);
    let (unknown_catalog, unknown_target) = fresh_v6(manager, set, "b")?;
    let mut unknown = unknown_catalog
        .connect(&unknown_target)
        .map_err(|error| runtime_error("unknown_connect", &error))?;
    let _unknown_legacy = planning_projection::seed_v6_fixture(&mut unknown);
    let mut unknown_definitions = set.migrations()[..6].to_vec();
    unknown_definitions.push(
        MigrationDefinition::new(
            7,
            format!("{LEGACY_V7_SQL}\n-- B4 owned unrecognized complete execution definition.\n"),
        )
        .map_err(|error| runtime_error("unknown_definition", &error))?,
    );
    let unknown_set = MigrationSet::new(set.module().clone(), unknown_definitions)
        .map_err(|error| runtime_error("unknown_set", &error))?;
    let unknown_checksum = unknown_set.migrations()[6].checksum();
    require(
        unknown_checksum != LEGACY_V7_SHA256 && unknown_checksum != set.migrations()[6].checksum(),
        "unknown_definition",
        "third_genuine_executed_checksum_required",
    )?;
    report["unknown_definition_standard_install_call_count"] = json!(1);
    let unknown_install = unknown_catalog
        .apply_migrations(&unknown_target, &unknown_set)
        .map_err(|error| runtime_error("unknown_definition_install", &error))?;
    require(
        unknown_install.previous_version == 6
            && unknown_install.current_version == 7
            && unknown_install.applied_versions == [7],
        "unknown_definition_install",
        "unknown_fixture_must_be_installed_via_ordinary_catalog_not_registry_writes",
    )?;
    let unknown_history = history(&mut unknown, &unknown_set, 7)?;
    let unknown_business = business_snapshot(&mut unknown)?;
    let unknown_projection = projection_snapshot(&mut unknown)?;
    report["unknown_history_status_call_count"] = json!(1);
    let refused_status = unknown_catalog.migration_status(&unknown_target, set);
    report["unknown_history_apply_call_count"] = json!(1);
    let refused_apply = unknown_catalog.apply_migrations(&unknown_target, set);
    let unknown_refused = mismatch(&refused_status)
        && mismatch(&refused_apply)
        && unknown_history == history(&mut unknown, &unknown_set, 7)?
        && unknown_business == business_snapshot(&mut unknown)?
        && unknown_projection == projection_snapshot(&mut unknown)?;
    report["unknown_genuinely_installed_checksum"] = json!(unknown_checksum);
    report["unknown_genuine_history_refused_without_rewrite"] = json!(unknown_refused);
    report["direct_registry_writes_performed"] = json!(false);
    require(
        unknown_refused,
        "unknown_history",
        "unknown_actual_execution_checksum_must_still_fail_closed",
    )?;
    drop(unknown);

    let mut empty_projection = None;
    for (index, (key, definition)) in [("c", set), ("f", &legacy_set)].into_iter().enumerate() {
        report["v6_setup_apply_call_count"] = json!(index + 4);
        let (empty_catalog, empty_target) = fresh_v6(manager, set, key)?;
        let mut empty = empty_catalog
            .connect(&empty_target)
            .map_err(|error| runtime_error("empty_connect", &error))?;
        empty
            .batch_execute("INSERT INTO yichen_planning.scope_state VALUES('b4-empty-tasks',0)")
            .map_err(|error| db_error("empty_seed", &error))?;
        let empty_before = business_snapshot(&mut empty)?;
        let empty_history = history(&mut empty, definition, 6)?;
        report["empty_standard_apply_call_count"] = json!(index + 1);
        let empty_applied = empty_catalog
            .apply_migrations(&empty_target, definition)
            .map_err(|error| runtime_error("empty_apply", &error))?;
        let empty_after = business_snapshot(&mut empty)?;
        let empty_after_history = history(&mut empty, definition, 7)?;
        let projection = projection_snapshot(&mut empty)?;
        require(
            empty_applied.previous_version == 6
                && empty_applied.current_version == 7
                && empty_applied.applied_versions == [7]
                && empty_before == empty_after
                && empty_after_history.starts_with(&empty_history)
                && projection["projection"].is_null()
                && projection["guard"].is_null()
                && helpers_absent(&mut empty)?,
            "empty_tasks",
            "empty_task_set_must_not_fail_or_create_spurious_projection_clock_guard_rows",
        )?;
        if let Some(current_empty) = &empty_projection {
            require(
                current_empty == &projection,
                "empty_equivalence",
                "empty_original_and_indexed_schema_must_match",
            )?;
        } else {
            empty_projection = Some(projection);
        }
        drop(empty);
    }
    report["empty_original_and_indexed_task_sets_passed"] = json!(true);
    report["reference_and_history_contracts_passed"] = json!(true);
    Ok(())
}
