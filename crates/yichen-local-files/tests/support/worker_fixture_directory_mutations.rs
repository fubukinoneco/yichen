use super::*;

pub(super) struct Gate {
    base: &'static str,
    business: &'static str,
    marker: &'static str,
    ready_env: &'static str,
    log_env: &'static str,
}
const MOVE: Gate = Gate { base: "directory-move-20261010",
    business: "owner_directory_moves_over_256_registered_locations_invalidate_old_rules_and_keep_original_receipts",
    marker: "directory-move-owned-bootstrap.json", ready_env: "YICHEN_DIRECTORY_MOVE_READY_ROOT",
    log_env: "YICHEN_DIRECTORY_MOVE_SETUP_LOG" };
const MOVE_SCOPE: Gate = Gate { base: "directory-move-scope-20261015",
    business: "member_directory_move_snapshot_fence_allows_without_reentry_and_rechecks_revocation",
    marker: "directory-move-scope-owned-bootstrap.json", ready_env: "YICHEN_DIRECTORY_MOVE_SCOPE_READY_ROOT",
    log_env: "YICHEN_DIRECTORY_MOVE_SCOPE_SETUP_LOG" };
const AUTHORIZATION_ORDER: Gate = Gate { base: "authorization-order-20261015",
    business: "known_target_list_denials_precede_actual_worker_qualification",
    marker: "authorization-order-owned-bootstrap.json", ready_env: "YICHEN_AUTHORIZATION_ORDER_READY_ROOT",
    log_env: "YICHEN_AUTHORIZATION_ORDER_SETUP_LOG" };
const DISPLAY_NAVIGATION: Gate = Gate { base: "display-navigation-20261016",
    business: "owner_signed_display_navigation_reads_current_entity_and_keeps_strict_qualification",
    marker: "display-navigation-owned-bootstrap.json", ready_env: "YICHEN_DISPLAY_NAVIGATION_READY_ROOT",
    log_env: "YICHEN_DISPLAY_NAVIGATION_SETUP_LOG" };
const MOVE_DUAL: Gate = Gate { base: "directory-move-dual-20261015",
    business: "member_cross_volume_directory_move_denies_registered_child_and_completes_without_reentry",
    marker: "directory-move-dual-owned-bootstrap.json", ready_env: "YICHEN_DIRECTORY_MOVE_DUAL_READY_ROOT",
    log_env: "YICHEN_DIRECTORY_MOVE_DUAL_SETUP_LOG" };
const RECYCLE: Gate = Gate { base: "directory-recycle-20261010",
    business: "owner_directory_recycle_restore_keep_original_entities_rules_and_unknown_receipts",
    marker: "directory-recycle-owned-bootstrap.json", ready_env: "YICHEN_DIRECTORY_RECYCLE_READY_ROOT",
    log_env: "YICHEN_DIRECTORY_RECYCLE_SETUP_LOG" };
const REMOTE_DELETE: Gate = Gate { base: "directory-remote-delete-20261010",
    business: "remote_directory_delete_uses_one_current_scope_fence_and_owner_recycle_provenance",
    marker: "directory-remote-delete-owned-bootstrap.json", ready_env: "YICHEN_DIRECTORY_REMOTE_DELETE_READY_ROOT",
    log_env: "YICHEN_DIRECTORY_REMOTE_DELETE_SETUP_LOG" };
const REQUEST_ADMISSION: Gate = Gate { base: "request-admission-20261010",
    business: "scenarios::owner_request_admission_keeps_original_namespace_receipts_and_later_fifo",
    marker: "request-admission-owned-bootstrap.json", ready_env: "YICHEN_REQUEST_ADMISSION_READY_ROOT",
    log_env: "YICHEN_REQUEST_ADMISSION_SETUP_LOG" };
const PURGE: Gate = Gate { base: "directory-purge-20261011",
    business: "scenarios::owner_directory_purge_bounds_native_steps_preserves_receipts_and_releases_fifo",
    marker: "directory-purge-owned-bootstrap.json", ready_env: "YICHEN_DIRECTORY_PURGE_READY_ROOT",
    log_env: "YICHEN_DIRECTORY_PURGE_SETUP_LOG" };

