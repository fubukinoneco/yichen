use super::*;
use std::{collections::HashMap, fs, sync::mpsc, time::Duration};
use tauri::{App, Wry};
use yichen_contracts::{
    CommandEnvelope, CommandOutcome, IdentityBackupConfirmRequest, IdentityCreateRequest,
    IdentityLoginRequest, IdentityLogoutRequest, LocalFileEffectState, LocalFileListRequest,
    LocalFileMutation, LocalFileMutationRequest, TraceContext,
    LocalFileDirectoryCatalogState, LocalFileDirectoryTargetsRequest, LocalFileDirectoryBindingRequest,
    LocalFileEnterPublishedDirectoryRequest,
    ServerLicenseClaims, SERVER_LICENSE_SCHEMA_VERSION, SERVER_REGISTRATION_PATH,
};
use yichen_file_native::ConnectedRoot;
use yichen_identity::{
    ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreError,
    ProtectedSecretStoreErrorKind, SecretBytes,
};
use yichen_local_files::FileTransferLimits;
use yichen_runtime::{DataDirectory, DataRootLayout};
use yichen_transfer::core::TransferSource;
use yichen_server::{PostgresServerAuthorizationStore, ServerAuthorizationCatalog, ServerInitializationRequest,
    TrustedLocalOwnerContext};

#[test]
fn terminal_cache_contention_and_creation_are_pending_without_starting_anything() {
    let state = DesktopLocalFilesState::new(PathBuf::from("unused"));
    let lock = state.cache.lock().unwrap();
    let started = Instant::now();
    assert_eq!(state.try_terminal(started + Duration::from_millis(50)), Err("local_files.native_exit_pending"));
    assert!(started.elapsed() < Duration::from_millis(50));
    drop(lock);
    state.cache.lock().unwrap().creating.insert("synthetic".into(), CreatingOwner { token: 1, lifecycle: None });
    assert_eq!(state.try_terminal(Instant::now() + Duration::from_millis(50)), Err("local_files.native_exit_pending"));
    state.cache.lock().unwrap().creating.clear();
    assert!(state.try_terminal(Instant::now()).is_ok());
    assert!(state.terminal.load(Ordering::Acquire));
}

#[test]
fn trusted_worker_configuration_uses_only_the_original_windows_program_layout() {
    assert_eq!(trusted_worker_executable(Path::new("relative")), Err(FileError::Unavailable));
    let root = workspace().join(".validation/transfer-host-20261008")
        .join(format!("worker-layout-{}", crate::ipc::random_hex(16).unwrap()));
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("alternate-worker.exe"), []).unwrap();
    assert_eq!(trusted_worker_executable(&root), Err(FileError::Unavailable));

    let executable = root.join("runtime/file-worker/yichen-file-worker.exe");
    fs::create_dir_all(executable.parent().unwrap()).unwrap();
    // Resolver metadata only: this is not a worker build or executable launch.
    fs::write(&executable, []).unwrap();
    let configuration = FileWorkerConfig::production_from_program_root(&root).unwrap();
    assert_eq!(trusted_worker_executable(&root).unwrap(), configuration.executable);
    assert_eq!(configuration.executable, executable.canonicalize().unwrap());
    assert!(configuration.require_production_build);
    assert_eq!(configuration.startup_timeout, Duration::from_secs(5));
    assert_eq!(configuration.read_timeout, Duration::from_secs(15));
}

