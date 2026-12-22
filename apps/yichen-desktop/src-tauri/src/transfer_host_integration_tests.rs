mod production_transfer_host {
    use super::*;
    use crate::beichen::DesktopBeichenState;
    use crate::local_file_runtime::{DesktopLocalFilesState, captured_owner_domain};
    use crate::server_account_credentials::fixture_store::Lease as AccountSecretLease;
    use crate::server_pixel_room_appearance as appearance;
    use super::super::transfer_client_runtime as control;
    use super::super::file_projection as file_service;
    use super::super::transfer_host_runtime::{DesktopTransferHostState, VerifyCommitTestBarrier, operation_digest};
    use serde_json::{Value, json};
    use tauri::{App, Manager, Wry};
    use yichen_contracts::{
        TransferDirection, TransferEnqueueRequest,
        TransferManagementRequest as Action, TransferManagementResponse as Response,
        TransferObjectRef, TransferReceiverIntent, TransferResourceRequest,
        UnifiedTransferState, SERVER_AUTHORIZATION_USER_GROUP, SERVER_TRANSFER_VIEW_OWNER,
    };
    use yichen_interconnect::binary_data::{BinaryDataClient, BinaryDataLimits, BinaryRangeRequest};
    use yichen_server::{
        PostgresServerAuthorizationStore, ServerAuthorizationActor, ServerAuthorizationCatalog,
        TrustedLocalOwnerContext,
    };

    fn require_success<T>(outcome: &CommandOutcome<T>, step: &str) {
        if let CommandOutcome::Failed { error } = outcome {
            panic!("{step}: {}", error.code);
        }
    }

    mod bootstrap { include!("transfer_host_fixture/bootstrap.rs"); }
    use bootstrap::{NativeApp, RegistrationInputs, join, start_host, test_command};
    mod session_time_fixture { include!("transfer_host_fixture/session_time.rs"); }
    mod appearance_fixture { include!("transfer_host_fixture/appearance.rs"); }
    use appearance_fixture::AppearanceInputs;
    mod native_file_fixture { include!("transfer_host_fixture/native_file.rs"); }
    use native_file_fixture::{NativeFileInputs, native_file_upload};
    mod ordered_conversation_fixture { include!("transfer_host_fixture/ordered_conversation.rs"); }
    mod terminal_fixture { include!("transfer_host_fixture/terminal.rs"); }
    mod file_projection_fixture { include!("transfer_host_fixture/file_projection.rs"); }
    mod file_consumer_fixture { include!("transfer_host_fixture/file_consumer/mod.rs"); }
    mod component_consumer_fixture { include!("transfer_host_fixture/component_consumer/mod.rs"); }
    mod remote_client_fixture {
        include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../yichen-remote-client/tests/owned_host/mod.rs"));
    }
    use terminal_fixture::{terminal_during_canonical_finish, terminal_pending_retains_real_callback_owner_and_postgres};

    fn task(response: Response) -> yichen_contracts::TransferTaskStatus {
        match response { Response::Task { task, .. } | Response::Enqueued { task, .. } | Response::ReceiverCommitAccepted { task, .. } => task,
            _ => panic!("expected a canonical task status") }
    }

    #[test]
    fn static_fixture_inputs_are_valid_before_native_bootstrap() {
        RegistrationInputs::new();
        NativeFileInputs::new();
        AppearanceInputs::new();
    }

    #[test]
    #[ignore = "requires isolated Windows Wry and prepared PostgreSQL; uses only fixture memory secrets"]
    fn server_listener_rejects_unready_transfer_store_and_recovers_same_scope() {
        use yichen_transfer::core::CoreError;

        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
        let approved = workspace.join(".validation/transfer-host-20261007");
        fs::create_dir_all(&approved).unwrap();
        let root = approved.join(format!("server-startup-{}", ipc::random_hex(16).unwrap()));
        fs::create_dir(&root).unwrap();
        assert_eq!(root.canonicalize().unwrap().parent(), Some(approved.canonicalize().unwrap().as_path()));
        println!("server transfer startup fixture retained: {}", root.display());
        let runtime_root = workspace.join("var/vendor/postgresql-17.10-windows-x86_64").canonicalize().unwrap();
        let mut host = NativeApp::new(&root.join("host-data"), &runtime_root, "startup-host", "a");
        let prepared = bootstrap::prepare_host_listener(&host, &root);
        let ports = prepared.ports.ports();
        let license = prepared.initialized.license.clone();
        let postgres = host.app.state::<DesktopPostgresState>();
        let runtime = host.app.state::<DesktopInterconnectState>();

        // Preserve valid server clients while reproducing an activation that has
        // not published this identity's transfer ledger yet.
        postgres.reset_workspace_services().unwrap();
        assert_eq!(postgres.transfers_for_workspace(host.scope.profile.workspace_database_key()).err(),
            Some("transfer.storage_unavailable"));
        let first = runtime.start_server_listener_with_material(prepared.material,
            ServerWorkspaceContentCatalog::default(), ports.circle_server_port, prepared.ports, prepared.clients, None);
        if let Ok(context) = &first {
            assert!(matches!(context.transfer_runtime.get(), Some(Err(CoreError::StorageUnavailable))));
            assert_eq!(runtime.server_snapshot().unwrap().state, LISTENER_LISTENING);
            postgres.activate_workspace(host.scope.profile.workspace_database_key()).unwrap();
            host.app.state::<DesktopTransferHostState>().for_server(host.app.handle(), context)
                .expect("the same authenticated scope now has a real transfer store");
            assert!(matches!(context.transfer_runtime.get(), Some(Err(CoreError::StorageUnavailable))),
                "later activation cannot replace the cached startup failure");
            panic!("server listener accepted unavailable transfer storage and permanently cached its error");
        }
        assert_eq!(first.err(), Some("transfer.storage_unavailable"));
        assert!(!runtime.server_snapshot().unwrap().enabled,
            "failed transfer initialization must not install a partially ready listener");

        postgres.activate_workspace(host.scope.profile.workspace_database_key()).unwrap();
        let uninstalled = DesktopInterconnectState::default();
        let clients = postgres.prepare_primary_server_listener_clients(
            &host.app.state::<DesktopIdentityState>(), &license).unwrap();
        let lease = InterconnectPortsLease::for_test(&root.join("ports"), ports).unwrap();
        assert_eq!(uninstalled.start_server_listener_with_material(
            bootstrap::server_listener_material(&host, &license), ServerWorkspaceContentCatalog::default(),
            ports.circle_server_port, lease, clients, None).err(), Some("transfer.source_unavailable"));
        assert!(!uninstalled.server_snapshot().unwrap().enabled,
            "test compilation must not grant the default runtime a transport-only fallback");

        let clients = postgres.prepare_primary_server_listener_clients(
            &host.app.state::<DesktopIdentityState>(), &license).unwrap();
        let lease = InterconnectPortsLease::for_test(&root.join("ports"), ports).unwrap();
        let context = runtime.start_server_listener_with_material(
            bootstrap::server_listener_material(&host, &license), ServerWorkspaceContentCatalog::default(),
            ports.circle_server_port, lease, clients, Some(&host.scope)).expect("same-scope activation permits a complete listener");
        let cached = context.transfer_runtime.get().unwrap().as_ref().unwrap();
        let recovered = host.app.state::<DesktopTransferHostState>().for_server(host.app.handle(), &context).unwrap();
        assert!(Arc::ptr_eq(cached, &recovered), "the installed listener owns its successful transfer runtime");
        assert_eq!(context.authorization_scope.as_ref().unwrap().epoch, host.scope.epoch);
        assert_eq!(runtime.server_snapshot().unwrap().state, LISTENER_LISTENING);
        drop(context);
        drop(runtime);
        drop(postgres);
        host.finish();
    }

    #[test]
    #[ignore = "requires isolated Windows Wry and prepared PostgreSQL; uses only fixture memory secrets"]
    fn database_restart_rebinds_host_and_keeps_original_canonical_transfer() {
        use yichen_contracts::{AuthenticatedTransferContext, IdentityLoginRequest, IdentityLogoutRequest,
            TransferActor, TransferChecksumAlgorithm, TransferResumeState, UnifiedTransferDescriptor,
            UnifiedTransferIdentity};
        use yichen_transfer::{TaskVisibility, integrity::sha256};

        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
        let approved = workspace.join(".validation/transfer-host-20261007");
        fs::create_dir_all(&approved).unwrap();
        let root = approved.join(format!("database-generation-{}", ipc::random_hex(16).unwrap()));
        fs::create_dir(&root).unwrap();
        assert_eq!(root.canonicalize().unwrap().parent(), Some(approved.canonicalize().unwrap().as_path()));
        println!("database generation fixture retained: {}", root.display());
        let runtime_root = workspace.join("var/vendor/postgresql-17.10-windows-x86_64").canonicalize().unwrap();
        let mut host = NativeApp::new(&root.join("host-data"), &runtime_root, "restart-host", "a");
        let prepared = bootstrap::prepare_host_listener(&host, &root);
        let ports = prepared.ports.ports();
        let license = prepared.initialized.license;
        let database_key = host.scope.profile.workspace_database_key();
        let runtime = host.app.state::<DesktopInterconnectState>();
        let postgres = host.app.state::<DesktopPostgresState>();
        let old_host = runtime.start_server_listener_with_material(prepared.material,
            ServerWorkspaceContentCatalog::default(), ports.circle_server_port, prepared.ports,
            prepared.clients, Some(&host.scope)).unwrap();
        let old_runtime = old_host.transfer_runtime.get().unwrap().as_ref().unwrap();
        let (old_journal, old_generation) = postgres.transfer_storage_for_workspace(database_key).unwrap();
        let (source_id, now) = (license.claims.workspace_id.clone(), ipc::unix_time_ms().unwrap());
        let effect_context = AuthenticatedTransferContext {
            source_id: source_id.clone(),
            actor: TransferActor::ServerMember { member_id: "fixture-member".into(), device_id: "fixture-device".into() },
            session_binding: "fixture-session".into(), connection_epoch: 1,
        };
        let sink = TransferObjectRef {
            domain: "system.local_file_manager".into(), object_id: "original-destination".into(),
            version: "prepared".into(), binding_generation: 1,
        };
        let mut checkpoint = TransferResumeState {
            descriptor: UnifiedTransferDescriptor {
                identity: UnifiedTransferIdentity { protocol_version: 1, source_id,
                    transfer_id: "original-task".into(), idempotency_key: "original-operation".into() },
                direction: TransferDirection::Download,
                source: TransferObjectRef { domain: "pixel.appearance".into(), object_id: "fixture-asset".into(),
                    version: "original-version".into(), binding_generation: 1 },
                sink: sink.clone(), total_bytes: 1, chunk_bytes: 1,
                checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: Some(sha256(&[7])),
            },
            actor: effect_context.actor.clone(), staging_id: "original-stage".into(),
            state: UnifiedTransferState::Queued, verified_chunks: Vec::new(), verified_sha256: None,
            expires_at_unix_ms: now + 60_000,
        };
        let receiver = TransferReceiverIntent { preparation_id: "original-prepare".into(), device_id: "fixture-device".into(),
            storage_owner: "fixture-store".into(), destination: sink };
        let before = old_journal.create_canonical_task(&checkpoint, &effect_context, &sha256(b"original"),
            Some(&receiver), TaskVisibility::Shared, None, now).unwrap();

        let old_files = captured_owner_domain(host.app.handle(), &host.scope).unwrap();
        postgres.restart_process_without_workspace_rebind_for_test();
        assert!(!old_generation.is_current() && !old_host.database_binding_is_current());
        assert!(!old_runtime.database_binding_is_current());
        assert_eq!(postgres.transfers_for_workspace(database_key).err(), Some("transfer.storage_unavailable"));
        assert!(old_files.validate_current_scope().is_err());
        drop(old_files);
        assert!(runtime.retire_stale_database_listeners().unwrap());
        assert!(!runtime.server_snapshot().unwrap().enabled);
        assert!(postgres.maintain().unwrap(), "old stores retire even when a caller restarted first");

        let identity = host.app.state::<DesktopIdentityState>();
        identity.handle_logout(test_command(crate::auth::IDENTITY_LOGOUT_COMMAND, "restart-logout", IdentityLogoutRequest {})).unwrap();
        let response = identity.handle_login(test_command(crate::auth::IDENTITY_LOGIN_COMMAND, "restart-login", IdentityLoginRequest {
            account_name: "restart-host".into(), passphrase: "restart-host isolated formal identity passphrase".into(),
        })).unwrap();
        require_success(&response.outcome, "same fixture account reauthentication");
        let current = identity.authenticated_interconnect_scope().unwrap().unwrap();
        assert_eq!(current.native, host.scope.native);
        assert_ne!(current.epoch, host.scope.epoch);
        assert_eq!(current.profile.workspace_database_key(), database_key);
        assert!(identity.check_interconnect_scope(&host.scope).is_err());
        postgres.activate_workspace(current.profile.workspace_database_key()).unwrap();
        let clients = postgres.prepare_primary_server_listener_clients(&identity, &license).unwrap();
        let new_host = runtime.start_server_listener_with_material(bootstrap::server_listener_material(&host, &license),
            ServerWorkspaceContentCatalog::default(), ports.circle_server_port,
            InterconnectPortsLease::for_test(&root.join("ports"), ports).unwrap(), clients, Some(&current)).unwrap();
        let new_runtime = new_host.transfer_runtime.get().unwrap().as_ref().unwrap();
        assert!(new_runtime.database_binding_is_current() && !Arc::ptr_eq(old_runtime, new_runtime));
        assert_eq!(runtime.server_snapshot().unwrap().state, LISTENER_LISTENING);
        let (journal, generation) = postgres.transfer_storage_for_workspace(database_key).unwrap();
        assert_ne!(old_generation.instance_id(), generation.instance_id());
        assert_eq!(journal.canonical_task_by_operation(&checkpoint.descriptor.identity).unwrap(), Some(before));
        checkpoint.descriptor.identity.transfer_id = "different-task".into();
        assert!(journal.create_canonical_task(&checkpoint, &effect_context, &sha256(b"changed"),
            Some(&receiver), TaskVisibility::Shared, None, now + 1).is_err());
        assert_eq!(journal.shared_canonical_tasks(&license.claims.workspace_id, 0, 10).unwrap().len(), 1);
        drop(old_host);
        drop(new_host);
        drop(identity);
        drop(runtime);
        drop(postgres);
        host.finish();
    }

    #[test]
    #[ignore = "requires isolated Windows Wry, prepared PostgreSQL, real pinned loopback and strict native file access"]
    fn real_host_account_tls_appearance_and_native_file_share_one_canonical_owner() {
        let started = Instant::now();
        let registration_inputs = RegistrationInputs::new();
        let native_inputs = NativeFileInputs::new();
        let appearance_inputs = AppearanceInputs::new();
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
        let approved = workspace.join(".validation/transfer-host-20261007");
        fs::create_dir_all(&approved).unwrap();
        let root = approved.join(format!("host-{}", ipc::random_hex(16).unwrap()));
        fs::create_dir(&root).unwrap();
        assert_eq!(root.canonicalize().unwrap().parent(), Some(approved.canonicalize().unwrap().as_path()));
        println!("real transfer Host fixture retained: {}", root.display());
        let runtime = workspace.join("var/vendor/postgresql-17.10-windows-x86_64").canonicalize().unwrap();
        let mut host = NativeApp::new(&root.join("host-data"), &runtime, "transfer-host", "a");
        let mut member = NativeApp::new(&root.join("member-data"), &runtime, "transfer-member", "b");
        assert_ne!(host.scope.native.owner_person_id, member.scope.native.owner_person_id);
        assert_ne!(host.scope.profile.workspace_database_key(), member.scope.profile.workspace_database_key());
        let (initialized, context) = start_host(&host, &root);
        let unprepared = test_command(crate::lifecycle::EXIT_CONFIRM_COMMAND, "host-unprepared-exit",
            yichen_contracts::DesktopExitConfirmRequest { confirmation: yichen_contracts::ConfirmationBinding {
                plan_id:ipc::random_hex(16).unwrap(), plan_version:1, target_type:"desktop.application".into(),
                target_id:"yichen-desktop".into(), expected_revision:None } });
        let denied = tauri::async_runtime::block_on(crate::desktop_exit_confirm(host.app.handle().clone(), unprepared)).unwrap();
        let CommandOutcome::Failed { error } = denied.outcome else { panic!("a plan is required before async terminal preparation"); };
        assert_eq!(error.code, "desktop.exit_plan_required");
        assert!(!host.app.state::<crate::lifecycle::DesktopLifecycleState>().exit_approved());
        assert!(!host.app.state::<DesktopInterconnectState>().keepalive_stopped.load(Ordering::Acquire));
        context.page_store.set_content_enabled(&initialized.workspace.workspace_id, "server.pixel_room", true,
            ipc::unix_time_ms().unwrap()).unwrap();
        let local_owner = TrustedLocalOwnerContext::from_trusted_host(initialized.workspace.workspace_id.clone(),
            host.scope.native.owner_person_id.clone(), host.scope.native.device_id.clone()).unwrap();
        let authorization = PostgresServerAuthorizationStore::new(host.app.state::<DesktopPostgresState>()
            .connect_primary_server_database(&host.app.state::<DesktopIdentityState>()).unwrap(),
            ServerAuthorizationCatalog::new(vec![yichen_server::ServerPermissionDefinition {
                permission_id: SERVER_TRANSFER_VIEW_OWNER.into(), display_name: None, definition_version: 1, security_epoch: 1,
                trusted_provider_id: "yichen.builtin".into(), security_definition_id: SERVER_TRANSFER_VIEW_OWNER.into(),
                published: true, adapter_available: true,
            }], vec![]).unwrap());
        let owner_actor = ServerAuthorizationActor::LocalOwner(local_owner.clone());
        let before = authorization.management_snapshot(&owner_actor, ipc::unix_time_ms().unwrap()).unwrap();
        assert!(!before.initialized && !before.active);
        let (selected, bytes) = member.local_image(&appearance_inputs);
        let mut known = join(&host, &member, &initialized, &context, &registration_inputs);
        let member_id = known.member_card.as_ref().unwrap().claims.member_id.clone();
        let manifest = appearance::selected_manifest(&selected, &member.scope.native.owner_person_id, &member_id).unwrap();
        let asset = &manifest.assets[0];
        // Legacy Desktop sync must receive its real Enqueue ticket and ranges;
        // its later Query still uses the separate, strict file-domain gate.
        member.app.state::<DesktopInterconnectState>().drain_owned_source_work(Duration::from_secs(60)).unwrap();
        let publish_operation = operation_digest(&("appearance-publish", &known.workspace_id, &member_id,
            &member.scope.native.device_id, &selected.content_version, &asset.asset_id)).unwrap();
        let Response::Queue { tasks, .. } = member.action(&mut known, Action::Queue { after_sequence: 0, limit: 128 }).unwrap()
            else { panic!("legacy own status must remain visible without optional owner metadata"); };
        let original_upload = tasks.into_iter().find(|task| task.identity.idempotency_key == publish_operation)
            .expect("the real legacy appearance Enqueue returned its ticket");
        assert!(original_upload.owner.is_none());
        assert_eq!(original_upload.verified_bytes, bytes.len() as u64);
        authorization.initialize(&local_owner, "host-authority", "host-fixture", ipc::unix_time_ms().unwrap()).unwrap();
        let inactive = authorization.management_snapshot(&owner_actor, ipc::unix_time_ms().unwrap()).unwrap();
        assert!(inactive.initialized && !inactive.active);
        let Response::Queue { tasks, .. } = member.action(&mut known, Action::Queue { after_sequence: 0, limit: 128 }).unwrap()
            else { panic!("inactive A1 must not hide the actor's original task"); };
        let inactive_upload = tasks.iter().find(|task| task.identity == original_upload.identity).unwrap();
        assert_eq!(inactive_upload.accepted_sequence, original_upload.accepted_sequence);
        assert!(inactive_upload.owner.is_none());
        assert_eq!(member.action(&mut known, Action::Query { identity: original_upload.identity.clone() }).err(),
            Some("transfer.source_unavailable"), "legacy Desktop Query keeps its independent file-domain gate");
        let plan = authorization.migration_dry_run(&local_owner, vec![yichen_contracts::ServerAuthorizationMigrationMapping {
            member_id: member_id.clone(), group_id: SERVER_AUTHORIZATION_USER_GROUP.into(),
            snapshot: yichen_contracts::ServerAuthorizationSnapshot::default(),
        }], ipc::unix_time_ms().unwrap()).unwrap();
        assert_eq!(plan.legacy_member_ids, vec![member_id.clone()]);
        authorization.activate_migration(&local_owner, &plan, "host-authority-active", "host-fixture", ipc::unix_time_ms().unwrap()).unwrap();
        let active = authorization.management_snapshot(&owner_actor, ipc::unix_time_ms().unwrap()).unwrap();
        assert!(active.initialized && active.active);
        let active_upload = task(member.action(&mut known, Action::Query { identity: original_upload.identity.clone() }).unwrap());
        assert_eq!(active_upload.accepted_sequence, original_upload.accepted_sequence);
        assert!(active_upload.owner.is_none());
        let definition = active.permissions.iter().find(|permission| permission.permission_id == SERVER_TRANSFER_VIEW_OWNER).unwrap();
        assert!(definition.available, "this fixture explicitly registers the optional owner projection");
        let current = authorization.load_member_authorization(&owner_actor, &member_id, ipc::unix_time_ms().unwrap()).unwrap();
        let mut with_owner = current.snapshot.clone();
        with_owner.grants.push(yichen_contracts::ServerPermissionGrant { permission_id: definition.permission_id.clone(),
            definition_version: definition.definition_version, security_epoch: definition.security_epoch });
        let granted = authorization.write(&owner_actor, &yichen_contracts::ServerAuthorizationWriteRequest {
            operation_id: "host-view-owner".into(), trace_id: "host-fixture".into(),
            mutation: yichen_contracts::ServerAuthorizationMutation::EditMember { member_id: member_id.clone(),
                expected_revision: current.revision, snapshot: with_owner },
        }, ipc::unix_time_ms().unwrap()).unwrap();
        let visible_owner = task(member.action(&mut known, Action::Query { identity: original_upload.identity.clone() }).unwrap());
        assert_eq!(visible_owner.owner.unwrap().member_id, member_id);
        authorization.write(&owner_actor, &yichen_contracts::ServerAuthorizationWriteRequest {
            operation_id: "host-hide-owner".into(), trace_id: "host-fixture".into(),
            mutation: yichen_contracts::ServerAuthorizationMutation::EditMember { member_id: member_id.clone(),
                expected_revision: granted.members[0].revision, snapshot: current.snapshot },
        }, ipc::unix_time_ms().unwrap()).unwrap();
        assert!(task(member.action(&mut known, Action::Query { identity: original_upload.identity.clone() }).unwrap()).owner.is_none());
        // Resume the normal publisher only after A1 activation. It reconciles
        // the same operation, then performs the original manifest activation.
        appearance_transport::schedule_with_scope(member.app.handle(), &known.workspace_id, member.scope.clone());
        member.app.state::<DesktopInterconnectState>().drain_owned_source_work(Duration::from_secs(60)).unwrap();
        let completed_upload = task(member.action(&mut known, Action::Query { identity: original_upload.identity.clone() }).unwrap());
        assert_eq!(completed_upload.state, UnifiedTransferState::Completed);
        assert_eq!(completed_upload.accepted_sequence, original_upload.accepted_sequence);
        let host_cache = appearance::cache_for_profile(&host.scope.profile).unwrap();
        assert!(host_cache.has_blob(asset).unwrap());
        assert_eq!(host_cache.active(&known.workspace_id, &member_id).unwrap().unwrap().0, selected.content_version);
        // Re-enter the real binary caller with the same operation to prove it
        // reconciles the completed receipt rather than creating another task.
        crate::interconnect_runtime::appearance_binary_client::upload_selected_asset(&member.app.state::<DesktopIdentityState>(),
            &member.app.state::<DesktopInterconnectState>(), &member.app.state::<DesktopTransferHostState>().scheduler(),
            &member.scope, &mut known, &selected, &member_id, asset).unwrap();
        member.resource(&mut known, appearance::MANIFEST_READ, json!({"member_id":member_id,"content_version":selected.content_version,
            "byte_offset":0,"max_bytes":16_384}));
        let receiver_cache = Arc::new(appearance::cache_for_profile(&member.scope.profile).unwrap());
        assert!(!receiver_cache.has_blob(asset).unwrap());
        let operation = operation_digest(&("appearance-receive", &known.workspace_id, &member.scope.native.personal_workspace_id,
            &member.scope.native.device_id, &member_id, &selected.content_version, &asset.asset_id)).unwrap();
        let intake = receiver_cache.prepare_receiver_asset(&member.scope.native.personal_workspace_id, &known.workspace_id, &operation,
            &member_id, &selected.content_version, &asset.asset_id, &member.scope.native.device_id,
            &member.scope.native.owner_person_id, ipc::unix_time_ms().unwrap()).unwrap();
        let receiver = TransferReceiverIntent { preparation_id:intake.staging_id.clone(), device_id:intake.native_device.clone(),
            storage_owner:intake.storage_owner.clone(), destination:intake.object.clone() };
        let enqueue = Action::Enqueue { request:TransferEnqueueRequest { operation_id:operation.clone(), chunk_bytes:65_536,
            resource:TransferResourceRequest::AppearanceDownload { member_id:member_id.clone(), version:selected.content_version.clone(),
                asset_id:asset.asset_id.clone(), receiver:receiver.clone() } } };
        // Ignore an actual pinned enqueue response, then let the real caller
        // reconcile that same operation/intake. No synthetic binding is used.
        let original = task(member.action(&mut known, enqueue).unwrap()).identity;
        let read = json!({"member_id":member_id,"content_version":selected.content_version,"asset_id":asset.asset_id,"byte_offset":0,"max_bytes":16_384});
        let downloaded = member.resource(&mut known, appearance::ASSET_READ, read.clone());
        assert_eq!(downloaded["network_asset_bytes"], bytes.len());
        let after = receiver_cache.receiver_intake(&member.scope.native.personal_workspace_id, &known.workspace_id, &operation).unwrap().unwrap();
        assert_eq!(after.staging_id, intake.staging_id);
        assert_eq!(after.descriptor.as_ref().unwrap().identity, original);
        assert!(after.acceptance.is_some());
        let Response::Task { task:done, acceptance:Some(accepted), receipt:Some(receipt) } = member.action(&mut known, Action::Query { identity:original.clone() }).unwrap()
            else { panic!("source must preserve original acceptance and physical receipt"); };
        assert_eq!(done.state, UnifiedTransferState::Completed);
        assert_eq!(done.verified_bytes, bytes.len() as u64);
        assert_eq!(receipt.storage_owner, member.scope.native.owner_person_id);
        assert_eq!(receipt.sha256, asset.sha256);
        assert_eq!(accepted.claims.receiver, receiver);
        let sqlite = rusqlite::Connection::open(member.scope.profile.paths().personal_workspace_directory()
            .join("pixel-ai-appearance-cache/appearances.sqlite3")).unwrap();
        let saved: Vec<u8> = sqlite.query_row("SELECT bytes FROM blobs WHERE digest=?1", [&asset.sha256], |row| row.get(0)).unwrap();
        assert_eq!(saved, bytes);
        assert_eq!(member.resource(&mut known, appearance::ASSET_READ, read)["network_asset_bytes"], 0,
            "completed intake uses original receipt only, with its vanished physical stage");
        appearance_fixture::upload_session_rotation(&member, &mut known, &context, &selected, &bytes);
        // These independent mutation-heavy phases share the real 20/minute budget.
        thread::sleep(Duration::from_millis(CAPABILITY_RATE_WINDOW_MS));
        native_file_upload(&host, &member, &mut known, &context, &authorization, &local_owner, &root, &native_inputs, false);
        let journal = host.app.state::<DesktopPostgresState>().transfers_for_workspace(host.scope.profile.workspace_database_key()).unwrap();
        let tasks = journal.shared_canonical_tasks(&known.workspace_id, 0, 128).unwrap();
        assert_eq!(tasks.len(), 5, "three completed effects, one paused appearance and one revoked-device range test share one owner");
        assert_eq!(tasks.iter().filter(|task| task.progress.state == UnifiedTransferState::Completed).count(), 3);
        host.assert_no_sidecar();
        member.assert_no_sidecar();
        let account_memory_calls = member.account_lease.as_ref().unwrap().routed_calls();
        drop(authorization);
        drop(journal);
        drop(sqlite);
        member.finish();
        assert!(!host.app.state::<DesktopInterconnectState>().keepalive_stopped.load(Ordering::Acquire),
            "terminating one App does not stop another App's workspace owner");
        terminal_pending_retains_real_callback_owner_and_postgres(&host, &context);
        drop(context);
        host.finish();
        println!("real Host appearance upload/download, native file and owned terminal work passed; bytes={} elapsed_ms={} account_memory_calls={account_memory_calls}",
            bytes.len(), started.elapsed().as_millis());
        drop(member);
        drop(host);
    }

    #[test]
    #[ignore = "requires isolated Windows Wry, prepared PostgreSQL, real pinned loopback and strict native file access"]
    fn real_canonical_finish_worker_retains_owner_and_pg_until_actual_join() {
        let registration_inputs = RegistrationInputs::new();
        let native_inputs = NativeFileInputs::new();
        let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap();
        let approved = workspace.join(".validation/transfer-host-20261007");
        fs::create_dir_all(&approved).unwrap();
        let root = approved.join(format!("canonical-exit-{}", ipc::random_hex(16).unwrap()));
        fs::create_dir(&root).unwrap();
        assert_eq!(root.canonicalize().unwrap().parent(), Some(approved.canonicalize().unwrap().as_path()));
        println!("canonical terminal Host fixture retained: {}", root.display());
        let runtime = workspace.join("var/vendor/postgresql-17.10-windows-x86_64").canonicalize().unwrap();
        let mut host = NativeApp::new(&root.join("host-data"), &runtime, "canonical-host", "a");
        let mut member = NativeApp::new(&root.join("member-data"), &runtime, "canonical-member", "b");
        let (initialized, context) = start_host(&host, &root);
        context.page_store.set_content_enabled(&initialized.workspace.workspace_id, "server.pixel_room", true,
            ipc::unix_time_ms().unwrap()).unwrap();
        let local_owner = TrustedLocalOwnerContext::from_trusted_host(initialized.workspace.workspace_id.clone(),
            host.scope.native.owner_person_id.clone(), host.scope.native.device_id.clone()).unwrap();
        let authorization = PostgresServerAuthorizationStore::new(host.app.state::<DesktopPostgresState>()
            .connect_primary_server_database(&host.app.state::<DesktopIdentityState>()).unwrap(),
            ServerAuthorizationCatalog::new(vec![], vec![]).unwrap());
        authorization.initialize(&local_owner, "host-authority", "host-fixture", ipc::unix_time_ms().unwrap()).unwrap();
        let mut known = join(&host, &member, &initialized, &context, &registration_inputs);
        member.app.state::<DesktopInterconnectState>().drain_owned_source_work(Duration::from_secs(60)).unwrap();
        host.app.state::<DesktopInterconnectState>().drain_owned_source_work(Duration::from_secs(60)).unwrap();
        native_file_upload(&host, &member, &mut known, &context, &authorization, &local_owner, &root, &native_inputs, true);
        drop(authorization);
        drop(context);
        member.finish();
        host.finish();
        println!("actual canonical FinishUpload worker, duplicate refusal, terminal pending, lease release and owned join passed");
    }


}
