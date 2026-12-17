//! Owner-scoped live control-plane projection over the authoritative resource,
//! Stage 1, Stage 2, Stage 3, and review stores.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
#[cfg(test)]
use yichen_contracts::ResourceStage3Subject;
use yichen_contracts::{
    RESOURCE_CONTROL_PLANE_MAX_TASKS_PER_RESOURCE, RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS,
    RESOURCE_STRUCTURE_TASK_ENGINE_ID,
    ResourceAttentionDisposition, ResourceBoundaryKind, ResourceControlPlaneCursor,
    ResourceControlPlaneDetail, ResourceControlPlaneListFilter, ResourceControlPlanePage,
    ResourceControlPlaneSummary, ResourceControlPlaneTaskCursor,
    ResourceControlPlaneTaskListRequest, ResourceControlPlaneTaskPage, ResourceFactsReviewSlot,
    ResourceInformationReviewSlot, ResourceKnowledgeReviewSlot, ResourceManagerIndexControlState,
    ResourceManagerIndexRun, ResourceManagerIndexRunProgress, ResourceManagerIndexRunStatus,
    ResourceManagerIndexStatus, ResourceManagerResourceInfo, ResourceMutationAffectedSubject,
    ResourceMutationIdentityInventory, ResourceMutationItemInventory, ResourceMutationLocalBlocker,
    ResourceMutationOperation, ResourceMutationOperationKind, ResourceMutationRequest,
    ResourceMutationResourceInventory, ResourceReviewHeader, ResourceReviewNotApplicableEvidence,
    ResourceReviewPublicationEvidence, ResourceReviewPublicationReceipt, ResourceReviewRollup,
    ResourceReviewSlotBasis, ResourceReviewSlotKind, ResourceReviewSlotRequirement,
    ResourceReviewSlotState, ResourceReviewStage, ResourceReviewState,
    ResourceSourceFenceProjection, ResourceSourceFenceVerification, ResourceStage2Session,
    ResourceStage2SessionState, ResourceStage3Session, ResourceStage3SessionState,
    ResourceStage3TestCorpus, ResourceTaskDependencyState, ResourceTaskProjection,
    ResourceTaskSubject,
};

use crate::resource_control_plane::{
    PostgresResourceControlPlaneRepository, ResourceControlPlaneError,
    ResourceControlPlaneErrorKind, ResourceControlPlaneRepository, Stage1CurrentRosterSnapshot,
    Stage1FactsPublicationSnapshot, Stage1FactsReviewUnitSnapshot, Stage1FactsRollupInput,
    Stage1RosterItemSnapshot, Stage1TaskProjectionInput, Stage2ItemReviewSnapshot,
    Stage2PackageTaskProjectionInput, Stage3KnowledgeRollupInput,
    build_resource_control_plane_detail, project_stage1_facts_slot, project_stage1_task,
    project_stage1_task_with_structure_publication,
    project_stage2_information_slot, project_stage2_package_task, project_stage3_knowledge_slot,
};
use crate::resource_review::resource_review_payload_sha256;
use crate::stage1_direct::{Stage1DirectPublishedRoster, read_stage1_direct_published_roster};
use crate::stage2_storage::Stage2PackageRunRecord;
#[cfg(test)]
use crate::stage3::stage3_text_extension_supported;
use crate::storage::PostgresResourceIdentityStore;
use crate::{CredentialStage2CompletionEvidence, read_credential_stage2_completion_evidence};

const LIVE_MAX_ROWS_PER_RESOURCE: i64 = RESOURCE_CONTROL_PLANE_MAX_TASKS_PER_RESOURCE as i64 + 1;

#[derive(Clone)]
pub struct ResourceControlPlaneLiveProjector {
    store: PostgresResourceIdentityStore,
    projections: PostgresResourceControlPlaneRepository,
}

impl ResourceControlPlaneLiveProjector {
    #[must_use]
    pub fn new(store: PostgresResourceIdentityStore) -> Self {
        Self {
            projections: PostgresResourceControlPlaneRepository::new(store.clone()),
            store,
        }
    }

    pub fn refresh_owner(
        &self,
        owner_id: &str,
    ) -> Result<Vec<ResourceControlPlaneDetail>, ResourceControlPlaneError> {
        validate_owner(owner_id)?;
        let Some(catalog) = self
            .store
            .load_catalog(owner_id)
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?
        else {
            return Ok(Vec::new());
        };
        if catalog.owner_id != owner_id {
            return Err(live_error(ResourceControlPlaneErrorKind::StorageIntegrity));
        }
        catalog
            .resources
            .iter()
            .map(|resource| {
                self.refresh_catalog_resource(owner_id, resource, catalog.updated_at_unix_ms)
            })
            .collect()
    }

    pub fn refresh_resource(
        &self,
        owner_id: &str,
        resource_id: u64,
    ) -> Result<Option<ResourceControlPlaneDetail>, ResourceControlPlaneError> {
        validate_owner(owner_id)?;
        if resource_id == 0 {
            return Err(live_error(ResourceControlPlaneErrorKind::InvalidInput));
        }
        let Some(catalog) = self
            .store
            .load_catalog(owner_id)
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?
        else {
            return Ok(None);
        };
        let Some(resource) = catalog
            .resources
            .iter()
            .find(|resource| resource.resource_id == resource_id)
        else {
            return Ok(None);
        };
        self.refresh_catalog_resource(owner_id, resource, catalog.updated_at_unix_ms)
            .map(Some)
    }

