// Synthetic native identity, credential, App and owned PostgreSQL lifecycle.
use super::*;

pub(super) fn test_command<T>(command: &'static str, _description: &str, payload: T) -> CommandEnvelope<T> {
    CommandEnvelope::new(TraceContext::root(ipc::random_hex(16).unwrap(), ipc::random_hex(8).unwrap()).unwrap(),
        ipc::random_hex(16).unwrap(), command, payload).unwrap()
}

pub(super) struct RegistrationInputs {
    account: ServerAccountRegistration,
    answers: Vec<ServerRegistrationAnswer>,
}

impl RegistrationInputs {
    pub(super) fn new() -> Self {
        Self::with_account("synthetic_transfer_member")
    }
    pub(super) fn with_account(account_name: &str) -> Self {
        let inputs = Self {
            account: ServerAccountRegistration { account_name: account_name.into(),
                password: RemoteRegistrationSecret::new("Synthetic account password for transfer fixture").unwrap() },
            answers: vec![
                ServerRegistrationAnswer { field_id: SERVER_REGISTRATION_REASON_FIELD_ID.into(), value: "Isolated transfer host fixture".into() },
                ServerRegistrationAnswer { field_id: SERVER_REGISTRATION_NICKNAME_FIELD_ID.into(), value: "Synthetic member".into() },
            ],
        };
        inputs.account.validate().expect("static synthetic account DTO");
        for answer in &inputs.answers { answer.validate().expect("static synthetic registration answer DTO"); }
        inputs
    }

    pub(super) fn password_authentication(&self) -> ServerAccountAuthentication {
        ServerAccountAuthentication::Password {
            account_name: self.account.account_name.clone(),
            password: self.account.password.clone(),
        }
    }
}

#[derive(Clone, Default)]
struct FixtureSecrets(Arc<Mutex<HashMap<String, Vec<u8>>>>);
impl ProtectedSecretStore for FixtureSecrets {
    fn store_new(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), ProtectedSecretStoreError> {
        let mut store = self.0.lock().unwrap();
        if store.contains_key(reference.as_str()) {
            return Err(ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::AlreadyExists));
        }
        store.insert(reference.as_str().to_owned(), secret.expose().to_vec());
        Ok(())
    }
    fn load(&self, reference: &ProtectedSecretRef) -> Result<SecretBytes, ProtectedSecretStoreError> {
        self.0.lock().unwrap().get(reference.as_str()).cloned()
            .ok_or_else(|| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound))
            .and_then(|bytes| SecretBytes::from_bytes(bytes)
                .map_err(|_| ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)))
    }
    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
        self.0.lock().unwrap().remove(reference.as_str());
        Ok(())
    }
}
impl crate::server_account_credentials::fixture_store::ReplaceableStore for FixtureSecrets {
    fn replace(&self, reference: &ProtectedSecretRef, secret: &SecretBytes) -> Result<(), ProtectedSecretStoreError> {
        self.0.lock().unwrap().insert(reference.as_str().to_owned(), secret.expose().to_vec());
        Ok(())
    }
}

