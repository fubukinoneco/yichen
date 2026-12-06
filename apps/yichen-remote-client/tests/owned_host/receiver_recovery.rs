// Included only by the serialized Desktop owned Host fixture composition.
use super::*;
use yichen_contracts::{LocalFileDirectoryTarget, LocalFileEntryView, LocalFileEnterPublishedEntryRequest,
    LocalFileListRequest, LocalFilePublishedEntrySelector, WorkspaceTransferCancelDownloadRequest, WorkspaceTransferDownloadRequest,
    WorkspaceTransferTaskRequest};
use yichen_file_worker::{FileWorkerConfig, FILE_WORKER_PROTOCOL_VERSION};
use yichen_remote_client::{LocalFilesRead, LocalFilesResult, OwnedReceiverRecovery, ReceiverMaintenanceConfig,
    owned_workspace_file_consumer::OwnedWorkspaceFileConsumer};
use crate::interconnect_runtime::transfer_host_runtime::FileConsumerTestGate;

const ROOT_ID: &str = "thin-receiver-recovery-files";
mod original_setup {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/transfer_host_fixture/file_consumer/setup.rs"));
}

fn entries(thin: &client::OwnedClient, workspace: &str, target: &LocalFileDirectoryTarget) -> Vec<LocalFileEntryView> {
    let LocalFilesResult::EnterPublishedEntry { entry } = client_success(thin.client.read_local_files(&thin.selected(workspace),
        LocalFilesRead::EnterPublishedEntry { request: LocalFileEnterPublishedEntryRequest {
            selector: LocalFilePublishedEntrySelector::Directory { directory_anchor: target.directory_anchor.clone() } } }),
        "real_thin_published_directory") else { panic!("original public directory entry"); };
    let LocalFilesResult::List { page } = client_success(thin.client.read_local_files(&thin.selected(workspace),
        LocalFilesRead::List { request: LocalFileListRequest { directory_ref: entry.entry_ref, cursor: None, page_size: 16 } }),
        "real_thin_file_metadata") else { panic!("original bounded file metadata page"); };
    assert!(page.next_cursor.is_none());
    page.entries
}

fn request(thin: &client::OwnedClient, consumer: &OwnedWorkspaceFileConsumer, workspace: &str,
    entry: &LocalFileEntryView, destination: &Path, name: &str) -> WorkspaceTransferDownloadRequest {
    let selected = thin.selected(workspace);
    let picked = client_success(consumer.pick_download(&selected, &destination.join(name)), "original_thin_destination_pick");
    let request = WorkspaceTransferDownloadRequest { workspace_id: workspace.into(), entry_ref: entry.entry_ref.clone(),
        expected_revision: entry.revision.clone(), expected_total_bytes: entry.byte_length.unwrap(),
        destination_item_ref: picked.reference, destination_choice: None, name: name.into(), operation_id: ipc::random_hex(16).unwrap() };
    request.validate().unwrap();
    request
}

fn bounded_wait(started: Instant, timeout: Duration, description: &str, mut ready: impl FnMut() -> bool) {
    let remaining = Duration::from_secs(180).checked_sub(started.elapsed()).expect("receiver fixture total budget");
    let deadline = Instant::now() + remaining.min(timeout);
    while !ready() {
        assert!(Instant::now() < deadline, "receiver fixture timed out: {description}");
        thread::sleep(Duration::from_millis(250));
    }
}

