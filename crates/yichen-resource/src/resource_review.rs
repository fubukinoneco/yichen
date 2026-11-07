use std::{collections::HashMap, fmt};

use postgres::{GenericClient, IsolationLevel, Transaction};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    ResourceReviewAnomalyFlag, ResourceReviewBatchAction, ResourceReviewBatchExecuteRequest,
    ResourceReviewBatchExecutionItem, ResourceReviewBatchExecutionResult,
    ResourceReviewBatchExecutionStatus, ResourceReviewBatchPlan,
    ResourceReviewBatchPlanDisposition, ResourceReviewBatchPlanItem,
    ResourceReviewBatchPlanRequest, ResourceReviewBatchTargetFence, ResourceReviewClaimCommand,
    ResourceReviewClosureCommand, ResourceReviewClosureKind, ResourceReviewCursor,
    ResourceReviewDetail, ResourceReviewDetailPayload, ResourceReviewDraftEnvelope,
    ResourceReviewDraftPayload, ResourceReviewEvent, ResourceReviewEventCursor,
    ResourceReviewEventKind, ResourceReviewEventListFilter, ResourceReviewEventPage,
    ResourceReviewHeader, ResourceReviewInvalidEntry, ResourceReviewInvalidSource,
    ResourceReviewListFilter, ResourceReviewPage, ResourceReviewPayloadKind,
    ResourceReviewPublicationClaim, ResourceReviewPublicationReceipt,
    ResourceReviewQuarantineBlockedReason, ResourceReviewQuarantineRequest,
    ResourceReviewQuarantineResult, ResourceReviewReleaseCommand, ResourceReviewStage,
    ResourceReviewState, ResourceStage2InformationPublicationReceipt,
    ResourceStage2InformationPublishing, ResourceStage2InformationReviewDraft,
    ResourceStage2InformationReviewPending, ResourceStage2InformationReviewState,
    ResourceStage2ReviewClosureKind, ResourceStage2ReviewClosureReceipt,
    ResourceStage3CandidateManifest, ResourceStage3CandidateState,
    ResourceStage3CorpusReviewPending,
};

use crate::stage3_storage::{
    RESOURCE_STAGE3_START_RECEIPT_TTL_MS, lock_stage3_artifact_cleanup_session,
    lock_stage3_start_command,
};
use crate::storage::PostgresResourceIdentityStore;

const REVIEW_HEADER_COLUMNS: &str =
    "review_id, owner_id, resource_id, item_id, stage_id, payload_kind, payload_ref,
     generation, classification_id, pipeline_id, source_fence_sha256, candidate_sha256,
     state, revision, pending_revision, draft_revision, decision_revision,
     publication_revision, claimed_by, claim_expires_at_unix_ms, anomaly_flags,
     created_at_unix_ms, updated_at_unix_ms";

const ENQUEUE_STAGE3_ARTIFACT_CLEANUP_SQL: &str = r#"
INSERT INTO yichen_resource.resource_stage3_artifact_cleanup_queue(
    owner_id, session_id, resource_id, generation, source_fence_sha256,
    quarantine_id, attempt_count, not_before_unix_ms,
    enqueued_at_unix_ms, updated_at_unix_ms
) VALUES ($1, $2, $3, $4, $5, $6, 0, $7, $7, $7)
"#;
const RETIRE_STAGE3_START_RECEIPT_SQL: &str = r#"
UPDATE yichen_resource.resource_stage3_start_command_receipts
SET session_payload = $1, expires_at_unix_ms = $2,
    retired_at_unix_ms = $3, updated_at_unix_ms = $3
WHERE owner_id = $4 AND command_key = $5
  AND session_id = $6 AND retired_at_unix_ms IS NULL
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceReviewErrorKind {
    InvalidInput,
    PermissionDenied,
    NotFound,
    RevisionConflict,
    StateConflict,
    StorageUnavailable,
    StorageIntegrity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceReviewMutationCapability {
    Claim,
    Release,
    Edit,
    Return,
    Reject,
    Publish,
    Reconcile,
    Admin,
    BatchPlan,
    BatchExecute,
}

#[derive(Debug, Clone, Copy)]
pub struct ResourceReviewAuthorizationContext<'a> {
    pub owner_id: &'a str,
    pub actor_id: &'a str,
    pub capability: ResourceReviewMutationCapability,
}

pub trait ResourceReviewAuthorizationPort {
    fn is_authorized(&self, context: ResourceReviewAuthorizationContext<'_>) -> bool;
}

/// The current desktop identity model has one human owner. Keeping this policy
/// behind an explicit port makes every mutation fail closed without inventing
/// a second role database before multi-user resource workspaces exist.
#[derive(Debug, Default, Clone, Copy)]
pub struct OwnerResourceReviewAuthorizer;

impl ResourceReviewAuthorizationPort for OwnerResourceReviewAuthorizer {
    fn is_authorized(&self, context: ResourceReviewAuthorizationContext<'_>) -> bool {
        !invalid_id(context.owner_id)
            && !invalid_id(context.actor_id)
            && context.owner_id == context.actor_id
    }
}

pub fn authorize_resource_review_mutation(
    authorizer: &impl ResourceReviewAuthorizationPort,
    context: ResourceReviewAuthorizationContext<'_>,
) -> Result<(), ResourceReviewError> {
    if authorizer.is_authorized(context) {
        Ok(())
    } else {
        Err(error(ResourceReviewErrorKind::PermissionDenied))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceReviewError {
    kind: ResourceReviewErrorKind,
}

impl ResourceReviewError {
    #[must_use]
    pub const fn kind(&self) -> ResourceReviewErrorKind {
        self.kind
    }
}

impl fmt::Display for ResourceReviewError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "resource review error: {:?}", self.kind)
    }
}

impl std::error::Error for ResourceReviewError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewResourceReviewUnit {
    pub owner_id: String,
    pub resource_id: u64,
    pub item_id: Option<String>,
    pub stage: ResourceReviewStage,
    pub payload_kind: ResourceReviewPayloadKind,
    pub payload_ref: String,
    pub generation: u64,
    pub classification_id: Option<String>,
    pub pipeline_id: Option<String>,
    pub source_fence_sha256: String,
    pub candidate_sha256: String,
    pub pending_revision: u64,
    pub actor_id: String,
    pub created_at_unix_ms: u64,
}

impl NewResourceReviewUnit {
    fn validate(&self) -> Result<(), ResourceReviewError> {
        if invalid_id(&self.owner_id)
            || self.resource_id == 0
            || self.item_id.as_deref().is_some_and(invalid_id)
            || self.payload_kind.stage() != self.stage
            || invalid_id(&self.payload_ref)
            || self.generation == 0
            || self.classification_id.as_deref().is_some_and(invalid_id)
            || self.pipeline_id.as_deref().is_some_and(invalid_id)
            || match self.stage {
                ResourceReviewStage::Stage2 => {
                    self.item_id.is_none()
                        || self.classification_id.is_none()
                        || self.pipeline_id.is_none()
                }
                ResourceReviewStage::Stage3 => self.classification_id.is_some(),
            }
            || !valid_sha256(&self.source_fence_sha256)
            || !valid_sha256(&self.candidate_sha256)
            || self.pending_revision == 0
            || invalid_id(&self.actor_id)
            || self.created_at_unix_ms == 0
        {
            return Err(error(ResourceReviewErrorKind::InvalidInput));
        }
        Ok(())
    }
}

pub(crate) fn enqueue_resource_review_in_transaction(
    transaction: &mut Transaction<'_>,
    unit: &NewResourceReviewUnit,
) -> Result<ResourceReviewHeader, ResourceReviewError> {
    unit.validate()?;
    let inserted = transaction
        .query_opt(
            &format!(
                "INSERT INTO yichen_resource.resource_review_units(
                    owner_id, resource_id, item_id, stage_id, payload_kind, payload_ref,
                    generation, classification_id, pipeline_id, source_fence_sha256,
                    candidate_sha256, state, revision, pending_revision, draft_revision,
                    decision_revision, publication_revision, anomaly_flags,
                    created_at_unix_ms, updated_at_unix_ms
                 ) VALUES (
                    $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11,
                    'pending', 1, $12, 0, 0, 0, ARRAY[]::text[], $13, $13
                 )
                 ON CONFLICT (owner_id, stage_id, payload_kind, payload_ref) DO NOTHING
                 RETURNING {REVIEW_HEADER_COLUMNS}"
            ),
            &[
                &unit.owner_id,
                &to_i64(unit.resource_id)?,
                &unit.item_id,
                &review_stage(unit.stage),
                &review_payload_kind(unit.payload_kind),
                &unit.payload_ref,
                &to_i64(unit.generation)?,
                &unit.classification_id,
                &unit.pipeline_id,
                &unit.source_fence_sha256,
                &unit.candidate_sha256,
                &to_i64(unit.pending_revision)?,
                &to_i64(unit.created_at_unix_ms)?,
            ],
        )
        .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
    let was_inserted = inserted.is_some();
    let row = match inserted {
        Some(row) => row,
        None => transaction
            .query_one(
                &format!(
                    "SELECT {REVIEW_HEADER_COLUMNS},
                            EXISTS (
                                SELECT 1
                                FROM yichen_resource.resource_review_publications publication
                                WHERE publication.owner_id = resource_review_units.owner_id
                                  AND publication.review_id = resource_review_units.review_id
                            ) AS has_publication
                     FROM yichen_resource.resource_review_units
                     WHERE owner_id = $1 AND stage_id = $2
                       AND payload_kind = $3 AND payload_ref = $4 FOR UPDATE"
                ),
                &[
                    &unit.owner_id,
                    &review_stage(unit.stage),
                    &review_payload_kind(unit.payload_kind),
                    &unit.payload_ref,
                ],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?,
    };
    let header = parse_header_row(&row)?;
    if !new_unit_matches_header(unit, &header) {
        return Err(error(ResourceReviewErrorKind::RevisionConflict));
    }
    if was_inserted {
        insert_event(
            transaction,
            &header,
            "enqueued",
            &unit.actor_id,
            None,
            Some(ResourceReviewState::Pending),
            Some(&unit.candidate_sha256),
            &json!({}),
            unit.created_at_unix_ms,
        )?;
    }
    Ok(header)
}

