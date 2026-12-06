//! Passive standard views over the resource module's original durable task owners.
use std::sync::Arc;

use tauri::{AppHandle, Manager};
use yichen_contracts::{
    ResourceTaskStage, StandardTaskAction, StandardTaskControlRequest, StandardTaskListRequest,
    StandardTaskProjection, StandardTaskReference, StandardTaskTypeDeclaration,
};
use yichen_jobs::{
    LocalTaskOwnerScope, StandardTaskOwnerAdapter, StandardTaskProviderError,
    StandardTaskProviderPage, StandardTaskProviderRegistration,
};
use yichen_resource::PostgresResourceIdentityStore;
use yichen_resource::resource_task_observation::{
    ResourceObservedTask, ResourceTaskObservationError, ResourceTaskObservationRequest,
};

use crate::auth::DesktopIdentityState;
use crate::postgres::DesktopPostgresState;
use crate::resource_manager::DesktopResourceManagerState;
use crate::standard_tasks::authenticated_task_owner;

pub(crate) const RESOURCE_TASK_PROVIDER: &str = "yichen.resource_manager";
pub(crate) const RESOURCE_TASK_ADAPTER: &str = "resource.control_plane.v1";

pub(crate) fn registration(app: &AppHandle) -> Option<StandardTaskProviderRegistration> {
    app.try_state::<DesktopResourceManagerState>()?;
    Some(StandardTaskProviderRegistration {
        provider_id: RESOURCE_TASK_PROVIDER.to_owned(),
        display_name: "Resource Tasks".to_owned(),
        task_types: [
            ResourceTaskStage::Stage1,
            ResourceTaskStage::Stage2,
            ResourceTaskStage::Stage3,
        ]
        .into_iter()
        .map(|stage| StandardTaskTypeDeclaration {
            type_id: type_id(stage).to_owned(),
            type_version: 1,
            owner_adapter: RESOURCE_TASK_ADAPTER.to_owned(),
            display_name: stage_name(stage).to_owned(),
            actions: Vec::new(),
        })
        .collect(),
    })
}

pub(crate) struct ResourceTaskOwnerAdapter {
    pub(crate) app: AppHandle,
}

impl ResourceTaskOwnerAdapter {
    fn read<T>(
        &self,
        scope: &LocalTaskOwnerScope,
        operation: impl FnOnce(
            &PostgresResourceIdentityStore,
            &str,
        ) -> Result<T, StandardTaskProviderError>,
    ) -> Result<T, StandardTaskProviderError> {
        let owner = authenticated_task_owner(&self.app, scope)?;
        let identity = self.app.state::<DesktopIdentityState>();
        let database = identity
            .authenticated_workspace_database_context()
            .map_err(|_| StandardTaskProviderError::OwnerDenied)?
            .ok_or(StandardTaskProviderError::OwnerDenied)?;
        if database.0 != owner.owner_person_id {
            return Err(StandardTaskProviderError::OwnerDenied);
        }
        let postgres = self.app.state::<DesktopPostgresState>();
        let active_database = postgres
            .active_workspace_database_key()
            .map_err(|_| StandardTaskProviderError::OwnerUnavailable)?
            .ok_or(StandardTaskProviderError::OwnerNotReady)?;
        if active_database != database.1 {
            return Err(StandardTaskProviderError::OwnerDenied);
        }
        let store = postgres
            .resources_observation()
            .map_err(native_store_error)?;
        let result = operation(&store, &owner.owner_person_id);
        if authenticated_task_owner(&self.app, scope)? != owner
            || identity
                .authenticated_workspace_database_context()
                .map_err(|_| StandardTaskProviderError::OwnerDenied)?
                .as_ref()
                != Some(&database)
            || postgres
                .active_workspace_database_key()
                .map_err(|_| StandardTaskProviderError::OwnerUnavailable)?
                .as_deref()
                != Some(database.1.as_str())
            || !Arc::ptr_eq(
                &store,
                &postgres
                    .resources_observation()
                    .map_err(native_store_error)?,
            )
        {
            return Err(StandardTaskProviderError::OwnerDenied);
        }
        result
    }
}

