// SQL-qualified fixture-level only: reused file_consumer/setup.rs changes
// LegacySubtree to MappedDrive directly. HOLD: this is not real native-root
// admission, normal Host/A1 acceptance, or an actual cold-recovery PASS.
use super::*;
use yichen_contracts::{LocalFileDirectoryTarget, LocalFileEnterPublishedEntryRequest,
    LocalFilePublishedEntrySelector, WorkspaceTransferTaskRequest, WorkspaceTransferUploadRequest};
use yichen_file_worker::{FileWorkerConfig, FILE_WORKER_PROTOCOL_VERSION};
use yichen_remote_client::{LocalFilesRead, LocalFilesResult,
    owned_workspace_file_consumer::OwnedWorkspaceFileConsumer};
use crate::interconnect_runtime::transfer_host_runtime::FileConsumerTestGate;

const ROOT_ID: &str = "thin-upload-source-cold-files";
mod original_setup {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/transfer_host_fixture/file_consumer/setup.rs"));
}

fn upload_request(thin: &client::OwnedClient, consumer: &OwnedWorkspaceFileConsumer, workspace: &str,
    parent: &LocalFileDirectoryTarget, source: &Path, name: &str) -> WorkspaceTransferUploadRequest {
    let selected = thin.selected(workspace);
    let LocalFilesResult::EnterPublishedEntry { entry } = client_success(thin.client.read_local_files(&selected,
        LocalFilesRead::EnterPublishedEntry { request: LocalFileEnterPublishedEntryRequest {
            selector: LocalFilePublishedEntrySelector::Directory { directory_anchor: parent.directory_anchor.clone() } } }),
        "original_upload_folder_permission") else { panic!("original authorized upload parent"); };
    let picked = client_success(consumer.pick_upload(&selected, source), "native_only_upload_source_pick");
    let request = WorkspaceTransferUploadRequest { workspace_id: workspace.into(), parent_ref: entry.entry_ref,
        picker_item_ref: picked.reference, name: name.into(), operation_id: ipc::random_hex(16).unwrap() };
    request.validate().unwrap();
    request
}

fn wait_for_original_upload(thin: &client::OwnedClient, workspace: &str,
    identity: &yichen_contracts::UnifiedTransferIdentity) -> yichen_contracts::WorkspaceTransferTaskView {
    let deadline = Instant::now() + Duration::from_secs(75);
    loop {
        if let Ok(task) = thin.client.transfer_query(&thin.selected(workspace), WorkspaceTransferTaskRequest {
            workspace_id: workspace.into(), identity: identity.clone() })
            && task.task.state == UnifiedTransferState::Completed { return task; }
        assert!(Instant::now() < deadline, "normal maintenance must resume the original upload without a pick or upload API replay");
        thread::sleep(Duration::from_millis(250));
    }
}