impl PostgresResourceIdentityStore {
    pub fn load_resource_review_header(
        &self,
        owner_id: &str,
        review_id: &str,
    ) -> Result<Option<ResourceReviewHeader>, ResourceReviewError> {
        validate_owner_review(owner_id, review_id)?;
        let review_id = parse_u64_id(review_id)?;
        let mut client = self
            .client()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let row = client
            .query_opt(
                &format!(
                    "SELECT {REVIEW_HEADER_COLUMNS}
                      FROM yichen_resource.resource_review_units
                      WHERE owner_id = $1 AND review_id = $2
                        AND stage_id <> 'stage3'"
                ),
                &[&owner_id, &to_i64(review_id)?],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        row.as_ref().map(parse_header_row).transpose()
    }

    pub fn list_resource_reviews(
        &self,
        owner_id: &str,
        filter: &ResourceReviewListFilter,
    ) -> Result<ResourceReviewPage, ResourceReviewError> {
        if invalid_id(owner_id) {
            return Err(error(ResourceReviewErrorKind::InvalidInput));
        }
        filter
            .validate()
            .map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
        let stages = filter
            .stages
            .iter()
            .map(|stage| review_stage(*stage).to_owned())
            .collect::<Vec<_>>();
        let states = filter
            .states
            .iter()
            .map(|state| review_state(*state).to_owned())
            .collect::<Vec<_>>();
        let resource_id = filter.resource_id.map(to_i64).transpose()?;
        let cursor_time = filter
            .before
            .as_ref()
            .map(|cursor| to_i64(cursor.updated_at_unix_ms))
            .transpose()?;
        let cursor_id = filter
            .before
            .as_ref()
            .map(|cursor| parse_u64_id(&cursor.review_id).and_then(to_i64))
            .transpose()?;
        let limit = i64::from(filter.page_size) + 1;
        let mut client = self
            .client()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let mut rows = transaction
            .query(
                &format!(
                    "SELECT {REVIEW_HEADER_COLUMNS},
                            EXISTS (
                                SELECT 1
                                FROM yichen_resource.resource_review_publications publication
                                WHERE publication.owner_id = resource_review_units.owner_id
                                  AND publication.review_id = resource_review_units.review_id
                            ) AS has_publication
                     FROM yichen_resource.resource_review_units
                      WHERE owner_id = $1
                       AND stage_id <> 'stage3'
                       AND (cardinality($2::text[]) = 0 OR stage_id = ANY($2))
                       AND (cardinality($3::text[]) = 0 OR state = ANY($3))
                       AND ($4::bigint IS NULL OR resource_id = $4)
                       AND ($5::text IS NULL OR item_id = $5)
                       AND ($6::text IS NULL OR classification_id = $6)
                       AND ($7::text IS NULL OR pipeline_id = $7)
                       AND ($8::text IS NULL OR claimed_by = $8)
                       AND ($9::boolean IS NULL OR (cardinality(anomaly_flags) > 0) = $9)
                       AND ($10::bigint IS NULL OR
                            (updated_at_unix_ms, review_id) < ($10, $11))
                     ORDER BY updated_at_unix_ms DESC, review_id DESC
                     LIMIT $12"
                ),
                &[
                    &owner_id,
                    &stages,
                    &states,
                    &resource_id,
                    &filter.item_id,
                    &filter.classification_id,
                    &filter.pipeline_id,
                    &filter.claimed_by,
                    &filter.has_anomaly,
                    &cursor_time,
                    &cursor_id,
                    &limit,
                ],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let has_more = rows.len() > usize::from(filter.page_size);
        rows.truncate(usize::from(filter.page_size));
        let next_cursor = if has_more {
            let last = rows
                .last()
                .ok_or_else(|| error(ResourceReviewErrorKind::StorageIntegrity))?;
            Some(ResourceReviewCursor {
                updated_at_unix_ms: from_i64(last.get::<_, i64>(22))?,
                review_id: from_i64(last.get::<_, i64>(0))?.to_string(),
            })
        } else {
            None
        };
        let parsed_headers = rows
            .iter()
            .filter_map(|row| parse_header_row(row).ok())
            .collect::<Vec<_>>();
        let payload_statuses = load_resource_review_list_payload_statuses(
            &mut transaction,
            owner_id,
            &parsed_headers,
        )?;
        let mut entries = Vec::with_capacity(rows.len());
        let mut invalid_entries = Vec::new();
        for row in &rows {
            let fingerprint = review_header_row_fingerprint(row)?;
            let has_publication = row.get::<_, bool>(23);
            match parse_header_row(row) {
                Ok(header) => {
                    let payload_status = payload_statuses
                        .get(&header.review_id)
                        .copied()
                        .unwrap_or(ResourceReviewListPayloadStatus::Missing);
                    let projection = project_resource_review_list_header(header, payload_status);
                    if let Some(diagnostic_code) = projection.diagnostic_code {
                        invalid_entries.push(invalid_review_header(
                            &projection.entry,
                            &fingerprint,
                            diagnostic_code,
                            has_publication,
                        )?);
                    }
                    entries.push(projection.entry);
                }
                Err(error) if error.kind() == ResourceReviewErrorKind::StorageIntegrity => {
                    invalid_entries.push(invalid_review_header_row(
                        row,
                        &fingerprint,
                        has_publication,
                    )?);
                }
                Err(error) => return Err(error),
            }
        }
        transaction
            .commit()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        Ok(ResourceReviewPage {
            entries,
            invalid_entries,
            next_cursor,
        })
    }

    pub fn plan_resource_review_batch(
        &self,
        owner_id: &str,
        actor_id: &str,
        authorizer: &impl ResourceReviewAuthorizationPort,
        request: &ResourceReviewBatchPlanRequest,
        now_unix_ms: u64,
    ) -> Result<ResourceReviewBatchPlan, ResourceReviewError> {
        if invalid_id(owner_id) || invalid_id(actor_id) || now_unix_ms == 0 {
            return Err(error(ResourceReviewErrorKind::InvalidInput));
        }
        request
            .validate()
            .map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
        authorize_resource_review_mutation(
            authorizer,
            ResourceReviewAuthorizationContext {
                owner_id,
                actor_id,
                capability: ResourceReviewMutationCapability::BatchPlan,
            },
        )?;
        let review_ids = request
            .review_ids
            .iter()
            .map(|review_id| parse_u64_id(review_id).and_then(to_i64))
            .collect::<Result<Vec<_>, _>>()?;
        let mut client = self
            .client()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let rows = client
            .query(
                &format!(
                    "SELECT {REVIEW_HEADER_COLUMNS}
                      FROM yichen_resource.resource_review_units
                      WHERE owner_id = $1 AND review_id = ANY($2::bigint[])
                        AND stage_id <> 'stage3'"
                ),
                &[&owner_id, &review_ids],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let mut headers = HashMap::with_capacity(rows.len());
        for row in &rows {
            if let Ok(header) = parse_header_row(row) {
                headers.insert(header.review_id.clone(), header);
            }
        }
        let mut items = Vec::with_capacity(request.review_ids.len());
        for review_id in &request.review_ids {
            let Some(header) = headers.remove(review_id) else {
                items.push(ResourceReviewBatchPlanItem {
                    review_id: review_id.clone(),
                    disposition: ResourceReviewBatchPlanDisposition::NotFound,
                    fence: None,
                    code: Some("resource.review.not_found".to_owned()),
                });
                continue;
            };
            let action_is_ready = match request.action {
                ResourceReviewBatchAction::Claim { .. } => {
                    header.state == ResourceReviewState::Pending
                        && header.updated_at_unix_ms <= now_unix_ms
                        && !(header
                            .claim_expires_at_unix_ms
                            .is_some_and(|expiry| expiry > now_unix_ms)
                            && header.claimed_by.as_deref() != Some(actor_id))
                }
                ResourceReviewBatchAction::Release => {
                    header.state == ResourceReviewState::Pending
                        && header.updated_at_unix_ms <= now_unix_ms
                        && header.claimed_by.as_deref() == Some(actor_id)
                }
            };
            if !action_is_ready {
                items.push(ResourceReviewBatchPlanItem {
                    review_id: review_id.clone(),
                    disposition: ResourceReviewBatchPlanDisposition::StateConflict,
                    fence: None,
                    code: Some("resource.review.batch_target_not_actionable".to_owned()),
                });
                continue;
            }
            items.push(ResourceReviewBatchPlanItem {
                review_id: review_id.clone(),
                disposition: ResourceReviewBatchPlanDisposition::Ready,
                fence: Some(resource_review_batch_target_fence(&header)),
                code: None,
            });
        }
        let mut plan = ResourceReviewBatchPlan {
            plan_sha256: "0".repeat(64),
            owner_id: owner_id.to_owned(),
            query_sha256: request.query_sha256.clone(),
            action: request.action,
            items,
            created_at_unix_ms: now_unix_ms,
        };
        plan.plan_sha256 = resource_review_batch_plan_sha256(&plan)?;
        plan.validate()
            .map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))?;
        Ok(plan)
    }

    pub fn execute_resource_review_batch(
        &self,
        owner_id: &str,
        actor_id: &str,
        authorizer: &impl ResourceReviewAuthorizationPort,
        request: &ResourceReviewBatchExecuteRequest,
        now_unix_ms: u64,
    ) -> Result<ResourceReviewBatchExecutionResult, ResourceReviewError> {
        if invalid_id(owner_id) || invalid_id(actor_id) || now_unix_ms == 0 {
            return Err(error(ResourceReviewErrorKind::InvalidInput));
        }
        request
            .validate()
            .map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
        if request.plan.owner_id != owner_id
            || resource_review_batch_plan_sha256(&request.plan)? != request.plan.plan_sha256
        {
            return Err(error(ResourceReviewErrorKind::RevisionConflict));
        }
        authorize_resource_review_mutation(
            authorizer,
            ResourceReviewAuthorizationContext {
                owner_id,
                actor_id,
                capability: ResourceReviewMutationCapability::BatchExecute,
            },
        )?;
        let claim_expires_at_unix_ms = match request.plan.action {
            ResourceReviewBatchAction::Claim { lease_duration_ms } => Some(
                now_unix_ms
                    .checked_add(lease_duration_ms)
                    .ok_or_else(|| error(ResourceReviewErrorKind::InvalidInput))?,
            ),
            ResourceReviewBatchAction::Release => None,
        };
        let mut items = Vec::with_capacity(request.plan.items.len());
        for planned in &request.plan.items {
            let Some(fence) = planned.fence.as_ref() else {
                items.push(ResourceReviewBatchExecutionItem {
                    review_id: planned.review_id.clone(),
                    status: ResourceReviewBatchExecutionStatus::Skipped,
                    header: None,
                    code: planned.code.clone(),
                });
                continue;
            };
            let current = match self.load_resource_review_header(owner_id, &planned.review_id) {
                Ok(Some(header)) => header,
                Ok(None) => {
                    items.push(ResourceReviewBatchExecutionItem {
                        review_id: planned.review_id.clone(),
                        status: ResourceReviewBatchExecutionStatus::Conflict,
                        header: None,
                        code: Some("resource.review.not_found".to_owned()),
                    });
                    continue;
                }
                Err(error) => {
                    items.push(resource_review_batch_error_item(&planned.review_id, error));
                    continue;
                }
            };
            if resource_review_batch_target_fence(&current) != *fence {
                items.push(ResourceReviewBatchExecutionItem {
                    review_id: planned.review_id.clone(),
                    status: ResourceReviewBatchExecutionStatus::Conflict,
                    header: Some(current),
                    code: Some("resource.review.batch_target_stale".to_owned()),
                });
                continue;
            }
            let outcome = match request.plan.action {
                ResourceReviewBatchAction::Claim { .. } => self.claim_resource_review(
                    owner_id,
                    &ResourceReviewClaimCommand {
                        review_id: planned.review_id.clone(),
                        expected_revision: fence.review_revision,
                        actor_id: actor_id.to_owned(),
                        claim_expires_at_unix_ms: claim_expires_at_unix_ms
                            .ok_or_else(|| error(ResourceReviewErrorKind::StorageIntegrity))?,
                        claimed_at_unix_ms: now_unix_ms,
                    },
                ),
                ResourceReviewBatchAction::Release => self.release_resource_review_claim(
                    owner_id,
                    &ResourceReviewReleaseCommand {
                        review_id: planned.review_id.clone(),
                        expected_revision: fence.review_revision,
                        actor_id: actor_id.to_owned(),
                        released_at_unix_ms: now_unix_ms,
                    },
                ),
            };
            match outcome {
                Ok(header) => items.push(ResourceReviewBatchExecutionItem {
                    review_id: planned.review_id.clone(),
                    status: ResourceReviewBatchExecutionStatus::Succeeded,
                    header: Some(header),
                    code: None,
                }),
                Err(error) => {
                    items.push(resource_review_batch_error_item(&planned.review_id, error));
                }
            }
        }
        Ok(ResourceReviewBatchExecutionResult {
            plan_sha256: request.plan.plan_sha256.clone(),
            items,
        })
    }

    /// Explicitly removes one degraded unified review from the active queue.
    /// The CAS binds owner, raw-row fingerprint and revision. Only a bounded,
    /// payload-free diagnostic event survives the transaction.
    pub fn quarantine_invalid_resource_review(
        &self,
        owner_id: &str,
        actor_id: &str,
        request: &ResourceReviewQuarantineRequest,
        now_unix_ms: u64,
    ) -> Result<ResourceReviewQuarantineResult, ResourceReviewError> {
        if invalid_id(owner_id)
            || invalid_id(actor_id)
            || request.source != ResourceReviewInvalidSource::Unified
            || now_unix_ms == 0
        {
            return Err(error(ResourceReviewErrorKind::InvalidInput));
        }
        request
            .validate()
            .map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
        let mut client = self
            .client()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let review_id = unified_review_id_from_invalid_id(&request.invalid_id)?;
        let row = transaction
            .query_opt(
                &format!(
                    "SELECT {REVIEW_HEADER_COLUMNS}
                     FROM yichen_resource.resource_review_units
                      WHERE owner_id = $1 AND review_id = $2
                        AND stage_id <> 'stage3'
                        AND state IN ('pending', 'publishing', 'stale', 'integrity_blocked')
                     FOR UPDATE"
                ),
                &[&owner_id, &to_i64(review_id)?],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?
            .ok_or_else(|| error(ResourceReviewErrorKind::RevisionConflict))?;
        let fingerprint = review_header_row_fingerprint(&row)?;
        if fingerprint != request.record_fingerprint_sha256 {
            return Err(error(ResourceReviewErrorKind::RevisionConflict));
        }
        let review_id = from_i64(row.get::<_, i64>(0))?;
        let review_id_label = review_id.to_string();
        let resource_id = from_i64(row.get::<_, i64>(2))?;
        let revision = from_i64(row.get::<_, i64>(13))?;
        if revision != request.expected_revision
            || request.record_label.as_deref() != Some(review_id_label.as_str())
            || request.invalid_id != unified_invalid_review_id(review_id, &fingerprint)?
        {
            return Err(error(ResourceReviewErrorKind::RevisionConflict));
        }
        let stage_id: String = row.get(4);
        let payload_ref: String = row.get(6);
        let item_id: Option<String> = row.get(3);
        let generation = row.get::<_, i64>(7);
        let candidate_sha256: String = row.get(11);
        let pending_revision = from_i64(row.get::<_, i64>(14))?;
        let state: String = row.get(12);
        if state == "publishing"
            || transaction
                .query_opt(
                    "SELECT 1
                     FROM yichen_resource.resource_review_publications
                     WHERE owner_id = $1 AND review_id = $2
                     LIMIT 1",
                    &[&owner_id, &to_i64(review_id)?],
                )
                .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?
                .is_some()
        {
            return Err(error(ResourceReviewErrorKind::StateConflict));
        }
        let payload_ref_sha256 = format!("{:x}", Sha256::digest(payload_ref.as_bytes()));
        let diagnostic_code = if parse_header_row(&row).is_err() {
            "resource.review.record_schema_invalid"
        } else {
            "resource.review.stage_payload_invalid"
        };
        let event_row = transaction
            .query_one(
                "INSERT INTO yichen_resource.resource_review_quarantine_events(
                    owner_id, source_kind, record_id, entry_id, resource_id,
                    record_revision, record_fingerprint_sha256, diagnostic_code,
                    actor_id, diagnostic_context, quarantined_at_unix_ms
                 ) VALUES ($1, 'unified', $2, NULL, $3, $4, $5, $6, $7,
                           jsonb_build_object(
                               'disposition', 'operator_quarantined',
                               'stage_id', $8,
                               'payload_ref_sha256', $9::text
                           ), $10)
                 RETURNING quarantine_id",
                &[
                    &owner_id,
                    &review_id.to_string(),
                    &to_i64(resource_id)?,
                    &to_i64(revision)?,
                    &fingerprint,
                    &diagnostic_code,
                    &actor_id,
                    &stage_id,
                    &payload_ref_sha256,
                    &to_i64(now_unix_ms)?,
                ],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let quarantine_id = event_row.get::<_, i64>("quarantine_id");
        for table in [
            "resource_review_events",
            "resource_review_drafts",
            "resource_review_publications",
        ] {
            transaction
                .execute(
                    &format!(
                        "DELETE FROM yichen_resource.{table}
                         WHERE owner_id = $1 AND review_id = $2"
                    ),
                    &[&owner_id, &to_i64(review_id)?],
                )
                .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        }
        let removed = transaction
            .execute(
                "DELETE FROM yichen_resource.resource_review_units
                 WHERE owner_id = $1 AND review_id = $2 AND revision = $3",
                &[&owner_id, &to_i64(review_id)?, &to_i64(revision)?],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        if removed != 1 {
            return Err(error(ResourceReviewErrorKind::RevisionConflict));
        }
        match stage_id.as_str() {
            "stage2" => {
                let session_id = payload_ref
                    .parse::<i64>()
                    .ok()
                    .filter(|session_id| *session_id > 0)
                    .ok_or_else(|| error(ResourceReviewErrorKind::RevisionConflict))?;
                let typed = transaction
                    .query_opt(
                        "SELECT s.owner_id, s.resource_id, s.item_id,
                                s.source_record_id, s.source_publication_revision,
                                s.source_data_revision, s.source_index_revision,
                                s.source_stage_id, s.source_schema_manifest_sha256,
                                s.classification_id, s.pipeline_id,
                                s.output_schema_manifest_sha256, s.generation,
                                s.state AS session_state, s.stage1_fact_context,
                                r.state AS review_state, r.pending_payload
                         FROM yichen_resource.resource_stage2_sessions s
                         JOIN yichen_resource.resource_stage2_reviews r
                           ON r.owner_id = s.owner_id AND r.session_id = s.session_id
                         WHERE s.owner_id = $1 AND s.session_id = $2
                         FOR UPDATE OF s, r",
                        &[&owner_id, &session_id],
                    )
                    .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?
                    .ok_or_else(|| error(ResourceReviewErrorKind::RevisionConflict))?;
                let pending: yichen_contracts::ResourceStage2InformationReviewPending =
                    serde_json::from_value(typed.get("pending_payload"))
                        .map_err(|_| error(ResourceReviewErrorKind::RevisionConflict))?;
                pending
                    .validate()
                    .map_err(|_| error(ResourceReviewErrorKind::RevisionConflict))?;
                let fact_context: yichen_contracts::ResourceStage2Stage1FactContext =
                    serde_json::from_value(
                        typed
                            .get::<_, Option<Value>>("stage1_fact_context")
                            .ok_or_else(|| error(ResourceReviewErrorKind::RevisionConflict))?,
                    )
                    .map_err(|_| error(ResourceReviewErrorKind::RevisionConflict))?;
                let source_fence_sha256 = resource_review_payload_sha256(&json!({
                    "source": &pending.source,
                    "source_schema_manifest_sha256": typed.get::<_, String>("source_schema_manifest_sha256"),
                    "stage1_fact_context_sha256": &fact_context.context_sha256,
                }))?;
                let session_state = typed.get::<_, String>("session_state");
                let review_state = typed.get::<_, String>("review_state");
                if !matches!(
                    session_state.as_str(),
                    "ready_for_review" | "frozen" | "failed"
                ) || !matches!(review_state.as_str(), "pending" | "stale")
                    || typed.get::<_, String>("owner_id") != owner_id
                    || from_i64(typed.get::<_, i64>("resource_id"))? != resource_id
                    || Some(typed.get::<_, String>("item_id")) != item_id
                    || from_i64(typed.get::<_, i64>("generation"))? != from_i64(generation)?
                    || pending.session_id != payload_ref
                    || pending.source.record_id != typed.get::<_, String>("source_record_id")
                    || pending.source.publication_revision
                        != from_i64(typed.get::<_, i64>("source_publication_revision"))?
                    || pending.source.data_revision
                        != from_i64(typed.get::<_, i64>("source_data_revision"))?
                    || pending.source.index_revision
                        != from_i64(typed.get::<_, i64>("source_index_revision"))?
                    || pending.source.stage_id != typed.get::<_, String>("source_stage_id")
                    || pending.source.schema_manifest_sha256
                        != typed.get::<_, String>("source_schema_manifest_sha256")
                    || pending.classification_id != typed.get::<_, String>("classification_id")
                    || pending.output_manifest_sha256
                        != typed.get::<_, String>("output_schema_manifest_sha256")
                    || pending.pending_revision != pending_revision
                    || Some(typed.get::<_, String>("classification_id"))
                        != row.get::<_, Option<String>>(8)
                    || Some(typed.get::<_, String>("pipeline_id"))
                        != row.get::<_, Option<String>>(9)
                    || source_fence_sha256 != row.get::<_, String>(10)
                    || resource_review_payload_sha256(&pending)? != candidate_sha256
                {
                    return Err(error(ResourceReviewErrorKind::RevisionConflict));
                }
                let review_removed = transaction
                    .execute(
                        "DELETE FROM yichen_resource.resource_stage2_reviews
                         WHERE owner_id = $1 AND session_id = $2
                           AND state IN ('pending', 'stale')",
                        &[&owner_id, &session_id],
                    )
                    .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
                let session_removed = transaction
                    .execute(
                        "DELETE FROM yichen_resource.resource_stage2_sessions
                         WHERE owner_id = $1 AND session_id = $2
                           AND state IN ('ready_for_review', 'frozen', 'failed')",
                        &[&owner_id, &session_id],
                    )
                    .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
                if review_removed != 1 || session_removed != 1 {
                    return Err(error(ResourceReviewErrorKind::RevisionConflict));
                }
            }
            "stage3" => {
                let start_command = transaction
                    .query_opt(
                        "SELECT receipt.command_key
                         FROM yichen_resource.resource_stage3_reviews review
                         JOIN yichen_resource.resource_stage3_candidates candidate
                           ON candidate.candidate_id = review.candidate_id
                         JOIN yichen_resource.resource_stage3_start_command_receipts receipt
                           ON receipt.owner_id = review.owner_id
                          AND receipt.session_id = candidate.session_id
                         WHERE review.owner_id = $1 AND review.pending_id = $2",
                        &[&owner_id, &payload_ref],
                    )
                    .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?
                    .map(|row| row.get::<_, String>("command_key"));
                if let Some(command_key) = start_command.as_deref() {
                    lock_stage3_start_command(&mut transaction, owner_id, command_key)
                        .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
                }
                let typed = transaction
                    .query_opt(
                        "SELECT r.pending_payload, r.state AS review_state,
                                c.candidate_id, c.session_id, c.generation AS candidate_generation,
                                c.manifest_sha256, s.owner_id, s.resource_id, s.generation,
                                s.source_fence_sha256, s.state AS session_state,
                                s.session_payload,
                                EXISTS (
                                    SELECT 1
                                    FROM yichen_resource.resource_stage3_test_corpora corpus
                                    WHERE corpus.candidate_id = c.candidate_id
                                ) AS is_published
                         FROM yichen_resource.resource_stage3_reviews r
                         JOIN yichen_resource.resource_stage3_candidates c
                           ON c.candidate_id = r.candidate_id
                         JOIN yichen_resource.resource_stage3_sessions s
                           ON s.session_id = c.session_id
                         WHERE r.owner_id = $1 AND r.pending_id = $2
                         FOR UPDATE OF r, c, s",
                        &[&owner_id, &payload_ref],
                    )
                    .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?
                    .ok_or_else(|| error(ResourceReviewErrorKind::RevisionConflict))?;
                let pending: yichen_contracts::ResourceStage3CorpusReviewPending =
                    serde_json::from_value(typed.get("pending_payload"))
                        .map_err(|_| error(ResourceReviewErrorKind::RevisionConflict))?;
                pending
                    .validate()
                    .map_err(|_| error(ResourceReviewErrorKind::RevisionConflict))?;
                let session_state = typed.get::<_, String>("session_state");
                let review_state = typed.get::<_, String>("review_state");
                if typed.get::<_, bool>("is_published")
                    || !matches!(
                        session_state.as_str(),
                        "ready_for_review" | "failed" | "stale"
                    )
                    || !matches!(review_state.as_str(), "pending" | "stale")
                    || pending.pending_id != payload_ref
                    || pending.candidate_id != typed.get::<_, String>("candidate_id")
                    || pending.candidate_manifest_sha256
                        != typed.get::<_, String>("manifest_sha256")
                    || pending.owner_id != typed.get::<_, String>("owner_id")
                    || pending.resource_id != from_i64(typed.get::<_, i64>("resource_id"))?
                    || pending.generation != from_i64(typed.get::<_, i64>("generation"))?
                    || pending.generation != from_i64(typed.get::<_, i64>("candidate_generation"))?
                    || pending.resource_id != resource_id
                    || pending.generation != from_i64(generation)?
                    || pending.source_fence_sha256 != typed.get::<_, String>("source_fence_sha256")
                    || pending.source_fence_sha256 != row.get::<_, String>(10)
                    || pending.candidate_manifest_sha256 != candidate_sha256
                {
                    return Err(error(ResourceReviewErrorKind::RevisionConflict));
                }
                let session_id = typed.get::<_, String>("session_id");
                lock_stage3_artifact_cleanup_session(&mut transaction, owner_id, &session_id)
                    .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
                if let Some(command_key) = start_command.as_ref() {
                    let receipt_expires_at = now_unix_ms
                        .checked_add(RESOURCE_STAGE3_START_RECEIPT_TTL_MS)
                        .ok_or_else(|| error(ResourceReviewErrorKind::InvalidInput))?;
                    let receipt_retired = transaction
                        .execute(
                            RETIRE_STAGE3_START_RECEIPT_SQL,
                            &[
                                &typed.get::<_, Value>("session_payload"),
                                &to_i64(receipt_expires_at)?,
                                &to_i64(now_unix_ms)?,
                                &owner_id,
                                command_key,
                                &session_id,
                            ],
                        )
                        .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
                    if receipt_retired != 1 {
                        return Err(error(ResourceReviewErrorKind::RevisionConflict));
                    }
                }
                let cleanup_enqueued = transaction
                    .execute(
                        ENQUEUE_STAGE3_ARTIFACT_CLEANUP_SQL,
                        &[
                            &owner_id,
                            &session_id,
                            &to_i64(resource_id)?,
                            &to_i64(pending.generation)?,
                            &pending.source_fence_sha256,
                            &quarantine_id,
                            &to_i64(now_unix_ms)?,
                        ],
                    )
                    .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
                if cleanup_enqueued != 1 {
                    return Err(error(ResourceReviewErrorKind::StorageIntegrity));
                }
                let review_removed = transaction
                    .execute(
                        "DELETE FROM yichen_resource.resource_stage3_reviews
                         WHERE owner_id = $1 AND pending_id = $2
                           AND state IN ('pending', 'stale')",
                        &[&owner_id, &payload_ref],
                    )
                    .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
                let session_removed = transaction
                    .execute(
                        "DELETE FROM yichen_resource.resource_stage3_sessions
                         WHERE owner_id = $1 AND session_id = $2
                           AND state IN ('ready_for_review', 'failed', 'stale')",
                        &[&owner_id, &session_id],
                    )
                    .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
                if review_removed != 1 || session_removed != 1 {
                    return Err(error(ResourceReviewErrorKind::RevisionConflict));
                }
            }
            _ => return Err(error(ResourceReviewErrorKind::StorageIntegrity)),
        }
        let diagnostic_event_id = from_i64(quarantine_id)?.to_string();
        transaction
            .commit()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        Ok(ResourceReviewQuarantineResult {
            source: request.source,
            invalid_id: request.invalid_id.clone(),
            diagnostic_event_id,
            quarantined_at_unix_ms: now_unix_ms,
        })
    }

    /// Reads one immutable audit stream in chronological order. The cursor is
    /// fenced to the same owner and review so it cannot be reused to skip a
    /// different review's history.
    pub fn list_resource_review_events(
        &self,
        owner_id: &str,
        filter: &ResourceReviewEventListFilter,
    ) -> Result<ResourceReviewEventPage, ResourceReviewError> {
        if invalid_id(owner_id) {
            return Err(error(ResourceReviewErrorKind::InvalidInput));
        }
        filter
            .validate()
            .map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
        if self
            .load_resource_review_header(owner_id, &filter.review_id)?
            .is_none()
        {
            return Err(error(ResourceReviewErrorKind::NotFound));
        }
        let review_id = to_i64(parse_u64_id(&filter.review_id)?)?;
        let mut client = self
            .client()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let header = load_header_for_share(&mut transaction, owner_id, &filter.review_id)?;
        let (cursor_time, cursor_id) = match &filter.after {
            Some(cursor) => {
                let event_id = to_i64(parse_u64_id(&cursor.event_id)?)?;
                let exists = transaction
                    .query_opt(
                        "SELECT 1
                         FROM yichen_resource.resource_review_events
                         WHERE owner_id = $1 AND review_id = $2
                           AND event_id = $3 AND created_at_unix_ms = $4",
                        &[
                            &owner_id,
                            &review_id,
                            &event_id,
                            &to_i64(cursor.created_at_unix_ms)?,
                        ],
                    )
                    .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
                if exists.is_none() {
                    return Err(error(ResourceReviewErrorKind::InvalidInput));
                }
                (Some(to_i64(cursor.created_at_unix_ms)?), Some(event_id))
            }
            None => (None, None),
        };
        let limit = i64::from(filter.page_size) + 1;
        let rows = transaction
            .query(
                "SELECT e.event_id, e.owner_id, e.review_id, e.event_kind,
                        e.actor_id, e.from_state, e.to_state, e.review_revision,
                        e.draft_revision, e.decision_revision, e.publication_revision,
                        e.payload_sha256, e.event_payload, e.created_at_unix_ms,
                        d.draft_sha256, p.accepted_sha256, p.receipt_sha256
                 FROM yichen_resource.resource_review_events e
                 LEFT JOIN yichen_resource.resource_review_drafts d
                   ON d.owner_id = e.owner_id AND d.review_id = e.review_id
                 LEFT JOIN yichen_resource.resource_review_publications p
                   ON p.owner_id = e.owner_id AND p.review_id = e.review_id
                 WHERE e.owner_id = $1 AND e.review_id = $2
                   AND ($3::bigint IS NULL OR
                        (e.event_id, e.created_at_unix_ms) > ($4, $3))
                 ORDER BY e.event_id ASC, e.created_at_unix_ms ASC
                 LIMIT $5",
                &[&owner_id, &review_id, &cursor_time, &cursor_id, &limit],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let mut entries = rows
            .iter()
            .map(|row| parse_event_row(row, &header))
            .collect::<Result<Vec<_>, _>>()?;
        validate_event_page_order(&entries)?;
        let has_more = entries.len() > usize::from(filter.page_size);
        entries.truncate(usize::from(filter.page_size));
        let next_cursor = has_more.then(|| {
            let last = entries.last().expect("non-empty bounded event page");
            ResourceReviewEventCursor {
                created_at_unix_ms: last.created_at_unix_ms,
                event_id: last.event_id.clone(),
            }
        });
        transaction
            .commit()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        Ok(ResourceReviewEventPage {
            entries,
            next_cursor,
        })
    }

    pub fn load_resource_review_detail(
        &self,
        owner_id: &str,
        review_id: &str,
    ) -> Result<Option<ResourceReviewDetail>, ResourceReviewError> {
        let Some(header) = self.load_resource_review_header(owner_id, review_id)? else {
            return Ok(None);
        };
        let draft = self.load_common_review_draft(&header)?;
        let payload = match header.payload_kind {
            ResourceReviewPayloadKind::Stage2Information => {
                let session_id = parse_u64_id(&header.payload_ref)?;
                let review = self
                    .load_stage2_review(owner_id, session_id)
                    .map_err(|stage_error| match stage_error.kind() {
                        crate::stage2_review::Stage2ReviewErrorKind::StorageUnavailable => {
                            error(ResourceReviewErrorKind::StorageUnavailable)
                        }
                        _ => error(ResourceReviewErrorKind::StorageIntegrity),
                    })?
                    .ok_or_else(|| error(ResourceReviewErrorKind::StorageIntegrity))?;
                let session = self
                    .load_stage2_session(owner_id, session_id)
                    .map_err(|stage_error| match stage_error.kind() {
                        crate::stage2_storage::Stage2StorageErrorKind::StorageUnavailable => {
                            error(ResourceReviewErrorKind::StorageUnavailable)
                        }
                        _ => error(ResourceReviewErrorKind::StorageIntegrity),
                    })?
                    .ok_or_else(|| error(ResourceReviewErrorKind::StorageIntegrity))?;
                let source_fence_sha256 = stage2_common_review_source_fence(&session)?;
                if review.session_id != session_id
                    || review.owner_id != header.owner_id
                    || review.pending.session_id != header.payload_ref
                    || review.pending.pending_id.is_empty()
                    || review.pending.source != session.source
                    || review.pending.classification_id != session.classification_id
                    || review.pending.output_manifest_sha256
                        != session.output_schema_manifest_sha256
                    || review.pending.pending_revision != header.pending_revision
                    || session.owner_id != header.owner_id
                    || session.resource_id != header.resource_id
                    || Some(session.item_id.as_str()) != header.item_id.as_deref()
                    || session.generation != header.generation
                    || Some(session.classification_id.as_str())
                        != header.classification_id.as_deref()
                    || Some(session.pipeline_id.as_str()) != header.pipeline_id.as_deref()
                    || source_fence_sha256 != header.source_fence_sha256
                    || resource_review_payload_sha256(&review.pending)? != header.candidate_sha256
                {
                    return Err(error(ResourceReviewErrorKind::StorageIntegrity));
                }
                let common_draft = match draft {
                    Some(ResourceReviewDraftPayload::Stage2Information(value)) => Some(value),
                    None => review.draft,
                    Some(_) => return Err(error(ResourceReviewErrorKind::StorageIntegrity)),
                };
                ResourceReviewDetailPayload::Stage2Information {
                    pending: review.pending,
                    draft: common_draft,
                }
            }
            ResourceReviewPayloadKind::Stage3Corpus => {
                let review = self
                    .load_stage3_review_candidate(owner_id, &header.payload_ref)
                    .map_err(|stage_error| match stage_error.kind() {
                        crate::stage3_storage::Stage3StorageErrorKind::StorageUnavailable => {
                            error(ResourceReviewErrorKind::StorageUnavailable)
                        }
                        _ => error(ResourceReviewErrorKind::StorageIntegrity),
                    })?;
                if review.pending.pending_id != header.payload_ref
                    || review.pending.owner_id != header.owner_id
                    || review.pending.resource_id != header.resource_id
                    || review.pending.generation != header.generation
                    || review.pending.source_fence_sha256 != header.source_fence_sha256
                    || review.pending.candidate_manifest_sha256 != header.candidate_sha256
                    || review.candidate.manifest_sha256 != header.candidate_sha256
                {
                    return Err(error(ResourceReviewErrorKind::StorageIntegrity));
                }
                let common_draft = match draft {
                    Some(ResourceReviewDraftPayload::Stage3Corpus(value)) => Some(value),
                    None => None,
                    Some(_) => return Err(error(ResourceReviewErrorKind::StorageIntegrity)),
                };
                ResourceReviewDetailPayload::Stage3Corpus {
                    pending: review.pending,
                    candidate: review.candidate,
                    draft: common_draft,
                }
            }
        };
        Ok(Some(ResourceReviewDetail { header, payload }))
    }

    pub fn claim_resource_review(
        &self,
        owner_id: &str,
        command: &ResourceReviewClaimCommand,
    ) -> Result<ResourceReviewHeader, ResourceReviewError> {
        if self
            .load_resource_review_header(owner_id, &command.review_id)?
            .is_none()
        {
            return Err(error(ResourceReviewErrorKind::NotFound));
        }
        let mut client = self
            .client()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let updated = claim_resource_review_in_transaction(&mut transaction, owner_id, command)?;
        transaction
            .commit()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        Ok(updated)
    }

    pub fn release_resource_review_claim(
        &self,
        owner_id: &str,
        command: &ResourceReviewReleaseCommand,
    ) -> Result<ResourceReviewHeader, ResourceReviewError> {
        if invalid_id(owner_id) {
            return Err(error(ResourceReviewErrorKind::InvalidInput));
        }
        command
            .validate()
            .map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
        if self
            .load_resource_review_header(owner_id, &command.review_id)?
            .is_none()
        {
            return Err(error(ResourceReviewErrorKind::NotFound));
        }
        let mut client = self
            .client()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let current = load_header_for_update(&mut transaction, owner_id, &command.review_id)?;
        if current.revision != command.expected_revision
            || current.claimed_by.as_deref() != Some(command.actor_id.as_str())
            || current.state != ResourceReviewState::Pending
            || command.released_at_unix_ms < current.updated_at_unix_ms
        {
            return Err(error(ResourceReviewErrorKind::RevisionConflict));
        }
        let next_revision = command
            .expected_revision
            .checked_add(1)
            .ok_or_else(|| error(ResourceReviewErrorKind::InvalidInput))?;
        update_claim(
            &mut transaction,
            owner_id,
            &command.review_id,
            command.expected_revision,
            None,
            None,
            next_revision,
            command.released_at_unix_ms,
        )?;
        let updated = load_header_for_update(&mut transaction, owner_id, &command.review_id)?;
        insert_event(
            &mut transaction,
            &updated,
            "claim_released",
            &command.actor_id,
            Some(current.state),
            Some(updated.state),
            None,
            &json!({}),
            command.released_at_unix_ms,
        )?;
        transaction
            .commit()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        Ok(updated)
    }

    pub fn save_resource_review_draft(
        &self,
        owner_id: &str,
        draft: &ResourceReviewDraftEnvelope,
    ) -> Result<ResourceReviewHeader, ResourceReviewError> {
        if invalid_id(owner_id) {
            return Err(error(ResourceReviewErrorKind::InvalidInput));
        }
        draft
            .validate()
            .map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
        if self
            .load_resource_review_header(owner_id, &draft.review_id)?
            .is_none()
        {
            return Err(error(ResourceReviewErrorKind::NotFound));
        }
        let mut client = self
            .client()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let mut transaction = client
            .transaction()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let updated = save_resource_review_draft_in_transaction(&mut transaction, owner_id, draft)?;
        transaction
            .commit()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        Ok(updated)
    }

    fn load_common_review_draft(
        &self,
        header: &ResourceReviewHeader,
    ) -> Result<Option<ResourceReviewDraftPayload>, ResourceReviewError> {
        let mut client = self
            .client()
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let row = client
            .query_opt(
                "SELECT payload_kind, draft_revision, candidate_sha256,
                        draft_sha256, draft_payload
                 FROM yichen_resource.resource_review_drafts
                 WHERE owner_id = $1 AND review_id = $2",
                &[&header.owner_id, &to_i64(parse_u64_id(&header.review_id)?)?],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        let Some(row) = row else {
            return Ok(None);
        };
        if parse_payload_kind(row.get::<_, String>(0).as_str())? != header.payload_kind
            || from_i64(row.get(1))? != header.draft_revision
            || row.get::<_, String>(2) != header.candidate_sha256
        {
            return Err(error(ResourceReviewErrorKind::StorageIntegrity));
        }
        let digest: String = row.get(3);
        let payload: ResourceReviewDraftPayload = serde_json::from_value(row.get(4))
            .map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))?;
        payload
            .validate()
            .map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))?;
        if payload.payload_kind() != header.payload_kind
            || resource_review_payload_sha256(&payload)? != digest
        {
            return Err(error(ResourceReviewErrorKind::StorageIntegrity));
        }
        Ok(Some(payload))
    }
}

pub(crate) fn save_resource_review_draft_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    draft: &ResourceReviewDraftEnvelope,
) -> Result<ResourceReviewHeader, ResourceReviewError> {
    if invalid_id(owner_id) {
        return Err(error(ResourceReviewErrorKind::InvalidInput));
    }
    draft
        .validate()
        .map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
    let payload = serde_json::to_value(&draft.payload)
        .map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
    let digest = resource_review_payload_sha256(&draft.payload)?;
    let current = load_header_for_update(transaction, owner_id, &draft.review_id)?;
    if current.state != ResourceReviewState::Pending
        || current.candidate_sha256 != draft.candidate_sha256
        || current.payload_kind != draft.payload.payload_kind()
    {
        return Err(error(ResourceReviewErrorKind::StateConflict));
    }
    if !active_claim_belongs_to_actor(&current, &draft.actor_id, draft.updated_at_unix_ms) {
        return Err(error(ResourceReviewErrorKind::RevisionConflict));
    }
    if current.draft_revision != draft.expected_draft_revision {
        return Err(error(ResourceReviewErrorKind::RevisionConflict));
    }
    if let ResourceReviewDraftPayload::Stage2Information(stage2_draft) = &draft.payload {
        if stage2_draft.draft_revision != draft.draft_revision
            || stage2_draft.expected_pending_revision != current.pending_revision
        {
            return Err(error(ResourceReviewErrorKind::InvalidInput));
        }
        let stage2_payload = serde_json::to_value(stage2_draft)
            .map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.resource_stage2_reviews
                     SET draft_payload = $5, draft_revision = $6,
                         updated_at_unix_ms = $7
                     WHERE session_id = $1 AND owner_id = $2 AND state = 'pending'
                       AND pending_revision = $3 AND draft_revision = $4
                       AND pending_payload ->> 'pending_id' = $8",
                &[
                    &to_i64(parse_u64_id(&current.payload_ref)?)?,
                    &owner_id,
                    &to_i64(current.pending_revision)?,
                    &to_i64(draft.expected_draft_revision)?,
                    &stage2_payload,
                    &to_i64(draft.draft_revision)?,
                    &to_i64(draft.updated_at_unix_ms)?,
                    &stage2_draft.pending_id,
                ],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        if changed != 1 {
            return Err(error(ResourceReviewErrorKind::RevisionConflict));
        }
    }
    if draft.expected_draft_revision == 0 {
        transaction
            .execute(
                "INSERT INTO yichen_resource.resource_review_drafts(
                        owner_id, review_id, payload_kind, draft_revision,
                        candidate_sha256, draft_sha256, actor_id, draft_payload,
                        updated_at_unix_ms
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                &[
                    &owner_id,
                    &to_i64(parse_u64_id(&draft.review_id)?)?,
                    &review_payload_kind(draft.payload.payload_kind()),
                    &to_i64(draft.draft_revision)?,
                    &draft.candidate_sha256,
                    &digest,
                    &draft.actor_id,
                    &payload,
                    &to_i64(draft.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
    } else {
        let changed = transaction
            .execute(
                "UPDATE yichen_resource.resource_review_drafts
                     SET draft_revision = $4, candidate_sha256 = $5, draft_sha256 = $6,
                         actor_id = $7, draft_payload = $8, updated_at_unix_ms = $9
                     WHERE owner_id = $1 AND review_id = $2 AND draft_revision = $3",
                &[
                    &owner_id,
                    &to_i64(parse_u64_id(&draft.review_id)?)?,
                    &to_i64(draft.expected_draft_revision)?,
                    &to_i64(draft.draft_revision)?,
                    &draft.candidate_sha256,
                    &digest,
                    &draft.actor_id,
                    &payload,
                    &to_i64(draft.updated_at_unix_ms)?,
                ],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        if changed != 1 {
            return Err(error(ResourceReviewErrorKind::RevisionConflict));
        }
    }
    let next_revision = current
        .revision
        .checked_add(1)
        .ok_or_else(|| error(ResourceReviewErrorKind::InvalidInput))?;
    update_header_revisions(
        transaction,
        &current,
        next_revision,
        Some(draft.draft_revision),
        None,
        None,
        current.state,
        draft.updated_at_unix_ms,
    )?;
    let updated = load_header_for_update(transaction, owner_id, &draft.review_id)?;
    insert_event(
        transaction,
        &updated,
        "draft_saved",
        &draft.actor_id,
        Some(current.state),
        Some(updated.state),
        Some(&digest),
        &json!({}),
        draft.updated_at_unix_ms,
    )?;
    Ok(updated)
}

pub(crate) fn claim_resource_review_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    command: &ResourceReviewClaimCommand,
) -> Result<ResourceReviewHeader, ResourceReviewError> {
    if invalid_id(owner_id) {
        return Err(error(ResourceReviewErrorKind::InvalidInput));
    }
    command
        .validate()
        .map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
    let current = load_header_for_update(transaction, owner_id, &command.review_id)?;
    if current.state != ResourceReviewState::Pending {
        return Err(error(ResourceReviewErrorKind::StateConflict));
    }
    if current.revision != command.expected_revision
        || command.claimed_at_unix_ms < current.updated_at_unix_ms
        || (current
            .claim_expires_at_unix_ms
            .is_some_and(|expiry| expiry > command.claimed_at_unix_ms)
            && current.claimed_by.as_deref() != Some(command.actor_id.as_str()))
    {
        return Err(error(ResourceReviewErrorKind::RevisionConflict));
    }
    let next_revision = command
        .expected_revision
        .checked_add(1)
        .ok_or_else(|| error(ResourceReviewErrorKind::InvalidInput))?;
    update_claim(
        transaction,
        owner_id,
        &current.review_id,
        command.expected_revision,
        Some(&command.actor_id),
        Some(command.claim_expires_at_unix_ms),
        next_revision,
        command.claimed_at_unix_ms,
    )?;
    let updated = load_header_for_update(transaction, owner_id, &current.review_id)?;
    insert_event(
        transaction,
        &updated,
        "claimed",
        &command.actor_id,
        Some(current.state),
        Some(updated.state),
        None,
        &json!({"claim_expires_at_unix_ms": command.claim_expires_at_unix_ms}),
        command.claimed_at_unix_ms,
    )?;
    Ok(updated)
}

pub(crate) fn close_resource_review_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    command: &ResourceReviewClosureCommand,
) -> Result<ResourceReviewHeader, ResourceReviewError> {
    command
        .validate()
        .map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
    let current = load_header_for_update(transaction, owner_id, &command.review_id)?;
    if current.state != ResourceReviewState::Pending {
        return Err(error(ResourceReviewErrorKind::StateConflict));
    }
    if !active_claim_belongs_to_actor(&current, &command.actor_id, command.decided_at_unix_ms) {
        return Err(error(ResourceReviewErrorKind::RevisionConflict));
    }
    if current.revision != command.expected_revision
        || current.decision_revision != command.expected_decision_revision
    {
        return Err(error(ResourceReviewErrorKind::RevisionConflict));
    }
    let state = match command.kind {
        ResourceReviewClosureKind::Return => ResourceReviewState::Returned,
        ResourceReviewClosureKind::Reject => ResourceReviewState::Rejected,
    };
    let next_revision = current
        .revision
        .checked_add(1)
        .ok_or_else(|| error(ResourceReviewErrorKind::InvalidInput))?;
    let next_decision = current
        .decision_revision
        .checked_add(1)
        .ok_or_else(|| error(ResourceReviewErrorKind::InvalidInput))?;
    update_header_revisions(
        transaction,
        &current,
        next_revision,
        None,
        Some(next_decision),
        None,
        state,
        command.decided_at_unix_ms,
    )?;
    transaction
        .execute(
            "UPDATE yichen_resource.resource_review_units
             SET claimed_by = NULL, claim_expires_at_unix_ms = NULL
             WHERE owner_id = $1 AND review_id = $2",
            &[&owner_id, &to_i64(parse_u64_id(&command.review_id)?)?],
        )
        .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
    let updated = load_header_for_update(transaction, owner_id, &command.review_id)?;
    insert_event(
        transaction,
        &updated,
        match command.kind {
            ResourceReviewClosureKind::Return => "returned",
            ResourceReviewClosureKind::Reject => "rejected",
        },
        &command.actor_id,
        Some(current.state),
        Some(updated.state),
        None,
        &json!({
            "reason_code": command.reason_code,
            "note": command.note,
            "replacement_payload_ref": command.replacement_payload_ref,
        }),
        command.decided_at_unix_ms,
    )?;
    Ok(updated)
}

/// Closes stale work without deleting its typed payload or publication
/// history. The stage adapter must update its typed mirror in the same SQL
/// transaction before committing this shared transition.
pub(crate) fn mark_resource_review_stale_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    review_id: &str,
    actor_id: &str,
    reason_code: &str,
    observed_source_fence_sha256: Option<&str>,
    now_unix_ms: u64,
) -> Result<ResourceReviewHeader, ResourceReviewError> {
    if invalid_id(owner_id)
        || invalid_id(review_id)
        || invalid_id(actor_id)
        || invalid_id(reason_code)
        || observed_source_fence_sha256.is_some_and(|value| !valid_sha256(value))
        || now_unix_ms == 0
    {
        return Err(error(ResourceReviewErrorKind::InvalidInput));
    }
    let current = load_header_for_update(transaction, owner_id, review_id)?;
    if current.state == ResourceReviewState::Stale {
        return Ok(current);
    }
    if !resource_review_may_be_marked_stale(current.state) {
        return Err(error(ResourceReviewErrorKind::StateConflict));
    }
    let next_revision = current
        .revision
        .checked_add(1)
        .ok_or_else(|| error(ResourceReviewErrorKind::InvalidInput))?;
    if current.state == ResourceReviewState::Publishing {
        transaction
            .execute(
                "UPDATE yichen_resource.resource_review_publications
                 SET state = 'failed'
                 WHERE owner_id = $1 AND review_id = $2 AND state = 'claimed'",
                &[&owner_id, &to_i64(parse_u64_id(review_id)?)?],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
    }
    update_header_revisions(
        transaction,
        &current,
        next_revision,
        None,
        None,
        None,
        ResourceReviewState::Stale,
        now_unix_ms,
    )?;
    let mut anomaly_flags = current.anomaly_flags.clone();
    anomaly_flags.push(ResourceReviewAnomalyFlag::SourceFenceStale);
    anomaly_flags.sort_unstable();
    anomaly_flags.dedup();
    let anomaly_flags = anomaly_flags
        .into_iter()
        .map(review_anomaly_flag)
        .collect::<Vec<_>>();
    transaction
        .execute(
            "UPDATE yichen_resource.resource_review_units
             SET claimed_by = NULL, claim_expires_at_unix_ms = NULL,
                 anomaly_flags = $3
             WHERE owner_id = $1 AND review_id = $2",
            &[
                &owner_id,
                &to_i64(parse_u64_id(review_id)?)?,
                &anomaly_flags,
            ],
        )
        .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
    let updated = load_header_for_update(transaction, owner_id, review_id)?;
    insert_event(
        transaction,
        &updated,
        "stale",
        actor_id,
        Some(current.state),
        Some(ResourceReviewState::Stale),
        Some(&current.source_fence_sha256),
        &json!({
            "reason_code": reason_code,
            "expected_source_fence_sha256": current.source_fence_sha256,
            "observed_source_fence_sha256": observed_source_fence_sha256,
        }),
        now_unix_ms,
    )?;
    Ok(updated)
}

const fn resource_review_may_be_marked_stale(state: ResourceReviewState) -> bool {
    matches!(
        state,
        ResourceReviewState::Pending
            | ResourceReviewState::Publishing
            | ResourceReviewState::Published
    )
}

pub(crate) fn load_resource_review_header_by_payload_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    payload_kind: ResourceReviewPayloadKind,
    payload_ref: &str,
) -> Result<ResourceReviewHeader, ResourceReviewError> {
    if invalid_id(owner_id) || invalid_id(payload_ref) {
        return Err(error(ResourceReviewErrorKind::InvalidInput));
    }
    transaction
        .query_opt(
            &format!(
                "SELECT {REVIEW_HEADER_COLUMNS}
                 FROM yichen_resource.resource_review_units
                 WHERE owner_id = $1 AND payload_kind = $2 AND payload_ref = $3
                 FOR UPDATE"
            ),
            &[&owner_id, &review_payload_kind(payload_kind), &payload_ref],
        )
        .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?
        .as_ref()
        .map(parse_header_row)
        .transpose()?
        .ok_or_else(|| error(ResourceReviewErrorKind::NotFound))
}

pub(crate) fn begin_publication_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    claim: &ResourceReviewPublicationClaim,
) -> Result<ResourceReviewHeader, ResourceReviewError> {
    claim
        .validate()
        .map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
    let current = load_header_for_update(transaction, owner_id, &claim.review_id)?;
    if current.candidate_sha256 != claim.candidate_sha256 {
        return Err(error(ResourceReviewErrorKind::StateConflict));
    }
    if !active_claim_belongs_to_actor(&current, &claim.actor_id, claim.claimed_at_unix_ms) {
        return Err(error(ResourceReviewErrorKind::RevisionConflict));
    }
    if current.state == ResourceReviewState::Publishing {
        let existing = load_publication_claim(transaction, owner_id, &claim.review_id)?;
        if existing.as_ref() == Some(claim) {
            return Ok(current);
        }
        return Err(error(ResourceReviewErrorKind::RevisionConflict));
    }
    if current.state != ResourceReviewState::Pending {
        return Err(error(ResourceReviewErrorKind::StateConflict));
    }
    if current.revision != claim.expected_revision
        || current.publication_revision != claim.expected_publication_revision
    {
        return Err(error(ResourceReviewErrorKind::RevisionConflict));
    }
    let publication_revision = current
        .publication_revision
        .checked_add(1)
        .ok_or_else(|| error(ResourceReviewErrorKind::InvalidInput))?;
    transaction
        .execute(
            "INSERT INTO yichen_resource.resource_review_publications(
                owner_id, review_id, claim_id, idempotency_key, accepted_sha256,
                state, publication_revision, actor_id, claimed_at_unix_ms
             ) VALUES ($1, $2, $3, $4, $5, 'claimed', $6, $7, $8)",
            &[
                &owner_id,
                &to_i64(parse_u64_id(&claim.review_id)?)?,
                &claim.claim_id,
                &claim.idempotency_key,
                &claim.accepted_sha256,
                &to_i64(publication_revision)?,
                &claim.actor_id,
                &to_i64(claim.claimed_at_unix_ms)?,
            ],
        )
        .map_err(|_| error(ResourceReviewErrorKind::RevisionConflict))?;
    update_header_revisions(
        transaction,
        &current,
        current.revision + 1,
        None,
        None,
        Some(publication_revision),
        ResourceReviewState::Publishing,
        claim.claimed_at_unix_ms,
    )?;
    let updated = load_header_for_update(transaction, owner_id, &claim.review_id)?;
    insert_event(
        transaction,
        &updated,
        "publication_claimed",
        &claim.actor_id,
        Some(current.state),
        Some(updated.state),
        Some(&claim.accepted_sha256),
        &json!({"claim_id": claim.claim_id, "idempotency_key": claim.idempotency_key}),
        claim.claimed_at_unix_ms,
    )?;
    Ok(updated)
}