    /// Reads only the selected resources. Work queued for another resource is
    /// deliberately absent and therefore cannot become a mutation blocker.
    pub fn mutation_inventories_current(
        &self,
        request: &ResourceMutationRequest,
    ) -> Result<Vec<ResourceMutationResourceInventory>, ResourceControlPlaneError> {
        request
            .validate()
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::InvalidInput))?;
        let catalog = self
            .store
            .load_catalog(&request.owner_id)
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?
            .ok_or_else(|| live_error(ResourceControlPlaneErrorKind::RevisionConflict))?;
        if catalog.owner_id != request.owner_id
            || catalog.scope.generation != request.expected_catalog_revision
        {
            return Err(live_error(ResourceControlPlaneErrorKind::RevisionConflict));
        }

        let mut inventories = Vec::with_capacity(request.targets.len());
        for target in &request.targets {
            let resource = catalog
                .resources
                .iter()
                .find(|resource| resource.resource_id == target.resource_id)
                .ok_or_else(|| live_error(ResourceControlPlaneErrorKind::RevisionConflict))?;
            if resource.record_revision != target.expected_resource_revision
                || catalog_resource_source_fence(resource)? != target.expected_source_fence_sha256
            {
                return Err(live_error(ResourceControlPlaneErrorKind::RevisionConflict));
            }
            let snapshot = self.load_resource_snapshot(
                &request.owner_id,
                resource,
                catalog.updated_at_unix_ms,
            )?;
            inventories.push(self.mutation_inventory_from_snapshot(&snapshot, &request.operation)?);
        }
        append_merge_catalog_blockers(&catalog.resources, &request.operation, &mut inventories)?;
        Ok(inventories)
    }

    pub fn list_current(
        &self,
        owner_id: &str,
        filter: &ResourceControlPlaneListFilter,
    ) -> Result<ResourceControlPlanePage, ResourceControlPlaneError> {
        validate_owner(owner_id)?;
        filter
            .validate()
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::InvalidInput))?;
        if filter
            .before
            .as_ref()
            .is_some_and(|cursor| cursor.owner_id != owner_id)
        {
            return Err(live_error(ResourceControlPlaneErrorKind::InvalidInput));
        }
        let mut entries = self
            .refresh_owner(owner_id)?
            .into_iter()
            .map(|detail| detail.summary)
            .filter(|summary| summary_matches_filter(summary, filter))
            .collect::<Vec<_>>();
        entries.sort_by(summary_order);
        if let Some(cursor) = &filter.before {
            entries.retain(|summary| summary_is_before(summary, cursor));
        }
        let has_more = entries.len() > usize::from(filter.page_size);
        entries.truncate(usize::from(filter.page_size));
        let next_cursor = has_more.then(|| {
            let last = entries
                .last()
                .expect("non-empty bounded live projection page");
            ResourceControlPlaneCursor {
                owner_id: owner_id.to_owned(),
                updated_at_unix_ms: last.updated_at_unix_ms,
                resource_id: last.resource_id,
                projection_revision: last.projection_revision,
            }
        });
        Ok(ResourceControlPlanePage {
            entries,
            next_cursor,
        })
    }

    pub fn detail_current(
        &self,
        owner_id: &str,
        resource_id: u64,
    ) -> Result<Option<ResourceControlPlaneDetail>, ResourceControlPlaneError> {
        self.refresh_resource(owner_id, resource_id)
    }

    pub fn list_tasks_current(
        &self,
        request: &ResourceControlPlaneTaskListRequest,
    ) -> Result<ResourceControlPlaneTaskPage, ResourceControlPlaneError> {
        request
            .validate()
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::InvalidInput))?;
        let mut entries = self
            .refresh_owner(&request.owner_id)?
            .into_iter()
            .filter(|detail| {
                request
                    .resource_id
                    .is_none_or(|resource_id| detail.rollup.resource_id == resource_id)
            })
            .flat_map(|detail| detail.tasks)
            .filter(|task| {
                (request.states.is_empty() || request.states.contains(&task.state))
                    && (request.stages.is_empty() || request.stages.contains(&task.stage))
                    && (request.attention.is_empty() || request.attention.contains(&task.attention))
            })
            .collect::<Vec<_>>();
        entries.sort_by(task_order);
        if let Some(cursor) = &request.before {
            entries.retain(|task| task_is_before(task, cursor));
        }
        let has_more = entries.len() > usize::from(request.page_size);
        entries.truncate(usize::from(request.page_size));
        let next_cursor = has_more.then(|| {
            let last = entries.last().expect("non-empty bounded live task page");
            ResourceControlPlaneTaskCursor {
                owner_id: request.owner_id.clone(),
                updated_at_unix_ms: last.updated_at_unix_ms,
                resource_id: last.resource_id,
                task_id: last.task_id.clone(),
            }
        });
        Ok(ResourceControlPlaneTaskPage {
            entries,
            next_cursor,
        })
    }

    fn refresh_catalog_resource(
        &self,
        owner_id: &str,
        resource: &ResourceManagerResourceInfo,
        catalog_updated_at_unix_ms: u64,
    ) -> Result<ResourceControlPlaneDetail, ResourceControlPlaneError> {
        let current = self
            .projections
            .load_resource_projection(owner_id, resource.resource_id)?;
        let revision = current.as_ref().map_or(1, |detail| {
            detail.rollup.projection_revision.saturating_add(1)
        });
        let snapshot =
            self.load_resource_snapshot(owner_id, resource, catalog_updated_at_unix_ms.max(1))?;
        self.ensure_catalog_resource_current(
            owner_id,
            resource.resource_id,
            &snapshot.catalog_source_fence_sha256,
        )?;
        let projected = project_live_resource(snapshot, revision)?;
        if current
            .as_ref()
            .is_some_and(|existing| projection_content_eq(existing, &projected))
        {
            let current = current.expect("checked current projection");
            self.ensure_catalog_resource_current(
                owner_id,
                resource.resource_id,
                &catalog_resource_source_fence(resource)?,
            )?;
            return Ok(current);
        }
        match self.projections.append_resource_projection(&projected) {
            Ok(appended) => {
                self.ensure_catalog_resource_current(
                    owner_id,
                    resource.resource_id,
                    &catalog_resource_source_fence(resource)?,
                )?;
                Ok(appended)
            }
            Err(error) if error.kind() == ResourceControlPlaneErrorKind::RevisionConflict => {
                let latest = self
                    .projections
                    .load_resource_projection(owner_id, resource.resource_id)?
                    .ok_or_else(|| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
                if projection_content_eq(&latest, &projected) {
                    self.ensure_catalog_resource_current(
                        owner_id,
                        resource.resource_id,
                        &catalog_resource_source_fence(resource)?,
                    )?;
                    return Ok(latest);
                }
                let retry = project_live_resource(
                    self.load_resource_snapshot(
                        owner_id,
                        resource,
                        catalog_updated_at_unix_ms.max(1),
                    )?,
                    latest.rollup.projection_revision.saturating_add(1),
                )?;
                let retry = self.projections.append_resource_projection(&retry)?;
                self.ensure_catalog_resource_current(
                    owner_id,
                    resource.resource_id,
                    &catalog_resource_source_fence(resource)?,
                )?;
                Ok(retry)
            }
            Err(error) => Err(error),
        }
    }

    fn ensure_catalog_resource_current(
        &self,
        owner_id: &str,
        resource_id: u64,
        expected_fence_sha256: &str,
    ) -> Result<(), ResourceControlPlaneError> {
        let catalog = self
            .store
            .load_catalog(owner_id)
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?
            .ok_or_else(|| live_error(ResourceControlPlaneErrorKind::RevisionConflict))?;
        let current = catalog
            .resources
            .iter()
            .find(|resource| resource.resource_id == resource_id)
            .ok_or_else(|| live_error(ResourceControlPlaneErrorKind::RevisionConflict))?;
        if catalog_resource_source_fence(current)? != expected_fence_sha256 {
            return Err(live_error(ResourceControlPlaneErrorKind::RevisionConflict));
        }
        Ok(())
    }

    fn load_resource_snapshot(
        &self,
        owner_id: &str,
        resource: &ResourceManagerResourceInfo,
        catalog_updated_at_unix_ms: u64,
    ) -> Result<LiveResourceSnapshot, ResourceControlPlaneError> {
        if resource.resource_id == 0 || resource.entry_id.is_empty() {
            return Err(live_error(ResourceControlPlaneErrorKind::StorageIntegrity));
        }
        let catalog_source_fence_sha256 = catalog_resource_source_fence(resource)?;
        let roster = match read_stage1_direct_published_roster(
            Path::new(&resource.credential_absolute_path),
            resource.resource_id,
        ) {
            Ok(Some(roster)) => RosterSnapshot::Published(roster),
            Ok(None) => RosterSnapshot::Missing,
            Err(_) => RosterSnapshot::IntegrityBlocked,
        };
        let stage1_published_source_fence_sha256 = match &roster {
            RosterSnapshot::Published(roster) => stage1_published_roster_fence(roster)?,
            RosterSnapshot::Missing | RosterSnapshot::IntegrityBlocked => {
                catalog_source_fence_sha256.clone()
            }
        };
        let stage1_current_source_fence_sha256 = match &roster {
            RosterSnapshot::Published(roster)
                if published_stage1_roster_is_current(resource, roster) =>
            {
                stage1_published_source_fence_sha256.clone()
            }
            RosterSnapshot::Published(_)
            | RosterSnapshot::Missing
            | RosterSnapshot::IntegrityBlocked => catalog_source_fence_sha256.clone(),
        };
        let stage1 = self.load_stage1_run(owner_id, resource)?;
        let stage1_review_units =
            self.load_stage1_review_units(owner_id, &resource.entry_id, stage1.as_ref())?;
        let stage1_publications = match &roster {
            RosterSnapshot::Published(roster) => stage1_publications_from_roster(
                roster,
                &stage1_published_source_fence_sha256,
                &stage1_current_source_fence_sha256,
            )?,
            RosterSnapshot::Missing | RosterSnapshot::IntegrityBlocked => Vec::new(),
        };
        let stage2_completion_evidence = match &roster {
            RosterSnapshot::Published(_) => read_credential_stage2_completion_evidence(
                Path::new(&resource.credential_absolute_path),
                resource.resource_id,
            )
            .unwrap_or_default(),
            RosterSnapshot::Missing | RosterSnapshot::IntegrityBlocked => Vec::new(),
        };
        let stage2_sessions = self.load_stage2_sessions(owner_id, resource.resource_id)?;
        let stage2_package_runs = self
            .store
            .list_stage2_package_runs(owner_id, resource.resource_id)
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
        let stage3_sessions = self.load_stage3_sessions(owner_id, resource.resource_id)?;
        let reviews = self.load_common_reviews(owner_id, resource.resource_id)?;
        let active_stage3_corpora =
            self.load_active_stage3_corpora(owner_id, resource.resource_id)?;
        let updated_at_unix_ms = stage1
            .as_ref()
            .map(|stage| stage.run.updated_at_unix_ms)
            .into_iter()
            .chain(
                stage2_completion_evidence
                    .iter()
                    .map(|evidence| evidence.accepted_at_unix_ms),
            )
            .chain(stage2_sessions.iter().map(|stage| stage.updated_at_unix_ms))
            .chain(
                stage2_package_runs
                    .iter()
                    .map(|package| package.updated_at_unix_ms),
            )
            .chain(stage3_sessions.iter().map(|stage| stage.updated_at_unix_ms))
            .chain(
                reviews
                    .values()
                    .map(|review| review.header.updated_at_unix_ms),
            )
            .chain(
                active_stage3_corpora
                    .iter()
                    .map(|corpus| corpus.published_at_unix_ms),
            )
            .fold(
                resource_projection_updated_at(resource, catalog_updated_at_unix_ms),
                u64::max,
            );
        Ok(LiveResourceSnapshot {
            owner_id: owner_id.to_owned(),
            resource: resource.clone(),
            updated_at_unix_ms,
            catalog_source_fence_sha256,
            stage1_published_source_fence_sha256,
            stage1_current_source_fence_sha256,
            roster,
            stage1,
            stage1_review_units,
            stage1_publications,
            stage2_completion_evidence,
            stage2_sessions,
            stage2_package_runs,
            stage3_sessions,
            reviews,
            active_stage3_corpora,
        })
    }

    fn mutation_inventory_from_snapshot(
        &self,
        snapshot: &LiveResourceSnapshot,
        requested_operation: &ResourceMutationOperation,
    ) -> Result<ResourceMutationResourceInventory, ResourceControlPlaneError> {
        let operation = requested_operation.kind();
        let mut subjects = Vec::new();
        let mut local_blockers = Vec::new();

        if let Some(stage1) = &snapshot.stage1
            && matches!(
                stage1.run.status,
                ResourceManagerIndexRunStatus::Queued
                    | ResourceManagerIndexRunStatus::Running
                    | ResourceManagerIndexRunStatus::WaitingForChannel
            )
        {
            let control = self
                .store
                .read_index_batch_control(&snapshot.owner_id, &stage1.run.batch_id)
                .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?
                .ok_or_else(|| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
            if control.state == ResourceManagerIndexControlState::Committing {
                local_blockers.push(ResourceMutationLocalBlocker {
                    resource_id: snapshot.resource.resource_id,
                    operation,
                    stage: Some(yichen_contracts::ResourceTaskStage::Stage1),
                    subject_id: Some(stage1.run.run_id.clone()),
                    code: "resource.mutation.stage1_commit_in_progress".to_owned(),
                });
            } else {
                subjects.push(ResourceMutationAffectedSubject::Stage1Run {
                    run_id: stage1.run.run_id.clone(),
                    batch_id: stage1.run.batch_id.clone(),
                    generation: stage1.generation,
                    expected_revision: stage1.run.expected_revision,
                    expected_control_revision: control.revision,
                    source_fence_sha256: stage1.source_fence_sha256.clone(),
                });
            }
        }
        for review in &snapshot.stage1_review_units {
            subjects.push(ResourceMutationAffectedSubject::Stage1Review {
                review_id: review.unit_id.clone(),
                expected_revision: snapshot.resource.record_revision,
                source_fence_sha256: snapshot.stage1.as_ref().map_or_else(
                    || snapshot.catalog_source_fence_sha256.clone(),
                    |stage1| stage1.source_fence_sha256.clone(),
                ),
            });
        }

        for stored in &snapshot.stage2_sessions {
            match stored.session.state {
                ResourceStage2SessionState::Prepared
                | ResourceStage2SessionState::Running
                | ResourceStage2SessionState::Paused
                | ResourceStage2SessionState::Cancelling => {
                    let session_id =
                        stored.session.session_id.parse::<u64>().map_err(|_| {
                            live_error(ResourceControlPlaneErrorKind::StorageIntegrity)
                        })?;
                    subjects.push(ResourceMutationAffectedSubject::Stage2Session {
                        session_id,
                        item_id: stored.session.item_id.clone(),
                        expected_revision: stored.session.revision,
                        source_fence_sha256: stage2_session_source_fence(&stored.session)?,
                    });
                }
                ResourceStage2SessionState::ReadyForReview => {
                    if !snapshot.reviews.values().any(|review| {
                        review.header.stage == ResourceReviewStage::Stage2
                            && review.header.payload_ref == stored.session.session_id
                    }) {
                        local_blockers.push(ResourceMutationLocalBlocker {
                            resource_id: snapshot.resource.resource_id,
                            operation,
                            stage: Some(yichen_contracts::ResourceTaskStage::Stage2),
                            subject_id: Some(stored.session.session_id.clone()),
                            code: "resource.mutation.stage2_review_not_materialized".to_owned(),
                        });
                    }
                }
                ResourceStage2SessionState::Failed
                | ResourceStage2SessionState::Cancelled
                | ResourceStage2SessionState::Frozen => {}
            }
        }

        for stored in snapshot.reviews.values() {
            let header = &stored.header;
            if header.state == ResourceReviewState::IntegrityBlocked {
                local_blockers.push(ResourceMutationLocalBlocker {
                    resource_id: snapshot.resource.resource_id,
                    operation,
                    stage: Some(match header.stage {
                        ResourceReviewStage::Stage2 => yichen_contracts::ResourceTaskStage::Stage2,
                        ResourceReviewStage::Stage3 => yichen_contracts::ResourceTaskStage::Stage3,
                    }),
                    subject_id: Some(header.review_id.clone()),
                    code: "resource.mutation.review_integrity_blocked".to_owned(),
                });
                continue;
            }
            if !matches!(
                header.state,
                ResourceReviewState::Pending
                    | ResourceReviewState::Publishing
                    | ResourceReviewState::Published
            ) {
                continue;
            }
            match header.stage {
                ResourceReviewStage::Stage2 => {
                    let session_id = header
                        .payload_ref
                        .parse::<u64>()
                        .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
                    let item_id = header.item_id.clone().ok_or_else(|| {
                        live_error(ResourceControlPlaneErrorKind::StorageIntegrity)
                    })?;
                    subjects.push(ResourceMutationAffectedSubject::Stage2Review {
                        review_id: header.review_id.clone(),
                        session_id,
                        item_id: item_id.clone(),
                        expected_revision: header.revision,
                        source_fence_sha256: header.source_fence_sha256.clone(),
                    });
                    if let Some(publication) = &stored.publication {
                        subjects.push(ResourceMutationAffectedSubject::Stage2Publication {
                            publication_id: publication.receipt_id.clone(),
                            session_id,
                            item_id,
                            publication_revision: publication.publication_revision,
                            source_fence_sha256: publication.source_fence_sha256.clone(),
                        });
                    }
                }
                ResourceReviewStage::Stage3 => {
                    let session_id = stored.stage3_session_id.clone().ok_or_else(|| {
                        live_error(ResourceControlPlaneErrorKind::StorageIntegrity)
                    })?;
                    subjects.push(ResourceMutationAffectedSubject::Stage3Review {
                        review_id: header.payload_ref.clone(),
                        session_id,
                        expected_revision: header.revision,
                        source_fence_sha256: header.source_fence_sha256.clone(),
                    });
                }
            }
        }

        for session in &snapshot.stage3_sessions {
            if !session.state.is_terminal() {
                subjects.push(ResourceMutationAffectedSubject::Stage3Session {
                    session_id: session.session_id.clone(),
                    expected_revision: session.revision,
                    source_fence_sha256: session.source.source_fence_sha256.clone(),
                });
            } else if session.state == ResourceStage3SessionState::ReadyForReview
                && !snapshot.reviews.values().any(|review| {
                    review.header.stage == ResourceReviewStage::Stage3
                        && review.stage3_session_id.as_deref() == Some(session.session_id.as_str())
                })
            {
                local_blockers.push(ResourceMutationLocalBlocker {
                    resource_id: snapshot.resource.resource_id,
                    operation,
                    stage: Some(yichen_contracts::ResourceTaskStage::Stage3),
                    subject_id: Some(session.session_id.clone()),
                    code: "resource.mutation.stage3_review_not_materialized".to_owned(),
                });
            }
        }
        for corpus in &snapshot.active_stage3_corpora {
            let session_id = snapshot
                .stage3_sessions
                .iter()
                .find(|session| {
                    session.generation == corpus.generation
                        && session.source.subject == corpus.subject
                        && session.source.source_fence_sha256 == corpus.source_fence_sha256
                })
                .map(|session| session.session_id.clone())
                .ok_or_else(|| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
            subjects.push(ResourceMutationAffectedSubject::Stage3ActiveCorpus {
                corpus_id: corpus.corpus_id.clone(),
                corpus_version: corpus.corpus_version,
                session_id,
                source_fence_sha256: corpus.source_fence_sha256.clone(),
            });
        }

        append_identity_mutation_local_blockers(
            &snapshot.resource,
            requested_operation,
            &mut local_blockers,
        );
        subjects.sort();
        subjects.dedup();
        local_blockers.sort();
        local_blockers.dedup();
        let inventory = ResourceMutationResourceInventory {
            owner_id: snapshot.owner_id.clone(),
            resource_id: snapshot.resource.resource_id,
            observed_resource_revision: snapshot.resource.record_revision,
            observed_source_fence_sha256: snapshot.catalog_source_fence_sha256.clone(),
            identity: mutation_identity_inventory(&snapshot.resource),
            subjects,
            local_blockers,
        };
        inventory
            .validate()
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
        Ok(inventory)
    }

    fn load_stage1_run(
        &self,
        owner_id: &str,
        resource: &ResourceManagerResourceInfo,
    ) -> Result<Option<StoredStage1Run>, ResourceControlPlaneError> {
        let mut client = self
            .store
            .client()
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
        let row = client
            .query_opt(
                "SELECT r.payload::text AS run_payload,
                        p.current_stage_id, p.current_stage_label,
                        p.total_steps, p.completed_steps, r.attempt_count,
                        p.waiting_reason,
                        COALESCE(p.last_feedback_code, r.last_feedback_code) AS feedback_code,
                        r.last_feedback_code AS run_feedback_code,
                        r.next_retry_at_unix_ms AS run_next_retry_at_unix_ms,
                        p.exact_error_path,
                        p.revision AS progress_revision,
                        p.updated_at_unix_ms AS progress_updated_at,
                        s.generation AS session_generation,
                        s.source_fence_sha256 AS session_source_fence,
                        CASE WHEN b.payload->'stage1_structure_only' = 'true'::jsonb
                             AND b.payload->'execution_snapshot'->>'route_state' = 'workbench_managed'
                             THEN COALESCE(s.engine_id = $4 AND s.stage = 'publishing'
                                 AND s.status = 'published' AND EXISTS (
                                     SELECT 1 FROM yichen_resource.resource_stage1_admission_heads h
                                     WHERE h.owner_id = b.owner_id AND h.resource_id = $3
                                       AND h.entry_id = r.entry_id AND h.batch_id = r.batch_id
                                       AND h.run_id = r.run_id
                                 ), false)
                        END AS structure_publication_recorded
                 FROM yichen_resource.index_runs r
                 JOIN yichen_resource.index_batches b ON b.batch_id = r.batch_id
                 LEFT JOIN yichen_resource.index_run_progress p ON p.run_id = r.run_id
                 LEFT JOIN LATERAL (
                     SELECT generation, source_fence_sha256, engine_id, stage, status
                     FROM yichen_resource.resource_stage1_sessions
                     WHERE owner_id = b.owner_id AND batch_id = b.batch_id
                       AND resource_id = $3
                     ORDER BY generation DESC, updated_at_unix_ms DESC, session_id DESC
                     LIMIT 1
                 ) s ON true
                 WHERE b.owner_id = $1 AND r.entry_id = $2
                 ORDER BY r.updated_at_unix_ms DESC, r.created_at_unix_ms DESC, r.run_id DESC
                 LIMIT 1",
                &[
                    &owner_id,
                    &resource.entry_id,
                    &to_i64(resource.resource_id)?,
                    &RESOURCE_STRUCTURE_TASK_ENGINE_ID,
                ],
            )
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let run = serde_json::from_str::<ResourceManagerIndexRun>(row.get("run_payload"))
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
        run.validate()
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
        if run.entry_id != resource.entry_id {
            return Err(live_error(ResourceControlPlaneErrorKind::StorageIntegrity));
        }
        let progress = row
            .get::<_, Option<String>>("current_stage_id")
            .map(|current_stage_id| {
                let total_steps = u32::try_from(row.get::<_, i32>("total_steps"))
                    .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
                let completed_steps = u32::try_from(row.get::<_, i32>("completed_steps"))
                    .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
                let attempt_count = u32::try_from(row.get::<_, i32>("attempt_count"))
                    .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
                let progress = ResourceManagerIndexRunProgress {
                    run_id: run.run_id.clone(),
                    batch_id: run.batch_id.clone(),
                    entry_id: run.entry_id.clone(),
                    status: run.status,
                    current_stage_id,
                    current_stage_label: row.get("current_stage_label"),
                    total_steps,
                    completed_steps,
                    progress_basis_points: completed_steps.saturating_mul(10_000)
                        / total_steps.max(1),
                    attempt_count,
                    max_attempts: resource
                        .index_execution
                        .max_attempts
                        .max(RESOURCE_MANAGER_INDEX_MAX_ATTEMPTS),
                    waiting_reason: row.get("waiting_reason"),
                    last_feedback_code: row.get("feedback_code"),
                    next_retry_at_unix_ms: optional_u64(&row, "run_next_retry_at_unix_ms")?,
                    exact_error_path: row.get("exact_error_path"),
                    revision: required_u64(&row, "progress_revision")?,
                    updated_at_unix_ms: required_u64(&row, "progress_updated_at")?,
                };
                progress
                    .validate()
                    .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
                Ok(progress)
            })
            .transpose()?;
        let direct_session_generation = optional_u64(&row, "session_generation")?;
        let generation = direct_session_generation
            .unwrap_or_else(|| u64::from(resource.index_execution.attempt_count.max(1)));
        let run_last_feedback_code = row.get("run_feedback_code");
        let run_next_retry_at_unix_ms = optional_u64(&row, "run_next_retry_at_unix_ms")?;
        let source_fence_sha256 = row
            .get::<_, Option<String>>("session_source_fence")
            .unwrap_or(catalog_resource_source_fence(resource)?);
        validate_sha256(&source_fence_sha256)?;
        Ok(Some(StoredStage1Run {
            run,
            progress,
            generation,
            direct_session_generation,
            structure_publication_recorded: row.get("structure_publication_recorded"),
            run_last_feedback_code,
            run_next_retry_at_unix_ms,
            source_fence_sha256,
        }))
    }

    fn load_stage1_review_units(
        &self,
        owner_id: &str,
        entry_id: &str,
        stage1: Option<&StoredStage1Run>,
    ) -> Result<Vec<Stage1FactsReviewUnitSnapshot>, ResourceControlPlaneError> {
        let Some(stage1) = stage1 else {
            return Ok(Vec::new());
        };
        let mut client = self
            .store
            .client()
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
        let rows = client
            .query(
                "SELECT unit_id, status
                 FROM yichen_resource.index_fact_review_queue
                 WHERE owner_id = $1 AND entry_id = $2
                   AND batch_id = $3 AND parent_run_id = $4
                 ORDER BY unit_id
                 LIMIT 4097",
                &[
                    &owner_id,
                    &entry_id,
                    &stage1.run.batch_id,
                    &stage1.run.run_id,
                ],
            )
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
        if rows.len() > 4_096 {
            return Err(live_error(ResourceControlPlaneErrorKind::StorageIntegrity));
        }
        rows.iter()
            .map(|row| {
                let state = match row.get::<_, i16>("status") {
                    0 => ResourceReviewSlotState::Review,
                    1 => ResourceReviewSlotState::Publishing,
                    _ => return Err(live_error(ResourceControlPlaneErrorKind::StorageIntegrity)),
                };
                Ok(Stage1FactsReviewUnitSnapshot {
                    unit_id: row.get("unit_id"),
                    state,
                })
            })
            .collect()
    }

    fn load_stage2_sessions(
        &self,
        owner_id: &str,
        resource_id: u64,
    ) -> Result<Vec<StoredStage2Session>, ResourceControlPlaneError> {
        let rows = {
            let mut client = self
                .store
                .client()
                .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
            client
                .query(
                    "SELECT session_id, updated_at_unix_ms
                     FROM yichen_resource.resource_stage2_sessions
                     WHERE owner_id = $1 AND resource_id = $2
                     ORDER BY generation, session_id
                     LIMIT $3",
                    &[
                        &owner_id,
                        &to_i64(resource_id)?,
                        &LIVE_MAX_ROWS_PER_RESOURCE,
                    ],
                )
                .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?
        };
        if rows.len() >= LIVE_MAX_ROWS_PER_RESOURCE as usize {
            return Err(live_error(ResourceControlPlaneErrorKind::StorageIntegrity));
        }
        rows.iter()
            .map(|row| {
                let session_id = required_u64(row, "session_id")?;
                let session = self
                    .store
                    .load_stage2_session(owner_id, session_id)
                    .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?
                    .ok_or_else(|| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
                Ok(StoredStage2Session {
                    session,
                    updated_at_unix_ms: required_u64(row, "updated_at_unix_ms")?,
                })
            })
            .collect()
    }

    fn load_stage3_sessions(
        &self,
        owner_id: &str,
        resource_id: u64,
    ) -> Result<Vec<ResourceStage3Session>, ResourceControlPlaneError> {
        let session_ids = {
            let mut client = self
                .store
                .client()
                .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
            client
                .query(
                    "SELECT session_id
                     FROM yichen_resource.resource_stage3_sessions
                     WHERE owner_id = $1 AND resource_id = $2
                     ORDER BY generation, created_at_unix_ms, session_id
                     LIMIT $3",
                    &[
                        &owner_id,
                        &to_i64(resource_id)?,
                        &LIVE_MAX_ROWS_PER_RESOURCE,
                    ],
                )
                .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?
                .iter()
                .map(|row| row.get::<_, String>("session_id"))
                .collect::<Vec<_>>()
        };
        if session_ids.len() >= LIVE_MAX_ROWS_PER_RESOURCE as usize {
            return Err(live_error(ResourceControlPlaneErrorKind::StorageIntegrity));
        }
        session_ids
            .iter()
            .map(|session_id| {
                self.store
                    .load_stage3_session(owner_id, session_id)
                    .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))
            })
            .collect()
    }

    fn load_common_reviews(
        &self,
        owner_id: &str,
        resource_id: u64,
    ) -> Result<BTreeMap<String, StoredCommonReview>, ResourceControlPlaneError> {
        let review_rows = {
            let mut client = self
                .store
                .client()
                .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
            client
                .query(
                    "SELECT u.review_id, p.receipt_payload::text AS receipt_payload,
                            CASE WHEN u.stage_id = 'stage3' THEN c.session_id ELSE NULL END
                                AS stage3_session_id
                     FROM yichen_resource.resource_review_units u
                     LEFT JOIN yichen_resource.resource_review_publications p
                       ON p.owner_id = u.owner_id AND p.review_id = u.review_id
                          AND p.state = 'published'
                     LEFT JOIN yichen_resource.resource_stage3_reviews r
                       ON u.stage_id = 'stage3' AND r.pending_id = u.payload_ref
                     LEFT JOIN yichen_resource.resource_stage3_candidates c
                       ON c.candidate_id = r.candidate_id
                     WHERE u.owner_id = $1 AND u.resource_id = $2
                     ORDER BY u.review_id
                     LIMIT $3",
                    &[
                        &owner_id,
                        &to_i64(resource_id)?,
                        &LIVE_MAX_ROWS_PER_RESOURCE,
                    ],
                )
                .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?
        };
        if review_rows.len() >= LIVE_MAX_ROWS_PER_RESOURCE as usize {
            return Err(live_error(ResourceControlPlaneErrorKind::StorageIntegrity));
        }
        let mut result = BTreeMap::new();
        for row in &review_rows {
            let review_id = required_u64(row, "review_id")?.to_string();
            let header = self
                .store
                .load_resource_review_header(owner_id, &review_id)
                .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?
                .ok_or_else(|| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
            let publication = row
                .get::<_, Option<String>>("receipt_payload")
                .map(|payload| {
                    let receipt =
                        serde_json::from_str::<ResourceReviewPublicationReceipt>(&payload)
                            .map_err(|_| {
                                live_error(ResourceControlPlaneErrorKind::StorageIntegrity)
                            })?;
                    crate::resource_control_plane::adapt_common_publication_evidence(
                        &header, &receipt,
                    )
                })
                .transpose()?;
            let receipt_shape_valid = match header.state {
                ResourceReviewState::Published => publication.is_some(),
                ResourceReviewState::Stale | ResourceReviewState::IntegrityBlocked => true,
                ResourceReviewState::Pending
                | ResourceReviewState::Publishing
                | ResourceReviewState::Returned
                | ResourceReviewState::Rejected => publication.is_none(),
            };
            if !receipt_shape_valid {
                return Err(live_error(ResourceControlPlaneErrorKind::StorageIntegrity));
            }
            let key = review_key(header.stage, &header.payload_ref);
            if result
                .insert(
                    key,
                    StoredCommonReview {
                        header,
                        publication,
                        stage3_session_id: row.get("stage3_session_id"),
                    },
                )
                .is_some()
            {
                return Err(live_error(ResourceControlPlaneErrorKind::StorageIntegrity));
            }
        }
        Ok(result)
    }

    fn load_active_stage3_corpora(
        &self,
        owner_id: &str,
        resource_id: u64,
    ) -> Result<Vec<ResourceStage3TestCorpus>, ResourceControlPlaneError> {
        let mut client = self
            .store
            .client()
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
        client
            .query(
                "SELECT corpus.corpus_payload::text,
                        head.subject_kind, head.item_id
                 FROM yichen_resource.resource_stage3_test_corpus_heads head
                 JOIN yichen_resource.resource_stage3_test_corpora corpus
                   ON corpus.owner_id = head.owner_id
                  AND corpus.resource_id = head.resource_id
                  AND corpus.subject_kind = head.subject_kind
                  AND corpus.item_id IS NOT DISTINCT FROM head.item_id
                  AND corpus.corpus_id = head.corpus_id
                  AND corpus.corpus_version = head.corpus_version
                 WHERE head.owner_id = $1 AND head.resource_id = $2
                 ORDER BY head.subject_kind, head.item_id, head.corpus_id",
                &[&owner_id, &to_i64(resource_id)?],
            )
            .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageUnavailable))?
            .into_iter()
            .map(|row| {
                let corpus = serde_json::from_str::<ResourceStage3TestCorpus>(row.get(0))
                    .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
                corpus
                    .validate()
                    .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
                let (subject_kind, item_id) = match &corpus.subject {
                    yichen_contracts::ResourceStage3Subject::Resource => ("resource", None),
                    yichen_contracts::ResourceStage3Subject::Item { item_id } => {
                        ("item", Some(item_id.as_str()))
                    }
                };
                if corpus.owner_id != owner_id
                    || corpus.resource_id != resource_id
                    || row.get::<_, String>("subject_kind") != subject_kind
                    || row.get::<_, Option<String>>("item_id").as_deref() != item_id
                {
                    return Err(live_error(ResourceControlPlaneErrorKind::StorageIntegrity));
                }
                Ok(corpus)
            })
            .collect()
    }
}

