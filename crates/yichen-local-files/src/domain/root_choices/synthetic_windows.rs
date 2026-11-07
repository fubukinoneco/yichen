use super::super::*;
use std::{fs, path::Path, time::{Duration, Instant}};
use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager, WorkspaceDatabaseKey};
use yichen_runtime::StopReason;

// This owner-only adapter is not server A1/DPAPI/signature evidence. The only
// replaced part of enter is namespace resolution; strict native open stays real.
struct SyntheticOwner;
impl LocalFileAuthorizationPort for SyntheticOwner {
    fn authorize(&self, actor: &TrustedFileActor, _: &FileAuthorizationTarget, _: ServerFileAction) -> Result<FileAuthorizationStamp, FileError> {
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        Ok(FileAuthorizationStamp { member_revision: 1 })
    }
    fn fenced_effect(&self, actor: &TrustedFileActor, checks: &[(FileAuthorizationTarget, ServerFileAction, FileAuthorizationStamp)],
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        for (target, action, stamp) in checks {
            if self.authorize(actor, target, *action)? != *stamp { return Err(FileError::Denied); }
        }
        effect()
    }
    fn fenced_root_change(&self, actor: &TrustedFileActor, _: bool,
        effect: &mut dyn FnMut() -> Result<LocalFileEffectReceipt, FileError>) -> Result<LocalFileEffectReceipt, FileError> {
        if !actor.is_local_owner() { return Err(FileError::Denied); }
        effect()
    }
}
struct Fixture { root: PathBuf, pg: PostgresProcessManager, target: DatabaseTarget }
impl Fixture {
    fn new(approved: &Path, runtime: &Path) -> Self {
        let key = WorkspaceDatabaseKey::new(crate::token().unwrap()[..32].to_owned()).unwrap();
        let migrations = crate::local_files_migration_set().unwrap();
        fs::create_dir_all(approved).unwrap();
        let root = approved.join(crate::token().unwrap());
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        assert_eq!(root.parent(), Some(approved.canonicalize().unwrap().as_path()));
        yichen_file_native::NativeDirectory::open_trusted(&root).unwrap();
        println!("F06/F07 owned fixture retained: {}", root.display());
        let cluster = root.join("cluster");
        let secret = BootstrapCredential::from_secret("7".repeat(64)).unwrap();
        PostgresClusterInitializer::new(runtime, &cluster).unwrap().initialize(&secret).unwrap();
        let mut pg = PostgresProcessManager::new(runtime, &cluster, secret).unwrap();
        pg.start().unwrap();
        let setup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let catalog = pg.database_catalog().unwrap();
            catalog.ensure_workspace_database(&key).unwrap();
            let target = DatabaseTarget::workspace(&key);
            catalog.apply_migrations(&target, &migrations).unwrap();
            target
        }));
        match setup {
            Ok(target) => Self { root, pg, target },
            Err(error) => { pg.stop(StopReason::UserRequest).unwrap(); std::panic::resume_unwind(error) }
        }
    }
    fn store(&self) -> Arc<PostgresLocalFileStore> {
        let catalog = self.pg.database_catalog().unwrap();
        Arc::new(PostgresLocalFileStore::new(catalog.connect(&self.target).unwrap(), catalog.connect(&self.target).unwrap()))
    }
}
impl Drop for Fixture { fn drop(&mut self) { self.pg.stop(StopReason::UserRequest).unwrap(); } }
fn connected(path: &Path) -> ConnectedRoot {
    ConnectedRoot { path: path.into(), source: path.as_os_str().into(), label: "Synthetic drive resolver, no OS mapping".into(), network: false }
}
fn fields(page: &LocalFileListPage) -> Vec<(String, LocalFileEntryKind, String, Option<u64>, Vec<ServerFileAction>)> {
    page.entries.iter().map(|entry| (entry.display_name.clone(), entry.kind, entry.revision.clone(), entry.byte_length, entry.allowed_actions.clone())).collect()
}
fn counters(counts: &yichen_file_native::NativeReadObservation) -> (u64, u64, u64, u64, u64, u64, u64) {
    (counts.native_open_requests, counts.snapshot_calls, counts.metadata_api_requests, counts.enumeration_api_requests,
        counts.enumeration_buffer_capacity_bytes, counts.observed_directory_records, counts.data_read_requests)
}