pub(crate) fn finish_publication_in_transaction(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    receipt: &ResourceReviewPublicationReceipt,
) -> Result<ResourceReviewHeader, ResourceReviewError> {
    receipt
        .validate()
        .map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
    let current = load_header_for_update(transaction, owner_id, &receipt.review_id)?;
    if receipt.published_at_unix_ms < current.updated_at_unix_ms {
        return Err(error(ResourceReviewErrorKind::RevisionConflict));
    }
    let row = transaction
        .query_opt(
            "SELECT claim_id, accepted_sha256, state, publication_revision,
                    receipt_payload, receipt_sha256, actor_id, claimed_at_unix_ms
             FROM yichen_resource.resource_review_publications
             WHERE owner_id = $1 AND review_id = $2 FOR UPDATE",
            &[&owner_id, &to_i64(parse_u64_id(&receipt.review_id)?)?],
        )
        .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?
        .ok_or_else(|| error(ResourceReviewErrorKind::NotFound))?;
    let claim_id: String = row.get(0);
    let accepted_sha256: String = row.get(1);
    let publication_state: String = row.get(2);
    let publication_revision = from_i64(row.get(3))?;
    let actor_id: String = row.get(6);
    let claimed_at = from_i64(row.get(7))?;
    let receipt_json =
        serde_json::to_value(receipt).map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
    let receipt_sha256 = resource_review_payload_sha256(receipt)?;
    if publication_state == "published" {
        if row.get::<_, Option<Value>>(4) == Some(receipt_json)
            && row.get::<_, Option<String>>(5).as_deref() == Some(&receipt_sha256)
            && current.state == ResourceReviewState::Published
        {
            return Ok(current);
        }
        return Err(error(ResourceReviewErrorKind::RevisionConflict));
    }
    let reconciling_integrity_block =
        current.state == ResourceReviewState::IntegrityBlocked && publication_state == "failed";
    if !(reconciling_integrity_block
        || current.state == ResourceReviewState::Publishing && publication_state == "claimed")
        || current.publication_revision != publication_revision
    {
        return Err(error(ResourceReviewErrorKind::StateConflict));
    }
    let receipt_matches = claim_id == receipt.claim_id
        && accepted_sha256 == receipt.accepted_sha256
        && receipt.published_at_unix_ms >= claimed_at;
    if !receipt_matches {
        transaction
            .execute(
                "UPDATE yichen_resource.resource_review_publications
                 SET state = 'failed'
                 WHERE owner_id = $1 AND review_id = $2 AND state = 'claimed'",
                &[&owner_id, &to_i64(parse_u64_id(&receipt.review_id)?)?],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        transaction
            .execute(
                "UPDATE yichen_resource.resource_review_units
                 SET state = 'integrity_blocked', revision = revision + 1,
                     anomaly_flags = ARRAY['publication_receipt_mismatch'],
                     claimed_by = NULL, claim_expires_at_unix_ms = NULL,
                     updated_at_unix_ms = $3
                 WHERE owner_id = $1 AND review_id = $2 AND state = 'publishing'",
                &[
                    &owner_id,
                    &to_i64(parse_u64_id(&receipt.review_id)?)?,
                    &to_i64(receipt.published_at_unix_ms)?,
                ],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        return load_header_for_update(transaction, owner_id, &receipt.review_id);
    }
    transaction
        .execute(
            "UPDATE yichen_resource.resource_review_publications
             SET state = 'published', receipt_payload = $3, receipt_sha256 = $4,
                 published_at_unix_ms = $5
             WHERE owner_id = $1 AND review_id = $2 AND state IN ('claimed', 'failed')",
            &[
                &owner_id,
                &to_i64(parse_u64_id(&receipt.review_id)?)?,
                &receipt_json,
                &receipt_sha256,
                &to_i64(receipt.published_at_unix_ms)?,
            ],
        )
        .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
    update_header_revisions(
        transaction,
        &current,
        current.revision + 1,
        None,
        None,
        None,
        ResourceReviewState::Published,
        receipt.published_at_unix_ms,
    )?;
    transaction
        .execute(
            "UPDATE yichen_resource.resource_review_units
             SET claimed_by = NULL, claim_expires_at_unix_ms = NULL,
                 anomaly_flags = ARRAY[]::text[]
             WHERE owner_id = $1 AND review_id = $2",
            &[&owner_id, &to_i64(parse_u64_id(&receipt.review_id)?)?],
        )
        .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
    let updated = load_header_for_update(transaction, owner_id, &receipt.review_id)?;
    insert_event(
        transaction,
        &updated,
        "published",
        &actor_id,
        Some(current.state),
        Some(updated.state),
        Some(&receipt_sha256),
        &json!({"claim_id": receipt.claim_id}),
        receipt.published_at_unix_ms,
    )?;
    Ok(updated)
}

fn load_publication_claim(
    client: &mut impl GenericClient,
    owner_id: &str,
    review_id: &str,
) -> Result<Option<ResourceReviewPublicationClaim>, ResourceReviewError> {
    let header = load_header_for_update(client, owner_id, review_id)?;
    let row = client
        .query_opt(
            "SELECT claim_id, idempotency_key, accepted_sha256,
                    publication_revision, actor_id, claimed_at_unix_ms
             FROM yichen_resource.resource_review_publications
             WHERE owner_id = $1 AND review_id = $2",
            &[&owner_id, &to_i64(parse_u64_id(review_id)?)?],
        )
        .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
    row.map(|row| {
        Ok(ResourceReviewPublicationClaim {
            review_id: review_id.to_owned(),
            claim_id: row.get(0),
            idempotency_key: row.get(1),
            candidate_sha256: header.candidate_sha256,
            accepted_sha256: row.get(2),
            expected_revision: header.revision.saturating_sub(1),
            expected_publication_revision: from_i64(row.get::<_, i64>(3))?.saturating_sub(1),
            actor_id: row.get(4),
            claimed_at_unix_ms: from_i64(row.get(5))?,
        })
    })
    .transpose()
}

#[allow(clippy::too_many_arguments)]
fn update_claim(
    transaction: &mut Transaction<'_>,
    owner_id: &str,
    review_id: &str,
    expected_revision: u64,
    actor_id: Option<&str>,
    expires_at: Option<u64>,
    next_revision: u64,
    now_unix_ms: u64,
) -> Result<(), ResourceReviewError> {
    let expires_at = expires_at.map(to_i64).transpose()?;
    let changed = transaction
        .execute(
            "UPDATE yichen_resource.resource_review_units
             SET claimed_by = $4, claim_expires_at_unix_ms = $5,
                 revision = $6, updated_at_unix_ms = $7
             WHERE owner_id = $1 AND review_id = $2 AND revision = $3",
            &[
                &owner_id,
                &to_i64(parse_u64_id(review_id)?)?,
                &to_i64(expected_revision)?,
                &actor_id,
                &expires_at,
                &to_i64(next_revision)?,
                &to_i64(now_unix_ms)?,
            ],
        )
        .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
    if changed != 1 {
        return Err(error(ResourceReviewErrorKind::RevisionConflict));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn update_header_revisions(
    transaction: &mut Transaction<'_>,
    current: &ResourceReviewHeader,
    next_revision: u64,
    draft_revision: Option<u64>,
    decision_revision: Option<u64>,
    publication_revision: Option<u64>,
    state: ResourceReviewState,
    now_unix_ms: u64,
) -> Result<(), ResourceReviewError> {
    if now_unix_ms < current.updated_at_unix_ms {
        return Err(error(ResourceReviewErrorKind::RevisionConflict));
    }
    let changed = transaction
        .execute(
            "UPDATE yichen_resource.resource_review_units
             SET state = $4, revision = $5,
                 draft_revision = COALESCE($6, draft_revision),
                 decision_revision = COALESCE($7, decision_revision),
                 publication_revision = COALESCE($8, publication_revision),
                 updated_at_unix_ms = $9
             WHERE owner_id = $1 AND review_id = $2 AND revision = $3",
            &[
                &current.owner_id,
                &to_i64(parse_u64_id(&current.review_id)?)?,
                &to_i64(current.revision)?,
                &review_state(state),
                &to_i64(next_revision)?,
                &draft_revision.map(to_i64).transpose()?,
                &decision_revision.map(to_i64).transpose()?,
                &publication_revision.map(to_i64).transpose()?,
                &to_i64(now_unix_ms)?,
            ],
        )
        .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
    if changed != 1 {
        return Err(error(ResourceReviewErrorKind::RevisionConflict));
    }
    Ok(())
}

fn active_claim_belongs_to_actor(
    header: &ResourceReviewHeader,
    actor_id: &str,
    action_at_unix_ms: u64,
) -> bool {
    header
        .claim_expires_at_unix_ms
        .is_some_and(|expires_at| expires_at > action_at_unix_ms)
        && header.claimed_by.as_deref() == Some(actor_id)
}

#[allow(clippy::too_many_arguments)]
fn insert_event(
    transaction: &mut Transaction<'_>,
    header: &ResourceReviewHeader,
    event_kind: &str,
    actor_id: &str,
    from_state: Option<ResourceReviewState>,
    to_state: Option<ResourceReviewState>,
    payload_sha256: Option<&str>,
    event_payload: &Value,
    now_unix_ms: u64,
) -> Result<(), ResourceReviewError> {
    if invalid_id(event_kind)
        || invalid_id(actor_id)
        || payload_sha256.is_some_and(|value| !valid_sha256(value))
        || !event_payload.is_object()
        || now_unix_ms == 0
    {
        return Err(error(ResourceReviewErrorKind::InvalidInput));
    }
    transaction
        .execute(
            "INSERT INTO yichen_resource.resource_review_events(
                owner_id, review_id, event_kind, actor_id, from_state, to_state,
                review_revision, draft_revision, decision_revision,
                publication_revision, payload_sha256, event_payload,
                created_at_unix_ms
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
            &[
                &header.owner_id,
                &to_i64(parse_u64_id(&header.review_id)?)?,
                &event_kind,
                &actor_id,
                &from_state.map(review_state),
                &to_state.map(review_state),
                &to_i64(header.revision)?,
                &to_i64(header.draft_revision)?,
                &to_i64(header.decision_revision)?,
                &to_i64(header.publication_revision)?,
                &payload_sha256,
                &event_payload,
                &to_i64(now_unix_ms)?,
            ],
        )
        .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
    Ok(())
}

fn load_header_for_update(
    client: &mut impl GenericClient,
    owner_id: &str,
    review_id: &str,
) -> Result<ResourceReviewHeader, ResourceReviewError> {
    validate_owner_review(owner_id, review_id)?;
    client
        .query_opt(
            &format!(
                "SELECT {REVIEW_HEADER_COLUMNS}
                 FROM yichen_resource.resource_review_units
                 WHERE owner_id = $1 AND review_id = $2 FOR UPDATE"
            ),
            &[&owner_id, &to_i64(parse_u64_id(review_id)?)?],
        )
        .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?
        .as_ref()
        .map(parse_header_row)
        .transpose()?
        .ok_or_else(|| error(ResourceReviewErrorKind::NotFound))
}

fn load_header_for_share(
    client: &mut impl GenericClient,
    owner_id: &str,
    review_id: &str,
) -> Result<ResourceReviewHeader, ResourceReviewError> {
    validate_owner_review(owner_id, review_id)?;
    client
        .query_opt(
            &format!(
                "SELECT {REVIEW_HEADER_COLUMNS}
                 FROM yichen_resource.resource_review_units
                 WHERE owner_id = $1 AND review_id = $2 FOR SHARE"
            ),
            &[&owner_id, &to_i64(parse_u64_id(review_id)?)?],
        )
        .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?
        .as_ref()
        .map(parse_header_row)
        .transpose()?
        .ok_or_else(|| error(ResourceReviewErrorKind::NotFound))
}

fn parse_event_row(
    row: &postgres::Row,
    header: &ResourceReviewHeader,
) -> Result<ResourceReviewEvent, ResourceReviewError> {
    let event = ResourceReviewEvent {
        event_id: from_i64(row.get(0))?.to_string(),
        owner_id: row.get(1),
        review_id: from_i64(row.get(2))?.to_string(),
        kind: parse_event_kind(row.get::<_, String>(3).as_str())?,
        actor_id: row.get(4),
        from_state: row
            .get::<_, Option<String>>(5)
            .map(|state| parse_state(&state))
            .transpose()?,
        to_state: row
            .get::<_, Option<String>>(6)
            .map(|state| parse_state(&state))
            .transpose()?,
        review_revision: from_i64(row.get(7))?,
        draft_revision: from_i64(row.get(8))?,
        decision_revision: from_i64(row.get(9))?,
        publication_revision: from_i64(row.get(10))?,
        payload_sha256: row.get(11),
        payload: row.get(12),
        created_at_unix_ms: from_i64(row.get(13))?,
    };
    event
        .validate()
        .map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))?;
    if event.owner_id != header.owner_id
        || event.review_id != header.review_id
        || event.created_at_unix_ms < header.created_at_unix_ms
        || event.created_at_unix_ms > header.updated_at_unix_ms
        || event.review_revision > header.revision
        || event.draft_revision > header.draft_revision
        || event.decision_revision > header.decision_revision
        || event.publication_revision > header.publication_revision
    {
        return Err(error(ResourceReviewErrorKind::StorageIntegrity));
    }
    let payload_sha256 = event.payload_sha256.as_deref();
    let digest_matches = match event.kind {
        ResourceReviewEventKind::Enqueued => {
            payload_sha256 == Some(header.candidate_sha256.as_str())
        }
        ResourceReviewEventKind::DraftSaved if event.draft_revision == header.draft_revision => {
            row.get::<_, Option<String>>(14).as_deref() == payload_sha256
        }
        ResourceReviewEventKind::PublicationClaimed => {
            row.get::<_, Option<String>>(15).as_deref() == payload_sha256
        }
        ResourceReviewEventKind::Published => {
            row.get::<_, Option<String>>(16).as_deref() == payload_sha256
        }
        _ => true,
    };
    if !digest_matches {
        return Err(error(ResourceReviewErrorKind::StorageIntegrity));
    }
    Ok(event)
}

fn validate_event_page_order(events: &[ResourceReviewEvent]) -> Result<(), ResourceReviewError> {
    for pair in events.windows(2) {
        let previous = &pair[0];
        let next = &pair[1];
        if (
            parse_u64_id(&previous.event_id)?,
            previous.created_at_unix_ms,
        ) >= (parse_u64_id(&next.event_id)?, next.created_at_unix_ms)
            || previous.review_revision > next.review_revision
            || previous.draft_revision > next.draft_revision
            || previous.decision_revision > next.decision_revision
            || previous.publication_revision > next.publication_revision
        {
            return Err(error(ResourceReviewErrorKind::StorageIntegrity));
        }
    }
    Ok(())
}

fn review_header_row_fingerprint(row: &postgres::Row) -> Result<String, ResourceReviewError> {
    let value = json!({
        "review_id": row.get::<_, i64>(0),
        "owner_id": row.get::<_, String>(1),
        "resource_id": row.get::<_, i64>(2),
        "item_id": row.get::<_, Option<String>>(3),
        "stage_id": row.get::<_, String>(4),
        "payload_kind": row.get::<_, String>(5),
        "payload_ref": row.get::<_, String>(6),
        "generation": row.get::<_, i64>(7),
        "classification_id": row.get::<_, Option<String>>(8),
        "pipeline_id": row.get::<_, Option<String>>(9),
        "source_fence_sha256": row.get::<_, String>(10),
        "candidate_sha256": row.get::<_, String>(11),
        "state": row.get::<_, String>(12),
        "revision": row.get::<_, i64>(13),
        "pending_revision": row.get::<_, i64>(14),
        "draft_revision": row.get::<_, i64>(15),
        "decision_revision": row.get::<_, i64>(16),
        "publication_revision": row.get::<_, i64>(17),
        "claimed_by": row.get::<_, Option<String>>(18),
        "claim_expires_at_unix_ms": row.get::<_, Option<i64>>(19),
        "anomaly_flags": row.get::<_, Vec<String>>(20),
        "created_at_unix_ms": row.get::<_, i64>(21),
        "updated_at_unix_ms": row.get::<_, i64>(22),
    });
    resource_review_payload_sha256(&value)
}

fn invalid_review_header_row(
    row: &postgres::Row,
    record_fingerprint_sha256: &str,
    has_publication: bool,
) -> Result<ResourceReviewInvalidEntry, ResourceReviewError> {
    // A future or damaged stage identifier is itself the anomaly. Do not try
    // to parse it a second time while constructing the red recovery row.
    let stage = parse_stage(row.get::<_, String>(4).as_str()).ok();
    let invalid = ResourceReviewInvalidEntry {
        source: ResourceReviewInvalidSource::Unified,
        invalid_id: unified_invalid_review_id(
            from_i64(row.get::<_, i64>(0))?,
            record_fingerprint_sha256,
        )?,
        record_label: Some(from_i64(row.get::<_, i64>(0))?.to_string()),
        entry_id: None,
        resource_id: Some(from_i64(row.get::<_, i64>(2))?),
        stage,
        expected_revision: from_i64(row.get::<_, i64>(13))?,
        record_fingerprint_sha256: record_fingerprint_sha256.to_owned(),
        diagnostic_code: "resource.review.record_schema_invalid".to_owned(),
        quarantine_blocked_reason: (row.get::<_, String>(12) == "publishing" || has_publication)
            .then_some(ResourceReviewQuarantineBlockedReason::PublicationUncertain),
        updated_at_unix_ms: from_i64(row.get::<_, i64>(22))?,
    };
    invalid
        .validate()
        .map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))?;
    Ok(invalid)
}

