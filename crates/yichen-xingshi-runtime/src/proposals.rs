use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::canonical::{canonical_json_bytes, sha256_bytes, sha256_parts};
use crate::model::{
    MAX_IDENTIFIER_BYTES, MAX_TEXT_BYTES, validate_hash, validate_identifier, validate_text,
};
use crate::organizer::validate_memory_id_or_alias;
use crate::{XingshiFormalError, XingshiFormalErrorKind};

const MAX_PROPOSALS: usize = 10_000;
const MAX_SOURCE_REFS: usize = 128;
const MAX_JOURNAL_SOURCE_REFS: usize = 1_024;
const MAX_COGNITION_OLD_REFS: usize = 32_768;
const MAX_PROPOSAL_WIRE_BYTES: usize = 512 * 1024 * 1024;
const MAX_TAGS: usize = 32;
const MAX_OPERATIONS: usize = 128;
const MAX_SHORT_TEXT_BYTES: usize = 8_192;
const MAX_BUSINESS_CONTENT_CHARACTERS: usize = 65_536;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventProposal {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub existing_event_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<u8>,
    pub source_refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CognitionPayload {
    pub cognition_id: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_hint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CognitionProposal {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
    pub payload: CognitionPayload,
    #[serde(default)]
    pub source_refs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub classification_basis: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CognitionOldRef {
    pub cognition_id: String,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CognitionOperationKind {
    Create,
    Replace,
    Merge,
    Split,
    Retag,
    Reweight,
    Retire,
    NoChange,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CognitionOperation {
    pub operation_id: String,
    pub kind: CognitionOperationKind,
    pub old_cognition_ids: Vec<String>,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CognitionRevisionProposal {
    pub candidate_id: String,
    pub revision_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_cognition: Option<CognitionPayload>,
    pub all_old_refs: Vec<CognitionOldRef>,
    pub model_judgment: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_reasoning: Option<String>,
    pub operations: Vec<CognitionOperation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalMode {
    TaskBoundDirect,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelationshipProposal {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub objective_identity_attributes: Option<BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_identity_index: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_identities: Option<crate::ChannelIdentities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_identity_patches: Option<Vec<ChannelIdentityPatchProposal>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub objective_relationships: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subjective_relationships: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subjective_affinity: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub knowledge_and_experiences: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub long_term_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temporary_notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clear_temporary_notes: Option<bool>,
    pub occurred_week: String,
    #[serde(default)]
    pub source_refs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person_relationships: Option<Vec<PersonRelationshipEdgeProposal>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person_relationship_patches: Option<Vec<PersonRelationshipEdgePatchProposal>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

/// A directed edge selected by a saved person, exact channel, or task-local candidate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonRelationshipEdgeProposal {
    pub target_person_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_candidate_id: Option<String>,
    pub target_channel_identity: Option<ChannelIdentitySelector>,
    pub relation_labels: Vec<String>,
    #[serde(default)]
    pub source_refs: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonRelationshipPatchOperation {
    Upsert,
    Remove,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonRelationshipEdgePatchProposal {
    pub operation: PersonRelationshipPatchOperation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_person_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_candidate_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_channel_identity: Option<ChannelIdentitySelector>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relation_labels: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_refs: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelIdentitySelector {
    pub key: String,
    pub value: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelIdentityPatchOperation {
    Upsert,
    Remove,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelIdentityPatchProposal {
    pub operation: ChannelIdentityPatchOperation,
    pub channel_identity: ChannelIdentitySelector,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemporaryKnowledgeOperation {
    #[default]
    Create,
    Update,
    Delete,
}

impl TemporaryKnowledgeOperation {
    fn is_create(&self) -> bool {
        *self == Self::Create
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemporaryKnowledgeProposal {
    #[serde(default, skip_serializing_if = "TemporaryKnowledgeOperation::is_create")]
    pub operation: TemporaryKnowledgeOperation,
    pub knowledge_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub classification_basis: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub source_refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SocialOrganizationProposal {
    pub organization_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
    pub organization_kind: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub perception: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member_notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acquaintance_notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub source_refs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SocialOrganizationMembershipProposal {
    pub organization_id: String,
    pub operation: OrganizationMembershipOperation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person_channel_identity: Option<ChannelIdentitySelector>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub person_candidate_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relation_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default)]
    pub source_refs: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrganizationMembershipOperation {
    Upsert,
    Remove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalKind {
    Weekly,
    Monthly,
    Yearly,
}

impl JournalKind {
    pub(crate) const fn table_name(self) -> &'static str {
        match self {
            Self::Weekly => "weekly_journals",
            Self::Monthly => "monthly_journals",
            Self::Yearly => "yearly_journals",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JournalProposal {
    pub kind: JournalKind,
    pub journal_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
    pub title: String,
    pub content: String,
    pub period_start: String,
    pub period_end: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_month_plan_review: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_month_plan: Option<String>,
    #[serde(default)]
    pub source_refs: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskBoundReflectionDisposition {
    NoChange,
    UpdateReference,
    ReplacePersonaPrompt,
    ReplaceWorkModePrompt,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskBoundReflectionDraft {
    pub schema_version: u32,
    pub preview_receipt_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_coverage_sha256: Option<String>,
    pub disposition: TaskBoundReflectionDisposition,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<u8>,
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_mode_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_utf8: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalEnvelope {
    pub schema_version: u32,
    pub run_id: String,
    pub step_id: String,
    pub source_manifest_sha256: String,
    pub proposal_mode: ProposalMode,
    pub events: Vec<EventProposal>,
    pub cognitions: Vec<CognitionProposal>,
    pub cognition_revisions: Vec<CognitionRevisionProposal>,
    pub relationships: Vec<RelationshipProposal>,
    #[serde(default)]
    pub temporary_knowledge: Vec<TemporaryKnowledgeProposal>,
    #[serde(default)]
    pub organizations: Vec<SocialOrganizationProposal>,
    #[serde(default)]
    pub organization_memberships: Vec<SocialOrganizationMembershipProposal>,
    pub journals: Vec<JournalProposal>,
    #[serde(deserialize_with = "deserialize_explicit_self_reflection")]
    pub self_reflection: Option<TaskBoundReflectionDraft>,
}

fn deserialize_explicit_self_reflection<'de, D>(
    deserializer: D,
) -> Result<Option<TaskBoundReflectionDraft>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<TaskBoundReflectionDraft>::deserialize(deserializer)
}

impl ProposalEnvelope {
    #[must_use]
    pub fn is_task_bound_direct(&self) -> bool {
        self.proposal_mode == ProposalMode::TaskBoundDirect
    }
}

#[derive(Clone, Debug)]
pub struct ValidatedCommitBatch {
    envelope: ProposalEnvelope,
    output_sha256: String,
    commit_id: String,
}

impl ValidatedCommitBatch {
    #[must_use]
    pub fn envelope(&self) -> &ProposalEnvelope {
        &self.envelope
    }

    #[must_use]
    pub fn output_sha256(&self) -> &str {
        &self.output_sha256
    }

    #[must_use]
    pub fn commit_id(&self) -> &str {
        &self.commit_id
    }
}

pub fn validate_proposal_envelope(
    envelope: ProposalEnvelope,
) -> Result<ValidatedCommitBatch, XingshiFormalError> {
    validate_identifier(&envelope.run_id)?;
    validate_identifier(&envelope.step_id)?;
    validate_hash(&envelope.source_manifest_sha256)?;
    if let Some(reflection) = envelope.self_reflection.as_ref() {
        validate_task_bound_reflection_draft(reflection)?;
    }
    let total = envelope
        .events
        .len()
        .saturating_add(envelope.cognitions.len())
        .saturating_add(envelope.cognition_revisions.len())
        .saturating_add(envelope.relationships.len())
        .saturating_add(envelope.temporary_knowledge.len())
        .saturating_add(envelope.organizations.len())
        .saturating_add(envelope.organization_memberships.len())
        .saturating_add(envelope.journals.len());
    if envelope.schema_version != 1 || total > MAX_PROPOSALS {
        return invalid();
    }

    if envelope.proposal_mode != ProposalMode::TaskBoundDirect {
        return invalid();
    }

    validate_events(&envelope.events)?;
    validate_cognitions(&envelope.cognitions, &envelope.cognition_revisions)?;
    validate_relationships(&envelope.relationships)?;
    validate_temporary_knowledge(&envelope.temporary_knowledge)?;
    validate_organizations(&envelope.organizations)?;
    validate_organization_memberships(&envelope.organization_memberships)?;
    let candidates = envelope.relationships.iter()
        .filter_map(|relationship| relationship.candidate_id.as_deref())
        .collect::<BTreeSet<_>>();
    if envelope.relationships.iter().any(|relationship| {
        relationship.person_relationship_patches.iter().flatten().any(|patch| {
            patch.target_candidate_id.as_deref().is_some_and(|target| !candidates.contains(target))
        })
    }) || envelope.organization_memberships.iter().any(|membership| {
        membership.person_candidate_id.as_deref().is_some_and(|target| !candidates.contains(target))
    }) {
        return invalid();
    }
    validate_journals(&envelope.journals)?;

    let canonical_envelope = canonical_json_bytes(&envelope)?;
    if canonical_envelope.len() > MAX_PROPOSAL_WIRE_BYTES {
        return invalid();
    }
    let output_sha256 = sha256_bytes(&canonical_envelope);
    let commit_id = format!(
        "xcommit_{}",
        sha256_parts(&[&envelope.run_id, &envelope.step_id, &output_sha256])
    );
    Ok(ValidatedCommitBatch {
        envelope,
        output_sha256,
        commit_id,
    })
}

fn validate_events(values: &[EventProposal]) -> Result<(), XingshiFormalError> {
    let mut proposals = BTreeSet::new();
    for value in values {
        if let Some(event_id) = value.existing_event_id.as_ref() {
            validate_identifier(event_id)?;
        }
        validate_text(&value.summary, false, MAX_SHORT_TEXT_BYTES)?;
        if let Some(notes) = value.notes.as_ref() {
            validate_text(notes, false, MAX_TEXT_BYTES)?;
        }
        validate_source_refs(&value.source_refs, false)?;
        if value.score.is_some_and(|score| !(1..=100).contains(&score))
            || value.expected_revision == Some(0)
            || value.existing_event_id.is_some() != value.expected_revision.is_some()
            || !proposals.insert(canonical_json_bytes(value)?)
        {
            return invalid();
        }
    }
    Ok(())
}

fn validate_cognitions(
    values: &[CognitionProposal],
    revisions: &[CognitionRevisionProposal],
) -> Result<(), XingshiFormalError> {
    let mut current = BTreeMap::new();
    for value in values {
        validate_cognition_payload(&value.payload)?;
        validate_source_refs(&value.source_refs, true)?;
        if let Some(basis) = value.classification_basis.as_ref() {
            validate_text(basis, false, MAX_SHORT_TEXT_BYTES)?;
        }
        if value.expected_revision == Some(0)
            || current
                .insert(value.payload.cognition_id.as_str(), value)
                .is_some()
        {
            return invalid();
        }
    }
    let mut revision_by_cognition = BTreeMap::new();
    let mut ledger_only_revisions = Vec::new();
    let mut revision_ids = BTreeSet::new();
    for revision in revisions {
        validate_identifier(&revision.candidate_id)?;
        validate_identifier(&revision.revision_id)?;
        if let Some(new_cognition) = &revision.new_cognition {
            validate_cognition_payload(new_cognition)?;
        }
        validate_text(&revision.model_judgment, false, MAX_SHORT_TEXT_BYTES)?;
        if let Some(reasoning) = revision.model_reasoning.as_ref() {
            validate_text(reasoning, false, MAX_TEXT_BYTES)?;
        }
        if revision.operations.is_empty()
            || revision.operations.len() > MAX_OPERATIONS
            || !revision_ids.insert(revision.revision_id.as_str())
        {
            return invalid();
        }
        if let Some(new_cognition) = &revision.new_cognition {
            if revision_by_cognition
                .insert(new_cognition.cognition_id.as_str(), revision)
                .is_some()
            {
                return invalid();
            }
        } else {
            ledger_only_revisions.push(revision);
        }
        validate_old_refs(&revision.all_old_refs)?;
        validate_operations(&revision.operations)?;
        let old_ids = revision
            .all_old_refs
            .iter()
            .map(|old| old.cognition_id.as_str())
            .collect::<BTreeSet<_>>();
        if revision.operations.iter().any(|operation| {
            operation
                .old_cognition_ids
                .iter()
                .any(|old_id| !old_ids.contains(old_id.as_str()))
        }) {
            return invalid();
        }
    }
    if current.len() != revision_by_cognition.len() {
        return invalid();
    }
    let new_cognition_ids = current.keys().copied().collect::<BTreeSet<_>>();
    let mut explicitly_retired_ids = BTreeSet::new();
    for revision in revisions {
        for operation in &revision.operations {
            if operation.kind == CognitionOperationKind::Retire {
                for cognition_id in &operation.old_cognition_ids {
                    if new_cognition_ids.contains(cognition_id.as_str())
                        || !explicitly_retired_ids.insert(cognition_id.as_str())
                    {
                        return invalid();
                    }
                }
            }
        }
    }
    let mut split_sources = BTreeMap::<&str, usize>::new();
    for (cognition_id, cognition) in current {
        let revision = revision_by_cognition
            .get(cognition_id)
            .ok_or_else(invalid_error)?;
        if revision.new_cognition.as_ref() != Some(&cognition.payload) {
            return invalid();
        }
        let primary_operations = revision
            .operations
            .iter()
            .filter(|operation| operation.kind != CognitionOperationKind::Retire)
            .collect::<Vec<_>>();
        if primary_operations.len() != 1 {
            return invalid();
        }
        let primary = primary_operations[0];
        let primary_old_ids = primary
            .old_cognition_ids
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        match (cognition.expected_revision, primary.kind) {
            (None, CognitionOperationKind::Create)
                if primary_old_ids.is_empty()
                    && revision
                        .all_old_refs
                        .iter()
                        .all(|old| old.cognition_id != cognition.payload.cognition_id) => {}
            (expected, CognitionOperationKind::Replace)
                if primary_old_ids.len() == 1
                    && expected_revision_matches_affected(
                        expected,
                        &cognition.payload.cognition_id,
                        &primary_old_ids,
                        &revision.all_old_refs,
                    ) => {}
            (Some(expected), CognitionOperationKind::Retag | CognitionOperationKind::Reweight)
                if primary_old_ids.len() == 1
                    && revision.all_old_refs.iter().any(|old| {
                        old.cognition_id == cognition.payload.cognition_id
                            && old.revision == expected
                    })
                    && primary_old_ids.contains(cognition.payload.cognition_id.as_str()) => {}
            (expected, CognitionOperationKind::Merge)
                if primary_old_ids.len() >= 2
                    && expected_revision_matches_affected(
                        expected,
                        &cognition.payload.cognition_id,
                        &primary_old_ids,
                        &revision.all_old_refs,
                    ) => {}
            (expected, CognitionOperationKind::Split)
                if primary_old_ids.len() == 1
                    && expected_revision_matches_affected(
                        expected,
                        &cognition.payload.cognition_id,
                        &primary_old_ids,
                        &revision.all_old_refs,
                    ) =>
            {
                let source = *primary_old_ids.iter().next().ok_or_else(invalid_error)?;
                *split_sources.entry(source).or_default() += 1;
            }
            _ => return invalid(),
        }
    }
    for revision in ledger_only_revisions {
        if revision.operations.len() != 1 {
            return invalid();
        }
        let operation = &revision.operations[0];
        if operation.old_cognition_ids.len() != 1
            || !revision
                .all_old_refs
                .iter()
                .any(|old| old.cognition_id == operation.old_cognition_ids[0])
            || !matches!(
                operation.kind,
                CognitionOperationKind::Retire | CognitionOperationKind::NoChange
            )
        {
            return invalid();
        }
    }
    if split_sources.values().any(|count| *count < 2) {
        return invalid();
    }
    Ok(())
}

fn expected_revision_matches_affected(
    expected_revision: Option<u64>,
    cognition_id: &str,
    affected_ids: &BTreeSet<&str>,
    old_refs: &[CognitionOldRef],
) -> bool {
    match expected_revision {
        Some(expected) => {
            affected_ids.contains(cognition_id)
                && old_refs
                    .iter()
                    .any(|old| old.cognition_id == cognition_id && old.revision == expected)
        }
        None => {
            !affected_ids.contains(cognition_id)
                && old_refs.iter().all(|old| old.cognition_id != cognition_id)
        }
    }
}

fn validate_business_content(value: &str) -> Result<(), XingshiFormalError> {
    // Match PostgreSQL char_length while retaining the existing byte budget.
    validate_text(value, false, MAX_TEXT_BYTES)?;
    if value.chars().count() > MAX_BUSINESS_CONTENT_CHARACTERS {
        return invalid();
    }
    Ok(())
}

fn validate_cognition_payload(value: &CognitionPayload) -> Result<(), XingshiFormalError> {
    validate_identifier(&value.cognition_id)?;
    validate_business_content(&value.content)?;
    if let Some(notes) = value.notes.as_ref() {
        validate_text(notes, false, MAX_TEXT_BYTES)?;
    }
    if let Some(tags) = value.tags.as_ref() {
        if tags.is_empty() {
            return invalid();
        }
        validate_tags(tags)?;
    }
    if let Some(summary) = value.short_summary.as_ref() {
        validate_text(summary, false, MAX_SHORT_TEXT_BYTES)?;
    }
    if let Some(domain) = value.domain.as_ref() {
        validate_text(domain, false, 512)?;
    }
    if let Some(action_hint) = value.action_hint.as_ref() {
        validate_text(action_hint, false, MAX_SHORT_TEXT_BYTES)?;
    }
    if value.score.is_some_and(|score| !(1..=100).contains(&score)) {
        return invalid();
    }
    Ok(())
}

fn validate_old_refs(values: &[CognitionOldRef]) -> Result<(), XingshiFormalError> {
    if values.len() > MAX_COGNITION_OLD_REFS {
        return invalid();
    }
    let mut seen = BTreeSet::new();
    for value in values {
        validate_identifier(&value.cognition_id)?;
        if value.revision == 0 || !seen.insert(value.cognition_id.as_str()) {
            return invalid();
        }
    }
    if !values
        .windows(2)
        .all(|pair| pair[0].cognition_id < pair[1].cognition_id)
    {
        return invalid();
    }
    Ok(())
}

fn validate_operations(values: &[CognitionOperation]) -> Result<(), XingshiFormalError> {
    let mut identifiers = BTreeSet::new();
    for value in values {
        validate_identifier(&value.operation_id)?;
        validate_text(&value.note, false, MAX_SHORT_TEXT_BYTES)?;
        if value.old_cognition_ids.len() > MAX_COGNITION_OLD_REFS
            || !identifiers.insert(value.operation_id.as_str())
        {
            return invalid();
        }
        let mut old_ids = BTreeSet::new();
        for old_id in &value.old_cognition_ids {
            validate_identifier(old_id)?;
            if !old_ids.insert(old_id.as_str()) {
                return invalid();
            }
        }
        if !value
            .old_cognition_ids
            .windows(2)
            .all(|pair| pair[0] < pair[1])
        {
            return invalid();
        }
    }
    Ok(())
}

fn validate_relationships(values: &[RelationshipProposal]) -> Result<(), XingshiFormalError> {
    let mut channel_identities = BTreeSet::new();
    for value in values {
        let create = value.expected_revision.is_none();
        if create {
            validate_identifier(value.candidate_id.as_deref().ok_or_else(invalid_error)?)?;
            if value.person_id.is_some() || value.channel_identity_patches.is_some() {
                return invalid();
            }
        } else {
            validate_identifier(value.person_id.as_deref().ok_or_else(invalid_error)?)?;
            if value.candidate_id.is_some() || value.channel_identity_index.is_some() {
                return invalid();
            }
        }
        let missing_create_core = value.expected_revision.is_none()
            && (value.objective_identity_attributes.is_none()
                || value.channel_identity_index.is_none()
                || value.objective_relationships.is_none()
                || value.subjective_relationships.is_none()
                || value.subjective_affinity.is_none()
                || value.knowledge_and_experiences.is_none()
                || value.long_term_summary.is_none());
        if missing_create_core
            || (value.expected_revision.is_none() && value.clear_temporary_notes.is_some())
            || value.clear_temporary_notes == Some(false)
            || (value.temporary_notes.is_some() && value.clear_temporary_notes.is_some())
            || value
                .channel_identity_index
                .as_ref()
                .is_some_and(|identities| identities.len() > 64)
            || value
                .objective_identity_attributes
                .as_ref()
                .is_some_and(|attributes| attributes.len() > 64)
            || value
                .objective_relationships
                .as_ref()
                .is_some_and(|relationships| relationships.len() > 256)
            || value
                .subjective_relationships
                .as_ref()
                .is_some_and(|relationships| relationships.len() > 256)
            || value
                .knowledge_and_experiences
                .as_ref()
                .is_some_and(|experiences| experiences.len() > 256)
            || value
                .subjective_affinity
                .is_some_and(|affinity| !(-100..=200).contains(&affinity))
            || value.expected_revision == Some(0)
        {
            return invalid();
        }
        if let Some(attributes) = value.objective_identity_attributes.as_ref() {
            crate::channel_identities::validate_objective_identity_attributes(attributes)?;
            for (key, attribute) in attributes {
                validate_text(key, false, MAX_IDENTIFIER_BYTES)?;
                if key.chars().any(char::is_control) {
                    return invalid();
                }
                validate_text(attribute, false, 2_048)?;
            }
        }
        if let Some(identities) = value.channel_identity_index.as_ref() {
            for (key, identity) in identities {
                validate_identifier(key)?;
                validate_text(identity, false, 2_048)?;
                if !channel_identities.insert((key.as_str(), identity.as_str())) {
                    return invalid();
                }
            }
        }
        if let Some(details) = value.channel_identities.as_ref() {
            if let Some(index) = value.channel_identity_index.as_ref() {
                crate::channel_identities::validate_channel_identities(details, index)?;
            } else {
                let index = details
                    .values()
                    .flat_map(|group| group.account_ids.iter())
                    .map(|account| (account.account_key.clone(), account.account_id.clone()))
                    .collect();
                crate::channel_identities::validate_channel_identities(details, &index)?;
            }
        }
        if value
            .channel_identity_patches
            .as_ref()
            .is_some_and(|patches| patches.is_empty() || patches.len() > 64)
        {
            return invalid();
        }
        let mut patched_channels = BTreeSet::new();
        for patch in value.channel_identity_patches.iter().flatten() {
            validate_identifier(&patch.channel_identity.key)?;
            validate_text(&patch.channel_identity.value, false, 2_048)?;
            if !patched_channels.insert(patch.channel_identity.key.as_str()) {
                return invalid();
            }
            if patch.operation == ChannelIdentityPatchOperation::Upsert
                && !channel_identities.insert((
                    patch.channel_identity.key.as_str(),
                    patch.channel_identity.value.as_str(),
                ))
            {
                return invalid();
            }
        }
        for relationship in value.objective_relationships.iter().flatten() {
            validate_text(relationship, false, MAX_SHORT_TEXT_BYTES)?;
        }
        for relationship in value.subjective_relationships.iter().flatten() {
            validate_text(relationship, false, MAX_SHORT_TEXT_BYTES)?;
        }
        for experience in value.knowledge_and_experiences.iter().flatten() {
            validate_text(experience, false, MAX_SHORT_TEXT_BYTES)?;
        }
        if let Some(summary) = value.long_term_summary.as_ref() {
            validate_single_sentence_summary(summary)?;
        }
        if let Some(notes) = value.temporary_notes.as_ref() {
            validate_text(notes, false, MAX_TEXT_BYTES)?;
        }
        validate_identifier(&value.occurred_week)?;
        validate_source_refs(&value.source_refs, true)?;
        if value
            .person_relationships
            .as_ref()
            .is_some_and(|edges| !edges.is_empty())
            || (value.person_relationships.is_some() && value.person_relationship_patches.is_some())
        {
            return invalid();
        }
        let mut patch_targets = BTreeSet::new();
        if value.person_relationship_patches.as_ref()
            .is_some_and(|patches| patches.is_empty() || patches.len() > 1_024)
        {
            return invalid();
        }
        for patch in value.person_relationship_patches.iter().flatten() {
            let target = match (&patch.target_person_id, &patch.target_candidate_id, &patch.target_channel_identity) {
                (Some(person_id), None, None) => {
                    validate_person_id(person_id)?;
                    format!("person:{person_id}")
                }
                (None, Some(candidate_id), None) => {
                    validate_identifier(candidate_id)?;
                    if value.candidate_id.as_ref() == Some(candidate_id) {
                        return invalid();
                    }
                    format!("candidate:{candidate_id}")
                }
                (None, None, Some(identity)) => {
                    validate_identifier(&identity.key)?;
                    validate_text(&identity.value, false, 2_048)?;
                    format!("channel:{}:{}", identity.key, identity.value)
                }
                _ => return invalid(),
            };
            if !patch_targets.insert(target) {
                return invalid();
            }
            match patch.operation {
                PersonRelationshipPatchOperation::Upsert => {
                    let labels = patch.relation_labels.as_ref().ok_or_else(invalid_error)?;
                    if labels.is_empty() || labels.len() > 32 {
                        return invalid();
                    }
                    let mut normalized_labels = BTreeSet::new();
                    for label in labels {
                        validate_text(label, false, 2_048)?;
                        if !normalized_labels.insert(label.trim().to_lowercase()) {
                            return invalid();
                        }
                    }
                    validate_source_refs(patch.source_refs.as_deref().unwrap_or_default(), true)?;
                }
                PersonRelationshipPatchOperation::Remove => {
                    if patch.relation_labels.is_some() || patch.source_refs.is_some() {
                        return invalid();
                    }
                }
            }
        }
    }
    Ok(())
}
fn validate_person_id(value: &str) -> Result<(), XingshiFormalError> {
    if !value.starts_with("PID_") {
        return invalid();
    }
    validate_identifier(value)
}

fn validate_single_sentence_summary(value: &str) -> Result<(), XingshiFormalError> {
    validate_text(value, false, 1_024)?;
    let trimmed = value.trim();
    if trimmed.contains(['\r', '\n']) {
        return invalid();
    }
    let mut terminal_count = 0_u8;
    for (index, character) in trimmed.char_indices() {
        if matches!(character, '.' | '?' | '!' | '。' | '？' | '！') {
            terminal_count = terminal_count.saturating_add(1);
            if index + character.len_utf8() != trimmed.len() {
                return invalid();
            }
        }
    }
    if terminal_count > 1 {
        return invalid();
    }
    Ok(())
}

fn validate_temporary_knowledge(
    values: &[TemporaryKnowledgeProposal],
) -> Result<(), XingshiFormalError> {
    let mut identifiers = BTreeSet::new();
    for value in values {
        validate_identifier(&value.knowledge_id)?;
        match value.operation {
            TemporaryKnowledgeOperation::Create | TemporaryKnowledgeOperation::Update => {
                validate_business_content(value.content.as_deref().ok_or_else(invalid_error)?)?;
                if (value.operation == TemporaryKnowledgeOperation::Create)
                    != value.expected_revision.is_none()
                {
                    return invalid();
                }
            }
            TemporaryKnowledgeOperation::Delete => {
                if value.expected_revision.is_none()
                    || value.content.is_some()
                    || value.classification_basis.is_some()
                    || value.notes.is_some()
                    || value.tags.is_some()
                {
                    return invalid();
                }
            }
        }
        if value.expected_revision == Some(0) {
            return invalid();
        }
        if let Some(basis) = value.classification_basis.as_ref() {
            validate_text(basis, false, MAX_SHORT_TEXT_BYTES)?;
        }
        if let Some(notes) = value.notes.as_ref() {
            validate_text(notes, false, MAX_TEXT_BYTES)?;
        }
        if let Some(tags) = value.tags.as_ref() {
            if tags.is_empty() {
                return invalid();
            }
            validate_tags(tags)?;
        }
        validate_source_refs(&value.source_refs, true)?;
        if !identifiers.insert(value.knowledge_id.as_str()) {
            return invalid();
        }
    }
    Ok(())
}

fn validate_organizations(values: &[SocialOrganizationProposal]) -> Result<(), XingshiFormalError> {
    let mut identifiers = BTreeSet::new();
    for value in values {
        validate_identifier(&value.organization_id)?;
        validate_text(&value.organization_kind, false, 160)?;
        validate_text(&value.title, false, 2_048)?;
        for text in [
            value.perception.as_ref(),
            value.member_notes.as_ref(),
            value.acquaintance_notes.as_ref(),
            value.memo.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            validate_text(text, false, MAX_TEXT_BYTES)?;
        }
        if let Some(tags) = value.tags.as_ref() {
            if tags.is_empty() {
                return invalid();
            }
            validate_tags(tags)?;
        }
        validate_source_refs(&value.source_refs, true)?;
        if value.expected_revision == Some(0) || !identifiers.insert(value.organization_id.as_str())
        {
            return invalid();
        }
    }
    Ok(())
}

fn validate_organization_memberships(
    values: &[SocialOrganizationMembershipProposal],
) -> Result<(), XingshiFormalError> {
    let mut pairs = BTreeSet::new();
    for value in values {
        validate_identifier(&value.organization_id)?;
        let person = match (&value.person_id, &value.person_candidate_id, &value.person_channel_identity) {
            (Some(person_id), None, None) => {
                validate_person_id(person_id)?;
                ("person", person_id.as_str(), "")
            }
            (None, Some(candidate_id), None) => {
                validate_identifier(candidate_id)?;
                ("candidate", candidate_id.as_str(), "")
            }
            (None, None, Some(identity)) => {
                validate_identifier(&identity.key)?;
                validate_text(&identity.value, false, 2_048)?;
                ("channel", identity.key.as_str(), identity.value.as_str())
            }
            _ => return invalid(),
        };
        match value.operation {
            OrganizationMembershipOperation::Upsert => {
                validate_text(
                    value.relation_label.as_deref().ok_or_else(invalid_error)?,
                    false,
                    2_048,
                )?;
                if let Some(notes) = value.notes.as_ref() {
                    validate_text(notes, false, MAX_TEXT_BYTES)?;
                }
            }
            OrganizationMembershipOperation::Remove => {
                if value.relation_label.is_some() || value.notes.is_some() {
                    return invalid();
                }
            }
        }
        validate_source_refs(&value.source_refs, true)?;
        if !pairs.insert((
            value.organization_id.as_str(),
            person,
        )) {
            return invalid();
        }
    }
    Ok(())
}

fn validate_journals(values: &[JournalProposal]) -> Result<(), XingshiFormalError> {
    let mut identifiers = BTreeSet::new();
    let mut kinds = BTreeSet::new();
    for value in values {
        validate_identifier(&value.journal_id)?;
        if value.expected_revision == Some(0) {
            return invalid();
        }
        validate_text(&value.title, false, 2_048)?;
        validate_business_content(&value.content)?;
        validate_identifier(&value.period_start)?;
        validate_identifier(&value.period_end)?;
        validate_source_refs_with_limit(&value.source_refs, true, MAX_JOURNAL_SOURCE_REFS)?;
        if !identifiers.insert((value.kind.table_name(), value.journal_id.as_str()))
            || !kinds.insert(value.kind.table_name())
        {
            return invalid();
        }
        match value.kind {
            JournalKind::Monthly => {
                if let Some(review) = value.last_month_plan_review.as_ref() {
                    validate_text(review, false, MAX_TEXT_BYTES)?;
                }
                if let Some(plan) = value.new_month_plan.as_ref() {
                    validate_text(plan, false, MAX_TEXT_BYTES)?;
                }
            }
            JournalKind::Weekly | JournalKind::Yearly => {
                if value.last_month_plan_review.is_some() || value.new_month_plan.is_some() {
                    return invalid();
                }
            }
        }
    }
    Ok(())
}

fn validate_task_bound_reflection_draft(
    value: &TaskBoundReflectionDraft,
) -> Result<(), XingshiFormalError> {
    if value.schema_version != 1
        || value.score.is_some_and(|score| !(1..=10).contains(&score))
        || value.work_mode_id == Some(0)
    {
        return invalid();
    }
    validate_hash(&value.preview_receipt_sha256)?;
    if let Some(hash) = value.evidence_coverage_sha256.as_deref() {
        validate_hash(hash)?;
    }
    validate_text(&value.rationale, false, 16_384)?;
    if let Some(thought) = value.thought.as_deref() {
        validate_text(thought, false, 16_384)?;
    }
    if let Some(content) = value.reference_content.as_deref() {
        validate_text(content, true, 16_384)?;
    }
    if let Some(reason) = value.reference_reason.as_deref() {
        validate_text(reason, true, 4_096)?;
    }
    if let Some(replacement) = value.replacement_utf8.as_deref() {
        validate_text(replacement, false, 262_144)?;
    }
    let valid_shape = match value.disposition {
        TaskBoundReflectionDisposition::NoChange => {
            value.reference_content.is_none()
                && value.reference_reason.is_none()
                && value.work_mode_id.is_none()
                && value.replacement_utf8.is_none()
        }
        TaskBoundReflectionDisposition::UpdateReference => {
            value.reference_content.is_some()
                && value.work_mode_id.is_none()
                && value.replacement_utf8.is_none()
        }
        TaskBoundReflectionDisposition::ReplacePersonaPrompt => {
            value.reference_content.is_none()
                && value.reference_reason.is_none()
                && value.work_mode_id.is_none()
                && value.replacement_utf8.is_some()
        }
        TaskBoundReflectionDisposition::ReplaceWorkModePrompt => {
            value.reference_content.is_none()
                && value.reference_reason.is_none()
                && value.work_mode_id.is_some()
                && value.replacement_utf8.is_some()
        }
    };
    if !valid_shape {
        return invalid();
    }
    Ok(())
}

fn validate_source_refs(values: &[String], allow_empty: bool) -> Result<(), XingshiFormalError> {
    validate_source_refs_with_limit(values, allow_empty, MAX_SOURCE_REFS)
}

fn validate_source_refs_with_limit(
    values: &[String],
    allow_empty: bool,
    max_refs: usize,
) -> Result<(), XingshiFormalError> {
    if values.len() > max_refs || (!allow_empty && values.is_empty()) {
        return invalid();
    }
    let mut seen = BTreeSet::new();
    for value in values {
        validate_memory_id_or_alias(value)?;
        if !seen.insert(value.as_str()) {
            return invalid();
        }
    }
    Ok(())
}

fn validate_tags(values: &[String]) -> Result<(), XingshiFormalError> {
    if values.len() > MAX_TAGS {
        return invalid();
    }
    let mut seen = BTreeSet::new();
    for value in values {
        validate_text(value, false, 256)?;
        if value.len() > MAX_IDENTIFIER_BYTES
            || value.trim() != value
            || !seen.insert(value.to_lowercase())
        {
            return invalid();
        }
    }
    Ok(())
}

fn invalid<T>() -> Result<T, XingshiFormalError> {
    Err(invalid_error())
}

fn invalid_error() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn empty_envelope() -> ProposalEnvelope {
        ProposalEnvelope {
            schema_version: 1,
            run_id: "run-1".to_owned(),
            step_id: "step-1".to_owned(),
            source_manifest_sha256: "a".repeat(64),
            proposal_mode: ProposalMode::TaskBoundDirect,
            events: Vec::new(),
            cognitions: Vec::new(),
            cognition_revisions: Vec::new(),
            relationships: Vec::new(),
            temporary_knowledge: Vec::new(),
            organizations: Vec::new(),
            organization_memberships: Vec::new(),
            journals: Vec::new(),
            self_reflection: None,
        }
    }

    #[test]
    fn optional_business_fields_remain_omitted() {
        let envelope: ProposalEnvelope = serde_json::from_value(json!({
            "schema_version": 1,
            "run_id": "run-1",
            "step_id": "step-1",
            "source_manifest_sha256": "a".repeat(64),
            "proposal_mode": "task_bound_direct",
            "events": [{
                "summary": "A supported event",
                "source_refs": ["source-1"]
            }],
            "cognitions": [],
            "cognition_revisions": [],
            "relationships": [],
            "temporary_knowledge": [{
                "knowledge_id": "knowledge-1",
                "content": "Temporary fact",
                "source_refs": ["source-1"]
            }],
            "organizations": [{
                "organization_id": "organization-1",
                "organization_kind": "community",
                "title": "Example group",
                "source_refs": ["source-1"]
            }],
            "organization_memberships": [{
                "organization_id": "organization-1",
                "operation": "upsert",
                "person_channel_identity": {"key": "qq", "value": "10001"},
                "relation_label": "member",
                "source_refs": ["source-1"]
            }],
            "journals": [],
            "self_reflection": null
        }))
        .expect("current proposal");
        assert!(validate_proposal_envelope(envelope.clone()).is_ok());

        let value = serde_json::to_value(envelope).expect("proposal json");
        assert!(value["events"][0].get("notes").is_none());
        assert!(value["events"][0].get("score").is_none());
        assert!(
            value["temporary_knowledge"][0]
                .get("classification_basis")
                .is_none()
        );
        for key in [
            "perception",
            "member_notes",
            "acquaintance_notes",
            "memo",
            "tags",
        ] {
            assert!(value["organizations"][0].get(key).is_none());
        }
        assert!(value["organization_memberships"][0].get("notes").is_none());
    }

    #[test]
    fn non_event_source_refs_are_optional_without_relaxing_targets() {
        let cognition: CognitionProposal = serde_json::from_value(json!({
            "payload": {"cognition_id": "cognition-1", "content": "A personal understanding"}
        })).expect("cognition without references");
        assert!(cognition.source_refs.is_empty());
        let revision = CognitionRevisionProposal {
            candidate_id: "candidate-1".to_owned(), revision_id: "revision-1".to_owned(),
            new_cognition: Some(cognition.payload.clone()), all_old_refs: Vec::new(),
            model_judgment: "Retain this personal understanding".to_owned(), model_reasoning: None,
            operations: vec![CognitionOperation {
                operation_id: "operation-1".to_owned(), kind: CognitionOperationKind::Create,
                old_cognition_ids: Vec::new(), note: "Create".to_owned(),
            }],
        };
        validate_cognitions(&[cognition], &[revision]).expect("optional cognition references");

        let relationship: RelationshipProposal = serde_json::from_value(json!({
            "person_id": "PID_EXISTING", "expected_revision": 7,
            "occurred_week": "2026-W41",
            "person_relationship_patches": [{
                "operation": "upsert", "target_person_id": "PID_OTHER",
                "relation_labels": ["colleague"]
            }]
        })).expect("relationship and edge without references");
        assert!(relationship.source_refs.is_empty());
        validate_relationships(std::slice::from_ref(&relationship)).expect("optional edge references");
        let mut missing_identity = relationship.clone();
        missing_identity.person_id = None;
        assert!(validate_relationships(&[missing_identity]).is_err());
        let mut missing_target = relationship;
        missing_target.person_relationship_patches.as_mut().unwrap()[0].target_person_id = None;
        assert!(validate_relationships(&[missing_target]).is_err());

        let knowledge: TemporaryKnowledgeProposal = serde_json::from_value(json!({
            "knowledge_id": "knowledge-1", "content": "A general concept"
        })).expect("knowledge without references");
        validate_temporary_knowledge(&[knowledge]).expect("optional knowledge references");
        let organization: SocialOrganizationProposal = serde_json::from_value(json!({
            "organization_id": "organization-1", "organization_kind": "community", "title": "Group"
        })).expect("organization without references");
        validate_organizations(&[organization]).expect("optional organization references");
        let membership: SocialOrganizationMembershipProposal = serde_json::from_value(json!({
            "organization_id": "organization-1", "operation": "upsert",
            "person_channel_identity": {"key": "account", "value": "person-1"},
            "relation_label": "member"
        })).expect("membership without references");
        validate_organization_memberships(std::slice::from_ref(&membership)).expect("optional membership references");
        let mut missing_organization = membership;
        missing_organization.organization_id.clear();
        assert!(validate_organization_memberships(&[missing_organization]).is_err());

        for kind in ["weekly", "monthly", "yearly"] {
            let journal: JournalProposal = serde_json::from_value(json!({
                "kind": kind, "journal_id": "journal-1", "title": "Journal", "content": "Reflection",
                "period_start": "2026-10-01", "period_end": "2026-10-08"
            })).expect("journal without references");
            validate_journals(&[journal]).expect("optional journal references");
        }
        assert!(serde_json::from_value::<EventProposal>(json!({"summary": "An event"})).is_err());
        let event: EventProposal = serde_json::from_value(json!({
            "summary": "An event", "source_refs": []
        })).expect("event shape");
        assert!(validate_events(&[event]).is_err());
        assert!(validate_source_refs(&["source-1".to_owned(), "source-1".to_owned()], true).is_err());
    }

    #[test]
    fn channel_less_people_and_task_local_links_keep_exact_selectors() {
        let create = |candidate: &str| serde_json::from_value::<RelationshipProposal>(json!({
            "candidate_id": candidate, "channel_identity_index": {},
            "objective_identity_attributes": {"kinship": "mother"},
            "objective_relationships": [], "subjective_relationships": [],
            "subjective_affinity": 0, "knowledge_and_experiences": [],
            "long_term_summary": "A relative without a channel.", "occurred_week": "2026-W41",
        })).expect("channel-less person shape");
        let mut envelope = empty_envelope();
        envelope.relationships = vec![create("candidate-a"), create("candidate-b")];
        envelope.relationships[0].person_relationship_patches = Some(vec![
            serde_json::from_value(json!({
                "operation": "upsert", "target_candidate_id": "candidate-b",
                "relation_labels": ["relative"],
            })).expect("task-local target"),
        ]);
        envelope.organization_memberships = vec![
            serde_json::from_value(json!({
                "organization_id": "family", "operation": "upsert",
                "person_candidate_id": "candidate-b", "relation_label": "member",
            })).expect("task-local membership"),
            serde_json::from_value(json!({
                "organization_id": "family", "operation": "remove", "person_id": "PID_SAVED",
            })).expect("saved person membership"),
        ];
        validate_proposal_envelope(envelope.clone()).expect("channel-less people and links");
        let patch = &mut envelope.relationships[0].person_relationship_patches.as_mut().unwrap()[0];
        patch.target_candidate_id = Some("candidate-missing".to_owned());
        assert!(validate_proposal_envelope(envelope.clone()).is_err());
        envelope.relationships[0].person_relationship_patches.as_mut().unwrap()[0].target_candidate_id = Some("candidate-b".to_owned());
        envelope.organization_memberships[0].person_id = Some("PID_SAVED".to_owned());
        assert!(validate_proposal_envelope(envelope.clone()).is_err(), "multiple selector kinds are not interchangeable");
        envelope.organization_memberships[0].person_id = None;
        envelope.organization_memberships[0].person_candidate_id = Some("candidate-missing".to_owned());
        assert!(validate_proposal_envelope(envelope).is_err());
    }

    #[test]
    fn temporary_knowledge_operations_require_exact_version_and_payload_shape() {
        let create = json!({
            "knowledge_id": "knowledge-1", "content": "A general concept", "source_refs": []
        });
        let proposal: TemporaryKnowledgeProposal = serde_json::from_value(create.clone()).unwrap();
        validate_temporary_knowledge(std::slice::from_ref(&proposal)).expect("default create");
        assert_eq!(serde_json::to_value(&proposal).unwrap(), create,
            "existing durable create payloads must retain their canonical representation");

        for value in [
            json!({"operation": "update", "knowledge_id": "knowledge-1", "content": "Updated", "expected_revision": 7}),
            json!({"operation": "delete", "knowledge_id": "knowledge-1", "expected_revision": 7}),
            json!({"operation": "delete", "knowledge_id": "knowledge-1", "expected_revision": 7, "source_refs": ["source-1"]}),
        ] {
            let proposal = serde_json::from_value(value).unwrap();
            validate_temporary_knowledge(&[proposal]).expect("valid version-bound operation");
        }
        for value in [
            json!({"knowledge_id": "knowledge-1"}),
            json!({"knowledge_id": "knowledge-1", "content": "Create", "expected_revision": 7}),
            json!({"operation": "update", "knowledge_id": "knowledge-1", "content": "Updated"}),
            json!({"operation": "update", "knowledge_id": "knowledge-1", "expected_revision": 7}),
            json!({"operation": "delete", "knowledge_id": "knowledge-1"}),
            json!({"operation": "delete", "knowledge_id": "knowledge-1", "expected_revision": 0}),
            json!({"operation": "delete", "knowledge_id": "knowledge-1", "expected_revision": 7, "content": "Discarded"}),
            json!({"operation": "delete", "knowledge_id": "knowledge-1", "expected_revision": 7, "notes": "Discarded"}),
        ] {
            let proposal = serde_json::from_value(value.clone()).unwrap();
            assert!(validate_temporary_knowledge(&[proposal]).is_err(), "accepted {value}");
        }
        let proposal: TemporaryKnowledgeProposal = serde_json::from_value(create).unwrap();
        assert!(validate_temporary_knowledge(&[proposal.clone(), proposal]).is_err());
    }

    #[test]
    fn cognition_is_written_once_and_fast_map_input_is_rejected() {
        let cognition = CognitionPayload {
            cognition_id: "cognition-1".to_owned(),
            content: "Ask for constraints before acting".to_owned(),
            notes: None,
            score: None,
            tags: None,
            short_summary: None,
            domain: None,
            action_hint: None,
        };
        let mut envelope = empty_envelope();
        envelope.cognitions.push(CognitionProposal {
            expected_revision: None,
            payload: cognition.clone(),
            source_refs: vec!["source-1".to_owned()],
            classification_basis: None,
        });
        envelope
            .cognition_revisions
            .push(CognitionRevisionProposal {
                candidate_id: "candidate-1".to_owned(),
                revision_id: "revision-1".to_owned(),
                new_cognition: Some(cognition),
                all_old_refs: Vec::new(),
                model_judgment: "Create the supported cognition".to_owned(),
                model_reasoning: None,
                operations: vec![CognitionOperation {
                    operation_id: "operation-1".to_owned(),
                    kind: CognitionOperationKind::Create,
                    old_cognition_ids: Vec::new(),
                    note: "Create".to_owned(),
                }],
            });
        assert!(validate_proposal_envelope(envelope.clone()).is_ok());

        let mut wire = serde_json::to_value(envelope).expect("proposal json");
        wire.as_object_mut()
            .expect("proposal object")
            .insert("cognition_fast_map".to_owned(), json!([]));
        assert!(serde_json::from_value::<ProposalEnvelope>(wire).is_err());
    }

    #[test]
    fn relationship_edges_use_sparse_patch_or_explicit_clear() {
        let mut envelope = empty_envelope();
        envelope.relationships.push(RelationshipProposal {
            candidate_id: None,
            person_id: Some("PID_00000000000000000000000001".to_owned()),
            objective_identity_attributes: None,
            channel_identities: None,
            channel_identity_index: None,
            channel_identity_patches: Some(vec![ChannelIdentityPatchProposal {
                operation: ChannelIdentityPatchOperation::Upsert,
                channel_identity: ChannelIdentitySelector {
                    key: "account_alt".to_owned(),
                    value: "10002".to_owned(),
                },
            }]),
            objective_relationships: None,
            subjective_relationships: None,
            subjective_affinity: None,
            knowledge_and_experiences: None,
            long_term_summary: None,
            temporary_notes: None,
            clear_temporary_notes: None,
            occurred_week: "2026-W35".to_owned(),
            source_refs: vec!["source-1".to_owned()],
            person_relationships: None,
            person_relationship_patches: Some(vec![PersonRelationshipEdgePatchProposal {
                operation: PersonRelationshipPatchOperation::Upsert,
                target_person_id: Some("PID_00000000000000000000000002".to_owned()),
                target_candidate_id: None,
                target_channel_identity: None,
                relation_labels: Some(vec!["colleague".to_owned()]),
                source_refs: Some(vec!["source-1".to_owned()]),
            }]),
            expected_revision: Some(1),
        });
        assert!(validate_proposal_envelope(envelope.clone()).is_ok());

        envelope.relationships[0].long_term_summary = Some("   ".to_owned());
        assert!(validate_proposal_envelope(envelope.clone()).is_err());
        envelope.relationships[0].long_term_summary = None;

        envelope.relationships[0].person_relationships = Some(Vec::new());
        assert_eq!(
            validate_proposal_envelope(envelope)
                .expect_err("patch and clear are mutually exclusive")
                .kind(),
            XingshiFormalErrorKind::InvalidRequest
        );
    }

    fn relationship_with_objective_labels(attributes: serde_json::Value) -> ProposalEnvelope {
        let mut envelope = empty_envelope();
        envelope.relationships.push(
            serde_json::from_value(json!({
                "candidate_id": "candidate-1",
                "objective_identity_attributes": attributes,
                "channel_identity_index": {"account_fixture": "member-fixture"},
                "objective_relationships": [],
                "subjective_relationships": [],
                "subjective_affinity": 0,
                "knowledge_and_experiences": [],
                "long_term_summary": "A confirmed test contact.",
                "occurred_week": "2026-W35",
                "source_refs": ["source-1"]
            }))
            .expect("relationship shape"),
        );
        envelope
    }

    #[test]
    fn relationship_objective_labels_accept_bounded_unicode_without_renaming() {
        for label in [
            "real_name".to_owned(),
            "\u{59d3}\u{540d}".to_owned(),
            "nickname".to_owned(),
            "\u{5916}\u{53f7}".to_owned(),
            "\u{5b57}\u{53f7}".to_owned(),
            "field\u{200d}name".to_owned(),
            "field\u{e000}name".to_owned(),
            "a".repeat(160),
            format!("{}a", "\u{540d}".repeat(53)),
            "\u{1f600}".repeat(40),
        ] {
            let attributes = BTreeMap::from([(label, "Confirmed fact".to_owned())]);
            let envelope = relationship_with_objective_labels(json!(attributes));
            let validated = validate_proposal_envelope(envelope).expect("objective label");
            assert_eq!(
                validated.envelope().relationships[0].objective_identity_attributes,
                Some(attributes)
            );
            assert_eq!(
                validated.envelope().relationships[0].channel_identity_index,
                Some(BTreeMap::from([(
                    "account_fixture".to_owned(),
                    "member-fixture".to_owned()
                )]))
            );
        }
    }

    #[test]
    fn relationship_objective_labels_reject_blank_controls_and_oversized_utf8() {
        for label in [
            String::new(),
            " \u{3000} ".to_owned(),
            "field\0name".to_owned(),
            "field\nname".to_owned(),
            "field\u{7f}name".to_owned(),
            "field\u{85}name".to_owned(),
            "a".repeat(161),
            "\u{540d}".repeat(54),
            "\u{1f600}".repeat(41),
        ] {
            let attributes = BTreeMap::from([(label, "Confirmed fact".to_owned())]);
            assert!(
                validate_proposal_envelope(relationship_with_objective_labels(json!(attributes)))
                    .is_err()
            );
        }
    }

    #[test]
    fn relationship_objective_labels_do_not_relax_channel_or_person_identifiers() {
        for key in [
            "person_id",
            "account_ids",
            "account_id",
            "account_key",
            "ingress_domain",
            "stable_endpoint",
            "qq_id",
            "channel_account_id",
            "yichen_native_principal_id",
        ] {
            let attributes = BTreeMap::from([(key, "10001")]);
            assert!(
                validate_proposal_envelope(relationship_with_objective_labels(json!(attributes)))
                    .is_err()
            );
        }
        let mut envelope = relationship_with_objective_labels(json!({
            "\u{59d3}\u{540d}": "Test person"
        }));
        envelope.relationships[0].candidate_id = Some("\u{4eba}\u{7269}".to_owned());
        assert!(validate_proposal_envelope(envelope).is_err());
        let mut envelope = relationship_with_objective_labels(json!({
            "\u{59d3}\u{540d}": "Test person"
        }));
        envelope.relationships[0].channel_identity_index = Some(BTreeMap::from([(
            "\u{6e20}\u{9053}".to_owned(),
            "member-fixture".to_owned(),
        )]));
        assert!(validate_proposal_envelope(envelope).is_err());
        let mut envelope = relationship_with_objective_labels(json!({
            "\u{59d3}\u{540d}": "Test person"
        }));
        envelope.relationships[0].candidate_id = None;
        envelope.relationships[0].person_id = Some("\u{4eba}\u{7269}".to_owned());
        envelope.relationships[0].expected_revision = Some(1);
        envelope.relationships[0].channel_identity_index = None;
        assert!(validate_proposal_envelope(envelope).is_err());
    }

    #[test]
    fn business_content_limits_count_characters_not_utf8_bytes() {
        for character in ["a", "\u{4e2d}", "\u{1f600}"] {
            for length in [65_536, 65_537] {
                let content = character.repeat(length);
                let accepted = length == 65_536;
                let cognition: CognitionPayload = serde_json::from_value(json!({
                    "cognition_id": "cognition-1", "content": content,
                }))
                .expect("cognition payload");
                assert_eq!(validate_cognition_payload(&cognition).is_ok(), accepted);

                let mut envelope = empty_envelope();
                envelope.temporary_knowledge.push(
                    serde_json::from_value(json!({
                        "knowledge_id": "knowledge-1", "content": content,
                        "source_refs": ["source-1"],
                    }))
                    .expect("temporary knowledge payload"),
                );
                assert_eq!(validate_proposal_envelope(envelope).is_ok(), accepted);

                for kind in ["weekly", "monthly", "yearly"] {
                    let mut envelope = empty_envelope();
                    envelope.journals.push(
                        serde_json::from_value(json!({
                            "kind": kind, "journal_id": "journal-1",
                            "title": "Journal", "content": content,
                            "period_start": "2026-09-01", "period_end": "2026-10-01",
                            "source_refs": [],
                        }))
                        .expect("journal payload"),
                    );
                    assert_eq!(validate_proposal_envelope(envelope).is_ok(), accepted);
                }
            }
        }
    }

    #[test]
    fn monthly_plan_fields_are_optional_but_journal_body_is_not() {
        let mut envelope = empty_envelope();
        envelope.journals.push(JournalProposal {
            kind: JournalKind::Monthly,
            journal_id: "journal-1".to_owned(),
            expected_revision: None,
            title: "Monthly journal".to_owned(),
            content: "Required journal body".to_owned(),
            period_start: "2026-08-01".to_owned(),
            period_end: "2026-09-01".to_owned(),
            last_month_plan_review: None,
            new_month_plan: None,
            source_refs: Vec::new(),
        });
        assert!(validate_proposal_envelope(envelope).is_ok());

        let missing_body = json!({
            "kind": "monthly",
            "journal_id": "journal-1",
            "title": "Monthly journal",
            "period_start": "2026-08-01",
            "period_end": "2026-09-01",
            "source_refs": []
        });
        assert!(serde_json::from_value::<JournalProposal>(missing_body).is_err());
    }
}