#[derive(Debug)]
struct LiveResourceSnapshot {
    owner_id: String,
    resource: ResourceManagerResourceInfo,
    updated_at_unix_ms: u64,
    catalog_source_fence_sha256: String,
    stage1_published_source_fence_sha256: String,
    stage1_current_source_fence_sha256: String,
    roster: RosterSnapshot,
    stage1: Option<StoredStage1Run>,
    stage1_review_units: Vec<Stage1FactsReviewUnitSnapshot>,
    stage1_publications: Vec<Stage1FactsPublicationSnapshot>,
    stage2_completion_evidence: Vec<CredentialStage2CompletionEvidence>,
    stage2_sessions: Vec<StoredStage2Session>,
    stage2_package_runs: Vec<Stage2PackageRunRecord>,
    stage3_sessions: Vec<ResourceStage3Session>,
    reviews: BTreeMap<String, StoredCommonReview>,
    active_stage3_corpora: Vec<ResourceStage3TestCorpus>,
}

#[derive(Debug)]
#[allow(clippy::large_enum_variant)]
enum RosterSnapshot {
    Published(Stage1DirectPublishedRoster),
    Missing,
    IntegrityBlocked,
}

#[derive(Debug)]
struct StoredStage1Run {
    run: ResourceManagerIndexRun,
    progress: Option<ResourceManagerIndexRunProgress>,
    generation: u64,
    direct_session_generation: Option<u64>,
    // None denotes a legacy/facts parent, not missing structure evidence.
    structure_publication_recorded: Option<bool>,
    run_last_feedback_code: Option<String>,
    run_next_retry_at_unix_ms: Option<u64>,
    source_fence_sha256: String,
}