fn invalid_review_header(
    header: &ResourceReviewHeader,
    record_fingerprint_sha256: &str,
    diagnostic_code: &str,
    has_publication: bool,
) -> Result<ResourceReviewInvalidEntry, ResourceReviewError> {
    let invalid = ResourceReviewInvalidEntry {
        source: ResourceReviewInvalidSource::Unified,
        invalid_id: unified_invalid_review_id(
            parse_u64_id(&header.review_id)?,
            record_fingerprint_sha256,
        )?,
        record_label: Some(header.review_id.clone()),
        entry_id: None,
        resource_id: Some(header.resource_id),
        stage: Some(header.stage),
        expected_revision: header.revision,
        record_fingerprint_sha256: record_fingerprint_sha256.to_owned(),
        diagnostic_code: diagnostic_code.to_owned(),
        quarantine_blocked_reason: (header.state == ResourceReviewState::Publishing
            || has_publication)
            .then_some(ResourceReviewQuarantineBlockedReason::PublicationUncertain),
        updated_at_unix_ms: header.updated_at_unix_ms,
    };
    invalid
        .validate()
        .map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))?;
    Ok(invalid)
}

fn unified_invalid_review_id(
    review_id: u64,
    record_fingerprint_sha256: &str,
) -> Result<String, ResourceReviewError> {
    if review_id == 0 || record_fingerprint_sha256.len() != 64 {
        return Err(error(ResourceReviewErrorKind::StorageIntegrity));
    }
    Ok(format!(
        "invalid_review_{review_id}_{}",
        &record_fingerprint_sha256[..40]
    ))
}

