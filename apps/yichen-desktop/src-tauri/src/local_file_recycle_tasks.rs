//! Owner-local task projection of the existing file effects and purge items.
use tauri::{AppHandle, Manager};
use yichen_contracts::{StandardTaskAction, StandardTaskControlRequest, StandardTaskListRequest,
    StandardTaskProjection, StandardTaskReceiptProjection, StandardTaskReference, StandardTaskTypeDeclaration, TaskProgress,
    LocalFileEffectState};
use yichen_jobs::{LocalTaskOwnerScope, StandardTaskOwnerAdapter, StandardTaskProviderError,
    StandardTaskProviderPage, StandardTaskProviderRegistration};
use yichen_local_files::{FileError, LocalFileRecyclePurgeOutcome, LocalFileRecyclePurgeReceipt};
use crate::{auth::DesktopIdentityState, local_file_runtime::{CapturedLocalFileDomain, captured_owner_domain},
    standard_tasks::authenticated_task_owner};

pub(crate) const RECYCLE_TASK_PROVIDER: &str = "yichen.local_files";
pub(crate) const RECYCLE_TASK_TYPE: &str = "yichen.local_files.recycle_purge";
pub(crate) const RECYCLE_TASK_ADAPTER: &str = "local_files.recycle_purge.v1";

pub(crate) fn registration(app: &AppHandle) -> Option<StandardTaskProviderRegistration> {
    app.try_state::<crate::local_file_runtime::DesktopLocalFilesState>()?;
    Some(StandardTaskProviderRegistration { provider_id: RECYCLE_TASK_PROVIDER.into(), display_name: "App Recycle".into(),
        task_types: vec![StandardTaskTypeDeclaration { type_id: RECYCLE_TASK_TYPE.into(), type_version: 1,
            owner_adapter: RECYCLE_TASK_ADAPTER.into(), display_name: "Permanent Removal".into(),
            actions: vec![StandardTaskAction::Cancel] }] })
}

pub(crate) struct RecycleTaskOwnerAdapter { pub(crate) app: AppHandle }
impl RecycleTaskOwnerAdapter {
    fn with_domain<T>(&self, scope: &LocalTaskOwnerScope, can_apply_effect: bool,
        operation: impl FnOnce(&CapturedLocalFileDomain) -> Result<T, StandardTaskProviderError>) -> Result<T, StandardTaskProviderError> {
        let native = authenticated_task_owner(&self.app, scope)?;
        let identity = self.app.state::<DesktopIdentityState>();
        let source = identity.authenticated_interconnect_scope().map_err(|_| StandardTaskProviderError::OwnerDenied)?
            .ok_or(StandardTaskProviderError::OwnerDenied)?;
        let domain = captured_owner_domain(&self.app, &source).map_err(error)?;
        domain.validate_current_scope().map_err(error)?;
        let result = operation(&domain);
        if domain.validate_current_scope().is_err()
            || !matches!(authenticated_task_owner(&self.app, scope), Ok(current) if current == native) {
            return Err(if can_apply_effect { StandardTaskProviderError::OwnerUnavailable }
                else { StandardTaskProviderError::OwnerDenied });
        }
        result
    }
}

impl StandardTaskOwnerAdapter for RecycleTaskOwnerAdapter {
    fn supported_actions(&self) -> &[StandardTaskAction] { &[StandardTaskAction::Cancel] }
    fn list(&self, scope: &LocalTaskOwnerScope, provider: &StandardTaskProviderRegistration,
        request: &StandardTaskListRequest) -> Result<StandardTaskProviderPage, StandardTaskProviderError> {
        request.validate().map_err(|_| StandardTaskProviderError::InvalidRequest)?;
        if provider.provider_id != RECYCLE_TASK_PROVIDER || request.type_id.as_deref().is_some_and(|id| id != RECYCLE_TASK_TYPE) {
            return Err(StandardTaskProviderError::InvalidRequest);
        }
        self.with_domain(scope, false, |domain| {
            let mut receipts = domain.manager.list_recycle_purges(&domain.actor, (request.limit + 1) as u16).map_err(error)?;
            let has_more = receipts.len() > request.limit as usize;
            receipts.truncate(request.limit as usize);
            Ok(StandardTaskProviderPage { tasks: receipts.into_iter().map(|receipt| projection(scope, receipt)).collect::<Result<_, _>>()?, has_more })
        })
    }
    fn get(&self, scope: &LocalTaskOwnerScope, reference: &StandardTaskReference)
        -> Result<StandardTaskProjection, StandardTaskProviderError> {
        reference_operation(reference)?;
        self.with_domain(scope, false, |domain| projection(scope, domain.manager.lookup_recycle_purge(&domain.actor, &reference.task_ref)
            .map_err(error)?.ok_or(StandardTaskProviderError::TaskNotFound)?))
    }
    fn control(&self, scope: &LocalTaskOwnerScope, request: &StandardTaskControlRequest)
        -> Result<StandardTaskProjection, StandardTaskProviderError> {
        request.validate().map_err(|_| StandardTaskProviderError::InvalidRequest)?;
        reference_operation(&request.reference)?;
        if request.action != StandardTaskAction::Cancel { return Err(StandardTaskProviderError::ActionUnavailable); }
        self.with_domain(scope, true, |domain| projection(scope, domain.manager.cancel_recycle_purge(&domain.actor,
            &request.reference.task_ref, &request.expected_revision).map_err(error)?))
    }
    fn read_receipt(&self, scope: &LocalTaskOwnerScope, reference: &StandardTaskReference)
        -> Result<serde_json::Value, StandardTaskProviderError> {
        reference_operation(reference)?;
        self.with_domain(scope, false, |domain| serde_json::to_value(domain.manager.lookup_recycle_purge(&domain.actor, &reference.task_ref)
            .map_err(error)?.ok_or(StandardTaskProviderError::TaskNotFound)?).map_err(|_| StandardTaskProviderError::InvalidProjection))
    }
}