pub(super) fn gate(name: &str) -> Option<&'static Gate> {
    match name { "directory-move-20261010" => Some(&MOVE), "directory-move-scope-20261015" => Some(&MOVE_SCOPE),
        "authorization-order-20261015" => Some(&AUTHORIZATION_ORDER),
        "display-navigation-20261016" => Some(&DISPLAY_NAVIGATION),
        "directory-move-dual-20261015" => Some(&MOVE_DUAL),
        "directory-recycle-20261010" => Some(&RECYCLE),
        "directory-remote-delete-20261010" => Some(&REMOTE_DELETE),
        "request-admission-20261010" => Some(&REQUEST_ADMISSION),
        "directory-purge-20261011" => Some(&PURGE), _ => None }
}
fn lock(root: &std::path::Path, gate: &Gate) -> OwnedFixtureLock {
    let path = root.join(format!("{}-running.lock", gate.base));
    let file = fs::OpenOptions::new().write(true).create_new(true).open(&path)
        .expect("the exact owned mutation fixture cannot run twice concurrently");
    OwnedFixtureLock { path, file: Some(file) }
}

pub(super) fn prepare(gate: &Gate) {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let base = workspace.join(".validation").join(gate.base);
    fs::create_dir_all(&base).unwrap(); let base = base.canonicalize().unwrap();
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime")).canonicalize().unwrap();
    assert!(runtime.join("bin/initdb.exe").is_file() && runtime.join("bin/postgres.exe").is_file());
    let raw = PathBuf::from(std::env::var_os(gate.log_env).expect("T4's original live mutation setup raw log")).canonicalize().unwrap();
    assert!(raw.is_file() && raw.starts_with(workspace.join(".validation").canonicalize().unwrap()));
    let nonce = unique(); let root = base.join(format!("domain-{nonce}"));
    fs::create_dir(&root).unwrap(); let root = root.canonicalize().unwrap();
    assert_eq!(root.parent(), Some(base.as_path()));
    let _lock = lock(&root, gate);
    let mut marker = OwnedDirectoryBootstrap { version: 1, gate: gate.business.into(), nonce,
        root: root.clone(), runtime_root: runtime.clone(), phase: "bootstrap_running".into(),
        runtime_version: DIRECTORY_PERMISSION_RUNTIME_VERSION.into(), cluster_major: DIRECTORY_PERMISSION_CLUSTER_MAJOR.into(),
        initialization_elapsed_ms: 0, initialization_log: raw, original_test_pid: std::process::id(),
        original_initdb_pid: None, original_processes_exited: false, initialization_failure: None };
    fs::write(root.join(gate.marker), serde_json::to_vec_pretty(&marker).unwrap()).unwrap();
    println!("Owned {} bootstrap: pid={} root={} runtime={} raw={}; diagnose at 45s / 120s, no business or PG start",
        gate.base, marker.original_test_pid, root.display(), runtime.display(), marker.initialization_log.display());
    let started = Instant::now();
    let initializer = PostgresClusterInitializer::new(&runtime, root.join("cluster")).unwrap();
    assert_eq!(initializer.inspect(), yichen_postgres_runtime::ClusterState::Missing);
    let credential = BootstrapCredential::from_secret("9".repeat(64)).unwrap();
    let mut initdb_exit = None;
    let initialized = if matches!(gate.base,
        "directory-move-20261010" | "directory-move-scope-20261015" | "authorization-order-20261015" | "display-navigation-20261016" | "directory-move-dual-20261015"
            | "directory-recycle-20261010" | "directory-purge-20261011") {
        initializer.initialize_with_initdb_observation(&credential, &mut initdb_exit)
    } else {
        initializer.initialize(&credential)
    };
    if let Some(exit) = initdb_exit {
        marker.original_initdb_pid = Some(exit.process_id());
        let receipt = serde_json::json!({ "version": 1, "phase": "initdb_exited",
            "gate": gate.business, "nonce": marker.nonce, "root": marker.root,
            "runtime_root": marker.runtime_root, "initialization_log": marker.initialization_log,
            "original_test_pid": marker.original_test_pid, "original_initdb_pid": exit.process_id(),
            "initdb_exit_code": exit.exit_code(), "initdb_success": exit.successful() });
        let path = marker.initialization_log.with_extension("initdb-exit.json");
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&path)
            .expect("each setup raw log owns exactly one fresh initdb exit receipt");
        use std::io::Write as _;
        file.write_all(&serde_json::to_vec_pretty(&receipt).unwrap()).unwrap();
        file.sync_all().unwrap();
    }
    marker.initialization_elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap();
    let within_diagnostic = started.elapsed() < Duration::from_secs(120);
    marker.phase = match &initialized {
        Ok(yichen_postgres_runtime::ClusterInitOutcome::Created) if within_diagnostic => "initialized_business_not_started",
        Ok(yichen_postgres_runtime::ClusterInitOutcome::Created) => "initialized_over_diagnostic_business_blocked",
        _ => "bootstrap_failed",
    }.into();
    if let Err(error) = &initialized { marker.initialization_failure = Some(error.to_string()); }
    fs::write(root.join(gate.marker), serde_json::to_vec_pretty(&marker).unwrap()).unwrap();
    println!("Owned {} bootstrap natural return: phase={} elapsed={}ms root={}; T4 seals exact original initdb/test PID exit",
        gate.base, marker.phase, marker.initialization_elapsed_ms, root.display());
    assert_eq!(initialized.unwrap(), yichen_postgres_runtime::ClusterInitOutcome::Created);
    assert_eq!(initializer.inspect(), yichen_postgres_runtime::ClusterState::Ready);
    assert!(within_diagnostic, "setup crossed 120s diagnosis; Ready retained, business blocked, no second initdb");
}