#[test]
#[ignore = "HOLD: SQL-qualified fixture-level only, not real native-root admission, normal Host/A1 or actual cold-recovery acceptance; no execution until a legally admitted fixture is available"]
fn real_thin_upload_cold_source_checkpoint_keeps_original_task_and_rejects_replaced_source() {
    let started = Instant::now();
    let registrations = RegistrationInputs::new();
    let (workspace, runtime_path, program) = file_projection_fixture::preflight();
    let manifest: Value = serde_json::from_slice(&fs::read(program.join("runtime/file-worker/file-worker-manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["build"]["protocol_version"], FILE_WORKER_PROTOCOL_VERSION);
    let approved = workspace.join(".validation/component-consumer-20261009");
    fs::create_dir_all(&approved).unwrap();
    let root = approved.join(format!("actual-thin-upload-source-{}", ipc::random_hex(16).unwrap()));
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    assert_eq!(root.parent(), Some(approved.canonicalize().unwrap().as_path()));
    println!("R4 owned thin source checkpoint root={} total_budget_ms=180000", root.display());
    let mut host = NativeApp::with_file_worker(&root.join("host-data"), &runtime_path, "source-host", "a", &program);
    let mut issuer = NativeApp::with_file_worker(&root.join("issuer-data"), &runtime_path, "source-issuer", "b", &program);
    let (initialized, context) = start_host(&host, &root);
    let owner = TrustedLocalOwnerContext::from_trusted_host(initialized.workspace.workspace_id.clone(),
        host.scope.native.owner_person_id.clone(), host.scope.native.device_id.clone()).unwrap();
    let authorization = PostgresServerAuthorizationStore::new(host.app.state::<DesktopPostgresState>()
        .connect_primary_server_database(&host.app.state::<DesktopIdentityState>()).unwrap(),
        ServerAuthorizationCatalog::new(vec![], vec![]).unwrap());
    authorization.initialize(&owner, &ipc::random_hex(16).unwrap(), &ipc::random_hex(16).unwrap(), ipc::unix_time_ms().unwrap()).unwrap();
    let (known, _, _) = bootstrap::join_with_page(&host, &issuer, &initialized, &context, &registrations);
    let member = known.member_card.as_ref().unwrap().claims.member_id.clone();
    let target = initialized.workspace.workspace_id.clone();
    let files = root.join("host-published-files"); fs::create_dir(&files).unwrap();
    let shared = original_setup::shared_root(&host, &issuer, &initialized, &authorization, &owner, &files, &member);
    let sources = root.join("thin-picked-sources"); fs::create_dir(&sources).unwrap();
    let bytes = vec![0x5a_u8; 131_089];
    let changed_bytes = vec![0x31_u8; 65_549];
    fs::write(sources.join("original.bin"), &bytes).unwrap();
    fs::write(sources.join("changed.bin"), &changed_bytes).unwrap();
    fs::write(sources.join("healthy.bin"), b"later original task").unwrap();
    let public_identity = issuer.app.state::<DesktopIdentityState>().with_current_interconnect_material(&issuer.scope,
        |identity, _, _| Ok(identity.identity().clone())).unwrap();
    let passphrase = "source-issuer isolated formal identity passphrase";
    let mut thin = client::OwnedClient::import(&root.join("thin-data"),
        &issuer.scope.profile.paths().identity_directory().join("formal.yid"), "source-issuer", passphrase, &public_identity);
    let invitation = yichen_interconnect::encode_invitation_code(&WorkspaceInvitation::Server {
        server_license: initialized.license.clone() }).unwrap();
    assert_eq!(thin.login(&invitation, registrations.password_authentication()), target);
    let config = FileWorkerConfig::production_from_program_root(&program).unwrap();
    let consumer = OwnedWorkspaceFileConsumer::new(thin.client.clone(), &root, config.clone()).unwrap();
    let original_request = upload_request(&thin, &consumer, &target, &shared, &sources.join("original.bin"), "original-result.bin");
    let transfer_runtime = context.transfer_runtime.get().unwrap().as_ref().unwrap();
    let (intake_gate, _entered, mut released) = FileConsumerTestGate::new(&original_request.operation_id, None);
    released.release();
    transfer_runtime.set_initial_ticket_gate(intake_gate.clone());
    consumer.stop_upload_after_verified_for_fixture(&original_request.operation_id, 1).unwrap();
    assert_eq!(consumer.upload(&thin.selected(&target), original_request.clone()).err().unwrap().code(),
        "owned_fixture.upload_after_verified");
    let before = consumer.upload_source_snapshot(&thin.selected(&target), &original_request).unwrap();
    assert!(before.dispatched && before.descriptor.is_some() && !before.finish_dispatched && before.receipt.is_none());
    assert_eq!(before.verified_offsets, [0]);
    assert_eq!(before.verified_bytes, 65_536);
    let journal = host.app.state::<DesktopPostgresState>().transfers_for_workspace(host.scope.profile.workspace_database_key()).unwrap();
    let original = journal.canonical_task(&before.identity).unwrap().unwrap();
    assert_eq!(Some(original.accepted_sequence), before.accepted_sequence);
    assert_eq!(original.progress.verified_bytes, before.verified_bytes);
    assert!(!files.join(&original_request.name).exists());
    let original_stage = original.staging_id.clone();
    let original_person = thin.person.clone(); let original_device = thin.device.clone();
    drop(consumer);
    thin.restart(passphrase, &target);
    assert_eq!(thin.person, original_person); assert_eq!(thin.device, original_device);
    // No picker, facade native IO or upload request is replayed after restart.
    // This is the normal shell maintenance entry, including its native bootstrap.
    let maintenance = thin.client.start_maintenance(yichen_remote_client::ReceiverMaintenanceConfig::from_trusted_program_root(&program)
        .unwrap()).unwrap();
    let completed = wait_for_original_upload(&thin, &target, &before.identity);
    assert_eq!(completed.task.identity, before.identity); assert_eq!(completed.task.state, UnifiedTransferState::Completed);
    assert_eq!(completed.task.accepted_sequence, original.accepted_sequence);
    let completed_fact = journal.canonical_task(&before.identity).unwrap().unwrap();
    assert_eq!(completed_fact.staging_id, original_stage);
    assert_eq!(completed_fact.descriptor, original.descriptor);
    assert_eq!(intake_gate.count(None), 1, "cold recovery never sends Enqueue again");
    assert_eq!(fs::read(files.join(&original_request.name)).unwrap(), bytes);
    assert_eq!(fs::read(sources.join("original.bin")).unwrap(), bytes);
    let consumer = OwnedWorkspaceFileConsumer::new(thin.client.clone(), &root, config.clone()).unwrap();
    let receipt = consumer.upload_source_snapshot(&thin.selected(&target), &original_request).unwrap();
    assert_eq!(receipt.record_id, before.record_id); assert_eq!(receipt.source_fingerprint, before.source_fingerprint);
    assert_eq!(receipt.descriptor, before.descriptor); assert_eq!(receipt.verified_offsets.first(), Some(&0));
    assert!(receipt.finish_dispatched && receipt.receipt.is_some());
    drop(consumer);
    maintenance.stop();
    thin.restart(passphrase, &target);
    let consumer = OwnedWorkspaceFileConsumer::new(thin.client.clone(), &root, config.clone()).unwrap();

    let changed_request = upload_request(&thin, &consumer, &target, &shared, &sources.join("changed.bin"), "changed-result.bin");
    consumer.stop_upload_after_verified_for_fixture(&changed_request.operation_id, 1).unwrap();
    assert_eq!(consumer.upload(&thin.selected(&target), changed_request.clone()).err().unwrap().code(), "owned_fixture.upload_after_verified");
    let changed_original = consumer.upload_source_snapshot(&thin.selected(&target), &changed_request).unwrap();
    let changed_task = journal.canonical_task(&changed_original.identity).unwrap().unwrap();
    drop(consumer);
    thin.restart(passphrase, &target);
    let source_path = sources.join("changed.bin"); let retained_path = sources.join("changed-original-kept.bin");
    assert!(source_path.starts_with(&root) && retained_path.starts_with(&root));
    fs::rename(&source_path, &retained_path).unwrap();
    fs::write(&source_path, &changed_bytes).unwrap();
    let consumer = OwnedWorkspaceFileConsumer::new(thin.client.clone(), &root, config).unwrap();
    let maintenance = thin.client.start_maintenance(yichen_remote_client::ReceiverMaintenanceConfig::from_trusted_program_root(&program)
        .unwrap()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(75);
    loop {
        if consumer.transfer_feedback_for_fixture().unwrap().iter().any(|code| code == "transfer.conflict") { break; }
        assert!(Instant::now() < deadline, "normal maintenance must report the replaced original native source");
        thread::sleep(Duration::from_millis(250));
    }
    let still_original = journal.canonical_task(&changed_original.identity).unwrap().unwrap();
    assert_eq!(still_original.descriptor, changed_task.descriptor); assert_eq!(still_original.staging_id, changed_task.staging_id);
    assert_eq!(still_original.accepted_sequence, changed_task.accepted_sequence);
    assert_eq!(still_original.progress.verified_bytes, changed_task.progress.verified_bytes);
    assert!(!files.join(&changed_request.name).exists());
    assert_eq!(fs::read(&retained_path).unwrap(), changed_bytes);
    assert_eq!(fs::read(&source_path).unwrap(), changed_bytes, "same bytes at another native entity are not the original source");
    let healthy_request = upload_request(&thin, &consumer, &target, &shared, &sources.join("healthy.bin"), "healthy-result.bin");
    let healthy = client_success(consumer.upload(&thin.selected(&target), healthy_request.clone()), "later_upload_is_not_blocked_by_inactive_cold_source");
    assert_eq!(healthy.task.state, UnifiedTransferState::Completed);
    let original_tasks = journal.shared_canonical_tasks(&target, 0, 128).unwrap();
    assert_eq!(original_tasks.iter().filter(|task| [original_request.operation_id.as_str(), changed_request.operation_id.as_str(),
        healthy_request.operation_id.as_str()].contains(&task.descriptor.identity.idempotency_key.as_str())).count(), 3);
    let confirmed = client_success(thin.client.transfer_query(&thin.selected(&target), WorkspaceTransferTaskRequest {
        workspace_id: target, identity: before.identity.clone() }), "query_original_receipt_after_second_cold_reopen");
    assert_eq!(confirmed.receipt, completed.receipt);
    drop(consumer); maintenance.stop(); thin.finish(); drop(journal); drop(authorization); drop(context);
    issuer.finish(); host.finish();
    assert!(started.elapsed() < Duration::from_secs(180));
    fs::write(root.join("upload-source-recovery-results.json"), serde_json::to_vec_pretty(&json!({
        "passed":true, "normal_protocol":FILE_WORKER_PROTOCOL_VERSION, "driver":"original NativeUploadDriver",
        "evidence_scope":"SQL-qualified fixture-level only; not native root admission",
        "normal_host_a1_root_admission":false, "actual_cold_recovery_acceptance":false,
        "restart":"orderly native client and worker cold reopen; actual process crash not claimed",
        "original_identity":before.identity, "original_accepted_sequence":original.accepted_sequence,
        "original_stage_unchanged":true, "persisted_exact_ranges":before.verified_offsets,
        "same_native_source_reopened":true, "same_bytes_replaced_entity_rejected":true,
        "normal_maintenance_automatic_recovery":true, "explicit_upload_replay_after_restart":false,
        "later_healthy_upload":true, "provider_calls":0, "platform":"Windows owned fixture only"
    })).unwrap()).unwrap();
}
