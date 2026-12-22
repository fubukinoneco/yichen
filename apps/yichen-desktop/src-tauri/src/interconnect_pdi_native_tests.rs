use super::*;
use serde_json::json;
use yichen_contracts::{PdiClientCredential, PdiClientCredentialClaims, PdiClientPresentation,
    PdiClientPresentationKind, PdiClientCompletion, PdiClientAuthenticationResult,
    PDI_CLIENT_VERSION, PDI_CLIENT_CAPABILITIES, PDI_CLIENT_CREDENTIAL_DOMAIN};
use yichen_contracts::{PDI_CLIENT_V3_VERSION,PDI_CLIENT_V3_CAPABILITIES,PdiRelayScopeStatusSnapshotV1,
    PdiRelayScopeStateV1,PdiSoftwareSourceRefV1,PdiHostSourceRefV1};

struct Host {
    app: tauri::App<tauri::Wry>,
    context: Arc<PeerHostContext>,
    listener: Option<ListenerHandle>,
    address: String,
    pinned: PinnedServerCertificate,
    cluster_root: PathBuf,
    handler_panicked: Arc<AtomicBool>,
    stopped: bool,
}

impl Drop for Host {
    fn drop(&mut self) {
        if self.stopped { return; }
        if let Some(listener) = self.listener.take() { listener.stop(); }
        let result = self.app.state::<DesktopInterconnectState>().shutdown();
        eprintln!("pdi-host-fixture stage=interconnect_stopped ok={}", result.is_ok());
        self.app.state::<DesktopPostgresState>().shutdown();
        eprintln!("pdi-host-fixture stage=postgres_shutdown_returned");
    }
}

impl Host {
    fn shutdown(&mut self) {
        if let Some(mut listener) = self.listener.take() {
            if let Some(thread) = listener.begin_stop() { thread.join().expect("owned listener must not panic"); }
            assert_eq!(listener.failure.load(Ordering::Acquire), 0, "owned listener must not fail");
        }
        assert!(!self.handler_panicked.load(Ordering::Acquire), "owned production request handler must not panic");
        self.app.state::<DesktopInterconnectState>().shutdown().unwrap();
        self.app.state::<DesktopPostgresState>().deactivate_workspace().unwrap();
        self.app.state::<DesktopPostgresState>().shutdown();
        assert!(!self.cluster_root.join("postmaster.pid").exists(), "owned PG must remove its running marker after formal stop");
        self.stopped = true;
        eprintln!("pdi-host-fixture stage=formal_stop_and_owned_running_marker_absent");
    }

    fn connect(&self) -> RemoteTlsConnection {
        RemoteTlsClient::new(&self.pinned, RemoteTransportTimeouts::default()).unwrap()
            .connect_candidates(std::slice::from_ref(&self.address)).unwrap()
    }

    fn authenticate(&self, phone: &RegisteredDevice) -> Result<PdiClientAuthenticationResult, String> {
        self.authenticate_version(phone,PDI_CLIENT_VERSION)
    }

    fn authenticate_version(&self, phone:&RegisteredDevice,version:&str)->Result<PdiClientAuthenticationResult,String>{
        let now = ipc::unix_time_ms().unwrap();
        let hello = RemoteHandshakeHello {
            protocol_support: REMOTE_PROTOCOL_SUPPORT, trace: ipc::fresh_trace().unwrap(),
            handshake_id: ipc::random_hex(16).unwrap(), target_workspace_id: self.context.workspace_id.clone(),
            person_id: phone.license().person_id().as_str().into(), device_id: phone.license().device_id().as_str().into(),
            intent: RemoteHandshakeIntent::TrustedDeviceAuthentication,
            requested_capabilities: if version==PDI_CLIENT_V3_VERSION {PDI_CLIENT_V3_CAPABILITIES}else{PDI_CLIENT_CAPABILITIES}
                .iter().map(|value| (*value).into()).collect(),
            client_nonce: ipc::random_hex(32).unwrap(), client_time_unix_ms: now,
        };
        let claims = PdiClientCredentialClaims {
            schema_version: 1, client_version: version.into(), person_id: hello.person_id.clone(),
            device_id: hello.device_id.clone(), device_public_key: hex(phone.license().device_public_key().as_bytes()),
            source_workspace_id: "local".into(), target_device_id: Some(self.context.host_device_id.clone()),
            target_workspace_id: Some(self.context.workspace_id.clone()), handshake_id: Some(hello.handshake_id.clone()),
            client_nonce: Some(hello.client_nonce.clone()), issued_at_unix_ms: now, expires_at_unix_ms: now + 900_000,
        };
        let domain = SignatureDomain::new(PDI_CLIENT_CREDENTIAL_DOMAIN).unwrap();
        let signature = phone.sign_device(&domain, &serde_json::to_vec(&claims).unwrap());
        let presentation = PdiClientPresentation {
            kind: PdiClientPresentationKind::ClientOnly, client_version: version.into(),
            person_id: claims.person_id.clone(), device_id: claims.device_id.clone(), source_workspace_id: "local".into(),
            identity_public_key: hex(self.context.host_identity.identity_public_key().as_bytes()),
            device_public_key: claims.device_public_key.clone(),
            device_license_base64: Base64UrlUnpadded::encode_string(&phone.license().to_bytes().unwrap()),
            client_credential: PdiClientCredential { claims, device_signature: hex(signature.as_bytes()) },
        };
        presentation.validate().unwrap();
        let mut connection = self.connect();
        let response = exchange(&mut connection, RemoteWireRequest::PdiClientBegin {
            client_version: version.into(), hello: Box::new(hello.clone()),
            credential: Box::new(presentation.clone()), desired_online_ttl_ms: 2_100_000,
        }).unwrap();
        let RemoteWireResponse::PdiClientChallenge { challenge, capabilities, client_version } = response
            else { panic!("new version must not fall back to old authentication"); };
        assert_eq!(client_version, version);
        assert_eq!(capabilities, hello.requested_capabilities);
        assert_eq!(challenge.server_id, self.context.host_device_id);
        assert_eq!(challenge.workspace_id, self.context.workspace_id);
        assert_eq!(challenge.trace, hello.trace);
        let completion = PdiClientCompletion {
            proof: create_device_challenge_proof(&hello, &challenge, phone, ipc::unix_time_ms().unwrap()).unwrap(),
            hello, challenge: *challenge, credential: presentation, desired_online_ttl_ms: 2_100_000,
        };
        completion.validate().unwrap();
        match exchange(&mut connection, RemoteWireRequest::PdiClientComplete {
            client_version: version.into(), completion: Box::new(completion.clone()),
        }).unwrap() {
            RemoteWireResponse::PersonalDeviceApprovalPending { pending } => Err(pending.application_id),
            RemoteWireResponse::PdiClientAuthenticated { client_version, result } => {
                assert_eq!(client_version, version);
                result.validate_for_version(version).unwrap();
                let replay = exchange_raw(&mut connection, RemoteWireRequest::PdiClientComplete {
                    client_version: version.into(), completion: Box::new(completion),
                }).unwrap();
                assert!(matches!(replay, RemoteWireResponse::Failure { error } if error.code == "remote.authentication_rejected"));
                Ok(*result)
            }
            _ => panic!("exact authenticated response required"),
        }
    }