fn unified_review_id_from_invalid_id(invalid_id: &str) -> Result<u64, ResourceReviewError> {
    let encoded = invalid_id
        .strip_prefix("invalid_review_")
        .ok_or_else(|| error(ResourceReviewErrorKind::InvalidInput))?;
    let (review_id, fingerprint_prefix) = encoded
        .split_once('_')
        .ok_or_else(|| error(ResourceReviewErrorKind::InvalidInput))?;
    if fingerprint_prefix.len() != 40
        || !fingerprint_prefix
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(error(ResourceReviewErrorKind::InvalidInput));
    }
    parse_u64_id(review_id)
}

fn parse_header_row(row: &postgres::Row) -> Result<ResourceReviewHeader, ResourceReviewError> {
    let header = ResourceReviewHeader {
        review_id: from_i64(row.get(0))?.to_string(),
        owner_id: row.get(1),
        resource_id: from_i64(row.get(2))?,
        item_id: row.get(3),
        stage: parse_stage(row.get::<_, String>(4).as_str())?,
        payload_kind: parse_payload_kind(row.get::<_, String>(5).as_str())?,
        payload_ref: row.get(6),
        generation: from_i64(row.get(7))?,
        classification_id: row.get(8),
        pipeline_id: row.get(9),
        source_fence_sha256: row.get(10),
        candidate_sha256: row.get(11),
        state: parse_state(row.get::<_, String>(12).as_str())?,
        revision: from_i64(row.get(13))?,
        pending_revision: from_i64(row.get(14))?,
        draft_revision: from_i64(row.get(15))?,
        decision_revision: from_i64(row.get(16))?,
        publication_revision: from_i64(row.get(17))?,
        claimed_by: row.get(18),
        claim_expires_at_unix_ms: row.get::<_, Option<i64>>(19).map(from_i64).transpose()?,
        anomaly_flags: row
            .get::<_, Vec<String>>(20)
            .into_iter()
            .map(|flag| parse_anomaly_flag(&flag))
            .collect::<Result<Vec<_>, _>>()?,
        created_at_unix_ms: from_i64(row.get(21))?,
        updated_at_unix_ms: from_i64(row.get(22))?,
    };
    header
        .validate()
        .map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))?;
    Ok(header)
}

