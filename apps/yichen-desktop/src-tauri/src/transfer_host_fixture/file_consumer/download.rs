use super::*;

pub(super) fn loss_resume_with_later_healthy_task(_host: &NativeApp, member: &NativeApp,
    known: &mut KnownWorkspaceConnection, context: &Arc<ServerHostContext>,
    request: &WorkspaceTransferDownloadRequest, healthy_request: &WorkspaceTransferUploadRequest,
    destination: &Path, bytes: &[u8], healthy_bytes: &[u8], budget: &Budget) -> yichen_contracts::WorkspaceTransferTaskView {
    let runtime = context.transfer_runtime.get().unwrap().as_ref().unwrap();
    let (gate, entered, mut release) = FileConsumerTestGate::new(&request.operation_id, Some(CHUNK as u64));
    runtime.set_file_read_gate(gate.clone());
    let accepted = download(member, request);
    entered.recv_timeout(budget.limit(Duration::from_secs(15))).expect("the second actual range reached its bounded response gate");
    assert_eq!(gate.count(Some(0)), 1, "the first range actually reached the Host");
    let stage = preparation(member, &request.operation_id);
    assert_eq!(stage.descriptor.as_ref().unwrap().identity, accepted.task.identity);
    assert!(stage.commit_reservation.is_none());

    // Admit the later task while the selected source is still remote. Changing
    // only the displayed workspace afterwards must not stop accepted workers.
    let healthy = upload(member, healthy_request);
    member.app.state::<crate::workspace_directory::DesktopWorkspaceState>().switch(
        &member.scope.native.personal_workspace_id, &member.scope.native.personal_workspace_id).unwrap();
    assert!(commands::capture(member.app.handle(), &known.workspace_id).is_err(), "new UI admission remains selected-view bound");
    assert!(commands::capture_existing_task(member.app.handle(),
        &original_binding(member, &request.operation_id)).is_ok(), "only the durable accepted task retains its source scope");
    until(budget, Duration::from_secs(16), "a healthy later task completes beside an unreturned old range", || {
        current_original(member, known, &healthy.task.identity).state == UnifiedTransferState::Completed
    });
    assert!(!runtime.fixture_task_idle(&accepted.task.identity).unwrap(),
        "the healthy task completed before the original delayed callback returned");
    member.app.state::<crate::workspace_directory::DesktopWorkspaceState>().switch(
        &member.scope.native.personal_workspace_id, &known.workspace_id).unwrap();
    assert_completed(member, &healthy.task.identity, healthy_bytes, budget);
    assert!(lifecycle(member, &request.operation_id).first_disconnected_at_unix_ms.is_some(),
        "the real response deadline persisted this receiver's network-loss clock");
    release.release();
    let completed = assert_completed(member, &accepted.task.identity, bytes, budget);
    assert_eq!(completed.task.identity, accepted.task.identity);
    assert_eq!(completed.task.accepted_sequence, accepted.task.accepted_sequence);
    assert_eq!(preparation(member, &request.operation_id).staging_id, stage.staging_id);
    assert_eq!(gate.count(Some(0)), 1, "resume skips only the receiver's actual synced first-range proof");
    assert!(gate.count(Some(CHUNK as u64)) >= 2, "the interrupted range was actually reread under the original task");
    assert_eq!(fs::read(destination.join(&request.name)).unwrap(), bytes);
    let lifecycle = lifecycle(member, &request.operation_id);
    assert!(lifecycle.first_disconnected_at_unix_ms.is_none(), "real synced progress cleared the continuous loss clock");
    assert!(!lifecycle.manually_paused);
    completed
}

pub(super) fn same_operation_keeps_destination(member: &NativeApp,
    request: &WorkspaceTransferDownloadRequest, completed: &yichen_contracts::WorkspaceTransferTaskView,
    other_destination: &str, budget: &Budget) {
    until(budget, Duration::from_secs(5), "completed download worker is actually joined", || client_joined(member, &request.operation_id));
    let original = preparation(member, &request.operation_id);
    let repeated = download(member, request);
    assert_eq!(repeated.task.identity, completed.task.identity);
    assert_eq!(repeated.task.state, UnifiedTransferState::Completed);
    until(budget, Duration::from_secs(5), "same-operation receipt-only worker is actually joined", || client_joined(member, &request.operation_id));
    let changed = WorkspaceTransferDownloadRequest { destination_item_ref: other_destination.into(), ..request.clone() };
    assert_eq!(commands::handle_download(member.app.handle(), test_command("workspace.transfer.download",
        "same op cannot silently select another directory", changed)).err(), Some("transfer.conflict"));
    let unchanged = preparation(member, &request.operation_id);
    assert_eq!(unchanged.staging_id, original.staging_id);
    assert_eq!(unchanged.descriptor, original.descriptor);
    assert_eq!(unchanged.state, original.state);
}

pub(super) fn manual_pause_is_not_network_recovery(_host: &NativeApp, member: &NativeApp,
    known: &mut KnownWorkspaceConnection, context: &Arc<ServerHostContext>, request: &WorkspaceTransferDownloadRequest, budget: &Budget) {
    let runtime = context.transfer_runtime.get().unwrap().as_ref().unwrap();
    let (gate, entered, mut release) = FileConsumerTestGate::new(&request.operation_id, Some(0));
    runtime.set_file_read_gate(gate);
    let accepted = download(member, request);
    entered.recv_timeout(budget.limit(Duration::from_secs(10))).expect("manual pause precedes this task's first actual source read");
    let current = current_original(member, known, &accepted.task.identity);
    let paused = task(member.action(known, Action::Pause { identity: accepted.task.identity.clone(),
        expected_revision: current.revision }).unwrap());
    assert_eq!(paused.state, UnifiedTransferState::Paused);
    release.release();
    until(budget, Duration::from_secs(15), "paused request's actual tail returns and is joined", || client_joined(member, &request.operation_id));
    // This is the original accepted task's read/query path, not a fresh task or
    // a Resume. It records the authoritative manual pause in its receiver row.
    let repeated = download(member, request);
    assert_eq!(repeated.task.identity, accepted.task.identity);
    assert_eq!(repeated.task.state, UnifiedTransferState::Paused);
    until(budget, Duration::from_secs(5), "manual-pause observation worker joins", || client_joined(member, &request.operation_id));
    let original = lifecycle(member, &request.operation_id);
    assert!(original.manually_paused);
    assert!(original.first_disconnected_at_unix_ms.is_none(), "manual pause does not manufacture network loss");
    let state = member.app.state::<DesktopInterconnectState>();
    let _clock = state.file_transfers.fixture_maintenance_clock(ipc::unix_time_ms().unwrap()
        + yichen_transfer::core::DISCONNECTION_RETENTION_MS);
    state.file_transfers.fixture_due_now(&request.operation_id);
    clients::schedule(member.app.handle());
    assert_eq!(state.file_transfers.fixture_execution(&request.operation_id), Some((false, false, false)));
    assert_eq!(lifecycle(member, &request.operation_id).state, original.state);
    assert_eq!(current_original(member, known, &accepted.task.identity).state, UnifiedTransferState::Paused);
}