    fn request(&self, session: &RemoteAuthenticatedSession, operation: &str, payload: Value) -> RemoteRequestEnvelope<Value> {
        let mutation = matches!(operation, "publish"|"profile_publish"|"ack"|"ai_publish"|"start_accepting"|"stop_accepting"|"group_create");
        let operation = format!("pdi.{operation}");
        let fingerprint = format!("{:x}", Sha256::digest(serde_json::to_vec(&payload).unwrap()));
        let stable = match operation.as_str() {
            "pdi.publish" | "pdi.group_create" => payload["mutation_id"].as_str().unwrap().to_owned(),
            "pdi.ai_publish" => payload["publication_id"].as_str().unwrap().to_owned(),
            "pdi.profile_publish" => format!("profile:{}:{}", session.device_id, payload["revision"].as_str().unwrap()),
            _ => serde_json::to_string(&payload).unwrap(),
        };
        let request = RemoteRequestEnvelope {
            protocol_version: REMOTE_PROTOCOL_CURRENT_VERSION, trace: ipc::fresh_trace().unwrap(),
            request_id: ipc::random_hex(16).unwrap(), workspace_id: self.context.workspace_id.clone(),
            scope: RemoteRequestScope::Session { session_id: session.session_id.clone() }, operation: operation.clone(),
            effect: if mutation { RemoteRequestEffect::Mutation } else { RemoteRequestEffect::ReadOnly },
            client_time_unix_ms: ipc::unix_time_ms().unwrap(), payload,
            idempotency: mutation.then(|| IdempotencyContext::new(
                format!("{:x}", Sha256::digest(stable.as_bytes()))[..32].to_owned(), fingerprint, operation,
            ).unwrap()),
        };
        request.validate_wire_size().unwrap();
        request
    }

    fn call(&self, session: &RemoteAuthenticatedSession, operation: &str, payload: Value) -> Result<Value, (String, bool)> {
        let request = self.request(session, operation, payload);
        let mut connection = self.connect();
        let response = exchange(&mut connection, RemoteWireRequest::Session { request: Box::new(request.clone()) }).unwrap();
        let RemoteWireResponse::Session { response } = response else { panic!("PDI failures must retain a session envelope"); };
        assert_eq!(response.trace, request.trace); assert_eq!(response.request_id, request.request_id);
        match response.outcome {
            RemoteResponseOutcome::Succeeded { data } => Ok(data),
            RemoteResponseOutcome::Failed { error } => Err((error.code,
                error.safe_params.get("outcome_unknown") == Some(&SafeValue::Boolean(true)))),
        }
    }
}

