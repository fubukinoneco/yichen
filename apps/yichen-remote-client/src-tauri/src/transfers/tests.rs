use serde_json::json;
use yichen_contracts::{ErrorCategory, ErrorEnvelope, ErrorSeverity, Retryability,
    TransferTaskCategory, TransferTaskStatus, UnifiedTransferIdentity, UnifiedTransferState};

use super::*;

fn identity() -> UnifiedTransferIdentity {
    UnifiedTransferIdentity { protocol_version: 1, source_id: "3".repeat(32), transfer_id: "7".repeat(32),
        idempotency_key: "8".repeat(64) }
}

fn view() -> WorkspaceTransferTaskView {
    WorkspaceTransferTaskView { workspace_id: "3".repeat(32), receipt: None,
        task: TransferTaskStatus { identity: identity(), category: TransferTaskCategory::File,
            direction: TransferDirection::Download, state: UnifiedTransferState::Paused,
            total_bytes: 20, verified_bytes: 10, sent_bytes: 10, accepted_sequence: 1,
            revision: 2, display_name: None, owner: None, can_cancel: true, error: None } }
}

#[test]
fn thin_transfer_surface_accepts_only_original_source_task_and_current_download_cancel() {
    let original = view();
    let request = WorkspaceTransferCancelDownloadRequest { workspace_id: original.workspace_id.clone(),
        identity: original.task.identity.clone(), expected_revision: original.task.revision };
    request.validate().unwrap();
    validate_cancel_download(&original, &request).unwrap();
    let mut wrong = original.clone(); wrong.workspace_id = "9".repeat(32);
    assert_eq!(validate_cancel_download(&wrong, &request), Err("remote.response_binding_invalid"));
    wrong = original.clone(); wrong.task.identity.transfer_id = "9".repeat(32);
    assert_eq!(validate_cancel_download(&wrong, &request), Err("remote.response_binding_invalid"));
    wrong = original.clone(); wrong.task.direction = TransferDirection::Upload;
    assert_eq!(validate_cancel_download(&wrong, &request), Err("transfer.denied"));
    wrong = original.clone(); wrong.task.can_cancel = false;
    assert_eq!(validate_cancel_download(&wrong, &request), Err("transfer.denied"));
    wrong = original; wrong.task.revision += 1;
    assert_eq!(validate_cancel_download(&wrong, &request), Err("transfer.conflict"));
    let selection = SourceSelection { scope_epoch: "synthetic-epoch".into(), workspace_id: request.workspace_id,
        source_revision: "1".repeat(32) };
    assert!(check_workspace(&selection, &selection.workspace_id).is_ok());
    assert_eq!(check_workspace(&selection, &"9".repeat(32)), Err("remote.request_context_changed"));

    for input in [json!({"workspace_id":selection.workspace_id,"identity":identity(),"path":"private-canary"}),
        json!({"workspace_id":selection.workspace_id,"identity":identity(),"session_id":"1".repeat(32)}),
        json!({"workspace_id":selection.workspace_id,"identity":identity(),"ticket":"private-canary"})] {
        assert!(serde_json::from_value::<WorkspaceTransferTaskRequest>(input).is_err());
    }
    assert!(WorkspaceTransferQueueRequest { workspace_id: selection.workspace_id, after_sequence: 0, limit: 0 }
        .validate().is_err());
}

#[test]
fn thin_sent_transfer_failures_require_verified_remote_result_and_never_claim_local_failure_is_no_effect() {
    let denied = ErrorEnvelope::new("transfer.denied", ErrorCategory::Authorization,
        "error.transfer.denied", Retryability::Never, ErrorSeverity::Error, "1".repeat(32)).unwrap();
    let result = verified_mutation_result::<()>(Err(ClientError::Remote(Box::new(denied.clone()))));
    assert!(matches!(result, Err(ClientError::Remote(error)) if *error == denied));
    let mut invalid = denied; invalid.trace_id.clear();
    let other = ErrorEnvelope::new("remote.response_binding_invalid", ErrorCategory::Validation,
        "error.remote.response_binding_invalid", Retryability::Never, ErrorSeverity::Error, "1".repeat(32)).unwrap();
    for error in [ClientError::from("transfer.denied"), ClientError::from("transfer.conflict"),
        ClientError::from("remote.request_send_failed"), ClientError::from("remote.response_invalid"),
        ClientError::from("remote.request_context_changed"), ClientError::from("client.state_unavailable"),
        ClientError::Remote(Box::new(invalid)), ClientError::Remote(Box::new(other))] {
        assert_eq!(verified_mutation_result::<()>(Err(error)).unwrap_err().code(), "remote.mutation_effect_uncertain");
    }
    assert!(verified_mutation_result(Ok(())).is_ok());
}

#[test]
fn transfer_complete_projection_requires_actual_receipt_not_progress_or_renderer_claim() {
    let mut completed = view().task;
    completed.state = UnifiedTransferState::Completed;
    completed.verified_bytes = completed.total_bytes;
    completed.can_cancel = false;
    let workspace_id = completed.identity.source_id.clone();
    assert_eq!(transfer_task_view(&workspace_id, Response::Task {
        task: completed, acceptance: None, receipt: None }).err(), Some("remote.response_binding_invalid"));
    let original = view();
    assert!(WorkspaceTransferTaskRequest { workspace_id: "9".repeat(32), identity: original.task.identity }
        .validate().is_err());
}

#[test]
fn thin_transfer_dependency_exposes_original_scheduler_without_host_domain() {
    use yichen_transfer::shared_scheduler::SharedTransferScheduler;
    let scheduler = SharedTransferScheduler::new(yichen_transfer::scheduler::SchedulerLimits::default()).unwrap();
    assert_eq!(scheduler.snapshot().unwrap().ready_and_active_quanta, 0);
}
