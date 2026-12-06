use super::*;
use std::time::{Duration, Instant};
use yichen_server::*;
use yichen_local_files::RootBinding;
use yichen_contracts::LocalFileEntryView;
use yichen_file_native::ConnectedRoot;
#[path = "worker_fixture_directory_mutations.rs"]
mod directory_mutation_ready;
#[path = "owned_drive_source.rs"]
mod owned_drive_source;
pub struct Fixture {
    pub root: PathBuf,
    pub files: PathBuf,
    pub postgres: PostgresProcessManager,
    pub file_db: DatabaseTarget,
    pub a1_db: DatabaseTarget,
    pub authorization: Arc<authorization::RealAuthorization>,
    directory_permission_started: Option<Instant>,
    _directory_permission_lock: Option<OwnedFixtureLock>,
}

const DIRECTORY_PERMISSION_GATE: &str = "directory_model_real_a1_sparse_list_parent_inheritance_and_original_receipts";
const DIRECTORY_PERMISSION_MARKER: &str = "directory-permission-owned-bootstrap.json";
// The existing initializer validates this exact runtime and cluster version.
const DIRECTORY_PERMISSION_RUNTIME_VERSION: &str = "postgres (PostgreSQL) 17.10";
const DIRECTORY_PERMISSION_CLUSTER_MAJOR: &str = "17";
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnedDirectoryBootstrap {
    version: u8,
    gate: String,
    nonce: String,
    root: PathBuf,
    runtime_root: PathBuf,
    runtime_version: String,
    cluster_major: String,
    phase: String,
    initialization_elapsed_ms: u64,
    initialization_log: PathBuf,
    original_test_pid: u32,
    original_initdb_pid: Option<u32>,
    original_processes_exited: bool,
    initialization_failure: Option<String>,
}
struct OwnedFixtureLock {
    path: PathBuf,
    file: Option<fs::File>,
}
impl Drop for OwnedFixtureLock {
    fn drop(&mut self) {
        self.file.take();
        if let Err(error) = fs::remove_file(&self.path) { eprintln!("owned directory fixture lock cleanup failed: {error}"); }
    }
}
fn lock_owned_fixture(root: &std::path::Path) -> OwnedFixtureLock {
    let path = root.join("directory-permission-running.lock");
    let file = fs::OpenOptions::new().write(true).create_new(true).open(&path)
        .expect("the exact owned fixture cannot run twice concurrently");
    OwnedFixtureLock { path, file: Some(file) }
}
fn permission_phase(started: Instant, name: &str) {
    println!("directory model phase {name}: {} ms", started.elapsed().as_millis());
    assert!(started.elapsed() < Duration::from_secs(120), "120s business diagnostic boundary reached after {name}");
}
fn claim_directory_permission_ready(base: &std::path::Path, runtime: &std::path::Path) -> (PathBuf, OwnedFixtureLock) {
    let requested = PathBuf::from(std::env::var_os("YICHEN_DIRECTORY_PERMISSION_READY_ROOT")
        .expect("business gate requires this run's exact supervised owned Ready root; it never dispatches fresh initdb"));
    let root = requested.canonicalize().unwrap();
    assert_eq!(root.parent(), Some(base), "only a direct child of the approved directory gate root");
    let name = root.file_name().unwrap().to_str().unwrap();
    let nonce = name.strip_prefix("domain-").unwrap();
    assert!(nonce.len() == 32 && nonce.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    let lock = lock_owned_fixture(&root);
    let mut marker: OwnedDirectoryBootstrap = serde_json::from_slice(&fs::read(root.join(DIRECTORY_PERMISSION_MARKER)).unwrap()).unwrap();
    assert_eq!(marker.version, 1); assert_eq!(marker.gate, DIRECTORY_PERMISSION_GATE); assert_eq!(marker.nonce, nonce);
    assert_eq!(marker.root.canonicalize().unwrap(), root);
    assert_eq!(marker.runtime_root.canonicalize().unwrap(), runtime);
    assert_eq!(marker.runtime_version, DIRECTORY_PERMISSION_RUNTIME_VERSION);
    assert_eq!(marker.cluster_major, DIRECTORY_PERMISSION_CLUSTER_MAJOR);
    assert_eq!(marker.phase, "initialized_business_not_started", "late/failed/consumed setup cannot automatically start business");
    assert!(marker.initialization_failure.is_none());
    assert!(marker.original_test_pid > 0 && marker.original_test_pid != std::process::id());
    assert!(marker.original_initdb_pid.is_some_and(|pid| pid > 0 && pid != marker.original_test_pid));
    assert!(marker.original_processes_exited, "T4 must seal actual original test/initdb exit from its PID/raw supervision");
    assert!(marker.initialization_log.is_file());
    assert!(!root.join("cluster/postmaster.pid").exists(), "no running or unknown old PG instance");
    assert!(!root.join("files").exists(), "business has not touched this fixture");
    let initializer = PostgresClusterInitializer::new(runtime, root.join("cluster")).unwrap();
    assert_eq!(initializer.inspect(), yichen_postgres_runtime::ClusterState::Ready);
    marker.phase = "business_started".into();
    fs::write(root.join(DIRECTORY_PERMISSION_MARKER), serde_json::to_vec_pretty(&marker).unwrap()).unwrap();
    println!("Owned Ready business claim: {}; original setup {} ms, raw {}", root.display(),
        marker.initialization_elapsed_ms, marker.initialization_log.display());
    (root, lock)
}
impl Fixture {
    pub fn prepare_directory_move() {
        directory_mutation_ready::prepare(directory_mutation_ready::gate("directory-move-20261010").unwrap());
    }
    pub fn prepare_directory_move_scope() {
        directory_mutation_ready::prepare(directory_mutation_ready::gate("directory-move-scope-20261015").unwrap());
    }
    pub fn prepare_authorization_order() {
        directory_mutation_ready::prepare(directory_mutation_ready::gate("authorization-order-20261015").unwrap());
    }
    pub fn prepare_display_navigation() {
        directory_mutation_ready::prepare(directory_mutation_ready::gate("display-navigation-20261016").unwrap());
    }
    pub fn prepare_directory_move_dual() {
        directory_mutation_ready::prepare(directory_mutation_ready::gate("directory-move-dual-20261015").unwrap());
    }
    pub fn prepare_directory_recycle() {
        directory_mutation_ready::prepare(directory_mutation_ready::gate("directory-recycle-20261010").unwrap());
    }
    pub fn prepare_directory_remote_delete() {
        directory_mutation_ready::prepare(directory_mutation_ready::gate("directory-remote-delete-20261010").unwrap());
    }
    pub fn prepare_request_admission() {
        directory_mutation_ready::prepare(directory_mutation_ready::gate("request-admission-20261010").unwrap());
    }
    pub fn prepare_directory_purge() {
        directory_mutation_ready::prepare(directory_mutation_ready::gate("directory-purge-20261011").unwrap());
    }
    /// Preparation is a separately supervised owned resource phase. The
    /// initializer itself has no interruptible deadline; 120s is diagnosis and
    /// blocks the next business gate, never automatic permission to kill/retry.
    pub fn prepare_directory_permission() {
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
        let base = workspace.join(".validation/directory-permission-20261008");
        fs::create_dir_all(&base).unwrap();
        let base = base.canonicalize().unwrap();
        let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime")).canonicalize().unwrap();
        assert!(runtime.join("bin/initdb.exe").is_file() && runtime.join("bin/postgres.exe").is_file());
        let raw = PathBuf::from(std::env::var_os("YICHEN_DIRECTORY_PERMISSION_SETUP_LOG").expect("T4's original live raw log")).canonicalize().unwrap();
        assert!(raw.is_file() && raw.starts_with(workspace.join(".validation").canonicalize().unwrap()));
        let nonce = unique();
        let root = base.join(format!("domain-{nonce}"));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        assert_eq!(root.parent(), Some(base.as_path()));
        let _lock = lock_owned_fixture(&root);
        let mut marker = OwnedDirectoryBootstrap { version: 1, gate: DIRECTORY_PERMISSION_GATE.into(), nonce,
            root: root.clone(), runtime_root: runtime.clone(), phase: "bootstrap_running".into(),
            runtime_version: DIRECTORY_PERMISSION_RUNTIME_VERSION.into(), cluster_major: DIRECTORY_PERMISSION_CLUSTER_MAJOR.into(),
            initialization_elapsed_ms: 0, initialization_log: raw, original_test_pid: std::process::id(),
            original_initdb_pid: None, original_processes_exited: false, initialization_failure: None };
        fs::write(root.join(DIRECTORY_PERMISSION_MARKER), serde_json::to_vec_pretty(&marker).unwrap()).unwrap();
        println!("F4 owned bootstrap: pid={} root={} runtime={} raw={}; diagnose at 45s / 120s, no business or PG start",
            marker.original_test_pid, root.display(), runtime.display(), marker.initialization_log.display());
        let started = Instant::now();
        let initializer = PostgresClusterInitializer::new(&runtime, root.join("cluster")).unwrap();
        assert_eq!(initializer.inspect(), yichen_postgres_runtime::ClusterState::Missing);
        let initialized = initializer.initialize(&BootstrapCredential::from_secret("9".repeat(64)).unwrap());
        marker.initialization_elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap();
        let within_diagnostic = started.elapsed() < Duration::from_secs(120);
        marker.phase = match &initialized {
            Ok(yichen_postgres_runtime::ClusterInitOutcome::Created) if within_diagnostic => "initialized_business_not_started",
            Ok(yichen_postgres_runtime::ClusterInitOutcome::Created) => "initialized_over_diagnostic_business_blocked",
            _ => "bootstrap_failed",
        }.into();
        if let Err(error) = &initialized { marker.initialization_failure = Some(error.to_string()); }
        fs::write(root.join(DIRECTORY_PERMISSION_MARKER), serde_json::to_vec_pretty(&marker).unwrap()).unwrap();
        println!("F4 bootstrap natural return: phase={} elapsed={}ms root={}; T4 must confirm exact initdb/test PID exit before seal",
            marker.phase, marker.initialization_elapsed_ms, root.display());
        assert_eq!(initialized.unwrap(), yichen_postgres_runtime::ClusterInitOutcome::Created);
        assert_eq!(initializer.inspect(), yichen_postgres_runtime::ClusterState::Ready);
        assert!(within_diagnostic, "setup crossed 120s diagnosis; Ready retained but business is blocked, no second initdb");
    }
    pub fn new() -> Self {
        Self::under("file-worker-b-20261007")
    }
    pub fn for_directory_publication() -> Self {
        Self::under("directory-publication-20261008")
    }
    pub fn for_directory_permission() -> Self {
        Self::under("directory-permission-20261008")
    }
    pub fn for_root_publication() -> Self {
        Self::under("root-publication-20261008")
    }
    pub fn for_overwrite() -> Self {
        Self::under("file-overwrite-20261008")
    }
    pub fn for_download_preparation() -> Self {
        Self::under("download-preparation-20261008")
    }
    pub fn for_source_preparation() -> Self {
        Self::under("source-preparation-20261008")
    }
    pub fn for_receiver_lifecycle() -> Self {
        Self::under("receiver-lifecycle-20261008")
    }
    pub fn for_selected_destination() -> Self {
        Self::under("selected-destination-20261008")
    }
    pub fn for_sharing_views() -> Self {
        Self::under("sharing-views-20261008")
    }
    pub fn for_directory_rename() -> Self {
        Self::under("directory-rename-20261008")
    }
    pub fn for_directory_move() -> Self {
        Self::under("directory-move-20261010")
    }
    pub fn for_directory_move_scope() -> Self {
        Self::under("directory-move-scope-20261015")
    }
    pub fn for_directory_recycle() -> Self {
        Self::under("directory-recycle-20261010")
    }
    pub fn for_directory_remote_delete() -> Self {
        Self::under("directory-remote-delete-20261010")
    }
    pub fn for_request_admission() -> Self {
        Self::under("request-admission-20261010")
    }
    pub fn for_directory_purge() -> Self {
        Self::under("directory-purge-20261011")
    }
    pub fn for_download_receiver() -> Self { Self::under("download-receiver-20261013") }
    pub fn for_display_browse() -> Self { Self::under("display-browse-20261013") }
    pub fn for_display_browse_readonly_i() -> Self { Self::under_source("display-browse-20261013", true) }
    pub fn for_authorization_order_readonly_i() -> Self { Self::under_source("authorization-order-20261015", true) }
    pub fn for_display_navigation_readonly_i() -> Self { Self::under_source("display-navigation-20261016", true) }
    pub fn for_directory_move_dual() -> Self { Self::under("directory-move-dual-20261015") }
    fn under(name: &str) -> Self {
        Self::under_source(name, false)
    }
    fn under_source(name: &str, readonly_i_browse: bool) -> Self {
        assert!(!readonly_i_browse || matches!(name, "display-browse-20261013" | "authorization-order-20261015" | "display-navigation-20261016"));
        assert!(matches!(
            name,
            "file-worker-b-20261007"
                | "directory-publication-20261008"
                | "directory-permission-20261008"
                | "root-publication-20261008"
                | "file-overwrite-20261008"
                | "download-preparation-20261008"
                | "source-preparation-20261008"
                | "receiver-lifecycle-20261008"
                | "selected-destination-20261008"
                | "sharing-views-20261008"
                | "directory-rename-20261008"
                | "directory-move-20261010"
                | "directory-move-scope-20261015"
                | "authorization-order-20261015"
                | "display-navigation-20261016"
                | "directory-move-dual-20261015"
                | "directory-recycle-20261010"
                | "directory-remote-delete-20261010"
                | "request-admission-20261010"
                | "directory-purge-20261011"
                | "download-receiver-20261013"
                | "display-browse-20261013"
        ));
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap();
        if readonly_i_browse {
            let approved_workspace = PathBuf::from(std::env::var_os("YICHEN_APPROVED_TEST_WORKSPACE")
                .expect("explicit approved physical workspace"));
            assert_eq!(workspace, approved_workspace.canonicalize().unwrap());
        }
        let approved = workspace.join(".validation").join(name);
        fs::create_dir_all(&approved).unwrap();
        let approved = approved.canonicalize().unwrap();
        let mutation_gate = directory_mutation_ready::gate(name);
        let permission_runtime = (name == "directory-permission-20261008" || mutation_gate.is_some()).then(||
            PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime")).canonicalize().unwrap());
        let (root, directory_permission_lock) = if let Some(runtime) = &permission_runtime {
            let (root, lock) = if let Some(gate) = mutation_gate {
                directory_mutation_ready::claim(&approved, runtime, gate)
            } else {
                claim_directory_permission_ready(&approved, runtime)
            };
            (root, Some(lock))
        } else {
            let root = approved.join(format!("domain-{}", unique()));
            fs::create_dir(&root).unwrap();
            (root.canonicalize().unwrap(), None)
        };
        let directory_permission_started = permission_runtime.as_ref().map(|_| Instant::now());
        assert_eq!(
            root.parent(),
            Some(approved.as_path())
        );
        if name == "directory-move-scope-20261015" {
            println!("F1 A1-only isolated fixture retained (no file-worker or volume claim): {}", root.display());
        } else if name == "display-navigation-20261016" {
            println!("B1 real A1/normal-worker display fixture retained: {}", root.display());
        } else {
            println!("F3 real A1/native-worker isolated fixture retained: {}", root.display());
        }
        let owned_drive = matches!(name, "directory-move-20261010" | "directory-recycle-20261010" | "directory-purge-20261011"
            | "download-receiver-20261013" | "display-browse-20261013");
        let files = if readonly_i_browse && matches!(name, "authorization-order-20261015" | "display-navigation-20261016") {
            let files = root.join("files");
            fs::create_dir(&files).expect("fresh directory-only physical I: authorization fixture");
            assert_eq!(files.canonicalize().unwrap().parent(), Some(root.as_path()));
            files
        } else if readonly_i_browse {
            let owned = workspace.join(".validation/r5-20261013/owned-drive");
            let anchor = yichen_file_native::NativeDirectory::open_trusted(&owned)
                .expect("existing approved I: owned directory, every component no-reparse");
            let snapshot = anchor.snapshot().unwrap();
            assert!(snapshot.directory && snapshot.creation_time > 0 && snapshot.identity.id128_parts().is_some());
            let files = owned.join(format!("{name}-{}", root.file_name().unwrap().to_string_lossy()));
            fs::create_dir(&files).expect("fresh nonce below approved physical I: owned directory only");
            assert_eq!(files.canonicalize().unwrap().parent(), Some(owned.canonicalize().unwrap().as_path()));
            drop(anchor);
            files
        } else if owned_drive {
            let nonce = root.file_name().unwrap().to_string_lossy();
            owned_drive_source::create_files(&workspace, &format!("{name}-{nonce}"))
        } else {
            let files = root.join("files"); fs::create_dir(&files).unwrap(); files
        };
        let mut business_source = serde_json::json!({
            "files": files, "source_entry": "discover_root_views -> enter_discovered_root",
            "owned_drive_required": owned_drive
        });
        if readonly_i_browse {
            business_source["owned_drive_required"] = serde_json::json!(false);
            business_source["readonly_physical_i_browse"] = serde_json::json!(true);
            business_source["private_control_requested"] = serde_json::json!(false);
            business_source["source_entry"] = serde_json::json!("discover_roots_in_browse_view -> enter_choice_in_browse_view -> list/qualify/navigate exact owned route");
        }
        if name == "display-navigation-20261016" {
            business_source["source_entry"] = serde_json::json!("discover_roots_in_browse_view -> enter_choice_in_browse_view -> list/navigate_display_directory exact owned route");
        }
        fs::write(root.join("business-source.json"), serde_json::to_vec_pretty(&business_source).unwrap()).unwrap();
        yichen_file_native::NativeDirectory::open_trusted(&files)
            .expect("strict owned file fixture before starting PG");
        let small_fixture = matches!(
            name,
            "root-publication-20261008"
                | "directory-permission-20261008"
                | "file-overwrite-20261008"
                | "download-preparation-20261008"
                | "source-preparation-20261008"
                | "receiver-lifecycle-20261008"
                | "selected-destination-20261008"
                | "sharing-views-20261008"
                | "directory-rename-20261008"
                | "directory-move-20261010"
                | "directory-move-scope-20261015"
                | "authorization-order-20261015"
                | "display-navigation-20261016"
                | "directory-move-dual-20261015"
                | "directory-recycle-20261010"
                | "directory-remote-delete-20261010"
                | "request-admission-20261010"
                | "download-receiver-20261013"
                | "display-browse-20261013"
        );
        let layout = if matches!(name, "authorization-order-20261015" | "display-navigation-20261016") {
            [("small", 0, 1), ("large", 0, 1)]
        } else if name == "directory-purge-20261011" {
            // The purge gate owns its exact 257-directory inventory; the
            // unrelated performance seed must not enter that manifest.
            [("small", 1, 1), ("large", 0, 0)]
        } else if small_fixture {
            [("small", 1, 1), ("large", 1, 1)]
        } else {
            [("small", 24, 8), ("large", 512, 32)]
        };
        for (name, count, dirs) in layout {
            let path = files.join(name);
            fs::create_dir(&path).unwrap();
            for i in 0..count {
                fs::write(path.join(format!("file-{i:04}.bin")), [b's'; 32]).unwrap();
            }
            for i in 0..dirs {
                fs::create_dir(path.join(format!("child-{i:04}"))).unwrap();
            }
        }
        let deep = files.join("deep");
        fs::create_dir(&deep).unwrap();
        if !matches!(name, "authorization-order-20261015" | "display-navigation-20261016") {
            fs::write(deep.join("marker.bin"), b"synthetic").unwrap();
        }
        let mut level = deep;
        for _ in 0..if small_fixture { 0 } else { 15 } {
            level = level.join("unclicked");
            fs::create_dir(&level).unwrap();
        }
        if !matches!(name, "authorization-order-20261015" | "display-navigation-20261016") {
            let body: Vec<_> = (0..if small_fixture { 8 } else { 4 * 1024 * 1024 })
                .map(|i| ((i * 13 + i / 7) % 251) as u8)
                .collect();
            fs::write(files.join("body.bin"), body).unwrap();
        }
        let runtime = permission_runtime.unwrap_or_else(||
            PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime")));
        let cluster = root.join("cluster");
        let credential = BootstrapCredential::from_secret("9".repeat(64)).unwrap();
        let initializer = PostgresClusterInitializer::new(&runtime, &cluster).unwrap();
        if directory_permission_started.is_some() { assert_eq!(initializer.inspect(), yichen_postgres_runtime::ClusterState::Ready); }
        let initialized = initializer.initialize(&credential).unwrap();
        if let Some(started) = directory_permission_started {
            assert_eq!(initialized, yichen_postgres_runtime::ClusterInitOutcome::AlreadyReady, "business must never dispatch initdb");
            permission_phase(started, "already-ready");
        }
        let mut postgres = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
        postgres.start().unwrap();
        let setup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Some(started) = directory_permission_started { permission_phase(started, "postgres-started"); }
            let catalog = postgres.database_catalog().unwrap();
            let file_key = WorkspaceDatabaseKey::new(unique()).unwrap();
            let a1_key = WorkspaceDatabaseKey::new(unique()).unwrap();
            catalog.ensure_workspace_database(&file_key).unwrap();
            catalog.ensure_workspace_database(&a1_key).unwrap();
            let file_db = DatabaseTarget::workspace(&file_key);
            let a1_db = DatabaseTarget::workspace(&a1_key);
            catalog
                .apply_migrations(&file_db, &local_files_migration_set().unwrap())
                .unwrap();
            catalog
                .apply_migrations(
                    &file_db,
                    &yichen_transfer::transfer_migration_set().unwrap(),
                )
                .unwrap();
            catalog
                .apply_migrations(&a1_db, &server_migration_set().unwrap())
                .unwrap();
            let workspace = unique();
            let server = unique();
            let owner_person = "e".repeat(64);
            let device = "1".repeat(32);
            let workspace_store = PostgresServerStore::new(catalog.connect(&a1_db).unwrap());
            workspace_store
                .prepare(
                    &ServerWorkspaceRecord {
                        workspace_id: workspace.clone(),
                        server_id: server.clone(),
                        display_name: "File worker proof".into(),
                        server_public_key: "c".repeat(64),
                        tls_certificate_sha256: "d".repeat(64),
                        license_expires_at_unix_ms: None,
                        state: ServerWorkspaceState::Provisioning,
                        created_at_unix_ms: 1,
                        activated_at_unix_ms: None,
                    },
                    &ServerOwnerRecord {
                        workspace_id: workspace.clone(),
                        person_id: owner_person.clone(),
                        identity_public_key: "f".repeat(64),
                        device_id: device.clone(),
                        device_public_key: "2".repeat(64),
                        bound_at_unix_ms: 1,
                    },
                )
                .unwrap();
            workspace_store.activate(&workspace, 2).unwrap();
            let mut sql = workspace_store.into_client().unwrap();
            let member = unique();
            let person = "3".repeat(64);
            let session = "4".repeat(32);
            sql.execute("INSERT INTO yichen_server.members(member_id,workspace_id,server_id,person_id,display_name,role,status,group_ids_json,policy_generation,created_at_unix_ms,updated_at_unix_ms,primary_role_id) VALUES($1,$2,$3,$4,'Synthetic','member','active','[\"all_members\"]',1,10,10,'member')",&[&member,&workspace,&server,&person]).unwrap();
            sql.execute("INSERT INTO yichen_server.member_devices(workspace_id,member_id,device_id,device_public_key,device_name,device_type,status,added_at_unix_ms,actor_person_id) VALUES($1,$2,$3,$4,'Synthetic','desktop','allowed',10,$5)",&[&workspace,&member,&device,&"6".repeat(64),&person]).unwrap();
            sql.execute("INSERT INTO yichen_server.short_sessions(session_id,workspace_id,server_id,member_id,person_id,device_id,policy_generation,state,created_at_unix_ms,last_seen_at_unix_ms,idle_expires_at_unix_ms,expires_at_unix_ms) VALUES($1,$2,$3,$4,$5,$6,1,'active',10,10,9223372036854775807,9223372036854775807)",&[&session,&workspace,&server,&member,&person,&device]).unwrap();
            let store = Arc::new(PostgresServerAuthorizationStore::new(
                catalog.connect(&a1_db).unwrap(),
                ServerAuthorizationCatalog::new(vec![], vec![]).unwrap(),
            ));
            let owner = TrustedLocalOwnerContext::from_trusted_host(
                workspace.clone(),
                owner_person.clone(),
                device.clone(),
            )
            .unwrap();
            store
                .initialize(&owner, "initialize", "worker.proof", 100)
                .unwrap();
            let actor = ServerAuthorizationActor::LocalOwner(owner.clone());
            store
                .write(
                    &actor,
                    &ServerAuthorizationWriteRequest {
                        operation_id: "join-member".into(),
                        trace_id: "worker.proof".into(),
                        mutation: ServerAuthorizationMutation::JoinMember {
                            member_id: member.clone(),
                            group_id: SERVER_AUTHORIZATION_USER_GROUP.into(),
                            expected_template_revision: 1,
                        },
                    },
                    100,
                )
                .unwrap();
            let existing = store
                .load_member_authorization(&actor, &member, 100)
                .unwrap();
            let plan = store
                .migration_dry_run(
                    &owner,
                    vec![ServerAuthorizationMigrationMapping {
                        member_id: member.clone(),
                        group_id: existing.group_id,
                        snapshot: existing.snapshot,
                    }],
                    100,
                )
                .unwrap();
            store
                .activate_migration(&owner, &plan, "activate", "worker.proof", 100)
                .unwrap();
            let authorization = Arc::new(authorization::RealAuthorization {
                store,
                owner,
                owner_person,
                workspace,
                member,
                device,
                source_live: AtomicBool::new(true),
                captures: AtomicUsize::new(0),
                revoke_after_capture: AtomicBool::new(false),
                manager: Mutex::new(std::sync::Weak::new()),
                grant: Mutex::new(ServerAuthorizationSnapshot::default()),
            });
            if let Some(started) = directory_permission_started { permission_phase(started, "databases-and-authorization-ready"); }
            (file_db, a1_db, authorization)
        }));
        match setup {
            Ok((file_db, a1_db, authorization)) => Self {
                root,
                files,
                postgres,
                file_db,
                a1_db,
                authorization,
                directory_permission_started,
                _directory_permission_lock: directory_permission_lock,
            },
            Err(p) => {
                postgres.stop(StopReason::UserRequest).unwrap();
                std::panic::resume_unwind(p)
            }
        }
    }
    pub fn connect_file(&self) -> postgres::Client {
        self.postgres
            .database_catalog()
            .unwrap()
            .connect(&self.file_db)
            .unwrap()
    }
    pub fn phase(&self, name: &str) {
        if let Some(started) = self.directory_permission_started { permission_phase(started, name); }
    }
    pub fn connect_a1(&self) -> postgres::Client {
        self.postgres
            .database_catalog()
            .unwrap()
            .connect(&self.a1_db)
            .unwrap()
    }
    pub fn store(&self) -> Arc<PostgresLocalFileStore> {
        Arc::new(PostgresLocalFileStore::new(
            self.connect_file(),
            self.connect_file(),
        ))
    }
    pub fn binding(&self) -> LocalFileHostBinding {
        LocalFileHostBinding {
            owner_person_id: self.authorization.owner_person.clone(),
            personal_workspace_id: "personal-fixture".into(),
            shared_server_workspace_id: Some(self.authorization.workspace.clone()),
        }
    }
    pub fn connected(&self) -> ConnectedRoot {
        ConnectedRoot {
            path: self.files.clone(),
            source: self.files.as_os_str().to_owned(),
            label: "Synthetic".into(),
            network: false,
        }
    }
    pub fn enter_legal_files(&self, manager: &LocalFileManager, actor: &TrustedFileActor,
        private_operation: Option<&str>, now: u64) -> (Option<RootBinding>, LocalFileEntryView) {
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
        owned_drive_source::enter_files(manager, actor, &workspace, &self.files, private_operation, now)
    }
    pub fn legal_private_path(&self, root: &RootBinding) -> PathBuf { owned_drive_source::private_path(root) }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.postgres
            .stop(StopReason::UserRequest)
            .expect("only owned synthetic cluster");
    }
}