pub(super) fn claim(base: &std::path::Path, runtime: &std::path::Path, gate: &Gate) -> (PathBuf, OwnedFixtureLock) {
    let root = PathBuf::from(std::env::var_os(gate.ready_env)
        .expect("business requires this exact supervised owned Ready root, never fresh initdb")).canonicalize().unwrap();
    assert_eq!(root.parent(), Some(base), "only a direct child of this mutation gate's owned base");
    let name = root.file_name().unwrap().to_str().unwrap(); let nonce = name.strip_prefix("domain-").unwrap();
    assert!(nonce.len() == 32 && nonce.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    let held = lock(&root, gate);
    let mut marker: OwnedDirectoryBootstrap = serde_json::from_slice(&fs::read(root.join(gate.marker)).unwrap()).unwrap();
    assert_eq!(marker.version, 1); assert_eq!(marker.gate, gate.business); assert_eq!(marker.nonce, nonce);
    assert_eq!(marker.root.canonicalize().unwrap(), root); assert_eq!(marker.runtime_root.canonicalize().unwrap(), runtime);
    assert_eq!(marker.runtime_version, DIRECTORY_PERMISSION_RUNTIME_VERSION); assert_eq!(marker.cluster_major, DIRECTORY_PERMISSION_CLUSTER_MAJOR);
    assert_eq!(marker.phase, "initialized_business_not_started", "late/failed/consumed setup cannot automatically start business");
    assert!(marker.initialization_failure.is_none());
    assert!(marker.original_test_pid > 0 && marker.original_test_pid != std::process::id());
    assert!(marker.original_initdb_pid.is_some_and(|pid| pid > 0 && pid != marker.original_test_pid));
    assert!(marker.original_processes_exited, "T4 must seal actual original setup/test/initdb exit, not a timeout label");
    assert!(marker.initialization_log.is_file());
    assert!(!root.join("cluster/postmaster.pid").exists() && !root.join("files").exists());
    let initializer = PostgresClusterInitializer::new(runtime, root.join("cluster")).unwrap();
    assert_eq!(initializer.inspect(), yichen_postgres_runtime::ClusterState::Ready);
    marker.phase = "business_started".into();
    fs::write(root.join(gate.marker), serde_json::to_vec_pretty(&marker).unwrap()).unwrap();
    println!("Owned {} Ready business claim: {}; original setup {} ms, raw {}", gate.base, root.display(),
        marker.initialization_elapsed_ms, marker.initialization_log.display());
    (root, held)
}
