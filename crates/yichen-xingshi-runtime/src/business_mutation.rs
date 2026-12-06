use std::collections::{BTreeMap, BTreeSet};

use chrono::{NaiveDate, Utc};
use postgres::Transaction;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::canonical::{canonical_sha256, sha256_parts};
use crate::model::validate_hash;
use crate::organizer::validate_memory_id_or_alias;
use crate::store::{next_content_revision_token, runtime_identity_account_key};
use crate::{PostgresXingshiFormalStore, XingshiFormalError, XingshiFormalErrorKind};

mod relationship_delete;

const MAX_REASON_CHARS: usize = 512;
const MAX_SOURCE_REFS: usize = 128;
/// A human page must obtain a distinct, short-lived governance receipt before
/// it can submit one formal business mutation.  This is deliberately separate
/// from formal-memory maintenance: the two candidates have different durable
/// state machines and must never be replayable across each other.
pub const FORMAL_BUSINESS_SAVE_REAUTH_PURPOSE: &str = "business_privileged_save";
const FORMAL_BUSINESS_SAVE_PROPOSAL_PREFIX: &str = "bizsave:";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusinessMutationRequest {
    pub dataset: String,
    pub action: String,
    #[serde(default)]
    pub record_id: Option<String>,
    #[serde(default)]
    pub person_id: Option<String>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_modified_at_unix_ms: Option<u64>,
    #[serde(default)]
    pub payload: Option<Value>,
    pub reason: String,
    pub source_refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusinessMutationReceipt {
    pub dataset: String,
    pub action: String,
    pub disposition: String,
    pub record_id: String,
    pub person_id: Option<String>,
    pub revision: Option<u64>,
    pub mutation_id: String,
}

/// Host-owned save candidate.  The desktop creates this only after it has
/// derived the authenticated workspace and actor; neither value belongs in a
/// browser-provided payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalBusinessSaveRequest {
    pub workspace_id: String,
    pub actor_person_id: String,
    pub mutation_id: String,
    pub mutation: BusinessMutationRequest,
    pub now_unix_ms: u64,
}

/// A verified native governance receipt, projected into the runtime without
/// ever carrying a password or an identity signing key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedFormalBusinessSaveReauth {
    pub receipt_id: String,
    pub actor_person_id: String,
    pub proposal_id: String,
    pub candidate_sha256: String,
    pub purpose: String,
    pub decision: String,
    pub credential_revision: u64,
    pub issued_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
    #[serde(default)]
    pub authentication_source: crate::formal_memory_maintenance::PrivilegedReauthAuthenticationSource,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FormalBusinessSaveResult {
    pub receipt: BusinessMutationReceipt,
    pub candidate_sha256: String,
    pub reauth_receipt_id: String,
    #[serde(default)]
    pub authentication_source: crate::formal_memory_maintenance::PrivilegedReauthAuthenticationSource,
}