fn native_host(root: &Path, runtime_path: PathBuf) -> (Host, RegisteredDevice) {
    let layout = DataRootLayout::initialize(&std::env::current_exe().unwrap(), Some(&root.join("host-data"))).unwrap();
    let cluster_root = layout.directory(DataDirectory::Postgres).join("cluster");
    let identity = DesktopIdentityState::new_with_secret_store_for_test(layout.clone(), "a".repeat(64), Box::<MemorySecretStore>::default());
    let response = identity.handle_create(test_command(crate::auth::IDENTITY_CREATE_COMMAND, "pdi-create", IdentityCreateRequest {
        account_name: "pdi_native_host".into(), display_name: "Synthetic host".into(), device_name: "Synthetic desktop".into(),
        passphrase: "PDI synthetic native host passphrase".into(),
    })).unwrap();
    let CommandOutcome::Succeeded { data } = response.outcome else { panic!("normal synthetic registration"); };
    let package = PathBuf::from(data.package_location.unwrap()).canonicalize().unwrap();
    assert!(package.starts_with(root.canonicalize().unwrap()));
    let backup = root.join("synthetic-formal-identity-backup.yid");
    fs::copy(&package, &backup).unwrap();
    assert_eq!(fs::read(&package).unwrap(), fs::read(&backup).unwrap());
    let response = identity.handle_confirm_backup(test_command(crate::auth::IDENTITY_CONFIRM_BACKUP_COMMAND,
        "pdi-confirm", IdentityBackupConfirmRequest {})).unwrap();
    assert!(matches!(response.outcome, CommandOutcome::Succeeded { .. }));
    let scope = identity.authenticated_interconnect_scope().unwrap().unwrap();
    let peer_secrets = MemorySecretStore::default();
    let phone = identity.with_authenticated_interconnect_material(|root_identity, _, _| {
        DeviceRegistrationService::new(&peer_secrets).register_current_device(&root.join("synthetic-phone.ydevice"),
            root_identity, "Synthetic PDI phone", DeviceType::Phone, ipc::unix_time_ms().unwrap())
            .map_err(|_| "fixture.phone_registration_failed")
    }).unwrap().unwrap().unwrap();
    let tls = yichen_interconnect::generate_tls_identity(&scope.native.device_id).unwrap();
    let listener = RemoteTlsListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        build_server_config(tls.certificate_der(), tls.private_key_pkcs8_der()).unwrap(), RemoteTransportTimeouts::default()).unwrap();
    let address = format!("https://{}", listener.local_addr().unwrap());
    let trust = Arc::new(PersonalDeviceTrustRuntime::default());
    let (host_identity, presentation) = identity.with_authenticated_interconnect_material(|root_identity, device, profile| {
        let presentation = trust.activate(profile, *root_identity.identity().identity_public_key(), device,
            profile.personal_workspace_id(), "Synthetic PDI source", tls.certificate_der(), tls.fingerprint().as_str(),
            vec![address.clone()], ipc::unix_time_ms().unwrap())?;
        Ok::<_, &'static str>((root_identity.identity().clone(), presentation))
    }).unwrap().unwrap().unwrap();
    identity.check_interconnect_scope(&scope).unwrap();
    let mut runtime = DesktopInterconnectState::default();
    runtime.personal_trust = Arc::clone(&trust);
    let app = tauri::Builder::<tauri::Wry>::default().any_thread().manage(identity)
        .manage(DesktopPostgresState::new_with_runtime_and_secret_store_for_test(layout, runtime_path, Box::<MemorySecretStore>::default()))
        .manage(runtime)
        .build(tauri::test::mock_context::<tauri::Wry, _>(tauri::test::noop_assets())).unwrap();
    assert!(app.webview_windows().is_empty());
    let page = workspace_page::trusted_device_page(&scope.native.personal_workspace_id, "Synthetic PDI source", vec![]);
    page.validate().unwrap();
    let context = Arc::new(PeerHostContext {
        // This handcrafted PDI witness activates its database after starting the test listener.
        storage_generation: None,
        server_id: scope.native.device_id.clone(), workspace_id: scope.native.personal_workspace_id.clone(),
        host_device_id: scope.native.device_id.clone(), host_identity, host_workspace_descriptor: presentation.workspace_descriptor,
        personal_link_invitation: None, app_handle: Some(app.handle().clone()), host_scope: scope,
        page, challenges: Mutex::new(RemoteChallengeService::new()), pending_link_enrollments: Mutex::new(BTreeMap::new()),
        sessions: Mutex::new(BTreeMap::new()), pdi_pending: Mutex::new(BTreeMap::new()),
        pdi_budget: yichen_interconnect::RemoteAdmissionBudget::default(),
        pdi_appearance_budget: pdi::appearance_request_budget(), pdi_presence: pdi::PresenceRegistry::default(),
        pdi_conversation: Mutex::new(None), crypto: IdentityCrypto::new(), join_password: None, trust,
    });
    let captured = context.clone();
    let handler_panicked = Arc::new(AtomicBool::new(false));
    let panic_observer = handler_panicked.clone();
    let handle = spawn_listener(listener, move |connection, stop| {
        if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(||
            handle_peer_connection(connection, &captured, &stop))) {
            panic_observer.store(true, Ordering::Release);
            std::panic::resume_unwind(panic);
        }
    }).unwrap();
    let pinned = PinnedServerCertificate::new(&context.host_device_id, tls.certificate_der().to_vec(), tls.fingerprint().clone()).unwrap();
    (Host { app, context, listener: Some(handle), address, pinned, cluster_root, handler_panicked, stopped: false }, phone)
}