pub(super) struct NativeApp {
    pub(super) app: App<Wry>,
    pub(super) scope: AuthenticatedInterconnectScope,
    secrets: FixtureSecrets,
    pub(super) account_lease: Option<AccountSecretLease>,
    pub(super) postgres_cluster: PathBuf,
    terminated: bool,
}
impl NativeApp {
    pub(super) fn new(root: &Path, runtime: &Path, account: &str, hardware: &str) -> Self {
        Self::with_file_backend(root, runtime, account, hardware, None)
    }
    pub(super) fn with_file_worker(root: &Path, runtime: &Path, account: &str, hardware: &str, program_root: &Path) -> Self {
        Self::with_file_backend(root, runtime, account, hardware, Some(program_root))
    }
    fn with_file_backend(root: &Path, runtime: &Path, account: &str, hardware: &str, program_root: Option<&Path>) -> Self {
        let layout = DataRootLayout::initialize(&std::env::current_exe().unwrap(), Some(root)).unwrap();
        let secrets = FixtureSecrets::default();
        let postgres_cluster = layout.directory(yichen_runtime::DataDirectory::Postgres).join("cluster");
        let identity = DesktopIdentityState::new_with_secret_store_for_test(layout.clone(), hardware.repeat(64), Box::new(secrets.clone()));
        let response = identity.handle_create(test_command(crate::auth::IDENTITY_CREATE_COMMAND, "host-fixture-create",
            IdentityCreateRequest { account_name: account.into(), display_name: account.into(),
                device_name: "Synthetic desktop".into(), passphrase: format!("{account} isolated formal identity passphrase") })).unwrap();
        require_success(&response.outcome, "synthetic formal identity creation");
        let response = identity.handle_confirm_backup(test_command(crate::auth::IDENTITY_CONFIRM_BACKUP_COMMAND,
            "host-fixture-backup", IdentityBackupConfirmRequest {})).unwrap();
        require_success(&response.outcome, "synthetic backup confirmation");
        let scope = identity.authenticated_interconnect_scope().unwrap().unwrap();
        let account_lease = AccountSecretLease::install(&scope.native.owner_person_id, &scope.native.device_id,
            Arc::new(secrets.clone())).unwrap();
        assert!(AccountSecretLease::install(&scope.native.owner_person_id, &scope.native.device_id,
            Arc::new(FixtureSecrets::default())).is_err(), "an exact fixture pair has one owner");
        let local_files = match program_root {
            Some(program_root) => DesktopLocalFilesState::new(program_root.to_path_buf()),
            None => DesktopLocalFilesState::fixture_inprocess(&scope, root).unwrap(),
        };
        let app = tauri::Builder::<Wry>::default().any_thread()
            .manage(identity)
            .manage(DesktopPostgresState::new_with_runtime_and_secret_store_for_test(layout.clone(), runtime.to_path_buf(), Box::new(secrets.clone())))
            .manage(DesktopTransferHostState::default())
            .manage(local_files)
            .manage(DesktopComponentState::new().unwrap())
            .manage(crate::lifecycle::DesktopLifecycleState::new(&layout).unwrap())
            .manage(DesktopBeichenState::new(layout))
            .manage(crate::voice_wake::VoiceWakeState::default())
            .manage(DesktopInterconnectState::default())
            .build(tauri::test::mock_context::<Wry, _>(tauri::test::noop_assets())).unwrap();
        assert!(app.webview_windows().is_empty(), "real Wry runtime must not load the user's UI");
        app.state::<DesktopInterconnectState>().install_app_handle(app.handle().clone()).unwrap();
        assert_eq!(app.state::<DesktopInterconnectState>().background_workers.lock().unwrap().len(), 2);
        Self { app, scope, secrets, account_lease: Some(account_lease), postgres_cluster, terminated: false }
    }
    pub(super) fn resource(&self, known: &mut KnownWorkspaceConnection, operation: &str, arguments: Value) -> Value {
        let effect = crate::remote_capability_adapter::remote_pixel_room_resource_effect(operation).unwrap();
        let mut request = WorkspaceRemoteResourceRequest { workspace_id: known.workspace_id.clone(),
            content_id: crate::remote_capability_adapter::SERVER_PIXEL_ROOM_CONTENT_ID.into(), operation: operation.into(), effect,
            idempotency_key: (effect == RemoteRequestEffect::Mutation).then(|| ipc::random_hex(16).unwrap()), arguments };
        request.validate().expect("synthetic remote resource DTO");
        appearance_transport::prepare_cached_read(&self.scope.profile, &mut request).unwrap();
        let result = invoke_known_server_resource_scoped(&self.app.state::<DesktopIdentityState>(),
            &self.app.state::<DesktopInterconnectState>(), known, request.clone(), &self.scope).unwrap();
        control::apply_update(&self.app.state::<DesktopIdentityState>(),
            &self.app.state::<DesktopInterconnectState>(), &self.scope, known, result.projection_update).unwrap();
        let mut result = result.resource_result.unwrap();
        appearance_transport::finish_cached_read(&self.scope.profile, &request, &mut result).unwrap();
        result.data
    }
    pub(super) fn action(&self, known: &mut KnownWorkspaceConnection, action: Action) -> Result<Response, &'static str> {
        action.validate().expect("synthetic transfer action DTO");
        let result = control::manage(&self.app.state::<DesktopIdentityState>(), &self.app.state::<DesktopInterconnectState>(),
            known, &self.scope, &action)?;
        control::apply_update(&self.app.state::<DesktopIdentityState>(),
            &self.app.state::<DesktopInterconnectState>(), &self.scope, known, result.projection_update)?;
        result.response
    }
    pub(super) fn assert_no_sidecar(&self) {
        let presence = self.app.state::<DesktopBeichenState>().process_presence_snapshot().unwrap().unwrap();
        assert_eq!(presence.phase, yichen_runtime::ProcessPhase::Stopped);
        assert_eq!(presence.health, yichen_runtime::ProcessHealth::NotApplicable);
        assert!(!presence.conversation_active);
    }
    pub(super) fn finish(&mut self) {
        self.assert_no_sidecar();
        let runtime = self.app.state::<DesktopInterconnectState>();
        crate::prepare_desktop_owned_shutdown(self.app.handle()).expect("normal terminal owner shutdown");
        assert!(runtime.background_workers.lock().unwrap().is_empty());
        assert_eq!(*runtime.owned_source_activity.0.lock().unwrap(), 0);
        assert!(runtime.owned_source_workers.lock().unwrap().is_empty());
        assert!(runtime.app_handle().is_err(), "joined workers no longer retain the installed native host");
        appearance_transport::schedule_with_scope(self.app.handle(), &"0".repeat(32), self.scope.clone());
        assert_eq!(*runtime.owned_source_activity.0.lock().unwrap(), 0, "terminal stop refuses new appearance work");
        self.app.state::<DesktopPostgresState>().shutdown();
        assert!(!self.postgres_cluster.join("postmaster.pid").exists(), "only the owned fixture cluster has stopped");
        self.account_lease.take();
        assert_eq!(crate::server_account_credentials::ServerAccountCredentialStore::load(
            &self.scope.native.owner_person_id, &self.scope.native.device_id, &"0".repeat(32), "closed-fixture").err(),
            Some("server.account_credential_store_unavailable"));
        self.terminated = true;
    }
}
impl Drop for NativeApp {
    fn drop(&mut self) {
        if !self.terminated {
            let source = self.app.state::<DesktopInterconnectState>().inner.try_lock().ok()
                .and_then(|inner| inner.server.as_ref().and_then(|host| host.context.transfer_runtime.get()?.as_ref().ok().cloned()));
            if let Some(source) = source { source.report_canonical_summary(); }
            match crate::prepare_desktop_owned_shutdown(self.app.handle()) {
                Ok(()) => {
                    self.app.state::<DesktopBeichenState>().shutdown();
                    self.app.state::<DesktopPostgresState>().shutdown();
                }
                Err(code) => eprintln!("fixture terminal cleanup pending: {code}; owned cluster retained: {}", self.postgres_cluster.display()),
            }
        }
        self.account_lease.take();
    }
}

