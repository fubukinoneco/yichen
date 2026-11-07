use super::*;
use yichen_contracts::{LocalFileEffectState, WorkspaceConnectionState};
use yichen_local_files::DownloadPreparationState;
use yichen_transfer::{CanonicalTransferTerminalReason, core::CoreError};

pub(super) fn offline_exact_stage_after_real_network_deadline(host: &NativeApp, member: &NativeApp,
    known: &mut KnownWorkspaceConnection, context: &Arc<ServerHostContext>, request: &WorkspaceTransferDownloadRequest,
    destination: &Path, shared: &Path, source_path: &Path, bytes: &[u8], budget: &Budget) -> Value {
    let runtime = context.transfer_runtime.get().unwrap().as_ref().unwrap();
    let (gate, entered, mut release) = FileConsumerTestGate::new(&request.operation_id, Some(CHUNK as u64));
    runtime.set_file_read_gate(gate.clone());
    let accepted = download(member, request);
    entered.recv_timeout(budget.limit(Duration::from_secs(10))).expect("the expiry task reached its exact second-range response gate");
    let original = preparation(member, &request.operation_id);
    let mut first_loss = None;
    until(budget, Duration::from_secs(15), "real range network deadline persists continuous receiver loss", || {
        first_loss = lifecycle(member, &request.operation_id).first_disconnected_at_unix_ms;
        first_loss.is_some()
    });
    let first_loss = first_loss.unwrap();
    let workspaces = member.app.state::<crate::workspace_directory::DesktopWorkspaceState>();
    let mut offline = workspaces.list(&member.scope.native.personal_workspace_id).unwrap().entries.into_iter()
        .find(|entry| entry.workspace_id == known.workspace_id).unwrap();
    offline.connection_state = WorkspaceConnectionState::Disconnected;
    workspaces.remember_disconnected_workspace(&member.scope.native.personal_workspace_id, offline).unwrap();
    let binding = original_binding(member, &request.operation_id);
    assert!(commands::capture_existing_task(member.app.handle(), &binding).is_err(),
        "the accepted task cannot get network authority from an offline source projection");
    until(budget, Duration::from_secs(5), "timed-out native receiver worker is actually joined", || client_joined(member, &request.operation_id));
    release.release();
    until(budget, Duration::from_secs(10), "the delayed Host callback really returns", || {
        match runtime.fixture_task_idle(&accepted.task.identity) {
            Ok(idle) => idle,
            Err(CoreError::SourceUnavailable) => true,
            Err(error) => panic!("actual range idle observation failed: {error:?}"),
        }
    });

    // Only the receiver maintenance clock advances. Authentication/TLS/A1
    // remain at real UTC; this is not a system-clock or network modification.
    let retirement_now = first_loss.checked_add(yichen_transfer::core::DISCONNECTION_RETENTION_MS).unwrap();
    let state = member.app.state::<DesktopInterconnectState>();
    let _clock = state.file_transfers.fixture_maintenance_clock(retirement_now);
    state.file_transfers.fixture_due_now(&request.operation_id);
    clients::schedule(member.app.handle());
    let mut retired = None;
    until(budget, Duration::from_secs(15), "offline exact original stage deletion finishes and is actually joined", || {
        let current = lifecycle(member, &request.operation_id);
        let applied = current.state == DownloadPreparationState::Retired
            && current.receipt.as_ref().is_some_and(|receipt| receipt.state == LocalFileEffectState::Applied);
        if applied && client_joined(member, &request.operation_id) { retired = Some(current); true }
        else {
            // Conflict while an asynchronous close remains alive keeps this
            // same retirement ID. The normal actual-join owner may retry it.
            state.file_transfers.fixture_due_now(&request.operation_id);
            clients::schedule(member.app.handle());
            false
        }
    });
    let retired = retired.unwrap();
    assert_eq!(retired.staging_id, original.staging_id);
    assert_eq!(retired.original_operation_id, request.operation_id);
    assert_eq!(retired.first_disconnected_at_unix_ms, Some(first_loss));
    assert!(!retired.manually_paused);
    assert!(retired.retirement_operation_id.is_some());
    assert_eq!(state.file_transfers.fixture_execution(&request.operation_id), Some((false, false, true)),
        "expired work is no longer an active or scheduled client task");
    assert!(!destination.join(&request.name).exists(), "unfinished cache retirement never publishes a destination file");
    assert_eq!(fs::read(source_path).unwrap(), bytes);
    assert_eq!(fs::read(shared.join("uploaded.bin")).unwrap(), bytes);
    assert_eq!(fs::read(destination.join("downloaded.bin")).unwrap(), bytes);

    // The Host independently consumes its actual qualified range loss. A Host
    // download releases only the source: it cannot delete a client's disk.
    let journal = host.app.state::<DesktopPostgresState>().transfers_for_workspace(host.scope.profile.workspace_database_key()).unwrap();
    let mut host_loss = None;
    until(budget, Duration::from_secs(5), "Host consumes the returned original range loss", || {
        runtime.fixture_maintain_connections(ipc::unix_time_ms().unwrap()).unwrap();
        host_loss = journal.canonical_task(&accepted.task.identity).unwrap().unwrap().disconnected_at_unix_ms;
        host_loss.is_some()
    });
    let host_retirement_now = host_loss.unwrap().checked_add(yichen_transfer::core::DISCONNECTION_RETENTION_MS).unwrap();
    runtime.fixture_maintain_connections(host_retirement_now).unwrap();
    let expired = journal.canonical_task(&accepted.task.identity).unwrap().unwrap();
    assert_eq!(expired.progress.state, UnifiedTransferState::Failed);
    assert_eq!(expired.terminal_reason, Some(CanonicalTransferTerminalReason::DisconnectedExpired));
    assert!(expired.cache_retired_at_unix_ms.is_some());
    assert!(expired.receiver_acceptance.is_none() && expired.receipt.is_none());
    assert_eq!(expired.descriptor, original.descriptor.unwrap());
    drop(journal);
    let late = task(member.action(known, Action::Enqueue { request: binding.request.clone() }).unwrap());
    assert_eq!(late.identity, accepted.task.identity);
    assert_eq!(late.state, UnifiedTransferState::Failed);
    assert!(member.action(known, Action::Resume { identity: late.identity.clone(), expected_revision: late.revision }).is_err());
    assert!(member.action(known, Action::FinishUpload { identity: late.identity.clone(), expected_revision: late.revision }).is_err());
    assert_eq!(preparation(member, &request.operation_id).staging_id, original.staging_id);
    assert_eq!(lifecycle(member, &request.operation_id).retirement_operation_id, retired.retirement_operation_id);
    assert_eq!(gate.count(Some(0)), 1);
    json!({ "original_task": late.identity, "original_stage": retired.staging_id,
        "continuous_loss_at_unix_ms": first_loss, "maintenance_now_unix_ms": retirement_now,
        "retirement_effect_id": retired.retirement_operation_id,
        "retirement_receipt_state": retired.receipt.unwrap().state,
        "client_active": false, "host_terminal": late.state,
        "offline_proof": "current source projection unavailable; retirement does not query Host",
        "source_and_completed_destination_unchanged": true })
}