/// Produces the exact password-reauth binding for a native business save.
/// `now_unix_ms` is intentionally excluded: it controls receipt freshness,
/// not the candidate's business meaning.
pub fn formal_business_save_candidate_sha256(
    request: &FormalBusinessSaveRequest,
) -> Result<String, XingshiFormalError> {
    validate_formal_business_save_request(request)?;
    let mutation = normalize_business_mutation_request(&request.mutation);
    canonical_sha256(&serde_json::json!({
        "schema_version": 1,
        "workspace_id": request.workspace_id,
        "actor_person_id": request.actor_person_id,
        "mutation_id": request.mutation_id,
        "mutation": mutation,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EventPayload {
    summary: String,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    score: Option<i16>,
    occurred_week: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CognitionPayload {
    content: String,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    score: Option<i16>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    classification_basis: Option<String>,
    #[serde(default)]
    short_summary: Option<String>,
    #[serde(default)]
    domain: Option<String>,
    #[serde(default)]
    action_hint: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TemporaryKnowledgePayload {
    content: String,
    #[serde(default)]
    classification_basis: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RelationshipPatch {
    #[serde(default)]
    objective_identity_attributes: Option<BTreeMap<String, String>>,
    #[serde(default, deserialize_with = "present_string_list")]
    remove_objective_identity_attribute_keys: Option<Vec<String>>,
    #[serde(default)]
    channel_identities: Option<Vec<RelationshipChannelIdentityPatch>>,
    #[serde(default)]
    objective_relationships: Option<Vec<String>>,
    #[serde(default)]
    subjective_relationships: Option<Vec<String>>,
    #[serde(default)]
    subjective_affinity: Option<i16>,
    #[serde(default)]
    knowledge_and_experiences: Option<Vec<String>>,
    #[serde(default)]
    long_term_summary: Option<String>,
    #[serde(default)]
    temporary_notes: Option<String>,
    #[serde(default)]
    clear_temporary_notes: Option<bool>,
    #[serde(default)]
    occurred_week: Option<String>,
    /// Replaces the subject's complete directed outgoing person-edge list.
    /// Omitting the field preserves the current list; an explicit empty list
    /// clears only this subject's outgoing edges.
    #[serde(default)]
    person_relationships: Option<Vec<RelationshipPersonEdgePatch>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RelationshipPersonEdgePatch {
    target_person_id: String,
    relation_labels: Vec<String>,
    source_refs: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RelationshipChannelIdentityPatch {
    action: String,
    ingress_domain: String,
    stable_endpoint: String,
    channel_account_id: String,
    #[serde(default, deserialize_with = "present_string_list")]
    nicknames: Option<Vec<String>>,
    #[serde(default)]
    attributes: BTreeMap<String, Vec<String>>,
}

#[derive(Debug)]
struct RelationshipPayload {
    objective_identity_attributes: BTreeMap<String, String>,
    channel_identity_index: BTreeMap<String, String>,
    channel_identities: crate::ChannelIdentities,
    objective_relationships: Vec<String>,
    subjective_relationships: Vec<String>,
    subjective_affinity: i16,
    knowledge_and_experiences: Vec<String>,
    long_term_summary: String,
    temporary_notes: Option<String>,
    occurred_week: String,
    person_relationships: Option<Vec<RelationshipPersonEdgePatch>>,
}

struct ResolvedRelationshipPersonEdge {
    target_record_id: String,
    target_person_id: String,
    relation_labels: Vec<String>,
    source_refs: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OrganizationPayload {
    organization_kind: String,
    title: String,
    #[serde(default)]
    perception: Option<String>,
    #[serde(default)]
    member_notes: Option<String>,
    #[serde(default)]
    acquaintance_notes: Option<String>,
    #[serde(default)]
    memo: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MembershipPayload {
    person_record_id: String,
    #[serde(default)]
    relation_label: Option<String>,
    #[serde(default)]
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct JournalPayload {
    title: String,
    content: String,
    #[serde(default)]
    last_month_plan_review: Option<String>,
    #[serde(default)]
    new_month_plan: Option<String>,
    period_start: String,
    period_end: String,
}

impl PostgresXingshiFormalStore {
    /// Read one existing owner receipt by its original mutation ID. The
    /// request and before-image columns never cross this boundary.
    pub fn get_business_mutation_receipt(
        &self,
        workspace_id: &str,
        mutation_id: &str,
    ) -> Result<Option<BusinessMutationReceipt>, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        validate_identifier(mutation_id)?;
        let mut client = self.client()?;
        let row = client
            .query_opt(
                "SELECT result_json, before_revision, result_revision
                 FROM yichen_xingshi.business_mutation_receipts
                 WHERE workspace_id = $1 AND mutation_id = $2",
                &[&workspace_id, &mutation_id],
            )
            .map_err(database)?;
        row.map(|row| stored_business_mutation_receipt(&row, mutation_id))
            .transpose()
    }

    /// Commits a formal-business mutation only after a native, candidate-bound
    /// core-admin reauthentication receipt has been verified.  The existing
    /// `mutate_business` transaction continues to own idempotency and CAS; the
    /// page never receives that lower-level writer directly.
    pub fn save_business_with_reauth(
        &self,
        request: &FormalBusinessSaveRequest,
        reauth: &VerifiedFormalBusinessSaveReauth,
    ) -> Result<FormalBusinessSaveResult, XingshiFormalError> {
        let candidate_sha256 = formal_business_save_candidate_sha256(request)?;
        validate_formal_business_save_reauth(request, reauth, &candidate_sha256)?;
        let receipt = self.mutate_business(
            &request.workspace_id,
            &request.mutation_id,
            &request.mutation,
        )?;
        Ok(FormalBusinessSaveResult {
            receipt,
            candidate_sha256,
            reauth_receipt_id: reauth.receipt_id.clone(),
            authentication_source: reauth.authentication_source.clone(),
        })
    }

    pub fn mutate_business(
        &self,
        workspace_id: &str,
        mutation_id: &str,
        request: &BusinessMutationRequest,
    ) -> Result<BusinessMutationReceipt, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        validate_identifier(mutation_id)?;
        let normalized_request = normalize_business_mutation_request(request);
        let request = &normalized_request;
        validate_request(request)?;
        let request_sha256 = canonical_sha256(request)?;
        let request_json = serde_json::to_value(request).map_err(|_| integrity())?;
        let now = Utc::now().timestamp_millis();
        if now <= 0 {
            return Err(integrity());
        }

        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(database)?;
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
                &[&format!("xingshi-business-mutation:{workspace_id}")],
            )
            .map_err(database)?;

        if let Some(row) = transaction
            .query_opt(
                "SELECT request_sha256, result_json, before_revision, result_revision
                 FROM yichen_xingshi.business_mutation_receipts
                 WHERE workspace_id = $1 AND mutation_id = $2",
                &[&workspace_id, &mutation_id],
            )
            .map_err(database)?
        {
            if row.get::<_, String>("request_sha256") != request_sha256 {
                return Err(kind(XingshiFormalErrorKind::Conflict));
            }
            let receipt = stored_business_mutation_receipt(&row, mutation_id)?;
            transaction.commit().map_err(database)?;
            return Ok(receipt);
        }

        let outcome = match request.dataset.as_str() {
            "event_records" => {
                mutate_event(&mut transaction, workspace_id, mutation_id, request, now)?
            }
            "cognition_records" => {
                mutate_cognition(&mut transaction, workspace_id, mutation_id, request, now)?
            }
            "temporary_knowledge" => mutate_temporary_knowledge(
                &mut transaction,
                workspace_id,
                mutation_id,
                request,
                now,
            )?,
            "relationship_records" => {
                mutate_relationship(&mut transaction, workspace_id, mutation_id, request, now)?
            }
            "social_organizations" => {
                mutate_organization(&mut transaction, workspace_id, mutation_id, request, now)?
            }
            "weekly_journals" | "monthly_journals" | "yearly_journals" => {
                mutate_journal(&mut transaction, workspace_id, mutation_id, request, now)?
            }
            _ => return Err(invalid()),
        };
        let result_json = serde_json::to_value(&outcome.receipt).map_err(|_| integrity())?;
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.business_mutation_receipts
                    (workspace_id, mutation_id, request_sha256, dataset, action,
                     record_id, disposition, before_revision, result_revision,
                     request_json, before_row_json, result_json, created_at_unix_ms)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9,
                         ($10::text)::jsonb, ($11::text)::jsonb,
                         ($12::text)::jsonb, $13)",
                &[
                    &workspace_id,
                    &mutation_id,
                    &request_sha256,
                    &request.dataset,
                    &request.action,
                    &outcome.receipt.record_id,
                    &outcome.receipt.disposition,
                    &outcome.before_revision,
                    &outcome.result_revision,
                    &json_text(&request_json)?,
                    &outcome.before_row.as_ref().map(json_text).transpose()?,
                    &json_text(&result_json)?,
                    &now,
                ],
            )
            .map_err(database)?;
        let receipt = project_business_mutation_effect(
            outcome.receipt,
            outcome.before_revision,
            outcome.result_revision,
        )?;
        transaction.commit().map_err(database)?;
        Ok(receipt)
    }
}

fn stored_business_mutation_receipt(
    row: &postgres::Row,
    mutation_id: &str,
) -> Result<BusinessMutationReceipt, XingshiFormalError> {
    project_business_mutation_effect(
        decode_business_mutation_receipt(row.get("result_json"), mutation_id)?,
        row.get("before_revision"),
        row.get("result_revision"),
    )
}

fn project_business_mutation_effect(
    mut receipt: BusinessMutationReceipt,
    before_revision: Option<i64>,
    result_revision: Option<i64>,
) -> Result<BusinessMutationReceipt, XingshiFormalError> {
    // Preserve the persisted accepted-update class. Equal revisions record the
    // no-effect outcome without extending the durable SQL or JSON formats.
    if no_effect_operation_disposition(&receipt.dataset, &receipt.action)
        == Some(receipt.disposition.as_str())
        && before_revision == result_revision
        && let Some(revision) = before_revision
    {
        let revision = u64::try_from(revision).map_err(|_| integrity())?;
        if revision == 0 || receipt.revision.is_none_or(|token| token < revision)
            || (receipt.dataset == "relationship_records") != receipt.person_id.is_some()
        {
            return Err(integrity());
        }
        receipt.disposition = "unchanged".to_owned();
    }
    Ok(receipt)
}

fn decode_business_mutation_receipt(
    value: Value,
    expected_mutation_id: &str,
) -> Result<BusinessMutationReceipt, XingshiFormalError> {
    let receipt: BusinessMutationReceipt =
        serde_json::from_value(value).map_err(|_| integrity())?;
    if receipt.mutation_id != expected_mutation_id {
        return Err(integrity());
    }
    validate_identifier(&receipt.record_id).map_err(|_| integrity())?;
    if !matches!(
        (receipt.action.as_str(), receipt.disposition.as_str()),
        ("create", "created") | ("update", "updated") | ("delete", "deleted")
            | ("retire", "retired") | ("membership_attach", "membership_attached")
            | ("membership_update", "membership_updated") | ("membership_detach", "membership_detached")
    ) || !matches!(
        receipt.dataset.as_str(),
        "event_records" | "cognition_records" | "temporary_knowledge"
            | "relationship_records" | "social_organizations"
            | "weekly_journals" | "monthly_journals" | "yearly_journals"
    ) {
        return Err(integrity());
    }
    if (receipt.action == "retire" && receipt.dataset != "cognition_records")
        || (receipt.action.starts_with("membership_") && receipt.dataset != "social_organizations")
        || (receipt.action == "delete" && receipt.dataset == "cognition_records")
    {
        return Err(integrity());
    }
    if receipt.action == "delete" && receipt.dataset == "relationship_records" {
        validate_identifier(receipt.person_id.as_deref().ok_or_else(integrity)?)
            .map_err(|_| integrity())?;
        if receipt.revision.is_some() {
            return Err(integrity());
        }
    }
    Ok(receipt)
}

fn normalize_business_mutation_request(
    request: &BusinessMutationRequest,
) -> BusinessMutationRequest {
    let mut normalized = request.clone();
    normalized.reason = normalized.reason.trim().to_owned();
    normalized.source_refs.sort();
    normalized
}

fn validate_formal_business_save_request(
    request: &FormalBusinessSaveRequest,
) -> Result<(), XingshiFormalError> {
    validate_identifier(&request.workspace_id)?;
    validate_identifier(&request.actor_person_id)?;
    validate_identifier(&request.mutation_id)?;
    if request.now_unix_ms == 0 {
        return Err(invalid());
    }
    validate_request(&normalize_business_mutation_request(&request.mutation))
}

fn validate_formal_business_save_reauth(
    request: &FormalBusinessSaveRequest,
    reauth: &VerifiedFormalBusinessSaveReauth,
    candidate_sha256: &str,
) -> Result<(), XingshiFormalError> {
    reauth.authentication_source.validate_for(&request.workspace_id,
        reauth.issued_at_unix_ms, reauth.expires_at_unix_ms, request.now_unix_ms)?;
    validate_identifier(&reauth.receipt_id)?;
    validate_identifier(&reauth.actor_person_id)?;
    validate_identifier(&reauth.proposal_id)?;
    validate_hash(&reauth.candidate_sha256)?;
    let expected_proposal = format!(
        "{FORMAL_BUSINESS_SAVE_PROPOSAL_PREFIX}{}",
        &candidate_sha256[..32]
    );
    if reauth.actor_person_id != request.actor_person_id
        || reauth.candidate_sha256 != candidate_sha256
        || reauth.proposal_id != expected_proposal
        || reauth.purpose != FORMAL_BUSINESS_SAVE_REAUTH_PURPOSE
        || reauth.decision != "yes"
        || reauth.credential_revision == 0
        || reauth.issued_at_unix_ms == 0
        || reauth.issued_at_unix_ms > request.now_unix_ms
        || reauth.expires_at_unix_ms < request.now_unix_ms
        || reauth.expires_at_unix_ms <= reauth.issued_at_unix_ms
    {
        return Err(invalid());
    }
    Ok(())
}

struct MutationOutcome {
    receipt: BusinessMutationReceipt,
    before_revision: Option<i64>,
    result_revision: Option<i64>,
    before_row: Option<Value>,
}

fn mutate_event(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    mutation_id: &str,
    request: &BusinessMutationRequest,
    now: i64,
) -> Result<MutationOutcome, XingshiFormalError> {
    if request.action == "create" {
        let payload: EventPayload = payload(request)?;
        validate_event(&payload)?;
        let record_id = direct_id("event", workspace_id, mutation_id);
        let refs = json_text(&request.source_refs)?;
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.event_records
                (workspace_id, record_id, summary, notes, score, occurred_week,
                 source_refs_json, origin_run_id, origin_step_id, origin_item_index,
                 revision, created_at_unix_ms, updated_at_unix_ms,
                 start_memory_ref, cutoff_date, experienced_start_unix_ms,
                 experienced_end_unix_ms)
             VALUES ($1, $2, $3, $4, $5, $6, ($7::text)::jsonb,
                     NULL, NULL, NULL, $8, $8, $8, NULL, NULL, NULL, NULL)",
                &[
                    &workspace_id,
                    &record_id,
                    &payload.summary,
                    &payload.notes,
                    &payload.score,
                    &payload.occurred_week,
                    &refs,
                    &now,
                ],
            )
            .map_err(database)?;
        return Ok(outcome(
            request,
            mutation_id,
            record_id,
            "created",
            None,
            Some(now),
            None,
        ));
    }
    let record_id = target_id(request)?;
    let row = lock_row(
        transaction,
        "event_records",
        "record_id",
        workspace_id,
        record_id,
    )?;
    let revision = row_revision(&row)?;
    require_content_identity(request, &row)?;
    if request.action == "delete" {
        transaction.execute(
            "DELETE FROM yichen_xingshi.event_records WHERE workspace_id = $1 AND record_id = $2 AND revision = $3",
            &[&workspace_id, &record_id, &revision],
        ).map_err(database)?;
        return Ok(outcome(
            request,
            mutation_id,
            record_id.to_owned(),
            "deleted",
            Some(revision),
            None,
            Some(row),
        ));
    }
    let (payload, clear_fields): (EventPayload, _) = payload_with_clear_fields(request)?;
    validate_event(&payload)?;
    let optional = [
        ("notes", "notes", serde_json::json!(payload.notes)),
        ("score", "score", serde_json::json!(payload.score)),
    ];
    let clears = validate_clear_fields(clear_fields.as_deref(), &optional)?;
    if business_fields_match(&row, serde_json::json!({
        "summary": payload.summary,
        "occurred_week": payload.occurred_week,
        "source_refs_json": request.source_refs,
    })) && nullable_business_fields_match(&row, &optional, &clears) {
        return no_effect_outcome(request, mutation_id, record_id, &row);
    }
    let next = next_row_content_token(&row, now)?;
    transaction
        .execute(
            "UPDATE yichen_xingshi.event_records SET summary=$4,
             notes=CASE WHEN 'notes'=ANY($11::text[]) THEN NULL ELSE COALESCE($5, notes) END,
             score=CASE WHEN 'score'=ANY($11::text[]) THEN NULL ELSE COALESCE($6, score) END,
             occurred_week=$7, source_refs_json=($8::text)::jsonb,
             revision=$9, updated_at_unix_ms=$10
         WHERE workspace_id=$1 AND record_id=$2 AND revision=$3",
            &[
                &workspace_id,
                &record_id,
                &revision,
                &payload.summary,
                &payload.notes,
                &payload.score,
                &payload.occurred_week,
                &json_text(&request.source_refs)?,
                &next,
                &now,
                &clears,
            ],
        )
        .map_err(database)?;
    Ok(outcome(
        request,
        mutation_id,
        record_id.to_owned(),
        "updated",
        Some(revision),
        Some(next),
        Some(row),
    ))
}

fn mutate_cognition(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    mutation_id: &str,
    request: &BusinessMutationRequest,
    now: i64,
) -> Result<MutationOutcome, XingshiFormalError> {
    if request.action == "create" {
        let payload: CognitionPayload = payload(request)?;
        validate_cognition(&payload)?;
        let record_id = direct_id("cognition", workspace_id, mutation_id);
        let tags = payload.tags.as_ref().map(json_text).transpose()?;
        let refs = json_text(&request.source_refs)?;
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.cognition_records
                (workspace_id,cognition_id,content,notes,score,tags_json,source_refs_json,
                 classification_basis,short_summary,domain,action_hint,revision,
                 created_at_unix_ms,updated_at_unix_ms)
             VALUES($1,$2,$3,$4,$5,($6::text)::jsonb,($7::text)::jsonb,$8,$9,$10,$11,$12,$12,$12)",
                &[
                    &workspace_id,
                    &record_id,
                    &payload.content,
                    &payload.notes,
                    &payload.score,
                    &tags,
                    &refs,
                    &payload.classification_basis,
                    &payload.short_summary,
                    &payload.domain,
                    &payload.action_hint,
                    &now,
                ],
            )
            .map_err(database)?;
        upsert_fast_map_from_cognition(transaction, workspace_id, &record_id, now, now)?;
        advance_cognition_epoch(transaction, workspace_id, now)?;
        return Ok(outcome(
            request,
            mutation_id,
            record_id,
            "created",
            None,
            Some(now),
            None,
        ));
    }
    let record_id = target_id(request)?;
    let row = lock_row(
        transaction,
        "cognition_records",
        "cognition_id",
        workspace_id,
        record_id,
    )?;
    let revision = row_revision(&row)?;
    require_content_identity(request, &row)?;
    if request.action == "retire" {
        transaction.execute("DELETE FROM yichen_xingshi.cognition_fast_map WHERE workspace_id=$1 AND cognition_id=$2", &[&workspace_id,&record_id]).map_err(database)?;
        transaction.execute("DELETE FROM yichen_xingshi.cognition_records WHERE workspace_id=$1 AND cognition_id=$2 AND revision=$3", &[&workspace_id,&record_id,&revision]).map_err(database)?;
        advance_cognition_epoch(transaction, workspace_id, now)?;
        return Ok(outcome(
            request,
            mutation_id,
            record_id.to_owned(),
            "retired",
            Some(revision),
            None,
            Some(row),
        ));
    }
    let (payload, clear_fields): (CognitionPayload, _) = payload_with_clear_fields(request)?;
    validate_cognition(&payload)?;
    let optional = [
        ("notes", "notes", serde_json::json!(payload.notes)),
        ("score", "score", serde_json::json!(payload.score)),
        ("tags", "tags_json", serde_json::json!(payload.tags)),
        ("classification_basis", "classification_basis", serde_json::json!(payload.classification_basis)),
        ("short_summary", "short_summary", serde_json::json!(payload.short_summary)),
        ("domain", "domain", serde_json::json!(payload.domain)),
        ("action_hint", "action_hint", serde_json::json!(payload.action_hint)),
    ];
    let clears = validate_clear_fields(clear_fields.as_deref(), &optional)?;
    if business_fields_match(&row, serde_json::json!({
        "content": payload.content,
        "source_refs_json": request.source_refs,
    })) && nullable_business_fields_match(&row, &optional, &clears)
        && cognition_fast_map_current(transaction, workspace_id, record_id)?
    {
        return no_effect_outcome(request, mutation_id, record_id, &row);
    }
    let tags = payload.tags.as_ref().map(json_text).transpose()?;
    let next = next_row_content_token(&row, now)?;
    transaction
        .execute(
            "UPDATE yichen_xingshi.cognition_records SET content=$4,
             notes=CASE WHEN 'notes'=ANY($15::text[]) THEN NULL ELSE COALESCE($5, notes) END,
             score=CASE WHEN 'score'=ANY($15::text[]) THEN NULL ELSE COALESCE($6, score) END,
             tags_json=CASE WHEN 'tags'=ANY($15::text[]) THEN NULL ELSE COALESCE(($7::text)::jsonb, tags_json) END,
             source_refs_json=($8::text)::jsonb,
             classification_basis=CASE WHEN 'classification_basis'=ANY($15::text[]) THEN NULL ELSE COALESCE($9, classification_basis) END,
             short_summary=CASE WHEN 'short_summary'=ANY($15::text[]) THEN NULL ELSE COALESCE($10, short_summary) END,
             domain=CASE WHEN 'domain'=ANY($15::text[]) THEN NULL ELSE COALESCE($11, domain) END,
             action_hint=CASE WHEN 'action_hint'=ANY($15::text[]) THEN NULL ELSE COALESCE($12, action_hint) END,
             revision=$13,updated_at_unix_ms=$14
         WHERE workspace_id=$1 AND cognition_id=$2 AND revision=$3",
            &[
                &workspace_id,
                &record_id,
                &revision,
                &payload.content,
                &payload.notes,
                &payload.score,
                &tags,
                &json_text(&request.source_refs)?,
                &payload.classification_basis,
                &payload.short_summary,
                &payload.domain,
                &payload.action_hint,
                &next,
                &now,
                &clears,
            ],
        )
        .map_err(database)?;
    upsert_fast_map_from_cognition(transaction, workspace_id, record_id, next, now)?;
    advance_cognition_epoch(transaction, workspace_id, now)?;
    Ok(outcome(
        request,
        mutation_id,
        record_id.to_owned(),
        "updated",
        Some(revision),
        Some(next),
        Some(row),
    ))
}

fn mutate_temporary_knowledge(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    mutation_id: &str,
    request: &BusinessMutationRequest,
    now: i64,
) -> Result<MutationOutcome, XingshiFormalError> {
    if request.action == "create" {
        let payload: TemporaryKnowledgePayload = payload(request)?;
        validate_temporary(&payload)?;
        let record_id = direct_id("knowledge", workspace_id, mutation_id);
        let lease = format!(
            "direct:{}",
            &sha256_parts(&[workspace_id, mutation_id])[..40]
        );
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.temporary_knowledge_records
                (workspace_id,knowledge_id,content,classification_basis,notes,tags_json,
                 source_refs_json,recorded_at_unix_ms,write_lease_id,created_at_unix_ms,
                 revision,updated_at_unix_ms)
             VALUES($1,$2,$3,$4,$5,($6::text)::jsonb,($7::text)::jsonb,$8,$9,$8,$8,$8)",
                &[
                    &workspace_id,
                    &record_id,
                    &payload.content,
                    &payload.classification_basis,
                    &payload.notes,
                    &payload.tags.as_ref().map(json_text).transpose()?,
                    &json_text(&request.source_refs)?,
                    &now,
                    &lease,
                ],
            )
            .map_err(database)?;
        return Ok(outcome(
            request,
            mutation_id,
            record_id,
            "created",
            None,
            Some(now),
            None,
        ));
    }
    let record_id = target_id(request)?;
    let row = lock_row(
        transaction,
        "temporary_knowledge_records",
        "knowledge_id",
        workspace_id,
        record_id,
    )?;
    let revision = row_revision(&row)?;
    require_content_identity(request, &row)?;
    if request.action == "delete" {
        transaction.execute("DELETE FROM yichen_xingshi.temporary_knowledge_records WHERE workspace_id=$1 AND knowledge_id=$2 AND revision=$3", &[&workspace_id,&record_id,&revision]).map_err(database)?;
        return Ok(outcome(
            request,
            mutation_id,
            record_id.to_owned(),
            "deleted",
            Some(revision),
            None,
            Some(row),
        ));
    }
    let (payload, clear_fields): (TemporaryKnowledgePayload, _) = payload_with_clear_fields(request)?;
    validate_temporary(&payload)?;
    let optional = [
        ("classification_basis", "classification_basis", serde_json::json!(payload.classification_basis)),
        ("notes", "notes", serde_json::json!(payload.notes)),
        ("tags", "tags_json", serde_json::json!(payload.tags)),
    ];
    let clears = validate_clear_fields(clear_fields.as_deref(), &optional)?;
    if business_fields_match(&row, serde_json::json!({
        "content": payload.content,
        "source_refs_json": request.source_refs,
    })) && nullable_business_fields_match(&row, &optional, &clears) {
        return no_effect_outcome(request, mutation_id, record_id, &row);
    }
    let next = next_row_content_token(&row, now)?;
    transaction
        .execute(
            "UPDATE yichen_xingshi.temporary_knowledge_records SET content=$4,
             classification_basis=CASE WHEN 'classification_basis'=ANY($11::text[]) THEN NULL ELSE COALESCE($5, classification_basis) END,
             notes=CASE WHEN 'notes'=ANY($11::text[]) THEN NULL ELSE COALESCE($6, notes) END,
             tags_json=CASE WHEN 'tags'=ANY($11::text[]) THEN NULL ELSE COALESCE(($7::text)::jsonb, tags_json) END,
             source_refs_json=($8::text)::jsonb,
             revision=$9,updated_at_unix_ms=$10
         WHERE workspace_id=$1 AND knowledge_id=$2 AND revision=$3",
            &[
                &workspace_id,
                &record_id,
                &revision,
                &payload.content,
                &payload.classification_basis,
                &payload.notes,
                &payload.tags.as_ref().map(json_text).transpose()?,
                &json_text(&request.source_refs)?,
                &next,
                &now,
                &clears,
            ],
        )
        .map_err(database)?;
    Ok(outcome(
        request,
        mutation_id,
        record_id.to_owned(),
        "updated",
        Some(revision),
        Some(next),
        Some(row),
    ))
}

fn mutate_relationship(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    mutation_id: &str,
    request: &BusinessMutationRequest,
    now: i64,
) -> Result<MutationOutcome, XingshiFormalError> {
    if request.action == "create" {
        return create_relationship(transaction, workspace_id, mutation_id, request, now);
    }
    if request.action == "delete" {
        return relationship_delete::delete_relationship(
            transaction, workspace_id, mutation_id, request, now,
        );
    }
    let person_id = request.person_id.as_deref().ok_or_else(invalid)?;
    let row = lock_row(
        transaction,
        "relationship_records",
        "person_id",
        workspace_id,
        person_id,
    )?;
    let record_id = row
        .get("record_id")
        .and_then(Value::as_str)
        .ok_or_else(integrity)?
        .to_owned();
    let stored_person_id = row
        .get("person_id")
        .and_then(Value::as_str)
        .ok_or_else(integrity)?
        .to_owned();
    if stored_person_id != person_id {
        return Err(integrity());
    }
    let revision = row_revision(&row)?;
    require_content_identity(request, &row)?;
    crate::self_identity::validate_current_row(workspace_id, &stored_person_id, &row)?;
    crate::self_identity::validate_update_patch(
        &stored_person_id,
        request.payload.as_ref().ok_or_else(invalid)?,
    )?;
    let patch: RelationshipPatch = payload(request)?;
    let payload = merge_relationship_patch(&row, patch)?;
    validate_relationship(&payload)?;
    validate_relationship_channel_bindings(
        transaction,
        workspace_id,
        &record_id,
        &stored_person_id,
        &payload.channel_identity_index,
        &payload.channel_identities,
    )?;
    let resolved_person_relationships = payload
        .person_relationships
        .as_deref()
        .map(|edges| {
            resolve_direct_relationship_person_edges(transaction, workspace_id, &record_id, edges)
        })
        .transpose()?;
    let person_relationships = resolved_person_relationships
        .as_deref()
        .map(relationship_person_edges_value);
    if relationship_content_matches(&row, &payload, person_relationships.as_ref())
        && relationship_channel_bindings_current(
            transaction, workspace_id, &record_id, &stored_person_id,
            payload.channel_identity_index.len(),
        )?
        && (person_relationships.is_none() || relationship_person_edges_current(
            transaction, workspace_id, &record_id,
        )?)
    {
        return no_effect_outcome(request, mutation_id, &record_id, &row);
    }

    let next = next_row_content_token(&row, now)?;
    let affected = transaction
        .execute(
            "UPDATE yichen_xingshi.relationship_records SET
             objective_identity_attributes_json=($4::text)::jsonb,
             channel_identity_index_json=($5::text)::jsonb,
             channel_identities_json=($16::text)::jsonb,
             objective_relationships_json=($6::text)::jsonb,
             subjective_relationships_json=($7::text)::jsonb,subjective_affinity=$8,
             knowledge_and_experiences_json=($9::text)::jsonb,long_term_summary=$10,
             temporary_notes=$11,occurred_week=$12,
             person_relationships_json=CASE WHEN $13::text IS NULL
                 THEN person_relationships_json ELSE ($13::text)::jsonb END,
             revision=$14,updated_at_unix_ms=$15
         WHERE workspace_id=$1 AND record_id=$2 AND revision=$3",
            &[
                &workspace_id,
                &record_id,
                &revision,
                &json_text(&payload.objective_identity_attributes)?,
                &json_text(&payload.channel_identity_index)?,
                &json_text(&payload.objective_relationships)?,
                &json_text(&payload.subjective_relationships)?,
                &payload.subjective_affinity,
                &json_text(&payload.knowledge_and_experiences)?,
                &payload.long_term_summary,
                &payload.temporary_notes,
                &payload.occurred_week,
                &person_relationships.as_ref().map(json_text).transpose()?,
                &next,
                &now,
                &json_text(&payload.channel_identities)?,
            ],
        )
        .map_err(database)?;
    if affected != 1 {
        return Err(integrity());
    }
    synchronize_relationship_channel_bindings(
        transaction,
        workspace_id,
        &record_id,
        &stored_person_id,
        &payload.channel_identity_index,
        now,
    )?;
    if let Some(edges) = resolved_person_relationships.as_deref() {
        synchronize_direct_relationship_person_edges(
            transaction,
            workspace_id,
            &record_id,
            mutation_id,
            edges,
            now,
        )?;
    }
    Ok(outcome(
        request,
        mutation_id,
        record_id,
        "updated",
        Some(revision),
        Some(next),
        Some(row),
    ))
}

fn mutate_organization(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    mutation_id: &str,
    request: &BusinessMutationRequest,
    now: i64,
) -> Result<MutationOutcome, XingshiFormalError> {
    if request.action == "create" {
        let payload: OrganizationPayload = payload(request)?;
        validate_organization(&payload)?;
        let record_id = direct_id("organization", workspace_id, mutation_id);
        let tags = payload.tags.as_ref().map(json_text).transpose()?;
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.social_organizations
                (workspace_id,organization_id,organization_kind,title,perception,member_notes,
                 acquaintance_notes,memo,tags_json,source_refs_json,revision,
                 created_at_unix_ms,updated_at_unix_ms)
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,($9::text)::jsonb,($10::text)::jsonb,$11,$11,$11)",
                &[
                    &workspace_id,
                    &record_id,
                    &payload.organization_kind,
                    &payload.title,
                    &payload.perception,
                    &payload.member_notes,
                    &payload.acquaintance_notes,
                    &payload.memo,
                    &tags,
                    &json_text(&request.source_refs)?,
                    &now,
                ],
            )
            .map_err(database)?;
        return Ok(outcome(
            request,
            mutation_id,
            record_id,
            "created",
            None,
            Some(now),
            None,
        ));
    }
    let record_id = target_id(request)?;
    let row = lock_row(
        transaction,
        "social_organizations",
        "organization_id",
        workspace_id,
        record_id,
    )?;
    let revision = row_revision(&row)?;
    require_content_identity(request, &row)?;
    if request.action == "delete" {
        let member_count: i64 = transaction.query_one(
            "SELECT count(*) FROM yichen_xingshi.social_organization_memberships
             WHERE workspace_id=$1 AND organization_id=$2",
            &[&workspace_id, &record_id],
        ).map_err(database)?.get(0);
        if let Some(code) = organization_delete_denial(Some(member_count as u64)) {
            return Err(XingshiFormalError::with_diagnostic_code(
                XingshiFormalErrorKind::InvalidTransition, code,
            ));
        }
        transaction.execute("DELETE FROM yichen_xingshi.social_organizations WHERE workspace_id=$1 AND organization_id=$2 AND revision=$3", &[&workspace_id,&record_id,&revision]).map_err(database)?;
        return Ok(outcome(
            request,
            mutation_id,
            record_id.to_owned(),
            "deleted",
            Some(revision),
            None,
            Some(row),
        ));
    }
    if request.action == "update" {
        let (payload, clear_fields): (OrganizationPayload, _) =
            payload_with_clear_fields(request)?;
        validate_organization(&payload)?;
        let optional = [
            ("perception", "perception", serde_json::json!(payload.perception)),
            ("member_notes", "member_notes", serde_json::json!(payload.member_notes)),
            ("acquaintance_notes", "acquaintance_notes", serde_json::json!(payload.acquaintance_notes)),
            ("memo", "memo", serde_json::json!(payload.memo)),
            ("tags", "tags_json", serde_json::json!(payload.tags)),
        ];
        let clears = validate_clear_fields(clear_fields.as_deref(), &optional)?;
        if business_fields_match(&row, serde_json::json!({
            "organization_kind": payload.organization_kind,
            "title": payload.title,
            "source_refs_json": request.source_refs,
        })) && nullable_business_fields_match(&row, &optional, &clears) {
            return no_effect_outcome(request, mutation_id, record_id, &row);
        }
        let tags = payload.tags.as_ref().map(json_text).transpose()?;
        let next = next_row_content_token(&row, now)?;
        transaction
            .execute(
                "UPDATE yichen_xingshi.social_organizations SET organization_kind=$4,title=$5,
                 perception=CASE WHEN 'perception'=ANY($14::text[]) THEN NULL ELSE COALESCE($6, perception) END,
                 member_notes=CASE WHEN 'member_notes'=ANY($14::text[]) THEN NULL ELSE COALESCE($7, member_notes) END,
                 acquaintance_notes=CASE WHEN 'acquaintance_notes'=ANY($14::text[]) THEN NULL ELSE COALESCE($8, acquaintance_notes) END,
                 memo=CASE WHEN 'memo'=ANY($14::text[]) THEN NULL ELSE COALESCE($9, memo) END,
                 tags_json=CASE WHEN 'tags'=ANY($14::text[]) THEN NULL ELSE COALESCE(($10::text)::jsonb, tags_json) END,
                 source_refs_json=($11::text)::jsonb,
                 revision=$12,updated_at_unix_ms=$13
             WHERE workspace_id=$1 AND organization_id=$2 AND revision=$3",
                &[
                    &workspace_id,
                    &record_id,
                    &revision,
                    &payload.organization_kind,
                    &payload.title,
                    &payload.perception,
                    &payload.member_notes,
                    &payload.acquaintance_notes,
                    &payload.memo,
                    &tags,
                    &json_text(&request.source_refs)?,
                    &next,
                    &now,
                    &clears,
                ],
            )
            .map_err(database)?;
        return Ok(outcome(
            request,
            mutation_id,
            record_id.to_owned(),
            "updated",
            Some(revision),
            Some(next),
            Some(row),
        ));
    }
    let (payload, clear_fields): (MembershipPayload, _) = if request.action == "membership_update" {
        payload_with_clear_fields(request)?
    } else {
        (payload(request)?, None)
    };
    let optional = [("notes", "notes", serde_json::json!(payload.notes))];
    let clears = validate_clear_fields(clear_fields.as_deref(), &optional)?;
    validate_membership(&payload, &request.action, !clears.is_empty())?;
    let before_membership: Option<Value> = transaction.query_opt(
        "SELECT to_jsonb(membership) FROM yichen_xingshi.social_organization_memberships membership
         WHERE workspace_id=$1 AND organization_id=$2 AND person_record_id=$3 FOR UPDATE",
        &[&workspace_id, &record_id, &payload.person_record_id],
    ).map_err(database)?.map(|row| row.get(0));
    if request.action == "membership_update" {
        let existing = before_membership.as_ref()
            .ok_or_else(|| kind(XingshiFormalErrorKind::NotFound))?;
        if business_fields_match(existing, serde_json::json!({
            "source_refs_json": request.source_refs,
        })) && nullable_business_fields_match(existing, &optional, &clears)
            && payload.relation_label.as_deref().is_none_or(|label| {
                existing.get("relation_label").and_then(Value::as_str) == Some(label)
            })
        {
            return no_effect_outcome(request, mutation_id, record_id, &row);
        }
    }
    let next = next_row_content_token(&row, now)?;
    match request.action.as_str() {
        "membership_attach" => {
            let person_exists: bool = transaction.query_one(
                "SELECT EXISTS(SELECT 1 FROM yichen_xingshi.relationship_records WHERE workspace_id=$1 AND record_id=$2)",
                &[&workspace_id,&payload.person_record_id]
            ).map_err(database)?.get(0);
            if !person_exists {
                return Err(kind(XingshiFormalErrorKind::NotFound));
            }
            let attached = transaction
                .execute(
                    "INSERT INTO yichen_xingshi.social_organization_memberships
                    (workspace_id,organization_id,person_record_id,relation_label,notes,
                     source_refs_json,created_at_unix_ms,updated_at_unix_ms)
                 VALUES($1,$2,$3,$4,$5,($6::text)::jsonb,$7,$7)
                 ON CONFLICT (workspace_id,organization_id,person_record_id) DO NOTHING",
                    &[
                        &workspace_id,
                        &record_id,
                        &payload.person_record_id,
                        &payload.relation_label,
                        &payload.notes,
                        &json_text(&request.source_refs)?,
                        &now,
                    ],
                )
                .map_err(database)?;
            if attached != 1 {
                return Err(kind(XingshiFormalErrorKind::Conflict));
            }
        }
        "membership_update" => {
            let changed = transaction
                .execute(
                    "UPDATE yichen_xingshi.social_organization_memberships SET
                     relation_label=COALESCE($4, relation_label),
                     notes=CASE WHEN 'notes'=ANY($8::text[]) THEN NULL ELSE COALESCE($5, notes) END,
                     source_refs_json=($6::text)::jsonb,updated_at_unix_ms=$7
                 WHERE workspace_id=$1 AND organization_id=$2 AND person_record_id=$3",
                    &[
                        &workspace_id,
                        &record_id,
                        &payload.person_record_id,
                        &payload.relation_label,
                        &payload.notes,
                        &json_text(&request.source_refs)?,
                        &now,
                        &clears,
                    ],
                )
                .map_err(database)?;
            if changed != 1 {
                return Err(kind(XingshiFormalErrorKind::NotFound));
            }
        }
        "membership_detach" => {
            let changed = transaction
                .execute(
                    "DELETE FROM yichen_xingshi.social_organization_memberships
                 WHERE workspace_id=$1 AND organization_id=$2 AND person_record_id=$3",
                    &[&workspace_id, &record_id, &payload.person_record_id],
                )
                .map_err(database)?;
            if changed != 1 {
                return Err(kind(XingshiFormalErrorKind::NotFound));
            }
        }
        _ => return Err(invalid()),
    }
    transaction
        .execute(
            "UPDATE yichen_xingshi.social_organizations SET revision=$4,updated_at_unix_ms=$5
         WHERE workspace_id=$1 AND organization_id=$2 AND revision=$3",
            &[&workspace_id, &record_id, &revision, &next, &now],
        )
        .map_err(database)?;
    let disposition = match request.action.as_str() {
        "membership_attach" => "membership_attached",
        "membership_update" => "membership_updated",
        "membership_detach" => "membership_detached",
        _ => return Err(invalid()),
    };
    let mut before_row = row;
    before_row.as_object_mut().ok_or_else(integrity)?
        .insert("membership_before".to_owned(), before_membership.unwrap_or(Value::Null));
    Ok(outcome(
        request,
        mutation_id,
        record_id.to_owned(),
        disposition,
        Some(revision),
        Some(next),
        Some(before_row),
    ))
}

fn create_relationship(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    mutation_id: &str,
    request: &BusinessMutationRequest,
    now: i64,
) -> Result<MutationOutcome, XingshiFormalError> {
    let patch: RelationshipPatch = payload(request)?;
    if patch.remove_objective_identity_attribute_keys.is_some() {
        return Err(invalid().at_diagnostic_stage("payload.remove_objective_identity_attribute_keys"));
    }
    if patch.objective_identity_attributes.is_none()
        || patch.objective_relationships.is_none() || patch.subjective_relationships.is_none()
        || patch.subjective_affinity.is_none() || patch.knowledge_and_experiences.is_none()
        || patch.long_term_summary.is_none() || patch.occurred_week.is_none()
    {
        return Err(invalid().at_diagnostic_stage("payload"));
    }
    let empty = serde_json::json!({
        "objective_identity_attributes_json": {}, "channel_identity_index_json": {},
        "channel_identities_json": {}, "objective_relationships_json": [],
        "subjective_relationships_json": [], "subjective_affinity": 0,
        "knowledge_and_experiences_json": [], "long_term_summary": "",
        "occurred_week": "2026-W01"
    });
    let content = merge_relationship_patch(&empty, patch)?;
    validate_relationship(&content)?;
    let person_id = crate::store::issue_person_id_for_operation(
        workspace_id, &format!("direct-business:{mutation_id}"), "person", 0,
    )?;
    validate_relationship_channel_bindings(transaction, workspace_id, &person_id, &person_id,
        &content.channel_identity_index, &content.channel_identities)?;
    let edges = content.person_relationships.as_deref()
        .map(|edges| resolve_direct_relationship_person_edges(transaction, workspace_id, &person_id, edges))
        .transpose()?;
    let edge_json = json_text(&relationship_person_edges_value(edges.as_deref().unwrap_or_default()))?;
    transaction.execute(
        "INSERT INTO yichen_xingshi.relationship_person_identity_registry
         (workspace_id,person_id,identity_kind,lifecycle_status,created_at_unix_ms)
         VALUES($1,$2,'current','active',$3)", &[&workspace_id,&person_id,&now],
    ).map_err(database)?;
    transaction.execute(
        "INSERT INTO yichen_xingshi.relationship_records
         (workspace_id,record_id,person_id,occurred_week,source_refs_json,
          revision,created_at_unix_ms,updated_at_unix_ms,objective_identity_attributes_json,
          channel_identity_index_json,channel_identities_json,objective_relationships_json,
          subjective_relationships_json,subjective_affinity,knowledge_and_experiences_json,
          long_term_summary,temporary_notes,person_relationships_json,creation_provenance_kind)
         VALUES($1,$2,$2,$3,($4::text)::jsonb,$5,$5,$5,($6::text)::jsonb,
          ($7::text)::jsonb,($8::text)::jsonb,($9::text)::jsonb,($10::text)::jsonb,
          $11,($12::text)::jsonb,$13,$14,($15::text)::jsonb,'direct_business')",
        &[&workspace_id,&person_id,&content.occurred_week,&json_text(&request.source_refs)?,&now,
          &json_text(&content.objective_identity_attributes)?,&json_text(&content.channel_identity_index)?,
          &json_text(&content.channel_identities)?,&json_text(&content.objective_relationships)?,
          &json_text(&content.subjective_relationships)?,&content.subjective_affinity,
          &json_text(&content.knowledge_and_experiences)?,&content.long_term_summary,
          &content.temporary_notes,&edge_json],
    ).map_err(database)?;
    synchronize_relationship_channel_bindings(transaction,workspace_id,&person_id,&person_id,&content.channel_identity_index,now)?;
    if let Some(edges) = edges.as_deref() {
        synchronize_direct_relationship_person_edges(transaction,workspace_id,&person_id,mutation_id,edges,now)?;
    }
    let mut result = outcome(request,mutation_id,person_id.clone(),"created",None,Some(now),None);
    result.receipt.person_id = Some(person_id);
    Ok(result)
}

fn mutate_journal(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    mutation_id: &str,
    request: &BusinessMutationRequest,
    now: i64,
) -> Result<MutationOutcome, XingshiFormalError> {
    let (table, prefix, start_col, end_col) = journal_binding(&request.dataset)?;
    if request.action == "create" {
        let payload: JournalPayload = payload(request)?;
        validate_journal(&payload, request.dataset == "monthly_journals")?;
        let record_id = direct_id(prefix, workspace_id, mutation_id);
        let refs = json_text(&request.source_refs)?;
        let sql = format!(
            "INSERT INTO yichen_xingshi.{table}
                (workspace_id,journal_id,title,content,{start_col},{end_col},source_refs_json,
                 origin_run_id,origin_step_id,revision,created_at_unix_ms,updated_at_unix_ms{})
             VALUES($1,$2,$3,$4,$5,$6,($7::text)::jsonb,NULL,NULL,$8,$8,$8{})",
            if table == "monthly_journals" {
                ",last_month_plan_review,new_month_plan"
            } else {
                ""
            },
            if table == "monthly_journals" {
                ",$9,$10"
            } else {
                ""
            },
        );
        if table == "monthly_journals" {
            transaction
                .execute(
                    &sql,
                    &[
                        &workspace_id,
                        &record_id,
                        &payload.title,
                        &payload.content,
                        &payload.period_start,
                        &payload.period_end,
                        &refs,
                        &now,
                        &payload.last_month_plan_review,
                        &payload.new_month_plan,
                    ],
                )
                .map_err(database)?;
        } else {
            transaction
                .execute(
                    &sql,
                    &[
                        &workspace_id,
                        &record_id,
                        &payload.title,
                        &payload.content,
                        &payload.period_start,
                        &payload.period_end,
                        &refs,
                        &now,
                    ],
                )
                .map_err(database)?;
        }
        return Ok(outcome(
            request,
            mutation_id,
            record_id,
            "created",
            None,
            Some(now),
            None,
        ));
    }
    let record_id = target_id(request)?;
    let row = lock_row(transaction, table, "journal_id", workspace_id, record_id)?;
    let revision = row_revision(&row)?;
    require_content_identity(request, &row)?;
    let formal = row
        .get("origin_run_id")
        .is_some_and(|value| !value.is_null());
    if request.action == "delete" {
        transaction.execute(&format!("DELETE FROM yichen_xingshi.{table} WHERE workspace_id=$1 AND journal_id=$2 AND revision=$3"), &[&workspace_id,&record_id,&revision]).map_err(database)?;
        return Ok(outcome(
            request,
            mutation_id,
            record_id.to_owned(),
            "deleted",
            Some(revision),
            None,
            Some(row),
        ));
    }
    let monthly = table == "monthly_journals";
    let (payload, clear_fields): (JournalPayload, _) = if monthly {
        payload_with_clear_fields(request)?
    } else {
        (payload(request)?, None)
    };
    validate_journal(&payload, monthly)?;
    let period_start = if formal {
        row.get(start_col)
            .and_then(Value::as_str)
            .ok_or_else(integrity)?
    } else {
        &payload.period_start
    };
    let period_end = if formal {
        row.get(end_col)
            .and_then(Value::as_str)
            .ok_or_else(integrity)?
    } else {
        &payload.period_end
    };
    let optional = [
        ("last_month_plan_review", "last_month_plan_review", serde_json::json!(payload.last_month_plan_review)),
        ("new_month_plan", "new_month_plan", serde_json::json!(payload.new_month_plan)),
    ];
    let clears = validate_clear_fields(clear_fields.as_deref(), &optional)?;
    if business_fields_match(&row, serde_json::json!({
        "title": payload.title,
        "content": payload.content,
        (start_col): period_start,
        (end_col): period_end,
        "source_refs_json": request.source_refs,
    })) && nullable_business_fields_match(&row, &optional, &clears) {
        return no_effect_outcome(request, mutation_id, record_id, &row);
    }
    let next = next_row_content_token(&row, now)?;
    let sql = format!(
        "UPDATE yichen_xingshi.{table} SET title=$4,content=$5,{start_col}=$6,{end_col}=$7,
             source_refs_json=($8::text)::jsonb,revision=$9,updated_at_unix_ms=$10{}
         WHERE workspace_id=$1 AND journal_id=$2 AND revision=$3",
        if monthly {
            ",last_month_plan_review=CASE WHEN 'last_month_plan_review'=ANY($13::text[]) THEN NULL ELSE COALESCE($11,last_month_plan_review) END,
             new_month_plan=CASE WHEN 'new_month_plan'=ANY($13::text[]) THEN NULL ELSE COALESCE($12,new_month_plan) END"
        } else {
            ""
        }
    );
    let refs = json_text(&request.source_refs)?;
    if monthly {
        transaction
            .execute(
                &sql,
                &[
                    &workspace_id,
                    &record_id,
                    &revision,
                    &payload.title,
                    &payload.content,
                    &period_start,
                    &period_end,
                    &refs,
                    &next,
                    &now,
                    &payload.last_month_plan_review,
                    &payload.new_month_plan,
                    &clears,
                ],
            )
            .map_err(database)?;
    } else {
        transaction
            .execute(
                &sql,
                &[
                    &workspace_id,
                    &record_id,
                    &revision,
                    &payload.title,
                    &payload.content,
                    &period_start,
                    &period_end,
                    &refs,
                    &next,
                    &now,
                ],
            )
            .map_err(database)?;
    }
    Ok(outcome(
        request,
        mutation_id,
        record_id.to_owned(),
        "updated",
        Some(revision),
        Some(next),
        Some(row),
    ))
}

fn lock_row(
    transaction: &mut Transaction<'_>,
    table: &str,
    id_column: &str,
    workspace_id: &str,
    record_id: &str,
) -> Result<Value, XingshiFormalError> {
    let sql = format!(
        "SELECT to_jsonb(target) AS row_json FROM yichen_xingshi.{table} target WHERE workspace_id=$1 AND {id_column}=$2 FOR UPDATE"
    );
    let row: Value = transaction
        .query_opt(&sql, &[&workspace_id, &record_id])
        .map_err(database)?
        .map(|row| row.get("row_json"))
        .ok_or_else(|| kind(XingshiFormalErrorKind::NotFound))?;
    let (target_column, target_id) = if table == "relationship_records" {
        ("record_id", row.get("record_id").and_then(Value::as_str).ok_or_else(integrity)?)
    } else {
        (id_column, record_id)
    };
    let restore_error: bool = transaction.query_one(
        "SELECT EXISTS(SELECT 1 FROM yichen_xingshi.restore_row_errors
         WHERE workspace_id=$1 AND table_name=$2 AND target_key_json ->> $3 = $4)",
        &[&workspace_id, &table, &target_column, &target_id],
    ).map_err(database)?.get(0);
    if restore_error {
        return Err(XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::InvalidTransition, "xingshi.business.restore_error_requires_recovery",
        ));
    }
    Ok(row)
}

