//! Native-owner read projection of original private and licensed-host Moves.
//! No worker, queue, cancellation or recovery is dispatched by this adapter.
use crate::{
    auth::DesktopIdentityState,
    interconnect_runtime::{CapturedNativeTransferSource, DesktopTransferHostState},
    standard_tasks::authenticated_task_owner,
};
use tauri::{AppHandle, Manager};
use yichen_contracts::{
    StandardTaskAction, StandardTaskControlRequest, StandardTaskListRequest,
    StandardTaskProjection, StandardTaskReference, StandardTaskTypeDeclaration,
    WorkspaceTransferTaskView,
};
use yichen_jobs::{
    LocalTaskOwnerScope, StandardTaskOwnerAdapter, StandardTaskProviderError,
    StandardTaskProviderPage, StandardTaskProviderRegistration,
};

mod locator;
mod projection;
use locator::reference_locator;
use projection::{merge_page, project};

pub(crate) const MOVE_TASK_PROVIDER: &str = "yichen.local_file_moves";
pub(crate) const MOVE_TASK_TYPE: &str = "yichen.local_files.move";
pub(crate) const MOVE_TASK_ADAPTER: &str = "local_files.move.readonly.v1";

pub(crate) fn registration(app: &AppHandle) -> Option<StandardTaskProviderRegistration> {
    app.try_state::<DesktopTransferHostState>()?;
    Some(StandardTaskProviderRegistration {
        provider_id: MOVE_TASK_PROVIDER.into(),
        display_name: "File Moves".into(),
        task_types: vec![StandardTaskTypeDeclaration {
            type_id: MOVE_TASK_TYPE.into(),
            type_version: 1,
            owner_adapter: MOVE_TASK_ADAPTER.into(),
            display_name: "Move".into(),
            actions: Vec::new(),
        }],
    })
}

pub(crate) struct MoveTaskOwnerAdapter {
    pub(crate) app: AppHandle,
}
impl MoveTaskOwnerAdapter {
    fn with_sources<T>(
        &self,
        scope: &LocalTaskOwnerScope,
        read: impl FnOnce(&[CapturedNativeTransferSource]) -> Result<T, StandardTaskProviderError>,
    ) -> Result<T, StandardTaskProviderError> {
        let native = authenticated_task_owner(&self.app, scope)?;
        let identity = self.app.state::<DesktopIdentityState>();
        let captured = identity
            .authenticated_interconnect_scope()
            .map_err(read_error)?
            .ok_or(StandardTaskProviderError::OwnerDenied)?;
        let sources =
            CapturedNativeTransferSource::capture_owner_move_sources(&self.app, &captured)
                .map_err(read_error)?;
        let result = read(&sources);
        if identity.check_interconnect_scope(&captured).is_err()
            || !matches!(authenticated_task_owner(&self.app, scope), Ok(current) if current == native)
        {
            return Err(StandardTaskProviderError::OwnerDenied);
        }
        result
    }

    fn original_view(
        &self,
        scope: &LocalTaskOwnerScope,
        reference: &StandardTaskReference,
    ) -> Result<WorkspaceTransferTaskView, StandardTaskProviderError> {
        let locator = reference_locator(reference)?;
        self.with_sources(scope, |sources| {
            for source in sources {
                let Some(identity) = locator.for_source(source.source_id())? else {
                    continue;
                };
                match source.owner_file_move(&identity) {
                    Ok(view) => return Ok(view),
                    Err("transfer.denied") => continue,
                    Err(code) => return Err(read_error(code)),
                }
            }
            Err(StandardTaskProviderError::OwnerDenied)
        })
    }
}

impl StandardTaskOwnerAdapter for MoveTaskOwnerAdapter {
    fn supported_actions(&self) -> &[StandardTaskAction] {
        &[]
    }
    fn list(
        &self,
        scope: &LocalTaskOwnerScope,
        provider: &StandardTaskProviderRegistration,
        request: &StandardTaskListRequest,
    ) -> Result<StandardTaskProviderPage, StandardTaskProviderError> {
        request
            .validate()
            .map_err(|_| StandardTaskProviderError::InvalidRequest)?;
        if provider.provider_id != MOVE_TASK_PROVIDER
            || request
                .provider_id
                .as_deref()
                .is_some_and(|id| id != MOVE_TASK_PROVIDER)
            || request
                .type_id
                .as_deref()
                .is_some_and(|id| id != MOVE_TASK_TYPE)
        {
            return Err(StandardTaskProviderError::InvalidRequest);
        }
        // One look-ahead row per real source, never an unbounded full journal
        // scan. The existing standard page has has_more but no new cursor.
        let budget = request.limit.min(127);
        self.with_sources(scope, |sources| {
            let pages = sources
                .iter()
                .map(|source| source.owner_file_moves(budget + 1).map_err(read_error))
                .collect::<Result<Vec<_>, _>>()?;
            merge_page(scope, pages, budget)
        })
    }
    fn get(
        &self,
        scope: &LocalTaskOwnerScope,
        reference: &StandardTaskReference,
    ) -> Result<StandardTaskProjection, StandardTaskProviderError> {
        project(scope, &self.original_view(scope, reference)?)
    }
    fn control(
        &self,
        _scope: &LocalTaskOwnerScope,
        request: &StandardTaskControlRequest,
    ) -> Result<StandardTaskProjection, StandardTaskProviderError> {
        request
            .validate()
            .map_err(|_| StandardTaskProviderError::InvalidRequest)?;
        reference_locator(&request.reference)?;
        Err(StandardTaskProviderError::ActionUnavailable)
    }
    fn read_receipt(
        &self,
        scope: &LocalTaskOwnerScope,
        reference: &StandardTaskReference,
    ) -> Result<serde_json::Value, StandardTaskProviderError> {
        serde_json::to_value(self.original_view(scope, reference)?)
            .map_err(|_| StandardTaskProviderError::InvalidProjection)
    }
}

fn read_error(code: &str) -> StandardTaskProviderError {
    match code {
        "transfer.denied" | "identity.denied" | "remote.request_context_changed" => {
            StandardTaskProviderError::OwnerDenied
        }
        "transfer.invalid_request" => StandardTaskProviderError::InvalidRequest,
        "transfer.conflict" => StandardTaskProviderError::TaskNotFound,
        _ => StandardTaskProviderError::OwnerUnavailable,
    }
}