#[test]
#[ignore = "explicit new synthetic Data, real Windows Wry/TLS/PostgreSQL; no model or user data"]
fn pdi_optional_server_fault_isolated_and_server_personal_appearance_revoked() {
    use crate::personal_pixel_room as pixel;
    use crate::server_pixel_room_appearance as appearance;
    use yichen_contracts::{WorkspaceRemoteCapabilityInvokeRequest,PdiRelayScopeV1};
    let workspace=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let parent=workspace.join(".validation/pdi-20261017").canonicalize().unwrap();
    let root=PathBuf::from(std::env::var_os("YICHEN_PDI_HOST_ROOT").expect("explicit new owned fixture root"));
    assert!(!root.exists());assert_eq!(root.parent().unwrap().canonicalize().unwrap(),parent);
    fs::create_dir(&root).unwrap();
    let runtime=PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared PostgreSQL runtime")).canonicalize().unwrap();
    let (mut host,phone)=native_host(&root,runtime);
    let scope=&host.context.host_scope;
    let postgres=host.app.state::<DesktopPostgresState>();
    postgres.activate_workspace(scope.profile.workspace_database_key()).unwrap();
    let pending=host.authenticate_version(&phone,PDI_CLIENT_V3_VERSION).expect_err("native approval required");
    host.app.state::<DesktopIdentityState>().with_authenticated_interconnect_material(|_,device,profile|
        host.context.trust.approve(profile,&pending,device,ipc::unix_time_ms().unwrap())).unwrap().unwrap().unwrap();
    let server_root=postgres.primary_server_root();
    assert!(!server_root.exists());fs::create_dir_all(&server_root).unwrap();
    let malformed=server_root.join(yichen_server::SERVER_LICENSE_FILE);
    fs::write(&malformed,b"owned malformed optional Server fixture").unwrap();
    let server_error=pdi::current_server_owner(host.app.handle(),scope,false).err().expect("broken Server is an error, not absence");
    let authenticated=host.authenticate_version(&phone,PDI_CLIENT_V3_VERSION).expect("bad optional Server cannot block Personal authentication");
    let session=&authenticated.session;
    host.call(session,"profile_publish",json!({"revision":"isolation-r1","display_name":"Phone AI","avatar_data_url":null})).unwrap();
    let personal_scope=PdiRelayScopeV1::Personal {workspace_id:scope.native.personal_workspace_id.clone()};
    let public=pdi::with_native_owner(host.app.handle(),scope,|store,principal,admission|
        store.personal_directory(principal,admission,None,40,ipc::unix_time_ms().unwrap())).unwrap().public_conversation_id;
    assert_eq!(host.call(session,"start_accepting",json!({"accepting":true})).unwrap()["accepting"],true);
    let catalog=host.call(session,"relay_scopes",json!({})).unwrap();
    assert_eq!(catalog["scopes"],json!([personal_scope]));
    let status:PdiRelayScopeStatusSnapshotV1=serde_json::from_value(host.call(session,"scope_status",json!({})).unwrap()).unwrap();
    status.validate().unwrap();assert_eq!(status.personal.state,PdiRelayScopeStateV1::Eligible);
    assert_eq!(status.server.state,PdiRelayScopeStateV1::Unavailable);assert!(status.server.scope.is_none());
    let explicit=json!({"scope":{"kind":"server","server_id":"a".repeat(32),"workspace_id":"b".repeat(32)},"cursor":null,"limit":8});
    assert_eq!(host.call(session,"pull",explicit).unwrap_err(),(server_error.into(),false));
    let message=yichen_server::PersonalConversationPublish {conversation_id:public,mutation_id:"isolated-personal-message".into(),body:"Healthy Personal".into(),reply_to_message_id:None,
        author:yichen_server::PersonalConversationAuthor {actor_id:scope.native.native_principal_id.clone(),actor_kind:yichen_server::PersonalConversationActorKind::Human,
            display_name:scope.native.display_name.clone(),source_device_id:scope.native.device_id.clone(),source_workspace_id:scope.native.personal_workspace_id.clone(),avatar_data_url:None}};
    let first = pdi::with_native_owner(host.app.handle(),scope,|store,principal,admission|store.personal_publish(principal,admission,&message,ipc::unix_time_ms().unwrap())).unwrap();
    assert_eq!(host.call(session,"pull",json!({"scope":personal_scope,"cursor":null,"limit":8})).unwrap()["events"].as_array().unwrap().len(),1);
    assert_eq!(host.call(session,"stop_accepting",json!({"accepting":false})).unwrap()["accepting"],false);
    let yichen_server::PersonalConversationReceipt::Published { message: first, .. } = first else { panic!("initial message"); };
    assert_eq!(host.call(session, "presentation_capabilities_v1", json!({})).unwrap(),
        json!({"version":1,"reply_to_message_id":true,"message_parts":true}));
    let v3_reply = json!({"conversation_id":first.conversation_id,"mutation_id":"isolated-v3-reply","body":"Exact reply",
        "reply_to_message_id":first.message_id,
        "author":{"actor_id":crate::auth::native_device_principal_id(&session.person_id,&session.device_id).unwrap(),
            "actor_kind":"human","display_name":"Synthetic device","source_device_id":session.device_id,
            "source_workspace_id":"local","avatar_data_url":null}});
    let replied = host.call(session, "publish", v3_reply).unwrap();
    assert_eq!(replied["message"]["reply_to_message_id"], first.message_id);
    assert_eq!(host.call(session, "receipt", json!({"mutation_id":"isolated-v3-reply"})).unwrap(), replied);
    let history_args = json!({"conversation_id":first.conversation_id,"cursor":null,"limit":1});
    let shown = host.call(session, "presentation_history_v1", history_args.clone()).unwrap();
    assert_eq!(shown["messages"][0]["message"], replied["message"]);
    let legacy = host.call(session, "content_history_v1", history_args).unwrap();
    assert!(legacy["messages"][0]["message"].get("reply_to_message_id").is_none());
    // Remove only the explicitly created fault, then use the normal authenticated initializer.
    fs::remove_file(&malformed).unwrap();fs::remove_dir(&server_root).unwrap();
    let absent:PdiRelayScopeStatusSnapshotV1=serde_json::from_value(host.call(session,"scope_status",json!({})).unwrap()).unwrap();
    assert_eq!(absent.server.state,PdiRelayScopeStateV1::Absent);
    let identity=host.app.state::<DesktopIdentityState>();
    let initialized=identity.with_current_interconnect_material(scope,|root_identity,device,_|
        postgres.initialize_primary_server(root_identity.identity(),device,&yichen_server::ServerInitializationRequest {
            display_name:"Isolated publication Host".into(),candidate_addresses:vec!["https://127.0.0.1:43199".into()],
            created_at_unix_ms:ipc::unix_time_ms().unwrap(),license_expires_at_unix_ms:None})).unwrap();
    let (_,owner_client)=postgres.establish_cached_local_owner_session(&identity,postgres.connect_primary_server_database(&identity).unwrap(),
        &initialized.license,ipc::unix_time_ms().unwrap()).unwrap();drop(owner_client);
    pdi::set_local_server_pdi_exposure(host.app.handle(),scope,&initialized.workspace.workspace_id,true).unwrap();
    host.call(session,"start_accepting",json!({"accepting":true})).unwrap();
    let recovered:PdiRelayScopeStatusSnapshotV1=serde_json::from_value(host.call(session,"scope_status",json!({})).unwrap()).unwrap();
    assert_eq!(recovered.server.state,PdiRelayScopeStateV1::Eligible,"successful retry clears only this source's Server failure");
    let source=PdiSoftwareSourceRefV1 {person_id:session.person_id.clone(),device_id:session.device_id.clone(),source_workspace_id:"local".into(),software_id:"beichen".into()};
    let host_ref=PdiHostSourceRefV1 {person_id:scope.native.owner_person_id.clone(),device_id:scope.native.device_id.clone(),source_workspace_id:scope.native.personal_workspace_id.clone()};
    let appearance_host=appearance::appearance_provider(host.app.handle().clone())(&scope.native.owner_person_id).unwrap();
    let original=appearance::selected_manifest(&appearance_host.default,&scope.native.owner_person_id,&"7".repeat(32)).unwrap();
    appearance::warm_matching_assets(&appearance_host.cache,&appearance_host.default,&original).unwrap();
    let assets=original.assets.into_iter().map(|asset|yichen_contracts::PersonalAppearanceTransferAsset {asset_id:asset.asset_id,sha256:asset.sha256,
        byte_length:asset.byte_length,mime_type:asset.mime_type}).collect::<Vec<_>>();
    let version=yichen_server::compute_personal_pixel_ai_appearance_version(&original.character,&assets).unwrap();
    let manifest=crate::pixel_ai_appearance_cache::PersonalAppearanceManifest {source_ref:source.clone(),content_version:version.clone(),character:original.character,assets};
    appearance_host.cache.install_personal_manifest(&host_ref,&manifest,true).unwrap();
    let captured=(appearance_host.personal_sources)(&scope.native.owner_person_id,&source).unwrap();
    let binding=captured.binding(&version,&manifest.assets[0].asset_id).unwrap();
    captured.current(&binding).unwrap();let mut captured_bytes=captured.source(&binding).unwrap();
    let captured_object=captured_bytes.describe().unwrap().object;
    assert!(!captured_bytes.read_chunk(&captured_object,0,1).unwrap().is_empty());
    let describe=json!({"source_ref":source});
    let manifest_read=json!({"source_ref":source,"content_version":version,"byte_offset":0,"max_bytes":1024,"known_version":null});
    let asset_read=json!({"source_ref":source,"content_version":version,"asset_id":binding.asset.asset_id,"byte_offset":0,"max_bytes":1024,"known_sha256":binding.asset.sha256});
    assert!((appearance_host.personal_projection)(&scope.native.owner_person_id).unwrap()["actors"].as_array().unwrap().len()>0);
    // The production acceptance fence must keep OFF behind an admitted effect.
    // Channels prove the writer encountered that read guard; no timing sleeps.
    thread::scope(|threads|{
        let (entered_tx,entered_rx)=std::sync::mpsc::channel();
        let (blocked_tx,blocked_rx)=std::sync::mpsc::channel();
        let app=host.app.handle().clone();let writer_scope=scope.clone();let workspace=initialized.workspace.workspace_id.clone();
        let writer=threads.spawn(move||{
            entered_rx.recv().unwrap();
            let runtime=app.state::<DesktopInterconnectState>();
            assert!(runtime.server_pdi_projection.write_is_blocked(),"actual source effect owns publication read fence");
            blocked_tx.send(()).unwrap();
            pdi::set_local_server_pdi_exposure(&app,&writer_scope,&workspace,false).unwrap();
        });
        captured.with_native_source_fence(&binding,||{
            entered_tx.send(()).unwrap();blocked_rx.recv().unwrap();Ok(())
        }).unwrap();
        writer.join().unwrap();
    });
    assert_eq!((appearance_host.personal_projection)(&scope.native.owner_person_id).unwrap()["actors"],json!([]));
    assert!((appearance_host.personal_sources)(&scope.native.owner_person_id,&source).is_err());
    for (operation,args) in [(pixel::PERSONAL_DESCRIBE,&describe),(pixel::PERSONAL_MANIFEST_READ,&manifest_read),(pixel::PERSONAL_ASSET_READ,&asset_read)] {
        assert_eq!(captured.read(operation,args).unwrap_err(),"workspace.access_denied");
    }
    assert!(captured.current(&binding).is_err());
    assert!(captured_bytes.describe().is_err());
    assert!(captured_bytes.read_chunk(&captured_object,0,1).is_err(),"a byte source captured before OFF must not start a later read");
    let mut effect_ran=false;
    assert!(captured.with_native_source_fence(&binding,||{effect_ran=true;Ok(())}).is_err());
    assert!(!effect_ran,"old capture cannot enter a new H2 effect after publication OFF");
    let local=WorkspaceRemoteCapabilityInvokeRequest {workspace_id:scope.native.personal_workspace_id.clone(),content_id:"system.pixel_room".into(),
        action:pixel::PERSONAL_DESCRIBE.into(),effect:RemoteRequestEffect::ReadOnly,idempotency_key:None,arguments:describe};
    let local=tauri::async_runtime::block_on(pixel::personal_pixel_room_invoke(host.app.handle().clone(),test_command(pixel::COMMAND,"local-read-off",local))).unwrap();
    assert!(matches!(local.outcome,CommandOutcome::Succeeded {..}),"Server OFF must not change local Personal reads");
    pdi::set_local_server_pdi_exposure(host.app.handle(),scope,&initialized.workspace.workspace_id,true).unwrap();
    captured.current(&binding).unwrap();
    captured.with_native_source_fence(&binding,||{effect_ran=true;Ok(())}).unwrap();assert!(effect_ran);
    drop(identity);drop(postgres);host.shutdown();
}

