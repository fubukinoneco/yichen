use super::*;
use std::{collections::BTreeMap, time::Instant};
use yichen_file_native::{NativeDirectory, NativeReadObservation, observe_native_reads};

fn micros(start: Instant) -> u64 {
    start.elapsed().as_micros().try_into().unwrap()
}
fn native_counts(value: &NativeReadObservation) -> serde_json::Value {
    serde_json::json!({
        "opens": value.native_open_requests, "snapshots": value.snapshot_calls,
        "metadata_api_requests": value.metadata_api_requests,
        "enum_api_requests": value.enumeration_api_requests,
        "enum_buffer_capacity_bytes": value.enumeration_buffer_capacity_bytes,
        "observed_records_including_offset_rescan": value.observed_directory_records,
        "data_read_requests": value.data_read_requests,
        "enumerated_entity_count": value.enumerated_directories.len(),
    })
}
fn domain_counts(value: &LocalFileReadObservation) -> serde_json::Value {
    serde_json::json!({
        "root_catalog_queries": value.root_catalog_queries,
        "private_reservation_queries": value.private_reservation_queries,
        "shared_source_queries": value.shared_source_queries,
        "entry_expiry_sweeps": value.entry_expiry_sweeps,
        "entry_expiry_visits": value.entry_expiry_visits,
        "entry_leases_issued": value.entry_leases_issued,
        "cursor_expiry_sweeps": value.cursor_expiry_sweeps,
        "cursor_expiry_visits": value.cursor_expiry_visits,
        "preparation_us": value.preparation_us, "strict_directory_us": value.strict_directory_us,
        "scan_and_child_qualification_us": value.scan_qualification_us,
        "final_qualification_us": value.final_qualification_us, "issue_page_us": value.issue_page_us,
    })
}
fn common(entries: &[LocalFileEntryView]) -> BTreeMap<String, (bool, Option<u64>)> {
    entries.iter().map(|entry| (entry.display_name.clone(),
        (entry.kind == LocalFileEntryKind::Directory, entry.byte_length))).collect()
}
fn assert_current_layer(value: &NativeReadObservation, identity: yichen_file_native::ObjectIdentity) {
    assert_eq!(value.enumerated_directories, vec![identity], "unclicked children must never be enumerated");
    assert_eq!(value.data_read_requests, 0, "list must not read file payloads");
}
fn sample(
    manager: &LocalFileManager, authorization: &Authorization, owner: &TrustedFileActor,
    directory_ref: &str, native: &NativeDirectory, expected: usize, now: u64,
) -> serde_json::Value {
    let identity = native.snapshot().unwrap().identity;
    let start = Instant::now();
    let ((records, more), floor_trace) = observe_native_reads(|| native.diagnostic_display_page(0, 4096).unwrap());
    let floor_us = micros(start);
    assert!(!more);
    assert_eq!(records.len(), expected);
    assert_current_layer(&floor_trace, identity);
    let expected_common: BTreeMap<_, _> = records.iter().map(|record| (
        record.name.to_string_lossy().into_owned(), (record.directory, (!record.directory).then_some(record.length))
    )).collect();

    let start = Instant::now();
    let (qualified, strict_trace) = observe_native_reads(|| records.iter().map(|record| {
        let snapshot = native.metadata(&record.name).unwrap();
        (record.name.to_string_lossy().into_owned(), (snapshot.directory, (!snapshot.directory).then_some(snapshot.length)))
    }).collect::<BTreeMap<_, _>>());
    let strict_child_us = micros(start);
    assert_eq!(qualified, expected_common);
    assert_eq!(strict_trace.enumeration_api_requests, 0);
    assert_eq!(strict_trace.data_read_requests, 0);

    let mut cursor = None;
    let mut entries = Vec::new();
    let mut pages = Vec::new();
    let full_start = Instant::now();
    loop {
        let request = LocalFileListRequest { directory_ref: directory_ref.into(), cursor, page_size: 128 };
        let request_bytes = serde_json::to_vec(&request).unwrap().len();
        let capture_before = authorization.captures.load(Ordering::SeqCst);
        let direct_before = authorization.direct_calls.load(Ordering::SeqCst);
        let start = Instant::now();
        let ((result, domain_trace), native_trace) = observe_native_reads(|| observe_local_file_reads(|| manager.list(owner, &request, now)));
        let backend_us = micros(start);
        let page = result.unwrap();
        assert_eq!(domain_trace.entry_expiry_sweeps, 1, "expire once for the entire successful page");
        assert_eq!(domain_trace.entry_leases_issued, page.entries.len() as u64);
        assert_eq!(domain_trace.cursor_expiry_sweeps, u64::from(page.next_cursor.is_some()));
        assert_current_layer(&native_trace, identity);
        assert_eq!(authorization.captures.load(Ordering::SeqCst) - capture_before, 2);
        assert_eq!(authorization.direct_calls.load(Ordering::SeqCst) - direct_before, 0);
        let start = Instant::now();
        let encoded = serde_json::to_vec(&page).unwrap();
        let serialization_us = micros(start);
        pages.push(serde_json::json!({
            "backend_us": backend_us, "json_encode_us": serialization_us,
            "logical_request_json_bytes": request_bytes, "logical_response_json_bytes": encoded.len(),
            "entries": page.entries.len(), "native": native_counts(&native_trace),
            "domain": domain_counts(&domain_trace), "authorization_snapshot_captures": 2,
        }));
        entries.extend(page.entries);
        cursor = page.next_cursor;
        if cursor.is_none() { break; }
        assert!(pages.len() <= 8, "bounded synthetic fixture pagination");
    }
    let full_us = micros(full_start);
    assert_eq!(entries.len(), expected);
    assert_eq!(common(&entries), expected_common);
    serde_json::json!({
        "native_one_layer_common_fields_us": floor_us, "native": native_counts(&floor_trace),
        "strict_children_additional_us": strict_child_us, "strict_children": native_counts(&strict_trace),
        "first_backend_usable_page_us": pages[0]["backend_us"],
        "full_backend_plus_json_and_test_aggregation_us": full_us, "pages": pages,
    })
}