#[derive(Clone, Default)]
struct OwnedMemorySecrets(Arc<Mutex<HashMap<String, Vec<u8>>>>);
impl ProtectedSecretStore for OwnedMemorySecrets {
    fn store_new(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), ProtectedSecretStoreError> {
        let mut store = self.0.lock().unwrap();
        if store.contains_key(reference.as_str()) { return Err(ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::AlreadyExists)); }
        store.insert(reference.as_str().into(), secret.expose().to_vec());
        Ok(())
    }
    fn load(&self, reference: &ProtectedSecretRef) -> Result<SecretBytes, ProtectedSecretStoreError> {
        let bytes = self.0.lock().unwrap().get(reference.as_str()).cloned()
            .ok_or_else(|| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound))?;
        SecretBytes::from_bytes(bytes).map_err(|_| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret))
    }
    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
        self.0.lock().unwrap().remove(reference.as_str());
        Ok(())
    }
}
fn command<T>(name: &'static str, payload: T) -> CommandEnvelope<T> {
    CommandEnvelope::new(TraceContext::root(crate::ipc::random_hex(16).unwrap(), crate::ipc::random_hex(8).unwrap()).unwrap(),
        crate::ipc::random_hex(16).unwrap(), name, payload).unwrap()
}
fn succeeded<T>(outcome: &CommandOutcome<T>) {
    assert!(matches!(outcome, CommandOutcome::Succeeded { .. }), "owned normal identity operation failed");
}
fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3).unwrap().canonicalize().unwrap()
}
struct AppInputs {
    approved: PathBuf,
    runtime: PathBuf,
    program_root: PathBuf,
}
impl AppInputs {
    fn preflight() -> Self {
        let workspace = workspace();
        // This is the same prepared runtime used by the existing real Host
        // fixture, not a production runtime lookup or an in-process fallback.
        let runtime = workspace.join("var/vendor/postgresql-17.10-windows-x86_64");
        let program_root = workspace.join("target/debug");
        let approved = workspace.join(".validation/file-worker-desktop-20261007");
        let mut missing = Vec::new();
        for relative in ["bin/postgres.exe", "bin/initdb.exe", "bin/pg_ctl.exe", "bin/pg_isready.exe",
            "bin/psql.exe", "bin/createdb.exe", "bin/dropdb.exe", "share/postgres.bki"] {
            let path = runtime.join(relative);
            if !path.is_file() { missing.push(path.display().to_string()); }
        }
        for relative in ["runtime/file-worker/yichen-file-worker.exe", "runtime/file-worker/file-worker-manifest.json"] {
            let path = program_root.join(relative);
            if !path.is_file() { missing.push(path.display().to_string()); }
        }
        if !workspace.join(".validation").is_dir() { missing.push(workspace.join(".validation").display().to_string()); }
        assert!(missing.is_empty(), "F3 App preflight missing prerequisites before identity/App/PG/child start: {}", missing.join(", "));
        assert!(trusted_worker_executable(&program_root).is_ok(), "fixed trusted worker path rejected before App start");
        let manifest: serde_json::Value = serde_json::from_slice(&fs::read(program_root.join("runtime/file-worker/file-worker-manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["runtime_id"], "yichen-file-worker");
        assert_eq!(manifest["build"]["profile"], "debug");
        assert_eq!(manifest["build"]["worker_proof"], false);
        assert_eq!(manifest["build"]["read_diagnostics"], false);
        println!("F3 App preflight ready: PG {}; fixed worker {}; Python not used", runtime.display(), program_root.display());
        Self { approved, runtime: runtime.canonicalize().unwrap(), program_root }
    }
}
struct OwnedApp {
    app: App<Wry>,
    cluster: PathBuf,
    finished: bool,
}
impl OwnedApp {
    fn new(root: &Path, inputs: &AppInputs) -> (Self, AuthenticatedInterconnectScope) {
        let layout = DataRootLayout::initialize(&std::env::current_exe().unwrap(), Some(root)).unwrap();
        let cluster = layout.directory(DataDirectory::Postgres).join("cluster");
        let secrets = OwnedMemorySecrets::default();
        let identity = crate::auth::DesktopIdentityState::new_with_secret_store_for_test(layout.clone(), "c".repeat(64), Box::new(secrets.clone()));
        succeeded(&identity.handle_create(command(crate::auth::IDENTITY_CREATE_COMMAND, IdentityCreateRequest {
            account_name: "f3-owned-file-owner".into(), display_name: "Synthetic F3 owner".into(),
            device_name: "Owned worker App".into(), passphrase: "F3 isolated file worker identity passphrase".into(),
        })).unwrap().outcome);
        succeeded(&identity.handle_confirm_backup(command(crate::auth::IDENTITY_CONFIRM_BACKUP_COMMAND, IdentityBackupConfirmRequest {})).unwrap().outcome);
        let scope = identity.authenticated_interconnect_scope().unwrap().unwrap();
        let app = tauri::Builder::<Wry>::default().any_thread()
            .manage(identity)
            .manage(DesktopPostgresState::new_with_runtime_and_secret_store_for_test(layout, inputs.runtime.clone(), Box::new(secrets)))
            .manage(DesktopLocalFilesState::new(inputs.program_root.clone()))
            .build(tauri::test::mock_context::<Wry, _>(tauri::test::noop_assets())).unwrap();
        assert!(app.webview_windows().is_empty(), "no user's UI or renderer is loaded");
        (Self { app, cluster, finished: false }, scope)
    }
    fn finish(&mut self) {
        self.app.state::<DesktopLocalFilesState>().try_terminal(Instant::now() + Duration::from_secs(5)).unwrap();
        self.app.state::<DesktopPostgresState>().shutdown();
        assert!(!self.cluster.join("postmaster.pid").exists(), "actual native exit precedes stopping only owned PG");
        self.finished = true;
    }
}
impl Drop for OwnedApp {
    fn drop(&mut self) {
        if !self.finished {
            match self.app.state::<DesktopLocalFilesState>().try_terminal(Instant::now() + Duration::from_secs(5)) {
                Ok(()) => self.app.state::<DesktopPostgresState>().shutdown(),
                Err(code) => eprintln!("owned F3 cleanup pending: {code}; PG retained: {}", self.cluster.display()),
            }
        }
    }
}

#[test]
#[ignore = "normal synthetic App/PG/native worker only; business completes before owned shutdown, no fault/stress/SMB"]
fn actual_app_worker_cache_scope_fixed_binary_and_normal_terminal() {
    let inputs = AppInputs::preflight();
    let approved = &inputs.approved;
    fs::create_dir_all(&approved).unwrap();
    let root = approved.join(crate::ipc::random_hex(16).unwrap());
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    assert_eq!(root.parent(), Some(approved.canonicalize().unwrap().as_path()));
    println!("F3 actual App retained owned fixture: {}", root.display());
    let (mut owned, scope) = OwnedApp::new(&root.join("data"), &inputs);
    let missing = DesktopLocalFilesState::new(root.join("absent-program"));
    assert!(matches!(missing.for_scope(owned.app.handle(), &scope), Err(FileError::Unavailable)));
    assert!(missing.cache.lock().unwrap().creating.is_empty());
    assert!(!owned.cluster.join("postmaster.pid").exists(), "missing fixed bin never starts PG or falls back");
    let fixture_only = DesktopLocalFilesState::fixture_inprocess(&scope, &root).unwrap();
    let mut altered = scope.clone();
    altered.epoch.push_str(".old");
    assert_eq!(fixture_only.validate(owned.app.handle(), &altered), Err(FileError::Denied));
    assert!(DesktopLocalFilesState::fixture_inprocess(&scope, &workspace()).is_err());
    drop(fixture_only);
    owned.app.state::<DesktopPostgresState>().activate_workspace(scope.profile.workspace_database_key()).unwrap();

    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::sync_channel(1);
    let receiver = Mutex::new(Some(release_rx));
    *owned.app.state::<DesktopLocalFilesState>().creation_hook.lock().unwrap() = Some(Arc::new(move || {
        if let Some(receiver) = receiver.lock().unwrap().take() {
            ready_tx.send(()).unwrap();
            receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        }
    }));
    let app = owned.app.handle().clone();
    let captured_scope = scope.clone();
    let first = std::thread::spawn(move || app.state::<DesktopLocalFilesState>().for_scope(&app, &captured_scope));
    ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let started = Instant::now();
    assert!(matches!(owned.app.state::<DesktopLocalFilesState>().for_scope(owned.app.handle(), &scope), Err(FileError::Conflict)));
    let duplicate_us = started.elapsed().as_micros();
    assert!(duplicate_us < 100_000, "creating qualification does not wait for PG/native startup");
    {
        let state = owned.app.state::<DesktopLocalFilesState>();
        let cache = state.cache.try_lock().expect("control/cache state remains available outside startup");
        assert_eq!(cache.creating.len(), 1);
        assert!(cache.owners.is_empty());
    }
    let published = Instant::now();
    release_tx.send(()).unwrap();
    let domain = first.join().unwrap().unwrap();
    let owner_publish_us = published.elapsed().as_micros();
    *owned.app.state::<DesktopLocalFilesState>().creation_hook.lock().unwrap() = None;
    let again = owned.app.state::<DesktopLocalFilesState>().for_scope(owned.app.handle(), &scope).unwrap();
    assert!(Arc::ptr_eq(&domain.manager, &again.manager), "same scope has one domain/native owner");
    drop(again);
    let initial = domain.manager.native_worker_snapshot().unwrap();
    assert!(initial.process.operating_system_pid.is_some());
    let lifecycle = domain.manager.native_lifecycle();
    let drive_choices = domain.manager.discover_root_views(&domain.actor, 500).unwrap();
    assert!(!drive_choices.is_empty());
    assert!(drive_choices.iter().all(|choice| choice.kind == yichen_contracts::LocalFileRootKind::LogicalDrive
        && choice.security_generation == 0 && choice.entry_ref.is_none() && choice.supported_actions.is_empty()));
    let files = root.join("files");
    fs::create_dir(&files).unwrap();
    let body: Vec<u8> = (0..32768).map(|i| (i % 251) as u8).collect();
    fs::write(files.join("body.bin"), &body).unwrap();
    let connected = ConnectedRoot { path: files.clone(), source: files.as_os_str().to_owned(), label: "Owned synthetic files".into(), network: false };
    domain.manager.configure_root(&domain.actor, "f3-app-configure", "f3-owned-root", &connected, false, None, false).unwrap();
    let parent = domain.manager.enter_root(&domain.actor, "f3-owned-root", 1000).unwrap();
    let list = LocalFileListRequest { directory_ref: parent.entry_ref.clone(), cursor: None, page_size: 128 };
    let view = domain.manager.open_read_view().unwrap();
    let page = domain.manager.list_in_view(&domain.actor, &list, 1001, &view).unwrap();
    assert_eq!(page.entries.len(), 1);
    let entry = &page.entries[0];
    let mut source = domain.manager.transfer_source(&domain.actor, &entry.entry_ref, &entry.revision, FileTransferLimits::default(), 1002).unwrap();
    view.close();
    assert!(view.is_closed());
    assert_eq!(domain.manager.native_worker_snapshot().unwrap().generation, initial.generation,
        "closing a read projection does not stop its module or held transfer source");
    let object = source.describe().unwrap().object;
    assert_eq!(source.read_chunk(&object, 0, 32768).unwrap(), body);
    drop(source);
    let receipt = domain.manager.mutate(&domain.actor, &LocalFileMutationRequest {
        operation_id: "f3-app-normal-create".into(), mutation: LocalFileMutation::CreateFile { parent_ref: parent.entry_ref.clone(), name: "normal.bin".into() },
    }, 1003).unwrap();
    assert_eq!(receipt.state, LocalFileEffectState::Applied);
    assert!(files.join("normal.bin").is_file());

    let identity = owned.app.state::<crate::auth::DesktopIdentityState>();
    succeeded(&identity.handle_logout(command(crate::auth::IDENTITY_LOGOUT_COMMAND, IdentityLogoutRequest {})).unwrap().outcome);
    assert!(domain.validate_current_scope().is_err());
    succeeded(&identity.handle_login(command(crate::auth::IDENTITY_LOGIN_COMMAND, IdentityLoginRequest {
        account_name: "f3-owned-file-owner".into(), passphrase: "F3 isolated file worker identity passphrase".into(),
    })).unwrap().outcome);
    let current = identity.authenticated_interconnect_scope().unwrap().unwrap();
    drop(identity);
    assert_ne!(current.epoch, scope.epoch);
    assert!(matches!(owned.app.state::<DesktopLocalFilesState>().for_scope(owned.app.handle(), &current), Err(FileError::Conflict)),
        "old captured manager/child cannot be replaced at a new epoch");
    assert!(domain.manager.list(&domain.actor, &list, 1004).is_err(), "old refs cannot turn a new login into old authority");
    drop(domain);
    assert!(lifecycle.wait_until_terminal(Instant::now() + Duration::from_secs(5)));
    // No new authority is published until the old kernel lease has actually
    // been released by its existing supervisor/store, not just a client Drop.
    let deadline = Instant::now() + Duration::from_secs(2);
    let renewed = loop {
        match owned.app.state::<DesktopLocalFilesState>().for_scope(owned.app.handle(), &current) {
            Ok(domain) => break domain,
            Err(FileError::Conflict) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => panic!("renewed owner failed: {error}"),
        }
    };
    let renewed_snapshot = renewed.manager.native_worker_snapshot().unwrap();
    assert_ne!(initial.generation, renewed_snapshot.generation);
    let renewed_lifecycle = renewed.manager.native_lifecycle();
    let renewed_parent = renewed.manager.enter_root(&renewed.actor, "f3-owned-root", 1005).unwrap();
    let current_page = renewed.manager.list(&renewed.actor, &LocalFileListRequest { directory_ref: renewed_parent.entry_ref, cursor: None, page_size: 128 }, 1006).unwrap();
    assert_eq!(current_page.entries.len(), 2);
    drop(renewed);
    owned.finish();
    assert!(renewed_lifecycle.actual_exit());
    assert!(matches!(owned.app.state::<DesktopLocalFilesState>().for_scope(owned.app.handle(), &current), Err(FileError::Unavailable)));
    fs::write(root.join("app-worker-results.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "actual_wry_app_no_windows": true, "owned_memory_secrets": true, "production_worker_handshake": true,
        "logical_drive_choices_without_entering_any_real_drive": true,
        "duplicate_creating_us": duplicate_us, "owner_publish_after_ready_pg_us": owner_publish_us,
        "read_view_close_keeps_module_and_held_source": true, "old_generation": initial.generation,
        "new_generation": renewed_snapshot.generation, "read_bytes": body.len(), "normal_create_receipt": receipt,
        "actual_exit_before_owned_pg_stop": true, "pg_pidfile_after_stop": false,
        "fault_injection": false, "desktop_ui_smb_release": "not_verified"
    })).unwrap()).unwrap();
}

#[test]
#[ignore = "one owned App/PG and normal production worker; four owner commands only, no listener/UI/SMB/fault injection"]
fn actual_app_child_publication_complete_catalog_and_owner_ack_commands() {
    // The historical publication filter name is retained, but this source now
    // proves mapped/loc registration; its old pass does not certify this model.
    let inputs = AppInputs::preflight();
    let request = ServerInitializationRequest { display_name: "Owned F16 directory publication".into(),
        candidate_addresses: vec!["https://127.0.0.1:49461".into()], created_at_unix_ms: crate::ipc::unix_time_ms().unwrap(),
        license_expires_at_unix_ms: None };
    // The initialization service uses this public claims validator before IO.
    ServerLicenseClaims { schema_version: SERVER_LICENSE_SCHEMA_VERSION, server_id: "1".repeat(32), workspace_id: "2".repeat(32),
        display_name: request.display_name.clone(), server_public_key: "3".repeat(64), tls_server_name: format!("{}.yichen.local", "1".repeat(32)),
        tls_certificate_der_base64: "YWJj".into(), tls_certificate_sha256: "4".repeat(64), candidate_addresses: request.candidate_addresses.clone(),
        registration_path: SERVER_REGISTRATION_PATH.into(), created_at_unix_ms: request.created_at_unix_ms, expires_at_unix_ms: None }.validate().unwrap();
    fs::create_dir_all(&inputs.approved).unwrap();
    let root = inputs.approved.join(crate::ipc::random_hex(16).unwrap());
    fs::create_dir(&root).unwrap(); let root = root.canonicalize().unwrap();
    assert_eq!(root.parent(), Some(inputs.approved.canonicalize().unwrap().as_path()));
    let files = root.join("files"); let child_path = files.join("published-child");
    fs::create_dir(&files).unwrap(); fs::create_dir(&child_path).unwrap();
    fs::create_dir(files.join("private-sibling")).unwrap();
    fs::write(child_path.join("body.bin"), b"owned F16 bytes").unwrap();
    println!("F16 actual Desktop retained fixture: {}", root.display());
    let (mut owned, scope) = OwnedApp::new(&root.join("data"), &inputs);
    yichen_postgres_runtime::WorkspaceDatabaseKey::new(scope.profile.workspace_database_key().to_owned()).unwrap();
    let postgres = owned.app.state::<DesktopPostgresState>();
    postgres.activate_workspace(scope.profile.workspace_database_key()).unwrap();
    let identity = owned.app.state::<crate::auth::DesktopIdentityState>();
    let initialized = identity.with_current_interconnect_material(&scope,
        |identity, device, _| postgres.initialize_primary_server(identity.identity(), device, &request)).unwrap();
    let (session, client) = postgres.establish_cached_local_owner_session(&identity,
        postgres.connect_primary_server_database(&identity).unwrap(), &initialized.license, crate::ipc::unix_time_ms().unwrap()).unwrap();
    assert_eq!(session.person_id, scope.native.owner_person_id);
    assert_eq!(session.device_id, scope.native.device_id); drop(client);
    let owner_context = TrustedLocalOwnerContext::from_trusted_host(initialized.workspace.workspace_id.clone(),
        scope.native.owner_person_id.clone(), scope.native.device_id.clone()).unwrap();
    let a1 = PostgresServerAuthorizationStore::new(postgres.connect_primary_server_database(&identity).unwrap(),
        ServerAuthorizationCatalog::new(vec![], vec![]).unwrap());
    a1.initialize(&owner_context, "f16-app-authority", "f16-owned-app", crate::ipc::unix_time_ms().unwrap()).unwrap();
    drop(identity); drop(postgres);
    let domain = crate::local_file_runtime::captured_owner_domain(owned.app.handle(), &scope).unwrap();
    domain.ensure_owned_shared_source(&initialized.workspace.workspace_id).unwrap();
    let worker = domain.manager.native_worker_snapshot().unwrap();
    assert!(worker.process.operating_system_pid.is_some());
    let connected = ConnectedRoot { path: files.clone(), source: files.as_os_str().to_owned(), label: "Private owned source".into(), network: false };
    let binding = domain.manager.configure_root(&domain.actor, "f16-app-root", "f16-source", &connected, false, None, false).unwrap();
    let (mut fixture_db, extra_db) = owned.app.state::<DesktopPostgresState>()
        .connect_local_file_owner_clients_for_scope(&scope).unwrap();
    drop(extra_db);
    assert_eq!(fixture_db.execute(
        "UPDATE yichen_local_files.roots SET binding_json = jsonb_set(binding_json, '{source_kind}', $3::jsonb, true) WHERE root_id = $1 AND security_generation = $2",
        &[&"f16-source", &i64::try_from(binding.security_generation).unwrap(), &serde_json::to_value(yichen_local_files::RootSourceKind::MappedDrive).unwrap()],
    ).unwrap(), 1, "only the synthetic owned source row becomes mapped");
    drop(fixture_db);
    let now = crate::ipc::unix_time_ms().unwrap();
    let parent = domain.manager.enter_root(&domain.actor, "f16-source", now).unwrap();
    let selection = domain.manager.list(&domain.actor, &LocalFileListRequest { directory_ref: parent.entry_ref, cursor: None, page_size: 32 }, now).unwrap()
        .entries.into_iter().find(|entry| entry.display_name == "published-child").unwrap();
    let before = domain.manager.list(&domain.actor, &LocalFileListRequest { directory_ref: selection.entry_ref.clone(), cursor: None, page_size: 32 }, now).unwrap();
    let file = &before.entries[0];
    let mut held = domain.manager.transfer_source(&domain.actor, &file.entry_ref, &file.revision, FileTransferLimits::default(), now).unwrap();
    let object = held.describe().unwrap().object;
    let receipt = tauri::async_runtime::block_on(crate::local_file_commands::local_files_register_directory_binding(owned.app.handle().clone(),
        LocalFileDirectoryBindingRequest { operation_id: "f16-app-publish".into(), directory_ref: selection.entry_ref.clone(),
            expected_revision: selection.revision.clone(), display_name: "Public child".into() })).unwrap();
    assert_eq!(receipt.effect.state, LocalFileEffectState::Applied);
    assert_eq!(receipt.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    let target = receipt.target.clone().unwrap();
    let lookup = tauri::async_runtime::block_on(crate::local_file_commands::local_files_lookup_directory_binding(
        owned.app.handle().clone(), "f16-app-publish".into())).unwrap().unwrap();
    assert_eq!(lookup, receipt);
    let targets = tauri::async_runtime::block_on(crate::local_file_commands::local_files_directory_targets(owned.app.handle().clone(),
        LocalFileDirectoryTargetsRequest { after: None, page_size: 32 })).unwrap();
    assert_eq!(targets.targets, vec![target.clone()]);
    assert_eq!(target.root_security_generation, binding.security_generation);
    let projection = domain.manager.root_authorization_projection(&domain.actor).unwrap();
    assert!(projection[0].published);
    assert!(!projection[0].directory_anchors.contains(&projection[0].root_anchor));
    let entered = tauri::async_runtime::block_on(crate::local_file_commands::local_files_enter_published_directory(owned.app.handle().clone(),
        LocalFileEnterPublishedDirectoryRequest { directory_anchor: target.directory_anchor.clone() })).unwrap();
    assert_ne!(entered.entry_ref, selection.entry_ref);
    assert!(tauri::async_runtime::block_on(crate::local_file_commands::local_files_list(owned.app.handle().clone(),
        LocalFileListRequest { directory_ref: selection.entry_ref, cursor: None, page_size: 32 }, None)).is_ok());
    assert_eq!(held.read_chunk(&object, 0, 15).unwrap(), b"owned F16 bytes");
    drop(held);
    let lifecycle = domain.manager.native_lifecycle(); drop(domain);
    owned.finish();
    assert!(lifecycle.actual_exit());
    fs::write(root.join("app-directory-publication-results.json"), serde_json::to_vec_pretty(&serde_json::json!({
        "scope":"actual Wry/no-window + production worker + Desktop native owner/real A1; no listener/signed wire/UI/SMB",
        "four_owner_commands":true,"private_root_only_child":true,"complete_catalog_owner_ack":receipt,
        "owner_old_ref_and_held_bytes_uninterrupted":true,"worker_generation":worker.generation,
        "native_actual_exit_before_owned_pg_stop":lifecycle.actual_exit(),"postmaster_pid_after_stop":false,
    })).unwrap()).unwrap();
}