pub(super) struct PreparedHostListener {
    pub(super) initialized: ServerInitializationResult,
    pub(super) material: DesktopServerRuntimeMaterial,
    pub(super) ports: InterconnectPortsLease,
    pub(super) clients: PreparedServerListenerClients,
}

pub(super) fn server_listener_material(host: &NativeApp, license: &ServerLicense) -> DesktopServerRuntimeMaterial {
    let server_root = host.app.state::<DesktopPostgresState>().primary_server_root();
    let active = ServerRuntimeCredentialService::new(&host.secrets)
        .load_active(&server_root.join(yichen_server::SERVER_RUNTIME_DESCRIPTOR_FILE)).unwrap();
    let unseal = |file| active.unseal_material(&ServerRuntimeSealedMaterial::from_bytes(&fs::read(server_root.join(file)).unwrap()).unwrap()).unwrap();
    DesktopServerRuntimeMaterial { license:license.clone(),
        signing_key:SigningKeyHandle::from_secret_bytes(unseal(yichen_server::SERVER_SIGNING_MATERIAL_FILE)).unwrap(),
        tls_private_key:unseal(yichen_server::TLS_PRIVATE_MATERIAL_FILE),
        tls_certificate_der:Base64UrlUnpadded::decode_vec(&license.claims.tls_certificate_der_base64).unwrap(),
        license_source:crate::server_runtime_material::DesktopServerLicenseSource::Current }
}