impl StandardTaskOwnerAdapter for ResourceTaskOwnerAdapter {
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
        if provider.provider_id != RESOURCE_TASK_PROVIDER {
            return Err(StandardTaskProviderError::InvalidRequest);
        }
        let stage = request.type_id.as_deref().map(stage_for_type).transpose()?;
        self.read(scope, |store, person_id| {
            let page = store
                .observe_task_page(&ResourceTaskObservationRequest {
                    owner_id: person_id.to_owned(),
                    resource_id: None,
                    task_ref: None,
                    stage,
                    page_size: request.limit as u16,
                    after: None,
                })
                .map_err(observation_error)?;
            let has_more = page.next_cursor.is_some();
            let tasks = page
                .entries
                .into_iter()
                .map(|task| projection(scope, person_id, task))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(StandardTaskProviderPage { tasks, has_more })
        })
    }

    fn get(
        &self,
        scope: &LocalTaskOwnerScope,
        reference: &StandardTaskReference,
    ) -> Result<StandardTaskProjection, StandardTaskProviderError> {
        let resource_id = reference_resource_id(reference)?;
        let stage = stage_for_type(&reference.type_id)?;
        self.read(scope, |store, person_id| {
            let page = store
                .observe_task_page(&ResourceTaskObservationRequest {
                    owner_id: person_id.to_owned(),
                    stage: Some(stage),
                    resource_id: Some(resource_id),
                    task_ref: Some(reference.task_ref.clone()),
                    page_size: 1,
                    after: None,
                })
                .map_err(observation_error)?;
            detail_read_status(person_id, resource_id, reference, &page.entries)
        })
    }

    fn control(
        &self,
        _scope: &LocalTaskOwnerScope,
        _request: &StandardTaskControlRequest,
    ) -> Result<StandardTaskProjection, StandardTaskProviderError> {
        Err(StandardTaskProviderError::ActionUnavailable)
    }
}

fn detail_read_status(
    person_id: &str,
    resource_id: u64,
    reference: &StandardTaskReference,
    entries: &[ResourceObservedTask],
) -> Result<StandardTaskProjection, StandardTaskProviderError> {
    match entries {
        [] => Err(StandardTaskProviderError::TaskNotFound),
        [task]
            if task.owner_id == person_id
                && task.resource_id == resource_id
                && task.task_ref == reference.task_ref
                && type_id(task.state.stage()) == reference.type_id =>
        {
            // A runtime header does not prove a current source fence or
            // publication. Do not turn an old projection into a current detail.
            Err(StandardTaskProviderError::OwnerNotReady)
        }
        _ => Err(StandardTaskProviderError::InvalidProjection),
    }
}

fn reference_resource_id(
    reference: &StandardTaskReference,
) -> Result<u64, StandardTaskProviderError> {
    reference
        .validate()
        .map_err(|_| StandardTaskProviderError::InvalidRequest)?;
    if reference.provider_id != RESOURCE_TASK_PROVIDER {
        return Err(StandardTaskProviderError::InvalidRequest);
    }
    stage_for_type(&reference.type_id)?;
    let digits = reference
        .owner_locator
        .as_deref()
        .and_then(|locator| locator.strip_prefix("resource:"))
        .ok_or(StandardTaskProviderError::InvalidRequest)?;
    if digits.starts_with('0') || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(StandardTaskProviderError::InvalidRequest);
    }
    digits
        .parse::<u64>()
        .ok()
        .filter(|id| *id > 0 && *id <= i64::MAX as u64)
        .ok_or(StandardTaskProviderError::InvalidRequest)
}