#[test]
#[ignore = "isolated synthetic NTFS/PG read baseline; no system cache flush, no network roots"]
fn synthetic_read_baseline_current_layer_and_offset_cost() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().canonicalize().unwrap();
    let approved = workspace.join(".validation/local-file-management-20261005");
    fs::create_dir_all(&approved).unwrap();
    let fixture = approved.join(format!("read-performance-{}", unique()));
    fs::create_dir(&fixture).unwrap();
    let fixture = fixture.canonicalize().unwrap();
    assert_eq!(fixture.parent(), Some(approved.canonicalize().unwrap().as_path()));
    println!("F2 read baseline fixture retained: {}", fixture.display());
    let files = fixture.join("files");
    fs::create_dir(&files).unwrap();
    // Fail before database setup when the shell cannot satisfy strict native policy.
    NativeDirectory::open_trusted(&files).expect("strict native synthetic fixture access").continuity_evidence().unwrap();
    for (name, count, dirs) in [("small", 24, 8), ("large", 512, 32)] {
        let folder = files.join(name);
        fs::create_dir(&folder).unwrap();
        for index in 0..count { fs::write(folder.join(format!("file-{index:04}.bin")), [b's'; 32]).unwrap(); }
        for index in 0..dirs { fs::create_dir(folder.join(format!("child-{index:04}"))).unwrap(); }
    }
    let deep = files.join("deep");
    fs::create_dir(&deep).unwrap();
    fs::write(deep.join("marker.bin"), b"synthetic").unwrap();
    let mut level = deep.clone();
    for _ in 0..15 { level = level.join("unclicked"); fs::create_dir(&level).unwrap(); }
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let cluster = fixture.join("cluster");
    let credential = BootstrapCredential::from_secret("9".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster).unwrap().initialize(&credential).unwrap();
    let mut postgres = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    postgres.start().unwrap();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = postgres.database_catalog().unwrap();
        let key = WorkspaceDatabaseKey::new(unique()).unwrap();
        catalog.ensure_workspace_database(&key).unwrap();
        let db = DatabaseTarget::workspace(&key);
        catalog.apply_migrations(&db, &local_files_migration_set().unwrap()).unwrap();
        let authorization = Arc::new(Authorization {
            policy: Mutex::new(Policy { revision: 1, root_anchor: String::new(), session: "old-session".into(),
                shared_enabled: true, parent_list: true, child_visible: true }),
            captures: AtomicUsize::new(0), direct_calls: AtomicUsize::new(0), change_after_capture: AtomicBool::new(false),
        });
        let open_manager = || LocalFileManager::new(
            Arc::new(PostgresLocalFileStore::new(catalog.connect(&db).unwrap(), catalog.connect(&db).unwrap())),
            authorization.clone(), LocalFileHostBinding { owner_person_id: "actual-person".into(),
                personal_workspace_id: "actual-personal-workspace".into(), shared_server_workspace_id: Some("actual-owned-server".into()) },
        ).unwrap();
        let owner = local_actor();
        let manager = open_manager();
        let root = manager.configure_root(&owner, "synthetic-configure", "root", &ConnectedRoot {
            path: files.clone(), source: files.as_os_str().into(), label: "Synthetic".into(), network: false,
        }, true, None, false).unwrap();
        authorization.policy.lock().unwrap().root_anchor = identity_anchor(root.identity);
        drop(manager);
        let start = Instant::now();
        let manager = open_manager();
        let manager_cold_reopen_us = micros(start);
        let mut scenarios = Vec::new();
        let mut tick = 1u64;
        for (name, expected) in [("small", 32), ("large", 544), ("deep", 2)] {
            let native = NativeDirectory::open_trusted(&files.join(name)).unwrap();
            let mut samples = Vec::new();
            for repeat in 0..=20 {
                // Advancing only the synthetic clock expires issued refs, not OS caches.
                let now = tick * 300_001;
                tick += 1;
                let root_view = manager.enter_root(&owner, "root", now).unwrap();
                let folders = manager.list(&owner, &LocalFileListRequest {
                    directory_ref: root_view.entry_ref, cursor: None, page_size: 128,
                }, now).unwrap();
                let directory = folders.entries.iter().find(|entry| entry.display_name == name).unwrap();
                let mut value = sample(&manager, &authorization, &owner, &directory.entry_ref, &native, expected, now);
                value["repeat"] = serde_json::json!(repeat);
                value["state"] = serde_json::json!(if repeat == 0 { "setup-warm_first_scene_read" } else { "warm" });
                samples.push(value);
            }
            let mut first: Vec<_> = samples[1..].iter().map(|value| value["first_backend_usable_page_us"].as_u64().unwrap()).collect();
            let mut full: Vec<_> = samples[1..].iter().map(|value| value["full_backend_plus_json_and_test_aggregation_us"].as_u64().unwrap()).collect();
            first.sort_unstable(); full.sort_unstable();
            scenarios.push(serde_json::json!({ "name": name, "entries": expected, "warm_runs": 20,
                "empirical_first_page_p50_us": first[9], "empirical_first_page_p95_us": first[18],
                "empirical_full_p50_us": full[9], "empirical_full_p95_us": full[18], "samples": samples }));
        }
        let report = serde_json::json!({
            "schema": "f2.synthetic-read-baseline.v1", "manager_cold_reopen_us": manager_cold_reopen_us,
            "synthetic_filesystem_objects_below_files": 595,
            "scope": "local NTFS, held native same-directory common name/type/file-size floor; full backend DTO includes security/ref overhead",
            "limits": "setup-warm not OS-cold; empirical quantiles n=20; no actual IPC/UI, A1 DB, SMB wire bytes, system-cache flush, recursive enumeration or payload read",
            "scenarios": scenarios,
        });
        fs::write(fixture.join("read-baseline.json"), serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        for scene in report["scenarios"].as_array().unwrap() {
            println!("F2_READ {} first p50/p95={} / {} us full p50/p95={} / {} us", scene["name"],
                scene["empirical_first_page_p50_us"], scene["empirical_first_page_p95_us"],
                scene["empirical_full_p50_us"], scene["empirical_full_p95_us"]);
        }
    }));
    postgres.stop(StopReason::UserRequest).expect("stop only owned synthetic read cluster");
    if let Err(payload) = outcome { std::panic::resume_unwind(payload); }
}
