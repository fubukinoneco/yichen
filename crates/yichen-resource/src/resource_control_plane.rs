use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Serialize;
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceAttentionDisposition, ResourceControlPlaneCursor, ResourceControlPlaneDetail,
    ResourceControlPlaneDetailRequest, ResourceControlPlaneDraftCommand,
    ResourceControlPlaneListFilter, ResourceControlPlaneListRequest, ResourceControlPlanePage,
    ResourceControlPlaneStage1LegacyBoundaryDraft, ResourceControlPlaneStage1LegacyFactDraft,
    ResourceControlPlaneSummary, ResourceFactsReviewSlot, ResourceInformationReviewSlot,
    ResourceKnowledgeReviewSlot, ResourceManagerIndexRun, ResourceManagerIndexRunProgress,
    ResourceManagerIndexRunStatus, ResourceReviewHeader, ResourceReviewNotApplicableEvidence,
    ResourceReviewPublicationEvidence, ResourceReviewPublicationReceipt, ResourceReviewRollup,
    ResourceReviewSlotBasis, ResourceReviewSlotKind, ResourceReviewSlotRequirement,
    ResourceReviewSlotState, ResourceReviewState, ResourceSourceFenceProjection,
    ResourceSourceFenceVerification, ResourceStage1ReviewUnitSaveDecision,
    ResourceStage2NodeStatus, ResourceStage2Session, ResourceStage2SessionState,
    ResourceStage3CorpusTier, ResourceStage3Session, ResourceStage3SessionState,
    ResourceStage3TestCorpus, ResourceTaskDependency, ResourceTaskDependencyState,
    ResourceTaskProgress, ResourceTaskProjection, ResourceTaskStage, ResourceTaskState,
    ResourceTaskSubject,
};

use crate::stage1_direct::{
    RESOURCE_STAGE1_DIRECT_BOUNDARY_TARGET_ID, Stage1DirectPublishedRoster,
};
use crate::storage::{
    PostgresResourceIdentityStore, ResourceIdentityErrorKind, ResourceIndexPendingReviewDraftRef,
    ResourceIndexPendingReviewPublicationReceipt, ResourceIndexPendingReviewRecord,
    ResourceIndexPendingReviewStatus, SavePendingReviewDraftRequest,
};

/// Append-only v33 projection history for the owner-scoped live control plane.
pub const RESOURCE_CONTROL_PLANE_PROJECTION_MIGRATION_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS yichen_resource.resource_control_projection_versions (
    projection_id bigserial PRIMARY KEY,
    owner_id text NOT NULL CHECK (length(owner_id) BETWEEN 1 AND 128),
    resource_id bigint NOT NULL CHECK (resource_id > 0),
    projection_revision bigint NOT NULL CHECK (projection_revision > 0),
    complete boolean NOT NULL,
    action_required boolean NOT NULL,
    facts_state text NOT NULL,
    information_state text NOT NULL,
    knowledge_state text NOT NULL,
    review_states text[] NOT NULL,
    task_states text[] NOT NULL,
    task_stages text[] NOT NULL,
    summary_payload jsonb NOT NULL CHECK (jsonb_typeof(summary_payload) = 'object'),
    detail_payload jsonb NOT NULL CHECK (jsonb_typeof(detail_payload) = 'object'),
    projected_at_unix_ms bigint NOT NULL CHECK (projected_at_unix_ms > 0),
    UNIQUE (owner_id, resource_id, projection_revision)
);

CREATE INDEX IF NOT EXISTS resource_control_projection_owner_cursor
ON yichen_resource.resource_control_projection_versions(
    owner_id, projected_at_unix_ms DESC, resource_id DESC, projection_revision DESC
);

CREATE INDEX IF NOT EXISTS resource_control_projection_owner_resource
ON yichen_resource.resource_control_projection_versions(
    owner_id, resource_id, projection_revision DESC
);

CREATE INDEX IF NOT EXISTS resource_control_projection_review_facets
ON yichen_resource.resource_control_projection_versions USING gin(review_states);

CREATE INDEX IF NOT EXISTS resource_control_projection_facts_state
ON yichen_resource.resource_control_projection_versions(
    owner_id, facts_state, projected_at_unix_ms DESC, resource_id DESC
);

CREATE INDEX IF NOT EXISTS resource_control_projection_information_state
ON yichen_resource.resource_control_projection_versions(
    owner_id, information_state, projected_at_unix_ms DESC, resource_id DESC
);

CREATE INDEX IF NOT EXISTS resource_control_projection_knowledge_state
ON yichen_resource.resource_control_projection_versions(
    owner_id, knowledge_state, projected_at_unix_ms DESC, resource_id DESC
);

CREATE INDEX IF NOT EXISTS resource_control_projection_task_state_facets
ON yichen_resource.resource_control_projection_versions USING gin(task_states);

CREATE INDEX IF NOT EXISTS resource_control_projection_task_stage_facets
ON yichen_resource.resource_control_projection_versions USING gin(task_stages);

CREATE OR REPLACE FUNCTION yichen_resource.reject_resource_control_projection_mutation()
RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'resource control projections are append-only';
END;
$$;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_trigger
        WHERE tgname = 'resource_control_projection_append_only'
    ) THEN
        CREATE TRIGGER resource_control_projection_append_only
        BEFORE UPDATE OR DELETE ON yichen_resource.resource_control_projection_versions
        FOR EACH ROW EXECUTE FUNCTION yichen_resource.reject_resource_control_projection_mutation();
    END IF;
END;
$$;
"#;

const RESOURCE_CONTROL_PLANE_LIST_SQL: &str = r#"
WITH latest AS (
    SELECT DISTINCT ON (owner_id, resource_id)
        owner_id, resource_id, projection_revision, complete,
        action_required, facts_state, information_state, knowledge_state,
        review_states, task_states, task_stages,
        summary_payload, projected_at_unix_ms
    FROM yichen_resource.resource_control_projection_versions
    WHERE owner_id = $1
    ORDER BY owner_id, resource_id, projection_revision DESC
)
SELECT summary_payload::text
FROM latest
WHERE ($2::bigint IS NULL OR resource_id = $2)
  AND ($3::boolean IS NULL OR complete = $3)
  AND ($4::boolean IS NULL OR action_required = $4)
  AND (cardinality($5::text[]) = 0 OR review_states && $5)
  AND (cardinality($6::text[]) = 0 OR facts_state = ANY($6))
  AND (cardinality($7::text[]) = 0 OR information_state = ANY($7))
  AND (cardinality($8::text[]) = 0 OR knowledge_state = ANY($8))
  AND (cardinality($9::text[]) = 0 OR task_states && $9)
  AND (cardinality($10::text[]) = 0 OR task_stages && $10)
  AND ($11::bigint IS NULL OR
       (projected_at_unix_ms, resource_id, projection_revision) < ($11, $12, $13))
ORDER BY projected_at_unix_ms DESC, resource_id DESC, projection_revision DESC
LIMIT $14
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceControlPlaneErrorKind {
    InvalidInput,
    RevisionConflict,
    StorageUnavailable,
    StorageIntegrity,
}

#[derive(Debug)]
pub struct ResourceControlPlaneError {
    kind: ResourceControlPlaneErrorKind,
}

impl ResourceControlPlaneError {
    #[must_use]
    pub const fn kind(&self) -> ResourceControlPlaneErrorKind {
        self.kind
    }

    #[must_use]
    pub(crate) const fn new(kind: ResourceControlPlaneErrorKind) -> Self {
        Self { kind }
    }
}

impl fmt::Display for ResourceControlPlaneError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "resource control plane error: {:?}", self.kind)
    }
}

impl std::error::Error for ResourceControlPlaneError {}

pub trait ResourceControlPlaneRepository {
    fn append_resource_projection(
        &self,
        detail: &ResourceControlPlaneDetail,
    ) -> Result<ResourceControlPlaneDetail, ResourceControlPlaneError>;

    fn list_resource_projections(
        &self,
        owner_id: &str,
        filter: &ResourceControlPlaneListFilter,
    ) -> Result<ResourceControlPlanePage, ResourceControlPlaneError>;

    fn load_resource_projection(
        &self,
        owner_id: &str,
        resource_id: u64,
    ) -> Result<Option<ResourceControlPlaneDetail>, ResourceControlPlaneError>;
}

#[derive(Clone)]
pub struct PostgresResourceControlPlaneRepository {
    store: PostgresResourceIdentityStore,
}

impl PostgresResourceControlPlaneRepository {
    #[must_use]
    pub const fn new(store: PostgresResourceIdentityStore) -> Self {
        Self { store }
    }
}