fn new_unit_matches_header(unit: &NewResourceReviewUnit, header: &ResourceReviewHeader) -> bool {
    header.owner_id == unit.owner_id
        && header.resource_id == unit.resource_id
        && header.item_id == unit.item_id
        && header.stage == unit.stage
        && header.payload_kind == unit.payload_kind
        && header.payload_ref == unit.payload_ref
        && header.generation == unit.generation
        && header.classification_id == unit.classification_id
        && header.pipeline_id == unit.pipeline_id
        && header.source_fence_sha256 == unit.source_fence_sha256
        && header.candidate_sha256 == unit.candidate_sha256
        && header.pending_revision == unit.pending_revision
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResourceReviewListPayloadStatus {
    Valid,
    Missing,
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResourceReviewListHeaderProjection {
    entry: ResourceReviewHeader,
    diagnostic_code: Option<&'static str>,
}

fn project_resource_review_list_header(
    entry: ResourceReviewHeader,
    payload_status: ResourceReviewListPayloadStatus,
) -> ResourceReviewListHeaderProjection {
    let diagnostic_code = match payload_status {
        ResourceReviewListPayloadStatus::Valid => None,
        ResourceReviewListPayloadStatus::Missing => Some("resource.review.stage_payload_missing"),
        ResourceReviewListPayloadStatus::Invalid => Some("resource.review.stage_payload_invalid"),
    };
    ResourceReviewListHeaderProjection {
        entry,
        diagnostic_code,
    }
}

fn load_resource_review_list_payload_statuses(
    client: &mut impl GenericClient,
    owner_id: &str,
    headers: &[ResourceReviewHeader],
) -> Result<HashMap<String, ResourceReviewListPayloadStatus>, ResourceReviewError> {
    let mut statuses = headers
        .iter()
        .map(|header| {
            (
                header.review_id.clone(),
                ResourceReviewListPayloadStatus::Missing,
            )
        })
        .collect::<HashMap<_, _>>();
    let mut stage2_refs = Vec::new();
    let mut stage3_refs = Vec::new();
    for header in headers {
        match header.payload_kind {
            ResourceReviewPayloadKind::Stage2Information => {
                let Ok(session_id) = parse_u64_id(&header.payload_ref).and_then(to_i64) else {
                    statuses.insert(
                        header.review_id.clone(),
                        ResourceReviewListPayloadStatus::Invalid,
                    );
                    continue;
                };
                stage2_refs.push(session_id);
            }
            ResourceReviewPayloadKind::Stage3Corpus => stage3_refs.push(header.payload_ref.clone()),
        }
    }
    stage2_refs.sort_unstable();
    stage2_refs.dedup();
    stage3_refs.sort_unstable();
    stage3_refs.dedup();

    let mut stage2_sessions = HashMap::new();
    if !stage2_refs.is_empty() {
        let rows = client
            .query(
                "SELECT resource_id, item_id, source_record_id,
                        source_publication_revision, source_data_revision,
                        source_index_revision, source_stage_id,
                        source_schema_manifest_sha256, classification_catalog_version,
                        classification_id, pipeline_id, pipeline_version,
                        output_schema_manifest_sha256, generation, revision, state, nodes,
                        stage1_fact_context, session_id
                 FROM yichen_resource.resource_stage2_sessions
                 WHERE owner_id = $1 AND session_id = ANY($2::bigint[])",
                &[&owner_id, &stage2_refs],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        for row in &rows {
            let stored_id = row.get::<_, i64>(18);
            if stored_id <= 0 {
                continue;
            }
            let session_id = stored_id as u64;
            let parsed = crate::stage2_storage::parse_full_session(owner_id, session_id, row).ok();
            stage2_sessions.insert(session_id, parsed);
        }
    }

    let mut stage2_reviews = HashMap::new();
    if !stage2_refs.is_empty() {
        let rows = client
            .query(
                "SELECT review_id, session_id, owner_id, state, pending_payload,
                        pending_revision, draft_payload, draft_revision,
                        publishing_payload, receipt_payload, closure_payload
                 FROM yichen_resource.resource_stage2_reviews
                 WHERE owner_id = $1 AND session_id = ANY($2::bigint[])",
                &[&owner_id, &stage2_refs],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        for row in &rows {
            let stored_id = row.get::<_, i64>(1);
            if stored_id <= 0 {
                continue;
            }
            stage2_reviews.insert(stored_id as u64, parse_stage2_review_for_list(row).ok());
        }
    }

    let mut stage3_reviews = HashMap::new();
    if !stage3_refs.is_empty() {
        let rows = client
            .query(
                "SELECT r.pending_id, r.pending_payload, c.candidate_payload
                 FROM yichen_resource.resource_stage3_reviews r
                 JOIN yichen_resource.resource_stage3_candidates c
                   ON c.candidate_id = r.candidate_id
                 WHERE r.owner_id = $1 AND r.pending_id = ANY($2::text[])",
                &[&owner_id, &stage3_refs],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        for row in &rows {
            let pending_id: String = row.get(0);
            stage3_reviews.insert(pending_id, parse_stage3_review_for_list(row).ok());
        }
    }

    let header_by_id = headers
        .iter()
        .map(|header| (header.review_id.as_str(), header))
        .collect::<HashMap<_, _>>();
    let mut invalid_drafts = HashMap::new();
    let review_ids = headers
        .iter()
        .filter_map(|header| parse_u64_id(&header.review_id).ok())
        .filter_map(|review_id| to_i64(review_id).ok())
        .collect::<Vec<_>>();
    if !review_ids.is_empty() {
        let rows = client
            .query(
                "SELECT review_id, payload_kind, draft_revision, candidate_sha256,
                        draft_sha256, draft_payload
                 FROM yichen_resource.resource_review_drafts
                 WHERE owner_id = $1 AND review_id = ANY($2::bigint[])",
                &[&owner_id, &review_ids],
            )
            .map_err(|_| error(ResourceReviewErrorKind::StorageUnavailable))?;
        for row in &rows {
            let stored_id = row.get::<_, i64>(0);
            if stored_id <= 0 {
                continue;
            }
            let review_id = (stored_id as u64).to_string();
            let valid = header_by_id.get(review_id.as_str()).is_some_and(|header| {
                validate_common_review_draft_row_for_list(row, header).is_ok()
            });
            invalid_drafts.insert(review_id, !valid);
        }
    }

    for header in headers {
        if invalid_drafts.get(&header.review_id) == Some(&true) {
            statuses.insert(
                header.review_id.clone(),
                ResourceReviewListPayloadStatus::Invalid,
            );
            continue;
        }
        let status = match header.payload_kind {
            ResourceReviewPayloadKind::Stage2Information => {
                match parse_u64_id(&header.payload_ref) {
                    Ok(session_id) => {
                        match (
                            stage2_sessions.get(&session_id),
                            stage2_reviews.get(&session_id),
                        ) {
                            (Some(Some(session)), Some(Some(pending))) => {
                                if stage2_review_matches_header(session, pending, header) {
                                    ResourceReviewListPayloadStatus::Valid
                                } else {
                                    ResourceReviewListPayloadStatus::Invalid
                                }
                            }
                            (Some(None), _) | (_, Some(None)) => {
                                ResourceReviewListPayloadStatus::Invalid
                            }
                            _ => ResourceReviewListPayloadStatus::Missing,
                        }
                    }
                    Err(_) => ResourceReviewListPayloadStatus::Invalid,
                }
            }
            ResourceReviewPayloadKind::Stage3Corpus => {
                match stage3_reviews.get(&header.payload_ref) {
                    Some(Some((pending, candidate))) => {
                        if stage3_review_matches_header(pending, candidate, header) {
                            ResourceReviewListPayloadStatus::Valid
                        } else {
                            ResourceReviewListPayloadStatus::Invalid
                        }
                    }
                    Some(None) => ResourceReviewListPayloadStatus::Invalid,
                    None => ResourceReviewListPayloadStatus::Missing,
                }
            }
        };
        statuses.insert(header.review_id.clone(), status);
    }
    Ok(statuses)
}

fn parse_stage2_review_for_list(
    row: &postgres::Row,
) -> Result<ResourceStage2InformationReviewPending, ResourceReviewError> {
    let owner_id: String = row.get(2);
    let state: String = row.get(3);
    let pending: ResourceStage2InformationReviewPending = parse_json_value(row.get(4))?;
    pending
        .validate()
        .map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))?;
    let pending_revision = from_i64(row.get(5))?;
    let draft: Option<ResourceStage2InformationReviewDraft> =
        parse_optional_json_value(row.get(6))?;
    let draft_revision = from_i64(row.get(7))?;
    let publishing: Option<ResourceStage2InformationPublishing> =
        parse_optional_json_value(row.get(8))?;
    let receipt: Option<ResourceStage2InformationPublicationReceipt> =
        parse_optional_json_value(row.get(9))?;
    let closure: Option<ResourceStage2ReviewClosureReceipt> =
        parse_optional_json_value(row.get(10))?;
    if pending.state != ResourceStage2InformationReviewState::Pending
        || pending.pending_revision != pending_revision
    {
        return Err(error(ResourceReviewErrorKind::StorageIntegrity));
    }
    if let Some(draft) = &draft {
        draft
            .validate()
            .map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))?;
    }
    if let Some(publishing) = &publishing {
        publishing
            .validate()
            .map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))?;
        if publishing.claim.owner_id != owner_id
            || publishing.claim.session_id != pending.session_id
            || publishing.claim.pending_id != pending.pending_id
            || publishing.claim.pending_revision != pending_revision
            || publishing.claim.source != pending.source
            || publishing.claim.output_manifest_sha256 != pending.output_manifest_sha256
        {
            return Err(error(ResourceReviewErrorKind::StorageIntegrity));
        }
    }
    if let Some(receipt) = &receipt {
        receipt
            .validate()
            .map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))?;
        let publishing = publishing
            .as_ref()
            .ok_or_else(|| error(ResourceReviewErrorKind::StorageIntegrity))?;
        if receipt.pending_id != publishing.claim.pending_id
            || receipt.publication_id != publishing.publication_id
            || receipt.record_id != publishing.claim.record_id
            || receipt.publication_revision != publishing.claim.publication_revision
            || receipt.data_digest != publishing.claim.data_digest
            || receipt.index_digest != publishing.claim.index_digest
        {
            return Err(error(ResourceReviewErrorKind::StorageIntegrity));
        }
    }
    if let Some(closure) = &closure {
        closure
            .validate()
            .map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))?;
        let expected_state = match closure.kind {
            ResourceStage2ReviewClosureKind::Returned => "returned",
            ResourceStage2ReviewClosureKind::Rejected => "rejected",
        };
        if state != expected_state
            || closure.pending_id != pending.pending_id
            || closure.expected_pending_revision != pending_revision
        {
            return Err(error(ResourceReviewErrorKind::StorageIntegrity));
        }
    }
    let payload_shape_is_valid = match state.as_str() {
        "pending" => publishing.is_none() && receipt.is_none() && closure.is_none(),
        "publishing" => publishing.is_some() && receipt.is_none() && closure.is_none(),
        "published" => publishing.is_some() && receipt.is_some() && closure.is_none(),
        "returned" | "rejected" => publishing.is_none() && receipt.is_none() && closure.is_some(),
        "stale" => true,
        _ => false,
    };
    if !payload_shape_is_valid || (draft_revision > 0) != draft.is_some() {
        return Err(error(ResourceReviewErrorKind::StorageIntegrity));
    }
    Ok(pending)
}