#[test]
#[ignore = "explicit new synthetic Data, real Windows Wry/PostgreSQL; no model or user data"]
fn pdi_first_native_directory_is_admitted_during_governance_credential_persistence() {
    use yichen_contracts::WorkspaceRemoteCapabilityInvokeRequest;
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let parent = workspace.join(".validation/pdi-20261017").canonicalize().unwrap();
    let root = PathBuf::from(std::env::var_os("YICHEN_PDI_HOST_ROOT").expect("explicit new owned fixture root"));
    assert!(!root.exists());
    assert_eq!(root.parent().unwrap().canonicalize().unwrap(), parent);
    fs::create_dir(&root).unwrap();
    let runtime_path = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("explicit prepared PostgreSQL runtime"))
        .canonicalize().unwrap();
    let (mut host, _) = native_host(&root, runtime_path);
    let identity = host.app.state::<DesktopIdentityState>();
    let scope = &host.context.host_scope;
    host.app.state::<DesktopPostgresState>().activate_workspace(scope.profile.workspace_database_key()).unwrap();
    let invoke = |id: &'static str, action: &str, arguments: Value| tauri::async_runtime::block_on(crate::personal_conversation_invoke(
        host.app.handle().clone(), test_command(crate::personal_conversation_commands::PROTOCOL_COMMAND, id,
            WorkspaceRemoteCapabilityInvokeRequest {
                workspace_id: scope.native.personal_workspace_id.clone(), content_id: "conversation.personal".into(),
                action: action.into(), effect: RemoteRequestEffect::ReadOnly, idempotency_key: None, arguments,
            })));
    let context = invoke("startup-first-context", "personal.context", json!({})).unwrap();
    let CommandOutcome::Succeeded { data: context } = context.outcome else { panic!("native context"); };
    let binding = context.data["binding_fence"].as_str().unwrap();
    let directory = thread::scope(|threads| {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let bootstrap_identity = &*identity;
        let bootstrap = threads.spawn(move || bootstrap_identity.with_pending_governance_passphrase(&scope.native.native_principal_id, |_| {
            entered_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(10)).map_err(|_| "fixture.bootstrap_release_timed_out")?;
            Ok(())
        }));
        entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let directory = invoke("startup-first-directory", "pdi.directory",
            json!({"expected_binding":binding,"cursor":null,"limit":40}));
        release_tx.send(()).unwrap();
        assert_eq!(bootstrap.join().unwrap(), Ok(Some(())));
        directory
    }).unwrap();
    let CommandOutcome::Succeeded { data: directory } = directory.outcome else { panic!("first directory must not be a permission refusal"); };
    assert!(directory.data["public_conversation_id"].as_str().is_some_and(|id| id.len() == 32));
    drop(identity);
    host.shutdown();
}