impl ResourceControlPlaneRepository for PostgresResourceControlPlaneRepository {
    fn append_resource_projection(
        &self,
        detail: &ResourceControlPlaneDetail,
    ) -> Result<ResourceControlPlaneDetail, ResourceControlPlaneError> {
        detail
            .validate()
            .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
        let summary_json = serde_json::to_string(&detail.summary)
            .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
        let detail_json = serde_json::to_string(detail)
            .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
        let review_states = review_states(&detail.summary)
            .into_iter()
            .map(review_state_token)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let task_states = detail
            .summary
            .task_states
            .iter()
            .copied()
            .map(task_state_token)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let task_stages = detail
            .summary
            .task_stages
            .iter()
            .copied()
            .map(task_stage_token)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut client = self
            .store
            .client()
            .map_err(|_| error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
        let resource_id = to_i64(detail.rollup.resource_id)?;
        let revision = to_i64(detail.rollup.projection_revision)?;
        let projected_at = to_i64(detail.rollup.updated_at_unix_ms)?;
        let lock_key = format!("{}:{}", detail.rollup.owner_id, detail.rollup.resource_id);
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
                &[&lock_key],
            )
            .map_err(|_| error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
        let current = transaction
            .query_one(
                "SELECT COALESCE(MAX(projection_revision), 0)
                 FROM yichen_resource.resource_control_projection_versions
                 WHERE owner_id = $1 AND resource_id = $2",
                &[&detail.rollup.owner_id, &resource_id],
            )
            .map_err(|_| error(ResourceControlPlaneErrorKind::StorageUnavailable))?
            .get::<_, i64>(0);
        if current < 0 || revision != current.saturating_add(1) {
            return Err(error(ResourceControlPlaneErrorKind::RevisionConflict));
        }
        transaction
            .execute(
                "INSERT INTO yichen_resource.resource_control_projection_versions(
                    owner_id, resource_id, projection_revision, complete, action_required,
                    facts_state, information_state, knowledge_state, review_states,
                    task_states, task_stages, summary_payload, detail_payload,
                    projected_at_unix_ms
                 ) VALUES (
                    $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11,
                    ($12::text)::jsonb, ($13::text)::jsonb, $14
                 )",
                &[
                    &detail.rollup.owner_id,
                    &resource_id,
                    &revision,
                    &detail.summary.complete,
                    &detail.summary.action_required,
                    &review_state_token(detail.summary.facts_state),
                    &review_state_token(detail.summary.information_state),
                    &review_state_token(detail.summary.knowledge_state),
                    &review_states,
                    &task_states,
                    &task_stages,
                    &summary_json,
                    &detail_json,
                    &projected_at,
                ],
            )
            .map_err(|_| error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
        transaction
            .commit()
            .map_err(|_| error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
        Ok(detail.clone())
    }

    fn list_resource_projections(
        &self,
        owner_id: &str,
        filter: &ResourceControlPlaneListFilter,
    ) -> Result<ResourceControlPlanePage, ResourceControlPlaneError> {
        validate_owner(owner_id)?;
        filter
            .validate()
            .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
        if filter
            .before
            .as_ref()
            .is_some_and(|cursor| cursor.owner_id != owner_id)
        {
            return Err(error(ResourceControlPlaneErrorKind::InvalidInput));
        }
        let resource_id = filter.resource_id.map(to_i64).transpose()?;
        let review_states = filter
            .review_states
            .iter()
            .copied()
            .map(review_state_token)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let slot_states = |slot| {
            filter
                .review_slots
                .iter()
                .find(|predicate| predicate.slot == slot)
                .map(|predicate| {
                    predicate
                        .states
                        .iter()
                        .copied()
                        .map(review_state_token)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        let facts_states = slot_states(ResourceReviewSlotKind::Facts);
        let information_states = slot_states(ResourceReviewSlotKind::Information);
        let knowledge_states = slot_states(ResourceReviewSlotKind::Knowledge);
        let task_states = filter
            .task_states
            .iter()
            .copied()
            .map(task_state_token)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let task_stages = filter
            .task_stages
            .iter()
            .copied()
            .map(task_stage_token)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let cursor_time = filter
            .before
            .as_ref()
            .map(|cursor| to_i64(cursor.updated_at_unix_ms))
            .transpose()?;
        let cursor_resource = filter
            .before
            .as_ref()
            .map(|cursor| to_i64(cursor.resource_id))
            .transpose()?;
        let cursor_revision = filter
            .before
            .as_ref()
            .map(|cursor| to_i64(cursor.projection_revision))
            .transpose()?;
        let limit = i64::from(filter.page_size) + 1;
        let mut client = self
            .store
            .client()
            .map_err(|_| error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
        let rows = client
            .query(
                RESOURCE_CONTROL_PLANE_LIST_SQL,
                &[
                    &owner_id,
                    &resource_id,
                    &filter.complete,
                    &filter.action_required,
                    &review_states,
                    &facts_states,
                    &information_states,
                    &knowledge_states,
                    &task_states,
                    &task_stages,
                    &cursor_time,
                    &cursor_resource,
                    &cursor_revision,
                    &limit,
                ],
            )
            .map_err(|_| error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
        let mut entries = rows
            .iter()
            .map(|row| parse_summary(row.get::<_, String>(0).as_str(), owner_id))
            .collect::<Result<Vec<_>, _>>()?;
        let has_more = entries.len() > usize::from(filter.page_size);
        entries.truncate(usize::from(filter.page_size));
        let next_cursor = has_more.then(|| {
            let last = entries.last().expect("non-empty bounded projection page");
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

    fn load_resource_projection(
        &self,
        owner_id: &str,
        resource_id: u64,
    ) -> Result<Option<ResourceControlPlaneDetail>, ResourceControlPlaneError> {
        validate_owner(owner_id)?;
        let resource_id = to_i64(resource_id)?;
        let mut client = self
            .store
            .client()
            .map_err(|_| error(ResourceControlPlaneErrorKind::StorageUnavailable))?;
        client
            .query_opt(
                "SELECT detail_payload::text
                 FROM yichen_resource.resource_control_projection_versions
                 WHERE owner_id = $1 AND resource_id = $2
                 ORDER BY projection_revision DESC
                 LIMIT 1",
                &[&owner_id, &resource_id],
            )
            .map_err(|_| error(ResourceControlPlaneErrorKind::StorageUnavailable))?
            .map(|row| parse_detail(row.get::<_, String>(0).as_str(), owner_id, resource_id))
            .transpose()
    }
}

pub struct ResourceControlPlaneService<R> {
    repository: R,
}

impl<R> ResourceControlPlaneService<R>
where
    R: ResourceControlPlaneRepository,
{
    #[must_use]
    pub const fn new(repository: R) -> Self {
        Self { repository }
    }

    pub fn append(
        &self,
        detail: &ResourceControlPlaneDetail,
    ) -> Result<ResourceControlPlaneDetail, ResourceControlPlaneError> {
        self.repository.append_resource_projection(detail)
    }

    pub fn list(
        &self,
        owner_id: &str,
        filter: &ResourceControlPlaneListFilter,
    ) -> Result<ResourceControlPlanePage, ResourceControlPlaneError> {
        self.repository.list_resource_projections(owner_id, filter)
    }

    pub fn list_request(
        &self,
        request: &ResourceControlPlaneListRequest,
    ) -> Result<ResourceControlPlanePage, ResourceControlPlaneError> {
        request
            .validate()
            .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
        self.list(&request.owner_id, &request.filter)
    }

    pub fn detail(
        &self,
        owner_id: &str,
        resource_id: u64,
    ) -> Result<Option<ResourceControlPlaneDetail>, ResourceControlPlaneError> {
        self.repository
            .load_resource_projection(owner_id, resource_id)
    }

    pub fn detail_request(
        &self,
        request: &ResourceControlPlaneDetailRequest,
    ) -> Result<Option<ResourceControlPlaneDetail>, ResourceControlPlaneError> {
        request
            .validate()
            .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
        self.detail(&request.owner_id, request.resource_id)
    }
}

pub trait ResourceControlPlaneDraftWriter {
    fn save_facts_legacy_fact(
        &mut self,
        draft: &ResourceControlPlaneStage1LegacyFactDraft,
    ) -> Result<(), ResourceControlPlaneError>;

    fn save_facts_legacy_boundary(
        &mut self,
        draft: &ResourceControlPlaneStage1LegacyBoundaryDraft,
    ) -> Result<(), ResourceControlPlaneError>;

    fn save_facts_direct(
        &mut self,
        draft: &yichen_contracts::ResourceControlPlaneStage1DirectDraft,
    ) -> Result<(), ResourceControlPlaneError>;

    fn save_information(
        &mut self,
        draft: &yichen_contracts::ResourceReviewDraftEnvelope,
    ) -> Result<(), ResourceControlPlaneError>;

    fn save_knowledge(
        &mut self,
        draft: &yichen_contracts::ResourceReviewDraftEnvelope,
    ) -> Result<(), ResourceControlPlaneError>;
}

/// Routes one typed draft to exactly one stage-owned writer. Rollup projections
/// are not a draft authority and are intentionally absent from this function.
pub fn save_resource_control_plane_draft<W: ResourceControlPlaneDraftWriter>(
    writer: &mut W,
    command: &ResourceControlPlaneDraftCommand,
) -> Result<(), ResourceControlPlaneError> {
    command
        .validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
    match command {
        ResourceControlPlaneDraftCommand::FactsLegacyFact(draft) => {
            writer.save_facts_legacy_fact(draft)
        }
        ResourceControlPlaneDraftCommand::FactsLegacyBoundary(draft) => {
            writer.save_facts_legacy_boundary(draft)
        }
        ResourceControlPlaneDraftCommand::FactsDirect(draft) => writer.save_facts_direct(draft),
        ResourceControlPlaneDraftCommand::Information(draft) => writer.save_information(draft),
        ResourceControlPlaneDraftCommand::Knowledge(draft) => writer.save_knowledge(draft),
    }
}

/// Concrete stage-owned writer used by the control-plane facade. Stage 1
/// stays in its established queue/publisher tables; Stage 2/3 stay in their
/// common typed review transactions. No payload is copied into projection
/// history or another stage's storage.
pub struct PostgresResourceControlPlaneDraftWriter<'a> {
    store: &'a PostgresResourceIdentityStore,
    owner_id: &'a str,
}

impl<'a> PostgresResourceControlPlaneDraftWriter<'a> {
    #[must_use]
    pub const fn new(store: &'a PostgresResourceIdentityStore, owner_id: &'a str) -> Self {
        Self { store, owner_id }
    }
}

impl ResourceControlPlaneDraftWriter for PostgresResourceControlPlaneDraftWriter<'_> {
    fn save_facts_legacy_fact(
        &mut self,
        command: &ResourceControlPlaneStage1LegacyFactDraft,
    ) -> Result<(), ResourceControlPlaneError> {
        self.store
            .save_pending_review_draft(SavePendingReviewDraftRequest {
                owner_id: self.owner_id,
                entry_id: &command.entry_id,
                unit_id: &command.unit_id,
                expected_revision: command.expected_revision,
                expected_payload_sha256: &command.expected_payload_sha256,
                draft: ResourceIndexPendingReviewDraftRef::Fact(command.draft.as_ref()),
                now_unix_ms: command.updated_at_unix_ms,
            })
            .map(|_| ())
            .map_err(map_identity_draft_error)
    }

    fn save_facts_legacy_boundary(
        &mut self,
        command: &ResourceControlPlaneStage1LegacyBoundaryDraft,
    ) -> Result<(), ResourceControlPlaneError> {
        self.store
            .save_pending_review_draft(SavePendingReviewDraftRequest {
                owner_id: self.owner_id,
                entry_id: &command.entry_id,
                unit_id: &command.unit_id,
                expected_revision: command.expected_revision,
                expected_payload_sha256: &command.expected_payload_sha256,
                draft: ResourceIndexPendingReviewDraftRef::Boundary(command.draft.as_ref()),
                now_unix_ms: command.updated_at_unix_ms,
            })
            .map(|_| ())
            .map_err(map_identity_draft_error)
    }

    fn save_facts_direct(
        &mut self,
        command: &yichen_contracts::ResourceControlPlaneStage1DirectDraft,
    ) -> Result<(), ResourceControlPlaneError> {
        let reviews = self
            .store
            .list_stage1_direct_reviews(self.owner_id)
            .map_err(map_identity_draft_error)?;
        let projection = reviews
            .structure_reviews
            .iter()
            .find(|projection| projection.review_binding == command.binding)
            .ok_or_else(|| error(ResourceControlPlaneErrorKind::RevisionConflict))?;
        self.store
            .save_stage1_direct_structure_review_draft(
                self.owner_id,
                &ResourceStage1ReviewUnitSaveDecision {
                    entry_id: command.binding.entry_id.clone(),
                    unit_id: command.binding.unit_id.clone(),
                    payload_sha256: command.binding.payload_sha256.clone(),
                    session_id: projection.session_id.clone(),
                    generation: projection.generation,
                    target_id: RESOURCE_STAGE1_DIRECT_BOUNDARY_TARGET_ID.to_owned(),
                    decision: command.decision.clone(),
                },
                command.updated_at_unix_ms,
            )
            .map(|_| ())
            .map_err(map_identity_draft_error)
    }

    fn save_information(
        &mut self,
        draft: &yichen_contracts::ResourceReviewDraftEnvelope,
    ) -> Result<(), ResourceControlPlaneError> {
        if draft.actor_id != self.owner_id {
            return Err(error(ResourceControlPlaneErrorKind::InvalidInput));
        }
        self.store
            .save_resource_review_draft(self.owner_id, draft)
            .map(|_| ())
            .map_err(map_common_review_draft_error)
    }

    fn save_knowledge(
        &mut self,
        draft: &yichen_contracts::ResourceReviewDraftEnvelope,
    ) -> Result<(), ResourceControlPlaneError> {
        if draft.actor_id != self.owner_id {
            return Err(error(ResourceControlPlaneErrorKind::InvalidInput));
        }
        self.store
            .save_resource_review_draft(self.owner_id, draft)
            .map(|_| ())
            .map_err(map_common_review_draft_error)
    }
}

fn map_identity_draft_error(
    failure: crate::storage::ResourceIdentityError,
) -> ResourceControlPlaneError {
    let kind = match failure.kind() {
        ResourceIdentityErrorKind::InvalidRecord => ResourceControlPlaneErrorKind::InvalidInput,
        ResourceIdentityErrorKind::RevisionConflict
        | ResourceIdentityErrorKind::BindingConflict
        | ResourceIdentityErrorKind::ReviewPending
        | ResourceIdentityErrorKind::CatalogConflict
        | ResourceIdentityErrorKind::BatchConflict => {
            ResourceControlPlaneErrorKind::RevisionConflict
        }
        ResourceIdentityErrorKind::StorageUnavailable => {
            ResourceControlPlaneErrorKind::StorageUnavailable
        }
        ResourceIdentityErrorKind::StorageIntegrity
        | ResourceIdentityErrorKind::LocationConflict => {
            ResourceControlPlaneErrorKind::StorageIntegrity
        }
    };
    error(kind)
}

fn map_common_review_draft_error(
    failure: crate::resource_review::ResourceReviewError,
) -> ResourceControlPlaneError {
    let kind = match failure.kind() {
        crate::resource_review::ResourceReviewErrorKind::InvalidInput
        | crate::resource_review::ResourceReviewErrorKind::PermissionDenied => {
            ResourceControlPlaneErrorKind::InvalidInput
        }
        crate::resource_review::ResourceReviewErrorKind::RevisionConflict
        | crate::resource_review::ResourceReviewErrorKind::StateConflict
        | crate::resource_review::ResourceReviewErrorKind::NotFound => {
            ResourceControlPlaneErrorKind::RevisionConflict
        }
        crate::resource_review::ResourceReviewErrorKind::StorageUnavailable => {
            ResourceControlPlaneErrorKind::StorageUnavailable
        }
        crate::resource_review::ResourceReviewErrorKind::StorageIntegrity => {
            ResourceControlPlaneErrorKind::StorageIntegrity
        }
    };
    error(kind)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage1FactsReviewUnitSnapshot {
    pub unit_id: String,
    pub state: ResourceReviewSlotState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage1FactsPublicationSnapshot {
    pub unit_id: String,
    pub publication: ResourceReviewPublicationEvidence,
}

#[must_use]
pub fn adapt_stage1_legacy_review_unit(
    record: &ResourceIndexPendingReviewRecord,
) -> Stage1FactsReviewUnitSnapshot {
    Stage1FactsReviewUnitSnapshot {
        unit_id: record.unit_id.clone(),
        state: match record.status {
            ResourceIndexPendingReviewStatus::Pending => ResourceReviewSlotState::Review,
            ResourceIndexPendingReviewStatus::Publishing => ResourceReviewSlotState::Publishing,
        },
    }
}

pub fn adapt_stage1_formal_publication(
    receipt: &ResourceIndexPendingReviewPublicationReceipt,
    current_source_fence_sha256: &str,
) -> Result<Stage1FactsPublicationSnapshot, ResourceControlPlaneError> {
    validate_sha256(current_source_fence_sha256)?;
    validate_sha256(&receipt.payload_sha256)?;
    validate_sha256(&receipt.published_document_sha256)?;
    if invalid_id(&receipt.unit_id)
        || invalid_id(&receipt.publish_token)
        || receipt.published_at_unix_ms == 0
    {
        return Err(error(ResourceControlPlaneErrorKind::InvalidInput));
    }
    Ok(Stage1FactsPublicationSnapshot {
        unit_id: receipt.unit_id.clone(),
        publication: ResourceReviewPublicationEvidence {
            receipt_id: receipt.publish_token.clone(),
            // The legacy row is immutable and has one publication per unit.
            publication_revision: 1,
            source_fence_sha256: current_source_fence_sha256.to_owned(),
            content_sha256: receipt.published_document_sha256.clone(),
            verified_at_unix_ms: receipt.published_at_unix_ms,
        },
    })
}

pub fn adapt_common_publication_evidence(
    header: &ResourceReviewHeader,
    receipt: &ResourceReviewPublicationReceipt,
) -> Result<ResourceReviewPublicationEvidence, ResourceControlPlaneError> {
    header
        .validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
    receipt
        .validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
    if header.state != ResourceReviewState::Published
        || header.review_id != receipt.review_id
        || header.publication_revision == 0
    {
        return Err(error(ResourceControlPlaneErrorKind::StorageIntegrity));
    }
    Ok(ResourceReviewPublicationEvidence {
        receipt_id: receipt.claim_id.clone(),
        publication_revision: header.publication_revision,
        source_fence_sha256: header.source_fence_sha256.clone(),
        content_sha256: receipt.canonical_content_sha256.clone(),
        verified_at_unix_ms: receipt.published_at_unix_ms,
    })
}

#[derive(Debug, Clone)]
pub struct Stage1FactsRollupInput<'a> {
    pub owner_id: &'a str,
    pub resource_id: u64,
    pub generation: u64,
    pub observed_source_fence_sha256: &'a str,
    pub current_source_fence_sha256: &'a str,
    pub run_status: ResourceManagerIndexRunStatus,
    pub required_unit_ids: &'a [String],
    pub review_units: &'a [Stage1FactsReviewUnitSnapshot],
    pub publications: &'a [Stage1FactsPublicationSnapshot],
    pub updated_at_unix_ms: u64,
}

pub fn project_stage1_facts_slot(
    input: Stage1FactsRollupInput<'_>,
) -> Result<ResourceFactsReviewSlot, ResourceControlPlaneError> {
    validate_owner(input.owner_id)?;
    if input.resource_id == 0 || input.generation == 0 || input.updated_at_unix_ms == 0 {
        return Err(error(ResourceControlPlaneErrorKind::InvalidInput));
    }
    let source_fence = source_fence(
        Some(input.observed_source_fence_sha256),
        Some(input.current_source_fence_sha256),
    )?;
    let required = input.required_unit_ids.iter().collect::<BTreeSet<_>>();
    if required.len() != input.required_unit_ids.len() || required.iter().any(|id| invalid_id(id)) {
        return Err(error(ResourceControlPlaneErrorKind::InvalidInput));
    }
    let mut units = BTreeMap::new();
    for unit in input.review_units {
        if !required.contains(&unit.unit_id)
            || units.insert(unit.unit_id.as_str(), unit.state).is_some()
            || !matches!(
                unit.state,
                ResourceReviewSlotState::Review | ResourceReviewSlotState::Publishing
            )
        {
            return Err(error(ResourceControlPlaneErrorKind::StorageIntegrity));
        }
    }
    let mut publications = BTreeMap::new();
    for receipt in input.publications {
        receipt
            .publication
            .validate()
            .map_err(|_| error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
        if !required.contains(&receipt.unit_id)
            || receipt.publication.source_fence_sha256 != input.current_source_fence_sha256
            || publications
                .insert(receipt.unit_id.as_str(), &receipt.publication)
                .is_some()
            || units.contains_key(receipt.unit_id.as_str())
        {
            return Err(error(ResourceControlPlaneErrorKind::StorageIntegrity));
        }
    }
    let pending_count = units
        .values()
        .filter(|state| **state == ResourceReviewSlotState::Review)
        .count() as u64;
    let publishing_count = units
        .values()
        .filter(|state| **state == ResourceReviewSlotState::Publishing)
        .count() as u64;
    let receipt_count = publications.len() as u64;
    let all_published = !required.is_empty() && publications.len() == required.len();
    let state = if source_fence.verification == ResourceSourceFenceVerification::Stale {
        ResourceReviewSlotState::Stale
    } else if all_published {
        ResourceReviewSlotState::Published
    } else if publishing_count > 0 {
        ResourceReviewSlotState::Publishing
    } else if pending_count > 0 {
        ResourceReviewSlotState::Review
    } else {
        match input.run_status {
            ResourceManagerIndexRunStatus::Queued => ResourceReviewSlotState::Queued,
            ResourceManagerIndexRunStatus::Running => ResourceReviewSlotState::Running,
            ResourceManagerIndexRunStatus::WaitingForChannel => ResourceReviewSlotState::Waiting,
            ResourceManagerIndexRunStatus::Completed => ResourceReviewSlotState::Missing,
            ResourceManagerIndexRunStatus::Failed => ResourceReviewSlotState::Failed,
            ResourceManagerIndexRunStatus::Cancelled => ResourceReviewSlotState::Cancelled,
        }
    };
    let publication = (state == ResourceReviewSlotState::Published)
        .then(|| {
            aggregate_publications(
                "stage1-facts",
                input.generation,
                input.current_source_fence_sha256,
                publications.values().copied(),
            )
        })
        .transpose()?;
    let slot = ResourceFactsReviewSlot {
        basis: ResourceReviewSlotBasis {
            requirement: ResourceReviewSlotRequirement::Required,
            state,
            attention: review_attention(state, ResourceAttentionDisposition::AutomaticRetry),
            generation: Some(input.generation),
            source_fence,
            publication,
            updated_at_unix_ms: input.updated_at_unix_ms,
        },
        required_unit_count: required.len() as u64,
        pending_unit_count: pending_count,
        publishing_unit_count: publishing_count,
        verified_receipt_count: receipt_count,
    };
    slot.validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
    Ok(slot)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage1RosterItemSnapshot {
    pub item_id: String,
    pub record_id: String,
    pub publication_revision: u64,
    pub expected_stage2_source_fence_sha256: String,
}

pub fn adapt_stage1_published_roster_items(
    roster: &Stage1DirectPublishedRoster,
    expected_stage2_source_fences: &BTreeMap<String, String>,
) -> Result<Vec<Stage1RosterItemSnapshot>, ResourceControlPlaneError> {
    let items = roster
        .items
        .iter()
        .map(|item| {
            let expected = expected_stage2_source_fences
                .get(&item.item_id)
                .ok_or_else(|| error(ResourceControlPlaneErrorKind::InvalidInput))?;
            validate_sha256(expected)?;
            Ok(Stage1RosterItemSnapshot {
                item_id: item.item_id.clone(),
                record_id: item.record_id.clone(),
                publication_revision: item.publication_revision,
                expected_stage2_source_fence_sha256: expected.clone(),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if expected_stage2_source_fences.len() != items.len() {
        return Err(error(ResourceControlPlaneErrorKind::InvalidInput));
    }
    Ok(items)
}

#[derive(Debug, Clone)]
pub struct Stage1CurrentRosterSnapshot<'a> {
    pub owner_id: &'a str,
    pub resource_id: u64,
    pub generation: u64,
    pub aggregate_source_fence_sha256: &'a str,
    pub roster_sha256: &'a str,
    pub items: &'a [Stage1RosterItemSnapshot],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage2ItemReviewSnapshot {
    pub item_id: String,
    pub source_record_id: String,
    pub source_publication_revision: u64,
    pub generation: u64,
    pub source_fence_sha256: String,
    pub state: ResourceReviewSlotState,
    pub publication: Option<ResourceReviewPublicationEvidence>,
    pub updated_at_unix_ms: u64,
}

pub fn adapt_stage2_item_review(
    session: &ResourceStage2Session,
    header: &ResourceReviewHeader,
    source_fence_sha256: &str,
    publication: Option<ResourceReviewPublicationEvidence>,
) -> Result<Stage2ItemReviewSnapshot, ResourceControlPlaneError> {
    header
        .validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
    validate_sha256(source_fence_sha256)?;
    if header.owner_id != session.owner_id
        || header.resource_id != session.resource_id
        || header.item_id.as_deref() != Some(session.item_id.as_str())
        || header.generation != session.generation
        || header.payload_ref != session.session_id
        || header.source_fence_sha256 != source_fence_sha256
        || (header.state == ResourceReviewState::Published) != publication.is_some()
    {
        return Err(error(ResourceControlPlaneErrorKind::StorageIntegrity));
    }
    Ok(Stage2ItemReviewSnapshot {
        item_id: session.item_id.clone(),
        source_record_id: session.source.record_id.clone(),
        source_publication_revision: session.source.publication_revision,
        generation: session.generation,
        source_fence_sha256: source_fence_sha256.to_owned(),
        state: slot_state_from_review(header.state),
        publication,
        updated_at_unix_ms: header.updated_at_unix_ms,
    })
}

pub fn project_stage2_information_slot(
    roster: Stage1CurrentRosterSnapshot<'_>,
    items: &[Stage2ItemReviewSnapshot],
    not_applicable: Option<ResourceReviewNotApplicableEvidence>,
    updated_at_unix_ms: u64,
) -> Result<ResourceInformationReviewSlot, ResourceControlPlaneError> {
    validate_owner(roster.owner_id)?;
    if roster.resource_id == 0 || roster.generation == 0 || updated_at_unix_ms == 0 {
        return Err(error(ResourceControlPlaneErrorKind::InvalidInput));
    }
    let source_fence = source_fence(
        Some(roster.aggregate_source_fence_sha256),
        Some(roster.aggregate_source_fence_sha256),
    )?;
    if let Some(evidence) = not_applicable {
        if !roster.items.is_empty() || !items.is_empty() || evidence.source_fence != source_fence {
            return Err(error(ResourceControlPlaneErrorKind::InvalidInput));
        }
        let slot = ResourceInformationReviewSlot {
            basis: ResourceReviewSlotBasis {
                requirement: ResourceReviewSlotRequirement::NotApplicable(evidence),
                state: ResourceReviewSlotState::NotApplicable,
                attention: ResourceAttentionDisposition::None,
                generation: None,
                source_fence,
                publication: None,
                updated_at_unix_ms,
            },
            roster_sha256: None,
            roster_item_count: 0,
            non_published_item_count: 0,
            published_item_count: 0,
            missing_item_count: 0,
        };
        slot.validate()
            .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
        return Ok(slot);
    }
    validate_sha256(roster.roster_sha256)?;
    validate_sha256(roster.aggregate_source_fence_sha256)?;
    let roster_items = roster
        .items
        .iter()
        .map(|item| (item.item_id.as_str(), item))
        .collect::<BTreeMap<_, _>>();
    if roster_items.len() != roster.items.len()
        || roster.items.iter().any(|item| {
            invalid_id(&item.item_id)
                || invalid_id(&item.record_id)
                || item.publication_revision == 0
                || validate_sha256(&item.expected_stage2_source_fence_sha256).is_err()
        })
    {
        return Err(error(ResourceControlPlaneErrorKind::InvalidInput));
    }
    let mut projected = BTreeMap::new();
    for item in items {
        let Some(expected) = roster_items.get(item.item_id.as_str()) else {
            return Err(error(ResourceControlPlaneErrorKind::StorageIntegrity));
        };
        if projected.contains_key(item.item_id.as_str()) {
            return Err(error(ResourceControlPlaneErrorKind::StorageIntegrity));
        }
        if item.generation == 0 || item.updated_at_unix_ms == 0 {
            return Err(error(ResourceControlPlaneErrorKind::StorageIntegrity));
        }
        if item.state == ResourceReviewSlotState::Published {
            let publication = item
                .publication
                .as_ref()
                .ok_or_else(|| error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
            publication
                .validate()
                .map_err(|_| error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
            if publication.source_fence_sha256 != item.source_fence_sha256 {
                return Err(error(ResourceControlPlaneErrorKind::StorageIntegrity));
            }
        } else if item.publication.is_some() {
            return Err(error(ResourceControlPlaneErrorKind::StorageIntegrity));
        }
        let current = item.source_record_id == expected.record_id
            && item.source_publication_revision == expected.publication_revision
            && item.source_fence_sha256 == expected.expected_stage2_source_fence_sha256;
        let replaced = projected.insert(
            item.item_id.as_str(),
            (
                item,
                if current {
                    item.state
                } else {
                    ResourceReviewSlotState::Stale
                },
            ),
        );
        debug_assert!(replaced.is_none());
    }
    let missing_count = roster_items.len().saturating_sub(projected.len()) as u64;
    let published = projected
        .values()
        .filter(|(_, state)| *state == ResourceReviewSlotState::Published)
        .collect::<Vec<_>>();
    let published_count = published.len() as u64;
    let non_published_count = projected.len() as u64 - published_count;
    let states = projected
        .values()
        .map(|(_, state)| *state)
        .collect::<Vec<_>>();
    let all_published = !roster_items.is_empty() && published.len() == roster_items.len();
    let state = if missing_count > 0 {
        ResourceReviewSlotState::Missing
    } else if all_published {
        ResourceReviewSlotState::Published
    } else {
        aggregate_incomplete_state(&states)
    };
    let publication = all_published
        .then(|| {
            aggregate_publications(
                "stage2-information",
                roster.generation,
                roster.aggregate_source_fence_sha256,
                published
                    .iter()
                    .map(|(item, _)| item.publication.as_ref().expect("validated publication")),
            )
        })
        .transpose()?;
    let slot = ResourceInformationReviewSlot {
        basis: ResourceReviewSlotBasis {
            requirement: ResourceReviewSlotRequirement::Required,
            state,
            attention: review_attention(state, ResourceAttentionDisposition::Dependency),
            generation: Some(roster.generation),
            source_fence,
            publication,
            updated_at_unix_ms,
        },
        roster_sha256: Some(roster.roster_sha256.to_owned()),
        roster_item_count: roster_items.len() as u64,
        non_published_item_count: non_published_count,
        published_item_count: published_count,
        missing_item_count: missing_count,
    };
    slot.validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
    Ok(slot)
}

pub struct Stage3KnowledgeRollupInput<'a> {
    pub owner_id: &'a str,
    pub resource_id: u64,
    pub current_source_fence_sha256: &'a str,
    pub session: Option<&'a ResourceStage3Session>,
    pub review_state: Option<ResourceReviewState>,
    pub corpus: Option<&'a ResourceStage3TestCorpus>,
    pub publication: Option<&'a ResourceReviewPublicationEvidence>,
    pub not_applicable: Option<ResourceReviewNotApplicableEvidence>,
    pub updated_at_unix_ms: u64,
}

pub fn project_stage3_knowledge_slot(
    input: Stage3KnowledgeRollupInput<'_>,
) -> Result<ResourceKnowledgeReviewSlot, ResourceControlPlaneError> {
    validate_owner(input.owner_id)?;
    if input.resource_id == 0 || input.updated_at_unix_ms == 0 {
        return Err(error(ResourceControlPlaneErrorKind::InvalidInput));
    }
    if let Some(evidence) = input.not_applicable {
        let fence = source_fence(
            Some(input.current_source_fence_sha256),
            Some(input.current_source_fence_sha256),
        )?;
        if input.session.is_some()
            || input.review_state.is_some()
            || input.corpus.is_some()
            || input.publication.is_some()
            || evidence.source_fence != fence
        {
            return Err(error(ResourceControlPlaneErrorKind::InvalidInput));
        }
        let slot = ResourceKnowledgeReviewSlot {
            basis: ResourceReviewSlotBasis {
                requirement: ResourceReviewSlotRequirement::NotApplicable(evidence),
                state: ResourceReviewSlotState::NotApplicable,
                attention: ResourceAttentionDisposition::None,
                generation: None,
                source_fence: fence,
                publication: None,
                updated_at_unix_ms: input.updated_at_unix_ms,
            },
            corpus_id: None,
            corpus_version: None,
            candidate_manifest_sha256: None,
            test_only: false,
        };
        slot.validate()
            .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
        return Ok(slot);
    }
    let session = input
        .session
        .ok_or_else(|| error(ResourceControlPlaneErrorKind::InvalidInput))?;
    if session.owner_id != input.owner_id || session.resource_id != input.resource_id {
        return Err(error(ResourceControlPlaneErrorKind::StorageIntegrity));
    }
    let fence = source_fence(
        Some(&session.source.source_fence_sha256),
        Some(input.current_source_fence_sha256),
    )?;
    let published = match (input.review_state, input.corpus, input.publication) {
        (Some(ResourceReviewState::Published), Some(corpus), Some(publication)) => {
            publication
                .validate()
                .map_err(|_| error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
            if corpus.owner_id != input.owner_id
                || corpus.resource_id != input.resource_id
                || corpus.subject != session.source.subject
                || corpus.generation != session.generation
                || corpus.source_fence_sha256 != input.current_source_fence_sha256
                || corpus.corpus_tier != ResourceStage3CorpusTier::Test
                || corpus.default_query_enabled
                || publication.source_fence_sha256 != input.current_source_fence_sha256
                || fence.verification != ResourceSourceFenceVerification::Current
            {
                return Err(error(ResourceControlPlaneErrorKind::StorageIntegrity));
            }
            true
        }
        (_, None, None) => false,
        _ => return Err(error(ResourceControlPlaneErrorKind::StorageIntegrity)),
    };
    let state = if fence.verification == ResourceSourceFenceVerification::Stale {
        ResourceReviewSlotState::Stale
    } else if published {
        ResourceReviewSlotState::Published
    } else if let Some(state) = input.review_state {
        slot_state_from_review(state)
    } else {
        slot_state_from_stage3_session(session.state)
    };
    let slot = ResourceKnowledgeReviewSlot {
        basis: ResourceReviewSlotBasis {
            requirement: ResourceReviewSlotRequirement::Required,
            state,
            attention: review_attention(state, ResourceAttentionDisposition::AutomaticRetry),
            generation: Some(session.generation),
            source_fence: fence,
            publication: published.then(|| input.publication.expect("matched publication").clone()),
            updated_at_unix_ms: input.updated_at_unix_ms,
        },
        corpus_id: published.then(|| input.corpus.expect("matched corpus").corpus_id.clone()),
        corpus_version: published.then(|| input.corpus.expect("matched corpus").corpus_version),
        candidate_manifest_sha256: published.then(|| {
            input
                .corpus
                .expect("matched corpus")
                .candidate_manifest_sha256
                .clone()
        }),
        test_only: published,
    };
    slot.validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
    Ok(slot)
}

pub struct Stage1TaskProjectionInput<'a> {
    pub owner_id: &'a str,
    pub resource_id: u64,
    pub generation: u64,
    pub subject: ResourceTaskSubject,
    pub run: &'a ResourceManagerIndexRun,
    pub progress: Option<&'a ResourceManagerIndexRunProgress>,
    pub observed_source_fence_sha256: &'a str,
    pub current_source_fence_sha256: &'a str,
    pub review_state: Option<ResourceReviewSlotState>,
    pub publication: Option<&'a ResourceReviewPublicationEvidence>,
}

pub fn project_stage1_task(
    input: Stage1TaskProjectionInput<'_>,
) -> Result<ResourceTaskProjection, ResourceControlPlaneError> {
    project_stage1_task_with_structure_publication(input, None)
}

pub(crate) fn project_stage1_task_with_structure_publication(
    input: Stage1TaskProjectionInput<'_>,
    structure_publication_recorded: Option<bool>,
) -> Result<ResourceTaskProjection, ResourceControlPlaneError> {
    let fence = source_fence(
        Some(input.observed_source_fence_sha256),
        Some(input.current_source_fence_sha256),
    )?;
    // Structure publishes the formal item layout, not the facts review slot.
    let (published, review_state) = match structure_publication_recorded {
        Some(recorded) => (
            recorded
                && input.run.status == ResourceManagerIndexRunStatus::Completed
                && input.run.error_code.is_none(),
            None,
        ),
        None => (
            input.review_state == Some(ResourceReviewSlotState::Published)
                && valid_current_publication(input.publication, &fence),
            input.review_state,
        ),
    };
    let state = if fence.verification == ResourceSourceFenceVerification::Stale {
        ResourceTaskState::Stale
    } else if published {
        ResourceTaskState::Published
    } else if let Some(review_state) = review_state {
        task_state_from_slot(review_state)
    } else {
        task_state_from_stage1_run(input.run.status)
    };
    let raw_progress = input
        .progress
        .map_or(0, |progress| progress.progress_basis_points);
    let waiting_attention = if review_state == Some(ResourceReviewSlotState::Missing)
        || (review_state.is_none() && input.run.status == ResourceManagerIndexRunStatus::Completed)
    {
        ResourceAttentionDisposition::UserAction
    } else {
        ResourceAttentionDisposition::AutomaticRetry
    };
    let projection = ResourceTaskProjection {
        task_id: format!("stage1-run:{}", input.run.run_id),
        owner_id: input.owner_id.to_owned(),
        resource_id: input.resource_id,
        stage: ResourceTaskStage::Stage1,
        subject: input.subject,
        source_kind: "stage1_run".to_owned(),
        source_id: input.run.run_id.clone(),
        source_revision: input.run.expected_revision,
        generation: input.generation,
        state,
        attention: task_attention(state, waiting_attention),
        progress: normalized_progress(state, raw_progress, 0, 0),
        dependency: ResourceTaskDependency::Independent,
        source_fence: fence,
        review_id: None,
        error_code: input.run.error_code.clone(),
        updated_at_unix_ms: input.run.updated_at_unix_ms,
    };
    projection
        .validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
    Ok(projection)
}

#[derive(Debug, Clone)]
pub struct CurrentStage1DependencySnapshot<'a> {
    pub state: ResourceTaskDependencyState,
    pub record_id: Option<&'a str>,
    pub publication_revision: Option<u64>,
    pub source_fence_sha256: Option<&'a str>,
}

pub struct Stage2TaskProjectionInput<'a> {
    pub session: &'a ResourceStage2Session,
    pub observed_source_fence_sha256: &'a str,
    pub current_source_fence_sha256: &'a str,
    pub dependency: CurrentStage1DependencySnapshot<'a>,
    pub review_id: Option<&'a str>,
    pub review_state: Option<ResourceReviewState>,
    pub publication: Option<&'a ResourceReviewPublicationEvidence>,
    pub updated_at_unix_ms: u64,
}

pub fn project_stage2_task(
    input: Stage2TaskProjectionInput<'_>,
) -> Result<ResourceTaskProjection, ResourceControlPlaneError> {
    let fence = source_fence(
        Some(input.observed_source_fence_sha256),
        Some(input.current_source_fence_sha256),
    )?;
    let dependency_current = input.dependency.state == ResourceTaskDependencyState::Current
        && input.dependency.record_id == Some(input.session.source.record_id.as_str())
        && input.dependency.publication_revision == Some(input.session.source.publication_revision)
        && input.dependency.source_fence_sha256 == Some(input.current_source_fence_sha256);
    let projected_dependency_state =
        if input.dependency.state == ResourceTaskDependencyState::Missing {
            ResourceTaskDependencyState::Missing
        } else if dependency_current {
            ResourceTaskDependencyState::Current
        } else {
            ResourceTaskDependencyState::Stale
        };
    let dependency = ResourceTaskDependency::CurrentStage1 {
        state: projected_dependency_state,
        record_id: input.dependency.record_id.map(str::to_owned),
        publication_revision: input.dependency.publication_revision,
        source_fence_sha256: input.dependency.source_fence_sha256.map(str::to_owned),
    };
    dependency
        .validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
    let published = input.review_state == Some(ResourceReviewState::Published)
        && valid_current_publication(input.publication, &fence)
        && dependency_current;
    let state = if fence.verification == ResourceSourceFenceVerification::Stale
        || projected_dependency_state == ResourceTaskDependencyState::Stale
    {
        ResourceTaskState::Stale
    } else if projected_dependency_state == ResourceTaskDependencyState::Missing {
        ResourceTaskState::Waiting
    } else if published {
        ResourceTaskState::Published
    } else if let Some(state) = input.review_state {
        task_state_from_review(state)
    } else {
        task_state_from_stage2_session(input.session.state)
    };
    let completed = input
        .session
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                node.status,
                ResourceStage2NodeStatus::Succeeded | ResourceStage2NodeStatus::Skipped
            )
        })
        .count() as u64;
    let projection = ResourceTaskProjection {
        task_id: format!("stage2-session:{}", input.session.session_id),
        owner_id: input.session.owner_id.clone(),
        resource_id: input.session.resource_id,
        stage: ResourceTaskStage::Stage2,
        subject: ResourceTaskSubject::Item {
            item_id: input.session.item_id.clone(),
        },
        source_kind: "stage2_session".to_owned(),
        source_id: input.session.session_id.clone(),
        source_revision: input.session.revision,
        generation: input.session.generation,
        state,
        attention: task_attention(
            state,
            if projected_dependency_state == ResourceTaskDependencyState::Missing {
                ResourceAttentionDisposition::Dependency
            } else {
                ResourceAttentionDisposition::UserAction
            },
        ),
        progress: normalized_progress(
            state,
            ratio_basis_points(completed, input.session.nodes.len() as u64),
            completed,
            input.session.nodes.len() as u64,
        ),
        dependency,
        source_fence: fence,
        review_id: input.review_id.map(str::to_owned),
        error_code: input
            .session
            .nodes
            .iter()
            .find_map(|node| node.error_code.clone()),
        updated_at_unix_ms: input.updated_at_unix_ms,
    };
    projection
        .validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
    Ok(projection)
}

pub struct Stage2PackageTaskProjectionInput<'a> {
    pub package_run_id: u64,
    pub owner_id: &'a str,
    pub resource_id: u64,
    pub generation: u64,
    pub revision: u64,
    pub state: yichen_contracts::ResourceStage2PackageRunState,
    pub sessions: &'a [ResourceStage2Session],
    pub observed_source_fence_sha256: &'a str,
    pub current_source_fence_sha256: &'a str,
    pub dependency_state: ResourceTaskDependencyState,
    pub roster_generation: Option<u64>,
    pub all_reviews_published: bool,
    pub any_review_publishing: bool,
    pub any_review_failed: bool,
    pub updated_at_unix_ms: u64,
}

/// Projects the package admission as the sole top-level Stage 2 task. Item
/// sessions remain the durable execution/review detail and only contribute
/// progress, errors, and publication state to this parent.
pub fn project_stage2_package_task(
    input: Stage2PackageTaskProjectionInput<'_>,
) -> Result<ResourceTaskProjection, ResourceControlPlaneError> {
    if input.package_run_id == 0 || input.sessions.is_empty() {
        return Err(error(ResourceControlPlaneErrorKind::InvalidInput));
    }
    let fence = source_fence(
        Some(input.observed_source_fence_sha256),
        Some(input.current_source_fence_sha256),
    )?;
    let dependency = ResourceTaskDependency::CurrentStage1Roster {
        state: input.dependency_state,
        generation: input.roster_generation,
        source_fence_sha256: input
            .roster_generation
            .map(|_| input.current_source_fence_sha256.to_owned()),
    };
    dependency
        .validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
    let mut state = match input.state {
        yichen_contracts::ResourceStage2PackageRunState::Prepared => ResourceTaskState::Queued,
        yichen_contracts::ResourceStage2PackageRunState::Running => ResourceTaskState::Running,
        yichen_contracts::ResourceStage2PackageRunState::Paused => ResourceTaskState::Waiting,
        yichen_contracts::ResourceStage2PackageRunState::Cancelling => {
            ResourceTaskState::Cancelling
        }
        yichen_contracts::ResourceStage2PackageRunState::Completed if input.any_review_failed => {
            ResourceTaskState::Failed
        }
        yichen_contracts::ResourceStage2PackageRunState::Completed
            if input.any_review_publishing =>
        {
            ResourceTaskState::Publishing
        }
        yichen_contracts::ResourceStage2PackageRunState::Completed
            if input.all_reviews_published =>
        {
            ResourceTaskState::Published
        }
        yichen_contracts::ResourceStage2PackageRunState::Completed => ResourceTaskState::Review,
        yichen_contracts::ResourceStage2PackageRunState::Failed => ResourceTaskState::Failed,
        yichen_contracts::ResourceStage2PackageRunState::Cancelled => ResourceTaskState::Cancelled,
    };
    if input.dependency_state == ResourceTaskDependencyState::Stale
        || fence.verification == ResourceSourceFenceVerification::Stale
    {
        state = ResourceTaskState::Stale;
    } else if input.dependency_state == ResourceTaskDependencyState::Missing {
        state = ResourceTaskState::Waiting;
    }
    let completed_units = input
        .sessions
        .iter()
        .flat_map(|session| &session.nodes)
        .filter(|node| {
            matches!(
                node.status,
                ResourceStage2NodeStatus::Succeeded | ResourceStage2NodeStatus::Skipped
            )
        })
        .count() as u64;
    let total_units = input
        .sessions
        .iter()
        .map(|session| session.nodes.len() as u64)
        .sum::<u64>();
    let projection = ResourceTaskProjection {
        task_id: format!("stage2-package:{}", input.package_run_id),
        owner_id: input.owner_id.to_owned(),
        resource_id: input.resource_id,
        stage: ResourceTaskStage::Stage2,
        subject: ResourceTaskSubject::Resource,
        source_kind: "stage2_package_run".to_owned(),
        source_id: input.package_run_id.to_string(),
        source_revision: input.revision,
        generation: input.generation,
        state,
        attention: task_attention(
            state,
            if input.dependency_state == ResourceTaskDependencyState::Missing {
                ResourceAttentionDisposition::Dependency
            } else {
                ResourceAttentionDisposition::UserAction
            },
        ),
        progress: normalized_progress(
            state,
            ratio_basis_points(completed_units, total_units),
            completed_units,
            total_units,
        ),
        dependency,
        source_fence: fence,
        review_id: None,
        error_code: input
            .sessions
            .iter()
            .flat_map(|session| &session.nodes)
            .find_map(|node| node.error_code.clone()),
        updated_at_unix_ms: input.updated_at_unix_ms,
    };
    projection
        .validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
    Ok(projection)
}

pub struct Stage3TaskProjectionInput<'a> {
    pub session: &'a ResourceStage3Session,
    pub current_source_fence_sha256: &'a str,
    pub review_id: Option<&'a str>,
    pub review_state: Option<ResourceReviewState>,
    pub publication: Option<&'a ResourceReviewPublicationEvidence>,
}

pub fn project_stage3_task(
    input: Stage3TaskProjectionInput<'_>,
) -> Result<ResourceTaskProjection, ResourceControlPlaneError> {
    let fence = source_fence(
        Some(&input.session.source.source_fence_sha256),
        Some(input.current_source_fence_sha256),
    )?;
    let published = input.review_state == Some(ResourceReviewState::Published)
        && valid_current_publication(input.publication, &fence);
    let state = if fence.verification == ResourceSourceFenceVerification::Stale {
        ResourceTaskState::Stale
    } else if published {
        ResourceTaskState::Published
    } else if let Some(state) = input.review_state {
        task_state_from_review(state)
    } else {
        task_state_from_stage3_session(input.session.state)
    };
    let raw_progress = stage3_progress(input.session.state);
    let projection = ResourceTaskProjection {
        task_id: format!("stage3-session:{}", input.session.session_id),
        owner_id: input.session.owner_id.clone(),
        resource_id: input.session.resource_id,
        stage: ResourceTaskStage::Stage3,
        subject: match &input.session.source.subject {
            yichen_contracts::ResourceStage3Subject::Resource => ResourceTaskSubject::File {
                entry_id: input.session.source.entry_id.clone(),
            },
            yichen_contracts::ResourceStage3Subject::Item { item_id } => {
                ResourceTaskSubject::Item {
                    item_id: item_id.clone(),
                }
            }
        },
        source_kind: "stage3_session".to_owned(),
        source_id: input.session.session_id.clone(),
        source_revision: input.session.revision,
        generation: input.session.generation,
        state,
        attention: task_attention(state, ResourceAttentionDisposition::AutomaticRetry),
        progress: normalized_progress(state, raw_progress, 0, 0),
        dependency: ResourceTaskDependency::Independent,
        source_fence: fence,
        review_id: input.review_id.map(str::to_owned),
        error_code: input.session.last_error_code.clone(),
        updated_at_unix_ms: input.session.updated_at_unix_ms,
    };
    projection
        .validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
    Ok(projection)
}

pub fn build_resource_control_plane_detail(
    rollup: ResourceReviewRollup,
    mut tasks: Vec<ResourceTaskProjection>,
) -> Result<ResourceControlPlaneDetail, ResourceControlPlaneError> {
    tasks.sort_by(|left, right| {
        (left.stage, left.task_id.as_str()).cmp(&(right.stage, right.task_id.as_str()))
    });
    let mut detail = ResourceControlPlaneDetail {
        summary: ResourceControlPlaneSummary {
            owner_id: rollup.owner_id.clone(),
            resource_id: rollup.resource_id,
            projection_revision: rollup.projection_revision,
            facts_state: rollup.facts.basis.state,
            information_state: rollup.information.basis.state,
            knowledge_state: rollup.knowledge.basis.state,
            complete: rollup.complete,
            action_required: false,
            task_states: Vec::new(),
            task_stages: Vec::new(),
            task_count: 0,
            updated_at_unix_ms: rollup.updated_at_unix_ms,
        },
        rollup,
        tasks,
    };
    detail.summary = ResourceControlPlaneSummary::from_detail(&detail);
    detail
        .validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
    Ok(detail)
}

fn aggregate_publications<'a>(
    prefix: &str,
    generation: u64,
    aggregate_source_fence_sha256: &str,
    publications: impl Iterator<Item = &'a ResourceReviewPublicationEvidence>,
) -> Result<ResourceReviewPublicationEvidence, ResourceControlPlaneError> {
    validate_sha256(aggregate_source_fence_sha256)?;
    let mut publications = publications.collect::<Vec<_>>();
    publications.sort_by(|left, right| left.receipt_id.cmp(&right.receipt_id));
    if publications.is_empty() {
        return Err(error(ResourceControlPlaneErrorKind::StorageIntegrity));
    }
    let digest = sha256_json(&publications)?;
    Ok(ResourceReviewPublicationEvidence {
        receipt_id: format!("{prefix}:{generation}:{digest}"),
        publication_revision: publications
            .iter()
            .map(|publication| publication.publication_revision)
            .max()
            .expect("non-empty publications"),
        source_fence_sha256: aggregate_source_fence_sha256.to_owned(),
        content_sha256: digest,
        verified_at_unix_ms: publications
            .iter()
            .map(|publication| publication.verified_at_unix_ms)
            .max()
            .expect("non-empty publications"),
    })
}

fn sha256_json<T: Serialize>(value: &T) -> Result<String, ResourceControlPlaneError> {
    let bytes = serde_json::to_vec(value)
        .map_err(|_| error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn source_fence(
    observed: Option<&str>,
    current: Option<&str>,
) -> Result<ResourceSourceFenceProjection, ResourceControlPlaneError> {
    let projection = ResourceSourceFenceProjection {
        observed_sha256: observed.map(str::to_owned),
        current_sha256: current.map(str::to_owned),
        verification: match (observed, current) {
            (Some(left), Some(right)) if left == right => ResourceSourceFenceVerification::Current,
            (Some(_), Some(_)) => ResourceSourceFenceVerification::Stale,
            _ => ResourceSourceFenceVerification::Missing,
        },
    };
    projection
        .validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))?;
    Ok(projection)
}

fn aggregate_incomplete_state(states: &[ResourceReviewSlotState]) -> ResourceReviewSlotState {
    [
        ResourceReviewSlotState::IntegrityBlocked,
        ResourceReviewSlotState::Stale,
        ResourceReviewSlotState::Failed,
        ResourceReviewSlotState::Cancelled,
        ResourceReviewSlotState::Rejected,
        ResourceReviewSlotState::Returned,
        ResourceReviewSlotState::Publishing,
        ResourceReviewSlotState::Review,
        ResourceReviewSlotState::Waiting,
        ResourceReviewSlotState::Running,
        ResourceReviewSlotState::Queued,
        ResourceReviewSlotState::Missing,
    ]
    .into_iter()
    .find(|state| states.contains(state))
    .unwrap_or(ResourceReviewSlotState::Missing)
}

const fn review_attention(
    state: ResourceReviewSlotState,
    waiting: ResourceAttentionDisposition,
) -> ResourceAttentionDisposition {
    match state {
        ResourceReviewSlotState::Missing | ResourceReviewSlotState::Review => {
            ResourceAttentionDisposition::UserAction
        }
        ResourceReviewSlotState::Waiting => waiting,
        ResourceReviewSlotState::Returned
        | ResourceReviewSlotState::Rejected
        | ResourceReviewSlotState::Stale
        | ResourceReviewSlotState::IntegrityBlocked
        | ResourceReviewSlotState::Failed
        | ResourceReviewSlotState::Cancelled => ResourceAttentionDisposition::Terminal,
        ResourceReviewSlotState::Queued
        | ResourceReviewSlotState::Running
        | ResourceReviewSlotState::Publishing
        | ResourceReviewSlotState::Published
        | ResourceReviewSlotState::NotApplicable => ResourceAttentionDisposition::None,
    }
}

const fn task_attention(
    state: ResourceTaskState,
    waiting: ResourceAttentionDisposition,
) -> ResourceAttentionDisposition {
    match state {
        ResourceTaskState::Waiting => waiting,
        ResourceTaskState::Review => ResourceAttentionDisposition::UserAction,
        ResourceTaskState::Failed | ResourceTaskState::Cancelled | ResourceTaskState::Stale => {
            ResourceAttentionDisposition::Terminal
        }
        ResourceTaskState::Queued
        | ResourceTaskState::Running
        | ResourceTaskState::Cancelling
        | ResourceTaskState::Publishing
        | ResourceTaskState::Published => ResourceAttentionDisposition::None,
    }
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

const fn slot_state_from_stage3_session(
    state: ResourceStage3SessionState,
) -> ResourceReviewSlotState {
    match state {
        ResourceStage3SessionState::Queued => ResourceReviewSlotState::Queued,
        ResourceStage3SessionState::Preflight
        | ResourceStage3SessionState::Reading
        | ResourceStage3SessionState::Cleaning
        | ResourceStage3SessionState::Structuring
        | ResourceStage3SessionState::Analyzing
        | ResourceStage3SessionState::Validating => ResourceReviewSlotState::Running,
        ResourceStage3SessionState::ReadyForReview => ResourceReviewSlotState::Review,
        ResourceStage3SessionState::Completed => ResourceReviewSlotState::Published,
        ResourceStage3SessionState::Unsupported | ResourceStage3SessionState::Failed => {
            ResourceReviewSlotState::Failed
        }
        ResourceStage3SessionState::Cancelled => ResourceReviewSlotState::Cancelled,
        ResourceStage3SessionState::Stale => ResourceReviewSlotState::Stale,
    }
}

const fn task_state_from_stage1_run(state: ResourceManagerIndexRunStatus) -> ResourceTaskState {
    match state {
        ResourceManagerIndexRunStatus::Queued => ResourceTaskState::Queued,
        ResourceManagerIndexRunStatus::Running => ResourceTaskState::Running,
        ResourceManagerIndexRunStatus::WaitingForChannel => ResourceTaskState::Waiting,
        ResourceManagerIndexRunStatus::Completed => ResourceTaskState::Waiting,
        ResourceManagerIndexRunStatus::Failed => ResourceTaskState::Failed,
        ResourceManagerIndexRunStatus::Cancelled => ResourceTaskState::Cancelled,
    }
}

const fn task_state_from_stage2_session(state: ResourceStage2SessionState) -> ResourceTaskState {
    match state {
        ResourceStage2SessionState::Prepared => ResourceTaskState::Queued,
        ResourceStage2SessionState::Running => ResourceTaskState::Running,
        ResourceStage2SessionState::Paused => ResourceTaskState::Waiting,
        ResourceStage2SessionState::Cancelling => ResourceTaskState::Cancelling,
        ResourceStage2SessionState::Cancelled => ResourceTaskState::Cancelled,
        ResourceStage2SessionState::ReadyForReview => ResourceTaskState::Review,
        ResourceStage2SessionState::Failed => ResourceTaskState::Failed,
        ResourceStage2SessionState::Frozen => ResourceTaskState::Stale,
    }
}

const fn task_state_from_stage3_session(state: ResourceStage3SessionState) -> ResourceTaskState {
    match state {
        ResourceStage3SessionState::Queued => ResourceTaskState::Queued,
        ResourceStage3SessionState::Preflight
        | ResourceStage3SessionState::Reading
        | ResourceStage3SessionState::Cleaning
        | ResourceStage3SessionState::Structuring
        | ResourceStage3SessionState::Analyzing
        | ResourceStage3SessionState::Validating => ResourceTaskState::Running,
        ResourceStage3SessionState::ReadyForReview => ResourceTaskState::Review,
        ResourceStage3SessionState::Completed => ResourceTaskState::Published,
        ResourceStage3SessionState::Unsupported | ResourceStage3SessionState::Failed => {
            ResourceTaskState::Failed
        }
        ResourceStage3SessionState::Cancelled => ResourceTaskState::Cancelled,
        ResourceStage3SessionState::Stale => ResourceTaskState::Stale,
    }
}

const fn task_state_from_review(state: ResourceReviewState) -> ResourceTaskState {
    match state {
        ResourceReviewState::Pending => ResourceTaskState::Review,
        ResourceReviewState::Publishing => ResourceTaskState::Publishing,
        ResourceReviewState::Published => ResourceTaskState::Review,
        ResourceReviewState::Returned
        | ResourceReviewState::Rejected
        | ResourceReviewState::IntegrityBlocked => ResourceTaskState::Failed,
        ResourceReviewState::Stale => ResourceTaskState::Stale,
    }
}

const fn task_state_from_slot(state: ResourceReviewSlotState) -> ResourceTaskState {
    match state {
        ResourceReviewSlotState::Queued => ResourceTaskState::Queued,
        ResourceReviewSlotState::Running => ResourceTaskState::Running,
        ResourceReviewSlotState::Waiting | ResourceReviewSlotState::Missing => {
            ResourceTaskState::Waiting
        }
        ResourceReviewSlotState::Review => ResourceTaskState::Review,
        ResourceReviewSlotState::Publishing => ResourceTaskState::Publishing,
        ResourceReviewSlotState::Published => ResourceTaskState::Review,
        ResourceReviewSlotState::Returned
        | ResourceReviewSlotState::Rejected
        | ResourceReviewSlotState::IntegrityBlocked
        | ResourceReviewSlotState::Failed => ResourceTaskState::Failed,
        ResourceReviewSlotState::Cancelled => ResourceTaskState::Cancelled,
        ResourceReviewSlotState::Stale => ResourceTaskState::Stale,
        ResourceReviewSlotState::NotApplicable => ResourceTaskState::Cancelled,
    }
}

fn valid_current_publication(
    publication: Option<&ResourceReviewPublicationEvidence>,
    fence: &ResourceSourceFenceProjection,
) -> bool {
    publication.is_some_and(|publication| {
        publication.validate().is_ok()
            && fence.verification == ResourceSourceFenceVerification::Current
            && fence.observed_sha256.as_deref() == Some(publication.source_fence_sha256.as_str())
    })
}

fn normalized_progress(
    state: ResourceTaskState,
    raw_basis_points: u32,
    completed_units: u64,
    total_units: u64,
) -> ResourceTaskProgress {
    let basis_points = match state {
        ResourceTaskState::Queued => 0,
        ResourceTaskState::Running | ResourceTaskState::Cancelling | ResourceTaskState::Waiting => {
            raw_basis_points.min(8_999) as u16
        }
        ResourceTaskState::Review => 9_000,
        ResourceTaskState::Publishing => 9_500,
        ResourceTaskState::Published
        | ResourceTaskState::Failed
        | ResourceTaskState::Cancelled
        | ResourceTaskState::Stale => 10_000,
    };
    ResourceTaskProgress {
        completed_units: completed_units.min(total_units),
        total_units,
        basis_points,
    }
}

fn ratio_basis_points(completed: u64, total: u64) -> u32 {
    match completed.saturating_mul(8_999).checked_div(total) {
        Some(value) => u32::try_from(value).unwrap_or(8_999),
        None => 0,
    }
}

const fn stage3_progress(state: ResourceStage3SessionState) -> u32 {
    match state {
        ResourceStage3SessionState::Queued => 0,
        ResourceStage3SessionState::Preflight => 1_000,
        ResourceStage3SessionState::Reading => 2_500,
        ResourceStage3SessionState::Cleaning => 4_000,
        ResourceStage3SessionState::Structuring => 5_500,
        ResourceStage3SessionState::Analyzing => 7_000,
        ResourceStage3SessionState::Validating => 8_500,
        ResourceStage3SessionState::ReadyForReview => 9_000,
        ResourceStage3SessionState::Completed => 10_000,
        ResourceStage3SessionState::Unsupported
        | ResourceStage3SessionState::Failed
        | ResourceStage3SessionState::Cancelled
        | ResourceStage3SessionState::Stale => 10_000,
    }
}

fn review_states(summary: &ResourceControlPlaneSummary) -> BTreeSet<ResourceReviewSlotState> {
    [
        summary.facts_state,
        summary.information_state,
        summary.knowledge_state,
    ]
    .into_iter()
    .collect()
}

const fn review_state_token(state: ResourceReviewSlotState) -> &'static str {
    match state {
        ResourceReviewSlotState::Missing => "missing",
        ResourceReviewSlotState::Queued => "queued",
        ResourceReviewSlotState::Running => "running",
        ResourceReviewSlotState::Waiting => "waiting",
        ResourceReviewSlotState::Review => "review",
        ResourceReviewSlotState::Publishing => "publishing",
        ResourceReviewSlotState::Published => "published",
        ResourceReviewSlotState::Returned => "returned",
        ResourceReviewSlotState::Rejected => "rejected",
        ResourceReviewSlotState::Stale => "stale",
        ResourceReviewSlotState::IntegrityBlocked => "integrity_blocked",
        ResourceReviewSlotState::Failed => "failed",
        ResourceReviewSlotState::Cancelled => "cancelled",
        ResourceReviewSlotState::NotApplicable => "not_applicable",
    }
}

const fn task_state_token(state: ResourceTaskState) -> &'static str {
    match state {
        ResourceTaskState::Queued => "queued",
        ResourceTaskState::Running => "running",
        ResourceTaskState::Cancelling => "cancelling",
        ResourceTaskState::Waiting => "waiting",
        ResourceTaskState::Review => "review",
        ResourceTaskState::Publishing => "publishing",
        ResourceTaskState::Published => "published",
        ResourceTaskState::Failed => "failed",
        ResourceTaskState::Cancelled => "cancelled",
        ResourceTaskState::Stale => "stale",
    }
}

const fn task_stage_token(stage: ResourceTaskStage) -> &'static str {
    match stage {
        ResourceTaskStage::Stage1 => "stage1",
        ResourceTaskStage::Stage2 => "stage2",
        ResourceTaskStage::Stage3 => "stage3",
    }
}

fn parse_summary(
    payload: &str,
    owner_id: &str,
) -> Result<ResourceControlPlaneSummary, ResourceControlPlaneError> {
    let summary = serde_json::from_str::<ResourceControlPlaneSummary>(payload)
        .map_err(|_| error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
    summary
        .validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
    if summary.owner_id != owner_id {
        return Err(error(ResourceControlPlaneErrorKind::StorageIntegrity));
    }
    Ok(summary)
}

fn parse_detail(
    payload: &str,
    owner_id: &str,
    resource_id: i64,
) -> Result<ResourceControlPlaneDetail, ResourceControlPlaneError> {
    let detail = serde_json::from_str::<ResourceControlPlaneDetail>(payload)
        .map_err(|_| error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
    detail
        .validate()
        .map_err(|_| error(ResourceControlPlaneErrorKind::StorageIntegrity))?;
    if detail.rollup.owner_id != owner_id || to_i64(detail.rollup.resource_id)? != resource_id {
        return Err(error(ResourceControlPlaneErrorKind::StorageIntegrity));
    }
    Ok(detail)
}

fn validate_owner(owner_id: &str) -> Result<(), ResourceControlPlaneError> {
    if invalid_id(owner_id) {
        return Err(error(ResourceControlPlaneErrorKind::InvalidInput));
    }
    Ok(())
}

fn validate_sha256(value: &str) -> Result<(), ResourceControlPlaneError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(error(ResourceControlPlaneErrorKind::InvalidInput));
    }
    Ok(())
}

fn invalid_id(value: &str) -> bool {
    value.trim().is_empty() || value.len() > 512 || value.chars().any(char::is_control)
}

fn to_i64(value: u64) -> Result<i64, ResourceControlPlaneError> {
    i64::try_from(value).map_err(|_| error(ResourceControlPlaneErrorKind::InvalidInput))
}

const fn error(kind: ResourceControlPlaneErrorKind) -> ResourceControlPlaneError {
    ResourceControlPlaneError { kind }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        ResourceIndexReviewFactDecision, ResourceIndexReviewFactDraft,
        ResourceManagerIndexRunStatus, ResourceReviewDraftEnvelope, ResourceReviewDraftPayload,
        ResourceReviewStage3Draft, ResourceStage2InformationReviewDraft,
        ResourceStage3ReviewDecision,
    };

    fn digest(byte: char) -> String {
        byte.to_string().repeat(64)
    }

    fn publication(id: &str, source: &str) -> ResourceReviewPublicationEvidence {
        ResourceReviewPublicationEvidence {
            receipt_id: id.to_owned(),
            publication_revision: 1,
            source_fence_sha256: source.to_owned(),
            content_sha256: digest('c'),
            verified_at_unix_ms: 100,
        }
    }

    #[test]
    fn replaced_stage1_source_with_no_verified_publication_pair_projects_stale() {
        let observed = digest('a');
        let current = digest('b');
        let slot = project_stage1_facts_slot(Stage1FactsRollupInput {
            owner_id: "owner-1",
            resource_id: 1,
            generation: 3,
            observed_source_fence_sha256: &observed,
            current_source_fence_sha256: &current,
            run_status: ResourceManagerIndexRunStatus::Completed,
            required_unit_ids: &[],
            review_units: &[],
            publications: &[],
            updated_at_unix_ms: 100,
        })
        .expect("historical publication without its old pair is not global corruption");

        assert_eq!(slot.basis.state, ResourceReviewSlotState::Stale);
        assert_eq!(
            slot.basis.source_fence.verification,
            ResourceSourceFenceVerification::Stale
        );
        assert_eq!(slot.verified_receipt_count, 0);
    }

    #[test]
    fn multi_item_information_requires_every_current_roster_item() {
        let roster_items = vec![
            Stage1RosterItemSnapshot {
                item_id: "item-a".to_owned(),
                record_id: "record-a".to_owned(),
                publication_revision: 1,
                expected_stage2_source_fence_sha256: digest('a'),
            },
            Stage1RosterItemSnapshot {
                item_id: "item-b".to_owned(),
                record_id: "record-b".to_owned(),
                publication_revision: 2,
                expected_stage2_source_fence_sha256: digest('d'),
            },
        ];
        let aggregate_source_fence = digest('e');
        let roster_digest = digest('b');
        let roster = || Stage1CurrentRosterSnapshot {
            owner_id: "owner-1",
            resource_id: 1,
            generation: 3,
            aggregate_source_fence_sha256: &aggregate_source_fence,
            roster_sha256: &roster_digest,
            items: &roster_items,
        };
        let mut items = vec![Stage2ItemReviewSnapshot {
            item_id: "item-a".to_owned(),
            source_record_id: "record-a".to_owned(),
            source_publication_revision: 1,
            generation: 1,
            source_fence_sha256: digest('a'),
            state: ResourceReviewSlotState::Published,
            publication: Some(publication("receipt-a", &digest('a'))),
            updated_at_unix_ms: 100,
        }];
        let partial = project_stage2_information_slot(roster(), &items, None, 100)
            .expect("partial roster projection");
        assert_eq!(partial.basis.state, ResourceReviewSlotState::Missing);
        assert_eq!(partial.missing_item_count, 1);
        items.push(Stage2ItemReviewSnapshot {
            item_id: "item-b".to_owned(),
            source_record_id: "record-b".to_owned(),
            source_publication_revision: 2,
            generation: 1,
            state: ResourceReviewSlotState::Published,
            source_fence_sha256: digest('d'),
            publication: Some(publication("receipt-b", &digest('d'))),
            updated_at_unix_ms: 100,
        });
        let complete = project_stage2_information_slot(roster(), &items, None, 100)
            .expect("full roster projection");
        assert_eq!(complete.basis.state, ResourceReviewSlotState::Published);
        assert_eq!(complete.published_item_count, 2);
        assert!(complete.basis.publication.is_some());

        items[1].source_fence_sha256 = digest('f');
        items[1].publication = Some(publication("receipt-b-old", &digest('f')));
        let stale = project_stage2_information_slot(roster(), &items, None, 101)
            .expect("old item fence projects stale");
        assert_eq!(stale.basis.state, ResourceReviewSlotState::Stale);
        assert_eq!(stale.published_item_count, 1);
    }

    #[test]
    fn completed_stage1_run_with_review_pending_is_not_published() {
        let run = ResourceManagerIndexRun {
            run_id: "run-1".to_owned(),
            batch_id: "batch-1".to_owned(),
            entry_id: "entry-1".to_owned(),
            expected_revision: 1,
            status: ResourceManagerIndexRunStatus::Completed,
            error_code: None,
            llm_invocation: None,
            stage1_direct_target_plan: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 2,
        };
        let projection = project_stage1_task(Stage1TaskProjectionInput {
            owner_id: "owner-1",
            resource_id: 1,
            generation: 1,
            subject: ResourceTaskSubject::Resource,
            run: &run,
            progress: None,
            observed_source_fence_sha256: &digest('a'),
            current_source_fence_sha256: &digest('a'),
            review_state: Some(ResourceReviewSlotState::Review),
            publication: None,
        })
        .expect("Stage1 projection");
        assert_eq!(projection.state, ResourceTaskState::Review);
        assert_ne!(projection.state, ResourceTaskState::Published);

        let mut waiting_run = run.clone();
        waiting_run.run_id = "run-awaiting-channel".to_owned();
        waiting_run.status = ResourceManagerIndexRunStatus::WaitingForChannel;
        let waiting = project_stage1_task(Stage1TaskProjectionInput {
            owner_id: "owner-1",
            resource_id: 1,
            generation: 1,
            subject: ResourceTaskSubject::Resource,
            run: &waiting_run,
            progress: None,
            observed_source_fence_sha256: &digest('a'),
            current_source_fence_sha256: &digest('a'),
            review_state: None,
            publication: None,
        })
        .expect("awaiting channel projection");
        assert_eq!(waiting.state, ResourceTaskState::Waiting);
        assert_eq!(
            waiting.attention,
            ResourceAttentionDisposition::AutomaticRetry
        );
    }

    #[test]
    fn structure_task_cannot_borrow_facts_publication_or_parent_completion() {
        let run = ResourceManagerIndexRun {
            run_id: "run-structure".to_owned(),
            batch_id: "batch-structure".to_owned(),
            entry_id: "entry-structure".to_owned(),
            expected_revision: 2,
            status: ResourceManagerIndexRunStatus::Completed,
            error_code: None,
            llm_invocation: None,
            stage1_direct_target_plan: None,
            created_at_unix_ms: 1,
            updated_at_unix_ms: 2,
        };
        let source = digest('a');
        let receipt = publication("receipt-facts", &source);
        let project = |run, structure_publication_recorded| {
            project_stage1_task_with_structure_publication(
                Stage1TaskProjectionInput {
                    owner_id: "owner-1",
                    resource_id: 1,
                    generation: 3,
                    subject: ResourceTaskSubject::Resource,
                    run,
                    progress: None,
                    observed_source_fence_sha256: &source,
                    current_source_fence_sha256: &source,
                    review_state: Some(ResourceReviewSlotState::Published),
                    publication: Some(&receipt),
                },
                Some(structure_publication_recorded),
            )
            .expect("structure task projection")
        };
        assert_eq!(project(&run, false).state, ResourceTaskState::Waiting);
        let running = ResourceManagerIndexRun {
            status: ResourceManagerIndexRunStatus::Running,
            ..run.clone()
        };
        assert_eq!(project(&running, true).state, ResourceTaskState::Running);
    }

    #[test]
    fn nontext_knowledge_is_only_complete_through_explicit_current_source_na() {
        let source = digest('a');
        let evidence = ResourceReviewNotApplicableEvidence {
            reason_code: "nontext_source".to_owned(),
            declared_by: "host-preflight".to_owned(),
            source_fence: source_fence(Some(&source), Some(&source)).expect("current fence"),
            declared_at_unix_ms: 100,
        };
        let slot = project_stage3_knowledge_slot(Stage3KnowledgeRollupInput {
            owner_id: "owner-1",
            resource_id: 1,
            current_source_fence_sha256: &source,
            session: None,
            review_state: None,
            corpus: None,
            publication: None,
            not_applicable: Some(evidence),
            updated_at_unix_ms: 100,
        })
        .expect("explicit nontext N/A");
        assert_eq!(slot.basis.state, ResourceReviewSlotState::NotApplicable);
        assert!(slot.basis.satisfies_completion());
    }

    #[test]
    fn raw_stage_status_adapters_never_invent_publication() {
        assert_eq!(
            task_state_from_stage1_run(ResourceManagerIndexRunStatus::Queued),
            ResourceTaskState::Queued
        );
        assert_eq!(
            task_state_from_stage1_run(ResourceManagerIndexRunStatus::Running),
            ResourceTaskState::Running
        );
        assert_eq!(
            task_state_from_stage1_run(ResourceManagerIndexRunStatus::WaitingForChannel),
            ResourceTaskState::Waiting
        );
        assert_eq!(
            task_state_from_stage1_run(ResourceManagerIndexRunStatus::Completed),
            ResourceTaskState::Waiting
        );
        assert_eq!(
            task_state_from_stage2_session(ResourceStage2SessionState::ReadyForReview),
            ResourceTaskState::Review
        );
        assert_eq!(
            task_state_from_stage2_session(ResourceStage2SessionState::Frozen),
            ResourceTaskState::Stale
        );
        assert_eq!(
            task_state_from_stage3_session(ResourceStage3SessionState::ReadyForReview),
            ResourceTaskState::Review
        );
        assert_eq!(
            task_state_from_stage3_session(ResourceStage3SessionState::Unsupported),
            ResourceTaskState::Failed
        );
        assert_eq!(
            task_state_from_review(ResourceReviewState::Publishing),
            ResourceTaskState::Publishing
        );
        assert_eq!(
            task_state_from_review(ResourceReviewState::IntegrityBlocked),
            ResourceTaskState::Failed
        );
    }

    #[derive(Default)]
    struct DraftSpy {
        facts: usize,
        information: usize,
        knowledge: usize,
    }

    impl ResourceControlPlaneDraftWriter for DraftSpy {
        fn save_facts_legacy_fact(
            &mut self,
            _: &ResourceControlPlaneStage1LegacyFactDraft,
        ) -> Result<(), ResourceControlPlaneError> {
            self.facts += 1;
            Ok(())
        }

        fn save_facts_legacy_boundary(
            &mut self,
            _: &ResourceControlPlaneStage1LegacyBoundaryDraft,
        ) -> Result<(), ResourceControlPlaneError> {
            self.facts += 1;
            Ok(())
        }

        fn save_facts_direct(
            &mut self,
            _: &yichen_contracts::ResourceControlPlaneStage1DirectDraft,
        ) -> Result<(), ResourceControlPlaneError> {
            self.facts += 1;
            Ok(())
        }

        fn save_information(
            &mut self,
            _: &yichen_contracts::ResourceReviewDraftEnvelope,
        ) -> Result<(), ResourceControlPlaneError> {
            self.information += 1;
            Ok(())
        }

        fn save_knowledge(
            &mut self,
            _: &yichen_contracts::ResourceReviewDraftEnvelope,
        ) -> Result<(), ResourceControlPlaneError> {
            self.knowledge += 1;
            Ok(())
        }
    }

    #[test]
    fn draft_router_calls_only_the_owned_stage_writer() {
        let command = ResourceControlPlaneDraftCommand::FactsLegacyFact(
            ResourceControlPlaneStage1LegacyFactDraft {
                entry_id: "entry-1".to_owned(),
                unit_id: "unit-1".to_owned(),
                expected_revision: 1,
                expected_payload_sha256: digest('c'),
                draft: Some(ResourceIndexReviewFactDraft {
                    entry_id: "entry-1".to_owned(),
                    unit_id: "unit-1".to_owned(),
                    base_automatic_payload_sha256: digest('a'),
                    item_ids: vec!["item-1".to_owned()],
                    decision: ResourceIndexReviewFactDecision {
                        structure_action: None,
                        field_overrides: Vec::new(),
                        classification_overrides: Vec::new(),
                        item_instruction_updates: Vec::new(),
                        review_acknowledgements: None,
                    },
                    cleared_field_keys: Vec::new(),
                    cleared_classification_item_ids: vec!["item-1".to_owned()],
                    review_acknowledgements: None,
                    updated_at_unix_ms: 100,
                }),
                updated_at_unix_ms: 100,
            },
        );
        let mut spy = DraftSpy::default();
        save_resource_control_plane_draft(&mut spy, &command).expect("route fact draft");
        assert_eq!((spy.facts, spy.information, spy.knowledge), (1, 0, 0));

        let information =
            ResourceControlPlaneDraftCommand::Information(ResourceReviewDraftEnvelope {
                review_id: "1".to_owned(),
                candidate_sha256: digest('b'),
                expected_draft_revision: 0,
                draft_revision: 1,
                actor_id: "reviewer-1".to_owned(),
                payload: ResourceReviewDraftPayload::Stage2Information(
                    ResourceStage2InformationReviewDraft {
                        pending_id: "pending-1".to_owned(),
                        expected_pending_revision: 1,
                        draft_revision: 1,
                        classification_id: "resource.text".to_owned(),
                        classification_explanation: "Text information".to_owned(),
                        field_decisions: Vec::new(),
                    },
                ),
                updated_at_unix_ms: 100,
            });
        save_resource_control_plane_draft(&mut spy, &information).expect("route information draft");
        assert_eq!((spy.facts, spy.information, spy.knowledge), (1, 1, 0));

        let knowledge = ResourceControlPlaneDraftCommand::Knowledge(ResourceReviewDraftEnvelope {
            review_id: "2".to_owned(),
            candidate_sha256: digest('b'),
            expected_draft_revision: 0,
            draft_revision: 1,
            actor_id: "reviewer-1".to_owned(),
            payload: ResourceReviewDraftPayload::Stage3Corpus(ResourceReviewStage3Draft {
                pending_id: "pending-2".to_owned(),
                candidate_manifest_sha256: digest('b'),
                decision: ResourceStage3ReviewDecision::PublishTestCorpus,
                reason_code: "reviewed".to_owned(),
                note: String::new(),
            }),
            updated_at_unix_ms: 100,
        });
        save_resource_control_plane_draft(&mut spy, &knowledge).expect("route knowledge draft");
        assert_eq!((spy.facts, spy.information, spy.knowledge), (1, 1, 1));
    }

    #[test]
    fn v33_projection_sql_is_append_only_and_owner_scoped() {
        for required in [
            "resource_control_projection_versions",
            "UNIQUE (owner_id, resource_id, projection_revision)",
            "summary_payload",
            "detail_payload",
            "BEFORE UPDATE OR DELETE",
            "USING gin(review_states)",
            "resource_control_projection_facts_state",
            "resource_control_projection_information_state",
            "resource_control_projection_knowledge_state",
        ] {
            assert!(RESOURCE_CONTROL_PLANE_PROJECTION_MIGRATION_SQL.contains(required));
        }
        for required in [
            "WHERE owner_id = $1",
            "facts_state = ANY($6)",
            "information_state = ANY($7)",
            "knowledge_state = ANY($8)",
            "projected_at_unix_ms, resource_id, projection_revision",
        ] {
            assert!(RESOURCE_CONTROL_PLANE_LIST_SQL.contains(required));
        }
    }
}