#[test]
#[ignore = "serialized owned Wry/PG/normal worker/pinned loopback; real timer plus bounded production mechanism steps; no actual process crash, OS fault, large file or network share"]
fn real_thin_timer_recovers_original_enqueue_ack_loss_and_all_verified_without_commit_once() {
    let started = Instant::now();
    let registrations = RegistrationInputs::new();
    let (workspace, runtime, program) = file_projection_fixture::preflight();
    let manifest: Value = serde_json::from_slice(&fs::read(program.join("runtime/file-worker/file-worker-manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["build"]["protocol_version"], FILE_WORKER_PROTOCOL_VERSION);
    let approved = workspace.join(".validation/component-consumer-20261009");
    fs::create_dir_all(&approved).unwrap();
    let root = approved.join(format!("actual-thin-receiver-{}", ipc::random_hex(16).unwrap()));
    fs::create_dir(&root).unwrap();
    let root = root.canonicalize().unwrap();
    assert_eq!(root.parent(), Some(approved.canonicalize().unwrap().as_path()));
    println!("T25 owned receiver recovery root={} total_budget_ms=180000", root.display());
    let mut host = NativeApp::with_file_worker(&root.join("host-data"), &runtime, "receiver-host", "a", &program);
    let mut issuer = NativeApp::with_file_worker(&root.join("issuer-data"), &runtime, "receiver-issuer", "b", &program);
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
    let files = root.join("shared-files"); fs::create_dir(&files).unwrap();
    let shared = original_setup::shared_root(&host, &issuer, &initialized, &authorization, &owner, &files, &member);
    let ack_bytes = b"original-ack-loss-contents".to_vec();
    let all_bytes = vec![0x5a_u8; 16_403];
    let healthy_bytes = b"later-task-keeps-working".to_vec();
    fs::write(files.join("ack.bin"), &ack_bytes).unwrap();
    fs::write(files.join("all.bin"), &all_bytes).unwrap();
    fs::write(files.join("healthy.bin"), &healthy_bytes).unwrap();
    let destinations = root.join("destinations"); fs::create_dir(&destinations).unwrap();
    let public_identity = issuer.app.state::<DesktopIdentityState>().with_current_interconnect_material(&issuer.scope,
        |identity, _, _| Ok(identity.identity().clone())).unwrap();
    let passphrase = "receiver-issuer isolated formal identity passphrase";
    let mut thin = client::OwnedClient::import(&root.join("thin-data"),
        &issuer.scope.profile.paths().identity_directory().join("formal.yid"), "receiver-issuer", passphrase, &public_identity);
    let invitation = yichen_interconnect::encode_invitation_code(&WorkspaceInvitation::Server {
        server_license: initialized.license.clone() }).unwrap();
    assert_eq!(thin.login(&invitation, registrations.password_authentication()), target);
    let worker_config = FileWorkerConfig::production_from_program_root(&program).unwrap();
    let maintenance_config = ReceiverMaintenanceConfig::from_trusted_program_root(&program).unwrap();
    let consumer = OwnedWorkspaceFileConsumer::new(thin.client.clone(), &root, worker_config.clone()).unwrap();
    let recovery = OwnedReceiverRecovery::new(thin.client.clone(), &root).unwrap();
    let entries = entries(&thin, &target, &shared);
    let source = |name: &str| entries.iter().find(|entry| entry.display_name == name).unwrap();
    let ack = request(&thin, &consumer, &target, source("ack.bin"), &destinations, "ack-result.bin");
    let runtime = context.transfer_runtime.get().unwrap().as_ref().unwrap();
    let (ack_gate, entered, mut release) = FileConsumerTestGate::new(&ack.operation_id, None);
    runtime.set_initial_ticket_gate(ack_gate.clone());
    let error = thread::scope(|threads| {
        let selected = thin.selected(&target);
        let sending_consumer = &consumer;
        let sending_request = ack.clone();
        let sending = threads.spawn(move || sending_consumer.download(&selected, sending_request));
        entered.recv_timeout(Duration::from_secs(15)).expect("Host original intake reached its pre-ticket reply boundary");
        let error = sending.join().unwrap().err().expect("original actual wire deadline loses first acknowledgement");
        release.release();
        error
    });
    assert_eq!(error.code(), "remote.mutation_effect_uncertain");
    let original = recovery.snapshot(&thin.selected(&target), &ack.operation_id).unwrap();
    assert!(!original.bound && original.verified_offsets.is_empty() && !original.commit_intent && !original.dispatched);
    assert!(!destinations.join(&ack.name).exists());
    let journal = host.app.state::<DesktopPostgresState>().transfers_for_workspace(host.scope.profile.workspace_database_key()).unwrap();
    let accepted = journal.canonical_task_by_operation(&original.identity).unwrap().unwrap();
    let accepted_sequence = accepted.accepted_sequence;
    let host_stage = accepted.staging_id;
    client_success(thin.client.keepalive_once(&target), "actual_reconnect_after_ack_loss");
    let maintenance = thin.client.start_maintenance(maintenance_config.clone()).unwrap();
    bounded_wait(started, Duration::from_secs(25), "normal existing timer recovers descriptor=None EnqueueIntent", ||
        recovery.snapshot(&thin.selected(&target), &ack.operation_id).is_ok_and(|record| record.confirmed));
    let done = client_success(thin.client.transfer_query(&thin.selected(&target), WorkspaceTransferTaskRequest {
        workspace_id: target.clone(), identity: original.identity.clone() }), "query_same_original_ack_loss_task");
    assert_eq!(done.task.state, UnifiedTransferState::Completed);
    assert_eq!(done.task.accepted_sequence, accepted_sequence);
    let after = journal.canonical_task(&original.identity).unwrap().unwrap();
    assert_eq!(after.staging_id, host_stage);
    assert_eq!(ack_gate.count(None), 1, "automatic recovery Query did not repeat Enqueue or create another prepared source");
    assert_eq!(fs::read(destinations.join(&ack.name)).unwrap(), ack_bytes);

    let scarce = request(&thin, &consumer, &target, source("all.bin"), &destinations, "capacity-result.bin");
    let ceiling = recovery.arm_capacity_ceiling(&scarce.operation_id, 0);
    assert_eq!(consumer.download(&thin.selected(&target), scarce.clone()).err().unwrap().code(),
        "transfer.storage_insufficient");
    assert_eq!(ceiling.observations(), 1, "simulated scarcity is applied after a real held-cap native query");
    let scarce_original = recovery.snapshot(&thin.selected(&target), &scarce.operation_id).unwrap();
    assert!(scarce_original.bound && scarce_original.verified_offsets.is_empty());
    assert!(!scarce_original.commit_intent && !scarce_original.dispatched && !scarce_original.receipt);
    assert!(scarce_original.auto_resume_failed_session_sha256.is_none(), "preflight refusal is not a failed body scan");
    assert!(!destinations.join(&scarce.name).exists());
    let scarce_task = journal.canonical_task(&scarce_original.identity).unwrap().unwrap();
    client_success(thin.client.keepalive_once(&target), "capacity_refusal_is_not_workspace_connection_loss");
    let mut skip = 0;
    let mut scarce_selected = false;
    for _ in 0..8 {
        let step = recovery.maintain_once(skip).unwrap();
        if step.selected_operation.as_deref() == Some(scarce.operation_id.as_str()) {
            scarce_selected = true;
            assert_eq!(step.outcome_code.as_deref(), Some("transfer.storage_insufficient"));
        }
        match step.next_skip { Some(next) => { assert!(next > skip); skip = next; }, None => break }
    }
    assert!(scarce_selected);
    assert!(recovery.snapshot(&thin.selected(&target), &scarce.operation_id).unwrap().auto_resume_failed_session_sha256.is_none());
    let capacity_healthy = request(&thin, &consumer, &target, source("healthy.bin"), &destinations, "capacity-healthy-result.bin");
    let capacity_done = client_success(consumer.download(&thin.selected(&target), capacity_healthy.clone()),
        "healthy_original_receiver_after_capacity_refusal");
    assert_eq!(capacity_done.task.state, UnifiedTransferState::Completed);
    assert_eq!(fs::read(destinations.join(&capacity_healthy.name)).unwrap(), healthy_bytes);
    ceiling.release();
    let mut skip = 0;
    let mut scarce_resumed = false;
    for _ in 0..8 {
        let step = recovery.maintain_once(skip).unwrap();
        if step.selected_operation.as_deref() == Some(scarce.operation_id.as_str()) {
            scarce_resumed = true;
            assert!(step.outcome_code.is_none());
        }
        match step.next_skip { Some(next) => { assert!(next > skip); skip = next; }, None => break }
    }
    assert!(scarce_resumed);
    let resumed = recovery.snapshot(&thin.selected(&target), &scarce.operation_id).unwrap();
    assert!(resumed.confirmed && resumed.identity == scarce_original.identity && resumed.record_id == scarce_original.record_id);
    let current_scarce = journal.canonical_task(&scarce_original.identity).unwrap().unwrap();
    assert_eq!(current_scarce.accepted_sequence, scarce_task.accepted_sequence);
    assert_eq!(current_scarce.staging_id, scarce_task.staging_id);
    assert_eq!(fs::read(destinations.join(&scarce.name)).unwrap(), all_bytes);

    let all = request(&thin, &consumer, &target, source("all.bin"), &destinations, "all-result.bin");
    let body_gate = recovery.arm_before_commit(&all.operation_id, 2);
    let (range_gate, _unused_entered, _unused_release) = FileConsumerTestGate::new(&all.operation_id, None);
    runtime.set_file_read_gate(range_gate.clone());
    let error = consumer.download(&thin.selected(&target), all.clone()).err().unwrap();
    assert_eq!(error.code(), "owned_fixture.receiver_before_commit");
    let complete_bytes = recovery.snapshot(&thin.selected(&target), &all.operation_id).unwrap();
    assert!(complete_bytes.bound && complete_bytes.verified_bytes == all_bytes.len() as u64);
    assert!(!complete_bytes.commit_intent && !complete_bytes.acceptance && !complete_bytes.dispatched && !complete_bytes.receipt);
    assert_eq!(body_gate.visits(), 1);
    let ranges_before = range_gate.count(Some(0));
    assert_eq!(ranges_before, 1);
    client_success(thin.client.keepalive_once(&target), "actual_control_alive_does_not_clear_failed_body_guard");
    let mut skip = 0;
    let mut all_verified_selected = false;
    for _ in 0..8 {
        let step = recovery.maintain_once(skip).unwrap();
        if step.selected_operation.as_deref() == Some(all.operation_id.as_str()) {
            all_verified_selected = true;
            assert_eq!(step.outcome_code.as_deref(), Some("owned_fixture.receiver_before_commit"));
        }
        match step.next_skip { Some(next) => { assert!(next > skip); skip = next; }, None => break }
    }
    assert!(all_verified_selected, "the production page includes allbytes/noCommitIntent, not only missing-byte records");
    assert!(recovery.snapshot(&thin.selected(&target), &all.operation_id).unwrap().auto_resume_failed_session_sha256.is_some());
    assert_eq!(body_gate.visits(), 2, "actual restored receiver reached the same pre-commit boundary once");
    assert_eq!(range_gate.count(Some(0)), ranges_before, "all bytes verified needs no binary refetch");
    assert!(!destinations.join(&all.name).exists());

    // Additional mechanism turns call the real production entry under the
    // same session, rather than shortening its sixty-second timer for a test.
    let mut skip = 0;
    let mut suppressed_selected = false;
    for _ in 0..8 {
        let step = recovery.maintain_once(skip).unwrap();
        if step.selected_operation.as_deref() == Some(all.operation_id.as_str()) {
            suppressed_selected = true;
            assert!(step.outcome_code.is_some());
        }
        match step.next_skip { Some(next) => { assert!(next > skip); skip = next; }, None => break }
    }
    assert!(suppressed_selected);
    assert_eq!(body_gate.visits(), 2, "same-session metadata retries did not repeat the restored-body pass");
    let corrupt = request(&thin, &consumer, &target, source("all.bin"), &destinations, "corrupt-result.bin");
    let corrupt_gate = recovery.arm_before_commit(&corrupt.operation_id, 1);
    assert_eq!(consumer.download(&thin.selected(&target), corrupt.clone()).err().unwrap().code(),
        "owned_fixture.receiver_before_commit");
    let corrupt_original = recovery.snapshot(&thin.selected(&target), &corrupt.operation_id).unwrap();
    assert_eq!(corrupt_original.verified_bytes, all_bytes.len() as u64);
    assert!(!corrupt_original.commit_intent && !corrupt_original.acceptance && !corrupt_original.dispatched && !corrupt_original.receipt);
    recovery.corrupt_verified_byte_for_fixture(&thin.selected(&target), &corrupt.operation_id).unwrap();
    client_success(thin.client.keepalive_once(&target), "actual_connection_does_not_repair_corrupted_verified_bytes");
    let mut skip = 0;
    let mut corrupt_selected = false;
    for _ in 0..8 {
        let step = recovery.maintain_once(skip).unwrap();
        if step.selected_operation.as_deref() == Some(corrupt.operation_id.as_str()) {
            corrupt_selected = true;
            assert_eq!(step.outcome_code.as_deref(), Some("transfer.receiver_data_corrupt"));
        }
        match step.next_skip { Some(next) => { assert!(next > skip); skip = next; }, None => break }
    }
    assert!(corrupt_selected);
    let corrupt_failed = recovery.snapshot(&thin.selected(&target), &corrupt.operation_id).unwrap();
    assert!(corrupt_failed.auto_resume_failed_session_sha256.is_some());
    assert!(!corrupt_failed.commit_intent && !corrupt_failed.acceptance && !corrupt_failed.dispatched && !corrupt_failed.receipt);
    assert!(!destinations.join(&corrupt.name).exists(), "a bad durable chunk is not partially published");
    assert_eq!(corrupt_gate.visits(), 1, "the real restore rejects damage before final verification or commit");
    let mut skip = 0;
    let mut corrupt_suppressed = false;
    for _ in 0..8 {
        let step = recovery.maintain_once(skip).unwrap();
        if step.selected_operation.as_deref() == Some(corrupt.operation_id.as_str()) {
            corrupt_suppressed = true;
            assert_eq!(step.outcome_code.as_deref(), Some("transfer.source_unavailable"));
        }
        match step.next_skip { Some(next) => { assert!(next > skip); skip = next; }, None => break }
    }
    assert!(corrupt_suppressed, "same-session retry stays Query-only instead of rescanning the corrupt body");
    let corrupt_status = client_success(thin.client.transfer_query(&thin.selected(&target), WorkspaceTransferTaskRequest {
        workspace_id: target.clone(), identity: corrupt_original.identity.clone() }), "inspect_same_corrupted_original_before_cancel");
    let cancelled = client_success(thin.client.transfer_cancel_download(&thin.selected(&target), WorkspaceTransferCancelDownloadRequest {
        workspace_id: target.clone(), identity: corrupt_original.identity.clone(), expected_revision: corrupt_status.task.revision }),
        "original_authenticated_cancel_without_replacement_operation");
    assert_eq!(cancelled.task.state, UnifiedTransferState::Cancelled);
    let healthy = request(&thin, &consumer, &target, source("healthy.bin"), &destinations, "healthy-result.bin");
    let healthy_done = client_success(consumer.download(&thin.selected(&target), healthy.clone()), "later_original_bulk_admission_after_failure");
    assert_eq!(healthy_done.task.state, UnifiedTransferState::Completed);
    assert_eq!(fs::read(destinations.join(&healthy.name)).unwrap(), healthy_bytes);
    assert!(!recovery.snapshot(&thin.selected(&target), &all.operation_id).unwrap().confirmed);

    let old_actor_session = {
        let mut observer = host.app.state::<DesktopPostgresState>()
            .connect_primary_server_database(&host.app.state::<DesktopIdentityState>()).unwrap();
        actual_session(&mut observer, &target, &member, &thin)
    };
    maintenance.stop();
    drop(consumer); drop(recovery);
    thin.restart(passphrase, &target);
    let new_actor_session = {
        let mut observer = host.app.state::<DesktopPostgresState>()
            .connect_primary_server_database(&host.app.state::<DesktopIdentityState>()).unwrap();
        actual_session(&mut observer, &target, &member, &thin)
    };
    assert_ne!(old_actor_session, new_actor_session, "the original authenticator actually issued a new session");
    let recovery = OwnedReceiverRecovery::new(thin.client.clone(), &root).unwrap();
    let new_gate = recovery.arm_before_commit(&all.operation_id, 0);
    // No foreground consumer/view reacquires NativeOwner after reopening.
    let maintenance = thin.client.start_maintenance(maintenance_config).unwrap();
    bounded_wait(started, Duration::from_secs(25), "new actual session permits one original allbytes recovery", ||
        recovery.snapshot(&thin.selected(&target), &all.operation_id).is_ok_and(|record| record.confirmed));
    let final_record = recovery.snapshot(&thin.selected(&target), &all.operation_id).unwrap();
    assert_eq!(final_record.identity, complete_bytes.identity);
    assert_eq!(final_record.record_id, complete_bytes.record_id);
    assert!(final_record.commit_intent && final_record.acceptance && final_record.dispatched && final_record.receipt && final_record.confirmed);
    assert_eq!(new_gate.visits(), 1);
    assert_eq!(range_gate.count(Some(0)), ranges_before, "restart preserves receiver receipts; sent counters are not coverage");
    assert_eq!(fs::read(destinations.join(&all.name)).unwrap(), all_bytes);
    assert_eq!(fs::read(destinations.join(&ack.name)).unwrap(), ack_bytes, "completed real user file is never stalled cleanup");
    assert_eq!(fs::read(files.join("all.bin")).unwrap(), all_bytes);
    let tasks = journal.shared_canonical_tasks(&target, 0, 128).unwrap();
    assert_eq!(tasks.iter().filter(|task| task.actor == after.actor &&
        [ack.operation_id.as_str(), scarce.operation_id.as_str(), capacity_healthy.operation_id.as_str(),
            all.operation_id.as_str(), corrupt.operation_id.as_str(), healthy.operation_id.as_str()]
            .contains(&task.descriptor.identity.idempotency_key.as_str())).count(), 6,
        "only the six original operations were admitted, never recovery replacements");
    assert!(!destinations.join(&corrupt.name).exists());
    maintenance.stop();
    drop(recovery); thin.finish(); drop(journal); drop(authorization); drop(context);
    issuer.finish(); host.finish();
    assert!(started.elapsed() < Duration::from_secs(180));
    fs::write(root.join("receiver-recovery-results.json"), serde_json::to_vec_pretty(&json!({
        "passed":true, "normal_protocol":FILE_WORKER_PROTOCOL_VERSION, "driver":"original thin native DownloadDriver",
        "timer":"original maintenance timer, unchanged sixty-second bounded record page",
        "ack_loss":"real canonical intake and lost original reply; Query only",
        "all_verified":"real durable chunks, exact-op stop before commit, no actual OS/process crash",
        "same_session_body_passes":1, "new_actual_session_recovery":true,
        "corrupt_verified":"one real owned-stage byte fault, typed readback rejection, no publish, original cancellation",
        "retirement":"separate exact native page/owned-entity fixture; not claimed by this network gate",
        "capacity":"real held-cap native query with exact-op simulated scarcity, bounded original resume and healthy later receive; not a physical full-disk or network-share gate"
    })).unwrap()).unwrap();
}