fn parse_stage3_review_for_list(
    row: &postgres::Row,
) -> Result<
    (
        ResourceStage3CorpusReviewPending,
        ResourceStage3CandidateManifest,
    ),
    ResourceReviewError,
> {
    let pending: ResourceStage3CorpusReviewPending = parse_json_value(row.get(1))?;
    let candidate: ResourceStage3CandidateManifest = parse_json_value(row.get(2))?;
    pending
        .validate()
        .map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))?;
    candidate
        .validate()
        .map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))?;
    if pending.candidate_id != candidate.candidate_id
        || pending.candidate_manifest_sha256 != candidate.manifest_sha256
        || pending.generation != candidate.generation
        || pending.source_fence_sha256 != candidate.source_fence_sha256
        || pending.node_count != candidate.node_count
        || pending.retrieval_node_count != candidate.retrieval_node_count
        || pending.artifact_ids != candidate.artifact_ids
        || candidate.state != ResourceStage3CandidateState::ReadyForReview
    {
        return Err(error(ResourceReviewErrorKind::StorageIntegrity));
    }
    Ok((pending, candidate))
}

fn stage2_review_matches_header(
    session: &yichen_contracts::ResourceStage2Session,
    pending: &ResourceStage2InformationReviewPending,
    header: &ResourceReviewHeader,
) -> bool {
    let Ok(source_fence_sha256) = stage2_common_review_source_fence(session) else {
        return false;
    };
    pending.session_id == header.payload_ref
        && pending.source == session.source
        && pending.classification_id == session.classification_id
        && pending.output_manifest_sha256 == session.output_schema_manifest_sha256
        && pending.pending_revision == header.pending_revision
        && session.owner_id == header.owner_id
        && session.resource_id == header.resource_id
        && Some(session.item_id.as_str()) == header.item_id.as_deref()
        && session.generation == header.generation
        && Some(session.classification_id.as_str()) == header.classification_id.as_deref()
        && Some(session.pipeline_id.as_str()) == header.pipeline_id.as_deref()
        && source_fence_sha256 == header.source_fence_sha256
        && resource_review_payload_sha256(pending).ok().as_deref()
            == Some(header.candidate_sha256.as_str())
}

fn stage3_review_matches_header(
    pending: &ResourceStage3CorpusReviewPending,
    candidate: &ResourceStage3CandidateManifest,
    header: &ResourceReviewHeader,
) -> bool {
    pending.pending_id == header.payload_ref
        && pending.owner_id == header.owner_id
        && pending.resource_id == header.resource_id
        && pending.subject.item_id() == header.item_id.as_deref()
        && pending.generation == header.generation
        && pending.source_fence_sha256 == header.source_fence_sha256
        && pending.candidate_manifest_sha256 == header.candidate_sha256
        && candidate.manifest_sha256 == header.candidate_sha256
}

fn validate_common_review_draft_row_for_list(
    row: &postgres::Row,
    header: &ResourceReviewHeader,
) -> Result<(), ResourceReviewError> {
    if parse_payload_kind(row.get::<_, String>(1).as_str())? != header.payload_kind
        || from_i64(row.get(2))? != header.draft_revision
        || row.get::<_, String>(3) != header.candidate_sha256
    {
        return Err(error(ResourceReviewErrorKind::StorageIntegrity));
    }
    let digest: String = row.get(4);
    let payload: ResourceReviewDraftPayload = parse_json_value(row.get(5))?;
    payload
        .validate()
        .map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))?;
    if payload.payload_kind() != header.payload_kind
        || resource_review_payload_sha256(&payload)? != digest
    {
        return Err(error(ResourceReviewErrorKind::StorageIntegrity));
    }
    Ok(())
}

fn parse_json_value<T: DeserializeOwned>(value: Value) -> Result<T, ResourceReviewError> {
    serde_json::from_value(value).map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))
}

fn parse_optional_json_value<T: DeserializeOwned>(
    value: Option<Value>,
) -> Result<Option<T>, ResourceReviewError> {
    value.map(parse_json_value).transpose()
}

pub(crate) fn resource_review_payload_sha256<T: Serialize>(
    payload: &T,
) -> Result<String, ResourceReviewError> {
    let value =
        serde_json::to_value(payload).map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
    let canonical = canonicalize_json(&value);
    let bytes =
        serde_json::to_vec(&canonical).map_err(|_| error(ResourceReviewErrorKind::InvalidInput))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn resource_review_batch_target_fence(
    header: &ResourceReviewHeader,
) -> ResourceReviewBatchTargetFence {
    ResourceReviewBatchTargetFence {
        review_id: header.review_id.clone(),
        review_revision: header.revision,
        pending_revision: header.pending_revision,
        draft_revision: header.draft_revision,
        decision_revision: header.decision_revision,
        publication_revision: header.publication_revision,
        source_fence_sha256: header.source_fence_sha256.clone(),
        candidate_sha256: header.candidate_sha256.clone(),
    }
}

fn resource_review_batch_plan_sha256(
    plan: &ResourceReviewBatchPlan,
) -> Result<String, ResourceReviewError> {
    #[derive(Serialize)]
    struct DigestInput<'a> {
        owner_id: &'a str,
        query_sha256: &'a str,
        action: ResourceReviewBatchAction,
        items: &'a [ResourceReviewBatchPlanItem],
        created_at_unix_ms: u64,
    }

    resource_review_payload_sha256(&DigestInput {
        owner_id: &plan.owner_id,
        query_sha256: &plan.query_sha256,
        action: plan.action,
        items: &plan.items,
        created_at_unix_ms: plan.created_at_unix_ms,
    })
}

fn resource_review_batch_error_item(
    review_id: &str,
    failure: ResourceReviewError,
) -> ResourceReviewBatchExecutionItem {
    let (status, code) = match failure.kind() {
        ResourceReviewErrorKind::NotFound => (
            ResourceReviewBatchExecutionStatus::Conflict,
            "resource.review.not_found",
        ),
        ResourceReviewErrorKind::RevisionConflict | ResourceReviewErrorKind::StateConflict => (
            ResourceReviewBatchExecutionStatus::Conflict,
            "resource.review.batch_target_stale",
        ),
        ResourceReviewErrorKind::PermissionDenied => (
            ResourceReviewBatchExecutionStatus::Failed,
            "resource.review.permission_denied",
        ),
        ResourceReviewErrorKind::InvalidInput => (
            ResourceReviewBatchExecutionStatus::Failed,
            "resource.review.request_invalid",
        ),
        ResourceReviewErrorKind::StorageUnavailable => (
            ResourceReviewBatchExecutionStatus::Failed,
            "resource.review.storage_unavailable",
        ),
        ResourceReviewErrorKind::StorageIntegrity => (
            ResourceReviewBatchExecutionStatus::Failed,
            "resource.review.storage_integrity",
        ),
    };
    ResourceReviewBatchExecutionItem {
        review_id: review_id.to_owned(),
        status,
        header: None,
        code: Some(code.to_owned()),
    }
}

pub(crate) fn stage2_common_review_source_fence(
    session: &yichen_contracts::ResourceStage2Session,
) -> Result<String, ResourceReviewError> {
    resource_review_payload_sha256(&json!({
        "source": &session.source,
        "source_schema_manifest_sha256": &session.source_schema_manifest_sha256,
        "stage1_fact_context_sha256": &session.stage1_fact_context.context_sha256,
    }))
}

fn canonicalize_json(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys = map.keys().collect::<Vec<_>>();
            keys.sort_unstable();
            let mut canonical = serde_json::Map::new();
            for key in keys {
                canonical.insert(key.clone(), canonicalize_json(&map[key]));
            }
            Value::Object(canonical)
        }
        Value::Array(values) => Value::Array(values.iter().map(canonicalize_json).collect()),
        _ => value.clone(),
    }
}

const fn review_stage(value: ResourceReviewStage) -> &'static str {
    match value {
        ResourceReviewStage::Stage2 => "stage2",
        ResourceReviewStage::Stage3 => "stage3",
    }
}

fn parse_stage(value: &str) -> Result<ResourceReviewStage, ResourceReviewError> {
    match value {
        "stage2" => Ok(ResourceReviewStage::Stage2),
        "stage3" => Ok(ResourceReviewStage::Stage3),
        _ => Err(error(ResourceReviewErrorKind::StorageIntegrity)),
    }
}

const fn review_payload_kind(value: ResourceReviewPayloadKind) -> &'static str {
    match value {
        ResourceReviewPayloadKind::Stage2Information => "stage2_information",
        ResourceReviewPayloadKind::Stage3Corpus => "stage3_corpus",
    }
}

fn parse_payload_kind(value: &str) -> Result<ResourceReviewPayloadKind, ResourceReviewError> {
    match value {
        "stage2_information" => Ok(ResourceReviewPayloadKind::Stage2Information),
        "stage3_corpus" => Ok(ResourceReviewPayloadKind::Stage3Corpus),
        _ => Err(error(ResourceReviewErrorKind::StorageIntegrity)),
    }
}

const fn review_state(value: ResourceReviewState) -> &'static str {
    match value {
        ResourceReviewState::Pending => "pending",
        ResourceReviewState::Publishing => "publishing",
        ResourceReviewState::Published => "published",
        ResourceReviewState::Returned => "returned",
        ResourceReviewState::Rejected => "rejected",
        ResourceReviewState::Stale => "stale",
        ResourceReviewState::IntegrityBlocked => "integrity_blocked",
    }
}

fn parse_state(value: &str) -> Result<ResourceReviewState, ResourceReviewError> {
    match value {
        "pending" => Ok(ResourceReviewState::Pending),
        "publishing" => Ok(ResourceReviewState::Publishing),
        "published" => Ok(ResourceReviewState::Published),
        "returned" => Ok(ResourceReviewState::Returned),
        "rejected" => Ok(ResourceReviewState::Rejected),
        "stale" => Ok(ResourceReviewState::Stale),
        "integrity_blocked" => Ok(ResourceReviewState::IntegrityBlocked),
        _ => Err(error(ResourceReviewErrorKind::StorageIntegrity)),
    }
}

fn parse_event_kind(value: &str) -> Result<ResourceReviewEventKind, ResourceReviewError> {
    match value {
        "enqueued" => Ok(ResourceReviewEventKind::Enqueued),
        "claimed" => Ok(ResourceReviewEventKind::Claimed),
        "claim_released" => Ok(ResourceReviewEventKind::ClaimReleased),
        "draft_saved" => Ok(ResourceReviewEventKind::DraftSaved),
        "returned" => Ok(ResourceReviewEventKind::Returned),
        "rejected" => Ok(ResourceReviewEventKind::Rejected),
        "publication_claimed" => Ok(ResourceReviewEventKind::PublicationClaimed),
        "published" => Ok(ResourceReviewEventKind::Published),
        "stale" => Ok(ResourceReviewEventKind::Stale),
        _ => Err(error(ResourceReviewErrorKind::StorageIntegrity)),
    }
}