#[test]
#[ignore = "normal owned PG/child and synthetic resolver; namespace metadata only, never enter a real drive root or SMB"]
fn logical_choices_and_synthetic_enter_keep_strict_native_pages_and_source_binding() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().canonicalize().unwrap();
    let approved = workspace.join(".validation/this-pc-20261007");
    let runtime = workspace.join("var/vendor/postgresql-17.10-windows-x86_64");
    let worker_exe = PathBuf::from(std::env::var_os("YICHEN_TEST_FILE_WORKER").expect("prepared instrumented worker path required"))
        .canonicalize().unwrap();
    assert!(worker_exe.starts_with(approved.canonicalize().unwrap()), "only the owned instrumented artifact");
    assert!(runtime.join("bin/postgres.exe").is_file());
    let fixture = Fixture::new(&approved, &runtime);
    let a = fixture.root.join("source-a"); let b = fixture.root.join("source-b");
    for path in [&a, &b] {
        fs::create_dir(path).unwrap();
        fs::write(path.join("body.bin"), b"synthetic body, never read by list").unwrap();
        fs::create_dir(path.join("unentered")).unwrap();
        fs::write(path.join("unentered/hidden-body.bin"), b"never enumerated").unwrap();
    }
    let binding = LocalFileHostBinding { owner_person_id: "a".repeat(64), personal_workspace_id: "f06-owned".into(), shared_server_workspace_id: None };
    let actor = TrustedFileActor::LocalOwner { owner_id: binding.owner_person_id.clone(), personal_workspace_id: binding.personal_workspace_id.clone(), device_id: "b".repeat(32) };
    let manager = LocalFileManager::new_with_worker(fixture.store(), Arc::new(SyntheticOwner), binding.clone(), FileWorkerConfig::new(worker_exe)).unwrap();
    let lifecycle = manager.native_lifecycle();
    manager.configure_root(&actor, "seed-source-a", "prior-published", &connected(&a), true, None, false).unwrap();
    let ((roots, native), sql) = crate::observe_local_file_reads(|| yichen_file_worker::observe_worker_reads(|| manager.discover_root_views(&actor, 1000)));
    let roots = roots.unwrap();
    assert!(!roots.is_empty());
    assert_eq!(sql.root_catalog_queries, 0);
    assert_eq!(native.ipc_requests, 1);
    assert_eq!(native.native.logical_drive_index_requests, 1);
    assert_eq!((native.native.drive_type_requests, native.native.network_connection_requests, native.native.drive_mapping_requests, native.native.network_provider_requests), (0, 0, 0, 0));
    assert_eq!(counters(&native.native), (0, 0, 0, 0, 0, 0, 0));
    assert!(roots.iter().all(|root| root.kind == LocalFileRootKind::LogicalDrive && root.security_generation == 0 && root.availability == LocalFileAvailability::Unchecked && root.entry_ref.is_none() && root.supported_actions.is_empty()));
    let drive = yichen_file_native::LogicalDrive::from_path(&a).unwrap();
    let choice = roots.iter().find(|root| root.label == drive.label()).unwrap();
    let parent = manager.enter_discovered_root_resolving(&actor, &choice.root_id, 1001, |requested| {
        assert_eq!(requested, drive); Ok(connected(&a))
    }).unwrap();
    assert_eq!(manager.registry.lock().unwrap().root_choices[&choice.root_id].bound_root_id.as_deref(), Some("prior-published"));
    manager.enter_discovered_root_resolving(&actor, &choice.root_id, 1002, |_| panic!("captured choice never resolves or rebinds again")).unwrap();
    let request = LocalFileListRequest { directory_ref: parent.entry_ref, cursor: None, page_size: 128 };
    let (page, child_counts) = yichen_file_worker::observe_worker_reads(|| manager.list(&actor, &request, 1003));
    let page = page.unwrap();
    assert_eq!(page.entries.len(), 2);
    assert_eq!(child_counts.native.data_read_requests, 0);
    assert_eq!(child_counts.native.enumerated_directories.len(), 1);
    let remote = TrustedFileActor::ServerMember { workspace_id: "not-an-owner".into(), session_id: "session".into(), member_id: "member".into(), device_id: "device".into(), connection_epoch: 1 };
    let (denied, denied_counts) = yichen_file_worker::observe_worker_reads(|| manager.discover_root_views(&remote, 1004));
    assert_eq!(denied, Err(FileError::Denied));
    assert_eq!(denied_counts.ipc_requests, 0);
    let roots = manager.discover_root_views(&actor, 1005).unwrap();
    let choice = roots.iter().find(|root| root.label == drive.label()).unwrap();
    assert_eq!(manager.enter_discovered_root_resolving(&actor, &choice.root_id, 1006, |_| Ok(connected(&b))),
        Err(FileError::Unavailable), "the original same-volume guard is not relaxed for a drive choice");
    let catalog = manager.store.roots().unwrap();
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].root_id, "prior-published");
    assert!(catalog[0].published);
    {
        let registry = manager.registry.lock().unwrap();
        let captured = &registry.root_choices[&choice.root_id];
        assert!(root_choices::same_route(captured.captured_source().unwrap(), &connected(&b)));
        assert!(captured.bound_root_id.is_none(), "refusal cannot fall back to the old authorized source");
    }
    assert_eq!(manager.enter_discovered_root_resolving(&actor, &choice.root_id, 1007,
        |_| panic!("even a refused captured source is not resolved or rebound again")), Err(FileError::Unavailable));
    drop(manager);
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    let deadline = Instant::now() + Duration::from_secs(2);
    let direct = loop {
        match LocalFileManager::new(fixture.store(), Arc::new(SyntheticOwner), binding.clone()) {
            Ok(manager) => break manager,
            Err(FileError::Conflict) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => panic!("baseline after actual exit: {error}"),
        }
    };
    let parent = direct.enter_root(&actor, "prior-published", 1007).unwrap();
    let (baseline, native_counts) = yichen_file_native::observe_native_reads(|| direct.list(&actor, &LocalFileListRequest { directory_ref: parent.entry_ref, cursor: None, page_size: 128 }, 1008));
    assert_eq!(fields(&baseline.unwrap()), fields(&page));
    assert_eq!(counters(&native_counts), counters(&child_counts.native));
    drop(direct);
    fs::write(fixture.root.join("this-pc-results.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "namespace_only_actual_index": true, "default_index_rpc": native.ipc_requests, "default_root_catalog_queries": sql.root_catalog_queries,
        "default_native_counts": counters(&native.native), "default_drive_type_wnet_mapping_provider": [0,0,0,0],
        "synthetic_resolver_not_windows_mapping_or_smb": true, "capture_once_reuses_existing_exact_source": true,
        "new_same_volume_source_refused_without_catalog_or_grant_inheritance": true,
        "refused_capture_stays_fixed_without_fallback": true, "remote_discovery_denied_before_rpc": true,
        "list_entry_count": page.entries.len(), "same_native_counts": counters(&native_counts), "same_page_fields": true,
        "unentered_directories_enumerated": false, "body_reads": 0, "actual_child_exit": lifecycle.actual_exit(),
        "protocol_version": yichen_file_worker::FILE_WORKER_PROTOCOL_VERSION
    })).unwrap()).unwrap();
}
