use super::*;
use crate::governance_credentials::fixture_store::{Lease, MemorySecrets};
use yichen_contracts::{CommandEnvelope, CommandOutcome, IdentityBackupConfirmRequest, IdentityCreateRequest};
use yichen_identity::ProtectedSecretStore;
use yichen_runtime::{DataDirectory, DataRootLayout};

pub(super) struct NativeApp {
    pub app: tauri::App<tauri::Wry>,
    pub scope: AuthenticatedInterconnectScope,
    pub password: String,
    pub cluster: PathBuf,
    lease: Option<Lease>,
    stopped: bool,
}

fn command<T>(name: &'static str, id: &'static str, payload: T) -> CommandEnvelope<T> {
    CommandEnvelope::new(ipc::fresh_trace().unwrap(), id, name, payload).unwrap()
}

fn query_payload() -> crate::xingshi_formal::XingshiBusinessQueryRequest {
    crate::xingshi_formal::XingshiBusinessQueryRequest {
        dataset:"formal_memory".into(), query_text:None, organization_id:None, activity_scope:None,
        limit:50, offset:0, max_output_bytes:yichen_xingshi_runtime::BUSINESS_QUERY_MAX_OUTPUT_BYTES,
    }
}

pub(super) fn preflight_query_payload() {
    let payload = query_payload();
    let mut encoded = serde_json::to_value(&payload).unwrap();
    // This placeholder validates syntax only and is never used for an App call.
    encoded["workspace_id"] = json!("synthetic-validation-only");
    let request:yichen_xingshi_runtime::RuntimeBusinessQueryRequest = serde_json::from_value(encoded).unwrap();
    request.validate().unwrap();
    command("xingshi.formal.business.query", "i3-native-formal-query", payload).validate().unwrap();
}

impl NativeApp {
    pub fn new(root: &std::path::Path, postgres_runtime: &std::path::Path, sidecar_runtime: PathBuf) -> Self {
        let layout = DataRootLayout::initialize(&std::env::current_exe().unwrap(), Some(root)).unwrap();
        let cluster = layout.directory(DataDirectory::Postgres).join("cluster");
        let secrets = MemorySecrets::default();
        let identity = DesktopIdentityState::new_with_secret_store_for_test(layout.clone(), "3".repeat(64), Box::new(secrets.clone()));
        let password = "Synthetic I3 isolated original core passphrase".to_owned();
        let created = identity.handle_create(command(crate::auth::IDENTITY_CREATE_COMMAND, "i3-synthetic-create",
            IdentityCreateRequest { account_name:"i3-native-migration".into(), display_name:"Synthetic I3".into(),
                device_name:"Synthetic isolated desktop".into(), passphrase:password.clone() })).unwrap();
        if let CommandOutcome::Failed { error } = created.outcome { panic!("synthetic native create: {}", error.code); }
        let confirmed = identity.handle_confirm_backup(command(crate::auth::IDENTITY_CONFIRM_BACKUP_COMMAND, "i3-synthetic-backup",
            IdentityBackupConfirmRequest {})).unwrap();
        if let CommandOutcome::Failed { error } = confirmed.outcome { panic!("synthetic backup confirm: {}", error.code); }
        let scope = identity.authenticated_interconnect_scope().unwrap().unwrap();
        assert_ne!(scope.native.personal_workspace_id, scope.profile.workspace_database_key(), "fixture must not hide two-ID caller defects");
        let backend: Arc<dyn ProtectedSecretStore> = Arc::new(secrets.clone());
        let lease = Lease::install_for_app(&identity, backend).unwrap();
        let picker = crate::file_picker::DesktopFilePickerState::default();
        let resources = crate::resource_manager::DesktopResourceManagerState::new(picker.registry(), layout.directory(DataDirectory::System).join("resource-manager"));
        let formal = crate::xingshi_formal::DesktopXingshiFormalState::new(layout.directory(DataDirectory::System).join("formal-migration-fixture")).unwrap();
        let migration = crate::xingshi_migration::DesktopXingshiMigrationState::new(&layout);
        let postgres = DesktopPostgresState::new_with_runtime_and_secret_store_for_test(layout.clone(), postgres_runtime.to_path_buf(), Box::new(secrets));
        let app = tauri::Builder::<tauri::Wry>::default().any_thread()
            .manage(identity).manage(postgres).manage(picker).manage(resources).manage(formal).manage(migration)
            .manage(crate::DesktopAuthenticatedRuntimeWarmupState::default())
            .manage(DesktopBeichenState::new_with_migration_fixture_runtime(layout, sidecar_runtime))
            .build(tauri::test::mock_context::<tauri::Wry, _>(tauri::test::noop_assets())).unwrap();
        assert!(app.webview_windows().is_empty(), "no production UI or provider is started");
        let fixture = Self { app, scope, password, cluster, lease:Some(lease), stopped:false };
        fixture.app.state::<DesktopPostgresState>().activate_workspace(fixture.scope.profile.workspace_database_key()).unwrap();
        fixture.app.state::<DesktopPostgresState>().xingshi_formal().unwrap().upsert_settings(
            yichen_xingshi_runtime::UpsertFormalSettingsRequest {
                workspace_id:fixture.scope.profile.workspace_database_key().to_owned(), enabled:false,
                timezone_name:"UTC".into(), binding_profile_id:yichen_xingshi_runtime::XINGSHI_FORMAL_BINDING_PROFILE_ID.into(),
                expected_revision:None, now_unix_ms:ipc::unix_time_ms().unwrap(),
            }).unwrap();
        crate::ensure_authenticated_resource_store(fixture.app.handle(), &fixture.scope.native.owner_person_id).unwrap();
        crate::governance_credentials::ensure_native_installation_root(fixture.app.handle(), &fixture.scope.native.owner_person_id).unwrap();
        crate::xingshi_migration::install_gateway(fixture.app.handle()).unwrap();
        fixture.app.state::<DesktopBeichenState>().activate_person(&fixture.scope.native.owner_person_id).unwrap();
        fixture.app.state::<DesktopBeichenState>().ensure_person_ready(&fixture.scope.native.owner_person_id).unwrap();
        fixture
    }