#[derive(Debug)]
struct StoredStage2Session {
    session: ResourceStage2Session,
    updated_at_unix_ms: u64,
}

#[derive(Debug)]
struct StoredCommonReview {
    header: ResourceReviewHeader,
    publication: Option<ResourceReviewPublicationEvidence>,
    stage3_session_id: Option<String>,
}

fn project_live_resource(
    snapshot: LiveResourceSnapshot,
    projection_revision: u64,
) -> Result<ResourceControlPlaneDetail, ResourceControlPlaneError> {
    if projection_revision == 0 {
        return Err(live_error(ResourceControlPlaneErrorKind::InvalidInput));
    }
    let (facts, stage1_task) = project_live_stage1(&snapshot)?;
    let (information, mut stage2_tasks) = project_live_stage2(&snapshot)?;
    let (knowledge, mut stage3_tasks) = project_live_stage3(&snapshot)?;
    let mut tasks = Vec::with_capacity(
        usize::from(stage1_task.is_some()) + stage2_tasks.len() + stage3_tasks.len(),
    );
    tasks.extend(stage1_task);
    tasks.append(&mut stage2_tasks);
    tasks.append(&mut stage3_tasks);
    if tasks.len() > RESOURCE_CONTROL_PLANE_MAX_TASKS_PER_RESOURCE {
        return Err(live_error(ResourceControlPlaneErrorKind::StorageIntegrity));
    }
    let mut rollup = ResourceReviewRollup {
        owner_id: snapshot.owner_id,
        resource_id: snapshot.resource.resource_id,
        projection_revision,
        facts,
        information,
        knowledge,
        complete: false,
        updated_at_unix_ms: snapshot.updated_at_unix_ms,
    };
    rollup.complete = rollup.computed_complete();
    build_resource_control_plane_detail(rollup, tasks)
}

fn project_live_stage1(
    snapshot: &LiveResourceSnapshot,
) -> Result<(ResourceFactsReviewSlot, Option<ResourceTaskProjection>), ResourceControlPlaneError> {
    let active_review = !snapshot.stage1_review_units.is_empty();
    let stage1 = snapshot.stage1.as_ref().map(|stage| {
        let current_fence = current_stage1_source_fence(CurrentStage1SourceFenceInput {
            direct_session_generation: stage.direct_session_generation,
            structure_publication_recorded: stage.structure_publication_recorded,
            run_expected_revision: stage.run.expected_revision,
            run_status: stage.run.status,
            run_last_feedback_code: stage.run_last_feedback_code.as_deref(),
            run_next_retry_at_unix_ms: stage.run_next_retry_at_unix_ms,
            resource_record_revision: snapshot.resource.record_revision,
            resource_status: snapshot.resource.status,
            resource_indexed_at_unix_ms: snapshot.resource.indexed_at_unix_ms,
            resource_last_feedback_code: snapshot
                .resource
                .index_execution
                .last_feedback_code
                .as_deref(),
            resource_next_retry_at_unix_ms: snapshot.resource.index_execution.next_retry_at_unix_ms,
            active_review,
            observed_source_fence_sha256: &stage.source_fence_sha256,
            catalog_source_fence_sha256: &snapshot.catalog_source_fence_sha256,
        });
        (stage, current_fence)
    });
    let (observed_fence, current_fence, generation, required, publications, run_status) =
        match (&snapshot.roster, stage1, active_review) {
            (_, Some((stage1, current_fence)), true) => (
                stage1.source_fence_sha256.as_str(),
                current_fence,
                stage1.generation,
                snapshot
                    .stage1_review_units
                    .iter()
                    .map(|unit| unit.unit_id.clone())
                    .collect::<Vec<_>>(),
                Vec::new(),
                stage1.run.status,
            ),
            (RosterSnapshot::Published(roster), _, false) => (
                snapshot.stage1_published_source_fence_sha256.as_str(),
                snapshot.stage1_current_source_fence_sha256.as_str(),
                roster.source_generation,
                snapshot
                    .resource
                    .items
                    .iter()
                    .map(|item| item.item_id.clone())
                    .collect::<Vec<_>>(),
                snapshot.stage1_publications.clone(),
                yichen_contracts::ResourceManagerIndexRunStatus::Completed,
            ),
            (RosterSnapshot::Missing, Some((stage1, current_fence)), false) => (
                stage1.source_fence_sha256.as_str(),
                current_fence,
                stage1.generation,
                Vec::new(),
                Vec::new(),
                stage1.run.status,
            ),
            (RosterSnapshot::Missing, None, false) => {
                let facts = empty_facts_slot(
                    ResourceReviewSlotState::Missing,
                    ResourceAttentionDisposition::UserAction,
                    &snapshot.catalog_source_fence_sha256,
                    snapshot.updated_at_unix_ms,
                )?;
                return Ok((facts, None));
            }
            (RosterSnapshot::IntegrityBlocked, stage1, false) => {
                let stage1 = stage1.map(|(stage, _)| stage);
                let observed = stage1
                    .map(|stage| stage.source_fence_sha256.as_str())
                    .unwrap_or(snapshot.catalog_source_fence_sha256.as_str());
                let facts = facts_slot_with_state(
                    ResourceReviewSlotState::IntegrityBlocked,
                    ResourceAttentionDisposition::Terminal,
                    observed,
                    &snapshot.catalog_source_fence_sha256,
                    stage1.map(|stage| stage.generation),
                    0,
                    0,
                    0,
                    0,
                    snapshot.updated_at_unix_ms,
                )?;
                let task = stage1
                    .map(|stage| {
                        project_stage1_task(Stage1TaskProjectionInput {
                            owner_id: &snapshot.owner_id,
                            resource_id: snapshot.resource.resource_id,
                            generation: stage.generation,
                            subject: ResourceTaskSubject::Resource,
                            run: &stage.run,
                            progress: stage.progress.as_ref(),
                            observed_source_fence_sha256: observed,
                            current_source_fence_sha256: &snapshot.catalog_source_fence_sha256,
                            review_state: Some(ResourceReviewSlotState::IntegrityBlocked),
                            publication: None,
                        })
                    })
                    .transpose()?;
                return Ok((facts, task));
            }
            (_, None, true) => {
                let facts = facts_slot_with_state(
                    ResourceReviewSlotState::IntegrityBlocked,
                    ResourceAttentionDisposition::Terminal,
                    &snapshot.catalog_source_fence_sha256,
                    &snapshot.catalog_source_fence_sha256,
                    None,
                    snapshot.stage1_review_units.len() as u64,
                    0,
                    0,
                    0,
                    snapshot.updated_at_unix_ms,
                )?;
                return Ok((facts, None));
            }
        };
    let facts = project_stage1_facts_slot(Stage1FactsRollupInput {
        owner_id: &snapshot.owner_id,
        resource_id: snapshot.resource.resource_id,
        generation,
        observed_source_fence_sha256: observed_fence,
        current_source_fence_sha256: current_fence,
        run_status,
        required_unit_ids: &required,
        review_units: &snapshot.stage1_review_units,
        publications: &publications,
        updated_at_unix_ms: snapshot.updated_at_unix_ms,
    })?;
    let task = stage1
        .map(|(stage, current_run_fence)| {
            let (observed_task_fence, current_task_fence) =
                if stage.structure_publication_recorded.is_some() {
                    (stage.source_fence_sha256.as_str(), current_run_fence)
                } else {
                    (observed_fence, current_fence)
                };
            project_stage1_task_with_structure_publication(
                Stage1TaskProjectionInput {
                    owner_id: &snapshot.owner_id,
                    resource_id: snapshot.resource.resource_id,
                    generation: stage.generation,
                    subject: ResourceTaskSubject::Resource,
                    run: &stage.run,
                    progress: stage.progress.as_ref(),
                    observed_source_fence_sha256: observed_task_fence,
                    current_source_fence_sha256: current_task_fence,
                    review_state: Some(facts.basis.state),
                    publication: facts.basis.publication.as_ref(),
                },
                stage.structure_publication_recorded,
            )
        })
        .transpose()?;
    Ok((facts, task))
}

struct CurrentStage1SourceFenceInput<'a> {
    direct_session_generation: Option<u64>,
    structure_publication_recorded: Option<bool>,
    run_expected_revision: u64,
    run_status: ResourceManagerIndexRunStatus,
    run_last_feedback_code: Option<&'a str>,
    run_next_retry_at_unix_ms: Option<u64>,
    resource_record_revision: u64,
    resource_status: ResourceManagerIndexStatus,
    resource_indexed_at_unix_ms: Option<u64>,
    resource_last_feedback_code: Option<&'a str>,
    resource_next_retry_at_unix_ms: Option<u64>,
    active_review: bool,
    observed_source_fence_sha256: &'a str,
    catalog_source_fence_sha256: &'a str,
}

fn current_stage1_source_fence<'a>(input: CurrentStage1SourceFenceInput<'a>) -> &'a str {
    // ReviewReady and a committed structure each own exactly one catalog
    // revision after their claim. A later catalog revision is not theirs.
    let revision_is_current = match input.direct_session_generation {
        Some(generation) if input.run_status == ResourceManagerIndexRunStatus::Running => {
            input.resource_record_revision == generation
        }
        Some(generation)
            if input.run_status == ResourceManagerIndexRunStatus::Completed
                && input.run_next_retry_at_unix_ms.is_none()
                && input.resource_next_retry_at_unix_ms.is_none()
                && input.resource_status
                    == if input.resource_indexed_at_unix_ms.is_some() {
                        ResourceManagerIndexStatus::UpdatePending
                    } else {
                        ResourceManagerIndexStatus::Unindexed
                    } =>
        {
            let owns_terminal_revision = match (
                input.active_review,
                input.structure_publication_recorded,
            ) {
                (true, None) => {
                    input.run_last_feedback_code == Some(STAGE1_REVIEW_PENDING_CODE)
                        && input.resource_last_feedback_code == Some(STAGE1_REVIEW_PENDING_CODE)
                }
                (false, Some(true)) => {
                    input.run_last_feedback_code == Some(STAGE1_STRUCTURE_COMPLETED_CODE)
                        && input.resource_last_feedback_code.is_none()
                }
                _ => false,
            };
            owns_terminal_revision
                && generation.checked_add(1) == Some(input.resource_record_revision)
        }
        Some(_) => false,
        None => input.resource_record_revision == input.run_expected_revision,
    };
    if revision_is_current {
        input.observed_source_fence_sha256
    } else {
        input.catalog_source_fence_sha256
    }
}

const STAGE1_REVIEW_PENDING_CODE: &str = "resource.index_review_pending";
const STAGE1_STRUCTURE_COMPLETED_CODE: &str = "resource.index_completed";

fn published_stage1_roster_is_current(
    resource: &ResourceManagerResourceInfo,
    roster: &Stage1DirectPublishedRoster,
) -> bool {
    let catalog_item_ids = resource
        .items
        .iter()
        .map(|item| item.item_id.as_str())
        .collect::<BTreeSet<_>>();
    let roster_item_ids = roster
        .items
        .iter()
        .map(|item| item.item_id.as_str())
        .collect::<BTreeSet<_>>();
    published_stage1_roster_identity_is_current(
        resource.resource_id,
        resource.index_document_revision,
        &catalog_item_ids,
        roster.resource_id,
        roster.source_document_revision,
        &roster_item_ids,
    )
}

fn published_stage1_roster_identity_is_current(
    resource_id: u64,
    index_document_revision: Option<u64>,
    catalog_item_ids: &BTreeSet<&str>,
    roster_resource_id: u64,
    roster_source_document_revision: u64,
    roster_item_ids: &BTreeSet<&str>,
) -> bool {
    resource_id == roster_resource_id
        && index_document_revision == Some(roster_source_document_revision)
        && !catalog_item_ids.is_empty()
        && roster_item_ids.is_subset(catalog_item_ids)
}

fn stage1_publications_from_roster(
    roster: &Stage1DirectPublishedRoster,
    roster_source_fence_sha256: &str,
    current_stage1_source_fence_sha256: &str,
) -> Result<Vec<Stage1FactsPublicationSnapshot>, ResourceControlPlaneError> {
    validate_sha256(roster_source_fence_sha256)?;
    validate_sha256(current_stage1_source_fence_sha256)?;
    if roster_source_fence_sha256 != current_stage1_source_fence_sha256 {
        return Ok(Vec::new());
    }
    roster
        .entries()
        .map(|entry| {
            validate_sha256(&entry.canonical_content_sha256)?;
            Ok(Stage1FactsPublicationSnapshot {
                unit_id: entry.item_id.clone(),
                publication: ResourceReviewPublicationEvidence {
                    receipt_id: format!(
                        "stage1-ycr:{}:{}",
                        entry.record_id, entry.publication_revision
                    ),
                    publication_revision: entry.publication_revision,
                    source_fence_sha256: roster_source_fence_sha256.to_owned(),
                    content_sha256: entry.canonical_content_sha256.clone(),
                    verified_at_unix_ms: entry.reviewed_at_unix_ms,
                },
            })
        })
        .collect()
}

fn stage1_published_roster_fence(
    roster: &Stage1DirectPublishedRoster,
) -> Result<String, ResourceControlPlaneError> {
    for entry in roster.entries() {
        validate_sha256(&entry.source_fence_sha256)?;
    }
    sha256_json(&json!({
        "schema_id": "yichen.resource.stage1.published_roster_fence",
        "schema_version": 1,
        "resource_id": roster.resource_id,
        "source_document_revision": roster.source_document_revision,
        "items": roster.items.iter().map(|entry| json!({
            "item_id": entry.item_id,
            "record_id": entry.record_id,
            "publication_revision": entry.publication_revision,
            "source_session_id": entry.source_session_id,
            "source_generation": entry.source_generation,
            "source_draft_revision": entry.source_draft_revision,
            "source_fence_sha256": entry.source_fence_sha256,
        })).collect::<Vec<_>>(),
    }))
}