pub(super) fn prepare_host_listener(host: &NativeApp, root: &Path) -> PreparedHostListener {
    let postgres = host.app.state::<DesktopPostgresState>();
    postgres.activate_workspace(host.scope.profile.workspace_database_key()).unwrap();
    let port_reservation = std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let port = port_reservation.local_addr().unwrap().port();
    let mut personal = available_loopback_port();
    while personal == port { personal = available_loopback_port(); }
    let request = ServerInitializationRequest { display_name:"Synthetic transfer host".into(),
        candidate_addresses:vec![format!("https://127.0.0.1:{port}")], created_at_unix_ms:ipc::unix_time_ms().unwrap(),
        license_expires_at_unix_ms:None };
    let initialized = host.app.state::<DesktopIdentityState>().with_current_interconnect_material(&host.scope,
        |identity, device, _| postgres.initialize_primary_server(identity.identity(), device, &request)).unwrap();
    let identity = host.app.state::<DesktopIdentityState>();
    let (owner_session, owner_client) = postgres.establish_cached_local_owner_session(&identity,
        postgres.connect_primary_server_database(&identity).unwrap(), &initialized.license, ipc::unix_time_ms().unwrap()).unwrap();
    assert_eq!(owner_session.person_id, host.scope.native.owner_person_id);
    assert_eq!(owner_session.device_id, host.scope.native.device_id);
    drop(owner_client);
    let material = server_listener_material(host, &initialized.license);
    let ports = InterconnectPortsLease::for_test(&root.join("ports"), InterconnectPorts {
        personal_device_port:personal, circle_server_port:port,
    }).unwrap();
    let clients = postgres.prepare_primary_server_listener_clients(
        &host.app.state::<DesktopIdentityState>(), &initialized.license).unwrap();
    // Keep the production IPv4 bind address reserved through preparation, not during the real bind.
    drop(port_reservation);
    PreparedHostListener { initialized, material, ports, clients }
}

pub(super) fn start_host(host: &NativeApp, root: &Path) -> (ServerInitializationResult, Arc<ServerHostContext>) {
    let PreparedHostListener { initialized, material, ports, clients } = prepare_host_listener(host, root);
    let context = host.app.state::<DesktopInterconnectState>().start_server_listener_with_material(material,
        ServerWorkspaceContentCatalog::default(), ports.ports().circle_server_port, ports, clients, None).unwrap();
    assert!(context.transfer_runtime.get().unwrap().is_ok(), "production host must not silently select SourceUnavailable");
    let captured = host.app.state::<DesktopPostgresState>()
        .transfers_for_workspace(host.scope.profile.workspace_database_key()).unwrap();
    assert!(captured.shared_canonical_tasks(&initialized.workspace.workspace_id, 0, 128).unwrap().is_empty());
    (initialized, context)
}

pub(super) fn join(host: &NativeApp, member: &NativeApp, initialized: &ServerInitializationResult, context: &Arc<ServerHostContext>,
    inputs: &RegistrationInputs) -> KnownWorkspaceConnection {
    let (known, _, authentication_started) = join_with_page(host, member, initialized, context, inputs);
    assert_authenticated_interaction(host, member, &known, context, authentication_started);
    known
}