    pub fn probe(&self, action: &str) -> Value {
        self.app.state::<DesktopBeichenState>().migration_fixture_probe(&self.scope.native.owner_person_id, action)
    }

    pub fn query(&self) -> Value {
        let response = crate::xingshi_formal::xingshi_formal_business_query(self.app.handle().clone(),
            self.app.state::<DesktopIdentityState>(), self.app.state::<crate::xingshi_formal::DesktopXingshiFormalState>(),
            command("xingshi.formal.business.query", "i3-native-formal-query", query_payload())).unwrap();
        match response.outcome { CommandOutcome::Succeeded { data } => data,
            CommandOutcome::Failed { error } => panic!("actual formal query: {}", error.code), }
    }

    pub fn finish(&mut self) {
        println!("I3 fixture stage=owned_shutdown_begin utc_ms={}", ipc::unix_time_ms().unwrap());
        self.app.state::<crate::xingshi_formal::DesktopXingshiFormalState>().shutdown();
        self.app.state::<DesktopBeichenState>().shutdown();
        self.app.state::<DesktopPostgresState>().shutdown();
        assert!(!self.cluster.join("postmaster.pid").exists(), "only this fixture's owned cluster is stopped");
        self.lease.take();
        self.stopped = true;
        println!("I3 fixture stage=owned_shutdown_end utc_ms={}", ipc::unix_time_ms().unwrap());
    }
}

impl Drop for NativeApp {
    fn drop(&mut self) {
        if !self.stopped {
            eprintln!("I3 fixture stage=owned_drop_shutdown_begin utc_ms={}", ipc::unix_time_ms().unwrap_or(0));
            self.app.state::<crate::xingshi_formal::DesktopXingshiFormalState>().shutdown();
            self.app.state::<DesktopBeichenState>().shutdown();
            self.app.state::<DesktopPostgresState>().shutdown();
            eprintln!("I3 fixture stage=owned_drop_shutdown_end utc_ms={}", ipc::unix_time_ms().unwrap_or(0));
        }
        self.lease.take();
    }
}