fn project_live_stage2(
    snapshot: &LiveResourceSnapshot,
) -> Result<(ResourceInformationReviewSlot, Vec<ResourceTaskProjection>), ResourceControlPlaneError>
{
    let RosterSnapshot::Published(roster) = &snapshot.roster else {
        let state = if matches!(snapshot.roster, RosterSnapshot::IntegrityBlocked) {
            ResourceReviewSlotState::IntegrityBlocked
        } else {
            ResourceReviewSlotState::Waiting
        };
        let attention = if state == ResourceReviewSlotState::IntegrityBlocked {
            ResourceAttentionDisposition::Terminal
        } else {
            ResourceAttentionDisposition::Dependency
        };
        let information = empty_information_slot(
            state,
            attention,
            &snapshot.catalog_source_fence_sha256,
            snapshot.updated_at_unix_ms,
        )?;
        let tasks = snapshot
            .stage2_package_runs
            .iter()
            .map(|package| {
                let sessions = package
                    .session_ids
                    .iter()
                    .map(|session_id| {
                        snapshot
                            .stage2_sessions
                            .iter()
                            .find(|stored| stored.session.session_id == session_id.to_string())
                            .map(|stored| stored.session.clone())
                            .ok_or_else(|| {
                                live_error(ResourceControlPlaneErrorKind::StorageIntegrity)
                            })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                let item_fences = sessions
                    .iter()
                    .map(stage2_session_source_fence)
                    .collect::<Result<Vec<_>, _>>()?;
                let observed = stage2_package_source_fence(package, &item_fences)?;
                project_stage2_package_task(Stage2PackageTaskProjectionInput {
                    package_run_id: package.package_run_id,
                    owner_id: &package.owner_id,
                    resource_id: package.resource_id,
                    generation: package.generation,
                    revision: package.revision,
                    state: package.state,
                    sessions: &sessions,
                    observed_source_fence_sha256: &observed,
                    current_source_fence_sha256: &snapshot.catalog_source_fence_sha256,
                    dependency_state: ResourceTaskDependencyState::Missing,
                    roster_generation: None,
                    all_reviews_published: false,
                    any_review_publishing: false,
                    any_review_failed: false,
                    updated_at_unix_ms: package.updated_at_unix_ms,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        return Ok((information, tasks));
    };

    let roster_entries = roster
        .items
        .iter()
        .map(|entry| (entry.item_id.as_str(), entry))
        .collect::<BTreeMap<_, _>>();
    let mut latest_sessions = BTreeMap::<&str, &StoredStage2Session>::new();
    for stored in &snapshot.stage2_sessions {
        let replace = latest_sessions
            .get(stored.session.item_id.as_str())
            .is_none_or(|current| {
                (
                    stored.session.generation,
                    stored.session.session_id.as_str(),
                ) > (
                    current.session.generation,
                    current.session.session_id.as_str(),
                )
            });
        if replace {
            latest_sessions.insert(stored.session.item_id.as_str(), stored);
        }
    }
    let mut expected_fences = BTreeMap::new();
    let credential_evidence = snapshot
        .stage2_completion_evidence
        .iter()
        .map(|evidence| (evidence.item_id.as_str(), evidence))
        .collect::<BTreeMap<_, _>>();
    for entry in &roster.items {
        let expected = if credential_evidence.contains_key(entry.item_id.as_str()) {
            stage2_roster_entry_fence(entry)?
        } else {
            latest_sessions
                .get(entry.item_id.as_str())
                .filter(|stored| stage2_source_matches_roster(&stored.session, entry))
                .map(|stored| stage2_session_source_fence(&stored.session))
                .transpose()?
                .unwrap_or(stage2_roster_entry_fence(entry)?)
        };
        expected_fences.insert(entry.item_id.clone(), expected);
    }
    let aggregate_fence = aggregate_stage2_roster_fence(roster, &expected_fences)?;
    let roster_items = roster
        .items
        .iter()
        .map(|entry| Stage1RosterItemSnapshot {
            item_id: entry.item_id.clone(),
            record_id: entry.record_id.clone(),
            publication_revision: entry.publication_revision,
            expected_stage2_source_fence_sha256: expected_fences
                .get(&entry.item_id)
                .expect("every roster item has a source fence")
                .clone(),
        })
        .collect::<Vec<_>>();
    let mut item_reviews = Vec::new();
    for (&item_id, &evidence) in &credential_evidence {
        let Some(entry) = roster_entries.get(item_id) else {
            continue;
        };
        let source_fence = expected_fences
            .get(item_id)
            .expect("credential evidence belongs to the current roster")
            .clone();
        item_reviews.push(Stage2ItemReviewSnapshot {
            item_id: item_id.to_owned(),
            source_record_id: entry.record_id.clone(),
            source_publication_revision: entry.publication_revision,
            generation: evidence.publication_revision,
            source_fence_sha256: source_fence.clone(),
            state: ResourceReviewSlotState::Published,
            publication: Some(ResourceReviewPublicationEvidence {
                receipt_id: format!(
                    "stage2-ycr:{}:{}",
                    evidence.record_id, evidence.publication_revision
                ),
                publication_revision: evidence.publication_revision,
                source_fence_sha256: source_fence,
                content_sha256: evidence.canonical_content_sha256.clone(),
                verified_at_unix_ms: evidence.accepted_at_unix_ms,
            }),
            updated_at_unix_ms: evidence.accepted_at_unix_ms,
        });
    }
    for (item_id, stored) in &latest_sessions {
        if !roster_entries.contains_key(*item_id) || credential_evidence.contains_key(*item_id) {
            continue;
        }
        let source_fence = stage2_session_source_fence(&stored.session)?;
        let review = snapshot.reviews.get(&review_key(
            ResourceReviewStage::Stage2,
            &stored.session.session_id.to_string(),
        ));
        let state = review.map_or_else(
            || slot_state_from_stage2_session(stored.session.state),
            |review| slot_state_from_review(review.header.state),
        );
        item_reviews.push(Stage2ItemReviewSnapshot {
            item_id: stored.session.item_id.clone(),
            source_record_id: stored.session.source.record_id.clone(),
            source_publication_revision: stored.session.source.publication_revision,
            generation: stored.session.generation,
            source_fence_sha256: source_fence,
            state,
            publication: review.and_then(active_publication).cloned(),
            updated_at_unix_ms: review.map_or(stored.updated_at_unix_ms, |review| {
                review
                    .header
                    .updated_at_unix_ms
                    .max(stored.updated_at_unix_ms)
            }),
        });
    }
    let information = if roster_items.is_empty() {
        let source_fence = current_fence(&aggregate_fence)?;
        project_stage2_information_slot(
            Stage1CurrentRosterSnapshot {
                owner_id: &snapshot.owner_id,
                resource_id: snapshot.resource.resource_id,
                generation: roster.source_generation,
                aggregate_source_fence_sha256: &aggregate_fence,
                roster_sha256: &roster.roster_sha256,
                items: &roster_items,
            },
            &item_reviews,
            Some(ResourceReviewNotApplicableEvidence {
                reason_code: "stage1_roster_has_no_items".to_owned(),
                declared_by: "system:resource-control-plane".to_owned(),
                source_fence,
                declared_at_unix_ms: snapshot.updated_at_unix_ms,
            }),
            snapshot.updated_at_unix_ms,
        )?
    } else {
        project_stage2_information_slot(
            Stage1CurrentRosterSnapshot {
                owner_id: &snapshot.owner_id,
                resource_id: snapshot.resource.resource_id,
                generation: roster.source_generation,
                aggregate_source_fence_sha256: &aggregate_fence,
                roster_sha256: &roster.roster_sha256,
                items: &roster_items,
            },
            &item_reviews,
            None,
            snapshot.updated_at_unix_ms,
        )?
    };
    let tasks = snapshot
        .stage2_package_runs
        .iter()
        .map(|package| {
            let sessions = package
                .session_ids
                .iter()
                .map(|session_id| {
                    snapshot
                        .stage2_sessions
                        .iter()
                        .find(|stored| stored.session.session_id == session_id.to_string())
                        .map(|stored| stored.session.clone())
                        .ok_or_else(|| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let observed_parts = sessions
                .iter()
                .map(stage2_session_source_fence)
                .collect::<Result<Vec<_>, _>>()?;
            let mut current_parts = Vec::with_capacity(sessions.len());
            let mut dependency_state = ResourceTaskDependencyState::Current;
            for session in &sessions {
                let Some(entry) = roster_entries.get(session.item_id.as_str()) else {
                    dependency_state = ResourceTaskDependencyState::Stale;
                    current_parts.push(aggregate_fence.clone());
                    continue;
                };
                let current = expected_fences
                    .get(&entry.item_id)
                    .expect("current roster item fence")
                    .clone();
                if !stage2_source_matches_roster(session, entry)
                    || stage2_session_source_fence(session)? != current
                {
                    dependency_state = ResourceTaskDependencyState::Stale;
                }
                current_parts.push(current);
            }
            let observed = stage2_package_source_fence(package, &observed_parts)?;
            let current = stage2_package_source_fence(package, &current_parts)?;
            let package_reviews = sessions
                .iter()
                .map(|session| {
                    snapshot.reviews.get(&review_key(
                        ResourceReviewStage::Stage2,
                        &session.session_id,
                    ))
                })
                .collect::<Vec<_>>();
            let all_reviews_published = package_reviews.iter().all(|review| {
                review.is_some_and(|review| {
                    review.header.state == ResourceReviewState::Published
                        && active_publication(review).is_some()
                })
            });
            let any_review_publishing = package_reviews.iter().any(|review| {
                review.is_some_and(|review| review.header.state == ResourceReviewState::Publishing)
            });
            let any_review_failed = package_reviews.iter().any(|review| {
                review.is_some_and(|review| {
                    matches!(
                        review.header.state,
                        ResourceReviewState::Returned
                            | ResourceReviewState::Rejected
                            | ResourceReviewState::IntegrityBlocked
                    )
                })
            });
            let updated_at_unix_ms = package_reviews
                .iter()
                .filter_map(|review| review.map(|review| review.header.updated_at_unix_ms))
                .chain(sessions.iter().filter_map(|session| {
                    snapshot
                        .stage2_sessions
                        .iter()
                        .find(|stored| stored.session.session_id == session.session_id)
                        .map(|stored| stored.updated_at_unix_ms)
                }))
                .fold(package.updated_at_unix_ms, u64::max);
            project_stage2_package_task(Stage2PackageTaskProjectionInput {
                package_run_id: package.package_run_id,
                owner_id: &package.owner_id,
                resource_id: package.resource_id,
                generation: package.generation,
                revision: package.revision,
                state: package.state,
                sessions: &sessions,
                observed_source_fence_sha256: &observed,
                current_source_fence_sha256: &current,
                dependency_state,
                roster_generation: Some(roster.source_generation),
                all_reviews_published,
                any_review_publishing,
                any_review_failed,
                updated_at_unix_ms,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((information, tasks))
}

fn project_live_stage3(
    snapshot: &LiveResourceSnapshot,
) -> Result<(ResourceKnowledgeReviewSlot, Vec<ResourceTaskProjection>), ResourceControlPlaneError> {
    // Stage 3 publishes directly into the formal knowledge ledger. It is not
    // a human-review slot and its durable batch is projected by the global
    // activity stream instead of the per-resource review task list.
    let current_fence = &snapshot.catalog_source_fence_sha256;
    let knowledge = project_stage3_knowledge_slot(Stage3KnowledgeRollupInput {
        owner_id: &snapshot.owner_id,
        resource_id: snapshot.resource.resource_id,
        current_source_fence_sha256: current_fence,
        session: None,
        review_state: None,
        corpus: None,
        publication: None,
        not_applicable: Some(ResourceReviewNotApplicableEvidence {
            reason_code: "resource.stage3.review_not_required".to_owned(),
            declared_by: "system:resource-control-plane".to_owned(),
            source_fence: self::current_fence(current_fence)?,
            declared_at_unix_ms: snapshot.updated_at_unix_ms,
        }),
        updated_at_unix_ms: snapshot.updated_at_unix_ms,
    })?;
    Ok((knowledge, Vec::new()))
}

#[cfg(test)]
fn current_stage3_projection_source<'a>(
    sessions: &'a [ResourceStage3Session],
    no_session_fallback_fence: &'a str,
) -> (Option<&'a ResourceStage3Session>, &'a str) {
    // Stage 3 owns material currentness. Catalog credential revision is the
    // Stage 1/YCR revision and can change for an item-only structure save.
    // Publish/query revalidate the controlled file and its content digest;
    // this read projection must not invent a knowledge-source change first.
    let selected = sessions.iter().max_by_key(|session| {
        (
            session.updated_at_unix_ms,
            session.generation,
            &session.session_id,
        )
    });
    let current_fence = selected.map_or(no_session_fallback_fence, |session| {
        session.source.source_fence_sha256.as_str()
    });
    (selected, current_fence)
}

#[cfg(test)]
fn current_stage3_subject_fence<'a>(
    sessions: &'a [ResourceStage3Session],
    subject: &ResourceStage3Subject,
    no_session_fallback_fence: &'a str,
) -> &'a str {
    sessions
        .iter()
        .filter(|session| session.source.subject == *subject)
        .max_by_key(|session| {
            (
                session.generation,
                session.updated_at_unix_ms,
                &session.session_id,
            )
        })
        .map_or(no_session_fallback_fence, |session| {
            session.source.source_fence_sha256.as_str()
        })
}

#[cfg(test)]
fn stage3_source_is_supported(
    boundary_kind: ResourceBoundaryKind,
    primary_entry_ref: &str,
) -> bool {
    boundary_kind == ResourceBoundaryKind::SingleFile
        && stage3_text_extension_supported(primary_entry_ref)
}

pub fn stage2_session_source_fence(
    session: &ResourceStage2Session,
) -> Result<String, ResourceControlPlaneError> {
    resource_review_payload_sha256(&json!({
        "source": &session.source,
        "source_schema_manifest_sha256": &session.source_schema_manifest_sha256,
        "stage1_fact_context_sha256": &session.stage1_fact_context.context_sha256,
    }))
    .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))
}

fn stage2_package_source_fence(
    package: &Stage2PackageRunRecord,
    item_fences: &[String],
) -> Result<String, ResourceControlPlaneError> {
    if package.package_run_id == 0
        || package.generation == 0
        || item_fences.is_empty()
        || item_fences.iter().any(|fence| {
            fence.len() != 64
                || !fence
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
    {
        return Err(live_error(ResourceControlPlaneErrorKind::StorageIntegrity));
    }
    let mut digest = Sha256::new();
    digest.update(b"yichen.resource.stage2.package-source.v1\0");
    digest.update(package.package_run_id.to_be_bytes());
    digest.update(package.generation.to_be_bytes());
    for fence in item_fences {
        digest.update(fence.as_bytes());
        digest.update(b"\0");
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn review_key(stage: ResourceReviewStage, payload_ref: &str) -> String {
    let stage = match stage {
        ResourceReviewStage::Stage2 => "stage2",
        ResourceReviewStage::Stage3 => "stage3",
    };
    format!("{stage}:{payload_ref}")
}

fn active_publication(review: &StoredCommonReview) -> Option<&ResourceReviewPublicationEvidence> {
    (review.header.state == ResourceReviewState::Published)
        .then_some(review.publication.as_ref())
        .flatten()
}

fn stage2_source_matches_roster(
    session: &ResourceStage2Session,
    entry: &crate::stage1_direct::Stage1DirectPublishedRosterEntry,
) -> bool {
    session.item_id == entry.item_id
        && session.source.record_id == entry.record_id
        && session.source.publication_revision == entry.publication_revision
        && session.source.data_revision == entry.data_revision
        && session.source.index_revision == entry.index_revision
        && session.source.stage_id == entry.stage_id
        && session.source.schema_manifest_sha256 == entry.schema_manifest_sha256
}

fn stage2_roster_entry_fence(
    entry: &crate::stage1_direct::Stage1DirectPublishedRosterEntry,
) -> Result<String, ResourceControlPlaneError> {
    sha256_json(&json!({
        "schema_id": "yichen.resource.stage2.expected_source_fence",
        "schema_version": 2,
        "item_id": entry.item_id,
        "record_id": entry.record_id,
        "publication_revision": entry.publication_revision,
        "data_revision": entry.data_revision,
        "index_revision": entry.index_revision,
        "stage_id": entry.stage_id,
        "schema_manifest_sha256": entry.schema_manifest_sha256,
        "boundary_sha256": entry.boundary.row_sha256,
    }))
}

fn aggregate_stage2_roster_fence(
    roster: &Stage1DirectPublishedRoster,
    item_fences: &BTreeMap<String, String>,
) -> Result<String, ResourceControlPlaneError> {
    sha256_json(&json!({
        "schema_id": "yichen.resource.stage2.current_roster_fence",
        "schema_version": 1,
        "resource_id": roster.resource_id,
        "source_generation": roster.source_generation,
        "roster_sha256": roster.roster_sha256,
        "item_fences": item_fences,
    }))
}

pub fn catalog_resource_source_fence(
    resource: &ResourceManagerResourceInfo,
) -> Result<String, ResourceControlPlaneError> {
    sha256_json(&json!({
        "schema_id": "yichen.resource.catalog_source_fence",
        "schema_version": 1,
        "entry_id": resource.entry_id,
        "resource_id": resource.resource_id,
        "record_revision": resource.record_revision,
        "credential_revision": resource.credential_revision,
        "credential_modified_at_unix_ms": resource.credential_modified_at_unix_ms,
        "credential_size_bytes": resource.credential_size_bytes,
        "folder_modified_at_unix_ms": resource.script_facts.folder_modified_at_unix_ms,
        "total_size_bytes": resource.total_size_bytes,
    }))
}

fn mutation_identity_inventory(
    resource: &ResourceManagerResourceInfo,
) -> ResourceMutationIdentityInventory {
    let mut items = resource
        .items
        .iter()
        .map(|item| {
            let mut source_refs = item.source_refs.clone();
            source_refs.sort_by(|left, right| {
                (left.relative_ref.as_str(), left.role.as_str())
                    .cmp(&(right.relative_ref.as_str(), right.role.as_str()))
            });
            source_refs.dedup_by(|left, right| {
                left.relative_ref == right.relative_ref && left.role == right.role
            });
            ResourceMutationItemInventory {
                item_id: item.item_id.clone(),
                boundary_kind: item.boundary_kind,
                source_refs,
            }
        })
        .collect::<Vec<_>>();
    items.sort_by(|left, right| left.item_id.cmp(&right.item_id));
    ResourceMutationIdentityInventory {
        resource_id: resource.resource_id,
        entry_id: resource.entry_id.clone(),
        package_name: resource.package_name.clone(),
        absolute_folder_path: resource.absolute_folder_path.clone(),
        credential_absolute_path: resource.credential_absolute_path.clone(),
        credential_file_name: resource.credential_file_name.clone(),
        boundary_kind: resource.script_facts.boundary_kind,
        items,
    }
}

fn append_identity_mutation_local_blockers(
    resource: &ResourceManagerResourceInfo,
    operation: &ResourceMutationOperation,
    blockers: &mut Vec<ResourceMutationLocalBlocker>,
) {
    let ResourceMutationOperation::Split { outputs } = operation else {
        return;
    };
    let mut code = None;
    if resource.script_facts.primary_entry_ref != "."
        || !matches!(
            resource.script_facts.boundary_kind,
            ResourceBoundaryKind::Directory | ResourceBoundaryKind::MultipleEntries
        )
    {
        code = Some("resource.mutation.split_root_boundary_required");
    } else {
        let selected = outputs
            .iter()
            .flat_map(|output| output.item_ids.iter().map(String::as_str))
            .collect::<BTreeSet<_>>();
        let by_id = resource
            .items
            .iter()
            .map(|item| (item.item_id.as_str(), item))
            .collect::<BTreeMap<_, _>>();
        if selected.len() >= resource.items.len()
            || selected.iter().any(|item_id| !by_id.contains_key(item_id))
        {
            code = Some("resource.mutation.split_item_partition_invalid");
        } else {
            let mut move_refs = Vec::new();
            for item_id in selected {
                let item = by_id[item_id];
                let refs = item
                    .source_refs
                    .iter()
                    .filter(|source| {
                        matches!(
                            source.role.as_str(),
                            "resource_boundary" | "candidate_source"
                        )
                    })
                    .collect::<Vec<_>>();
                if refs.is_empty()
                    || !matches!(
                        item.boundary_kind,
                        Some(ResourceBoundaryKind::SingleFile | ResourceBoundaryKind::Directory)
                    )
                    || refs.iter().any(|source| {
                        !portable_mutation_ref(&source.relative_ref)
                            || source.relative_ref == resource.credential_file_name
                    })
                {
                    code = Some("resource.mutation.split_item_source_not_movable");
                    break;
                }
                move_refs.extend(refs.into_iter().map(|source| source.relative_ref.as_str()));
            }
            move_refs.sort_unstable();
            if move_refs.windows(2).any(|pair| {
                pair[0] == pair[1]
                    || pair[1]
                        .strip_prefix(pair[0])
                        .is_some_and(|suffix| suffix.starts_with('/'))
            }) {
                code = Some("resource.mutation.split_item_sources_overlap");
            } else if outputs.iter().any(|output| {
                output.item_ids.iter().any(|item_id| {
                    by_id.get(item_id.as_str()).is_some_and(|item| {
                        item.source_refs.iter().any(|source| {
                            matches!(
                                source.role.as_str(),
                                "resource_boundary" | "candidate_source"
                            ) && source
                                .relative_ref
                                .eq_ignore_ascii_case(&output.credential_file_name)
                        })
                    })
                })
            }) {
                code = Some("resource.mutation.split_item_source_not_movable");
            }
        }
    }
    if code.is_none() {
        let source = Path::new(&resource.absolute_folder_path);
        let Some(parent) = source.parent() else {
            code = Some("resource.mutation.split_container_parent_unavailable");
            if let Some(code) = code {
                blockers.push(catalog_mutation_blocker(
                    resource.resource_id,
                    operation.kind(),
                    code,
                ));
            }
            return;
        };
        if outputs
            .iter()
            .any(|output| parent.join(&output.container_name).exists())
        {
            code = Some("resource.mutation.split_output_container_exists");
        }
    }
    if let Some(code) = code {
        blockers.push(catalog_mutation_blocker(
            resource.resource_id,
            operation.kind(),
            code,
        ));
    }
}

fn append_merge_catalog_blockers(
    resources: &[ResourceManagerResourceInfo],
    operation: &ResourceMutationOperation,
    inventories: &mut [ResourceMutationResourceInventory],
) -> Result<(), ResourceControlPlaneError> {
    let ResourceMutationOperation::Merge {
        destination_resource_id,
        source_placements,
    } = operation
    else {
        return Ok(());
    };
    let by_id = resources
        .iter()
        .map(|resource| (resource.resource_id, resource))
        .collect::<BTreeMap<_, _>>();
    let destination = by_id
        .get(destination_resource_id)
        .ok_or_else(|| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
    let destination_folder = Path::new(&destination.absolute_folder_path);
    let destination_root = destination_folder
        .canonicalize()
        .map_err(|_| live_error(ResourceControlPlaneErrorKind::RevisionConflict))?;
    for placement in source_placements {
        let source = by_id
            .get(&placement.source_resource_id)
            .ok_or_else(|| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
        let source_folder = Path::new(&source.absolute_folder_path);
        let blocker = match source_folder.canonicalize() {
            Err(_) => Some("resource.mutation.merge_source_container_unavailable"),
            Ok(source_root)
                if source_root.starts_with(&destination_root)
                    || destination_root.starts_with(&source_root) =>
            {
                Some("resource.mutation.merge_nested_containers_not_supported")
            }
            Ok(source_root)
                if source_root.components().next() != destination_root.components().next() =>
            {
                Some("resource.mutation.merge_cross_volume_not_supported")
            }
            Ok(_)
                if destination_root
                    .join(&placement.destination_child_name)
                    .exists() =>
            {
                Some("resource.mutation.merge_destination_child_exists")
            }
            Ok(_) => None,
        };
        if let Some(code) = blocker
            && let Some(inventory) = inventories
                .iter_mut()
                .find(|inventory| inventory.resource_id == placement.source_resource_id)
        {
            inventory.local_blockers.push(catalog_mutation_blocker(
                placement.source_resource_id,
                operation.kind(),
                code,
            ));
            inventory.local_blockers.sort();
            inventory.local_blockers.dedup();
            inventory
                .validate()
                .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
        }
    }
    Ok(())
}

fn portable_mutation_ref(value: &str) -> bool {
    value != "."
        && !value.is_empty()
        && !Path::new(value).is_absolute()
        && Path::new(value)
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
}

fn catalog_mutation_blocker(
    resource_id: u64,
    operation: ResourceMutationOperationKind,
    code: &str,
) -> ResourceMutationLocalBlocker {
    ResourceMutationLocalBlocker {
        resource_id,
        operation,
        stage: None,
        subject_id: None,
        code: code.to_owned(),
    }
}

fn resource_projection_updated_at(
    resource: &ResourceManagerResourceInfo,
    catalog_updated_at_unix_ms: u64,
) -> u64 {
    [
        resource.credential_updated_at_unix_ms,
        resource.indexed_at_unix_ms.unwrap_or(0),
        resource.script_facts.observed_at_unix_ms,
        resource.credential_modified_at_unix_ms.unwrap_or(0),
    ]
    .into_iter()
    .max()
    .unwrap_or(catalog_updated_at_unix_ms)
    .max(1)
}

fn sha256_json<T: Serialize>(value: &T) -> Result<String, ResourceControlPlaneError> {
    let bytes = serde_json::to_vec(value)
        .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn current_fence(value: &str) -> Result<ResourceSourceFenceProjection, ResourceControlPlaneError> {
    validate_sha256(value)?;
    Ok(ResourceSourceFenceProjection {
        observed_sha256: Some(value.to_owned()),
        current_sha256: Some(value.to_owned()),
        verification: ResourceSourceFenceVerification::Current,
    })
}

fn projected_fence(
    observed: &str,
    current: &str,
) -> Result<ResourceSourceFenceProjection, ResourceControlPlaneError> {
    validate_sha256(observed)?;
    validate_sha256(current)?;
    Ok(ResourceSourceFenceProjection {
        observed_sha256: Some(observed.to_owned()),
        current_sha256: Some(current.to_owned()),
        verification: if observed == current {
            ResourceSourceFenceVerification::Current
        } else {
            ResourceSourceFenceVerification::Stale
        },
    })
}

fn empty_facts_slot(
    state: ResourceReviewSlotState,
    attention: ResourceAttentionDisposition,
    current_source_fence_sha256: &str,
    updated_at_unix_ms: u64,
) -> Result<ResourceFactsReviewSlot, ResourceControlPlaneError> {
    facts_slot_with_state(
        state,
        attention,
        current_source_fence_sha256,
        current_source_fence_sha256,
        None,
        0,
        0,
        0,
        0,
        updated_at_unix_ms,
    )
}

#[allow(clippy::too_many_arguments)]
fn facts_slot_with_state(
    state: ResourceReviewSlotState,
    attention: ResourceAttentionDisposition,
    observed_source_fence_sha256: &str,
    current_source_fence_sha256: &str,
    generation: Option<u64>,
    required_unit_count: u64,
    pending_unit_count: u64,
    publishing_unit_count: u64,
    verified_receipt_count: u64,
    updated_at_unix_ms: u64,
) -> Result<ResourceFactsReviewSlot, ResourceControlPlaneError> {
    let slot = ResourceFactsReviewSlot {
        basis: ResourceReviewSlotBasis {
            requirement: ResourceReviewSlotRequirement::Required,
            state,
            attention,
            generation,
            source_fence: projected_fence(
                observed_source_fence_sha256,
                current_source_fence_sha256,
            )?,
            publication: None,
            updated_at_unix_ms,
        },
        required_unit_count,
        pending_unit_count,
        publishing_unit_count,
        verified_receipt_count,
    };
    slot.validate()
        .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
    Ok(slot)
}

fn empty_information_slot(
    state: ResourceReviewSlotState,
    attention: ResourceAttentionDisposition,
    current_source_fence_sha256: &str,
    updated_at_unix_ms: u64,
) -> Result<ResourceInformationReviewSlot, ResourceControlPlaneError> {
    let slot = ResourceInformationReviewSlot {
        basis: ResourceReviewSlotBasis {
            requirement: ResourceReviewSlotRequirement::Required,
            state,
            attention,
            generation: None,
            source_fence: current_fence(current_source_fence_sha256)?,
            publication: None,
            updated_at_unix_ms,
        },
        roster_sha256: Some(current_source_fence_sha256.to_owned()),
        roster_item_count: 0,
        non_published_item_count: 0,
        published_item_count: 0,
        missing_item_count: 0,
    };
    slot.validate()
        .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
    Ok(slot)
}

#[cfg(test)]
fn empty_knowledge_slot(
    state: ResourceReviewSlotState,
    attention: ResourceAttentionDisposition,
    current_source_fence_sha256: &str,
    updated_at_unix_ms: u64,
) -> Result<ResourceKnowledgeReviewSlot, ResourceControlPlaneError> {
    knowledge_slot_with_state(
        state,
        attention,
        current_source_fence_sha256,
        current_source_fence_sha256,
        None,
        updated_at_unix_ms,
    )
}

#[cfg(test)]
fn knowledge_slot_with_state(
    state: ResourceReviewSlotState,
    attention: ResourceAttentionDisposition,
    observed_source_fence_sha256: &str,
    current_source_fence_sha256: &str,
    generation: Option<u64>,
    updated_at_unix_ms: u64,
) -> Result<ResourceKnowledgeReviewSlot, ResourceControlPlaneError> {
    let slot = ResourceKnowledgeReviewSlot {
        basis: ResourceReviewSlotBasis {
            requirement: ResourceReviewSlotRequirement::Required,
            state,
            attention,
            generation,
            source_fence: projected_fence(
                observed_source_fence_sha256,
                current_source_fence_sha256,
            )?,
            publication: None,
            updated_at_unix_ms,
        },
        corpus_id: None,
        corpus_version: None,
        candidate_manifest_sha256: None,
        test_only: false,
    };
    slot.validate()
        .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
    Ok(slot)
}

const fn slot_state_from_review(state: ResourceReviewState) -> ResourceReviewSlotState {
    match state {
        ResourceReviewState::Pending => ResourceReviewSlotState::Review,
        ResourceReviewState::Publishing => ResourceReviewSlotState::Publishing,
        ResourceReviewState::Published => ResourceReviewSlotState::Published,
        ResourceReviewState::Returned => ResourceReviewSlotState::Returned,
        ResourceReviewState::Rejected => ResourceReviewSlotState::Rejected,
        ResourceReviewState::Stale => ResourceReviewSlotState::Stale,
        ResourceReviewState::IntegrityBlocked => ResourceReviewSlotState::IntegrityBlocked,
    }
}

const fn slot_state_from_stage2_session(
    state: ResourceStage2SessionState,
) -> ResourceReviewSlotState {
    match state {
        ResourceStage2SessionState::Prepared => ResourceReviewSlotState::Queued,
        ResourceStage2SessionState::Running
        | ResourceStage2SessionState::Paused
        | ResourceStage2SessionState::Cancelling => ResourceReviewSlotState::Running,
        ResourceStage2SessionState::ReadyForReview => ResourceReviewSlotState::Review,
        ResourceStage2SessionState::Failed => ResourceReviewSlotState::Failed,
        ResourceStage2SessionState::Cancelled => ResourceReviewSlotState::Cancelled,
        ResourceStage2SessionState::Frozen => ResourceReviewSlotState::Stale,
    }
}

fn summary_matches_filter(
    summary: &ResourceControlPlaneSummary,
    filter: &ResourceControlPlaneListFilter,
) -> bool {
    filter
        .resource_id
        .is_none_or(|resource_id| summary.resource_id == resource_id)
        && filter
            .complete
            .is_none_or(|complete| summary.complete == complete)
        && filter
            .action_required
            .is_none_or(|required| summary.action_required == required)
        && (filter.review_states.is_empty()
            || [
                summary.facts_state,
                summary.information_state,
                summary.knowledge_state,
            ]
            .iter()
            .any(|state| filter.review_states.contains(state)))
        && filter.review_slots.iter().all(|predicate| {
            let state = match predicate.slot {
                ResourceReviewSlotKind::Facts => summary.facts_state,
                ResourceReviewSlotKind::Information => summary.information_state,
                ResourceReviewSlotKind::Knowledge => summary.knowledge_state,
            };
            predicate.states.contains(&state)
        })
        && (filter.task_states.is_empty()
            || summary
                .task_states
                .iter()
                .any(|state| filter.task_states.contains(state)))
        && (filter.task_stages.is_empty()
            || summary
                .task_stages
                .iter()
                .any(|stage| filter.task_stages.contains(stage)))
}

fn summary_order(
    left: &ResourceControlPlaneSummary,
    right: &ResourceControlPlaneSummary,
) -> std::cmp::Ordering {
    (
        right.updated_at_unix_ms,
        right.resource_id,
        right.projection_revision,
    )
        .cmp(&(
            left.updated_at_unix_ms,
            left.resource_id,
            left.projection_revision,
        ))
}

fn summary_is_before(
    summary: &ResourceControlPlaneSummary,
    cursor: &ResourceControlPlaneCursor,
) -> bool {
    (
        summary.updated_at_unix_ms,
        summary.resource_id,
        summary.projection_revision,
    ) < (
        cursor.updated_at_unix_ms,
        cursor.resource_id,
        cursor.projection_revision,
    )
}

fn task_order(left: &ResourceTaskProjection, right: &ResourceTaskProjection) -> std::cmp::Ordering {
    (
        right.updated_at_unix_ms,
        right.resource_id,
        right.task_id.as_str(),
    )
        .cmp(&(
            left.updated_at_unix_ms,
            left.resource_id,
            left.task_id.as_str(),
        ))
}

fn task_is_before(task: &ResourceTaskProjection, cursor: &ResourceControlPlaneTaskCursor) -> bool {
    (
        task.updated_at_unix_ms,
        task.resource_id,
        task.task_id.as_str(),
    ) < (
        cursor.updated_at_unix_ms,
        cursor.resource_id,
        cursor.task_id.as_str(),
    )
}

fn projection_content_eq(
    left: &ResourceControlPlaneDetail,
    right: &ResourceControlPlaneDetail,
) -> bool {
    let mut left = left.clone();
    let mut right = right.clone();
    left.rollup.projection_revision = 1;
    right.rollup.projection_revision = 1;
    left.summary = ResourceControlPlaneSummary::from_detail(&left);
    right.summary = ResourceControlPlaneSummary::from_detail(&right);
    left == right
}

fn required_u64(row: &postgres::Row, field: &str) -> Result<u64, ResourceControlPlaneError> {
    u64::try_from(row.get::<_, i64>(field))
        .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))
}

fn optional_u64(
    row: &postgres::Row,
    field: &str,
) -> Result<Option<u64>, ResourceControlPlaneError> {
    row.get::<_, Option<i64>>(field)
        .map(u64::try_from)
        .transpose()
        .map_err(|_| live_error(ResourceControlPlaneErrorKind::StorageIntegrity))
}

fn to_i64(value: u64) -> Result<i64, ResourceControlPlaneError> {
    i64::try_from(value).map_err(|_| live_error(ResourceControlPlaneErrorKind::InvalidInput))
}

fn validate_owner(owner_id: &str) -> Result<(), ResourceControlPlaneError> {
    if owner_id.trim().is_empty() || owner_id.len() > 128 || owner_id.chars().any(char::is_control)
    {
        return Err(live_error(ResourceControlPlaneErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_sha256(value: &str) -> Result<(), ResourceControlPlaneError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return Err(live_error(ResourceControlPlaneErrorKind::StorageIntegrity));
    }
    Ok(())
}

const fn live_error(kind: ResourceControlPlaneErrorKind) -> ResourceControlPlaneError {
    ResourceControlPlaneError::new(kind)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage3_service::{
        PrepareStage3SessionRequest, PrepareStage3SourceRefRequest, prepare_stage3_session,
        prepare_stage3_source_ref, stage3_default_start_selection,
    };
    use yichen_contracts::{ResourceTaskStage, ResourceTaskState};

    fn digest(byte: char) -> String {
        byte.to_string().repeat(64)
    }

    #[test]
    fn current_direct_roster_uses_portable_ycr_identity_not_local_execution_state() {
        let catalog = BTreeSet::from(["item-a", "item-b"]);
        let partial_roster = BTreeSet::from(["item-a"]);
        assert!(published_stage1_roster_identity_is_current(
            7,
            Some(11),
            &catalog,
            7,
            11,
            &partial_roster,
        ));
        assert!(!published_stage1_roster_identity_is_current(
            7,
            Some(12),
            &catalog,
            7,
            11,
            &partial_roster,
        ));
    }

    #[test]
    fn stage1_source_fence_accepts_only_the_owned_runtime_and_review_revisions() {
        let session_fence = digest('a');
        let catalog_fence = digest('b');

        let project_fence = |run_status,
                             run_feedback,
                             run_retry,
                             resource_revision,
                             resource_status,
                             indexed_at,
                             resource_feedback,
                             resource_retry,
                             active_review| {
            current_stage1_source_fence(CurrentStage1SourceFenceInput {
                direct_session_generation: Some(4),
                structure_publication_recorded: None,
                run_expected_revision: 1,
                run_status,
                run_last_feedback_code: run_feedback,
                run_next_retry_at_unix_ms: run_retry,
                resource_record_revision: resource_revision,
                resource_status,
                resource_indexed_at_unix_ms: indexed_at,
                resource_last_feedback_code: resource_feedback,
                resource_next_retry_at_unix_ms: resource_retry,
                active_review,
                observed_source_fence_sha256: &session_fence,
                catalog_source_fence_sha256: &catalog_fence,
            })
        };

        assert_eq!(
            project_fence(
                ResourceManagerIndexRunStatus::Running,
                None,
                None,
                4,
                ResourceManagerIndexStatus::Indexing,
                None,
                None,
                None,
                false,
            ),
            session_fence,
            "a running direct session owns its claimed generation"
        );
        assert_eq!(
            project_fence(
                ResourceManagerIndexRunStatus::Completed,
                Some(STAGE1_REVIEW_PENDING_CODE),
                None,
                5,
                ResourceManagerIndexStatus::Unindexed,
                None,
                Some(STAGE1_REVIEW_PENDING_CODE),
                None,
                true,
            ),
            session_fence,
            "ReviewReady owns exactly one catalog revision for review-pending projection"
        );
        assert_eq!(
            project_fence(
                ResourceManagerIndexRunStatus::Completed,
                Some(STAGE1_REVIEW_PENDING_CODE),
                None,
                5,
                ResourceManagerIndexStatus::UpdatePending,
                Some(10),
                Some(STAGE1_REVIEW_PENDING_CODE),
                None,
                true,
            ),
            session_fence,
            "an already-indexed resource uses the UpdatePending ReviewReady profile"
        );

        assert_eq!(
            current_stage1_source_fence(CurrentStage1SourceFenceInput {
                direct_session_generation: None,
                structure_publication_recorded: None,
                run_expected_revision: 7,
                run_status: ResourceManagerIndexRunStatus::Completed,
                run_last_feedback_code: None,
                run_next_retry_at_unix_ms: None,
                resource_record_revision: 7,
                resource_status: ResourceManagerIndexStatus::Unindexed,
                resource_indexed_at_unix_ms: None,
                resource_last_feedback_code: None,
                resource_next_retry_at_unix_ms: None,
                active_review: false,
                observed_source_fence_sha256: &session_fence,
                catalog_source_fence_sha256: &catalog_fence,
            }),
            session_fence,
            "legacy runs without a direct session retain their strict expected revision fence"
        );

        for (record_revision, active_review) in [(5, false), (4, true), (6, true)] {
            assert_eq!(
                project_fence(
                    ResourceManagerIndexRunStatus::Completed,
                    Some(STAGE1_REVIEW_PENDING_CODE),
                    None,
                    record_revision,
                    ResourceManagerIndexStatus::Unindexed,
                    None,
                    Some(STAGE1_REVIEW_PENDING_CODE),
                    None,
                    active_review,
                ),
                catalog_fence,
                "unowned revision {record_revision} with active_review={active_review} must remain stale"
            );
        }

        let invalid_review_profiles = [
            (
                ResourceManagerIndexRunStatus::Running,
                Some(STAGE1_REVIEW_PENDING_CODE),
                None,
                ResourceManagerIndexStatus::Unindexed,
                Some(STAGE1_REVIEW_PENDING_CODE),
                None,
            ),
            (
                ResourceManagerIndexRunStatus::Completed,
                Some("resource.index_completed"),
                None,
                ResourceManagerIndexStatus::Unindexed,
                Some(STAGE1_REVIEW_PENDING_CODE),
                None,
            ),
            (
                ResourceManagerIndexRunStatus::Completed,
                Some(STAGE1_REVIEW_PENDING_CODE),
                Some(20),
                ResourceManagerIndexStatus::Unindexed,
                Some(STAGE1_REVIEW_PENDING_CODE),
                None,
            ),
            (
                ResourceManagerIndexRunStatus::Completed,
                Some(STAGE1_REVIEW_PENDING_CODE),
                None,
                ResourceManagerIndexStatus::Unindexed,
                Some("resource.index_completed"),
                None,
            ),
            (
                ResourceManagerIndexRunStatus::Completed,
                Some(STAGE1_REVIEW_PENDING_CODE),
                None,
                ResourceManagerIndexStatus::Unindexed,
                Some(STAGE1_REVIEW_PENDING_CODE),
                Some(20),
            ),
        ];
        for (run_status, run_feedback, run_retry, status, resource_feedback, resource_retry) in
            invalid_review_profiles
        {
            assert_eq!(
                project_fence(
                    run_status,
                    run_feedback,
                    run_retry,
                    5,
                    status,
                    None,
                    resource_feedback,
                    resource_retry,
                    true,
                ),
                catalog_fence,
                "an incomplete terminal review profile must fail closed"
            );
        }
    }

    fn completed_structure_snapshot(
        record_revision: u64,
        publication_recorded: bool,
    ) -> LiveResourceSnapshot {
        let resource = serde_json::from_value(json!({
            "entry_id": "entry-structure",
            "resource_id": 1,
            "record_revision": record_revision,
            "package_name": "Example",
            "absolute_folder_path": "C:/fixture/example",
            "credential_absolute_path": "C:/fixture/example/example.ycr",
            "credential_file_name": "example.ycr",
            "credential_revision": 2,
            "credential_updated_at_unix_ms": 10,
            "status": 0,
            "total_size_bytes": 8,
            "keywords": [],
            "item_count": 1,
            "item_summary": [],
            "script_facts": {
                "boundary_kind": "single_file",
                "primary_entry_ref": "example.txt",
                "total_size_bytes": 8,
                "observed_at_unix_ms": 10,
                "extractor_id": "resource.test",
                "extractor_version": "1",
                "completeness": "complete"
            },
            "llm_semantics": {},
            "items": [{
                "item_id": "item-structure",
                "source_labels": ["example.txt"],
                "boundary_kind": "single_file",
                "script_facts": {
                    "total_size_bytes": 8,
                    "inspected_at_unix_ms": 10,
                    "detected_formats": ["txt"],
                    "facets": [],
                    "completeness": "complete"
                },
                "llm_semantics": {}
            }]
        }))
        .expect("single-file formal structure without facts");
        let catalog_fence = catalog_resource_source_fence(&resource).expect("catalog fence");
        LiveResourceSnapshot {
            owner_id: "owner-structure".to_owned(),
            resource,
            updated_at_unix_ms: 11,
            catalog_source_fence_sha256: catalog_fence.clone(),
            stage1_published_source_fence_sha256: catalog_fence.clone(),
            stage1_current_source_fence_sha256: catalog_fence,
            roster: RosterSnapshot::Missing,
            stage1: Some(StoredStage1Run {
                run: ResourceManagerIndexRun {
                    run_id: "run-structure".to_owned(),
                    batch_id: "batch-structure".to_owned(),
                    entry_id: "entry-structure".to_owned(),
                    expected_revision: 2,
                    status: ResourceManagerIndexRunStatus::Completed,
                    error_code: None,
                    llm_invocation: None,
                    stage1_direct_target_plan: None,
                    created_at_unix_ms: 1,
                    updated_at_unix_ms: 11,
                },
                progress: None,
                generation: 3,
                direct_session_generation: Some(3),
                structure_publication_recorded: Some(publication_recorded),
                run_last_feedback_code: Some(STAGE1_STRUCTURE_COMPLETED_CODE.to_owned()),
                run_next_retry_at_unix_ms: None,
                source_fence_sha256: digest('a'),
            }),
            stage1_review_units: Vec::new(),
            stage1_publications: Vec::new(),
            stage2_completion_evidence: Vec::new(),
            stage2_sessions: Vec::new(),
            stage2_package_runs: Vec::new(),
            stage3_sessions: Vec::new(),
            reviews: BTreeMap::new(),
            active_stage3_corpora: Vec::new(),
        }
    }

    #[test]
    fn completed_structure_run_projects_published_without_publishing_facts() {
        let detail = project_live_resource(completed_structure_snapshot(4, true), 1)
            .expect("current structure projection");
        let [task] = detail.tasks.as_slice() else {
            panic!("expected one Stage1 task");
        };
        assert_eq!(task.task_id, "stage1-run:run-structure");
        assert_eq!(task.state, ResourceTaskState::Published);
        assert_eq!(task.attention, ResourceAttentionDisposition::None);
        assert_eq!(task.progress.basis_points, 10_000);
        assert_eq!(
            task.source_fence.verification,
            ResourceSourceFenceVerification::Current
        );
        assert_eq!(
            detail.rollup.facts.basis.state,
            ResourceReviewSlotState::Missing
        );
        assert!(detail.rollup.facts.basis.publication.is_none());
        assert!(!detail.summary.complete);
    }

    #[test]
    fn completed_structure_run_must_prove_its_own_terminal_revision() {
        for (revision, publication) in [(3, true), (4, false), (5, true)] {
            let detail = project_live_resource(completed_structure_snapshot(revision, publication), 1)
                .expect("unproved or changed source projection");
            assert_eq!(detail.tasks[0].state, ResourceTaskState::Stale);
            assert_eq!(
                detail.tasks[0].source_fence.verification,
                ResourceSourceFenceVerification::Stale
            );
        }

        let mut snapshot = completed_structure_snapshot(4, true);
        snapshot.roster = RosterSnapshot::IntegrityBlocked;
        let detail = project_live_resource(snapshot, 1).expect("integrity-blocked projection");
        assert_ne!(detail.tasks[0].state, ResourceTaskState::Published);
        assert_eq!(
            detail.rollup.facts.basis.state,
            ResourceReviewSlotState::IntegrityBlocked
        );
    }

    #[test]
    fn live_list_filter_requires_each_named_review_slot() {
        let summary = ResourceControlPlaneSummary {
            owner_id: "owner-1".to_owned(),
            resource_id: 7,
            projection_revision: 2,
            facts_state: ResourceReviewSlotState::Published,
            information_state: ResourceReviewSlotState::Review,
            knowledge_state: ResourceReviewSlotState::Missing,
            complete: false,
            action_required: true,
            task_states: vec![ResourceTaskState::Review],
            task_stages: vec![ResourceTaskStage::Stage2],
            task_count: 1,
            updated_at_unix_ms: 10,
        };
        let filter = ResourceControlPlaneListFilter {
            resource_id: None,
            complete: Some(false),
            action_required: Some(true),
            review_states: Vec::new(),
            review_slots: vec![
                yichen_contracts::ResourceReviewSlotPredicate {
                    slot: ResourceReviewSlotKind::Facts,
                    states: vec![ResourceReviewSlotState::Published],
                },
                yichen_contracts::ResourceReviewSlotPredicate {
                    slot: ResourceReviewSlotKind::Information,
                    states: vec![ResourceReviewSlotState::Review],
                },
            ],
            task_states: vec![ResourceTaskState::Review],
            task_stages: vec![ResourceTaskStage::Stage2],
            page_size: 20,
            before: None,
        };
        assert!(summary_matches_filter(&summary, &filter));
        let mut wrong = filter;
        wrong.review_slots[1].states = vec![ResourceReviewSlotState::Published];
        assert!(!summary_matches_filter(&summary, &wrong));
    }

    #[test]
    fn projection_comparison_ignores_only_projection_revision() {
        let facts = empty_facts_slot(
            ResourceReviewSlotState::Missing,
            ResourceAttentionDisposition::UserAction,
            &digest('a'),
            10,
        )
        .expect("facts");
        let information = empty_information_slot(
            ResourceReviewSlotState::Waiting,
            ResourceAttentionDisposition::Dependency,
            &digest('a'),
            10,
        )
        .expect("information");
        let knowledge = empty_knowledge_slot(
            ResourceReviewSlotState::Missing,
            ResourceAttentionDisposition::UserAction,
            &digest('a'),
            10,
        )
        .expect("knowledge");
        let detail = |revision| {
            let mut rollup = ResourceReviewRollup {
                owner_id: "owner-1".to_owned(),
                resource_id: 1,
                projection_revision: revision,
                facts: facts.clone(),
                information: information.clone(),
                knowledge: knowledge.clone(),
                complete: false,
                updated_at_unix_ms: 10,
            };
            rollup.complete = rollup.computed_complete();
            build_resource_control_plane_detail(rollup, Vec::new()).expect("detail")
        };
        assert!(projection_content_eq(&detail(1), &detail(9)));
        let mut changed = detail(10);
        changed.rollup.updated_at_unix_ms = 11;
        changed.summary = ResourceControlPlaneSummary::from_detail(&changed);
        assert!(!projection_content_eq(&detail(1), &changed));
    }

    #[test]
    fn task_cursor_is_owner_fenced_and_strictly_descending() {
        let mut request = ResourceControlPlaneTaskListRequest {
            owner_id: "owner-1".to_owned(),
            resource_id: None,
            states: Vec::new(),
            stages: Vec::new(),
            attention: Vec::new(),
            page_size: 10,
            before: Some(ResourceControlPlaneTaskCursor {
                owner_id: "owner-2".to_owned(),
                updated_at_unix_ms: 10,
                resource_id: 1,
                task_id: "stage1-run:1".to_owned(),
            }),
        };
        assert!(request.validate().is_err());
        request.before.as_mut().expect("cursor").owner_id = "owner-1".to_owned();
        assert!(request.validate().is_ok());
    }

    #[test]
    fn nontext_and_directory_sources_are_explicitly_not_applicable_to_stage3_v1() {
        assert!(stage3_source_is_supported(
            ResourceBoundaryKind::SingleFile,
            "book.md",
        ));
        assert!(!stage3_source_is_supported(
            ResourceBoundaryKind::SingleFile,
            "cover.png",
        ));
        assert!(!stage3_source_is_supported(
            ResourceBoundaryKind::Directory,
            "book.md",
        ));
    }

    #[test]
    fn stage1_item_shape_does_not_replace_stage3_projection_fence_with_catalog_fence() {
        let prepared = prepare_stage3_source_ref(
            PrepareStage3SourceRefRequest {
                owner_id: "owner-stage3-shape".to_owned(),
                workspace_id: None,
                entry_id: "entry-stage3-shape".to_owned(),
                resource_id: 7,
                subject: yichen_contracts::ResourceStage3Subject::Resource,
                credential_revision: 1,
                boundary_kind: ResourceBoundaryKind::SingleFile,
                primary_entry_ref: "book.txt".to_owned(),
                controlled_file_reference_id: "controlled-stage3-shape".to_owned(),
                modified_at_unix_ms: 10,
            },
            b"same controlled text",
            1024,
        )
        .expect("prepare source");
        let session = prepare_stage3_session(PrepareStage3SessionRequest {
            session_id: "session-stage3-shape".to_owned(),
            generation: 1,
            source: prepared.source,
            selection: stage3_default_start_selection(),
            now_unix_ms: 10,
        })
        .expect("prepare session");
        let source_fence = session.source.source_fence_sha256.clone();
        let changed_catalog_fence = digest('f');

        let sessions = [session];
        let (selected, current_fence) =
            current_stage3_projection_source(&sessions, &changed_catalog_fence);
        assert_eq!(
            selected.map(|session| session.session_id.as_str()),
            Some("session-stage3-shape")
        );
        assert_eq!(current_fence, source_fence);
        assert_ne!(current_fence, changed_catalog_fence);
    }

    #[test]
    fn each_stage3_item_uses_only_its_latest_subject_fence() {
        let item_a = ResourceStage3Subject::Item {
            item_id: "item-a".to_owned(),
        };
        let item_b = ResourceStage3Subject::Item {
            item_id: "item-b".to_owned(),
        };
        let make_session = |session_id: &str,
                            generation: u64,
                            subject: ResourceStage3Subject,
                            body: &[u8],
                            now_unix_ms: u64| {
            let prepared = prepare_stage3_source_ref(
                PrepareStage3SourceRefRequest {
                    owner_id: "owner-stage3-items".to_owned(),
                    workspace_id: None,
                    entry_id: "entry-stage3-items".to_owned(),
                    resource_id: 7,
                    subject,
                    credential_revision: 1,
                    boundary_kind: ResourceBoundaryKind::SingleFile,
                    primary_entry_ref: format!("{session_id}.txt"),
                    controlled_file_reference_id: format!("controlled-{session_id}"),
                    modified_at_unix_ms: now_unix_ms,
                },
                body,
                1024,
            )
            .expect("prepare source");
            prepare_stage3_session(PrepareStage3SessionRequest {
                session_id: session_id.to_owned(),
                generation,
                source: prepared.source,
                selection: stage3_default_start_selection(),
                now_unix_ms,
            })
            .expect("prepare session")
        };
        let old_a = make_session("a-old", 1, item_a.clone(), b"old a", 10);
        let newest_b = make_session("b-new", 1, item_b.clone(), b"new b", 30);
        let new_a = make_session("a-new", 2, item_a.clone(), b"new a", 20);
        let expected_a = new_a.source.source_fence_sha256.clone();
        let expected_b = newest_b.source.source_fence_sha256.clone();
        let sessions = [old_a, newest_b, new_a];

        assert_eq!(
            current_stage3_subject_fence(&sessions, &item_a, &digest('f')),
            expected_a
        );
        assert_eq!(
            current_stage3_subject_fence(&sessions, &item_b, &digest('f')),
            expected_b
        );
    }
}