fn parse_anomaly_flag(value: &str) -> Result<ResourceReviewAnomalyFlag, ResourceReviewError> {
    match value {
        "missing_stage_payload" => Ok(ResourceReviewAnomalyFlag::MissingStagePayload),
        "candidate_digest_mismatch" => Ok(ResourceReviewAnomalyFlag::CandidateDigestMismatch),
        "source_fence_stale" => Ok(ResourceReviewAnomalyFlag::SourceFenceStale),
        "publication_receipt_missing" => Ok(ResourceReviewAnomalyFlag::PublicationReceiptMissing),
        "publication_receipt_mismatch" => Ok(ResourceReviewAnomalyFlag::PublicationReceiptMismatch),
        "legacy_unreconciled" => Ok(ResourceReviewAnomalyFlag::LegacyUnreconciled),
        _ => Err(error(ResourceReviewErrorKind::StorageIntegrity)),
    }
}

const fn review_anomaly_flag(value: ResourceReviewAnomalyFlag) -> &'static str {
    match value {
        ResourceReviewAnomalyFlag::MissingStagePayload => "missing_stage_payload",
        ResourceReviewAnomalyFlag::CandidateDigestMismatch => "candidate_digest_mismatch",
        ResourceReviewAnomalyFlag::SourceFenceStale => "source_fence_stale",
        ResourceReviewAnomalyFlag::PublicationReceiptMissing => "publication_receipt_missing",
        ResourceReviewAnomalyFlag::PublicationReceiptMismatch => "publication_receipt_mismatch",
        ResourceReviewAnomalyFlag::LegacyUnreconciled => "legacy_unreconciled",
    }
}

fn validate_owner_review(owner_id: &str, review_id: &str) -> Result<(), ResourceReviewError> {
    if invalid_id(owner_id) || invalid_id(review_id) {
        return Err(error(ResourceReviewErrorKind::InvalidInput));
    }
    parse_u64_id(review_id)?;
    Ok(())
}

fn invalid_id(value: &str) -> bool {
    value.trim().is_empty() || value.len() > 512 || value.chars().any(char::is_control)
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn parse_u64_id(value: &str) -> Result<u64, ResourceReviewError> {
    value
        .parse::<u64>()
        .ok()
        .filter(|parsed| *parsed > 0 && parsed.to_string() == value)
        .ok_or_else(|| error(ResourceReviewErrorKind::InvalidInput))
}

fn to_i64(value: u64) -> Result<i64, ResourceReviewError> {
    i64::try_from(value).map_err(|_| error(ResourceReviewErrorKind::InvalidInput))
}

fn from_i64(value: i64) -> Result<u64, ResourceReviewError> {
    u64::try_from(value).map_err(|_| error(ResourceReviewErrorKind::StorageIntegrity))
}

const fn error(kind: ResourceReviewErrorKind) -> ResourceReviewError {
    ResourceReviewError { kind }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn review_list_header(
        stage: ResourceReviewStage,
        item_id: Option<&str>,
    ) -> ResourceReviewHeader {
        let is_stage2 = stage == ResourceReviewStage::Stage2;
        ResourceReviewHeader {
            review_id: "1".to_owned(),
            owner_id: "owner-1".to_owned(),
            resource_id: 7,
            item_id: item_id.map(str::to_owned),
            stage,
            payload_kind: if is_stage2 {
                ResourceReviewPayloadKind::Stage2Information
            } else {
                ResourceReviewPayloadKind::Stage3Corpus
            },
            payload_ref: if is_stage2 { "2" } else { "pending-1" }.to_owned(),
            generation: 3,
            classification_id: is_stage2.then(|| "resource.text".to_owned()),
            pipeline_id: Some(
                if is_stage2 {
                    "stage2.text_review"
                } else {
                    "stage3.corpus"
                }
                .to_owned(),
            ),
            source_fence_sha256: "a".repeat(64),
            candidate_sha256: "b".repeat(64),
            state: ResourceReviewState::Pending,
            revision: 1,
            pending_revision: 1,
            draft_revision: 0,
            decision_revision: 0,
            publication_revision: 0,
            claimed_by: None,
            claim_expires_at_unix_ms: None,
            anomaly_flags: Vec::new(),
            created_at_unix_ms: 1,
            updated_at_unix_ms: 1,
        }
    }

    #[test]
    fn review_list_projection_keeps_stage2_stale_item_header() {
        let mut header = review_list_header(ResourceReviewStage::Stage2, Some("item-7-a"));
        header.state = ResourceReviewState::Stale;
        header.anomaly_flags = vec![ResourceReviewAnomalyFlag::SourceFenceStale];
        header.validate().expect("valid stale Stage 2 item header");

        let projection =
            project_resource_review_list_header(header, ResourceReviewListPayloadStatus::Valid);

        assert_eq!(projection.entry.item_id.as_deref(), Some("item-7-a"));
        assert_eq!(projection.entry.state, ResourceReviewState::Stale);
        assert_eq!(
            projection.entry.anomaly_flags,
            vec![ResourceReviewAnomalyFlag::SourceFenceStale]
        );
        assert_eq!(projection.diagnostic_code, None);
    }

    #[test]
    fn review_list_projection_keeps_stage3_integrity_blocked_package_header() {
        let mut header = review_list_header(ResourceReviewStage::Stage3, None);
        header.state = ResourceReviewState::IntegrityBlocked;
        header.anomaly_flags = vec![ResourceReviewAnomalyFlag::CandidateDigestMismatch];
        header
            .validate()
            .expect("valid integrity-blocked Stage 3 package header");

        let projection =
            project_resource_review_list_header(header, ResourceReviewListPayloadStatus::Valid);

        assert_eq!(projection.entry.item_id, None);
        assert_eq!(
            projection.entry.state,
            ResourceReviewState::IntegrityBlocked
        );
        assert_eq!(
            projection.entry.anomaly_flags,
            vec![ResourceReviewAnomalyFlag::CandidateDigestMismatch]
        );
        assert_eq!(projection.diagnostic_code, None);
    }

    #[test]
    fn review_list_projection_keeps_missing_or_invalid_item_headers_and_adds_diagnostics() {
        let mut second = review_list_header(ResourceReviewStage::Stage2, Some("item-7-b"));
        second.review_id = "2".to_owned();
        second.payload_ref = "3".to_owned();
        let projections = [
            (
                review_list_header(ResourceReviewStage::Stage2, Some("item-7-a")),
                ResourceReviewListPayloadStatus::Missing,
            ),
            (second, ResourceReviewListPayloadStatus::Invalid),
        ]
        .into_iter()
        .map(|(header, status)| project_resource_review_list_header(header, status))
        .collect::<Vec<_>>();

        assert_eq!(
            projections
                .iter()
                .filter_map(|projection| projection.entry.item_id.as_deref())
                .collect::<Vec<_>>(),
            vec!["item-7-a", "item-7-b"]
        );
        assert_eq!(
            projections
                .iter()
                .filter_map(|projection| projection.diagnostic_code)
                .collect::<Vec<_>>(),
            vec![
                "resource.review.stage_payload_missing",
                "resource.review.stage_payload_invalid"
            ]
        );
        assert!(
            projections
                .iter()
                .all(|projection| projection.entry.item_id.is_some())
        );
    }

    #[test]
    fn stage3_quarantine_cleanup_enqueue_persists_full_source_identity() {
        for required in [
            "owner_id, session_id, resource_id, generation, source_fence_sha256",
            "quarantine_id, attempt_count, not_before_unix_ms",
            "VALUES ($1, $2, $3, $4, $5, $6, 0, $7, $7, $7)",
        ] {
            assert!(ENQUEUE_STAGE3_ARTIFACT_CLEANUP_SQL.contains(required));
        }
        const { assert!(RESOURCE_STAGE3_START_RECEIPT_TTL_MS > 0) };
        for required in [
            "session_payload = $1",
            "expires_at_unix_ms = $2",
            "retired_at_unix_ms = $3",
            "owner_id = $4 AND command_key = $5",
            "session_id = $6",
        ] {
            assert!(RETIRE_STAGE3_START_RECEIPT_SQL.contains(required));
        }
    }

    #[test]
    fn canonical_digest_is_stable_for_object_key_order() {
        assert_eq!(
            resource_review_payload_sha256(&json!({"b": 2, "a": {"d": 4, "c": 3}})).expect("left"),
            resource_review_payload_sha256(&json!({"a": {"c": 3, "d": 4}, "b": 2})).expect("right")
        );
    }

    #[test]
    fn stored_state_and_payload_tokens_are_total() {
        for state in [
            ResourceReviewState::Pending,
            ResourceReviewState::Publishing,
            ResourceReviewState::Published,
            ResourceReviewState::Returned,
            ResourceReviewState::Rejected,
            ResourceReviewState::Stale,
            ResourceReviewState::IntegrityBlocked,
        ] {
            assert_eq!(parse_state(review_state(state)).expect("state"), state);
        }
        for kind in [
            ResourceReviewPayloadKind::Stage2Information,
            ResourceReviewPayloadKind::Stage3Corpus,
        ] {
            assert_eq!(
                parse_payload_kind(review_payload_kind(kind)).expect("kind"),
                kind
            );
        }
        for (token, kind) in [
            ("enqueued", ResourceReviewEventKind::Enqueued),
            ("claimed", ResourceReviewEventKind::Claimed),
            ("claim_released", ResourceReviewEventKind::ClaimReleased),
            ("draft_saved", ResourceReviewEventKind::DraftSaved),
            ("returned", ResourceReviewEventKind::Returned),
            ("rejected", ResourceReviewEventKind::Rejected),
            (
                "publication_claimed",
                ResourceReviewEventKind::PublicationClaimed,
            ),
            ("published", ResourceReviewEventKind::Published),
            ("stale", ResourceReviewEventKind::Stale),
        ] {
            assert_eq!(parse_event_kind(token).expect("event kind"), kind);
        }
        assert_eq!(
            parse_event_kind("unknown")
                .expect_err("unknown event must fail closed")
                .kind(),
            ResourceReviewErrorKind::StorageIntegrity
        );
    }

    #[test]
    fn source_fence_batch_stale_accepts_pending_and_published_audit_states() {
        assert!(resource_review_may_be_marked_stale(
            ResourceReviewState::Pending
        ));
        assert!(resource_review_may_be_marked_stale(
            ResourceReviewState::Publishing
        ));
        assert!(resource_review_may_be_marked_stale(
            ResourceReviewState::Published
        ));
        assert!(!resource_review_may_be_marked_stale(
            ResourceReviewState::Returned
        ));
    }

    #[test]
    fn event_page_order_rejects_cursor_or_revision_regression() {
        let event = |event_id: &str, created_at_unix_ms, review_revision, draft_revision| {
            ResourceReviewEvent {
                event_id: event_id.to_owned(),
                owner_id: "owner-1".to_owned(),
                review_id: "7".to_owned(),
                kind: ResourceReviewEventKind::DraftSaved,
                actor_id: "reviewer-1".to_owned(),
                from_state: Some(ResourceReviewState::Pending),
                to_state: Some(ResourceReviewState::Pending),
                review_revision,
                draft_revision,
                decision_revision: 0,
                publication_revision: 0,
                payload_sha256: Some("a".repeat(64)),
                payload: json!({}),
                created_at_unix_ms,
            }
        };
        let first = event("10", 100, 2, 1);
        let second = event("11", 100, 3, 2);
        validate_event_page_order(&[first.clone(), second.clone()]).expect("stable page");

        let reversed_cursor = event("9", 100, 3, 2);
        assert!(validate_event_page_order(&[first.clone(), reversed_cursor]).is_err());
        let regressed_revision = event("11", 101, 1, 2);
        assert!(validate_event_page_order(&[first, regressed_revision]).is_err());
    }

    #[test]
    fn mutations_require_the_current_actors_unexpired_claim() {
        let mut header = ResourceReviewHeader {
            review_id: "1".to_owned(),
            owner_id: "owner-1".to_owned(),
            resource_id: 1,
            item_id: Some("item-1".to_owned()),
            stage: ResourceReviewStage::Stage2,
            payload_kind: ResourceReviewPayloadKind::Stage2Information,
            payload_ref: "2".to_owned(),
            generation: 1,
            classification_id: Some("resource.text".to_owned()),
            pipeline_id: Some("stage2.text_review".to_owned()),
            source_fence_sha256: "a".repeat(64),
            candidate_sha256: "b".repeat(64),
            state: ResourceReviewState::Pending,
            revision: 2,
            pending_revision: 1,
            draft_revision: 0,
            decision_revision: 0,
            publication_revision: 0,
            claimed_by: Some("reviewer-1".to_owned()),
            claim_expires_at_unix_ms: Some(200),
            anomaly_flags: Vec::new(),
            created_at_unix_ms: 1,
            updated_at_unix_ms: 100,
        };

        assert!(active_claim_belongs_to_actor(&header, "reviewer-1", 150));
        assert!(!active_claim_belongs_to_actor(&header, "reviewer-2", 150));
        assert!(!active_claim_belongs_to_actor(&header, "reviewer-1", 200));
        header.claimed_by = None;
        header.claim_expires_at_unix_ms = None;
        assert!(!active_claim_belongs_to_actor(&header, "reviewer-1", 150));
    }

    #[test]
    fn owner_authorizer_allows_only_the_current_owner_for_every_capability() {
        for capability in [
            ResourceReviewMutationCapability::Claim,
            ResourceReviewMutationCapability::Release,
            ResourceReviewMutationCapability::Edit,
            ResourceReviewMutationCapability::Return,
            ResourceReviewMutationCapability::Reject,
            ResourceReviewMutationCapability::Publish,
            ResourceReviewMutationCapability::Reconcile,
            ResourceReviewMutationCapability::Admin,
            ResourceReviewMutationCapability::BatchPlan,
            ResourceReviewMutationCapability::BatchExecute,
        ] {
            authorize_resource_review_mutation(
                &OwnerResourceReviewAuthorizer,
                ResourceReviewAuthorizationContext {
                    owner_id: "owner-1",
                    actor_id: "owner-1",
                    capability,
                },
            )
            .expect("owner capability");
            assert_eq!(
                authorize_resource_review_mutation(
                    &OwnerResourceReviewAuthorizer,
                    ResourceReviewAuthorizationContext {
                        owner_id: "owner-1",
                        actor_id: "reviewer-2",
                        capability,
                    },
                )
                .expect_err("non-owner must fail closed")
                .kind(),
                ResourceReviewErrorKind::PermissionDenied
            );
        }
    }

    #[test]
    fn batch_plan_digest_binds_action_targets_and_every_revision_fence() {
        let item = ResourceReviewBatchPlanItem {
            review_id: "7".to_owned(),
            disposition: ResourceReviewBatchPlanDisposition::Ready,
            fence: Some(ResourceReviewBatchTargetFence {
                review_id: "7".to_owned(),
                review_revision: 3,
                pending_revision: 2,
                draft_revision: 1,
                decision_revision: 0,
                publication_revision: 0,
                source_fence_sha256: "a".repeat(64),
                candidate_sha256: "b".repeat(64),
            }),
            code: None,
        };
        let plan = ResourceReviewBatchPlan {
            plan_sha256: "0".repeat(64),
            owner_id: "owner-1".to_owned(),
            query_sha256: "c".repeat(64),
            action: ResourceReviewBatchAction::Claim {
                lease_duration_ms: 30_000,
            },
            items: vec![item],
            created_at_unix_ms: 100,
        };
        let original = resource_review_batch_plan_sha256(&plan).expect("plan digest");
        let mut tampered = plan;
        tampered.items[0]
            .fence
            .as_mut()
            .expect("ready fence")
            .draft_revision = 2;
        assert_ne!(
            resource_review_batch_plan_sha256(&tampered).expect("tampered digest"),
            original
        );
    }
}