fn cognition_fast_map_current(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    cognition_id: &str,
) -> Result<bool, XingshiFormalError> {
    transaction.query_one(
        "SELECT EXISTS (
             SELECT 1 FROM yichen_xingshi.cognition_fast_map f
             JOIN yichen_xingshi.cognition_records c USING (workspace_id, cognition_id)
             WHERE c.workspace_id=$1 AND c.cognition_id=$2
               AND f.cognition_revision=c.revision
               AND GREATEST(f.cognition_revision,f.updated_at_unix_ms)=GREATEST(c.revision,c.updated_at_unix_ms)
               AND f.short_summary IS NOT DISTINCT FROM c.short_summary
               AND f.tags_json IS NOT DISTINCT FROM c.tags_json
               AND f.domain IS NOT DISTINCT FROM c.domain
               AND f.action_hint IS NOT DISTINCT FROM c.action_hint
         )",
        &[&workspace_id, &cognition_id],
    ).map(|row| row.get(0)).map_err(database)
}

fn upsert_fast_map_from_cognition(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    cognition_id: &str,
    revision: i64,
    now: i64,
) -> Result<(), XingshiFormalError> {
    let affected = transaction
        .execute(
            "INSERT INTO yichen_xingshi.cognition_fast_map
            (workspace_id,cognition_id,short_summary,tags_json,domain,action_hint,
             cognition_revision,updated_at_unix_ms)
         SELECT workspace_id,cognition_id,short_summary,tags_json,domain,action_hint,
                revision,$4
         FROM yichen_xingshi.cognition_records
         WHERE workspace_id=$1 AND cognition_id=$2 AND revision=$3
         ON CONFLICT(workspace_id,cognition_id) DO UPDATE SET
            short_summary=EXCLUDED.short_summary,tags_json=EXCLUDED.tags_json,
            domain=EXCLUDED.domain,action_hint=EXCLUDED.action_hint,
            cognition_revision=EXCLUDED.cognition_revision,
            updated_at_unix_ms=EXCLUDED.updated_at_unix_ms",
            &[&workspace_id, &cognition_id, &revision, &now],
        )
        .map_err(database)?;
    if affected != 1 {
        return Err(integrity());
    }
    Ok(())
}

