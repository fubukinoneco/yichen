use super::*;
use yichen_contracts::{LocalFileDirectoryCatalogState, LocalFileEffectState, LocalFileListPage};
use yichen_interconnect::binary_data::BinaryDataError;

pub(super) fn original_range_rejects_moved_directory(host: &NativeApp, member: &NativeApp,
    known: &mut KnownWorkspaceConnection, context: &Arc<ServerHostContext>, shared: &Path,
    parent: &LocalFileEntryView, destination_ref: &str, destination: &Path, operation: &str,
    bytes: &[u8], budget: &Budget) -> Value {
    let source = shared.join("moving-source");
    let moved = shared.join("moved-source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("location.bin"), bytes).unwrap();
    let domain = captured_owner_domain(host.app.handle(), &host.scope).unwrap();
    let local_root = setup::owner_shared_directory(host, shared);
    let children = domain.manager.list(&domain.actor, &list_request(&local_root.entry_ref), ipc::unix_time_ms().unwrap()).unwrap();
    assert!(children.next_cursor.is_none(), "only this fixture's finite owned directory is inspected");
    let directory = children.entries.into_iter().find(|entry| entry.display_name == "moving-source").unwrap();
    let mut registration = setup::binding_request(&directory);
    registration.display_name = "Fixture relocating files".into();
    let binding_operation = registration.operation_id.clone();
    let receipt = tauri::async_runtime::block_on(crate::local_file_commands::local_files_register_directory_binding(
        host.app.handle().clone(), registration)).unwrap();
    assert_eq!(receipt.effect.state, LocalFileEffectState::Applied);
    assert_eq!(receipt.catalog_state, LocalFileDirectoryCatalogState::Confirmed);
    let original_effect = receipt.effect.clone();
    let original_anchor = receipt.target.unwrap().directory_anchor;
    let remote_directory = remote_root(member, known, &original_anchor);
    let entries: LocalFileListPage = file_read(member, known, file_service::LIST,
        serde_json::to_value(list_request(&remote_directory.entry_ref)).unwrap());
    let entry = entries.entries.into_iter().find(|entry| entry.display_name == "location.bin").unwrap();
    let request = download_request(known, &entry, destination_ref, operation, "location-rejected.bin", bytes.len());
    let runtime = context.transfer_runtime.get().unwrap().as_ref().unwrap();
    let (gate, entered, mut release) = FileConsumerTestGate::new(operation, Some(CHUNK as u64));
    runtime.set_file_read_gate(gate.clone());
    let accepted = download(member, &request);
    entered.recv_timeout(budget.limit(Duration::from_secs(10))).expect("the original task reached its second exact native range");
    assert_eq!(gate.read_result(0), Some(Ok(CHUNK)), "the first range was actually read before location change");
    let original_stage = preparation(member, operation);
    until(budget, Duration::from_secs(2), "the original first range is authoritatively recorded before location change", || {
        current_original(member, known, &accepted.task.identity).verified_bytes == CHUNK as u64
    });
    let before = current_original(member, known, &accepted.task.identity);
    assert_eq!(before.verified_bytes, CHUNK as u64);
    let (mut observer, extra_db) = host.app.state::<DesktopPostgresState>()
        .connect_local_file_owner_clients_for_scope(&host.scope).unwrap();
    drop(extra_db);
    let tickets = ticket_count(&mut observer, &accepted.task.identity);
    assert!(tickets > 0);
    // Both paths belong to this synthetic source. No domain mutation can
    // silently rewrite the admitted descriptor or retarget its original op.
    fs::rename(&source, &moved).unwrap();
    release.release();
    until(budget, Duration::from_secs(5), "the moved original range returns a real qualification failure", || {
        gate.read_result(CHUNK as u64).is_some()
    });
    let range_error = gate.read_result(CHUNK as u64).unwrap().unwrap_err();
    assert!(matches!(range_error, BinaryDataError::Conflict | BinaryDataError::Unauthorized
        | BinaryDataError::Revoked | BinaryDataError::Unavailable), "location rejection is not a transport interruption");
    until(budget, Duration::from_secs(5), "the exact rejected range and receiver tail really return", || {
        client_joined(member, operation) && runtime.fixture_task_idle(&accepted.task.identity).unwrap()
    });
    let after = current_original(member, known, &accepted.task.identity);
    assert_eq!(after.identity, before.identity);
    assert_eq!(after.accepted_sequence, before.accepted_sequence);
    assert_eq!(after.verified_bytes, before.verified_bytes, "no moved range was delivered or accepted");
    assert_ne!(after.state, UnifiedTransferState::Completed);
    let queried = query(member, &accepted.task.identity);
    assert!(queried.receipt.is_none());
    let after_stage = preparation(member, operation);
    assert_eq!(after_stage.staging_id, original_stage.staging_id);
    assert_eq!(after_stage.descriptor, original_stage.descriptor);
    assert!(after_stage.commit_reservation.is_none());
    assert!(!destination.join(&request.name).exists());
    assert!(lifecycle(member, operation).first_disconnected_at_unix_ms.is_none(),
        "current location invalidation does not start the twelve-hour network-loss clock");
    let renewed = member.action(known, Action::RenewTicket { identity: accepted.task.identity.clone() });
    assert!(renewed.is_err(), "the original op cannot mint a ticket for a silently retargeted location");
    assert_eq!(ticket_count(&mut observer, &accepted.task.identity), tickets);
    let old_binding = try_file_read::<LocalFileEntryView>(member, known, file_service::ENTER_PUBLISHED_ENTRY,
        serde_json::to_value(directory_request(&original_anchor)).unwrap());
    assert!(matches!(old_binding.as_ref().err().map(String::as_str),
        Some("local_files.stale_reference" | "local_files.unavailable" | "local_files.denied")),
        "the retired old location is not an entry authority");
    let fresh: LocalFileListPage = file_read(member, known, file_service::LIST,
        serde_json::to_value(list_request(&parent.entry_ref)).unwrap());
    let relocated = fresh.entries.into_iter().find(|entry| entry.display_name == "moved-source").unwrap();
    assert!(relocated.allowed_actions.contains(&yichen_contracts::ServerFileAction::List),
        "fresh discovery inherits the still-current parent rule, never the retired old location");
    let retired = domain.manager.lookup_directory_binding(&domain.actor, &binding_operation).unwrap().unwrap();
    assert_eq!(retired.effect, original_effect, "location retirement does not rewrite the original registration effect");
    assert_eq!(retired.catalog_state, LocalFileDirectoryCatalogState::Retired);
    assert!(retired.target.is_none(), "history is not a renewed current binding or an endless pending ACK");
    assert_eq!(fs::read(moved.join("location.bin")).unwrap(), bytes);
    let current = current_original(member, known, &accepted.task.identity);
    runtime.lose_next_cancel_ack(&current.identity).unwrap();
    assert_eq!(member.action(known, Action::Cancel { identity: current.identity.clone(),
        expected_revision: current.revision }).err(), Some("transfer.effect_uncertain"));
    let cancelled = query(member, &current.identity);
    assert_eq!(cancelled.task.state, UnifiedTransferState::Cancelled);
    assert_eq!(cancelled.task.revision, current.revision + 1);
    assert!(!cancelled.task.can_cancel && cancelled.receipt.is_none());
    let unrevoked = |observer: &mut postgres::Client| -> i64 {
        observer.query_one("SELECT count(*)::bigint FROM yichen_transfer.task_tickets
             WHERE source_id=$1 AND transfer_id=$2 AND NOT revoked",
            &[&current.identity.source_id, &current.identity.transfer_id]).unwrap().get(0)
    };
    assert!(unrevoked(&mut observer) > 0, "the missing readback prevented first-call cleanup");
    let retry = succeeded(commands::handle_cancel_download(member.app.handle(), test_command(
        "workspace.transfer.cancel_download", "read back the same original cancellation",
        yichen_contracts::WorkspaceTransferCancelDownloadRequest {
            workspace_id: current.identity.source_id.clone(), identity: current.identity.clone(),
            expected_revision: current.revision,
        })).unwrap(), "reconcile the original cancellation");
    assert_eq!(retry.task.identity, cancelled.task.identity);
    assert_eq!(retry.task.state, UnifiedTransferState::Cancelled);
    assert_eq!(retry.task.revision, cancelled.task.revision, "cleanup must not issue a second cancellation CAS");
    assert_eq!(unrevoked(&mut observer), 0);
    let io = runtime.fixture_task_io_snapshot(&current.identity).unwrap();
    assert!(io["handle_present"] == false || io["held_io"] == false);
    json!({ "identity": accepted.task.identity, "accepted_sequence": accepted.task.accepted_sequence,
        "verified_bytes_before_and_after": after.verified_bytes, "range_error": format!("{range_error:?}"),
        "new_tickets": 0, "original_receiver_stage_preserved": true, "receipt": false,
        "network_loss_clock": false, "retired_binding_rejected": true, "fresh_parent_rule": true })
}