#[test]
#[ignore = "explicit new synthetic Data, real Windows Wry/PostgreSQL; no model or user data"]
fn pdi_original_local_directory_recovers_after_database_restart() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let parent = workspace.join(".validation/pdi-20261017").canonicalize().unwrap();
    let root = PathBuf::from(std::env::var_os("YICHEN_PDI_HOST_ROOT").expect("explicit new owned fixture root"));
    assert!(!root.exists());
    assert_eq!(root.parent().unwrap().canonicalize().unwrap(), parent);
    fs::create_dir(&root).unwrap();
    let runtime_path = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("explicit prepared PostgreSQL runtime"))
        .canonicalize().unwrap();
    let (mut host, _) = native_host(&root, runtime_path);
    let scope = &host.context.host_scope;
    let postgres = host.app.state::<DesktopPostgresState>();
    let calls = std::cell::Cell::new(0);
    let read = || pdi::with_native_owner(host.app.handle(), scope, |store, principal, admission| {
        calls.set(calls.get() + 1);
        store.personal_directory(principal, admission, None, 40, ipc::unix_time_ms().unwrap())
    });
    postgres.activate_workspace(scope.profile.workspace_database_key()).unwrap();
    let before = read().unwrap();
    postgres.shutdown();
    postgres.activate_workspace(scope.profile.workspace_database_key()).unwrap();
    let first = read();
    assert_eq!(calls.get(), 2, "a request must not replay its database operation");
    let after = first.unwrap_or_else(|_| read().unwrap());
    assert_eq!(after.public_conversation_id, before.public_conversation_id);
    assert_eq!(after.contacts.len(), before.contacts.len());
    drop(postgres);
    host.shutdown();
}