fn reference_operation(reference: &StandardTaskReference) -> Result<(), StandardTaskProviderError> {
    reference.validate().map_err(|_| StandardTaskProviderError::InvalidRequest)?;
    if reference.provider_id != RECYCLE_TASK_PROVIDER || reference.type_id != RECYCLE_TASK_TYPE || reference.owner_locator.is_some() {
        return Err(StandardTaskProviderError::InvalidRequest);
    }
    Ok(())
}
fn error(error: FileError) -> StandardTaskProviderError {
    match error {
        FileError::Denied => StandardTaskProviderError::OwnerDenied,
        FileError::Conflict => StandardTaskProviderError::RevisionConflict,
        FileError::NotFound => StandardTaskProviderError::TaskNotFound,
        FileError::InvalidRequest => StandardTaskProviderError::InvalidRequest,
        FileError::StorageIntegrity => StandardTaskProviderError::InvalidProjection,
        _ => StandardTaskProviderError::OwnerUnavailable,
    }
}

fn projection(scope: &LocalTaskOwnerScope, receipt: LocalFileRecyclePurgeReceipt)
    -> Result<StandardTaskProjection, StandardTaskProviderError> {
    let revision = receipt.revision().map_err(error)?;
    let state = match receipt.outcome.as_ref() {
        Some(LocalFileRecyclePurgeOutcome::Completed { .. }) => "completed",
        Some(LocalFileRecyclePurgeOutcome::Partial { .. }) => "partial",
        Some(LocalFileRecyclePurgeOutcome::Cancelled { .. }) => "cancelled",
        Some(LocalFileRecyclePurgeOutcome::Rejected { .. }) => "rejected",
        Some(LocalFileRecyclePurgeOutcome::ReconcileRequired) => "reconcile_required",
        None if receipt.effect.state == LocalFileEffectState::Prepared => "queued",
        None => "running",
    };
    let terminal = receipt.outcome.is_some();
    let result = StandardTaskProjection { schema_version: 1, provider_id: RECYCLE_TASK_PROVIDER.into(),
        type_id: RECYCLE_TASK_TYPE.into(), type_version: 1, task_ref: receipt.effect.operation_id.clone(), owner_locator: None,
        revision, workspace_id: scope.workspace_id.clone(), title: "App Recycle: Permanent Removal".into(), state: state.into(),
        phase: Some(if receipt.progress.inventory_complete { "removal" } else { "inventory" }.into()), terminal: Some(terminal),
        progress: Some(TaskProgress::new(receipt.progress.removed, receipt.progress.inventory_complete.then_some(receipt.progress.manifested), None)
            .map_err(|_| StandardTaskProviderError::InvalidProjection)?),
        available_actions: if !terminal && !receipt.cancellation_requested { vec![StandardTaskAction::Cancel] } else { Vec::new() },
        receipt: terminal.then(|| StandardTaskReceiptProjection { receipt_ref: receipt.effect.operation_id, state: state.into() }),
        owner_detail: None, presentation_provenance: None, created_at_unix_ms: None, updated_at_unix_ms: None };
    result.validate().map_err(|_| StandardTaskProviderError::InvalidProjection)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typed_purge_outcome_not_applied_envelope_controls_terminal_projection() {
        let scope = LocalTaskOwnerScope { principal_id: "owner".into(), workspace_id: "personal".into() };
        let receipt = LocalFileRecyclePurgeReceipt { effect: yichen_contracts::LocalFileEffectReceipt {
            operation_id: "purge.original".into(), state: LocalFileEffectState::Applied, accepted_sequence: Some(1),
            failure: None, entry: None, recycle_id: None }, progress: yichen_local_files::LocalFileRecyclePurgeProgress {
                manifested: 3, removed: 1, inventory_complete: true },
            outcome: Some(LocalFileRecyclePurgeOutcome::Partial { removed: 1, manifested: 3,
                reason: yichen_local_files::LocalFileRecyclePurgeReason::ReadOnly, remaining_revision: "a".repeat(64) }),
            cancellation_requested: false };
        let partial = projection(&scope, receipt.clone()).unwrap();
        assert_eq!(partial.state, "partial"); assert_eq!(partial.terminal, Some(true)); assert!(partial.available_actions.is_empty());
        let mut unknown = receipt; unknown.effect.state = LocalFileEffectState::ReconcileRequired;
        unknown.outcome = Some(LocalFileRecyclePurgeOutcome::ReconcileRequired);
        let unknown = projection(&scope, unknown).unwrap(); assert_eq!(unknown.state, "reconcile_required");
        assert_eq!(unknown.terminal, Some(true)); assert!(unknown.available_actions.is_empty());
    }
}