fn projection(
    scope: &LocalTaskOwnerScope,
    person_id: &str,
    task: ResourceObservedTask,
) -> Result<StandardTaskProjection, StandardTaskProviderError> {
    task.validate()
        .map_err(|_| StandardTaskProviderError::InvalidProjection)?;
    if task.owner_id != person_id {
        return Err(StandardTaskProviderError::OwnerDenied);
    }
    let stage = task.state.stage();
    let result = StandardTaskProjection {
        schema_version: 1,
        provider_id: RESOURCE_TASK_PROVIDER.to_owned(),
        type_id: type_id(stage).to_owned(),
        type_version: 1,
        task_ref: task.task_ref,
        owner_locator: Some(format!("resource:{}", task.resource_id)),
        revision: task.revision,
        workspace_id: scope.workspace_id.clone(),
        title: format!("Resource {} / {}", task.resource_id, stage_name(stage)),
        state: task.state.state_name().to_owned(),
        phase: task.phase,
        terminal: Some(task.state.is_terminal()),
        progress: task.progress,
        available_actions: Vec::new(),
        receipt: None,
        created_at_unix_ms: Some(task.created_at_unix_ms),
        updated_at_unix_ms: Some(task.updated_at_unix_ms),
        owner_detail: None,
        presentation_provenance: None,
    };
    result
        .validate()
        .map_err(|_| StandardTaskProviderError::InvalidProjection)?;
    Ok(result)
}

fn observation_error(error: ResourceTaskObservationError) -> StandardTaskProviderError {
    match error {
        ResourceTaskObservationError::InvalidRequest => StandardTaskProviderError::InvalidRequest,
        ResourceTaskObservationError::Busy => StandardTaskProviderError::OwnerBusy,
        ResourceTaskObservationError::NotReady => StandardTaskProviderError::OwnerNotReady,
        ResourceTaskObservationError::Unavailable => StandardTaskProviderError::OwnerUnavailable,
        ResourceTaskObservationError::Integrity => StandardTaskProviderError::InvalidProjection,
    }
}

fn native_store_error(code: &str) -> StandardTaskProviderError {
    match code {
        "resource.task_observation.busy" => StandardTaskProviderError::OwnerBusy,
        "resource.task_observation.not_ready" => StandardTaskProviderError::OwnerNotReady,
        _ => StandardTaskProviderError::OwnerUnavailable,
    }
}

fn stage_for_type(id: &str) -> Result<ResourceTaskStage, StandardTaskProviderError> {
    match id {
        "yichen.resource_manager.stage1" => Ok(ResourceTaskStage::Stage1),
        "yichen.resource_manager.stage2" => Ok(ResourceTaskStage::Stage2),
        "yichen.resource_manager.stage3" => Ok(ResourceTaskStage::Stage3),
        _ => Err(StandardTaskProviderError::InvalidRequest),
    }
}

fn type_id(stage: ResourceTaskStage) -> &'static str {
    match stage {
        ResourceTaskStage::Stage1 => "yichen.resource_manager.stage1",
        ResourceTaskStage::Stage2 => "yichen.resource_manager.stage2",
        ResourceTaskStage::Stage3 => "yichen.resource_manager.stage3",
    }
}

