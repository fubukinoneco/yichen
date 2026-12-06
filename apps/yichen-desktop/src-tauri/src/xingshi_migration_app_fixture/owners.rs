use super::*;

pub(super) fn ingest_actual_page(host: &NativeApp, page: &Value) {
    let store = host.app.state::<DesktopPostgresState>().xingshi_formal().unwrap();
    let workspace = host.scope.profile.workspace_database_key().to_owned();
    let cursor = store.formal_memory_m01_watermark(&workspace).unwrap();
    let entries = page["items"].as_array().unwrap().iter().filter(|item| item["sequence"].as_u64().unwrap() > cursor)
        .map(m01_entry).collect::<Result<Vec<_>, _>>().unwrap();
    if entries.is_empty() { return; }
    let next = entries.last().unwrap().origin_m01_seq;
    let lease_id = format!("i3-fixture-ingest-{}", ipc::random_hex(16).unwrap());
    assert!(store.acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
        workspace_id:workspace.clone(), lease_id:lease_id.clone(), holder_id:"synthetic-original-organizer".into(),
        scope:OrganizerWriteScope::FormalMemory, lease_duration_ms:30_000, now_unix_ms:ipc::unix_time_ms().unwrap(),
    }).unwrap().is_some());
    let result = store.ingest_formal_memory_page(FormalMemoryM01PageRequest {
        workspace_id:workspace.clone(), write_lease_id:lease_id.clone(), source_cursor:cursor,
        next_source_cursor:next, source_high_watermark:page["high_watermark"].as_u64().unwrap(),
        entries, ingested_at_unix_ms:ipc::unix_time_ms().unwrap(),
    });
    store.release_organizer_write_lease(ReleaseOrganizerWriteLeaseRequest {
        workspace_id:workspace, lease_id, holder_id:"synthetic-original-organizer".into(), released_at_unix_ms:ipc::unix_time_ms().unwrap(),
    }).unwrap();
    result.unwrap();
}

pub(super) fn wait_for_stage(host: &NativeApp, operation_id: &str, phase: &str) -> Value {
    assert!(matches!(phase, "exported" | "awaiting_confirmation"));
    let started = std::time::Instant::now();
    let deadline = started + Duration::from_secs(120);
    let mut next_probe = started;
    let mut pump_ticks = 0u32;
    let mut skipped_ticks = 0u32;
    println!("I3 fixture stage=wait_begin expected={phase} utc_ms={} pump_cadence_ms=500 probe_cadence_ms=1000 deadline_ms=120000", ipc::unix_time_ms().unwrap());
    loop {
        // Match the production Beichen maintenance delay, including work time.
        std::thread::sleep(Duration::from_millis(500));
        if std::time::Instant::now() >= deadline {
            eprintln!("I3 fixture stage=wait_deadline expected={phase} utc_ms={} elapsed_ms={} pump_ticks={pump_ticks} skipped_ticks={skipped_ticks}; original operation is not redispatched", ipc::unix_time_ms().unwrap(), started.elapsed().as_millis());
            panic!("original operation did not reach {phase} before the unchanged fixture deadline; inspect its original receipts");
        }
        let pumped = host.app.state::<DesktopBeichenState>()
            .migration_fixture_pump(&host.scope.native.owner_person_id).unwrap();
        pump_ticks += 1;
        if !pumped { skipped_ticks += 1; }
        if std::time::Instant::now() < next_probe { continue; }
        next_probe = std::time::Instant::now() + Duration::from_secs(1);
        let status = host.app.state::<crate::xingshi_migration::DesktopXingshiMigrationState>().runtime
            .status_for_local_ui(host.app.handle(), operation_id).unwrap();
        assert_ne!(status["phase"], "uncertain",
            "original migration operation is uncertain; no retry was dispatched and effects are not classified");
        let probe = host.probe("read");
        if status["phase"] == phase && probe["processed"][operation_id]["result"].is_object() {
            println!("I3 fixture stage=wait_complete expected={phase} utc_ms={} elapsed_ms={} pump_ticks={pump_ticks} skipped_ticks={skipped_ticks}", ipc::unix_time_ms().unwrap(), started.elapsed().as_millis());
            return status;
        }
        if probe["processed"][operation_id]["error"].is_string() {
            panic!("actual migration task failed: {}", probe["processed"][operation_id]);
        }
    }
}