fn advance_cognition_epoch(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    now: i64,
) -> Result<(), XingshiFormalError> {
    transaction
        .execute(
            "INSERT INTO yichen_xingshi.cognition_workspace_epochs
            (workspace_id,current_set_epoch,updated_at_unix_ms) VALUES($1,1,$2)
         ON CONFLICT(workspace_id) DO UPDATE SET
            current_set_epoch=yichen_xingshi.cognition_workspace_epochs.current_set_epoch+1,
            updated_at_unix_ms=EXCLUDED.updated_at_unix_ms",
            &[&workspace_id, &now],
        )
        .map_err(database)?;
    Ok(())
}

fn outcome(
    request: &BusinessMutationRequest,
    mutation_id: &str,
    record_id: String,
    disposition: &str,
    before_revision: Option<i64>,
    result_revision: Option<i64>,
    before_row: Option<Value>,
) -> MutationOutcome {
    MutationOutcome {
        receipt: BusinessMutationReceipt {
            dataset: request.dataset.clone(),
            action: request.action.clone(),
            disposition: disposition.to_owned(),
            record_id,
            person_id: request.person_id.clone(),
            revision: result_revision.and_then(|value| u64::try_from(value).ok()),
            mutation_id: mutation_id.to_owned(),
        },
        before_revision,
        result_revision,
        before_row,
    }
}

fn no_effect_operation_disposition(dataset: &str, action: &str) -> Option<&'static str> {
    match action {
        "update" if business_dataset_actions(dataset).contains(&action) => Some("updated"),
        "membership_update" if dataset == "social_organizations" => Some("membership_updated"),
        _ => None,
    }
}

fn no_effect_outcome(
    request: &BusinessMutationRequest,
    mutation_id: &str,
    record_id: &str,
    row: &Value,
) -> Result<MutationOutcome, XingshiFormalError> {
    let revision = row_revision(row)?;
    let disposition = no_effect_operation_disposition(&request.dataset, &request.action)
        .ok_or_else(integrity)?;
    let mut result = outcome(
        request, mutation_id, record_id.to_owned(), disposition,
        Some(revision), Some(revision), None,
    );
    result.receipt.revision = Some(row_content_identity(row)?.1);
    Ok(result)
}

fn business_dataset_actions(dataset: &str) -> &'static [&'static str] {
    match dataset {
        "event_records" | "temporary_knowledge" => &["create", "update", "delete"],
        "cognition_records" => &["create", "update", "retire"],
        "relationship_records" => &["create", "update", "delete"],
        "social_organizations" => &[
            "create",
            "update",
            "delete",
            "membership_attach",
            "membership_update",
            "membership_detach",
        ],
        "weekly_journals" | "monthly_journals" | "yearly_journals" => {
            &["create", "update", "delete"]
        }
        _ => &[],
    }
}

fn organization_delete_denial(member_count: Option<u64>) -> Option<&'static str> {
    match member_count {
        Some(0) => None,
        Some(_) => Some("xingshi.business.organization_has_members"),
        None => Some("xingshi.business.organization_dependencies_unavailable"),
    }
}

/// Advisory domain policy only. Actor authority and the exact CAS are checked
/// again on mutation; neither formal provenance nor an ID prefix grants access.
pub(crate) fn business_row_mutation_capabilities(dataset: &str, row: &Value) -> Value {
    let mut allowed_actions = business_dataset_actions(dataset).iter()
        .copied().filter(|action| *action != "create").collect::<Vec<_>>();
    let mut denied_actions = BTreeMap::new();
    if row.get("restore_error").is_some() || row.get("record_state").and_then(Value::as_str) == Some("restore_error") {
        for action in allowed_actions.drain(..) {
            denied_actions.insert(action, "xingshi.business.restore_error_requires_recovery");
        }
    } else if dataset == "relationship_records" && (
        ["person_id", "record_id"].into_iter().any(|field| {
            row.get(field).and_then(Value::as_str).is_some_and(crate::self_identity::is_self_person)
        })
        || row.get("creation_provenance_kind").and_then(Value::as_str) == Some("system_bootstrap")
        || row.get("permission_group_id").and_then(Value::as_str).is_some_and(|group| group != crate::STRANGER_GROUP_ID)
    ) {
        allowed_actions.retain(|action| *action != "delete");
        denied_actions.insert("delete", "xingshi.business.person_delete_protected");
    } else if dataset == "social_organizations" {
        let member_count = row.get("member_count").and_then(Value::as_u64)
            .or_else(|| row.get("memberships").and_then(Value::as_array).map(|members| members.len() as u64));
        if let Some(code) = organization_delete_denial(member_count) {
            allowed_actions.retain(|action| *action != "delete");
            denied_actions.insert("delete", code);
        }
    }
    serde_json::json!({
        "schema_version": 1,
        "allowed_actions": allowed_actions,
        "denied_actions": denied_actions,
    })
}

fn validate_request(request: &BusinessMutationRequest) -> Result<(), XingshiFormalError> {
    let allowed = business_dataset_actions(&request.dataset);
    if !allowed.contains(&request.action.as_str()) {
        return Err(invalid());
    }
    let relationship_target = request.dataset == "relationship_records"
        && matches!(request.action.as_str(), "update" | "delete");
    let create = request.action == "create";
    let has_content_identity =
        request.expected_revision.is_some() ^ request.expected_modified_at_unix_ms.is_some();
    if relationship_target {
        if request.record_id.is_some() || request.person_id.is_none() || !has_content_identity {
            return Err(invalid());
        }
    } else if create != request.record_id.is_none()
        || (!create && !has_content_identity)
        || (create
            && (request.expected_revision.is_some()
                || request.expected_modified_at_unix_ms.is_some()))
        || request.person_id.is_some()
    {
        return Err(invalid());
    }
    if let Some(identifier) = request.record_id.as_ref().or(request.person_id.as_ref()) {
        validate_identifier(identifier)?;
    }
    if request.expected_revision == Some(0) || request.expected_modified_at_unix_ms == Some(0) {
        return Err(invalid());
    }
    let no_payload = matches!(request.action.as_str(), "delete" | "retire");
    if no_payload == request.payload.is_some() {
        return Err(invalid());
    }
    let reason = request.reason.trim();
    if reason.is_empty() || reason.chars().count() > MAX_REASON_CHARS {
        return Err(invalid());
    }
    let source_refs_required = !matches!(
        request.dataset.as_str(),
        "weekly_journals" | "monthly_journals" | "yearly_journals"
    );
    if (source_refs_required && request.source_refs.is_empty())
        || request.source_refs.len() > MAX_SOURCE_REFS
    {
        return Err(invalid().at_diagnostic_stage("source_refs"));
    }
    let mut unique = BTreeSet::new();
    for source_ref in &request.source_refs {
        validate_memory_id_or_alias(source_ref)
            .map_err(|error| error.at_diagnostic_stage("source_refs"))?;
        if !unique.insert(source_ref) {
            return Err(invalid().at_diagnostic_stage("source_refs"));
        }
    }
    Ok(())
}

fn validate_event(payload: &EventPayload) -> Result<(), XingshiFormalError> {
    text(&payload.summary, 8192, false)
        .map_err(|error| error.at_diagnostic_stage("payload.summary"))?;
    if let Some(notes) = payload.notes.as_deref() {
        text(notes, 65536, false).map_err(|error| error.at_diagnostic_stage("payload.notes"))?;
    }
    if payload
        .score
        .is_some_and(|score| !(1..=100).contains(&score))
    {
        return Err(invalid());
    }
    week(&payload.occurred_week).map_err(|error| error.at_diagnostic_stage("payload.occurred_week"))
}
fn validate_cognition(payload: &CognitionPayload) -> Result<(), XingshiFormalError> {
    text(&payload.content, 65536, false)
        .map_err(|error| error.at_diagnostic_stage("payload.content"))?;
    for (value, max_chars, field) in [
        (payload.notes.as_deref(), 65536, "payload.notes"),
        (
            payload.classification_basis.as_deref(),
            8192,
            "payload.classification_basis",
        ),
        (
            payload.short_summary.as_deref(),
            8192,
            "payload.short_summary",
        ),
        (payload.domain.as_deref(), 512, "payload.domain"),
        (payload.action_hint.as_deref(), 8192, "payload.action_hint"),
    ] {
        if let Some(value) = value {
            text(value, max_chars, false).map_err(|error| error.at_diagnostic_stage(field))?;
        }
    }
    if payload
        .score
        .is_some_and(|score| !(1..=100).contains(&score))
    {
        return Err(invalid());
    }
    if let Some(tags) = payload.tags.as_ref() {
        if tags.is_empty() {
            return Err(invalid());
        }
        text_list(tags, 32, 256)?;
    }
    Ok(())
}
fn validate_temporary(payload: &TemporaryKnowledgePayload) -> Result<(), XingshiFormalError> {
    text(&payload.content, 65536, false)
        .map_err(|error| error.at_diagnostic_stage("payload.content"))?;
    if let Some(classification_basis) = payload.classification_basis.as_deref() {
        text(classification_basis, 8192, false)
            .map_err(|error| error.at_diagnostic_stage("payload.classification_basis"))?;
    }
    if let Some(notes) = payload.notes.as_deref() {
        text(notes, 65536, false).map_err(|error| error.at_diagnostic_stage("payload.notes"))?;
    }
    if let Some(tags) = payload.tags.as_ref() {
        if tags.is_empty() {
            return Err(invalid());
        }
        text_list(tags, 32, 256)?;
    }
    Ok(())
}
fn validate_relationship(payload: &RelationshipPayload) -> Result<(), XingshiFormalError> {
    text_map(&payload.objective_identity_attributes, 128, 160, 2_048)
        .map_err(|error| error.at_diagnostic_stage("payload.objective_identity_attributes"))?;
    text_map(&payload.channel_identity_index, 256, 160, 2_048)
        .map_err(|error| error.at_diagnostic_stage("payload.channel_identities"))?;
    crate::channel_identities::validate_channel_identities(
        &payload.channel_identities,
        &payload.channel_identity_index,
    )
    .map_err(|error| error.at_diagnostic_stage("payload.channel_identities"))?;
    text_list(&payload.objective_relationships, 256, 8_192)?;
    text_list(&payload.subjective_relationships, 256, 8192)?;
    if !(-100..=200).contains(&payload.subjective_affinity) {
        return Err(invalid());
    }
    text_list(&payload.knowledge_and_experiences, 256, 8192)?;
    text(&payload.long_term_summary, 1024, false)
        .map_err(|error| error.at_diagnostic_stage("payload.long_term_summary"))?;
    // Merge validates requested notes and week values without rejecting host-owned stored values.
    if let Some(edges) = payload.person_relationships.as_deref() {
        validate_relationship_person_edges(edges)
            .map_err(|error| error.at_diagnostic_stage("payload.person_relationships"))?;
    }
    Ok(())
}