fn stage_name(stage: ResourceTaskStage) -> &'static str {
    match stage {
        ResourceTaskStage::Stage1 => "Stage 1",
        ResourceTaskStage::Stage2 => "Stage 2",
        ResourceTaskStage::Stage3 => "Stage 3",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        ResourceManagerIndexRunStatus, ResourceStage2PackageRunState, ResourceStage3SessionState,
    };
    use yichen_resource::resource_task_observation::ResourceObservedTaskState;

    fn original() -> ResourceObservedTask {
        ResourceObservedTask {
            task_ref: "stage1-run:original".to_owned(),
            owner_id: "original-person".to_owned(),
            resource_id: 7,
            state: ResourceObservedTaskState::Stage1(ResourceManagerIndexRunStatus::Queued),
            revision: "head:2:source:3:generation:none".to_owned(),
            generation: None,
            phase: None,
            progress: None,
            created_at_unix_ms: 5,
            updated_at_unix_ms: 10,
        }
    }

    #[test]
    fn resource_standard_projection_retains_original_running_records_without_faking_publication_or_missing_generation()
     {
        let scope = LocalTaskOwnerScope {
            principal_id: "native:original".to_owned(),
            workspace_id: "original-workspace".to_owned(),
        };
        for (source_state, id, generation, terminal) in [
            (
                ResourceObservedTaskState::Stage1(ResourceManagerIndexRunStatus::Queued),
                "stage1-run:original",
                None,
                false,
            ),
            (
                ResourceObservedTaskState::Stage2(ResourceStage2PackageRunState::Prepared),
                "stage2-package:12",
                Some(3),
                false,
            ),
            (
                ResourceObservedTaskState::Stage3(ResourceStage3SessionState::ReadyForReview),
                "stage3-session:original",
                Some(3),
                true,
            ),
        ] {
            let mut source = original();
            source.state = source_state;
            source.task_ref = id.to_owned();
            source.generation = generation;
            let task = projection(&scope, "original-person", source.clone())
                .expect("original runtime view");
            assert_eq!(task.task_ref, source.task_ref);
            assert_eq!(task.revision, source.revision);
            assert_eq!(task.owner_locator.as_deref(), Some("resource:7"));
            assert!(task.owner_detail.is_none());
            assert_eq!(task.state, source_state.state_name());
            assert_ne!(task.state, "published");
            assert_eq!(task.terminal, Some(terminal));
            assert_eq!(task.created_at_unix_ms, Some(5));
            assert_eq!(task.updated_at_unix_ms, Some(10));
            assert!(
                task.progress.is_none()
                    && task.available_actions.is_empty()
                    && task.receipt.is_none()
            );
        }
        assert_eq!(
            projection(&scope, "other-person", original()),
            Err(StandardTaskProviderError::OwnerDenied)
        );
    }

    #[test]
    fn resource_standard_detail_distinguishes_wrong_hints_from_unverified_current_evidence_and_local_busy()
     {
        let reference = StandardTaskReference {
            schema_version: 1,
            provider_id: RESOURCE_TASK_PROVIDER.to_owned(),
            type_id: type_id(ResourceTaskStage::Stage1).to_owned(),
            task_ref: "stage1-run:original".to_owned(),
            owner_locator: Some("resource:7".to_owned()),
        };
        assert_eq!(
            detail_read_status("original-person", 7, &reference, &[original()]),
            Err(StandardTaskProviderError::OwnerNotReady)
        );
        assert_eq!(
            detail_read_status("original-person", 7, &reference, &[]),
            Err(StandardTaskProviderError::TaskNotFound)
        );
        assert_eq!(
            detail_read_status("original-person", 8, &reference, &[original()]),
            Err(StandardTaskProviderError::InvalidProjection)
        );
        assert_eq!(
            detail_read_status("other-person", 7, &reference, &[original()]),
            Err(StandardTaskProviderError::InvalidProjection)
        );
        assert_eq!(
            observation_error(ResourceTaskObservationError::Busy),
            StandardTaskProviderError::OwnerBusy
        );
        assert_eq!(
            observation_error(ResourceTaskObservationError::NotReady),
            StandardTaskProviderError::OwnerNotReady
        );
    }

    #[test]
    fn resource_standard_locator_is_a_bounded_owned_lookup_hint_not_a_path_or_new_task_reference() {
        let mut reference = StandardTaskReference {
            schema_version: 1,
            provider_id: RESOURCE_TASK_PROVIDER.to_owned(),
            type_id: type_id(ResourceTaskStage::Stage1).to_owned(),
            task_ref: "stage1-run:original".to_owned(),
            owner_locator: Some("resource:7".to_owned()),
        };
        assert_eq!(reference_resource_id(&reference), Ok(7));
        for locator in [
            None,
            Some("resource:0"),
            Some("resource:07"),
            Some("resource:"),
            Some("resource:18446744073709551616"),
            Some("resource:9223372036854775808"),
            Some("resource:../7"),
            Some("file:///private"),
            Some("workspace:7"),
        ] {
            reference.owner_locator = locator.map(str::to_owned);
            assert_eq!(
                reference_resource_id(&reference),
                Err(StandardTaskProviderError::InvalidRequest)
            );
        }
        reference.owner_locator = Some("resource:7".to_owned());
        reference.type_id = "yichen.foreign.stage1".to_owned();
        assert_eq!(
            reference_resource_id(&reference),
            Err(StandardTaskProviderError::InvalidRequest)
        );
    }
}