pub(super) fn join_with_page(host: &NativeApp, member: &NativeApp, initialized: &ServerInitializationResult, context: &Arc<ServerHostContext>,
    inputs: &RegistrationInputs) -> (KnownWorkspaceConnection, WorkspacePageDeclaration, u64) {
    let policy = prepare_server_join(&initialized.license).unwrap();
    let (pending, mut known) = submit_server_registration_scoped(&member.app.state::<DesktopIdentityState>(), &initialized.license,
        "Synthetic member", None, Some(policy.revision), inputs.answers.clone(), Some(inputs.account.clone()), &member.scope).unwrap();
    let card = ServerMembershipService::new(&context.membership_store, &context.signing_key).approve(&ServerMemberReviewRequest {
        application_id:pending.application_id.unwrap(), reviewer_person_id:host.scope.native.owner_person_id.clone(),
        reviewer_device_id:host.scope.native.device_id.clone(), approve:true, primary_role_id:SERVER_ROLE_MEMBER_ID.into(),
        group_ids:vec![SERVER_POLICY_DEFAULT_GROUP_ID.into()], decided_at_unix_ms:ipc::unix_time_ms().unwrap(),
        member_card_expires_at_unix_ms:ipc::unix_time_ms().unwrap()+86_400_000 }).unwrap();
    WorkspaceConnectionStore::upsert(&member.scope.profile, known.clone()).unwrap();
    let authentication_started = ipc::unix_time_ms().unwrap();
    let (_, page, refreshed) = authenticate_known_workspace_scoped(&member.app.state::<DesktopIdentityState>(),
        &member.app.state::<DesktopInterconnectState>(), &known, &member.scope).unwrap();
    WorkspaceConnectionStore::replace_if_current(&member.scope.profile, &known, refreshed.clone()).unwrap();
    known = refreshed;
    assert_eq!(known.member_card.as_ref().unwrap().claims.member_id, card.claims.member_id);
    assert!(member.account_lease.as_ref().unwrap().routed_calls() >= 3, "registration, refresh and cleanup use only fixture memory secrets");
    (known, page, authentication_started)
}

fn assert_authenticated_interaction(host: &NativeApp, member: &NativeApp, known: &KnownWorkspaceConnection,
    context: &Arc<ServerHostContext>, authentication_started: u64) {
    let cached = member.app.state::<DesktopInterconnectState>().cached_remote_session(&known.workspace_id,
        &member.scope.native.owner_person_id, &member.scope.native.device_id, &context.license.claims.tls_certificate_sha256,
        ipc::unix_time_ms().unwrap()).unwrap().unwrap();
    let postgres = host.app.state::<DesktopPostgresState>();
    let identity = host.app.state::<DesktopIdentityState>();
    let mut observer = postgres.connect_primary_server_database(&identity).unwrap();
    let row = observer.query_one("SELECT s.created_at_unix_ms, i.last_successful_interaction_at_unix_ms
        FROM yichen_server.short_sessions s LEFT JOIN yichen_server.member_device_interactions i
          ON i.workspace_id=s.workspace_id AND i.member_id=s.member_id AND i.device_id=s.device_id
        WHERE s.session_id=$1", &[&cached.session_id]).unwrap();
    let created: i64 = row.get(0);
    let interaction: Option<i64> = row.get(1);
    assert!(created as u64 > authentication_started, "the actual account flow must create its session after authentication started");
    assert!(interaction.is_some_and(|time| time >= created), "normal authentication records successful interaction at or after session creation");
    assert_eq!(context.session_store.record_successful_interaction(&cached.session_id, created as u64 - 1).unwrap_err().kind(),
        ServerSessionErrorKind::InvalidInput, "the session-store backward-time guard remains intact");
    super::session_time_fixture::assert_current_session_qualification(host, context, &cached.session_id,
        known.member_card.as_ref().unwrap().claims.member_id.as_str(), &member.scope.native.device_id, &mut observer);
    let (session, now) = context.session_store.refresh_current_session(&cached.session_id).unwrap();
    let request = yichen_contracts::ServerPixelRoomSessionRequest { workspace_id: session.workspace_id,
        session_id: session.session_id, member_id: session.member_id, session_policy_generation: session.policy_generation };
    let pixel = PostgresPixelRoomStore::new(observer).with_snapshot_workspace_liveness();
    assert_eq!(pixel.published_appearance_person(&request, &request.member_id, Some(&member.scope.native.device_id), now).unwrap(),
        member.scope.native.owner_person_id);
    let binding = pixel.published_world_binding(&request, now).unwrap();
    assert_eq!(pixel.published_appearance_person(&request, binding.owner_member_id(), None, now).unwrap_err().kind(),
        yichen_server::ServerPixelRoomErrorKind::AccessDenied, "an unrelated disconnected owner is not granted a shared appearance qualification");
    println!("actual authentication completion-time regression: pre-auth time precedes creation; normal interaction/qualification passed; backward time and disconnected owner denied");
}