fn relationship_content_matches(
    row: &Value,
    payload: &RelationshipPayload,
    person_relationships: Option<&Value>,
) -> bool {
    let fields = serde_json::json!({
        "objective_identity_attributes_json": payload.objective_identity_attributes,
        "channel_identity_index_json": payload.channel_identity_index,
        "channel_identities_json": payload.channel_identities,
        "objective_relationships_json": payload.objective_relationships,
        "subjective_relationships_json": payload.subjective_relationships,
        "subjective_affinity": payload.subjective_affinity,
        "knowledge_and_experiences_json": payload.knowledge_and_experiences,
        "long_term_summary": payload.long_term_summary,
        "temporary_notes": payload.temporary_notes,
        "occurred_week": payload.occurred_week,
    });
    business_fields_match(row, fields)
        && person_relationships.is_none_or(|edges| row.get("person_relationships_json") == Some(edges))
}

fn present_string_list<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Vec::deserialize(deserializer).map(Some)
}

fn merge_relationship_patch(
    row: &Value,
    patch: RelationshipPatch,
) -> Result<RelationshipPayload, XingshiFormalError> {
    if patch.objective_identity_attributes.is_none()
        && patch.remove_objective_identity_attribute_keys.is_none()
        && patch.channel_identities.is_none()
        && patch.objective_relationships.is_none()
        && patch.subjective_relationships.is_none()
        && patch.subjective_affinity.is_none()
        && patch.knowledge_and_experiences.is_none()
        && patch.long_term_summary.is_none()
        && patch.temporary_notes.is_none()
        && patch.clear_temporary_notes.is_none()
        && patch.occurred_week.is_none()
        && patch.person_relationships.is_none()
    {
        return Err(invalid().at_diagnostic_stage("payload"));
    }
    let occurred_week = merge_relationship_week(row, patch.occurred_week)?;
    if patch.clear_temporary_notes == Some(false)
        || (patch.temporary_notes.is_some() && patch.clear_temporary_notes.is_some())
    {
        return Err(invalid().at_diagnostic_stage("payload.temporary_notes"));
    }
    if let Some(notes) = patch.temporary_notes.as_deref() {
        text(notes, 65536, false)
            .map_err(|error| error.at_diagnostic_stage("payload.temporary_notes"))?;
    }
    let mut objective_identity_attributes: BTreeMap<String, String> =
        row_value(row, "objective_identity_attributes_json")?;
    if let Some(keys) = patch.remove_objective_identity_attribute_keys {
        const STAGE: &str = "payload.remove_objective_identity_attribute_keys";
        text_list(&keys, 128, 160).map_err(|error| error.at_diagnostic_stage(STAGE))?;
        crate::channel_identities::validate_objective_identity_attribute_keys(
            keys.iter().map(String::as_str),
        ).map_err(|error| error.at_diagnostic_stage(STAGE))?;
        if keys.is_empty() || keys.iter().any(|key| {
            key.contains('\0') || patch.objective_identity_attributes.as_ref()
                .is_some_and(|attributes| attributes.contains_key(key))
        }) {
            return Err(invalid().at_diagnostic_stage(STAGE));
        }
        for key in keys {
            objective_identity_attributes.remove(&key);
        }
    }
    if let Some(identity_patch) = patch.objective_identity_attributes {
        crate::channel_identities::validate_objective_identity_attributes(&identity_patch)
            .map_err(|error| error.at_diagnostic_stage("payload.objective_identity_attributes"))?;
        objective_identity_attributes.extend(identity_patch);
    }
    let mut channel_identity_index: BTreeMap<String, String> =
        row_value(row, "channel_identity_index_json")?;
    let mut channel_identities = crate::channel_identities::hydrate_channel_identities(
        row.get("channel_identities_json")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| integrity())?
            .unwrap_or_default(),
        &channel_identity_index,
    );
    if let Some(channel_patches) = patch.channel_identities {
        if channel_patches.len() > 128 {
            return Err(invalid().at_diagnostic_stage("payload.channel_identities"));
        }
        for mut channel in channel_patches {
            if channel.ingress_domain == crate::store::YICHEN_NATIVE_INGRESS_DOMAIN
                || channel.stable_endpoint == crate::store::BEICHEN_NATIVE_STABLE_ENDPOINT {
                return Err(invalid().at_diagnostic_stage("payload.channel_identities"));
            }
            text(&channel.ingress_domain, 128, false)
                .map_err(|error| error.at_diagnostic_stage("payload.channel_identities"))?;
            text(&channel.stable_endpoint, 512, false)
                .map_err(|error| error.at_diagnostic_stage("payload.channel_identities"))?;
            text(&channel.channel_account_id, 2_048, false)
                .map_err(|error| error.at_diagnostic_stage("payload.channel_identities"))?;
            if let Some(account_id) = crate::channel_identities::static_qq_account_id(
                &channel.ingress_domain,
                &channel.stable_endpoint,
                &channel.channel_account_id,
            ) {
                channel.channel_account_id = account_id;
            } else if channel.ingress_domain == "external_channel" && channel.stable_endpoint == "qq" {
                return Err(invalid().at_diagnostic_stage("payload.channel_identities"));
            }
            let account_key = runtime_identity_account_key(
                &channel.ingress_domain,
                &channel.stable_endpoint,
                &channel.channel_account_id,
            )
            .map_err(|error| error.at_diagnostic_stage("payload.channel_identities"))?;
            match channel.action.as_str() {
                "upsert" => {
                    crate::channel_identities::upsert_channel_identity(
                        &mut channel_identities,
                        &channel.ingress_domain,
                        &channel.stable_endpoint,
                        &channel.channel_account_id,
                        channel.nicknames.as_deref().unwrap_or_default(),
                        &channel.attributes,
                    )
                    .map_err(|error| error.at_diagnostic_stage("payload.channel_identities"))?;
                    if crate::self_identity::is_self_account(
                        &channel.ingress_domain,
                        &channel.stable_endpoint,
                        &channel.channel_account_id,
                    ) && let Some(nicknames) = channel.nicknames.as_ref()
                    {
                        // An explicit list edits the reserved self profile. Ordinary
                        // channel nicknames keep their existing append-merge behavior.
                        let group = crate::channel_identities::channel_identity_group_key(
                            &channel.ingress_domain, &channel.stable_endpoint,
                        );
                        let details = channel_identities.get_mut(&group).ok_or_else(integrity)?;
                        let mut seen = BTreeSet::new();
                        details.nicknames = nicknames.iter()
                            .filter(|value| seen.insert(value.as_str())).cloned().collect();
                    }
                    channel_identity_index.insert(account_key, channel.channel_account_id);
                }
                "remove" => {
                    channel_identity_index.remove(&account_key);
                }
                _ => return Err(invalid().at_diagnostic_stage("payload.channel_identities")),
            }
        }
    }
    Ok(RelationshipPayload {
        objective_identity_attributes,
        channel_identities: crate::channel_identities::hydrate_channel_identities(
            channel_identities,
            &channel_identity_index,
        ),
        channel_identity_index,
        objective_relationships: patch
            .objective_relationships
            .unwrap_or(row_value(row, "objective_relationships_json")?),
        subjective_relationships: patch
            .subjective_relationships
            .unwrap_or(row_value(row, "subjective_relationships_json")?),
        subjective_affinity: patch.subjective_affinity.unwrap_or(
            row.get("subjective_affinity")
                .and_then(Value::as_i64)
                .and_then(|value| i16::try_from(value).ok())
                .ok_or_else(integrity)?,
        ),
        knowledge_and_experiences: patch
            .knowledge_and_experiences
            .unwrap_or(row_value(row, "knowledge_and_experiences_json")?),
        long_term_summary: patch.long_term_summary.unwrap_or(
            row.get("long_term_summary")
                .and_then(Value::as_str)
                .ok_or_else(integrity)?
                .to_owned(),
        ),
        temporary_notes: if patch.clear_temporary_notes == Some(true) {
            None
        } else {
            patch.temporary_notes.or_else(|| {
                row.get("temporary_notes")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
        },
        occurred_week,
        person_relationships: patch.person_relationships,
    })
}

fn merge_relationship_week(
    row: &Value,
    requested: Option<String>,
) -> Result<String, XingshiFormalError> {
    if let Some(value) = requested {
        week(&value).map_err(|error| error.at_diagnostic_stage("payload.occurred_week"))?;
        return Ok(value);
    }
    let value = row
        .get("occurred_week")
        .and_then(Value::as_str)
        .ok_or_else(integrity)?;
    if value == "system_bootstrap" {
        // This is a host-created origin marker, never a model-supplied week value.
        let trusted = row.get("creation_provenance_kind").and_then(Value::as_str)
            == Some("system_bootstrap")
            && row
                .get("creation_bootstrap_ref")
                .and_then(Value::as_str)
                .is_some_and(|value| {
                    value.len() == 64
                        && value
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                });
        if !trusted {
            return Err(integrity().at_diagnostic_stage("stored_relationship.occurred_week"));
        }
    } else {
        week(value).map_err(|error| error.at_diagnostic_stage("payload.occurred_week"))?;
    }
    Ok(value.to_owned())
}

fn validate_relationship_person_edges(
    edges: &[RelationshipPersonEdgePatch],
) -> Result<(), XingshiFormalError> {
    if edges.len() > 1_024 {
        return Err(invalid());
    }
    let mut targets = BTreeSet::new();
    for edge in edges {
        validate_identifier(&edge.target_person_id)?;
        if !targets.insert(edge.target_person_id.as_str())
            || edge.relation_labels.is_empty()
            || edge.relation_labels.len() > 32
            || edge.source_refs.is_empty()
            || edge.source_refs.len() > MAX_SOURCE_REFS
        {
            return Err(invalid());
        }
        text_list(&edge.relation_labels, 32, 2_048)?;
        let mut source_refs = BTreeSet::new();
        for source_ref in &edge.source_refs {
            validate_memory_id_or_alias(source_ref)?;
            if !source_refs.insert(source_ref.as_str()) {
                return Err(invalid());
            }
        }
    }
    Ok(())
}

fn row_value<T: for<'de> Deserialize<'de>>(
    row: &Value,
    field: &str,
) -> Result<T, XingshiFormalError> {
    serde_json::from_value(row.get(field).cloned().ok_or_else(integrity)?).map_err(|_| integrity())
}

fn text_map(
    values: &BTreeMap<String, String>,
    max_items: usize,
    max_key_chars: usize,
    max_value_chars: usize,
) -> Result<(), XingshiFormalError> {
    if values.len() > max_items {
        return Err(invalid());
    }
    for (key, value) in values {
        text(key, max_key_chars, false)?;
        text(value, max_value_chars, false)?;
    }
    Ok(())
}

fn validate_relationship_channel_bindings(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    record_id: &str,
    person_id: &str,
    channels: &BTreeMap<String, String>,
    details: &crate::ChannelIdentities,
) -> Result<(), XingshiFormalError> {
    crate::self_identity::validate_account_ownership(person_id, channels)?;
    for (account_key, account_value) in channels {
        if let Some(row) = transaction
            .query_opt(
                "SELECT record_id, person_id, account_value
                 FROM yichen_xingshi.relationship_account_bindings
                 WHERE workspace_id=$1 AND account_key=$2 FOR UPDATE",
                &[&workspace_id, &account_key],
            )
            .map_err(database)?
        {
            if row.get::<_, String>("record_id") != record_id
                || row.get::<_, String>("person_id") != person_id
                || row.get::<_, String>("account_value") != *account_value
            {
                return Err(kind(XingshiFormalErrorKind::Conflict).at_diagnostic_stage("payload.channel_identities"));
            }
        }
    }
    for account in details.values().flat_map(|group| &group.account_ids) {
        let (Some(domain), Some(endpoint)) = (&account.ingress_domain, &account.stable_endpoint) else {
            continue;
        };
        let Some(account_id) = crate::channel_identities::static_qq_account_id(
            domain, endpoint, &account.account_id,
        ) else {
            continue;
        };
        // Platform identities must not silently claim another person's scoped QQ binding.
        let has_conflict: bool = transaction.query_one(
            "SELECT EXISTS(
                SELECT 1 FROM yichen_xingshi.relationship_records AS relationship
                CROSS JOIN LATERAL jsonb_array_elements(
                    COALESCE(relationship.channel_identities_json #> '{qq,account_ids}', '[]'::jsonb)
                    || COALESCE(relationship.channel_identities_json #> '{external_channel:qq,account_ids}', '[]'::jsonb)
                ) AS channel(account)
                JOIN yichen_xingshi.relationship_account_bindings AS binding
                  ON binding.workspace_id=relationship.workspace_id
                 AND binding.record_id=relationship.record_id
                 AND binding.person_id=relationship.person_id
                 AND binding.account_key=channel.account ->> 'account_key'
                 AND binding.account_value=channel.account ->> 'account_id'
                 AND relationship.channel_identity_index_json ->> binding.account_key=binding.account_value
                WHERE relationship.workspace_id=$1 AND relationship.person_id<>$2
                  AND channel.account ->> 'ingress_domain'='external_channel'
                  AND btrim(channel.account ->> 'account_id') ~ '^[0-9]+$'
                  AND ltrim(btrim(channel.account ->> 'account_id'),'0')=$3
                  AND (channel.account ->> 'stable_endpoint'='qq'
                       OR ($4 AND (channel.account ->> 'stable_endpoint' LIKE 'qq:%'
                                   OR channel.account ->> 'stable_endpoint' LIKE 'onebot:%')))
            )",
            &[&workspace_id, &person_id, &account_id, &(endpoint == "qq")],
        ).map_err(database)?.get(0);
        if has_conflict {
            return Err(kind(XingshiFormalErrorKind::Conflict).at_diagnostic_stage("payload.channel_identities"));
        }
    }
    Ok(())
}

fn synchronize_relationship_channel_bindings(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    record_id: &str,
    person_id: &str,
    channels: &BTreeMap<String, String>,
    now: i64,
) -> Result<(), XingshiFormalError> {
    transaction
        .execute(
            "DELETE FROM yichen_xingshi.relationship_account_bindings
             WHERE workspace_id=$1 AND record_id=$2
               AND NOT (account_key = ANY($3))",
            &[
                &workspace_id,
                &record_id,
                &channels.keys().cloned().collect::<Vec<_>>(),
            ],
        )
        .map_err(database)?;
    for (account_key, account_value) in channels {
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.relationship_account_bindings
                    (workspace_id, account_key, account_value, record_id, person_id,
                     created_at_unix_ms, updated_at_unix_ms)
                 SELECT $1,$2,$3,record_id,person_id,$5,$5
                 FROM yichen_xingshi.relationship_records
                 WHERE workspace_id=$1 AND record_id=$4 AND person_id=$6
                 ON CONFLICT (workspace_id, account_key) DO UPDATE SET
                    account_value=EXCLUDED.account_value,
                    updated_at_unix_ms=EXCLUDED.updated_at_unix_ms
                 WHERE yichen_xingshi.relationship_account_bindings.record_id=EXCLUDED.record_id
                   AND yichen_xingshi.relationship_account_bindings.person_id=EXCLUDED.person_id",
                &[
                    &workspace_id,
                    &account_key,
                    &account_value,
                    &record_id,
                    &now,
                    &person_id,
                ],
            )
            .map_err(database)?;
    }
    if !relationship_channel_bindings_current(transaction, workspace_id, record_id, person_id, channels.len())? {
        return Err(integrity());
    }
    Ok(())
}

fn relationship_channel_bindings_current(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    record_id: &str,
    person_id: &str,
    channel_count: usize,
) -> Result<bool, XingshiFormalError> {
    let projected = transaction
        .query_one(
            "SELECT count(*)::bigint AS binding_count,
                    count(*) FILTER (
                        WHERE binding.person_id = $3
                          AND relationship.channel_identity_index_json
                                ->> binding.account_key = binding.account_value
                    )::bigint AS matching_count
             FROM yichen_xingshi.relationship_account_bindings AS binding
             JOIN yichen_xingshi.relationship_records AS relationship
               ON relationship.workspace_id = binding.workspace_id
              AND relationship.record_id = binding.record_id
              AND relationship.person_id = binding.person_id
             WHERE binding.workspace_id=$1 AND binding.record_id=$2",
            &[&workspace_id, &record_id, &person_id],
        )
        .map_err(database)?;
    let expected = i64::try_from(channel_count).map_err(|_| integrity())?;
    Ok(projected.get::<_, i64>("binding_count") == expected
        && projected.get::<_, i64>("matching_count") == expected)
}

fn relationship_person_edges_current(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    record_id: &str,
) -> Result<bool, XingshiFormalError> {
    transaction.query_one(&format!(
        "SELECT ({}) FROM yichen_xingshi.relationship_records relationship
         WHERE relationship.workspace_id=$1 AND relationship.record_id=$2",
        crate::store::RELATIONSHIP_PERSON_EDGES_CURRENT_SQL,
    ), &[&workspace_id, &record_id]).map(|row| row.get(0)).map_err(database)
}

fn resolve_direct_relationship_person_edges(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    source_record_id: &str,
    edges: &[RelationshipPersonEdgePatch],
) -> Result<Vec<ResolvedRelationshipPersonEdge>, XingshiFormalError> {
    let mut resolved = Vec::with_capacity(edges.len());
    for edge in edges {
        let target = transaction
            .query_opt(
                "SELECT record_id, person_id
                 FROM yichen_xingshi.relationship_records
                 WHERE workspace_id=$1 AND person_id=$2 FOR KEY SHARE",
                &[&workspace_id, &edge.target_person_id],
            )
            .map_err(database)?
            .ok_or_else(|| kind(XingshiFormalErrorKind::NotFound))?;
        let target_record_id = target.get::<_, String>("record_id");
        if target_record_id == source_record_id {
            return Err(invalid());
        }
        resolved.push(ResolvedRelationshipPersonEdge {
            target_record_id,
            target_person_id: target.get("person_id"),
            relation_labels: edge.relation_labels.clone(),
            source_refs: edge.source_refs.clone(),
        });
    }
    Ok(resolved)
}

fn relationship_person_edges_value(edges: &[ResolvedRelationshipPersonEdge]) -> Value {
    Value::Array(edges
        .iter()
        .map(|edge| {
            serde_json::json!({
                "target_person_id": &edge.target_person_id,
                "relation_labels": &edge.relation_labels,
                "source_refs": &edge.source_refs,
            })
        })
        .collect())
}

fn synchronize_direct_relationship_person_edges(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    source_record_id: &str,
    mutation_id: &str,
    edges: &[ResolvedRelationshipPersonEdge],
    now: i64,
) -> Result<(), XingshiFormalError> {
    transaction
        .execute(
            "DELETE FROM yichen_xingshi.relationship_person_edges
             WHERE workspace_id=$1 AND source_record_id=$2",
            &[&workspace_id, &source_record_id],
        )
        .map_err(database)?;
    for edge in edges {
        transaction
            .execute(
                "INSERT INTO yichen_xingshi.relationship_person_edges
                    (workspace_id, source_record_id, target_record_id,
                     relation_labels_json, source_refs_json, origin_run_id,
                     origin_step_id, origin_item_index, mutation_id, revision,
                     created_at_unix_ms, updated_at_unix_ms)
                 VALUES ($1,$2,$3,($4::text)::jsonb,($5::text)::jsonb,
                         NULL,NULL,NULL,$6,$7,$7,$7)",
                &[
                    &workspace_id,
                    &source_record_id,
                    &edge.target_record_id,
                    &json_text(&edge.relation_labels)?,
                    &json_text(&edge.source_refs)?,
                    &mutation_id,
                    &now,
                ],
            )
            .map_err(database)?;
    }
    Ok(())
}
fn validate_organization(payload: &OrganizationPayload) -> Result<(), XingshiFormalError> {
    text(&payload.organization_kind, 160, false)?;
    text(&payload.title, 2048, false)
        .map_err(|error| error.at_diagnostic_stage("payload.title"))?;
    for value in [
        payload.perception.as_deref(),
        payload.member_notes.as_deref(),
        payload.acquaintance_notes.as_deref(),
        payload.memo.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        text(value, 65536, false)?;
    }
    if let Some(tags) = payload.tags.as_ref() {
        if tags.is_empty() {
            return Err(invalid());
        }
        text_list(tags, 32, 256)?;
    }
    Ok(())
}
fn validate_membership(
    payload: &MembershipPayload,
    action: &str,
    clears_notes: bool,
) -> Result<(), XingshiFormalError> {
    validate_identifier(&payload.person_record_id)?;
    if action == "membership_detach" {
        if payload.relation_label.is_some() || payload.notes.is_some() {
            return Err(invalid());
        }
    } else {
        if action == "membership_attach" {
            text(
                payload.relation_label.as_deref().ok_or_else(invalid)?,
                2048,
                false,
            )?;
        } else if let Some(relation_label) = payload.relation_label.as_deref() {
            text(relation_label, 2048, false)?;
        }
        if action == "membership_update"
            && payload.relation_label.is_none()
            && payload.notes.is_none()
            && !clears_notes
        {
            return Err(invalid());
        }
        if let Some(notes) = payload.notes.as_deref() {
            text(notes, 65536, false)
                .map_err(|error| error.at_diagnostic_stage("payload.notes"))?;
        }
        if action != "membership_attach" && action != "membership_update" {
            return Err(invalid());
        }
    }
    Ok(())
}
fn validate_journal(payload: &JournalPayload, monthly: bool) -> Result<(), XingshiFormalError> {
    text(&payload.title, 2048, false)
        .map_err(|error| error.at_diagnostic_stage("payload.title"))?;
    text(&payload.content, 65536, false)
        .map_err(|error| error.at_diagnostic_stage("payload.content"))?;
    if monthly {
        if let Some(review) = payload.last_month_plan_review.as_deref() {
            text(review, 65536, false)?;
        }
        if let Some(plan) = payload.new_month_plan.as_deref() {
            text(plan, 65536, false)?;
        }
    } else if payload.last_month_plan_review.is_some() || payload.new_month_plan.is_some() {
        return Err(invalid());
    }
    let start = NaiveDate::parse_from_str(&payload.period_start, "%Y-%m-%d")
        .map_err(|_| invalid().at_diagnostic_stage("payload.period"))?;
    let end = NaiveDate::parse_from_str(&payload.period_end, "%Y-%m-%d")
        .map_err(|_| invalid().at_diagnostic_stage("payload.period"))?;
    if start > end {
        return Err(invalid().at_diagnostic_stage("payload.period"));
    }
    Ok(())
}

fn payload<T: for<'de> Deserialize<'de>>(
    request: &BusinessMutationRequest,
) -> Result<T, XingshiFormalError> {
    serde_json::from_value(request.payload.clone().ok_or_else(invalid)?)
        .map_err(|_| invalid().at_diagnostic_stage("payload"))
}

fn payload_with_clear_fields<T: for<'de> Deserialize<'de>>(
    request: &BusinessMutationRequest,
) -> Result<(T, Option<Vec<String>>), XingshiFormalError> {
    let mut value = request.payload.clone().ok_or_else(invalid)?;
    let fields = value.as_object_mut().ok_or_else(invalid)?.remove("clear_fields")
        .map(serde_json::from_value).transpose()
        .map_err(|_| invalid().at_diagnostic_stage("payload.clear_fields"))?;
    let value = serde_json::from_value(value)
        .map_err(|_| invalid().at_diagnostic_stage("payload"))?;
    Ok((value, fields))
}

// (public field name, stored column name, optional replacement). The owner
// selects these static columns; clear_fields values never become SQL names.
type NullableBusinessField = (&'static str, &'static str, Value);

fn validate_clear_fields<'a>(
    requested: Option<&'a [String]>,
    fields: &[NullableBusinessField],
) -> Result<Vec<&'a str>, XingshiFormalError> {
    let Some(requested) = requested else {
        return Ok(Vec::new());
    };
    let invalid_fields = || invalid().at_diagnostic_stage("payload.clear_fields");
    if requested.is_empty() || requested.len() > fields.len() {
        return Err(invalid_fields());
    }
    let mut selected = Vec::with_capacity(requested.len());
    for key in requested {
        if selected.contains(&key.as_str())
            || !fields.iter().any(|(name, _, value)| *name == key.as_str() && value.is_null())
        {
            return Err(invalid_fields());
        }
        selected.push(key.as_str());
    }
    Ok(selected)
}