#[test]
#[ignore = "explicit new synthetic Data, real Windows Wry identity, loopback TLS and PostgreSQL 17; no model or user data"]
fn pdi_actual_host_client_only_wire_original_owner_and_revocation() {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
    let parent = workspace.join(".validation/pdi-20261017").canonicalize().unwrap();
    let root = PathBuf::from(std::env::var_os("YICHEN_PDI_HOST_ROOT").expect("explicit new owned fixture root"));
    assert!(!root.exists());
    assert_eq!(root.parent().unwrap().canonicalize().unwrap(), parent);
    fs::create_dir(&root).unwrap();
    let runtime_path = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("explicit prepared PostgreSQL runtime"))
        .canonicalize().unwrap();
    let (mut host, phone) = native_host(&root, runtime_path);
    let pending = host.authenticate(&phone).expect_err("new same-root phone still needs native approval");
    let scope = &host.context.host_scope;
    host.app.state::<DesktopIdentityState>().with_authenticated_interconnect_material(|_, device, profile|
        host.context.trust.approve(profile, &pending, device, ipc::unix_time_ms().unwrap())).unwrap().unwrap().unwrap();
    let authenticated = host.authenticate(&phone).unwrap();
    assert_eq!(authenticated.session.person_id, scope.native.owner_person_id);
    assert_eq!(authenticated.session.device_id, phone.license().device_id().as_str());
    assert!(authenticated.session.member_id.is_none() && authenticated.session.server_id.is_none());
    let online_before = serde_json::to_value(host.context.pdi_presence.get(phone.license().device_id().as_str(), "local", 10).unwrap()).unwrap();
    assert!(host.call(&authenticated.session, "directory", json!({"cursor":null,"limit":40})).is_err(), "business not ready");
    let online_after = serde_json::to_value(host.context.pdi_presence.get(phone.license().device_id().as_str(), "local", 10).unwrap()).unwrap();
    assert_eq!(online_before, online_after, "business failure does not erase or renew real authentication");
    eprintln!("pdi-host-fixture stage=authentication_and_business_boundary_pass");
    host.app.state::<DesktopPostgresState>().activate_workspace(scope.profile.workspace_database_key()).unwrap();
    let session = &authenticated.session;
    let profile = host.call(session, "profile_publish", json!({"revision":"phone-r1","display_name":"Synthetic phone AI","avatar_data_url":null})).unwrap();
    assert_eq!(profile["source_workspace_id"], "local");
    assert_eq!(profile["source_device_id"], phone.license().device_id().as_str());
    let placement_path = scope.profile.paths().personal_workspace_directory().join("pixel-room/room.sqlite3");
    let source_rows = || {
        let connection = rusqlite::Connection::open_with_flags(&placement_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).expect("post-profile original SQLite store");
        let mut statement = connection.prepare("SELECT host_person,host_device,host_workspace,source_person,source_device,source_workspace,software,actor,presence_json,revision,updated_ms FROM personal_beichen_placements").unwrap();
        let rows = statement.query_map([], |row| Ok((
            (0..8).map(|index| row.get::<_, String>(index)).collect::<rusqlite::Result<Vec<_>>>()?,
            row.get::<_, String>(8)?, row.get::<_, u64>(9)?, row.get::<_, u64>(10)?
        ))).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
        rows
    };
    let initialized = source_rows();
    assert_eq!(initialized.len(), 1, "actual TLS profile commit initializes one original source row");
    assert_eq!(initialized[0].0, vec![scope.native.owner_person_id.clone(), scope.native.device_id.clone(),
        scope.native.personal_workspace_id.clone(), session.person_id.clone(), session.device_id.clone(),
        "local".into(), "beichen".into(), profile["actor_id"].as_str().unwrap().into()]);
    let initial_presence: yichen_contracts::ServerPixelRoomWorldPresenceDraft = serde_json::from_str(&initialized[0].1).unwrap();
    initial_presence.validate().unwrap();
    assert_eq!(initialized[0].2, 1);
    assert!(initialized[0].3 > 0);
    let repeated = host.call(session, "profile_publish", json!({"revision":"phone-r1","display_name":"Synthetic phone AI","avatar_data_url":null})).unwrap();
    assert_eq!(repeated["actor_id"], profile["actor_id"]);
    assert_eq!(source_rows(), initialized, "same profile revision preserves exact source tuple, position, revision and timestamp");
    eprintln!("pdi-host-fixture stage=original_sqlite_source_initialized_once_and_profile_retry_unchanged");
    assert!(host.call(session, "profile_publish", json!({"revision":"phone-r2","display_name":"Forbidden source","avatar_data_url":null,"source_device_id":scope.native.device_id})).is_err());
    assert!(host.call(session, "profile_publish", json!({"revision":"phone-r2","display_name":"Missing clear intent"})).is_err());
    let directory = pdi::with_native_owner(host.app.handle(), scope, |store, principal, admission|
        store.personal_directory(principal, admission, None, 40, ipc::unix_time_ms().unwrap())).unwrap();
    let public = directory.public_conversation_id;
    assert_eq!(directory.contacts.len(), 1);
    assert_eq!(directory.contacts[0].source_device_id, phone.license().device_id().as_str());
    let before_enable = host.call(session, "pull", json!({"cursor":null,"limit":40})).unwrap();
    assert_eq!(before_enable["events"], json!([]), "profile publication alone never enables receiving");
    host.call(session, "start_accepting", json!({"accepting":true})).unwrap();
    let local_request = yichen_server::PersonalConversationPublish {
        conversation_id: public.clone(), mutation_id: "native-host-human-stable".into(), body: "Synthetic shared message".into(),
        reply_to_message_id: None,
        author: yichen_server::PersonalConversationAuthor {
            actor_id: scope.native.native_principal_id.clone(), actor_kind: yichen_server::PersonalConversationActorKind::Human,
            display_name: scope.native.display_name.clone(), source_device_id: scope.native.device_id.clone(),
            source_workspace_id: scope.native.personal_workspace_id.clone(), avatar_data_url: None,
        },
    };
    pdi::with_native_owner(host.app.handle(), scope, |store, principal, admission|
        store.personal_publish(principal, admission, &local_request, ipc::unix_time_ms().unwrap())).unwrap();
    let phone_principal = crate::auth::native_device_principal_id(&session.person_id, &session.device_id).unwrap();
    let phone_publish = json!({"conversation_id":public,"mutation_id":"phone-human-stable","body":"Synthetic phone shared text",
        "author":{"actor_id":phone_principal,"actor_kind":"human","display_name":"Synthetic phone user",
            "source_device_id":session.device_id,"source_workspace_id":"local","avatar_data_url":null}});
    let published = host.call(session, "publish", phone_publish.clone()).unwrap();
    assert_eq!(published, host.call(session, "publish", phone_publish.clone()).unwrap());
    assert_eq!(published, host.call(session, "receipt", json!({"mutation_id":"phone-human-stable"})).unwrap());
    assert_eq!(host.call(session, "presentation_capabilities_v1", json!({})).unwrap_err(),
        ("remote.unsupported_operation".into(), false));
    let mut legacy_reply = phone_publish.clone();
    legacy_reply["mutation_id"] = json!("legacy-must-not-publish-reply");
    legacy_reply["reply_to_message_id"] = published["message"]["message_id"].clone();
    assert_eq!(host.call(session, "publish", legacy_reply).unwrap_err(), ("remote.unsupported_operation".into(), false));
    let mut conflicting = phone_publish.clone(); conflicting["body"] = json!("Conflicting same-ID text");
    assert_eq!(host.call(session, "publish", conflicting).unwrap_err(), ("workspace.idempotency_conflict".into(), false));
    let mut forged = phone_publish.clone(); forged["mutation_id"] = json!("forged-native-actor");
    forged["author"]["actor_id"] = json!(scope.native.native_principal_id);
    assert!(host.call(session, "publish", forged).is_err());
    let events = host.call(session, "pull", json!({"cursor":null,"limit":40})).unwrap();
    assert_eq!(events["events"].as_array().unwrap().len(), 2);
    let accepted = events["events"][0]["event_id"].as_str().unwrap().to_owned();
    let pending_event = events["events"][1]["event_id"].as_str().unwrap().to_owned();
    let ack = host.call(session, "ack", json!({"event_ids":[accepted]})).unwrap();
    assert_eq!(ack["acknowledged_event_ids"], json!([accepted]));
    let remaining = host.call(session, "pull", json!({"cursor":"999999","limit":40})).unwrap();
    assert_eq!(remaining["events"].as_array().unwrap().len(), 1);
    assert_eq!(remaining["events"][0]["event_id"], pending_event, "cursor is not an ACK");
    let history = pdi::with_native_owner(host.app.handle(), scope, |store, principal, admission|
        store.personal_history(principal, admission, &public, None, 40, ipc::unix_time_ms().unwrap())).unwrap();
    assert_eq!(history.messages.len(), 2, "desktop and phone use one original conversation owner");
    let phone_group_intent = json!({"mutation_id":"phone-group-denied","display_name":"Must not create",
        "participants":[{"actor_kind":"human","actor_id":scope.native.native_principal_id,
            "source_device_id":scope.native.device_id,"source_workspace_id":scope.native.personal_workspace_id}]});
    assert_eq!(host.call(session, "group_create", phone_group_intent).unwrap_err(),
        ("remote.capability_forbidden".into(), false));
    assert_eq!(host.call(session, "group_receipt", json!({"mutation_id":"phone-group-denied"})).unwrap(),
        json!({"status":"not_found","mutation_id":"phone-group-denied"}));

    let host_group_intent = yichen_server::PersonalConversationGroupCreate {
        mutation_id: "native-group-with-phone".into(),
        display_name: "Synthetic shared group".into(),
        participants: vec![yichen_server::PersonalConversationParticipantRef {
            actor_kind: yichen_server::PersonalConversationActorKind::Human,
            actor_id: phone_principal,
            source_device_id: session.device_id.clone(),
            source_workspace_id: "local".into(),
        }],
    };
    let created = pdi::with_native_owner(host.app.handle(), scope, |store, principal, admission|
        store.personal_create_group(principal, admission, &host_group_intent, ipc::unix_time_ms().unwrap())).unwrap();
    let yichen_server::PersonalConversationGroupReceipt::Created { group, .. } = created else {
        panic!("native host can still create a group");
    };
    let members = host.call(session, "group_members",
        json!({"conversation_id":group.conversation_id,"cursor":null,"limit":40})).unwrap();
    assert_eq!(members["participants"].as_array().unwrap().len(), 2);
    let mut phone_group_post = phone_publish;
    phone_group_post["conversation_id"] = json!(group.conversation_id);
    phone_group_post["mutation_id"] = json!("phone-group-post");
    let posted = host.call(session, "publish", phone_group_post).unwrap();
    assert_eq!(posted["message"]["conversation_id"], group.conversation_id);
    let refreshed = host.authenticate(&phone).unwrap();
    assert!(refreshed.handshake_sequence > authenticated.handshake_sequence);
    assert_eq!(host.call(&refreshed.session, "receipt", json!({"mutation_id":"phone-human-stable"})).unwrap(), published);
    host.app.state::<DesktopIdentityState>().with_authenticated_interconnect_material(|_, device, profile|
        host.context.trust.revoke(profile, phone.license().device_id().as_str(), device, ipc::unix_time_ms().unwrap())).unwrap().unwrap().unwrap();
    let denied = host.call(&refreshed.session, "history", json!({"conversation_id":public,"cursor":null,"limit":40})).unwrap_err();
    assert!(!denied.1, "revoked source has no new effect");
    eprintln!("pdi-host-fixture stage=canonical_shared_history_exact_ack_receipt_reauth_revocation_pass");
    host.shutdown();
    fs::write(root.join("receipt.json"), serde_json::to_vec_pretty(&json!({
        "result":"passed", "real_tls":true,"native_approval":true,"source_same_root":true,
        "shared_original_conversation_owner":true,"profile_does_not_enable":true,"explicit_receive_intent":true,
        "sparse_ack":true,"same_id_receipt_after_reauth":true,"revoked_session_rejected":true,
        "phone_group_creation_denied":true,"phone_existing_group_post_allowed":true,
        "model_invoked":false,"android_platform_invoked":false,"user_data_accessed":false,
    })).unwrap()).unwrap();
}