fn business_fields_match(row: &Value, replacements: Value) -> bool {
    replacements.as_object().is_some_and(|fields| {
        fields.iter().all(|(field, value)| row.get(field) == Some(value))
    })
}

fn nullable_business_fields_match(
    row: &Value,
    fields: &[NullableBusinessField],
    clears: &[&str],
) -> bool {
    fields.iter().all(|(name, column, value)| {
        if clears.contains(name) {
            row.get(*column).is_some_and(Value::is_null)
        } else {
            value.is_null() || row.get(*column) == Some(value)
        }
    })
}

fn target_id(request: &BusinessMutationRequest) -> Result<&str, XingshiFormalError> {
    request.record_id.as_deref().ok_or_else(invalid)
}
fn require_content_identity(
    request: &BusinessMutationRequest,
    row: &Value,
) -> Result<(), XingshiFormalError> {
    let (actual_revision, actual_modified_at) = row_content_identity(row)?;
    let matches = request.expected_revision == Some(actual_revision)
        || request.expected_modified_at_unix_ms == Some(actual_modified_at);
    if !matches {
        return Err(kind(XingshiFormalErrorKind::Conflict));
    }
    Ok(())
}

fn row_content_identity(row: &Value) -> Result<(u64, u64), XingshiFormalError> {
    let actual_revision = u64::try_from(row_revision(row)?).map_err(|_| integrity())?;
    let actual_updated_at = row
        .get("updated_at_unix_ms")
        .and_then(Value::as_i64)
        .and_then(|value| u64::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(integrity)?;
    Ok((actual_revision, actual_revision.max(actual_updated_at)))
}
fn row_revision(row: &Value) -> Result<i64, XingshiFormalError> {
    row.get("revision")
        .and_then(Value::as_i64)
        .filter(|v| *v > 0)
        .ok_or_else(integrity)
}
fn next_row_content_token(row: &Value, now: i64) -> Result<i64, XingshiFormalError> {
    let updated_at = row
        .get("updated_at_unix_ms")
        .and_then(Value::as_i64)
        .filter(|value| *value > 0)
        .ok_or_else(integrity)?;
    next_content_revision_token(now, updated_at, row_revision(row)?)
}
fn journal_binding(
    dataset: &str,
) -> Result<(&'static str, &'static str, &'static str, &'static str), XingshiFormalError> {
    match dataset {
        "weekly_journals" => Ok(("weekly_journals", "weekly", "week_start", "week_end")),
        "monthly_journals" => Ok(("monthly_journals", "monthly", "month_start", "month_end")),
        "yearly_journals" => Ok(("yearly_journals", "yearly", "year_start", "year_end")),
        _ => Err(invalid()),
    }
}
fn direct_id(kind_name: &str, workspace_id: &str, mutation_id: &str) -> String {
    format!(
        "direct:{kind_name}:{}",
        &sha256_parts(&["xingshi.business.mutation.v1", workspace_id, mutation_id])[..40]
    )
}
fn text(value: &str, max: usize, empty: bool) -> Result<(), XingshiFormalError> {
    let count = value.chars().count();
    if (!empty && value.trim().is_empty()) || count > max {
        Err(invalid())
    } else {
        Ok(())
    }
}
fn text_list(
    values: &[String],
    max_items: usize,
    max_chars: usize,
) -> Result<(), XingshiFormalError> {
    if values.len() > max_items {
        return Err(invalid());
    }
    let mut seen = BTreeSet::new();
    for value in values {
        text(value, max_chars, false)?;
        if !seen.insert(value) {
            return Err(invalid());
        }
    }
    Ok(())
}
fn week(value: &str) -> Result<(), XingshiFormalError> {
    if value.len() != 8
        || !value.is_ascii()
        || !value[..4].bytes().all(|byte| byte.is_ascii_digit())
        || &value[4..6] != "-W"
        || !value[6..].bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(invalid());
    }
    let year = value[..4].parse::<i32>().map_err(|_| invalid())?;
    let week = value[6..].parse::<u32>().map_err(|_| invalid())?;
    if chrono::NaiveDate::from_isoywd_opt(year, week, chrono::Weekday::Mon).is_none() {
        return Err(invalid());
    }
    Ok(())
}
fn validate_identifier(value: &str) -> Result<(), XingshiFormalError> {
    let bytes = value.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 160
        || !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(b))
    {
        return Err(invalid());
    }
    Ok(())
}
fn json_text<T: Serialize>(value: &T) -> Result<String, XingshiFormalError> {
    serde_json::to_string(value).map_err(|_| integrity())
}
fn invalid() -> XingshiFormalError {
    kind(XingshiFormalErrorKind::InvalidRequest)
}
fn integrity() -> XingshiFormalError {
    kind(XingshiFormalErrorKind::StorageIntegrity)
}
fn database(_: postgres::Error) -> XingshiFormalError {
    kind(XingshiFormalErrorKind::StorageUnavailable)
}
fn kind(value: XingshiFormalErrorKind) -> XingshiFormalError {
    XingshiFormalError::new(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest;

    #[test]
    fn relationship_receipt_projects_no_effect_only_from_equal_bound_revisions() {
        let receipt = decode_business_mutation_receipt(
            serde_json::json!({
                "dataset": "relationship_records", "action": "update",
                "disposition": "updated", "record_id": "relationship-a",
                "person_id": "PID_A", "revision": 5000, "mutation_id": "mutation-a"
            }),
            "mutation-a",
        )
        .expect("existing durable receipt shape");
        let no_effect = project_business_mutation_effect(receipt.clone(), Some(5), Some(5))
            .expect("equal raw revisions keep the legacy content-time token");
        assert_eq!(no_effect.disposition, "unchanged");
        assert_eq!(no_effect.revision, Some(5000));
        assert_eq!(row_content_identity(&serde_json::json!({
            "revision": 5, "updated_at_unix_ms": 5000,
        })).unwrap(), (5, 5000));

        for (before, after) in [(None, None), (None, Some(5)), (Some(4), Some(5))] {
            assert_eq!(
                project_business_mutation_effect(receipt.clone(), before, after).unwrap(),
                receipt,
            );
        }
        let mut other_dataset = receipt.clone();
        other_dataset.dataset = "formal_memory".to_owned();
        assert_eq!(
            project_business_mutation_effect(other_dataset.clone(), Some(5), Some(5)).unwrap(),
            other_dataset,
        );
        assert!(
            project_business_mutation_effect(receipt, Some(5001), Some(5001)).is_err(),
            "an inconsistent stored CAS token must not become a successful unchanged receipt",
        );
    }

    #[test]
    fn clear_fields_reject_ambiguous_values_without_reinterpreting_omission() {
        let fields = [
            ("notes", "notes", Value::Null),
            ("score", "score", serde_json::json!(80)),
        ];
        for list in [
            vec![],
            vec!["notes".to_owned(), "notes".to_owned()],
            vec!["score".to_owned()],
            vec!["summary".to_owned()],
            vec!["source_refs_json".to_owned()],
        ] {
            assert_eq!(
                validate_clear_fields(Some(&list), &fields).unwrap_err().kind(),
                XingshiFormalErrorKind::InvalidRequest,
            );
        }
        let list = vec!["notes".to_owned()];
        let clears = validate_clear_fields(Some(&list), &fields).unwrap();
        let populated = serde_json::json!({"notes":"keep unless explicitly cleared","score":80});
        assert!(nullable_business_fields_match(&populated, &fields, &[]));
        assert!(!nullable_business_fields_match(&populated, &fields, &clears));
        assert!(nullable_business_fields_match(
            &serde_json::json!({"notes":null,"score":80}), &fields, &clears,
        ));
    }

    #[test]
    fn exact_mutation_receipt_reader_rejects_foreign_id_and_private_expansion() {
        let receipt = serde_json::json!({"dataset": "weekly_journals", "action": "create",
            "disposition": "created", "record_id": "direct:weekly:synthetic", "person_id": null,
            "revision": 1234, "mutation_id": "mutation-original"});
        assert_eq!(decode_business_mutation_receipt(receipt.clone(), "mutation-original")
            .expect("original exact mutation").mutation_id, "mutation-original");
        assert!(decode_business_mutation_receipt(receipt.clone(), "foreign-mutation").is_err());
        for field in ["request_json", "before_row_json", "content"] {
            let mut expanded = receipt.clone();
            expanded[field] = serde_json::json!("private");
            assert!(decode_business_mutation_receipt(expanded, "mutation-original").is_err());
        }
        for (action, disposition) in [("retire", "retired"), ("membership_attach", "membership_attached"),
            ("membership_update", "membership_updated"), ("membership_detach", "membership_detached")]
        {
            let mut existing = receipt.clone();
            existing["dataset"] = serde_json::json!(if action == "retire" { "cognition_records" } else { "social_organizations" });
            existing["action"] = serde_json::json!(action);
            existing["disposition"] = serde_json::json!(disposition);
            assert!(decode_business_mutation_receipt(existing, "mutation-original").is_ok());
        }
        let source = include_str!("business_mutation.rs");
        let reader = source.split_once("    pub fn get_business_mutation_receipt(").unwrap().1
            .split_once("    /// Commits a formal-business mutation").unwrap().0;
        assert!(reader.contains("WHERE workspace_id = $1 AND mutation_id = $2"));
        for forbidden in ["request_json", "before_row_json", ".execute(", "INSERT ", "UPDATE ", "DELETE "] {
            assert!(!reader.contains(forbidden), "receipt reader must not access {forbidden}");
        }
    }

    #[test]
    fn direct_ids_are_request_stable_and_workspace_scoped() {
        assert_eq!(
            direct_id("event", "workspace-a", "request-a"),
            direct_id("event", "workspace-a", "request-a")
        );
        assert_ne!(
            direct_id("event", "workspace-a", "request-a"),
            direct_id("event", "workspace-b", "request-a")
        );
    }

    #[test]
    fn formal_business_save_reauth_binds_the_exact_candidate_before_mutation() {
        let request = FormalBusinessSaveRequest {
            workspace_id: "workspace-a".to_owned(),
            actor_person_id: "PID_ADMIN".to_owned(),
            mutation_id: "mutation-a".to_owned(),
            mutation: BusinessMutationRequest {
                dataset: "event_records".to_owned(),
                action: "create".to_owned(),
                record_id: None,
                person_id: None,
                expected_revision: None,
                expected_modified_at_unix_ms: None,
                payload: Some(serde_json::json!({
                    "summary": "manual event",
                    "occurred_week": "2026-W35",
                })),
                reason: "manual table correction".to_owned(),
                source_refs: vec!["20260827-010203004+0800-000000001A".to_owned()],
            },
            now_unix_ms: 1_000_000,
        };
        let candidate_sha256 =
            formal_business_save_candidate_sha256(&request).expect("valid candidate");
        let receipt = VerifiedFormalBusinessSaveReauth {
            receipt_id: "reauth_business_save_01".to_owned(),
            actor_person_id: request.actor_person_id.clone(),
            proposal_id: format!(
                "{FORMAL_BUSINESS_SAVE_PROPOSAL_PREFIX}{}",
                &candidate_sha256[..32]
            ),
            candidate_sha256: candidate_sha256.clone(),
            purpose: FORMAL_BUSINESS_SAVE_REAUTH_PURPOSE.to_owned(),
            decision: "yes".to_owned(),
            credential_revision: 1,
            issued_at_unix_ms: request.now_unix_ms,
            expires_at_unix_ms: request.now_unix_ms + 300_000,
            authentication_source: Default::default(),
        };
        assert!(
            validate_formal_business_save_reauth(&request, &receipt, &candidate_sha256).is_ok()
        );

        let mut native = receipt.clone();
        let mut principal = sha2::Sha256::new();
        principal.update(b"yichen.native-device-principal.v1\0formal-person\0registered-device");
        native.authentication_source = crate::PrivilegedReauthAuthenticationSource::NativeIdentityLoginV1 {
            formal_identity_person_id:"formal-person".to_owned(), native_principal_id:format!("{:x}", principal.finalize()),
            device_id:"registered-device".to_owned(), identity_public_key:"a".repeat(64), native_epoch:"b".repeat(32),
            database_workspace_id:request.workspace_id.clone(),
        };
        assert!(validate_formal_business_save_reauth(&request, &native, &candidate_sha256).is_ok());
        let mut crossed_purpose = native.clone();
        crossed_purpose.purpose = crate::FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE.to_owned();
        assert!(validate_formal_business_save_reauth(&request, &crossed_purpose, &candidate_sha256).is_err());
        native.candidate_sha256 = "b".repeat(64);
        assert!(validate_formal_business_save_reauth(&request, &native, &candidate_sha256).is_err());

        let mut tampered = receipt;
        tampered.candidate_sha256 = "b".repeat(64);
        assert!(
            validate_formal_business_save_reauth(&request, &tampered, &candidate_sha256).is_err()
        );
    }

    #[test]
    fn journal_dates_must_exist_and_be_ordered() {
        let valid = JournalPayload {
            title: "title".into(),
            content: "body".into(),
            last_month_plan_review: None,
            new_month_plan: None,
            period_start: "2024-02-29".into(),
            period_end: "2024-03-01".into(),
        };
        assert!(validate_journal(&valid, false).is_ok());
        let invalid = JournalPayload {
            period_start: "2023-02-29".into(),
            ..valid
        };
        assert_eq!(
            validate_journal(&invalid, false)
                .expect_err("invalid date")
                .kind(),
            XingshiFormalErrorKind::InvalidRequest
        );
    }

    #[test]
    fn optional_business_values_are_omitted_instead_of_encoded_as_empty() {
        assert!(
            validate_event(&EventPayload {
                summary: "event".into(),
                notes: Some("   ".into()),
                score: None,
                occurred_week: "2026-W35".into(),
            })
            .is_err()
        );
        assert!(
            validate_event(&EventPayload {
                summary: "event".into(),
                notes: None,
                score: Some(0),
                occurred_week: "2026-W35".into(),
            })
            .is_err()
        );

        assert!(
            validate_cognition(&CognitionPayload {
                content: "cognition".into(),
                notes: None,
                score: None,
                tags: Some(Vec::new()),
                classification_basis: None,
                short_summary: None,
                domain: None,
                action_hint: None,
            })
            .is_err()
        );
        assert!(
            validate_temporary(&TemporaryKnowledgePayload {
                content: "knowledge".into(),
                classification_basis: None,
                notes: Some("\t".into()),
                tags: None,
            })
            .is_err()
        );
        assert!(
            validate_organization(&OrganizationPayload {
                organization_kind: "group".into(),
                title: "organization".into(),
                perception: None,
                member_notes: None,
                acquaintance_notes: None,
                memo: None,
                tags: Some(Vec::new()),
            })
            .is_err()
        );
        assert!(
            validate_membership(
                &MembershipPayload {
                    person_record_id: "person-1".into(),
                    relation_label: Some("member".into()),
                    notes: Some(" ".into()),
                },
                "membership_attach",
                false,
            )
            .is_err()
        );

        let monthly = JournalPayload {
            title: "month".into(),
            content: "summary".into(),
            last_month_plan_review: None,
            new_month_plan: None,
            period_start: "2026-08-01".into(),
            period_end: "2026-08-31".into(),
        };
        assert!(validate_journal(&monthly, true).is_ok());
        assert!(
            validate_journal(
                &JournalPayload {
                    new_month_plan: Some(" ".into()),
                    ..monthly
                },
                true,
            )
            .is_err()
        );
    }

    #[test]
    fn ordinary_source_refs_are_explicit_and_empty_only_for_journal_actions() {
        for (dataset, actions, allow_empty) in [
            ("event_records", &["create", "update", "delete"][..], false),
            ("cognition_records", &["create", "update", "retire"][..], false),
            ("temporary_knowledge", &["create", "update", "delete"][..], false),
            ("relationship_records", &["create", "update", "delete"][..], false),
            ("social_organizations", &["create", "update", "delete", "membership_attach", "membership_update", "membership_detach"][..], false),
            ("weekly_journals", &["create", "update", "delete"][..], true),
            ("monthly_journals", &["create", "update", "delete"][..], true),
            ("yearly_journals", &["create", "update", "delete"][..], true),
        ] {
            for &action in actions {
                let relationship_target = dataset == "relationship_records" && action != "create";
                let mut request = BusinessMutationRequest {
                    dataset: dataset.into(),
                    action: action.into(),
                    record_id: (action != "create" && !relationship_target).then(|| "record-1".into()),
                    person_id: relationship_target.then(|| "PID_TARGET".into()),
                    expected_revision: (action != "create").then_some(1),
                    expected_modified_at_unix_ms: None,
                    payload: (!matches!(action, "delete" | "retire")).then(|| serde_json::json!({})),
                    reason: "ordinary reference contract".into(),
                    source_refs: Vec::new(),
                };
                assert_eq!(validate_request(&request).is_ok(), allow_empty, "{dataset}/{action}");
                let mut omitted = serde_json::to_value(&request).expect("request JSON");
                omitted.as_object_mut().unwrap().remove("source_refs");
                assert!(serde_json::from_value::<BusinessMutationRequest>(omitted).is_err());
                for refs in [
                    vec!["20260827-010203004+0800-000000001A".into()],
                    (0..MAX_SOURCE_REFS).map(|index| format!("source:{index}")).collect(),
                ] {
                    request.source_refs = refs;
                    validate_request(&request).expect("supplied references retain the existing syntax contract");
                }
                for refs in [
                    vec!["source with spaces".into()],
                    vec!["source:1".into(), "source:1".into()],
                    (0..=MAX_SOURCE_REFS).map(|index| format!("source:{index}")).collect(),
                ] {
                    request.source_refs = refs;
                    assert_eq!(
                        validate_request(&request).expect_err("invalid supplied references").kind(),
                        XingshiFormalErrorKind::InvalidRequest,
                        "{dataset}/{action}",
                    );
                }
                request.action = "replace".into();
                request.source_refs = vec!["source:1".into()];
                assert!(validate_request(&request).is_err(), "replace is not an ordinary action");
            }
        }
    }

    #[test]
    fn relationship_channel_patch_computes_the_internal_account_key() {
        let patch: RelationshipPatch = serde_json::from_value(serde_json::json!({
            "channel_identities": [{
                "action": "upsert",
                "ingress_domain": "external_channel",
                "stable_endpoint": "qq:30003",
                "channel_account_id": "2317025915"
            }]
        }))
        .expect("neutral channel patch");
        let row = serde_json::json!({
            "objective_identity_attributes_json": {"real_name": "测试人物"},
            "channel_identity_index_json": {},
            "objective_relationships_json": [],
            "subjective_relationships_json": [],
            "subjective_affinity": 0,
            "knowledge_and_experiences_json": [],
            "long_term_summary": "已建立稳定认识。",
            "temporary_notes": null,
            "occurred_week": "2026-W35"
        });

        let merged = merge_relationship_patch(&row, patch).expect("merged relationship");
        let key = runtime_identity_account_key("external_channel", "qq:30003", "2317025915")
            .expect("account key");
        assert_eq!(
            merged.channel_identity_index.get(&key).map(String::as_str),
            Some("2317025915")
        );
        assert_eq!(
            merged
                .objective_identity_attributes
                .get("real_name")
                .map(String::as_str),
            Some("测试人物")
        );
    }

    fn relationship_row() -> Value {
        serde_json::json!({
            "objective_identity_attributes_json": {
                "real_name": "原姓名",
                "display_name": "原昵称",
                "account_name": "原账户"
            },
            "channel_identity_index_json": {"qq": "10001"},
            "objective_relationships_json": [],
            "subjective_relationships_json": [],
            "subjective_affinity": 0,
            "knowledge_and_experiences_json": [],
            "long_term_summary": "已建立稳定认识。",
            "temporary_notes": null,
            "occurred_week": "2026-W35"
        })
    }

    #[test]
    fn relationship_patch_preserves_only_trusted_bootstrap_week() {
        let mut row = relationship_row();
        row["occurred_week"] = serde_json::json!("system_bootstrap");
        row["creation_provenance_kind"] = serde_json::json!("system_bootstrap");
        row["creation_bootstrap_ref"] = serde_json::json!("a".repeat(64));
        for value in [
            serde_json::json!({"temporary_notes": "updated note"}),
            serde_json::json!({"objective_identity_attributes": {"gender": "confirmed"}}),
        ] {
            let patch = serde_json::from_value(value).expect("patch");
            let merged = merge_relationship_patch(&row, patch).expect("trusted bootstrap merge");
            validate_relationship(&merged).expect("valid bootstrap update");
            assert_eq!(merged.occurred_week, "system_bootstrap");
        }
        for (field, value) in [
            ("creation_provenance_kind", serde_json::json!("formal_run")),
            ("creation_bootstrap_ref", serde_json::json!(null)),
            (
                "creation_bootstrap_ref",
                serde_json::json!("not-a-bootstrap-proof"),
            ),
        ] {
            let mut untrusted = row.clone();
            untrusted[field] = value;
            assert_eq!(
                merge_relationship_week(&untrusted, None)
                    .expect_err("untrusted marker")
                    .kind(),
                XingshiFormalErrorKind::StorageIntegrity
            );
        }
        for value in [
            "system_bootstrap",
            "2026-W99",
            "2026-W+1",
            "1\u{4e2d}\u{4e2d}a",
        ] {
            let error = merge_relationship_week(&row, Some(value.to_owned()))
                .expect_err("model cannot submit a marker or malformed week");
            assert_eq!(error.kind(), XingshiFormalErrorKind::InvalidRequest);
            assert_eq!(error.diagnostic_stage(), Some("payload.occurred_week"));
        }
        assert_eq!(
            merge_relationship_week(&row, Some("2026-W35".into()))
                .expect("valid relationship week"),
            "2026-W35"
        );
        assert!(
            serde_json::from_value::<RelationshipPatch>(serde_json::json!({
                "creation_provenance_kind": "system_bootstrap", "temporary_notes": "forged"
            }))
            .is_err()
        );
    }

    #[test]
    fn relationship_sparse_update_preserves_existing_formal_notes_without_widening_input() {
        let mut row = relationship_row();
        row["temporary_notes"] = serde_json::json!("a".repeat(65_537));
        let patch = serde_json::from_value(serde_json::json!({
            "objective_identity_attributes": {"gender": "confirmed"}
        }))
        .expect("sparse identity patch");
        let merged = merge_relationship_patch(&row, patch).expect("unrelated field update");
        validate_relationship(&merged).expect("stored formal notes remain unchanged");
        assert_eq!(
            merged.temporary_notes.as_deref(),
            row["temporary_notes"].as_str()
        );
        let patch =
            serde_json::from_value(serde_json::json!({"temporary_notes":"b".repeat(65_537)}))
                .expect("oversized notes patch shape");
        let error = merge_relationship_patch(&row, patch).expect_err("new input keeps its limit");
        assert_eq!(error.diagnostic_stage(), Some("payload.temporary_notes"));
        let patch = serde_json::from_value(serde_json::json!({"clear_temporary_notes":true}))
            .expect("clear notes patch");
        assert_eq!(
            merge_relationship_patch(&row, patch)
                .expect("clear existing formal notes")
                .temporary_notes,
            None
        );
    }

    #[test]
    fn business_validation_reports_static_field_stages() {
        let oversized: CognitionPayload = serde_json::from_value(serde_json::json!({
            "content": "a".repeat(65_537)
        }))
        .expect("oversized cognition payload shape");
        assert_eq!(
            validate_cognition(&oversized)
                .expect_err("oversized cognition rejected")
                .diagnostic_stage(),
            Some("payload.content")
        );
        let invalid: JournalPayload = serde_json::from_value(serde_json::json!({
            "title":"journal", "content":"body", "period_start":"2026-09-02", "period_end":"2026-09-01"
        })).expect("invalid journal period payload shape");
        assert_eq!(
            validate_journal(&invalid, false)
                .expect_err("reversed journal period rejected")
                .diagnostic_stage(),
            Some("payload.period")
        );
    }

    #[test]
    fn relationship_identity_patch_merges_keys_without_clearing_existing_identity() {
        let patch: RelationshipPatch = serde_json::from_value(serde_json::json!({
            "objective_identity_attributes": {"real_name": "已确认姓名"}
        }))
        .expect("partial identity patch");

        let merged = merge_relationship_patch(&relationship_row(), patch).expect("merged record");

        assert_eq!(
            merged.objective_identity_attributes,
            BTreeMap::from([
                ("account_name".to_owned(), "原账户".to_owned()),
                ("display_name".to_owned(), "原昵称".to_owned()),
                ("real_name".to_owned(), "已确认姓名".to_owned()),
            ])
        );
        validate_relationship(&merged).expect("objective identity remains valid");
    }

    #[test]
    fn relationship_identity_patch_removes_only_explicit_valid_objective_keys() {
        let row = relationship_row();
        let patch = serde_json::from_value(serde_json::json!({
            "remove_objective_identity_attribute_keys": ["account_name", "missing"],
            "objective_identity_attributes": {"display_name": "new display name"}
        })).expect("explicit remove and disjoint set");
        let result = merge_relationship_patch(&row, patch).expect("apply exact-key removals");
        assert!(!result.objective_identity_attributes.contains_key("account_name"));
        assert_eq!(result.objective_identity_attributes["display_name"], "new display name");
        assert_eq!(result.objective_identity_attributes["real_name"], "原姓名");
        assert_eq!(result.channel_identity_index, row_value(&row, "channel_identity_index_json").unwrap());

        for keys in [
            serde_json::json!([]), serde_json::json!(["account_name", "account_name"]),
            serde_json::json!([" "]), serde_json::json!(["person_id"]),
            serde_json::json!(["a\0b"]), serde_json::json!(["a".repeat(161)]),
        ] {
            let patch = serde_json::from_value(serde_json::json!({
                "remove_objective_identity_attribute_keys": keys,
            })).expect("typed removal request");
            assert_eq!(merge_relationship_patch(&row, patch).unwrap_err().kind(),
                XingshiFormalErrorKind::InvalidRequest);
        }
        let conflicting_patch = serde_json::from_value(serde_json::json!({
            "remove_objective_identity_attribute_keys": ["account_name"],
            "objective_identity_attributes": {"account_name": "cannot set and remove"}
        })).unwrap();
        assert_eq!(merge_relationship_patch(&row, conflicting_patch).unwrap_err().kind(),
            XingshiFormalErrorKind::InvalidRequest);
        for keys in [Value::Null, serde_json::json!("account_name"), serde_json::json!([1])] {
            assert!(serde_json::from_value::<RelationshipPatch>(serde_json::json!({
                "remove_objective_identity_attribute_keys": keys,
            })).is_err());
        }
    }

    #[test]
    fn relationship_non_identity_patch_preserves_objective_identity() {
        let patch: RelationshipPatch = serde_json::from_value(serde_json::json!({
            "temporary_notes": "只修改备忘"
        }))
        .expect("partial relationship patch");

        let merged = merge_relationship_patch(&relationship_row(), patch).expect("merged record");

        assert_eq!(
            merged
                .objective_identity_attributes
                .get("real_name")
                .map(String::as_str),
            Some("原姓名")
        );
        validate_relationship(&merged).expect("final record remains valid");
    }

    #[test]
    fn relationship_temporary_notes_use_explicit_set_and_clear_actions() {
        let set: RelationshipPatch = serde_json::from_value(serde_json::json!({
            "temporary_notes": "下次对话核对这件事"
        }))
        .expect("temporary note set");
        let set = merge_relationship_patch(&relationship_row(), set).expect("set note");
        assert_eq!(set.temporary_notes.as_deref(), Some("下次对话核对这件事"));

        let clear: RelationshipPatch = serde_json::from_value(serde_json::json!({
            "clear_temporary_notes": true
        }))
        .expect("temporary note clear");
        let clear = merge_relationship_patch(&relationship_row(), clear).expect("clear note");
        assert_eq!(clear.temporary_notes, None);

        for invalid_patch in [
            serde_json::json!({"clear_temporary_notes": false}),
            serde_json::json!({
                "temporary_notes": "新备注",
                "clear_temporary_notes": true
            }),
        ] {
            let patch: RelationshipPatch =
                serde_json::from_value(invalid_patch).expect("patch schema");
            assert_eq!(
                merge_relationship_patch(&relationship_row(), patch)
                    .expect_err("ambiguous temporary-note action must fail")
                    .kind(),
                XingshiFormalErrorKind::InvalidRequest
            );
        }
    }

    #[test]
    fn relationship_person_edges_are_an_explicit_replaceable_field() {
        let patch: RelationshipPatch = serde_json::from_value(serde_json::json!({
            "person_relationships": [{
                "target_person_id": "PID_TARGET",
                "relation_labels": ["朋友"],
                "source_refs": ["relationship:acceptance"]
            }]
        }))
        .expect("person relationship patch");
        let merged = merge_relationship_patch(&relationship_row(), patch).expect("merged record");
        validate_relationship(&merged).expect("valid directed relationship");
        assert_eq!(
            merged
                .person_relationships
                .as_ref()
                .expect("explicit replacement")
                .first()
                .map(|edge| edge.target_person_id.as_str()),
            Some("PID_TARGET")
        );

        let clear: RelationshipPatch = serde_json::from_value(serde_json::json!({
            "person_relationships": []
        }))
        .expect("explicit empty replacement");
        let cleared =
            merge_relationship_patch(&relationship_row(), clear).expect("clear record edges");
        assert!(
            cleared
                .person_relationships
                .as_ref()
                .is_some_and(Vec::is_empty)
        );
        validate_relationship(&cleared).expect("empty edge list is a legal clear");
    }

    #[test]
    fn relationship_person_edges_reject_duplicate_targets_and_incomplete_edges() {
        let duplicate: RelationshipPatch = serde_json::from_value(serde_json::json!({
            "person_relationships": [
                {"target_person_id":"PID_TARGET","relation_labels":["朋友"],"source_refs":["relationship:a"]},
                {"target_person_id":"PID_TARGET","relation_labels":["同学"],"source_refs":["relationship:b"]}
            ]
        }))
        .expect("duplicate patch schema");
        let duplicate =
            merge_relationship_patch(&relationship_row(), duplicate).expect("structural merge");
        assert_eq!(
            validate_relationship(&duplicate)
                .expect_err("duplicate directed target must fail")
                .kind(),
            XingshiFormalErrorKind::InvalidRequest
        );

        let incomplete: RelationshipPatch = serde_json::from_value(serde_json::json!({
            "person_relationships": [{
                "target_person_id": "PID_TARGET",
                "relation_labels": [],
                "source_refs": ["relationship:a"]
            }]
        }))
        .expect("incomplete patch schema");
        let incomplete =
            merge_relationship_patch(&relationship_row(), incomplete).expect("structural merge");
        assert_eq!(
            validate_relationship(&incomplete)
                .expect_err("empty relation labels must fail")
                .kind(),
            XingshiFormalErrorKind::InvalidRequest
        );

        let no_source: RelationshipPatch = serde_json::from_value(serde_json::json!({
            "person_relationships": [{
                "target_person_id": "PID_TARGET",
                "relation_labels": ["friend"],
                "source_refs": []
            }]
        }))
        .expect("empty edge source schema");
        let no_source = merge_relationship_patch(&relationship_row(), no_source)
            .expect("structural merge");
        assert_eq!(
            validate_relationship(&no_source)
                .expect_err("an ordinary directed edge still needs a source")
                .kind(),
            XingshiFormalErrorKind::InvalidRequest
        );
    }

    #[test]
    fn relationship_person_edges_and_mutations_accept_canonical_memory_ids() {
        const MEMORY_ID: &str = "20260827-010203004+0800-000000001A";
        let patch: RelationshipPatch = serde_json::from_value(serde_json::json!({
            "person_relationships": [{
                "target_person_id": "PID_TARGET",
                "relation_labels": ["朋友"],
                "source_refs": [MEMORY_ID]
            }]
        }))
        .expect("canonical memory reference patch schema");
        let merged =
            merge_relationship_patch(&relationship_row(), patch).expect("structural merge");
        validate_relationship(&merged).expect("canonical memory reference is valid on an edge");

        validate_request(&BusinessMutationRequest {
            dataset: "event_records".to_owned(),
            action: "create".to_owned(),
            record_id: None,
            person_id: None,
            expected_revision: None,
            expected_modified_at_unix_ms: None,
            payload: Some(serde_json::json!({"ignored": "by request validation"})),
            reason: "canonical formal-memory provenance".to_owned(),
            source_refs: vec![MEMORY_ID.to_owned()],
        })
        .expect("canonical memory reference is valid on a business mutation");
    }

    #[test]
    fn relationship_patch_rejects_empty_payload_but_objective_identity_can_be_unfilled() {
        let empty: RelationshipPatch =
            serde_json::from_value(serde_json::json!({})).expect("empty patch schema");
        let error = match merge_relationship_patch(&relationship_row(), empty) {
            Ok(_) => panic!("empty patch must fail"),
            Err(error) => error,
        };
        assert_eq!(error.kind(), XingshiFormalErrorKind::InvalidRequest);

        let empty_identity: RelationshipPatch = serde_json::from_value(serde_json::json!({
            "objective_identity_attributes": {}
        }))
        .expect("empty nested identity patch schema");
        let merged = merge_relationship_patch(&relationship_row(), empty_identity)
            .expect("empty objective attributes preserve existing data");
        validate_relationship(&merged).expect("unfilled attributes are allowed");

        let mut row_without_legal_name = relationship_row();
        row_without_legal_name["objective_identity_attributes_json"] =
            serde_json::json!({"display_name": "稳定昵称"});
        let patch: RelationshipPatch = serde_json::from_value(serde_json::json!({
            "temporary_notes": "已由稳定称呼指认"
        }))
        .expect("non-identity patch");
        let merged =
            merge_relationship_patch(&row_without_legal_name, patch).expect("merge is structural");
        validate_relationship(&merged).expect("one stable objective identity is sufficient");

        let mut row_without_identity = relationship_row();
        row_without_identity["objective_identity_attributes_json"] = serde_json::json!({});
        let patch: RelationshipPatch = serde_json::from_value(serde_json::json!({
            "temporary_notes": "缺少可指认的客观身份"
        }))
        .expect("non-identity patch");
        let merged =
            merge_relationship_patch(&row_without_identity, patch).expect("merge is structural");
        validate_relationship(&merged)
            .expect("channel binding does not require objective attributes");
    }

    #[test]
    fn reserved_self_nicknames_can_be_replaced_or_cleared_but_omission_preserves() {
        let mut row = relationship_row();
        let mut account = serde_json::json!({
            "action": "upsert", "ingress_domain": "system_internal",
            "stable_endpoint": "module:beichen", "channel_account_id": "beichen:self",
        });
        let group = crate::channel_identities::channel_identity_group_key("system_internal", "module:beichen");
        let apply = |row: &Value, account: &Value| {
            let patch = serde_json::from_value(serde_json::json!({"channel_identities":[account]}))
                .expect("self-account nickname patch");
            merge_relationship_patch(row, patch).expect("merge self-account nickname list")
        };
        account["nicknames"] = serde_json::json!(["old"]);
        let initial = apply(&row, &account);
        row["channel_identity_index_json"] = serde_json::json!(initial.channel_identity_index);
        row["channel_identities_json"] = serde_json::json!(initial.channel_identities);

        account.as_object_mut().unwrap().remove("nicknames");
        assert_eq!(apply(&row, &account).channel_identities[&group].nicknames, ["old"]);
        account["nicknames"] = serde_json::json!(["new", "new"]);
        assert_eq!(apply(&row, &account).channel_identities[&group].nicknames, ["new"]);
        account["nicknames"] = serde_json::json!([]);
        assert!(apply(&row, &account).channel_identities[&group].nicknames.is_empty());
        account["nicknames"] = Value::Null;
        assert!(serde_json::from_value::<RelationshipPatch>(serde_json::json!({
            "channel_identities": [account],
        })).is_err());
    }

    #[test]
    fn channel_profiles_keep_multiple_ids_and_names_outside_objective_identity() {
        let mut row = relationship_row();
        row["objective_identity_attributes_json"] = serde_json::json!({});
        let patch = serde_json::from_value(serde_json::json!({"channel_identities": [
            {"action":"upsert","ingress_domain":"external_channel","stable_endpoint":"qq:99999","channel_account_id":"10002","nicknames":["same nickname"],"attributes":{"avatar":["asset://one"]}},
            {"action":"upsert","ingress_domain":"external_channel","stable_endpoint":"qq:99999","channel_account_id":"10003","nicknames":["same nickname","other nickname"]}
        ]})).expect("multi account patch");
        let merged = merge_relationship_patch(&row, patch).expect("merge profiles");
        validate_relationship(&merged).expect("consistent authority metadata");
        assert!(merged.objective_identity_attributes.is_empty());
        assert_eq!(merged.channel_identities["qq"].account_ids.len(), 2);
        assert_eq!(merged.channel_identities["qq"].nicknames.len(), 2);
        row["channel_identity_index_json"] = serde_json::json!(merged.channel_identity_index);
        row["channel_identities_json"] = serde_json::json!(merged.channel_identities);
        let patch = serde_json::from_value(serde_json::json!({
            "objective_identity_attributes": {
                "nickname": "A sourced personal alias",
                "\u{5916}\u{53f7}": "A confirmed general alias",
                "\u{5b57}\u{53f7}": "A confirmed style name"
            }
        }))
        .expect("custom objective labels");
        let updated =
            merge_relationship_patch(&row, patch).expect("retain custom objective labels");
        validate_relationship(&updated).expect("objective labels are not identifiers");
        assert_eq!(
            updated.objective_identity_attributes["nickname"],
            "A sourced personal alias"
        );
        assert_eq!(
            updated.channel_identity_index,
            merged.channel_identity_index
        );
        assert_eq!(updated.channel_identities, merged.channel_identities);
        for key in [
            "person_id",
            "account_id",
            "stable_endpoint",
            "yichen_native_principal_id",
        ] {
            let patch = serde_json::from_value(
                serde_json::json!({"objective_identity_attributes": {key:"not objective"}}),
            )
            .expect("patch shape");
            let error = merge_relationship_patch(&row, patch)
                .expect_err("channel field cannot be placed in objective attributes");
            assert_eq!(
                error.diagnostic_stage(),
                Some("payload.objective_identity_attributes")
            );
        }
    }
    #[test]
    fn row_capabilities_share_dataset_actions_without_treating_provenance_as_permission() {
        for dataset in ["event_records", "temporary_knowledge", "weekly_journals", "monthly_journals", "yearly_journals"] {
            let direct = business_row_mutation_capabilities(dataset, &serde_json::json!({"record_id":"arbitrary"}));
            let formal = business_row_mutation_capabilities(dataset, &serde_json::json!({"record_id":"arbitrary", "origin_run_id":"real-formal-run"}));
            assert_eq!(direct, formal);
            assert_eq!(formal["allowed_actions"], serde_json::json!(["update", "delete"]));
        }
        assert_eq!(business_row_mutation_capabilities("cognition_records", &Value::Null)["allowed_actions"],
            serde_json::json!(["update", "retire"]));
        assert_eq!(business_row_mutation_capabilities("relationship_records", &Value::Null)["allowed_actions"],
            serde_json::json!(["update", "delete"]));
        let own = business_row_mutation_capabilities("relationship_records", &serde_json::json!({
            "person_id": crate::BEICHEN_SELF_PERSON_ID,
        }));
        assert_eq!(own["allowed_actions"], serde_json::json!(["update"]));
        assert_eq!(own["denied_actions"]["delete"], "xingshi.business.person_delete_protected");
        for dataset in ["formal_memory", "formal_memory_dialogue", "relationship_account_bindings",
            "relationship_person_edges", "cognition_fast_map", "governance_votes", "social_organization_memberships"] {
            assert_eq!(business_row_mutation_capabilities(dataset, &Value::Null)["allowed_actions"], serde_json::json!([]));
        }
        let populated = business_row_mutation_capabilities("social_organizations", &serde_json::json!({"member_count":1}));
        assert_eq!(populated["denied_actions"]["delete"], "xingshi.business.organization_has_members");
        assert!(!populated["allowed_actions"].as_array().unwrap().contains(&serde_json::json!("delete")));
        let empty = business_row_mutation_capabilities("social_organizations", &serde_json::json!({"memberships":[]}));
        assert!(empty["allowed_actions"].as_array().unwrap().contains(&serde_json::json!("delete")));
        let unknown = business_row_mutation_capabilities("social_organizations", &Value::Null);
        assert_eq!(unknown["denied_actions"]["delete"], "xingshi.business.organization_dependencies_unavailable");
        let damaged = business_row_mutation_capabilities("weekly_journals", &serde_json::json!({"restore_error":{}}));
        assert_eq!(damaged["allowed_actions"], serde_json::json!([]));
    }
}
