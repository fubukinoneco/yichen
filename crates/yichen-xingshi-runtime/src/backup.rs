use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use postgres::{
    Client, GenericClient, IsolationLevel, Transaction, fallible_iterator::FallibleIterator,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{JobRecord, JobState, JobStepState};

use crate::canonical::{canonical_json_bytes, canonical_value_bytes, sha256_bytes};
use crate::migration::XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION;
use crate::model::{to_i64, to_u64, validate_identifier};
use crate::{
    FormalExecutionLeaseFence, FormalStepKind, XingshiFormalError, XingshiFormalErrorKind,
};

#[cfg(test)]
#[path = "backup_audit_tests.rs"]
mod backup_audit_tests;

#[cfg(test)]
#[path = "memory_payload_audit_tests.rs"]
mod memory_payload_audit_tests;

#[cfg(all(test, windows))]
#[path = "cpu_audit_tests.rs"]
mod cpu_audit_tests;

mod relationship_lifecycle;

pub const XINGSHI_FORMAL_BACKUP_TABLES: &[&str] = &[
    "formal_settings",
    "formal_runs",
    "formal_period_heads",
    "formal_steps",
    "formal_barriers",
    "formal_source_bindings",
    "commit_receipts",
    "run_receipts",
    "business_mutation_receipts",
    "event_records",
    "cognition_records",
    "cognition_workspace_epochs",
    "cognition_revision_ledger",
    "relationship_person_identity_registry",
    "relationship_records",
    "weekly_journals",
    "monthly_journals",
    "yearly_journals",
    "backup_receipts",
    "formal_memory_records",
    "formal_memory_identity_registry",
    "formal_memory_identity_aliases",
    "formal_memory_local_date_ordinals",
    "formal_memory_source_receipts",
    "formal_memory_organizer_inputs",
    "formal_memory_organizer_commit_heads",
    "formal_memory_revisions",
    "formal_memory_m01_origins",
    "formal_memory_m01_watermarks",
    "formal_memory_history_heads",
    "formal_memory_migration_candidates",
    "formal_memory_migration_sources",
    "temporary_knowledge_records",
    "formal_knowledge_records",
    "social_organizations",
    "social_organization_memberships",
    "organizer_plans",
    "organizer_plan_run_bindings",
    "organizer_receipts",
    "organizer_period_progress",
    "formal_run_input_manifests",
    "formal_run_input_manifest_members",
    "formal_run_source_activations",
    "formal_run_input_consumptions",
    "restore_row_errors",
    "beichen_governance.installation_root_binding",
    "beichen_governance.governance_state",
    "beichen_governance.permission_groups",
    "beichen_governance.external_core_admins",
    "beichen_governance.governance_proposals",
    "beichen_governance.governance_proposal_voters",
    "beichen_governance.governance_votes",
    "beichen_governance.consumed_reauth_receipts",
    "beichen_governance.governance_apply_receipts",
];

/// RecoverySnapshot v2 is the only format this test runtime writes or restores.
/// Historical v4 inline memory is upgraded to the v5 payload layout. Pre-v7
/// snapshots lack the formal knowledge table; pre-v8 snapshots lack custom fields.
pub const XINGSHI_JSONL_BACKUP_SCHEMA_VERSION: u32 = 2;
const XINGSHI_INCREMENTAL_BACKUP_SCHEMA_VERSION: u32 = 2;
pub const MAX_XINGSHI_BACKUP_MANIFEST_BYTES: u64 = 1024 * 1024;
pub const MAX_XINGSHI_BACKUP_JSONL_LINE_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_XINGSHI_BACKUP_LOGICAL_ROW_BYTES: u64 = 576 * 1024 * 1024;
const MAX_XINGSHI_BACKUP_INLINE_ROW_BYTES: usize = 8 * 1024 * 1024;
const XINGSHI_BACKUP_CHUNK_BYTES: usize = 6 * 1024 * 1024;
const MAX_XINGSHI_BACKUP_KEY_BYTES: usize = 8 * 1024;
const MAX_XINGSHI_BACKUP_TABLES: usize = XINGSHI_FORMAL_BACKUP_TABLES.len();
const KNOWLEDGE_BACKUP_VERSION: u32 = 7;
const KNOWLEDGE_EXTENSIONS_BACKUP_VERSION: u32 = 8;
const FORMAL_KNOWLEDGE_TABLE: &str = "formal_knowledge_records";
const TEMP_KNOWLEDGE_COLUMNS: [&str; 2] = ["title", "internalized_revision"];
const KNOWLEDGE_EXTENSION_COLUMNS: [&str; 2] = ["custom_fields_json", "field_schema_snapshot_json"];
const KNOWLEDGE_EXTENSION_CONSTRAINTS: [&str; 2] = [
    "knowledge_custom_fields_check", "knowledge_field_schema_snapshot_check",
];
const INCREMENTAL_ANCHOR_TAIL_PAGE_BYTES: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupCreateDisposition {
    Created,
    Existing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XingshiBackupAvailability {
    LocalVerified,
    ImportedUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XingshiBackupExportPurpose {
    RecoverySnapshot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XingshiBackupRecoveryCapability {
    EmptyOrReplaceWorkspace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XingshiBackupPeriodKeySemantics {
    ScheduleLabel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XingshiBackupNonterminalPolicy {
    ExcludeExporterRequireOthersTerminal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XingshiRestoreReceiptPolicy {
    TargetLocalAppendOnlyExcluded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XingshiBackupReceiptPathSemantics {
    ImportedPathsAuditOnlyUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XingshiRestoreMode {
    RequireEmpty,
    ReplaceWorkspace,
}

impl XingshiRestoreMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::RequireEmpty => "require_empty",
            Self::ReplaceWorkspace => "replace_workspace",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XingshiRestoreDisposition {
    Restored,
    /// The verified source was applied as far as its typed rows allowed.  One
    /// or more logical row positions now have durable structured error
    /// projections instead of silently disappearing or being LLM-rewritten.
    RestoredWithRowErrors,
    Existing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupRequest {
    pub backup_id: String,
    pub run_id: String,
    pub workspace_id: String,
    pub period_key: String,
    pub created_at_unix_ms: u64,
}

impl BackupRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_backup_id(&self.backup_id)?;
        validate_identifier(&self.run_id)?;
        validate_identifier(&self.workspace_id)?;
        validate_identifier(&self.period_key)?;
        if self.created_at_unix_ms == 0 {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XingshiBackupTableManifest {
    pub table_name: String,
    pub file_name: String,
    pub logical_row_count: u64,
    pub physical_entry_count: u64,
    pub byte_count: u64,
    pub sha256: String,
    pub first_key: Option<String>,
    pub last_key: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XingshiBackupManifest {
    pub schema_version: u32,
    pub postgres_migration_version: u32,
    pub postgres_schema_fingerprint_sha256: String,
    pub table_spec_fingerprint_sha256: String,
    pub backup_id: String,
    pub source_run_id: String,
    pub workspace_id: String,
    pub period_key: String,
    pub period_key_semantics: XingshiBackupPeriodKeySemantics,
    pub application_version: String,
    pub created_at_unix_ms: u64,
    pub export_purpose: XingshiBackupExportPurpose,
    pub recovery_capability: XingshiBackupRecoveryCapability,
    pub nonterminal_policy: XingshiBackupNonterminalPolicy,
    pub restore_requires_offline_worker_fence: bool,
    pub restore_receipt_policy: XingshiRestoreReceiptPolicy,
    pub backup_receipt_path_semantics: XingshiBackupReceiptPathSemantics,
    pub includes_job_queue: bool,
    pub includes_host_artifacts: bool,
    pub includes_restore_receipts: bool,
    /// The source-ledger high-water mark in the same serializable snapshot as
    /// the full baseline. Incremental segments begin strictly after it.
    pub change_ledger_high_watermark: u64,
    /// One creation-time digest over the bounded final page of every table
    /// file. Incremental append checks this small immutable surface instead of
    /// reparsing and rehashing the entire recovery snapshot.
    pub incremental_anchor_tail_sha256: String,
    pub tables: Vec<XingshiBackupTableManifest>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XingshiOfflineRestoreRequest {
    pub restore_id: String,
    pub backup: BackupRequest,
    pub expected_manifest_sha256: String,
    pub offline_fence_id: String,
    pub mode: XingshiRestoreMode,
    pub restored_at_unix_ms: u64,
}

/// One non-sensitive checkpoint emitted by the opt-in offline-restore
/// observer. It never carries request identifiers, hashes, paths, SQL, row
/// values, or credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XingshiRestoreDiagnosticEvent {
    pub stage: &'static str,
    pub outcome: XingshiRestoreDiagnosticOutcome,
    pub table_name: Option<&'static str>,
    pub completed_units: Option<u32>,
    pub total_units: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XingshiRestoreDiagnosticOutcome {
    Started,
    Passed,
    Failed,
    Skipped,
}

impl XingshiOfflineRestoreRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.restore_id)?;
        self.backup.validate()?;
        validate_sha256(&self.expected_manifest_sha256)?;
        validate_identifier(&self.offline_fence_id)?;
        if self.restored_at_unix_ms == 0 {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        Ok(())
    }

    fn request_sha256(&self) -> Result<String, XingshiFormalError> {
        Ok(sha256_bytes(&canonical_json_bytes(self)?))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XingshiRestoreReceipt {
    pub disposition: XingshiRestoreDisposition,
    pub restore_id: String,
    pub backup_id: String,
    pub source_run_id: String,
    pub workspace_id: String,
    pub manifest_sha256: String,
    pub restored_row_counts: BTreeMap<String, u64>,
    #[serde(default)]
    pub restored_row_error_counts: BTreeMap<String, u64>,
    pub mode: XingshiRestoreMode,
    pub offline_fence_id: String,
    pub restored_at_unix_ms: u64,
}

/// The state the administrator observed for the single logical row before a
/// precise restore.  A canonical row hash works across tables whose durable
/// schema has no common revision column, while still making the replacement a
/// compare-and-set operation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum XingshiRowRestoreExpectedCurrent {
    Absent,
    RowSha256 { row_sha256: String },
}

impl XingshiRowRestoreExpectedCurrent {
    fn state_and_hash(&self) -> (&'static str, Option<&str>) {
        match self {
            Self::Absent => ("absent", None),
            Self::RowSha256 { row_sha256 } => ("row_sha256", Some(row_sha256)),
        }
    }
}

/// A fixed, typed request for restoring exactly one authoritative Xingshi
/// logical row from a verified recovery snapshot.  It intentionally carries
/// neither a filesystem path nor executable SQL: the backup id resolves under
/// the service-owned backup root and the table must be one of the static
/// authoritative table specifications.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XingshiRowRestoreRequest {
    pub restore_attempt_id: String,
    pub backup: BackupRequest,
    pub table_name: String,
    pub target_key: serde_json::Value,
    pub expected_current: XingshiRowRestoreExpectedCurrent,
    pub restored_at_unix_ms: u64,
}

impl XingshiRowRestoreRequest {
    fn validate(&self) -> Result<(), XingshiFormalError> {
        validate_identifier(&self.restore_attempt_id)?;
        self.backup.validate()?;
        validate_row_restore_table_name(&self.table_name)?;
        if !self.target_key.is_object() {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        if let XingshiRowRestoreExpectedCurrent::RowSha256 { row_sha256 } = &self.expected_current {
            validate_sha256(row_sha256)?;
        }
        if self.restored_at_unix_ms == 0 {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        Ok(())
    }

    fn request_sha256(&self) -> Result<String, XingshiFormalError> {
        Ok(sha256_bytes(&canonical_json_bytes(self)?))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XingshiReferenceRowRestoreProvenance {
    pub package_id: String,
    pub inventory_sha256: String,
    pub material_id: String,
    pub material_sha256: String,
    pub captured_at_unix_ms: u64,
    pub record_index: u64,
}

/// Content rows represented inline by the captured relation. Execution,
/// authorization, generation control and compound payloads have no adapter.
pub const XINGSHI_REFERENCE_ROW_REPAIR_TABLES:&[&str]=&["event_records","cognition_records","relationship_records",
    "weekly_journals","monthly_journals","yearly_journals","temporary_knowledge_records","social_organizations","social_organization_memberships"];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XingshiReferenceRowRestoreRequest {
    pub restore_attempt_id: String,
    pub workspace_id: String,
    pub table_name: String,
    pub target_key: serde_json::Value,
    pub expected_current: XingshiRowRestoreExpectedCurrent,
    pub source: XingshiReferenceRowRestoreProvenance,
    pub restored_at_unix_ms: u64,
}

/// Created by the authenticated material owner, never deserialized from a tool
/// request. No backup manifest, schema DDL, path, or model-supplied row is used.
pub struct VerifiedXingshiReferenceRow {
    source: XingshiReferenceRowRestoreProvenance,
    table_name: String,
    header: serde_json::Value,
    row: serde_json::Value,
}

impl VerifiedXingshiReferenceRow {
    pub fn from_authenticated_material(source: XingshiReferenceRowRestoreProvenance, table_name: String,
        header: serde_json::Value, row: serde_json::Value) -> Result<Self, XingshiFormalError> {
        for hash in [&source.package_id,&source.inventory_sha256,&source.material_id,&source.material_sha256] { validate_sha256(hash)?; }
        validate_row_restore_table_name(&table_name)?;
        if !XINGSHI_REFERENCE_ROW_REPAIR_TABLES.contains(&table_name.as_str()){
            return Err(XingshiFormalError::with_diagnostic_code(XingshiFormalErrorKind::InvalidRequest,"xingshi.repair.unsupported_owner_adapter"));
        }
        if source.captured_at_unix_ms==0 || header["format"]!="yichen.xingshi.readonly_relation.v1"
            || header["source"]["schema_name"]!="yichen_xingshi" || header["source"]["relation_name"]!=table_name
            || header["source"]["capture_policy"]!="rows" || !row.is_object() || is_governance_backup_table(&table_name) {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest));
        }
        Ok(Self{source,table_name,header,row})
    }
}

impl XingshiReferenceRowRestoreRequest {
    // The existing receipt ledger has historical column names. These are the
    // actual container/material identities, not a fabricated formal backup or
    // a claim that a formal source run exists. The public source is explicit.
    fn ledger_request(&self) -> Result<XingshiRowRestoreRequest, XingshiFormalError> {
        for hash in [&self.source.package_id,&self.source.inventory_sha256,&self.source.material_id,&self.source.material_sha256] { validate_sha256(hash)?; }
        let request=XingshiRowRestoreRequest{restore_attempt_id:self.restore_attempt_id.clone(),backup:BackupRequest{
            backup_id:self.source.package_id.clone(),run_id:self.source.material_id.clone(),workspace_id:self.workspace_id.clone(),
            period_key:"encrypted_reference".to_owned(),created_at_unix_ms:self.source.captured_at_unix_ms},table_name:self.table_name.clone(),
            target_key:self.target_key.clone(),expected_current:self.expected_current.clone(),restored_at_unix_ms:self.restored_at_unix_ms};
        request.validate()?;Ok(request)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XingshiReferenceRowRestoreReceipt {
    pub source_kind: String,
    pub source: XingshiReferenceRowRestoreProvenance,
    pub receipt: XingshiRowRestoreReceipt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XingshiRowRestoreDisposition {
    Restored,
    /// A response-loss retry found the durable successful receipt.  The
    /// target row is not written again.
    Existing,
    /// The target position has a structured `restore_row_errors` projection;
    /// no partial replacement was committed.
    RowError,
    /// The named table is a derived projection and must be rebuilt from its
    /// authoritative sources rather than patched row-by-row.
    RebuildRequired,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XingshiRowRestoreReceipt {
    pub disposition: XingshiRowRestoreDisposition,
    pub restore_attempt_id: String,
    pub backup_id: String,
    pub source_run_id: String,
    pub workspace_id: String,
    pub period_key: String,
    pub backup_created_at_unix_ms: u64,
    pub expected_manifest_sha256: String,
    /// `None` means the backup could not be fully verified, so the runtime
    /// deliberately makes no claim that it restored an on-disk source row.
    pub manifest_sha256: Option<String>,
    pub table_name: String,
    pub target_key: serde_json::Value,
    pub target_key_sha256: String,
    pub source_row_key: Option<String>,
    pub source_row_sha256: Option<String>,
    pub expected_current: XingshiRowRestoreExpectedCurrent,
    /// Hash of the database row after a successful replacement.  It can be
    /// re-read through the typed table/key path to verify the receipt later.
    pub restored_row_sha256: Option<String>,
    pub error_code: Option<String>,
    pub restored_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XingshiBackupVerificationReceipt {
    pub backup_id: String,
    pub workspace_id: String,
    pub manifest_sha256: String,
    pub verified_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XingshiBackupAnchor {
    pub backup_id: String,
    pub run_id: String,
    pub workspace_id: String,
    pub period_key: String,
    pub manifest_sha256: String,
    pub created_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct XingshiBackupReceipt {
    pub disposition: BackupCreateDisposition,
    pub availability: XingshiBackupAvailability,
    pub backup_id: String,
    pub run_id: String,
    pub workspace_id: String,
    pub period_key: String,
    pub directory: String,
    pub manifest_sha256: String,
    pub manifest: XingshiBackupManifest,
    pub created_at_unix_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncrementalBackupCreateDisposition {
    BaselineAndAppended,
    Appended,
    Existing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XingshiIncrementalBackupManifest {
    pub schema_version: u32,
    pub segment_id: String,
    pub workspace_id: String,
    pub run_id: String,
    pub period_key: String,
    pub baseline_backup_id: String,
    pub baseline_manifest_sha256: String,
    pub baseline_change_ledger_high_watermark: u64,
    pub previous_segment_id: Option<String>,
    pub first_change_seq: u64,
    pub last_change_seq: u64,
    pub change_count: u64,
    pub changes_sha256: String,
    pub created_at_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes_layout: Option<XingshiBackupTableManifest>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct XingshiIncrementalBackupChange {
    change_seq: u64,
    table_name: String,
    operation: String,
    row_key: String,
    row: serde_json::Value,
    changed_at_unix_ms: u64,
}

#[derive(Clone, Debug)]
struct LoadedIncrementalBackupSegment {
    directory: PathBuf,
    manifest: XingshiIncrementalBackupManifest,
}

#[derive(Clone, Copy)]
enum RestoreSourceKind {
    Baseline,
    Incremental,
}

impl RestoreSourceKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Incremental => "incremental",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XingshiIncrementalBackupReceipt {
    pub disposition: IncrementalBackupCreateDisposition,
    pub backup_id: String,
    pub run_id: String,
    pub workspace_id: String,
    pub period_key: String,
    pub baseline_backup: Option<XingshiBackupReceipt>,
    pub segment_id: String,
    pub manifest_id: String,
    pub directory: String,
    pub manifest_sha256: String,
    pub manifest: XingshiIncrementalBackupManifest,
    pub created_at_unix_ms: u64,
}

pub struct XingshiJsonlBackupService {
    client: Mutex<Client>,
    backup_root: PathBuf,
    application_version: String,
}

#[derive(Serialize)]
#[serde(tag = "entry_kind", rename_all = "snake_case")]
enum BackupJsonlEntryRef<'a> {
    Row {
        entry_key: &'a str,
        logical_key: &'a str,
        row_sha256: &'a str,
        row: &'a serde_json::Value,
    },
    RowChunk {
        entry_key: &'a str,
        logical_key: &'a str,
        chunk_ordinal: u32,
        chunk_count: u32,
        row_byte_count: u64,
        row_sha256: &'a str,
        chunk_sha256: &'a str,
        row_bytes_base64: &'a str,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "entry_kind", rename_all = "snake_case", deny_unknown_fields)]
enum BackupJsonlEntry {
    Row {
        entry_key: String,
        logical_key: String,
        row_sha256: String,
        row: serde_json::Value,
    },
    RowChunk {
        entry_key: String,
        logical_key: String,
        chunk_ordinal: u32,
        chunk_count: u32,
        row_byte_count: u64,
        row_sha256: String,
        chunk_sha256: String,
        row_bytes_base64: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BackupJsonlEnvelope {
    key: String,
    row: serde_json::Value,
}

#[derive(Clone, Debug)]
struct VerifiedBackupRow {
    source_row_key: String,
    source_row_sha256: String,
    row: serde_json::Value,
}

struct BackupChunkAssembly {
    logical_key: String,
    next_ordinal: u32,
    chunk_count: u32,
    row_byte_count: u64,
    row_sha256: String,
    row_bytes: Vec<u8>,
}

fn validate_backup_logical_key(value: &str) -> Result<(), XingshiFormalError> {
    if value.is_empty()
        || value.len() > MAX_XINGSHI_BACKUP_KEY_BYTES
        || value
            .chars()
            .any(|character| character == '\0' || character == '\r' || character == '\n')
    {
        return Err(backup_integrity());
    }
    Ok(())
}

fn backup_row_entry_key(logical_key: &str) -> String {
    format!("row:{}", sha256_bytes(logical_key.as_bytes()))
}

fn backup_chunk_entry_key(logical_key: &str, chunk_ordinal: u32) -> String {
    format!(
        "chunk:{}:{chunk_ordinal:08x}",
        sha256_bytes(logical_key.as_bytes())
    )
}

fn write_backup_entry(
    file: &mut File,
    digest: &mut Sha256,
    byte_count: &mut u64,
    entry: &BackupJsonlEntryRef<'_>,
) -> Result<(), XingshiFormalError> {
    let mut line = canonical_json_bytes(entry)?;
    line.push(b'\n');
    if line.len() as u64 > MAX_XINGSHI_BACKUP_JSONL_LINE_BYTES {
        return Err(backup_integrity());
    }
    file.write_all(&line).map_err(backup_io)?;
    digest.update(&line);
    *byte_count = byte_count
        .checked_add(line.len() as u64)
        .ok_or_else(backup_integrity)?;
    Ok(())
}

fn write_chunked_backup_value(
    file: &mut File,
    digest: &mut Sha256,
    byte_count: &mut u64,
    logical_key: &str,
    value: &serde_json::Value,
) -> Result<u64, XingshiFormalError> {
    validate_backup_logical_key(logical_key)?;
    let row_bytes = canonical_value_bytes(value)?;
    if row_bytes.len() as u64 > MAX_XINGSHI_BACKUP_LOGICAL_ROW_BYTES {
        return Err(backup_integrity());
    }
    let row_sha256 = sha256_bytes(&row_bytes);
    if row_bytes.len() <= MAX_XINGSHI_BACKUP_INLINE_ROW_BYTES {
        let entry_key = backup_row_entry_key(logical_key);
        write_backup_entry(file, digest, byte_count, &BackupJsonlEntryRef::Row {
            entry_key: &entry_key, logical_key, row_sha256: &row_sha256, row: value,
        })?;
        return Ok(1);
    }
    let chunk_count = u32::try_from(row_bytes.len().div_ceil(XINGSHI_BACKUP_CHUNK_BYTES))
        .map_err(|_| backup_integrity())?;
    for (index, chunk) in row_bytes.chunks(XINGSHI_BACKUP_CHUNK_BYTES).enumerate() {
        let chunk_ordinal = u32::try_from(index).map_err(|_| backup_integrity())?;
        let entry_key = backup_chunk_entry_key(logical_key, chunk_ordinal);
        let chunk_sha256 = sha256_bytes(chunk);
        let row_bytes_base64 = BASE64_STANDARD.encode(chunk);
        write_backup_entry(file, digest, byte_count, &BackupJsonlEntryRef::RowChunk {
            entry_key: &entry_key, logical_key, chunk_ordinal, chunk_count,
            row_byte_count: row_bytes.len() as u64, row_sha256: &row_sha256,
            chunk_sha256: &chunk_sha256, row_bytes_base64: &row_bytes_base64,
        })?;
    }
    Ok(u64::from(chunk_count))
}

struct ExportedSnapshot {
    tables: Vec<XingshiBackupTableManifest>,
    postgres_schema_fingerprint_sha256: String,
    change_ledger_high_watermark: u64,
}

fn capture_backup_change_ledger_high_watermark(
    client: &mut Client,
    workspace_id: &str,
) -> Result<u64, XingshiFormalError> {
    let mut transaction = client.transaction().map_err(backup_database)?;
    // Sequence values are allocated before commit. This short write fence waits
    // for every ledger INSERT already in flight, so no lower sequence can
    // appear after the captured watermark. Later writes receive higher values.
    transaction
        .batch_execute(
            "LOCK TABLE yichen_xingshi.backup_change_ledger
             IN SHARE ROW EXCLUSIVE MODE",
        )
        .map_err(backup_database)?;
    let high_watermark = transaction
        .query_one(
            "SELECT GREATEST(
                        COALESCE((
                            SELECT max(change_seq)
                            FROM yichen_xingshi.backup_change_ledger
                            WHERE workspace_id = $1
                        ), 0),
                        COALESCE((
                            SELECT last_change_seq
                            FROM yichen_xingshi.incremental_backup_cursors
                            WHERE workspace_id = $1
                        ), 0)
                    ) AS change_seq",
            &[&workspace_id],
        )
        .map_err(backup_database)?
        .get::<_, i64>("change_seq");
    let high_watermark = to_u64(high_watermark)?;
    transaction.commit().map_err(backup_database)?;
    Ok(high_watermark)
}

static BACKUP_ATTEMPT_COUNTER: AtomicU64 = AtomicU64::new(0);

impl XingshiJsonlBackupService {
    pub fn new(
        client: Client,
        backup_root: &Path,
        application_version: impl Into<String>,
    ) -> Result<Self, XingshiFormalError> {
        validate_absolute_clean_path(backup_root)?;
        reject_link_or_reparse_if_present(backup_root)?;
        fs::create_dir_all(backup_root).map_err(backup_io)?;
        require_plain_directory(backup_root)?;
        let backup_root = backup_root.canonicalize().map_err(backup_io)?;
        require_plain_directory(&backup_root)?;
        sync_directory(&backup_root)?;
        let application_version = application_version.into();
        if application_version.is_empty()
            || application_version.len() > 64
            || !application_version
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        Ok(Self {
            client: Mutex::new(client),
            backup_root,
            application_version,
        })
    }

    pub fn create_backup(
        &self,
        request: BackupRequest,
    ) -> Result<XingshiBackupReceipt, XingshiFormalError> {
        self.create_backup_with_fence(request, None, None)
    }

    pub fn create_backup_fenced(
        &self,
        request: BackupRequest,
        fence: &FormalExecutionLeaseFence,
        now_unix_ms: u64,
    ) -> Result<XingshiBackupReceipt, XingshiFormalError> {
        if fence.step_kind != FormalStepKind::Backup {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        self.create_backup_with_fence(request, Some(fence), Some(now_unix_ms))
    }

    /// Appends the changed rows since the workspace cursor. The first run after
    /// the formal-memory foundation creates one verified full recovery anchor, then every
    /// later monthly run writes only a durable JSONL change segment.
    pub fn create_incremental_backup_fenced(
        &self,
        request: BackupRequest,
        fence: &FormalExecutionLeaseFence,
        now_unix_ms: u64,
    ) -> Result<XingshiIncrementalBackupReceipt, XingshiFormalError> {
        if fence.step_kind != FormalStepKind::Backup {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        request.validate()?;
        let lock_key = format!("incremental:{}", backup_advisory_lock_key(&request));
        let mut client = self.client()?;
        client
            .query_one(
                "SELECT pg_advisory_lock(hashtextextended($1::text, 0))",
                &[&lock_key],
            )
            .map_err(backup_database)?;
        let appended = (|| {
            // A retry of an already-persisted segment remains idempotent and
            // never creates a second full anchor.
            let segment_exists = client
                .query_opt(
                    "SELECT 1
                     FROM yichen_xingshi.incremental_backup_segments
                     WHERE workspace_id = $1 AND run_id = $2",
                    &[&request.workspace_id, &request.run_id],
                )
                .map_err(backup_database)?
                .is_some();
            if segment_exists {
                return self.append_incremental_backup_locked(
                    &mut client,
                    &request,
                    fence,
                    now_unix_ms,
                    None,
                );
            }

            // The first segment creates one full anchor. Every later segment
            // re-verifies that same current-contract anchor before append.
            let needs_baseline = self
                .incremental_anchor_is_missing(&mut client, &request)
                .map_err(|error| {
                    backup_integrity_stage(error, "xingshi.formal_backup_integrity_anchor_invalid")
                })?;
            let baseline_backup = if needs_baseline {
                Some(
                    self.create_incremental_baseline_locked(
                        &mut client,
                        &request,
                        fence,
                        now_unix_ms,
                    )
                    .map_err(|error| {
                        backup_integrity_stage(
                            error,
                            "xingshi.formal_backup_integrity_baseline_create_failed",
                        )
                    })?,
                )
            } else {
                None
            };
            self.append_incremental_backup_locked(
                &mut client,
                &request,
                fence,
                now_unix_ms,
                baseline_backup,
            )
            .map_err(|error| {
                backup_integrity_stage(
                    error,
                    "xingshi.formal_backup_integrity_segment_append_failed",
                )
            })
        })();
        let unlock = client
            .query_one(
                "SELECT pg_advisory_unlock(hashtextextended($1::text, 0)) AS unlocked",
                &[&lock_key],
            )
            .map_err(backup_database)
            .and_then(|row| {
                if row.get::<_, bool>("unlocked") {
                    Ok(())
                } else {
                    Err(XingshiFormalError::new(
                        XingshiFormalErrorKind::BackupUnavailable,
                    ))
                }
            });
        match (appended, unlock) {
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
            (Ok(receipt), Ok(())) => Ok(receipt),
        }
    }

    fn append_incremental_backup_locked(
        &self,
        client: &mut Client,
        request: &BackupRequest,
        fence: &FormalExecutionLeaseFence,
        now_unix_ms: u64,
        baseline_backup: Option<(XingshiBackupReceipt, u64)>,
    ) -> Result<XingshiIncrementalBackupReceipt, XingshiFormalError> {
        let segment_id = incremental_segment_id(request);
        let manifest_id = incremental_manifest_id(&segment_id);
        let final_path = checked_backup_child(&self.backup_root, &segment_id)?;
        let mut transaction = client.transaction().map_err(backup_database)?;
        Self::validate_backup_execution_lease(&mut transaction, fence, now_unix_ms)?;
        validate_backup_run_transaction(&mut transaction, request)?;

        if let Some(row) = transaction
            .query_opt(
                "SELECT segment.segment_id, segment.workspace_id, segment.run_id,
                        segment.period_key, segment.storage_ref, segment.payload_sha256,
                        segment.created_at_unix_ms, manifest.manifest_id,
                        manifest.manifest_json::text AS manifest_json_text,
                        manifest.manifest_sha256
                 FROM yichen_xingshi.incremental_backup_segments AS segment
                 JOIN yichen_xingshi.incremental_backup_manifests AS manifest
                   ON manifest.segment_id = segment.segment_id
                 WHERE segment.workspace_id = $1 AND segment.run_id = $2
                 FOR UPDATE",
                &[&request.workspace_id, &request.run_id],
            )
            .map_err(backup_database)?
        {
            let manifest: XingshiIncrementalBackupManifest =
                serde_json::from_str(row.get("manifest_json_text")).map_err(|_| {
                    backup_integrity_code(
                        "xingshi.formal_backup_integrity_existing_segment_invalid",
                    )
                })?;
            if row.get::<_, String>("segment_id") != segment_id
                || row.get::<_, String>("workspace_id") != request.workspace_id
                || row.get::<_, String>("run_id") != request.run_id
                || row.get::<_, String>("period_key") != request.period_key
                || row.get::<_, String>("manifest_id") != manifest_id
                || row.get::<_, String>("manifest_sha256")
                    != sha256_bytes(&canonical_json_bytes(&manifest)?)
                || row.get::<_, String>("payload_sha256") != manifest.changes_sha256
                || manifest.segment_id != segment_id
                || manifest.workspace_id != request.workspace_id
                || manifest.run_id != request.run_id
                || manifest.period_key != request.period_key
                || !matches!(manifest.schema_version, 1 | XINGSHI_INCREMENTAL_BACKUP_SCHEMA_VERSION)
                || validate_backup_id(&manifest.baseline_backup_id).is_err()
                || validate_sha256(&manifest.baseline_manifest_sha256).is_err()
                || manifest.baseline_change_ledger_high_watermark > manifest.last_change_seq
            {
                return Err(backup_integrity_code(
                    "xingshi.formal_backup_integrity_existing_segment_invalid",
                ));
            }
            let directory = row.get::<_, String>("storage_ref");
            let expected = final_path.to_str().ok_or_else(|| {
                backup_integrity_code("xingshi.formal_backup_integrity_existing_segment_invalid")
            })?;
            if directory != expected || !path_exists_no_follow(&final_path)? {
                return Err(backup_integrity_code(
                    "xingshi.formal_backup_integrity_existing_segment_invalid",
                ));
            }
            transaction.commit().map_err(backup_database)?;
            return Ok(XingshiIncrementalBackupReceipt {
                disposition: IncrementalBackupCreateDisposition::Existing,
                backup_id: request.backup_id.clone(),
                run_id: request.run_id.clone(),
                workspace_id: request.workspace_id.clone(),
                period_key: request.period_key.clone(),
                baseline_backup: None,
                segment_id,
                manifest_id,
                directory,
                manifest_sha256: row.get("manifest_sha256"),
                manifest,
                created_at_unix_ms: to_u64(row.get("created_at_unix_ms"))?,
            });
        }
        if path_exists_no_follow(&final_path)? {
            return Err(backup_integrity_code(
                "xingshi.formal_backup_integrity_segment_path_collision",
            ));
        }

        // Wait for ledger inserts that already allocated a sequence before
        // choosing the incremental range. New inserts wait until this segment,
        // cursor, and covered-row pruning commit together.
        transaction
            .batch_execute(
                "LOCK TABLE yichen_xingshi.backup_change_ledger
                 IN SHARE ROW EXCLUSIVE MODE",
            )
            .map_err(backup_database)?;

        reject_nonterminal_runs_other_than_exporter(
            &mut transaction,
            &request.workspace_id,
            &request.run_id,
        )?;

        let cursor = transaction
            .query_opt(
                "SELECT last_change_seq, last_segment_id
                 FROM yichen_xingshi.incremental_backup_cursors
                 WHERE workspace_id = $1 FOR UPDATE",
                &[&request.workspace_id],
            )
            .map_err(backup_database)?;
        let (
            last_cursor,
            previous_segment_id,
            baseline_backup_id,
            baseline_manifest_sha256,
            baseline_change_ledger_high_watermark,
        ) = match cursor {
            Some(row) => {
                let last_cursor = to_u64(row.get::<_, i64>("last_change_seq")).map_err(|_| {
                    backup_integrity_code("xingshi.formal_backup_integrity_cursor_chain_invalid")
                })?;
                let previous_segment_id = row
                    .get::<_, Option<String>>("last_segment_id")
                    .ok_or_else(|| {
                        backup_integrity_code(
                            "xingshi.formal_backup_integrity_cursor_chain_invalid",
                        )
                    })?;
                let prior = transaction
                    .query_one(
                        "SELECT manifest.manifest_json::text AS manifest_json_text
                         FROM yichen_xingshi.incremental_backup_manifests AS manifest
                         WHERE manifest.segment_id = $1 AND manifest.workspace_id = $2",
                        &[&previous_segment_id, &request.workspace_id],
                    )
                    .map_err(backup_database)?;
                let prior: XingshiIncrementalBackupManifest =
                    serde_json::from_str(prior.get("manifest_json_text")).map_err(|_| {
                        backup_integrity_code(
                            "xingshi.formal_backup_integrity_cursor_chain_invalid",
                        )
                    })?;
                if !matches!(prior.schema_version, 1 | XINGSHI_INCREMENTAL_BACKUP_SCHEMA_VERSION)
                    || prior.segment_id != previous_segment_id
                    || prior.workspace_id != request.workspace_id
                    || prior.last_change_seq != last_cursor
                    || validate_backup_id(&prior.baseline_backup_id).is_err()
                    || validate_sha256(&prior.baseline_manifest_sha256).is_err()
                    || prior.baseline_change_ledger_high_watermark > last_cursor
                {
                    return Err(backup_integrity_code(
                        "xingshi.formal_backup_integrity_cursor_chain_invalid",
                    ));
                }
                (
                    last_cursor,
                    Some(previous_segment_id),
                    prior.baseline_backup_id,
                    prior.baseline_manifest_sha256,
                    prior.baseline_change_ledger_high_watermark,
                )
            }
            None => {
                let (baseline, baseline_cursor) = baseline_backup.as_ref().ok_or_else(|| {
                    backup_integrity_code("xingshi.formal_backup_integrity_cursor_chain_invalid")
                })?;
                if baseline.manifest.change_ledger_high_watermark != *baseline_cursor {
                    return Err(backup_integrity_code(
                        "xingshi.formal_backup_integrity_cursor_chain_invalid",
                    ));
                }
                (
                    *baseline_cursor,
                    None,
                    baseline.backup_id.clone(),
                    baseline.manifest_sha256.clone(),
                    *baseline_cursor,
                )
            }
        };
        let baseline_receipt = baseline_backup.as_ref().map(|(receipt, _)| receipt.clone());
        let changes = transaction
            .query(
                "SELECT change_seq, table_name, operation, row_key,
                        yichen_xingshi.backup_change_row_logical(ledger)::text AS row_json_text,
                        changed_at_unix_ms
                 FROM yichen_xingshi.backup_change_ledger AS ledger
                 WHERE workspace_id = $1 AND change_seq > $2
                 ORDER BY change_seq",
                &[&request.workspace_id, &to_i64(last_cursor)?],
            )
            .map_err(backup_database)?;
        let staging = create_unique_staging_directory(&self.backup_root, &segment_id)?;
        let mut staged_renamed = false;
        let append = (|| {
            let changes_path = staging.join("changes.jsonl");
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&changes_path)
                .map_err(backup_io)?;
            let mut digest = Sha256::new();
            let mut first_change_seq = None;
            let mut last_change_seq = last_cursor;
            let mut change_count = 0_u64;
            let mut physical_entry_count = 0_u64;
            let mut byte_count = 0_u64;
            let mut last_key = None;
            for row in changes {
                let change_seq = to_u64(row.get::<_, i64>("change_seq")).map_err(|_| {
                    backup_integrity_code("xingshi.formal_backup_integrity_change_record_invalid")
                })?;
                let mut row_json: serde_json::Value =
                    serde_json::from_str(row.get("row_json_text")).map_err(|_| {
                        backup_integrity_code(
                            "xingshi.formal_backup_integrity_change_record_invalid",
                        )
                    })?;
                let ledger_table_name = row.get::<_, String>("table_name");
                let table_name = canonical_incremental_change_table_name(&ledger_table_name);
                last_change_seq = change_seq;
                if !XINGSHI_FORMAL_BACKUP_TABLES.contains(&table_name) {
                    if matches!(
                        table_name,
                        "cognition_fast_map"
                            | "relationship_account_bindings"
                            | "relationship_person_edges"
                    ) {
                        continue;
                    }
                    return Err(backup_integrity_code(
                        "xingshi.formal_backup_integrity_change_table_unknown",
                    ));
                }
                // The currently-running monthly backup is intentionally
                // excluded from its own recovery material.  Its job/step/
                // receipt rows are rebuilt by the recovering runtime, but we
                // still advance the raw cursor across them so later segments
                // cannot accidentally replay exporter-local state.
                if row_is_owned_by_run(&row_json, &request.run_id) {
                    continue;
                }
                if table_name == "backup_receipts" {
                    make_backup_receipt_portable(&mut row_json).map_err(|_| {
                        backup_integrity_code(
                            "xingshi.formal_backup_integrity_change_record_invalid",
                        )
                    })?;
                }
                let changed_at_unix_ms =
                    to_u64(row.get::<_, i64>("changed_at_unix_ms")).map_err(|_| {
                        backup_integrity_code(
                            "xingshi.formal_backup_integrity_change_record_invalid",
                        )
                    })?;
                let entry = serde_json::json!({
                    "change_seq": change_seq,
                    "table_name": table_name,
                    "operation": row.get::<_, String>("operation"),
                    "row_key": row.get::<_, String>("row_key"),
                    "row": row_json,
                    "changed_at_unix_ms": changed_at_unix_ms,
                });
                let key = format!("{change_seq:020}");
                physical_entry_count = physical_entry_count.checked_add(write_chunked_backup_value(
                    &mut file, &mut digest, &mut byte_count, &key, &entry,
                )?).ok_or_else(backup_integrity)?;
                last_key = Some(key);
                first_change_seq.get_or_insert(change_seq);
                change_count = change_count.checked_add(1).ok_or_else(|| {
                    backup_integrity_code("xingshi.formal_backup_integrity_change_record_invalid")
                })?;
            }
            finish_staged_backup_file(file)?;
            let changes_sha256 = format!("{:x}", digest.finalize());
            let manifest = XingshiIncrementalBackupManifest {
                schema_version: XINGSHI_INCREMENTAL_BACKUP_SCHEMA_VERSION,
                segment_id: segment_id.clone(),
                workspace_id: request.workspace_id.clone(),
                run_id: request.run_id.clone(),
                period_key: request.period_key.clone(),
                baseline_backup_id,
                baseline_manifest_sha256,
                baseline_change_ledger_high_watermark,
                previous_segment_id: previous_segment_id.clone(),
                first_change_seq: first_change_seq.unwrap_or(last_change_seq),
                last_change_seq,
                change_count,
                changes_sha256: changes_sha256.clone(),
                created_at_unix_ms: request.created_at_unix_ms,
                changes_layout: Some(XingshiBackupTableManifest {
                    table_name: "incremental_changes".to_owned(),
                    file_name: "changes.jsonl".to_owned(),
                    logical_row_count: change_count,
                    physical_entry_count,
                    byte_count,
                    sha256: changes_sha256.clone(),
                    first_key: first_change_seq.map(|seq| format!("{seq:020}")),
                    last_key,
                }),
            };
            let mut manifest_bytes = canonical_json_bytes(&manifest)?;
            let manifest_sha256 = sha256_bytes(&manifest_bytes);
            manifest_bytes.push(b'\n');
            write_synced(&staging.join("manifest.json"), &manifest_bytes)?;
            sync_directory(&staging)?;
            fs::rename(&staging, &final_path).map_err(backup_io)?;
            staged_renamed = true;
            sync_directory(&self.backup_root)?;
            let storage_ref = final_path.to_str().ok_or_else(backup_integrity)?.to_owned();
            let created = to_i64(request.created_at_unix_ms)?;
            let manifest_json = serde_json::to_string(&manifest).map_err(|_| backup_integrity())?;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.incremental_backup_segments
                        (segment_id, workspace_id, run_id, period_key, first_change_seq,
                         last_change_seq, change_count, storage_ref, payload_sha256,
                         created_at_unix_ms)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
                    &[
                        &segment_id,
                        &request.workspace_id,
                        &request.run_id,
                        &request.period_key,
                        &to_i64(manifest.first_change_seq)?,
                        &to_i64(last_change_seq)?,
                        &to_i64(change_count)?,
                        &storage_ref,
                        &changes_sha256,
                        &created,
                    ],
                )
                .map_err(backup_database)?;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.incremental_backup_manifests
                        (manifest_id, workspace_id, segment_id, previous_segment_id,
                         manifest_json, manifest_sha256, created_at_unix_ms)
                     VALUES ($1, $2, $3, $4, ($5::text)::jsonb, $6, $7)",
                    &[
                        &manifest_id,
                        &request.workspace_id,
                        &segment_id,
                        &previous_segment_id,
                        &manifest_json,
                        &manifest_sha256,
                        &created,
                    ],
                )
                .map_err(backup_database)?;
            transaction
                .execute(
                    "INSERT INTO yichen_xingshi.incremental_backup_cursors
                        (workspace_id, last_change_seq, last_segment_id, updated_at_unix_ms)
                     VALUES ($1, $2, $3, $4)
                     ON CONFLICT (workspace_id) DO UPDATE
                     SET last_change_seq = EXCLUDED.last_change_seq,
                         last_segment_id = EXCLUDED.last_segment_id,
                         updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
                    &[
                        &request.workspace_id,
                        &to_i64(last_change_seq)?,
                        &segment_id,
                        &created,
                    ],
                )
                .map_err(backup_database)?;
            transaction
                .execute(
                    "DELETE FROM yichen_xingshi.backup_change_ledger
                     WHERE workspace_id = $1 AND change_seq <= $2",
                    &[&request.workspace_id, &to_i64(last_change_seq)?],
                )
                .map_err(backup_database)?;
            transaction.commit().map_err(backup_database)?;
            Ok(XingshiIncrementalBackupReceipt {
                disposition: if baseline_backup.is_some() {
                    IncrementalBackupCreateDisposition::BaselineAndAppended
                } else {
                    IncrementalBackupCreateDisposition::Appended
                },
                backup_id: request.backup_id.clone(),
                run_id: request.run_id.clone(),
                workspace_id: request.workspace_id.clone(),
                period_key: request.period_key.clone(),
                baseline_backup: baseline_receipt,
                segment_id,
                manifest_id,
                directory: storage_ref,
                manifest_sha256,
                manifest,
                created_at_unix_ms: request.created_at_unix_ms,
            })
        })();
        if append.is_err() {
            if staged_renamed && require_plain_directory(&final_path).is_ok() {
                let _ = fs::remove_dir_all(&final_path);
                let _ = sync_directory(&self.backup_root);
            } else if !staged_renamed && require_plain_directory(&staging).is_ok() {
                let _ = fs::remove_dir_all(&staging);
            }
        }
        append
    }

    fn create_incremental_baseline_locked(
        &self,
        client: &mut Client,
        request: &BackupRequest,
        fence: &FormalExecutionLeaseFence,
        now_unix_ms: u64,
    ) -> Result<(XingshiBackupReceipt, u64), XingshiFormalError> {
        let final_path = checked_backup_child(&self.backup_root, &request.backup_id)?;
        validate_backup_run(client, request)?;
        let receipt_exists = validate_run_receipt(client, request, &final_path)?;
        if receipt_exists && !path_exists_no_follow(&final_path)? {
            return Err(backup_integrity());
        }
        let receipt = self.create_backup_locked(
            client,
            request,
            &final_path,
            Some(fence),
            Some(now_unix_ms),
        )?;
        let source_cursor = receipt.manifest.change_ledger_high_watermark;
        Ok((receipt, source_cursor))
    }

    /// Returns `true` only when this fresh workspace has no incremental
    /// cursor yet. Existing cursor and anchor data must match the sole current
    /// contract; any mismatch is an integrity failure, never an upgrade path.
    fn incremental_anchor_is_missing(
        &self,
        client: &mut Client,
        request: &BackupRequest,
    ) -> Result<bool, XingshiFormalError> {
        let cursor = client
            .query_opt(
                "SELECT last_change_seq, last_segment_id
                 FROM yichen_xingshi.incremental_backup_cursors
                 WHERE workspace_id = $1",
                &[&request.workspace_id],
            )
            .map_err(backup_database)?;
        let Some(cursor) = cursor else {
            return Ok(true);
        };
        let last_change_seq = to_u64(cursor.get::<_, i64>("last_change_seq"))?;
        let previous_segment_id = cursor
            .get::<_, Option<String>>("last_segment_id")
            .ok_or_else(backup_integrity)?;
        let prior_row = client
            .query_opt(
                "SELECT manifest_json::text AS manifest_json_text, manifest_sha256
                 FROM yichen_xingshi.incremental_backup_manifests
                 WHERE workspace_id = $1 AND segment_id = $2",
                &[&request.workspace_id, &previous_segment_id],
            )
            .map_err(backup_database)?
            .ok_or_else(backup_integrity)?;
        let prior: XingshiIncrementalBackupManifest =
            serde_json::from_str(prior_row.get("manifest_json_text"))
                .map_err(|_| backup_integrity())?;
        let prior_manifest_sha256 = prior_row.get::<_, String>("manifest_sha256");
        if !matches!(prior.schema_version, 1 | XINGSHI_INCREMENTAL_BACKUP_SCHEMA_VERSION)
            || prior.segment_id != previous_segment_id
            || prior.workspace_id != request.workspace_id
            || prior.last_change_seq != last_change_seq
            || validate_backup_id(&prior.baseline_backup_id).is_err()
            || validate_sha256(&prior.baseline_manifest_sha256).is_err()
            || prior.baseline_change_ledger_high_watermark > last_change_seq
            || prior_manifest_sha256 != sha256_bytes(&canonical_json_bytes(&prior)?)
        {
            return Err(backup_integrity());
        }

        let receipt_row = client
            .query_opt(
                "SELECT backup_id, run_id, workspace_id, period_key,
                        created_at_unix_ms, manifest_sha256, backup_directory,
                        availability, source_backup_directory
                 FROM yichen_xingshi.backup_receipts
                 WHERE workspace_id = $1 AND backup_id = $2",
                &[&request.workspace_id, &prior.baseline_backup_id],
            )
            .map_err(backup_database)?
            .ok_or_else(backup_integrity)?;
        let baseline_request = BackupRequest {
            backup_id: receipt_row.get("backup_id"),
            run_id: receipt_row.get("run_id"),
            workspace_id: receipt_row.get("workspace_id"),
            period_key: receipt_row.get("period_key"),
            created_at_unix_ms: to_u64(receipt_row.get::<_, i64>("created_at_unix_ms"))?,
        };
        baseline_request.validate()?;
        let receipt_manifest_sha256 = receipt_row.get::<_, String>("manifest_sha256");
        let expected_directory =
            checked_backup_child(&self.backup_root, &baseline_request.backup_id)?;
        if baseline_request.workspace_id != request.workspace_id
            || baseline_request.backup_id != prior.baseline_backup_id
            || receipt_manifest_sha256 != prior.baseline_manifest_sha256
            || validate_sha256(&receipt_manifest_sha256).is_err()
            || receipt_row.get::<_, String>("availability") != "local_verified"
            || receipt_row
                .get::<_, Option<String>>("source_backup_directory")
                .is_some()
            || receipt_row.get::<_, String>("backup_directory")
                != expected_directory.to_str().ok_or_else(backup_integrity)?
            || !path_exists_no_follow(&expected_directory)?
        {
            return Err(backup_integrity());
        }

        // Verify the small on-disk manifest identity before the bounded tail check.
        let manifest_path = expected_directory.join("manifest.json");
        require_plain_file_in_directory(&expected_directory, &manifest_path)?;
        let manifest_bytes = read_bounded_file(&manifest_path, MAX_XINGSHI_BACKUP_MANIFEST_BYTES)?;
        if sha256_bytes(&manifest_bytes) != receipt_manifest_sha256 {
            return Err(backup_integrity());
        }
        let on_disk_manifest: XingshiBackupManifest =
            serde_json::from_slice(&manifest_bytes).map_err(|_| backup_integrity())?;
        if on_disk_manifest.backup_id != baseline_request.backup_id
            || on_disk_manifest.source_run_id != baseline_request.run_id
            || on_disk_manifest.workspace_id != baseline_request.workspace_id
            || on_disk_manifest.period_key != baseline_request.period_key
            || on_disk_manifest.created_at_unix_ms != baseline_request.created_at_unix_ms
            || on_disk_manifest.change_ledger_high_watermark
                != prior.baseline_change_ledger_high_watermark
        {
            return Err(backup_integrity());
        }
        if on_disk_manifest.schema_version != XINGSHI_JSONL_BACKUP_SCHEMA_VERSION
            || on_disk_manifest.postgres_migration_version
                != XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION
            || on_disk_manifest.application_version != self.application_version
            || validate_sha256(&on_disk_manifest.incremental_anchor_tail_sha256).is_err()
        {
            return Err(backup_integrity());
        }
        verify_incremental_anchor_tail(&expected_directory, &on_disk_manifest)?;
        Ok(false)
    }

    fn create_backup_with_fence(
        &self,
        request: BackupRequest,
        fence: Option<&FormalExecutionLeaseFence>,
        fence_now_unix_ms: Option<u64>,
    ) -> Result<XingshiBackupReceipt, XingshiFormalError> {
        request.validate()?;
        let final_path = checked_backup_child(&self.backup_root, &request.backup_id)?;

        let lock_key = backup_advisory_lock_key(&request);
        let mut client = self.client()?;
        client
            .query_one(
                "SELECT pg_advisory_lock(hashtextextended($1::text, 0))",
                &[&lock_key],
            )
            .map_err(backup_database)?;

        let creation = (|| {
            validate_backup_run(&mut client, &request)?;
            let receipt_exists = validate_run_receipt(&mut client, &request, &final_path)?;
            if receipt_exists && !path_exists_no_follow(&final_path)? {
                return Err(backup_integrity());
            }
            self.create_backup_locked(&mut client, &request, &final_path, fence, fence_now_unix_ms)
        })();
        let unlock = client
            .query_one(
                "SELECT pg_advisory_unlock(hashtextextended($1::text, 0)) AS unlocked",
                &[&lock_key],
            )
            .map_err(backup_database)
            .and_then(|row| {
                if row.get::<_, bool>("unlocked") {
                    Ok(())
                } else {
                    Err(XingshiFormalError::new(
                        XingshiFormalErrorKind::BackupUnavailable,
                    ))
                }
            });
        match (creation, unlock) {
            (Err(error), _) => Err(error),
            (Ok(_), Err(error)) => Err(error),
            (Ok(receipt), Ok(())) => Ok(receipt),
        }
    }

    fn create_backup_locked(
        &self,
        client: &mut Client,
        request: &BackupRequest,
        final_path: &Path,
        fence: Option<&FormalExecutionLeaseFence>,
        fence_now_unix_ms: Option<u64>,
    ) -> Result<XingshiBackupReceipt, XingshiFormalError> {
        if path_exists_no_follow(final_path)? {
            let (manifest, manifest_sha256) =
                load_and_verify_backup(final_path, request, &self.application_version)?;
            if postgres_schema_fingerprint_sha256(client)?
                != manifest.postgres_schema_fingerprint_sha256
            {
                return Err(backup_integrity());
            }
            self.record_receipt(
                client,
                request,
                final_path,
                &manifest,
                &manifest_sha256,
                fence,
                fence_now_unix_ms,
            )?;
            return receipt(
                BackupCreateDisposition::Existing,
                request,
                final_path,
                manifest_sha256,
                manifest,
            );
        }

        let staging = create_unique_staging_directory(&self.backup_root, &request.backup_id)?;
        let mut staging_renamed = false;
        let creation = (|| {
            let change_ledger_high_watermark =
                capture_backup_change_ledger_high_watermark(client, &request.workspace_id)?;
            let exported =
                self.export_snapshot(client, request, &staging, change_ledger_high_watermark)?;
            let (incremental_anchor_tail_sha256, _) =
                incremental_anchor_tail_sha256(&staging, &exported.tables)?;
            let manifest = XingshiBackupManifest {
                schema_version: XINGSHI_JSONL_BACKUP_SCHEMA_VERSION,
                postgres_migration_version: XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION,
                postgres_schema_fingerprint_sha256: exported.postgres_schema_fingerprint_sha256,
                table_spec_fingerprint_sha256: current_backup_table_spec_fingerprint_sha256()?,
                backup_id: request.backup_id.clone(),
                source_run_id: request.run_id.clone(),
                workspace_id: request.workspace_id.clone(),
                period_key: request.period_key.clone(),
                period_key_semantics: XingshiBackupPeriodKeySemantics::ScheduleLabel,
                application_version: self.application_version.clone(),
                created_at_unix_ms: request.created_at_unix_ms,
                export_purpose: XingshiBackupExportPurpose::RecoverySnapshot,
                recovery_capability: XingshiBackupRecoveryCapability::EmptyOrReplaceWorkspace,
                nonterminal_policy:
                    XingshiBackupNonterminalPolicy::ExcludeExporterRequireOthersTerminal,
                restore_requires_offline_worker_fence: true,
                restore_receipt_policy: XingshiRestoreReceiptPolicy::TargetLocalAppendOnlyExcluded,
                backup_receipt_path_semantics:
                    XingshiBackupReceiptPathSemantics::ImportedPathsAuditOnlyUnavailable,
                includes_job_queue: false,
                includes_host_artifacts: false,
                includes_restore_receipts: false,
                change_ledger_high_watermark: exported.change_ledger_high_watermark,
                incremental_anchor_tail_sha256,
                tables: exported.tables,
            };
            let mut manifest_bytes = canonical_json_bytes(&manifest)?;
            manifest_bytes.push(b'\n');
            write_synced(&staging.join("manifest.json"), &manifest_bytes)?;
            verify_manifest_files(&staging, &manifest)?;
            sync_directory(&staging)?;
            fs::rename(&staging, final_path).map_err(backup_io)?;
            staging_renamed = true;
            sync_directory(&self.backup_root)?;
            let manifest_sha256 = sha256_bytes(&manifest_bytes);
            self.record_receipt(
                client,
                request,
                final_path,
                &manifest,
                &manifest_sha256,
                fence,
                fence_now_unix_ms,
            )?;
            receipt(
                BackupCreateDisposition::Created,
                request,
                final_path,
                manifest_sha256,
                manifest,
            )
        })();
        if creation.is_err() {
            if !staging_renamed && require_plain_directory(&staging).is_ok() {
                let _ = fs::remove_dir_all(&staging);
            } else if staging_renamed
                && fence.is_some()
                && require_plain_directory(final_path).is_ok()
            {
                let _ = fs::remove_dir_all(final_path);
                let _ = sync_directory(&self.backup_root);
            }
        }
        creation
    }

    fn export_snapshot(
        &self,
        client: &mut Client,
        request: &BackupRequest,
        staging: &Path,
        change_ledger_high_watermark: u64,
    ) -> Result<ExportedSnapshot, XingshiFormalError> {
        let mut transaction = client
            .build_transaction()
            .isolation_level(IsolationLevel::Serializable)
            .read_only(true)
            .start()
            .map_err(backup_database)?;
        reject_nonterminal_runs_other_than_exporter(
            &mut transaction,
            &request.workspace_id,
            &request.run_id,
        )?;
        validate_snapshot_relationships(&mut transaction, &request.workspace_id)?;
        let postgres_schema_fingerprint_sha256 =
            postgres_schema_fingerprint_sha256(&mut transaction)
                .map_err(|error| error.at_diagnostic_stage("backup.export.schema_fingerprint"))?;
        let backup_specs = current_backup_specs()?;
        let mut manifests = Vec::with_capacity(backup_specs.len());
        for spec in backup_specs {
            let mut rows = transaction
                .query_raw(spec.query, std::iter::once(&request.workspace_id))
                .map_err(backup_database)?;
            let file_path = staging.join(spec.file_name);
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&file_path)
                .map_err(backup_io)?;
            let mut digest = Sha256::new();
            let mut byte_count = 0_u64;
            let mut logical_row_count = 0_u64;
            let mut physical_entry_count = 0_u64;
            let mut first_key = None;
            let mut last_key = None;
            while let Some(row) = rows.next().map_err(backup_database)? {
                let key: String = row.get("backup_key");
                validate_backup_logical_key(&key)?;
                let payload: String = row.get("payload");
                let mut value: serde_json::Value =
                    serde_json::from_str(&payload).map_err(|_| {
                        XingshiFormalError::new(XingshiFormalErrorKind::BackupIntegrity)
                    })?;
                if row_is_owned_by_run(&value, &request.run_id) {
                    continue;
                }
                if spec.table_name == "backup_receipts" {
                    make_backup_receipt_portable(&mut value)?;
                }
                let row_bytes = canonical_json_bytes(&value)?;
                if row_bytes.len() as u64 > MAX_XINGSHI_BACKUP_LOGICAL_ROW_BYTES {
                    return Err(backup_integrity());
                }
                let row_sha256 = sha256_bytes(&row_bytes);
                if row_bytes.len() <= MAX_XINGSHI_BACKUP_INLINE_ROW_BYTES {
                    let entry_key = backup_row_entry_key(&key);
                    let entry = BackupJsonlEntryRef::Row {
                        entry_key: &entry_key,
                        logical_key: &key,
                        row_sha256: &row_sha256,
                        row: &value,
                    };
                    write_backup_entry(&mut file, &mut digest, &mut byte_count, &entry)?;
                    physical_entry_count = physical_entry_count
                        .checked_add(1)
                        .ok_or_else(backup_integrity)?;
                } else {
                    let chunk_count = row_bytes.len().div_ceil(XINGSHI_BACKUP_CHUNK_BYTES);
                    let chunk_count = u32::try_from(chunk_count).map_err(|_| backup_integrity())?;
                    for (ordinal, chunk) in row_bytes.chunks(XINGSHI_BACKUP_CHUNK_BYTES).enumerate()
                    {
                        let chunk_ordinal =
                            u32::try_from(ordinal).map_err(|_| backup_integrity())?;
                        let entry_key = backup_chunk_entry_key(&key, chunk_ordinal);
                        let chunk_sha256 = sha256_bytes(chunk);
                        let row_bytes_base64 = BASE64_STANDARD.encode(chunk);
                        let entry = BackupJsonlEntryRef::RowChunk {
                            entry_key: &entry_key,
                            logical_key: &key,
                            chunk_ordinal,
                            chunk_count,
                            row_byte_count: row_bytes.len() as u64,
                            row_sha256: &row_sha256,
                            chunk_sha256: &chunk_sha256,
                            row_bytes_base64: &row_bytes_base64,
                        };
                        write_backup_entry(&mut file, &mut digest, &mut byte_count, &entry)?;
                        physical_entry_count = physical_entry_count
                            .checked_add(1)
                            .ok_or_else(backup_integrity)?;
                    }
                }
                logical_row_count = logical_row_count
                    .checked_add(1)
                    .ok_or_else(backup_integrity)?;
                if first_key.is_none() {
                    first_key = Some(key.clone());
                }
                last_key = Some(key);
            }
            file.flush().map_err(backup_io)?;
            file.sync_all().map_err(backup_io)?;
            manifests.push(XingshiBackupTableManifest {
                table_name: spec.table_name.to_owned(),
                file_name: spec.file_name.to_owned(),
                logical_row_count,
                physical_entry_count,
                byte_count,
                sha256: format!("{:x}", digest.finalize()),
                first_key,
                last_key,
            });
        }
        transaction.commit().map_err(backup_database)?;
        Ok(ExportedSnapshot {
            tables: manifests,
            postgres_schema_fingerprint_sha256,
            change_ledger_high_watermark,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn record_receipt(
        &self,
        client: &mut Client,
        request: &BackupRequest,
        final_path: &Path,
        manifest: &XingshiBackupManifest,
        manifest_sha256: &str,
        fence: Option<&FormalExecutionLeaseFence>,
        fence_now_unix_ms: Option<u64>,
    ) -> Result<(), XingshiFormalError> {
        let directory = final_path.to_str().ok_or_else(backup_integrity)?.to_owned();
        let manifest_json =
            String::from_utf8(canonical_json_bytes(manifest)?).map_err(|_| backup_integrity())?;
        let created = to_i64(request.created_at_unix_ms)?;
        let mut transaction = client.transaction().map_err(backup_database)?;
        if let Some(fence) = fence {
            Self::validate_backup_execution_lease(
                &mut transaction,
                fence,
                fence_now_unix_ms.ok_or_else(|| {
                    XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest)
                })?,
            )?;
        }
        let run = transaction
            .query_opt(
                "SELECT workspace_id, task_kind, period_key
                 FROM yichen_xingshi.formal_runs WHERE run_id = $1 FOR UPDATE",
                &[&request.run_id],
            )
            .map_err(backup_database)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        if run.get::<_, String>("workspace_id") != request.workspace_id
            || run.get::<_, String>("task_kind") != "monthly_backup"
            || run.get::<_, String>("period_key") != request.period_key
        {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        let inserted = transaction
            .execute(
                "INSERT INTO yichen_xingshi.backup_receipts
                 (backup_id, run_id, workspace_id, period_key, manifest_json,
                   manifest_sha256, backup_directory, created_at_unix_ms,
                   availability, source_backup_directory)
                  VALUES ($1, $2, $3, $4, ($5::text)::jsonb, $6, $7, $8,
                          'local_verified', NULL)
                 ON CONFLICT (run_id) DO NOTHING",
                &[
                    &request.backup_id,
                    &request.run_id,
                    &request.workspace_id,
                    &request.period_key,
                    &manifest_json,
                    &manifest_sha256,
                    &directory,
                    &created,
                ],
            )
            .map_err(backup_database)?;
        if inserted == 0 {
            let existing = transaction
                .query_one(
                    "SELECT backup_id, run_id, manifest_sha256, backup_directory,
                            availability, source_backup_directory
                      FROM yichen_xingshi.backup_receipts
                      WHERE run_id = $1",
                    &[&request.run_id],
                )
                .map_err(backup_database)?;
            if existing.get::<_, String>("backup_id") != request.backup_id
                || existing.get::<_, String>("run_id") != request.run_id
                || existing.get::<_, String>("manifest_sha256") != manifest_sha256
                || existing.get::<_, String>("backup_directory") != directory
                || existing.get::<_, String>("availability") != "local_verified"
                || existing
                    .get::<_, Option<String>>("source_backup_directory")
                    .is_some()
            {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
        }
        transaction
            .execute(
                "DELETE FROM yichen_xingshi.backup_change_ledger
                 WHERE workspace_id = $1
                   AND change_seq <= LEAST(
                       $2,
                       COALESCE((
                           SELECT cursor.last_change_seq
                           FROM yichen_xingshi.incremental_backup_cursors AS cursor
                           WHERE cursor.workspace_id = $1
                       ), $2)
                   )",
                &[
                    &request.workspace_id,
                    &to_i64(manifest.change_ledger_high_watermark)?,
                ],
            )
            .map_err(backup_database)?;
        transaction.commit().map_err(backup_database)
    }

    fn validate_backup_execution_lease(
        transaction: &mut Transaction<'_>,
        fence: &FormalExecutionLeaseFence,
        now_unix_ms: u64,
    ) -> Result<(), XingshiFormalError> {
        let observed_now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable))?
            .as_millis();
        let observed_now = u64::try_from(observed_now)
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable))?;
        let now = to_i64(now_unix_ms.max(observed_now))?;
        let row = transaction
            .query_opt(
                "SELECT record_json, lease_expires_at_unix_ms
             FROM yichen_jobs.queue
             WHERE job_id = $1 AND lease_owner = $2
               AND state = 'running'
             FOR SHARE",
                &[&fence.job_id, &fence.worker_id],
            )
            .map_err(backup_database)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::Conflict))?;
        let database_now: i64 = transaction
            .query_one(
                "SELECT floor(extract(epoch from clock_timestamp()) * 1000)::bigint AS now_unix_ms",
                &[],
            )
            .map_err(backup_database)?
            .get("now_unix_ms");
        if row.get::<_, i64>("lease_expires_at_unix_ms") <= now.max(database_now) {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        let job: JobRecord = serde_json::from_value(row.get("record_json"))
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity))?;
        let current_step = job
            .current_step_id
            .as_deref()
            .and_then(|step_id| job.steps.iter().find(|step| step.step_id == step_id));
        if job.job_id != fence.job_id
            || job.state != JobState::Running
            || job.current_step_id.as_deref() != Some(fence.step_id.as_str())
            || current_step.is_none_or(|step| {
                step.step_id != fence.step_id
                    || step.state != JobStepState::Running
                    || step.attempt != fence.attempt
                    || step.operation != "xingshi.formal.backup"
            })
        {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        Ok(())
    }

    /// Restores a recovery snapshot after the Desktop owner has stopped and
    /// joined every Xingshi worker for the target workspace.
    ///
    /// The caller-provided manifest hash is the trust anchor. The database
    /// transaction additionally fences every mutable Xingshi table and the
    /// shared job queue, and refuses any nonterminal run or job. This is not an
    /// online restore API.
    pub fn restore_backup_offline(
        &self,
        request: XingshiOfflineRestoreRequest,
    ) -> Result<XingshiRestoreReceipt, XingshiFormalError> {
        self.restore_backup_offline_inner(request, None)
    }

    /// Runs the same transactional restore while emitting bounded,
    /// non-sensitive checkpoints. The observer is diagnostic only: omitting
    /// it preserves the established restore behavior and error contract.
    pub fn restore_backup_offline_observed(
        &self,
        request: XingshiOfflineRestoreRequest,
        observer: &mut dyn FnMut(XingshiRestoreDiagnosticEvent),
    ) -> Result<XingshiRestoreReceipt, XingshiFormalError> {
        self.restore_backup_offline_inner(request, Some(observer))
    }

    fn restore_backup_offline_inner(
        &self,
        request: XingshiOfflineRestoreRequest,
        mut observer: Option<&mut dyn FnMut(XingshiRestoreDiagnosticEvent)>,
    ) -> Result<XingshiRestoreReceipt, XingshiFormalError> {
        request.validate()?;
        let request_sha256 = request.request_sha256()?;
        let mut client = self.client()?;
        if let Some(receipt) =
            load_existing_restore_receipt(&mut *client, &request, &request_sha256)?
        {
            return Ok(receipt);
        }

        let directory = observed_restore_stage(
            &mut observer,
            "restore.source_path",
            None,
            None,
            None,
            || checked_backup_child(&self.backup_root, &request.backup.backup_id),
        )?;
        let (manifest, manifest_sha256) = observed_restore_stage(
            &mut observer,
            "restore.source_baseline",
            None,
            None,
            None,
            || load_and_verify_backup(&directory, &request.backup, &self.application_version),
        )?;
        observed_restore_stage(
            &mut observer,
            "restore.source_anchor",
            None,
            None,
            None,
            || {
                if manifest_sha256 == request.expected_manifest_sha256 {
                    Ok(())
                } else {
                    Err(backup_integrity())
                }
            },
        )?;
        // Restore the exact append-only chain that names this verified anchor.
        // Unrelated segment directories are ignored; a matching segment that
        // is malformed, forks the chain, or omits a predecessor fails closed.
        let incremental_segments = observed_restore_stage(
            &mut observer,
            "restore.source_incremental_chain",
            None,
            None,
            None,
            || load_incremental_backup_chain(&self.backup_root, &manifest, &manifest_sha256),
        )?;
        let baseline_run_ids = observed_restore_stage(
            &mut observer,
            "restore.source_run_inventory",
            None,
            None,
            None,
            || collect_restorable_run_ids(&directory, &manifest, &request.backup.workspace_id),
        )?;
        let source_governance_root = observed_restore_stage(
            &mut observer,
            "restore.source_governance_root",
            None,
            None,
            None,
            || load_source_governance_root(&directory, &manifest, &request.backup.workspace_id),
        )?;
        let restore_governance = source_governance_root.is_some();
        emit_restore_diagnostic(
            &mut observer,
            "restore.governance_rows",
            if restore_governance {
                XingshiRestoreDiagnosticOutcome::Passed
            } else {
                XingshiRestoreDiagnosticOutcome::Skipped
            },
            None,
            None,
            None,
        );

        let mut transaction = observed_restore_stage(
            &mut observer,
            "restore.transaction_begin",
            None,
            None,
            None,
            || {
                client
                    .build_transaction()
                    .isolation_level(IsolationLevel::Serializable)
                    .start()
                    .map_err(backup_database)
            },
        )?;
        let lock_key = format!("xingshi-offline-restore:{}", request.backup.workspace_id);
        observed_restore_stage(
            &mut observer,
            "restore.advisory_lock",
            None,
            None,
            None,
            || {
                transaction
                    .query_one(
                        "SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))",
                        &[&lock_key],
                    )
                    .map(|_| ())
                    .map_err(backup_database)
            },
        )?;
        observed_restore_stage(
            &mut observer,
            "restore.table_locks",
            None,
            None,
            None,
            || lock_restore_tables(&mut transaction),
        )?;
        if let Some(receipt) =
            load_existing_restore_receipt(&mut transaction, &request, &request_sha256)?
        {
            transaction.commit().map_err(backup_database)?;
            return Ok(receipt);
        }
        observed_restore_stage(
            &mut observer,
            "restore.target_schema_fingerprint",
            None,
            None,
            None,
            || {
                if postgres_schema_fingerprint_for_memory_version_sha256(
                    &mut transaction, manifest.postgres_migration_version,
                )?
                    == manifest.postgres_schema_fingerprint_sha256
                {
                    Ok(())
                } else {
                    Err(backup_integrity())
                }
            },
        )?;
        observed_restore_stage(
            &mut observer,
            "restore.target_governance_root",
            None,
            None,
            None,
            || validate_target_governance_root(&mut transaction, source_governance_root.as_ref()),
        )?;
        observed_restore_stage(
            &mut observer,
            "restore.active_work_check",
            None,
            None,
            None,
            || reject_active_xingshi_work(&mut transaction, &request.backup.workspace_id),
        )?;
        let restore_specs = observed_restore_stage(
            &mut observer,
            "restore.table_inventory",
            None,
            None,
            Some(u32::try_from(manifest.tables.len()).unwrap_or(u32::MAX)),
            || backup_specs_for_version(manifest.postgres_migration_version),
        )?;
        let restore_spec_total = u32::try_from(restore_specs.len()).unwrap_or(u32::MAX);
        for (index, spec) in restore_specs.iter().enumerate() {
            emit_restore_diagnostic(
                &mut observer,
                "restore.table_inventory_item",
                XingshiRestoreDiagnosticOutcome::Passed,
                Some(spec.table_name),
                Some(u32::try_from(index).unwrap_or(u32::MAX)),
                Some(restore_spec_total),
            );
        }
        let application_tables = observed_restore_stage(
            &mut observer,
            "restore.application_order",
            None,
            None,
            Some(restore_spec_total),
            || baseline_restore_application_order(&restore_specs, &manifest.tables),
        )?;

        match request.mode {
            XingshiRestoreMode::RequireEmpty => {
                emit_restore_diagnostic(
                    &mut observer,
                    "restore.replace_workspace_clear",
                    XingshiRestoreDiagnosticOutcome::Skipped,
                    None,
                    None,
                    None,
                );
                observed_restore_stage(
                    &mut observer,
                    "restore.require_empty_check",
                    None,
                    None,
                    None,
                    || {
                        if workspace_has_xingshi_jobs(
                            &mut transaction,
                            &request.backup.workspace_id,
                        )? {
                            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
                        }
                        for spec in current_backup_specs()? {
                            if is_governance_backup_table(spec.table_name) && !restore_governance {
                                continue;
                            }
                            if workspace_has_backup_rows(
                                &mut transaction,
                                spec,
                                &request.backup.workspace_id,
                            )? {
                                return Err(XingshiFormalError::new(
                                    XingshiFormalErrorKind::Conflict,
                                ));
                            }
                        }
                        if workspace_has_restore_row_errors(
                            &mut transaction,
                            &request.backup.workspace_id,
                        )? {
                            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
                        }
                        Ok(())
                    },
                )?;
            }
            XingshiRestoreMode::ReplaceWorkspace => {
                emit_restore_diagnostic(
                    &mut observer,
                    "restore.require_empty_check",
                    XingshiRestoreDiagnosticOutcome::Skipped,
                    None,
                    None,
                    None,
                );
                observed_restore_stage(
                    &mut observer,
                    "restore.replace_workspace_clear",
                    None,
                    None,
                    None,
                    || {
                        delete_terminal_xingshi_jobs(
                            &mut transaction,
                            &request.backup.workspace_id,
                        )?;
                        clear_rebuildable_cognition_fast_map(
                            &mut transaction,
                            &request.backup.workspace_id,
                        )?;
                        clear_rebuildable_person_projections(
                            &mut transaction,
                            &request.backup.workspace_id,
                        )?;
                        for spec in replacement_restore_clear_order(&application_tables)? {
                            if is_governance_backup_table(spec.table_name) && !restore_governance {
                                continue;
                            }
                            delete_workspace_backup_rows(
                                &mut transaction,
                                spec,
                                &request.backup.workspace_id,
                            )?;
                        }
                        delete_workspace_restore_row_errors(
                            &mut transaction,
                            &request.backup.workspace_id,
                        )?;
                        Ok(())
                    },
                )?;
            }
        }

        let mut restored_row_counts = BTreeMap::new();
        let mut baseline_error_counts = BTreeMap::new();
        let restore_table_total = u32::try_from(restore_specs.len()).unwrap_or(u32::MAX);
        for (index, (spec, table_manifest)) in
            application_tables.iter().enumerate()
        {
            let completed_units = u32::try_from(index).unwrap_or(u32::MAX);
            if is_governance_backup_table(spec.table_name) && !restore_governance {
                observed_restore_stage(
                    &mut observer,
                    "restore.governance_baseline_compatibility",
                    Some(spec.table_name),
                    Some(completed_units),
                    Some(restore_table_total),
                    || {
                        if table_manifest.logical_row_count == 0 {
                            Ok(())
                        } else {
                            Err(backup_integrity())
                        }
                    },
                )?;
                emit_restore_diagnostic(
                    &mut observer,
                    "restore.baseline_table",
                    XingshiRestoreDiagnosticOutcome::Skipped,
                    Some(spec.table_name),
                    Some(completed_units),
                    Some(restore_table_total),
                );
                if spec.table_name == "beichen_governance.installation_root_binding" {
                    emit_restore_diagnostic(
                        &mut observer,
                        "restore.installation_root_cardinality",
                        XingshiRestoreDiagnosticOutcome::Skipped,
                        Some(spec.table_name),
                        Some(completed_units),
                        Some(restore_table_total),
                    );
                }
                restored_row_counts.insert(spec.table_name.to_owned(), 0);
                continue;
            }
            let restored = observed_restore_stage(
                &mut observer,
                "restore.baseline_table",
                Some(spec.table_name),
                Some(completed_units),
                Some(restore_table_total),
                || {
                    restore_table(
                        &mut transaction,
                        &directory,
                        spec,
                        table_manifest,
                        RestoreTableContext {
                            workspace_id: &request.backup.workspace_id,
                            restored_run_ids: &baseline_run_ids,
                            source_kind: RestoreSourceKind::Baseline,
                            source_id: &request.backup.backup_id,
                            source_schema_version: manifest.postgres_migration_version,
                            restored_at_unix_ms: request.restored_at_unix_ms,
                        },
                        &mut baseline_error_counts,
                    )
                },
            )?;
            if spec.table_name == "beichen_governance.installation_root_binding" {
                observed_restore_stage(
                    &mut observer,
                    "restore.installation_root_cardinality",
                    Some(spec.table_name),
                    Some(completed_units),
                    Some(restore_table_total),
                    || {
                        if restored == table_manifest.logical_row_count {
                            Ok(())
                        } else {
                            Err(backup_integrity())
                        }
                    },
                )?;
            }
            restored_row_counts.insert(spec.table_name.to_owned(), restored);
        }
        let mut incremental_error_counts = BTreeMap::new();
        let incremental_total = u32::try_from(incremental_segments.len()).unwrap_or(u32::MAX);
        for (index, segment) in incremental_segments.iter().enumerate() {
            observed_restore_stage(
                &mut observer,
                "restore.incremental_segment",
                None,
                Some(u32::try_from(index).unwrap_or(u32::MAX)),
                Some(incremental_total),
                || {
                    apply_incremental_backup_segment(
                        &mut transaction,
                        segment,
                        &request.backup.workspace_id,
                        request.restored_at_unix_ms,
                        restore_governance,
                        manifest.postgres_migration_version,
                        &mut incremental_error_counts,
                    )
                },
            )?;
        }
        observed_restore_stage(
            &mut observer,
            "restore.person_lifecycle",
            None,
            None,
            None,
            || relationship_lifecycle::validate_workspace(&mut transaction, &request.backup.workspace_id),
        )?;
        if baseline_error_counts.is_empty() && incremental_error_counts.is_empty() {
            observed_restore_stage(
                &mut observer,
                "restore.cognition_rebuild",
                None,
                None,
                None,
                || {
                    rebuild_cognition_fast_map_from_authoritative_rows(
                        &mut transaction,
                        &request.backup.workspace_id,
                    )
                },
            )?;
            observed_restore_stage(
                &mut observer,
                "restore.person_rebuild",
                None,
                None,
                None,
                || {
                    rebuild_person_projections_from_authoritative_rows(
                        &mut transaction,
                        &request.backup.workspace_id,
                    )
                },
            )?;
        } else {
            emit_restore_diagnostic(
                &mut observer,
                "restore.cognition_rebuild",
                XingshiRestoreDiagnosticOutcome::Skipped,
                None,
                None,
                None,
            );
            emit_restore_diagnostic(
                &mut observer,
                "restore.person_rebuild",
                XingshiRestoreDiagnosticOutcome::Skipped,
                None,
                None,
                None,
            );
        }
        let restored_row_error_counts = observed_restore_stage(
            &mut observer,
            "restore.row_error_projection",
            None,
            None,
            None,
            || load_restore_row_error_counts(&mut transaction, &request.backup.workspace_id),
        )?;
        emit_restore_diagnostic(
            &mut observer,
            "restore.row_error_inventory",
            XingshiRestoreDiagnosticOutcome::Passed,
            None,
            Some(u32::try_from(restored_row_error_counts.len()).unwrap_or(u32::MAX)),
            None,
        );
        for (table_name, count) in &restored_row_error_counts {
            if let Some(table_name) = XINGSHI_FORMAL_BACKUP_TABLES
                .iter()
                .copied()
                .find(|candidate| *candidate == table_name.as_str())
            {
                emit_restore_diagnostic(
                    &mut observer,
                    "restore.row_error_category",
                    XingshiRestoreDiagnosticOutcome::Passed,
                    Some(table_name),
                    Some(u32::try_from(*count).unwrap_or(u32::MAX)),
                    None,
                );
            }
        }
        if restored_row_error_counts.is_empty() {
            emit_restore_diagnostic(
                &mut observer,
                "restore.row_error_quarantine",
                XingshiRestoreDiagnosticOutcome::Skipped,
                None,
                None,
                None,
            );
            let restored_run_ids = observed_restore_stage(
                &mut observer,
                "restore.post_restore_run_inventory",
                None,
                None,
                None,
                || {
                    collect_terminal_run_ids_from_database(
                        &mut transaction,
                        &request.backup.workspace_id,
                    )
                },
            )?;
            observed_restore_stage(
                &mut observer,
                "restore.post_restore_invariants",
                None,
                None,
                None,
                || {
                    validate_restored_workspace(
                        &mut transaction,
                        &request.backup.workspace_id,
                        &restored_run_ids,
                    )
                },
            )?;
        } else {
            emit_restore_diagnostic(
                &mut observer,
                "restore.post_restore_run_inventory",
                XingshiRestoreDiagnosticOutcome::Skipped,
                None,
                None,
                None,
            );
            emit_restore_diagnostic(
                &mut observer,
                "restore.post_restore_invariants",
                XingshiRestoreDiagnosticOutcome::Skipped,
                None,
                None,
                None,
            );
            // A row-error restore is deliberately not presented as a perfect
            // snapshot.  Quarantine any partial formal run rather than letting
            // recovery restart a stale job, while retaining exact structured
            // error projections for administrator inspection.
            observed_restore_stage(
                &mut observer,
                "restore.row_error_quarantine",
                None,
                None,
                None,
                || {
                    quarantine_nonterminal_restored_runs(
                        &mut transaction,
                        &request.backup.workspace_id,
                        request.restored_at_unix_ms,
                    )
                },
            )?;
        }
        let receipt = XingshiRestoreReceipt {
            disposition: if restored_row_error_counts.is_empty() {
                XingshiRestoreDisposition::Restored
            } else {
                XingshiRestoreDisposition::RestoredWithRowErrors
            },
            restore_id: request.restore_id.clone(),
            backup_id: request.backup.backup_id.clone(),
            source_run_id: request.backup.run_id.clone(),
            workspace_id: request.backup.workspace_id.clone(),
            manifest_sha256,
            restored_row_counts,
            restored_row_error_counts,
            mode: request.mode,
            offline_fence_id: request.offline_fence_id.clone(),
            restored_at_unix_ms: request.restored_at_unix_ms,
        };
        observed_restore_stage(
            &mut observer,
            "restore.receipt_persist",
            None,
            None,
            None,
            || persist_restore_receipt(&mut transaction, &request, &request_sha256, &receipt),
        )?;
        observed_restore_stage(
            &mut observer,
            "restore.transaction_commit",
            None,
            None,
            None,
            || transaction.commit().map_err(backup_database),
        )?;
        Ok(receipt)
    }

    /// Replaces one authoritative logical row from a verified recovery
    /// snapshot.  This is deliberately narrower than offline restore: it has
    /// no caller supplied path, SQL, script, or hash, and it refuses derived
    /// projections. The service derives all integrity anchors and the locked
    /// target preimage itself.
    pub fn restore_backup_row(
        &self,
        request: XingshiRowRestoreRequest,
    ) -> Result<XingshiRowRestoreReceipt, XingshiFormalError> {
        self.restore_backup_row_with_manifest(request,None)
    }

    /// Local proposal confirmation preserves the exact source reviewed before
    /// consent, as well as the target preimage checked inside the transaction.
    pub fn restore_frozen_backup_row(&self, request:XingshiRowRestoreRequest, expected_manifest_sha256:&str)
        -> Result<XingshiRowRestoreReceipt,XingshiFormalError> {
        validate_sha256(expected_manifest_sha256)?;
        self.restore_backup_row_with_manifest(request,Some(expected_manifest_sha256))
    }

    fn restore_backup_row_with_manifest(&self, request:XingshiRowRestoreRequest, expected_manifest_sha256:Option<&str>)
        -> Result<XingshiRowRestoreReceipt,XingshiFormalError> {
        request.validate()?;
        let request_sha256 = request.request_sha256()?;
        let mut client = self.client()?;
        let directory = checked_backup_child(&self.backup_root, &request.backup.backup_id)?;
        let (manifest, manifest_sha256) =
            load_and_verify_backup(&directory, &request.backup, &self.application_version)?;
        if expected_manifest_sha256.is_some_and(|expected|expected!=manifest_sha256) {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        restore_verified_backup_row(
            &mut client,
            &request,
            &request_sha256,
            &directory,
            &manifest,
            &manifest_sha256,
        )
    }

    /// Fixed inline content rows only. No restoration or schema command runs
    /// while freezing the complete, bounded before/after for local review.
    pub fn review_registered_backup_row(&self, request:&XingshiRowRestoreRequest)
        -> Result<serde_json::Value,XingshiFormalError> {
        request.validate()?;
        if !XINGSHI_REFERENCE_ROW_REPAIR_TABLES.contains(&request.table_name.as_str()) {
            return Err(XingshiFormalError::with_diagnostic_code(XingshiFormalErrorKind::InvalidRequest,"xingshi.repair.unsupported_owner_adapter"));
        }
        let directory=checked_backup_child(&self.backup_root,&request.backup.backup_id)?;
        let (manifest,manifest_sha256)=load_and_verify_backup(&directory,&request.backup,&self.application_version)?;
        let table=manifest.tables.iter().find(|table|table.table_name==request.table_name)
            .ok_or_else(||XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        let spec=BACKUP_SPECS.iter().find(|spec|spec.table_name==request.table_name).ok_or_else(backup_integrity)?;
        if table.file_name!=spec.file_name{return Err(backup_integrity());}
        let mut client=self.client()?;
        let mut transaction=client.transaction().map_err(backup_database)?;
        let metadata=load_restore_table_metadata(&mut transaction,&request.table_name)?;
        validate_row_restore_target_key(request,&metadata)?;
        let before=load_current_row_for_restore(&mut transaction,&request.table_name,&metadata,&request.target_key)?;
        if current_row_expectation(before.as_ref())?!=request.expected_current {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        let source=find_verified_backup_row(&directory,table,&metadata,&request.target_key)?
            .ok_or_else(||XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        validate_incremental_restore_row(&request.table_name,&source.row,&request.backup.workspace_id)?;
        transaction.commit().map_err(backup_database)?;
        let review=serde_json::json!({"before":before,"after":source.row,"expected_current":request.expected_current,
            "source":{"manifest_sha256":manifest_sha256,"source_row_key":source.source_row_key,"source_row_sha256":source.source_row_sha256}});
        if canonical_json_bytes(&review)?.len()>131_072 {
            return Err(XingshiFormalError::with_diagnostic_code(XingshiFormalErrorKind::InvalidRequest,"xingshi.repair.row_exceeds_page_budget"));
        }
        Ok(review)
    }

    pub fn row_restore_current(&self, workspace_id:&str, table_name:&str, target_key:&serde_json::Value)
        -> Result<XingshiRowRestoreExpectedCurrent,XingshiFormalError> {
        let value=self.row_restore_current_row(workspace_id,table_name,target_key)?;
        serde_json::from_value(value["expected_current"].clone()).map_err(|_|backup_integrity())
    }

    pub fn row_restore_current_row(&self, workspace_id:&str, table_name:&str, target_key:&serde_json::Value)
        -> Result<serde_json::Value,XingshiFormalError> {
        validate_identifier(workspace_id)?;validate_row_restore_table_name(table_name)?;
        let mut client=self.client()?;
        let mut transaction=client.transaction().map_err(backup_database)?;
        let metadata=load_restore_table_metadata(&mut transaction,table_name)?;
        validate_restore_target_key(target_key,&metadata)?;
        if target_key.get("workspace_id").is_some_and(|value|value.as_str()!=Some(workspace_id)) {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest));
        }
        let row=load_current_row_for_restore(&mut transaction,table_name,&metadata,target_key)?;
        transaction.commit().map_err(backup_database)?;
        let expected=current_row_expectation(row.as_ref())?;
        let value=serde_json::json!({"table_name":table_name,"target_key":target_key,"expected_current":expected,"row":row});
        if canonical_json_bytes(&value)?.len()>65_536{return Err(XingshiFormalError::with_diagnostic_code(XingshiFormalErrorKind::InvalidRequest,"xingshi.repair.row_exceeds_page_budget"));}
        Ok(value)
    }

    pub fn row_restore_status(&self, request:&XingshiRowRestoreRequest) -> Result<Option<XingshiRowRestoreReceipt>,XingshiFormalError> {
        request.validate()?;
        let mut client=self.client()?;
        let Some(record)=client.query_opt(
            "SELECT expected_manifest_sha256 FROM yichen_xingshi.row_restore_receipts WHERE restore_attempt_id=$1",
            &[&request.restore_attempt_id],
        ).map_err(backup_database)? else {return Ok(None);};
        let source_hash:String=record.get(0);
        validate_sha256(&source_hash)?;
        load_existing_row_restore_receipt(&mut *client,request,&request.request_sha256()?,&source_hash,&sha256_bytes(&canonical_json_bytes(&request.target_key)?))
    }

    pub fn reference_row_restore_status(&self, request:&XingshiReferenceRowRestoreRequest)
        -> Result<Option<XingshiReferenceRowRestoreReceipt>,XingshiFormalError> {
        let ledger=request.ledger_request()?;
        let mut client=self.client()?;
        let hash=sha256_bytes(&canonical_json_bytes(request)?);
        load_existing_row_restore_receipt(&mut *client,&ledger,&hash,&request.source.inventory_sha256,
            &sha256_bytes(&canonical_json_bytes(&request.target_key)?))
            .map(|receipt|receipt.map(|receipt|XingshiReferenceRowRestoreReceipt{source_kind:"encrypted_reference".to_owned(),source:request.source.clone(),receipt}))
    }

    /// The native reference owner resolves and verifies the original material.
    /// This shares the existing table policy, transaction, CAS, row validation,
    /// savepoint, error projection, and durable attempt ledger with local backup
    /// restore. It never constructs or executes a package's schema definition.
    pub fn restore_reference_row(&self, request:&XingshiReferenceRowRestoreRequest, source:&VerifiedXingshiReferenceRow)
        -> Result<XingshiReferenceRowRestoreReceipt,XingshiFormalError> {
        let ledger=request.ledger_request()?;
        if source.source!=request.source || source.table_name!=request.table_name || is_governance_backup_table(&request.table_name) {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest));
        }
        let request_hash=sha256_bytes(&canonical_json_bytes(request)?);
        let key_hash=sha256_bytes(&canonical_json_bytes(&request.target_key)?);
        let mut client=self.client()?;
        let mut transaction=client.build_transaction().isolation_level(IsolationLevel::Serializable).start().map_err(backup_database)?;
        lock_row_restore_attempt(&mut transaction,&ledger,&key_hash)?;
        if let Some(receipt)=load_existing_row_restore_receipt(&mut transaction,&ledger,&request_hash,&request.source.inventory_sha256,&key_hash)? {
            transaction.commit().map_err(backup_database)?;
            return Ok(XingshiReferenceRowRestoreReceipt{source_kind:"encrypted_reference".to_owned(),source:request.source.clone(),receipt});
        }
        let metadata=load_restore_table_metadata(&mut transaction,&request.table_name)?;
        validate_row_restore_target_key(&ledger,&metadata)?;
        let current=load_current_row_for_restore(&mut transaction,&request.table_name,&metadata,&request.target_key)?;
        if current_row_expectation(current.as_ref())?!=request.expected_current {return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));}
        if request.table_name == "relationship_records" {
            require_ordinary_relationship_restore(current.as_ref())?;
            require_ordinary_relationship_restore(Some(&source.row))?;
            validate_relationship_restore_identity(&source.row, &request.workspace_id)?;
        }
        if row_restore_table_policy(&request.table_name)==Some(RowRestoreTablePolicy::RebuildRequired) {
            let receipt=row_restore_receipt(&ledger,&request.source.inventory_sha256,&key_hash,&request.expected_current,RowRestoreReceiptDetails{
                disposition:XingshiRowRestoreDisposition::RebuildRequired,manifest_sha256:Some(&request.source.inventory_sha256),source_row_key:None,
                source_row_sha256:None,restored_row_sha256:None,error_code:None});
            persist_row_restore_receipt(&mut transaction,&request_hash,&receipt)?;transaction.commit().map_err(backup_database)?;
            return Ok(XingshiReferenceRowRestoreReceipt{source_kind:"encrypted_reference".to_owned(),source:request.source.clone(),receipt});
        }
        validate_reference_row_schema(&mut transaction,&request.table_name,&metadata,&source.header,&source.row)?;
        let source_key=restore_target_key(&metadata,&source.row,&format!("reference-record-{}",request.source.record_index))?;
        if source_key!=request.target_key{return Err(XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest));}
        validate_incremental_restore_row(&request.table_name,&source.row,&request.workspace_id)?;
        let source_hash=row_restore_row_sha256(&source.row)?;
        let source_key=format!("encrypted-reference:{}:{}:{}",request.source.package_id,request.source.material_id,request.source.record_index);
        transaction.batch_execute("SAVEPOINT xingshi_row_restore").map_err(backup_database)?;
        let applied=(||{
            apply_restore_row(
                &mut transaction, &request.table_name, &metadata, "snapshot", &source.row, false,
                XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION,
            )?;
            let restored=load_current_row_for_restore(&mut transaction,&request.table_name,&metadata,&request.target_key)?.ok_or_else(backup_integrity)?;
            row_restore_row_sha256(&restored)
        })();
        let receipt=match applied {
            Err(error) if error.diagnostic_code()==relationship_lifecycle::PERSON_LIFECYCLE_CONFLICT=>return Err(error),
            Ok(restored_hash)=>{
                transaction.batch_execute("RELEASE SAVEPOINT xingshi_row_restore").map_err(backup_database)?;
                clear_restore_row_error(&mut transaction,&request.workspace_id,&request.table_name,&key_hash)?;
                let receipt=row_restore_receipt(&ledger,&request.source.inventory_sha256,&key_hash,&request.expected_current,RowRestoreReceiptDetails{
                    disposition:XingshiRowRestoreDisposition::Restored,manifest_sha256:Some(&request.source.inventory_sha256),source_row_key:Some(&source_key),
                    source_row_sha256:Some(&source_hash),restored_row_sha256:Some(&restored_hash),error_code:None});
                persist_row_restore_receipt(&mut transaction,&request_hash,&receipt)?;receipt
            },
            Err(error)=>{
                transaction.batch_execute("ROLLBACK TO SAVEPOINT xingshi_row_restore").map_err(backup_database)?;
                let receipt=complete_row_restore_failure(&mut transaction,&ledger,&request_hash,&request.source.inventory_sha256,&key_hash,&request.expected_current,
                    Some(&request.source.inventory_sha256),&source_key,&source.row,Some(&source_hash),restore_row_error_code(&error))?;
                transaction.batch_execute("RELEASE SAVEPOINT xingshi_row_restore").map_err(backup_database)?;receipt
            },
        };
        transaction.commit().map_err(backup_database)?;
        Ok(XingshiReferenceRowRestoreReceipt{source_kind:"encrypted_reference".to_owned(),source:request.source.clone(),receipt})
    }

    pub fn verify_latest_backup(
        &self,
        workspace_id: &str,
        verified_at_unix_ms: u64,
    ) -> Result<XingshiBackupVerificationReceipt, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        if verified_at_unix_ms == 0 {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidRequest,
            ));
        }
        let mut client = self.client()?;
        let row = client
            .query_opt(
                "SELECT backup_id, run_id, workspace_id, period_key,
                        created_at_unix_ms, manifest_sha256, backup_directory
                 FROM yichen_xingshi.backup_receipts
                 WHERE workspace_id = $1 AND availability = 'local_verified'
                 ORDER BY created_at_unix_ms DESC, backup_id DESC
                 LIMIT 1",
                &[&workspace_id],
            )
            .map_err(backup_database)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        let request = BackupRequest {
            backup_id: row.get("backup_id"),
            run_id: row.get("run_id"),
            workspace_id: row.get("workspace_id"),
            period_key: row.get("period_key"),
            created_at_unix_ms: u64::try_from(row.get::<_, i64>("created_at_unix_ms"))
                .map_err(|_| backup_integrity())?,
        };
        request.validate()?;
        let expected_directory = checked_backup_child(&self.backup_root, &request.backup_id)?;
        let recorded_directory: String = row.get("backup_directory");
        if expected_directory.to_str() != Some(recorded_directory.as_str()) {
            return Err(backup_integrity());
        }
        let (manifest, manifest_sha256) =
            load_and_verify_backup(&expected_directory, &request, &self.application_version)?;
        let recorded_sha256: String = row.get("manifest_sha256");
        if manifest_sha256 != recorded_sha256 {
            return Err(backup_integrity());
        }
        let mut transaction = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .map_err(backup_database)?;
        if postgres_schema_fingerprint_sha256(&mut transaction)?
            != manifest.postgres_schema_fingerprint_sha256
        {
            return Err(backup_integrity());
        }
        transaction.commit().map_err(backup_database)?;
        Ok(XingshiBackupVerificationReceipt {
            backup_id: request.backup_id,
            workspace_id: request.workspace_id,
            manifest_sha256,
            verified_at_unix_ms,
        })
    }

    /// Returns the database-recorded trust anchor for the latest local backup
    /// without reading backup files.
    ///
    /// A caller can retain this identity when the subsequent file verification
    /// fails, allowing its repair task to name the damaged artifact precisely.
    pub fn latest_local_backup_anchor(
        &self,
        workspace_id: &str,
    ) -> Result<XingshiBackupAnchor, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        let mut client = self.client()?;
        let row = client
            .query_opt(
                "SELECT backup_id, run_id, workspace_id, period_key,
                        created_at_unix_ms, manifest_sha256
                 FROM yichen_xingshi.backup_receipts
                 WHERE workspace_id = $1 AND availability = 'local_verified'
                 ORDER BY created_at_unix_ms DESC, backup_id DESC
                 LIMIT 1",
                &[&workspace_id],
            )
            .map_err(backup_database)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        let anchor = XingshiBackupAnchor {
            backup_id: row.get("backup_id"),
            run_id: row.get("run_id"),
            workspace_id: row.get("workspace_id"),
            period_key: row.get("period_key"),
            manifest_sha256: row.get("manifest_sha256"),
            created_at_unix_ms: u64::try_from(row.get::<_, i64>("created_at_unix_ms"))
                .map_err(|_| backup_integrity())?,
        };
        validate_backup_id(&anchor.backup_id)?;
        validate_identifier(&anchor.run_id)?;
        validate_identifier(&anchor.workspace_id)?;
        validate_identifier(&anchor.period_key)?;
        validate_sha256(&anchor.manifest_sha256)?;
        if anchor.workspace_id != workspace_id || anchor.created_at_unix_ms == 0 {
            return Err(backup_integrity());
        }
        Ok(anchor)
    }

    /// Resolves a model-selected backup id to the owner-recorded current
    /// request identity. Integrity hashes remain inside the backup owner and
    /// are verified by `restore_backup_row`; callers never provide them.
    pub fn registered_backup_request(
        &self,
        workspace_id: &str,
        backup_id: &str,
    ) -> Result<Option<BackupRequest>, XingshiFormalError> {
        validate_identifier(workspace_id)?;
        validate_backup_id(backup_id)?;
        let expected_directory = checked_backup_child(&self.backup_root, backup_id)?;
        let mut client = self.client()?;
        let Some(row) = client
            .query_opt(
                "SELECT backup_id, run_id, workspace_id, period_key,
                        created_at_unix_ms, backup_directory,
                        availability, source_backup_directory
                 FROM yichen_xingshi.backup_receipts
                 WHERE workspace_id = $1 AND backup_id = $2",
                &[&workspace_id, &backup_id],
            )
            .map_err(backup_database)?
        else {
            return Ok(None);
        };
        let request = BackupRequest {
            backup_id: row.get("backup_id"),
            run_id: row.get("run_id"),
            workspace_id: row.get("workspace_id"),
            period_key: row.get("period_key"),
            created_at_unix_ms: to_u64(row.get::<_, i64>("created_at_unix_ms"))?,
        };
        request.validate()?;
        if request.workspace_id != workspace_id
            || request.backup_id != backup_id
            || row.get::<_, String>("availability") != "local_verified"
            || row
                .get::<_, Option<String>>("source_backup_directory")
                .is_some()
            || row.get::<_, String>("backup_directory")
                != expected_directory.to_str().ok_or_else(backup_integrity)?
        {
            return Err(backup_integrity());
        }
        Ok(Some(request))
    }

    fn client(&self) -> Result<MutexGuard<'_, Client>, XingshiFormalError> {
        self.client
            .lock()
            .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::BackupUnavailable))
    }
}

struct BackupTableSpec {
    table_name: &'static str,
    file_name: &'static str,
    query: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowRestoreTablePolicy {
    Authoritative,
    RebuildRequired,
}

#[derive(Clone, Debug)]
struct RestoreTableMetadata {
    primary_key_columns: Vec<String>,
    columns: Vec<String>,
    mutable_columns: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GovernanceRootBackupIdentity {
    yichen_identity_id: String,
    workspace_id: String,
    person_id: String,
}

const BACKUP_SPECS: &[BackupTableSpec] = &[
    BackupTableSpec {
        table_name: "formal_settings",
        file_name: "formal_settings.jsonl",
        query: "SELECT data.workspace_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_settings
                    WHERE workspace_id = $1 ORDER BY workspace_id
                ) data",
    },
    BackupTableSpec {
        table_name: "formal_runs",
        file_name: "formal_runs.jsonl",
        query: "SELECT jsonb_build_array(
                           lpad(data.generation::text, 20, '0'), data.run_id
                       )::text AS backup_key,
                       row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_runs
                    WHERE workspace_id = $1
                ) data
                ORDER BY jsonb_build_array(
                    lpad(data.generation::text, 20, '0'), data.run_id
                )::text",
    },
    BackupTableSpec {
        table_name: "formal_period_heads",
        file_name: "formal_period_heads.jsonl",
        query: "SELECT jsonb_build_array(data.task_kind, data.period_key)::text AS backup_key,
                       row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_period_heads
                    WHERE workspace_id = $1
                ) data
                ORDER BY jsonb_build_array(data.task_kind, data.period_key)::text",
    },
    BackupTableSpec {
        table_name: "formal_steps",
        file_name: "formal_steps.jsonl",
        query: "SELECT jsonb_build_array(data.run_id, data.step_id)::text AS backup_key,
                       row_to_json(data)::text AS payload
                FROM (
                    SELECT steps.* FROM yichen_xingshi.formal_steps steps
                    JOIN yichen_xingshi.formal_runs runs USING (run_id)
                    WHERE runs.workspace_id = $1
                ) data
                ORDER BY jsonb_build_array(data.run_id, data.step_id)::text",
    },
    BackupTableSpec {
        table_name: "formal_barriers",
        file_name: "formal_barriers.jsonl",
        query: "SELECT jsonb_build_array(data.run_id, data.barrier_id)::text AS backup_key,
                       row_to_json(data)::text AS payload
                FROM (
                    SELECT barriers.* FROM yichen_xingshi.formal_barriers barriers
                    JOIN yichen_xingshi.formal_runs runs USING (run_id)
                    WHERE runs.workspace_id = $1
                ) data
                ORDER BY jsonb_build_array(data.run_id, data.barrier_id)::text",
    },
    BackupTableSpec {
        table_name: "formal_source_bindings",
        file_name: "formal_source_bindings.jsonl",
        query: "SELECT data.binding_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_source_bindings
                    WHERE workspace_id = $1 ORDER BY binding_id
                ) data",
    },
    BackupTableSpec {
        table_name: "commit_receipts",
        file_name: "commit_receipts.jsonl",
        query: "SELECT data.commit_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT receipts.* FROM yichen_xingshi.commit_receipts receipts
                    JOIN yichen_xingshi.formal_runs runs USING (run_id)
                    WHERE runs.workspace_id = $1
                    ORDER BY receipts.commit_id
                ) data",
    },
    BackupTableSpec {
        table_name: "run_receipts",
        file_name: "run_receipts.jsonl",
        query: "SELECT data.receipt_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT receipts.* FROM yichen_xingshi.run_receipts receipts
                    JOIN yichen_xingshi.formal_runs runs USING (run_id)
                    WHERE runs.workspace_id = $1
                    ORDER BY receipts.receipt_id
                ) data",
    },
    BackupTableSpec {
        table_name: "business_mutation_receipts",
        file_name: "business_mutation_receipts.jsonl",
        query: "SELECT data.mutation_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.business_mutation_receipts
                    WHERE workspace_id = $1 ORDER BY mutation_id
                ) data",
    },
    BackupTableSpec {
        table_name: "event_records",
        file_name: "event_records.jsonl",
        query: "SELECT data.record_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.event_records
                    WHERE workspace_id = $1 ORDER BY record_id
                ) data",
    },
    BackupTableSpec {
        table_name: "cognition_records",
        file_name: "cognition_records.jsonl",
        query: "SELECT data.cognition_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.cognition_records
                    WHERE workspace_id = $1 ORDER BY cognition_id
                ) data",
    },
    BackupTableSpec {
        table_name: "cognition_workspace_epochs",
        file_name: "cognition_workspace_epochs.jsonl",
        query: "SELECT data.workspace_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.cognition_workspace_epochs
                    WHERE workspace_id = $1 ORDER BY workspace_id
                ) data",
    },
    BackupTableSpec {
        table_name: "cognition_revision_ledger",
        file_name: "cognition_revision_ledger.jsonl",
        query: "SELECT data.revision_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.cognition_revision_ledger
                    WHERE workspace_id = $1 ORDER BY revision_id
                ) data",
    },
    BackupTableSpec {
        table_name: "relationship_person_identity_registry",
        file_name: "relationship_person_identity_registry.jsonl",
        query: "SELECT data.person_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.relationship_person_identity_registry
                    WHERE workspace_id = $1 ORDER BY person_id
                ) data",
    },
    BackupTableSpec {
        table_name: "relationship_records",
        file_name: "relationship_records.jsonl",
        query: "SELECT data.record_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.relationship_records
                    WHERE workspace_id = $1 ORDER BY record_id
                ) data",
    },
    BackupTableSpec {
        table_name: "weekly_journals",
        file_name: "weekly_journals.jsonl",
        query: "SELECT data.journal_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.weekly_journals
                    WHERE workspace_id = $1 ORDER BY journal_id
                ) data",
    },
    BackupTableSpec {
        table_name: "monthly_journals",
        file_name: "monthly_journals.jsonl",
        query: "SELECT data.journal_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.monthly_journals
                    WHERE workspace_id = $1 ORDER BY journal_id
                ) data",
    },
    BackupTableSpec {
        table_name: "yearly_journals",
        file_name: "yearly_journals.jsonl",
        query: "SELECT data.journal_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.yearly_journals
                    WHERE workspace_id = $1 ORDER BY journal_id
                ) data",
    },
    BackupTableSpec {
        table_name: "backup_receipts",
        file_name: "backup_receipts.jsonl",
        query: "SELECT data.backup_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.backup_receipts
                    WHERE workspace_id = $1 ORDER BY backup_id
                ) data",
    },
    BackupTableSpec {
        table_name: "formal_memory_records",
        file_name: "formal_memory_records.jsonl",
        query: "SELECT jsonb_build_array(
                           lpad(data.experienced_at_unix_ms::text, 20, '0'), data.memory_id
                       )::text AS backup_key,
                       (to_jsonb(data) || jsonb_build_object('payload_storage', 'inline',
                           'payload_manifest_json', NULL))::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_memory_records_logical
                    WHERE workspace_id = $1
                ) data
                ORDER BY jsonb_build_array(
                    lpad(data.experienced_at_unix_ms::text, 20, '0'), data.memory_id
                )::text",
    },
    BackupTableSpec {
        table_name: "formal_memory_identity_registry",
        file_name: "formal_memory_identity_registry.jsonl",
        query: "SELECT data.canonical_memory_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_memory_identity_registry
                    WHERE workspace_id = $1 ORDER BY canonical_memory_id
                ) data",
    },
    BackupTableSpec {
        table_name: "formal_memory_identity_aliases",
        file_name: "formal_memory_identity_aliases.jsonl",
        query: "SELECT data.alias_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_memory_identity_aliases
                    WHERE workspace_id = $1 ORDER BY alias_id
                ) data",
    },
    BackupTableSpec {
        table_name: "formal_memory_local_date_ordinals",
        file_name: "formal_memory_local_date_ordinals.jsonl",
        query: "SELECT data.workspace_local_date AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_memory_local_date_ordinals
                    WHERE workspace_id = $1 ORDER BY workspace_local_date
                ) data",
    },
    BackupTableSpec {
        table_name: "formal_memory_source_receipts",
        file_name: "formal_memory_source_receipts.jsonl",
        query: "SELECT data.canonical_memory_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_memory_source_receipts
                    WHERE workspace_id = $1 ORDER BY canonical_memory_id
                ) data",
    },
    BackupTableSpec {
        table_name: "formal_memory_organizer_inputs",
        file_name: "formal_memory_organizer_inputs.jsonl",
        query: "SELECT jsonb_build_array(data.canonical_memory_id, data.input_revision)::text AS backup_key,
                       (to_jsonb(data) || jsonb_build_object('payload_storage', 'inline',
                           'payload_manifest_json', NULL))::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_memory_organizer_inputs_logical
                    WHERE workspace_id = $1
                ) data
                ORDER BY jsonb_build_array(data.canonical_memory_id, data.input_revision)::text",
    },
    BackupTableSpec {
        table_name: "formal_memory_organizer_commit_heads",
        file_name: "formal_memory_organizer_commit_heads.jsonl",
        query: "SELECT data.workspace_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_memory_organizer_commit_heads
                    WHERE workspace_id = $1 ORDER BY workspace_id
                ) data",
    },
    BackupTableSpec {
        table_name: "formal_memory_revisions",
        file_name: "formal_memory_revisions.jsonl",
        query: "SELECT jsonb_build_array(data.canonical_memory_id, data.revision)::text AS backup_key,
                       row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_memory_revisions
                    WHERE workspace_id = $1
                ) data
                ORDER BY jsonb_build_array(data.canonical_memory_id, data.revision)::text",
    },
    BackupTableSpec {
        table_name: "formal_memory_m01_origins",
        file_name: "formal_memory_m01_origins.jsonl",
        query: "SELECT jsonb_build_array(
                           lpad(data.origin_m01_seq::text, 20, '0'), data.information_id
                       )::text AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_memory_m01_origins
                    WHERE workspace_id = $1
                ) data
                ORDER BY jsonb_build_array(
                    lpad(data.origin_m01_seq::text, 20, '0'), data.information_id
                )::text",
    },
    BackupTableSpec {
        table_name: "formal_memory_m01_watermarks",
        file_name: "formal_memory_m01_watermarks.jsonl",
        query: "SELECT data.workspace_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_memory_m01_watermarks
                    WHERE workspace_id = $1 ORDER BY workspace_id
                ) data",
    },
    BackupTableSpec {
        table_name: "formal_memory_history_heads",
        file_name: "formal_memory_history_heads.jsonl",
        query: "SELECT workspace_id AS backup_key, row_to_json(data)::text AS payload
                FROM yichen_xingshi.formal_memory_history_heads AS data WHERE workspace_id=$1 ORDER BY workspace_id",
    },
    BackupTableSpec {
        table_name: "formal_memory_migration_candidates",
        file_name: "formal_memory_migration_candidates.jsonl",
        query: "SELECT operation_id AS backup_key, row_to_json(data)::text AS payload
                FROM yichen_xingshi.formal_memory_migration_candidates AS data WHERE workspace_id=$1 ORDER BY operation_id",
    },
    BackupTableSpec {
        table_name: "formal_memory_migration_sources",
        file_name: "formal_memory_migration_sources.jsonl",
        query: "SELECT jsonb_build_array(operation_id,source_ordinal)::text AS backup_key, row_to_json(data)::text AS payload
                FROM yichen_xingshi.formal_memory_migration_sources AS data WHERE workspace_id=$1
                ORDER BY jsonb_build_array(operation_id,source_ordinal)::text",
    },
    BackupTableSpec {
        table_name: "temporary_knowledge_records",
        file_name: "temporary_knowledge_records.jsonl",
        query: "SELECT data.knowledge_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.temporary_knowledge_records
                    WHERE workspace_id = $1 ORDER BY knowledge_id
                ) data",
    },
    BackupTableSpec {
        table_name: FORMAL_KNOWLEDGE_TABLE,
        file_name: "formal_knowledge_records.jsonl",
        query: "SELECT data.knowledge_id AS backup_key, row_to_json(data)::text AS payload
                FROM yichen_xingshi.formal_knowledge_records AS data
                WHERE workspace_id = $1 ORDER BY data.knowledge_id",
    },
    BackupTableSpec {
        table_name: "social_organizations",
        file_name: "social_organizations.jsonl",
        query: "SELECT data.organization_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.social_organizations
                    WHERE workspace_id = $1 ORDER BY organization_id
                ) data",
    },
    BackupTableSpec {
        table_name: "social_organization_memberships",
        file_name: "social_organization_memberships.jsonl",
        query: "SELECT jsonb_build_array(data.organization_id, data.person_record_id)::text AS backup_key,
                       row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.social_organization_memberships
                    WHERE workspace_id = $1
                ) data
                ORDER BY jsonb_build_array(data.organization_id, data.person_record_id)::text",
    },
    // Active organizer work is reconstructed from schedule and source state.
    // Only terminal receipts/progress are durable recovery state.
    BackupTableSpec {
        table_name: "organizer_plans",
        file_name: "organizer_plans.jsonl",
        query: "SELECT data.plan_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.organizer_plans
                    WHERE workspace_id = $1
                      AND status IN ('completed', 'completed_noop', 'failed')
                    ORDER BY plan_id
                ) data",
    },
    BackupTableSpec {
        table_name: "organizer_plan_run_bindings",
        file_name: "organizer_plan_run_bindings.jsonl",
        query: "SELECT jsonb_build_array(data.plan_id, data.claim_lease_id)::text AS backup_key,
                       row_to_json(data)::text AS payload
                FROM (
                    SELECT binding.*
                    FROM yichen_xingshi.organizer_plan_run_bindings AS binding
                    JOIN yichen_xingshi.organizer_plans AS plan USING (plan_id)
                    WHERE binding.workspace_id = $1
                      AND plan.status IN ('completed', 'completed_noop', 'failed')
                    ORDER BY binding.plan_id, binding.claim_lease_id
                ) data",
    },
    BackupTableSpec {
        table_name: "organizer_receipts",
        file_name: "organizer_receipts.jsonl",
        query: "SELECT data.receipt_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT receipt.*
                    FROM yichen_xingshi.organizer_receipts AS receipt
                    JOIN yichen_xingshi.organizer_plans AS plan USING (plan_id)
                    WHERE receipt.workspace_id = $1
                      AND plan.status IN ('completed', 'completed_noop', 'failed')
                    ORDER BY receipt.receipt_id
                ) data",
    },
    BackupTableSpec {
        table_name: "organizer_period_progress",
        file_name: "organizer_period_progress.jsonl",
        query: "SELECT jsonb_build_array(data.task_kind, data.period_key)::text AS backup_key,
                       row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.organizer_period_progress
                    WHERE workspace_id = $1
                ) data
                ORDER BY jsonb_build_array(data.task_kind, data.period_key)::text",
    },
    BackupTableSpec {
        table_name: "formal_run_input_manifests",
        file_name: "formal_run_input_manifests.jsonl",
        query: "SELECT data.run_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_run_input_manifests
                    WHERE workspace_id = $1 ORDER BY run_id
                ) data",
    },
    BackupTableSpec {
        table_name: "formal_run_input_manifest_members",
        file_name: "formal_run_input_manifest_members.jsonl",
        query: "SELECT jsonb_build_array(data.run_id, data.organizer_input_seq)::text AS backup_key,
                       row_to_json(data)::text AS payload
                FROM (
                    SELECT member.*
                    FROM yichen_xingshi.formal_run_input_manifest_members AS member
                    JOIN yichen_xingshi.formal_run_input_manifests AS manifest USING (run_id)
                    WHERE manifest.workspace_id = $1
                ) data
                ORDER BY jsonb_build_array(data.run_id, data.organizer_input_seq)::text",
    },
    BackupTableSpec {
        table_name: "formal_run_source_activations",
        file_name: "formal_run_source_activations.jsonl",
        query: "SELECT data.run_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_run_source_activations
                    WHERE workspace_id = $1 ORDER BY run_id
                ) data",
    },
    BackupTableSpec {
        table_name: "formal_run_input_consumptions",
        file_name: "formal_run_input_consumptions.jsonl",
        query: "SELECT jsonb_build_array(data.workspace_id, data.period_kind, data.organizer_input_seq)::text AS backup_key,
                       row_to_json(data)::text AS payload
                FROM (
                    SELECT consumption.*
                    FROM yichen_xingshi.formal_run_input_consumptions AS consumption
                    JOIN yichen_xingshi.formal_run_source_activations AS activation USING (run_id)
                    WHERE activation.workspace_id = $1
                ) data
                ORDER BY jsonb_build_array(
                    data.workspace_id, data.period_kind, data.organizer_input_seq
                )::text",
    },
    // A restore error is itself a durable structured replacement for a failed
    // logical source row.  It is part of the next recovery snapshot rather
    // than an ephemeral audit ledger.
    BackupTableSpec {
        table_name: "restore_row_errors",
        file_name: "restore_row_errors.jsonl",
        query: "SELECT jsonb_build_array(data.table_name, data.target_key_sha256)::text AS backup_key,
                       row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.restore_row_errors
                    WHERE workspace_id = $1
                ) data
                ORDER BY jsonb_build_array(data.table_name, data.target_key_sha256)::text",
    },
    BackupTableSpec {
        table_name: "beichen_governance.governance_state",
        file_name: "beichen_governance_governance_state.jsonl",
        query: "SELECT data.singleton::text AS backup_key,
                       row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM beichen_governance.governance_state
                    WHERE EXISTS (
                        SELECT 1 FROM beichen_governance.installation_root_binding
                        WHERE singleton AND workspace_id = $1
                    )
                ) data ORDER BY data.singleton",
    },
    BackupTableSpec {
        table_name: "beichen_governance.permission_groups",
        file_name: "beichen_governance_permission_groups.jsonl",
        query: "SELECT data.group_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM beichen_governance.permission_groups
                    WHERE EXISTS (
                        SELECT 1 FROM beichen_governance.installation_root_binding
                        WHERE singleton AND workspace_id = $1
                    )
                ) data ORDER BY data.group_id",
    },
    BackupTableSpec {
        table_name: "beichen_governance.installation_root_binding",
        file_name: "beichen_governance_installation_root_binding.jsonl",
        query: "SELECT data.singleton::text AS backup_key,
                       row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM beichen_governance.installation_root_binding
                    WHERE workspace_id = $1
                ) data ORDER BY data.singleton",
    },
    BackupTableSpec {
        table_name: "beichen_governance.external_core_admins",
        file_name: "beichen_governance_external_core_admins.jsonl",
        query: "SELECT data.person_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM beichen_governance.external_core_admins
                    WHERE EXISTS (
                        SELECT 1 FROM beichen_governance.installation_root_binding
                        WHERE singleton AND workspace_id = $1
                    )
                ) data ORDER BY data.person_id",
    },
    BackupTableSpec {
        table_name: "beichen_governance.governance_proposals",
        file_name: "beichen_governance_governance_proposals.jsonl",
        query: "SELECT data.proposal_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM beichen_governance.governance_proposals
                    WHERE EXISTS (
                        SELECT 1 FROM beichen_governance.installation_root_binding
                        WHERE singleton AND workspace_id = $1
                    )
                ) data ORDER BY data.proposal_id",
    },
    BackupTableSpec {
        table_name: "beichen_governance.governance_proposal_voters",
        file_name: "beichen_governance_governance_proposal_voters.jsonl",
        query: "SELECT jsonb_build_array(
                           data.proposal_id, data.principal_kind, data.principal_id
                       )::text AS backup_key,
                       row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM beichen_governance.governance_proposal_voters
                    WHERE EXISTS (
                        SELECT 1 FROM beichen_governance.installation_root_binding
                        WHERE singleton AND workspace_id = $1
                    )
                ) data
                ORDER BY jsonb_build_array(
                    data.proposal_id, data.principal_kind, data.principal_id
                )::text",
    },
    BackupTableSpec {
        table_name: "beichen_governance.governance_votes",
        file_name: "beichen_governance_governance_votes.jsonl",
        query: "SELECT jsonb_build_array(
                           data.proposal_id, data.principal_kind, data.principal_id
                       )::text AS backup_key,
                       row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM beichen_governance.governance_votes
                    WHERE EXISTS (
                        SELECT 1 FROM beichen_governance.installation_root_binding
                        WHERE singleton AND workspace_id = $1
                    )
                ) data
                ORDER BY jsonb_build_array(
                    data.proposal_id, data.principal_kind, data.principal_id
                )::text",
    },
    BackupTableSpec {
        table_name: "beichen_governance.consumed_reauth_receipts",
        file_name: "beichen_governance_consumed_reauth_receipts.jsonl",
        query: "SELECT data.receipt_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM beichen_governance.consumed_reauth_receipts
                    WHERE EXISTS (
                        SELECT 1 FROM beichen_governance.installation_root_binding
                        WHERE singleton AND workspace_id = $1
                    )
                ) data ORDER BY data.receipt_id",
    },
    BackupTableSpec {
        table_name: "beichen_governance.governance_apply_receipts",
        file_name: "beichen_governance_governance_apply_receipts.jsonl",
        query: "SELECT data.proposal_id AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM beichen_governance.governance_apply_receipts
                    WHERE EXISTS (
                        SELECT 1 FROM beichen_governance.installation_root_binding
                        WHERE singleton AND workspace_id = $1
                    )
                ) data ORDER BY data.proposal_id",
    },
];

fn is_known_backup_table(table_name: &str) -> bool {
    BACKUP_SPECS
        .iter()
        .any(|spec| spec.table_name == table_name)
}

fn row_restore_table_policy(table_name: &str) -> Option<RowRestoreTablePolicy> {
    // These are explicitly reconstructed by the existing backup restore path;
    // a row-level patch would make a projection look authoritative.
    if matches!(
        table_name,
        "cognition_fast_map" | "relationship_account_bindings" | "relationship_person_edges"
    ) {
        return Some(RowRestoreTablePolicy::RebuildRequired);
    }
    if !matches!(table_name, "restore_row_errors" | FORMAL_KNOWLEDGE_TABLE)
        && XINGSHI_FORMAL_BACKUP_TABLES.contains(&table_name)
    {
        return Some(RowRestoreTablePolicy::Authoritative);
    }
    None
}

fn validate_row_restore_table_name(table_name: &str) -> Result<(), XingshiFormalError> {
    if row_restore_table_policy(table_name).is_some() {
        Ok(())
    } else {
        Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ))
    }
}

fn backup_relation_parts(table_name: &str) -> Result<(&str, &str), XingshiFormalError> {
    let (schema, relation) = table_name
        .strip_prefix("beichen_governance.")
        .map_or(("yichen_xingshi", table_name), |relation| {
            ("beichen_governance", relation)
        });
    if is_safe_restore_sql_identifier(schema) && is_safe_restore_sql_identifier(relation) {
        Ok((schema, relation))
    } else {
        Err(backup_integrity())
    }
}

fn backup_relation_name(table_name: &str) -> Result<String, XingshiFormalError> {
    let (schema, relation) = backup_relation_parts(table_name)?;
    Ok(format!("{schema}.{relation}"))
}

fn is_governance_backup_table(table_name: &str) -> bool {
    table_name.starts_with("beichen_governance.")
}

fn current_backup_specs() -> Result<Vec<&'static BackupTableSpec>, XingshiFormalError> {
    XINGSHI_FORMAL_BACKUP_TABLES
        .iter()
        .map(|table_name| {
            BACKUP_SPECS
                .iter()
                .find(|spec| spec.table_name == *table_name)
                .ok_or_else(backup_integrity)
        })
        .collect()
}

fn supported_backup_schema(version: u32) -> bool {
    (4..=XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION).contains(&version)
}

fn includes_backup_table(version: u32, table: &str) -> bool {
    version >= KNOWLEDGE_BACKUP_VERSION || table != FORMAL_KNOWLEDGE_TABLE
}

fn is_knowledge_table(table: &str) -> bool {
    matches!(table, "temporary_knowledge_records" | FORMAL_KNOWLEDGE_TABLE)
}

fn backup_specs_for_version(version: u32) -> Result<Vec<&'static BackupTableSpec>, XingshiFormalError> {
    if !supported_backup_schema(version) {
        return Err(backup_integrity());
    }
    Ok(current_backup_specs()?.into_iter()
        .filter(|spec| includes_backup_table(version, spec.table_name)).collect())
}

fn baseline_restore_application_order<'a>(
    specs: &[&'static BackupTableSpec],
    tables: &'a [XingshiBackupTableManifest],
) -> Result<Vec<(&'static BackupTableSpec, &'a XingshiBackupTableManifest)>, XingshiFormalError> {
    if specs.len() != tables.len() {
        return Err(backup_integrity());
    }
    let mut ordered = specs.iter().copied().zip(tables).collect::<Vec<_>>();
    if ordered.iter().any(|(spec, table)| {
        spec.table_name != table.table_name || spec.file_name != table.file_name
    }) {
        return Err(backup_integrity());
    }
    let record_index = ordered.iter().position(|(spec, _)| spec.table_name == "formal_memory_records")
        .ok_or_else(backup_integrity)?;
    let identity_index = ordered.iter().position(|(spec, _)| spec.table_name == "formal_memory_identity_registry")
        .ok_or_else(backup_integrity)?;
    // Validate the original signed inventory first; only target application
    // moves the identity prerequisite ahead of the segmented record trigger.
    if identity_index > record_index {
        let identity = ordered.remove(identity_index);
        ordered.insert(record_index, identity);
    }
    Ok(ordered)
}

fn replacement_restore_clear_order(
    tables: &[(&'static BackupTableSpec, &XingshiBackupTableManifest)],
) -> Result<Vec<&'static BackupTableSpec>, XingshiFormalError> {
    let mut ordered = tables.iter().rev().map(|(spec, _)| *spec).collect::<Vec<_>>();
    let head_index = ordered.iter().position(|spec| spec.table_name == "formal_memory_history_heads")
        .ok_or_else(backup_integrity)?;
    let head = ordered.remove(head_index);
    let record_index = ordered.iter().position(|spec| spec.table_name == "formal_memory_records")
        .ok_or_else(backup_integrity)?;
    // Record DELETE advances this derived fence. Clear it after record/payload
    // cleanup so ReplaceWorkspace does not retain a recreated target-only head.
    ordered.insert(record_index + 1, head);
    Ok(ordered)
}

fn current_backup_table_spec_fingerprint_sha256() -> Result<String, XingshiFormalError> {
    backup_table_spec_fingerprint_for_memory_version_sha256(
        XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION,
    )
}

const V4_INLINE_MEMORY_RECORD_BACKUP_QUERY: &str = "SELECT jsonb_build_array(
                           lpad(data.experienced_at_unix_ms::text, 20, '0'), data.memory_id
                       )::text AS backup_key, row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_memory_records
                    WHERE workspace_id = $1
                ) data
                ORDER BY jsonb_build_array(
                    lpad(data.experienced_at_unix_ms::text, 20, '0'), data.memory_id
                )::text";
const V4_INLINE_MEMORY_INPUT_BACKUP_QUERY: &str = "SELECT jsonb_build_array(data.canonical_memory_id, data.input_revision)::text AS backup_key,
                       row_to_json(data)::text AS payload
                FROM (
                    SELECT * FROM yichen_xingshi.formal_memory_organizer_inputs
                    WHERE workspace_id = $1
                ) data
                ORDER BY jsonb_build_array(data.canonical_memory_id, data.input_revision)::text";

fn backup_table_spec_fingerprint_for_memory_version_sha256(
    version: u32,
) -> Result<String, XingshiFormalError> {
    let descriptors = backup_specs_for_version(version)?
        .into_iter()
        .map(|spec| {
            serde_json::json!({
                "table_name": spec.table_name,
                "file_name": spec.file_name,
                "query": if version == 4 {
                    match spec.table_name {
                        "formal_memory_records" => V4_INLINE_MEMORY_RECORD_BACKUP_QUERY,
                        "formal_memory_organizer_inputs" => V4_INLINE_MEMORY_INPUT_BACKUP_QUERY,
                        _ => spec.query,
                    }
                } else { spec.query },
            })
        })
        .collect::<Vec<_>>();
    Ok(sha256_bytes(&canonical_json_bytes(&descriptors)?))
}

fn postgres_schema_fingerprint_sha256(
    client: &mut impl GenericClient,
) -> Result<String, XingshiFormalError> {
    postgres_schema_fingerprint_for_memory_version_sha256(
        client, XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION,
    )
}

fn postgres_schema_fingerprint_for_memory_version_sha256(
    client: &mut impl GenericClient,
    memory_version: u32,
) -> Result<String, XingshiFormalError> {
    if !supported_backup_schema(memory_version) {
        return Err(backup_integrity());
    }
    let migration_rows = client
        .query(
            "SELECT version, checksum,
                    (SELECT max(version) FROM yichen_runtime.schema_migrations
                     WHERE module_name = 'yichen.xingshi.formal') AS schema_version
             FROM yichen_runtime.schema_migrations
             WHERE module_name = 'yichen.xingshi.formal'
               AND version = $1",
            &[&i32::try_from(memory_version)
                .map_err(|_| backup_integrity())?],
        )
        .map_err(backup_database)?;
    if migration_rows.len() != 1
        || migration_rows[0].get::<_, i32>("version")
            != i32::try_from(memory_version)
                .map_err(|_| backup_integrity())?
        || validate_sha256(&migration_rows[0].get::<_, String>("checksum")).is_err()
    {
        return Err(backup_integrity());
    }
    let schema_version = u32::try_from(migration_rows[0].get::<_, i32>("schema_version"))
        .map_err(|_| backup_integrity())?;
    if !supported_backup_schema(schema_version) || schema_version < memory_version {
        return Err(backup_integrity());
    }
    let migrations = migration_rows
        .into_iter()
        .map(|row| {
            serde_json::json!({
                "version": row.get::<_, i32>("version"),
                "checksum": row.get::<_, String>("checksum"),
            })
        })
        .collect::<Vec<_>>();

    let expected = crate::governance::BEICHEN_GOVERNANCE_DATABASE_MIGRATION_VERSION;
    let governance_rows = client
        .query(
            "SELECT version, checksum
             FROM yichen_runtime.schema_migrations
             WHERE module_name = 'beichen.governance' AND version = $1",
            &[&i32::try_from(expected).map_err(|_| backup_integrity())?],
        )
        .map_err(backup_database)?;
    if governance_rows.len() != 1
        || governance_rows[0].get::<_, i32>("version")
            != i32::try_from(expected).map_err(|_| backup_integrity())?
        || validate_sha256(&governance_rows[0].get::<_, String>("checksum")).is_err()
    {
        return Err(backup_integrity());
    }
    let governance_migrations = governance_rows
        .into_iter()
        .map(|row| {
            serde_json::json!({
                "version": row.get::<_, i32>("version"),
                "checksum": row.get::<_, String>("checksum"),
            })
        })
        .collect::<Vec<_>>();

    let mut schema_tables = XINGSHI_FORMAL_BACKUP_TABLES
        .iter()
        .filter(|table| includes_backup_table(memory_version, table))
        .map(|table| (*table).to_owned())
        .collect::<Vec<_>>();
    schema_tables.push("restore_receipts".to_owned());
    schema_tables.sort();
    let relation_to_logical = schema_tables
        .iter()
        .map(|table| Ok((backup_relation_name(table)?, table.clone())))
        .collect::<Result<BTreeMap<_, _>, XingshiFormalError>>()?;
    let schema_relations = relation_to_logical.keys().cloned().collect::<Vec<_>>();
    let column_rows = client
        .query(
            "SELECT namespace.nspname || '.' || class.relname AS relation_name,
                    attribute.attnum::integer AS ordinal,
                    attribute.attname AS column_name,
                    pg_catalog.format_type(
                        attribute.atttypid, attribute.atttypmod
                    ) AS type_name,
                    attribute.attnotnull AS not_null,
                    COALESCE(
                        pg_catalog.pg_get_expr(defaults.adbin, defaults.adrelid),
                        ''
                    ) AS default_expression,
                    attribute.attidentity::text AS identity_kind
             FROM pg_catalog.pg_class AS class
             JOIN pg_catalog.pg_namespace AS namespace
               ON namespace.oid = class.relnamespace
             JOIN pg_catalog.pg_attribute AS attribute
               ON attribute.attrelid = class.oid
              AND attribute.attnum > 0
              AND NOT attribute.attisdropped
             LEFT JOIN pg_catalog.pg_attrdef AS defaults
               ON defaults.adrelid = class.oid
              AND defaults.adnum = attribute.attnum
             WHERE class.relkind IN ('r', 'p')
               AND namespace.nspname || '.' || class.relname = ANY($1)
             ORDER BY relation_name, attribute.attnum",
            &[&schema_relations],
        )
        .map_err(backup_database)?;
    let discovered = column_rows
        .iter()
        .map(|row| row.get::<_, String>("relation_name"))
        .collect::<BTreeSet<_>>();
    if discovered.len() != schema_relations.len()
        || schema_relations
            .iter()
            .any(|relation| !discovered.contains(relation))
    {
        return Err(backup_integrity());
    }
    let columns = column_rows
        .into_iter()
        .filter(|row| {
            let relation: &str = row.get("relation_name");
            let column: &str = row.get("column_name");
            if memory_version < KNOWLEDGE_BACKUP_VERSION
                && relation == "yichen_xingshi.temporary_knowledge_records"
                && TEMP_KNOWLEDGE_COLUMNS.contains(&column)
            {
                return false;
            }
            if memory_version < KNOWLEDGE_EXTENSIONS_BACKUP_VERSION
                && relation_to_logical.get(relation).is_some_and(|table| is_knowledge_table(table))
                && KNOWLEDGE_EXTENSION_COLUMNS.contains(&column)
            {
                return false;
            }
            memory_version != 4
                || !matches!((relation, column),
                    ("yichen_xingshi.formal_memory_records" | "yichen_xingshi.formal_memory_organizer_inputs",
                     "payload_storage" | "payload_manifest_json" | "payload_write_fields"))
        })
        .map(|row| {
            let relation = row.get::<_, String>("relation_name");
            serde_json::json!({
                "table_name": relation_to_logical.get(&relation),
                "ordinal": row.get::<_, i32>("ordinal"),
                "column_name": row.get::<_, String>("column_name"),
                "type_name": row.get::<_, String>("type_name"),
                "not_null": row.get::<_, bool>("not_null"),
                "default_expression": row.get::<_, String>("default_expression"),
                "identity_kind": row.get::<_, String>("identity_kind"),
            })
        })
        .collect::<Vec<_>>();
    let constraint_rows = client
        .query(
            "SELECT namespace.nspname || '.' || class.relname AS relation_name,
                    constraint_record.conname AS constraint_name,
                    constraint_record.contype::text AS constraint_kind,
                    pg_catalog.pg_get_constraintdef(
                        constraint_record.oid, true
                    ) AS definition
             FROM pg_catalog.pg_constraint AS constraint_record
             JOIN pg_catalog.pg_class AS class
               ON class.oid = constraint_record.conrelid
             JOIN pg_catalog.pg_namespace AS namespace
               ON namespace.oid = class.relnamespace
             WHERE namespace.nspname || '.' || class.relname = ANY($1)
             ORDER BY relation_name, constraint_record.conname",
            &[&schema_relations],
        )
        .map_err(backup_database)?;
    let constraints = constraint_rows
        .into_iter()
        .filter(|row| {
            let relation: &str = row.get("relation_name");
            let constraint: &str = row.get("constraint_name");
            if memory_version < KNOWLEDGE_EXTENSIONS_BACKUP_VERSION
                && relation_to_logical.get(relation).is_some_and(|table| is_knowledge_table(table))
                && KNOWLEDGE_EXTENSION_CONSTRAINTS.contains(&constraint)
            {
                return false;
            }
            memory_version != 4
                || !matches!(constraint,
                    "formal_memory_records_payload_storage_check" | "formal_memory_inputs_payload_storage_check")
        })
        .map(|row| {
            let relation = row.get::<_, String>("relation_name");
            let constraint_name = row.get::<_, String>("constraint_name");
            let constraint_kind = row.get::<_, String>("constraint_kind");
            let definition = backup_source_reference_constraint_definition(
                memory_version,
                schema_version,
                &relation,
                &constraint_name,
                &constraint_kind,
                &row.get::<_, String>("definition"),
            )?;
            Ok(serde_json::json!({
                "table_name": relation_to_logical.get(&relation),
                "constraint_name": constraint_name,
                "constraint_kind": constraint_kind,
                "definition": definition,
            }))
        })
        .collect::<Result<Vec<_>, XingshiFormalError>>()?;
    let index_rows = client
        .query(
            "SELECT namespace.nspname || '.' || class.relname AS relation_name,
                    index_class.relname AS index_name,
                    pg_catalog.pg_get_indexdef(index_record.indexrelid) AS definition
             FROM pg_catalog.pg_index AS index_record
             JOIN pg_catalog.pg_class AS class
               ON class.oid = index_record.indrelid
             JOIN pg_catalog.pg_namespace AS namespace
               ON namespace.oid = class.relnamespace
             JOIN pg_catalog.pg_class AS index_class
               ON index_class.oid = index_record.indexrelid
             WHERE namespace.nspname || '.' || class.relname = ANY($1)
             ORDER BY relation_name, index_class.relname",
            &[&schema_relations],
        )
        .map_err(backup_database)?;
    let mut indexes = Vec::with_capacity(index_rows.len());
    let mut calibration_index_count = 0;
    for row in index_rows {
        let relation = row.get::<_, String>("relation_name");
        let index_name = row.get::<_, String>("index_name");
        let definition = row.get::<_, String>("definition");
        if relation == "yichen_xingshi.formal_memory_records"
            && index_name == CALIBRATION_HISTORY_START_INDEX_NAME
            && schema_version >= 6
        {
            if definition != CALIBRATION_HISTORY_START_INDEX_DEFINITION {
                return Err(backup_integrity());
            }
            calibration_index_count += 1;
            if memory_version < 6 {
                continue;
            }
        }
        indexes.push(serde_json::json!({
            "table_name": relation_to_logical.get(&relation),
            "index_name": index_name,
            "definition": definition,
        }));
    }
    if schema_version >= 6 && calibration_index_count != 1 {
        return Err(backup_integrity());
    }
    let descriptor = serde_json::json!({
        "migration_module": "yichen.xingshi.formal",
        "migration_version": memory_version,
        "migrations": migrations,
        "governance_migration_module": "beichen.governance",
        "governance_migration_version": crate::governance::BEICHEN_GOVERNANCE_DATABASE_MIGRATION_VERSION,
        "governance_migrations": governance_migrations,
        "tables": schema_tables,
        "columns": columns,
        "constraints": constraints,
        "indexes": indexes,
    });
    Ok(sha256_bytes(&canonical_json_bytes(&descriptor)?))
}

const CALIBRATION_SOURCE_REFERENCE_CONSTRAINTS: &[(&str, &str)] = &[
    ("yichen_xingshi.cognition_records", "cognition_records_source_refs_json_check"),
    ("yichen_xingshi.temporary_knowledge_records", "temporary_knowledge_records_source_refs_json_check"),
    ("yichen_xingshi.relationship_records", "relationship_records_source_refs_json_check"),
    ("yichen_xingshi.relationship_person_edges", "relationship_person_edges_source_refs_json_check"),
    ("yichen_xingshi.social_organizations", "social_organizations_source_refs_json_check"),
    ("yichen_xingshi.social_organization_memberships", "social_organization_memberships_source_refs_json_check"),
];
const PRECALIBRATION_SOURCE_REFS_CHECK: &str =
    "CHECK (jsonb_typeof(source_refs_json) = 'array'::text AND jsonb_array_length(source_refs_json) > 0)";
const CALIBRATION_SOURCE_REFS_CHECK: &str =
    "CHECK (jsonb_typeof(source_refs_json) = 'array'::text)";
const CALIBRATION_HISTORY_START_INDEX_NAME: &str = "xingshi_formal_memory_history_start_idx";
const CALIBRATION_HISTORY_START_INDEX_DEFINITION: &str =
    "CREATE INDEX xingshi_formal_memory_history_start_idx ON ONLY yichen_xingshi.formal_memory_records USING btree (workspace_id, history_generation, experienced_at_unix_ms, memory_id)";

fn backup_source_reference_constraint_definition(
    memory_version: u32,
    schema_version: u32,
    relation: &str,
    name: &str,
    kind: &str,
    definition: &str,
) -> Result<String, XingshiFormalError> {
    if !CALIBRATION_SOURCE_REFERENCE_CONSTRAINTS.contains(&(relation, name)) {
        return Ok(definition.to_owned());
    }
    // Only the exact v6 relaxation is reversible for an older snapshot's hash.
    // A v6 ledger with stale or otherwise altered CHECKs remains invalid.
    let expected = if schema_version >= 6 {
        CALIBRATION_SOURCE_REFS_CHECK
    } else {
        PRECALIBRATION_SOURCE_REFS_CHECK
    };
    if kind != "c" || definition != expected {
        return Err(backup_integrity());
    }
    Ok(if memory_version < 6 {
        PRECALIBRATION_SOURCE_REFS_CHECK
    } else {
        definition
    }.to_owned())
}

fn validate_snapshot_relationships(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<(), XingshiFormalError> {
    let invalid = transaction
        .query_one(
            "SELECT EXISTS (
                 SELECT 1
                 FROM yichen_xingshi.relationship_records AS relationship
                 CROSS JOIN LATERAL jsonb_each_text(
                     relationship.channel_identity_index_json
                 )
                     AS account(key, value)
                 LEFT JOIN yichen_xingshi.relationship_account_bindings AS binding
                   ON binding.workspace_id = relationship.workspace_id
                  AND binding.account_key = account.key
                  AND binding.account_value = account.value
                  AND binding.record_id = relationship.record_id
                  AND binding.person_id = relationship.person_id
                 WHERE relationship.workspace_id = $1
                   AND binding.account_key IS NULL
             ) OR EXISTS (
                 SELECT 1
                 FROM yichen_xingshi.relationship_account_bindings AS binding
                 JOIN yichen_xingshi.relationship_records AS relationship
                   ON relationship.workspace_id = binding.workspace_id
                  AND relationship.record_id = binding.record_id
                 WHERE binding.workspace_id = $1
                   AND (
                       binding.person_id <> relationship.person_id
                       OR relationship.channel_identity_index_json ->> binding.account_key
                              IS DISTINCT FROM binding.account_value
                   )
             )",
            &[&workspace_id],
        )
        .map_err(backup_database)?
        .get::<_, bool>(0);
    if invalid {
        return Err(backup_integrity());
    }
    Ok(())
}

fn make_backup_receipt_portable(row: &mut serde_json::Value) -> Result<(), XingshiFormalError> {
    let row = row.as_object_mut().ok_or_else(backup_integrity)?;
    let availability = row
        .get("availability")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(backup_integrity)?;
    let source_directory = match availability {
        "local_verified" => row
            .get("backup_directory")
            .and_then(serde_json::Value::as_str),
        "imported_unavailable" => row
            .get("source_backup_directory")
            .and_then(serde_json::Value::as_str),
        _ => None,
    }
    .filter(|value| !value.is_empty())
    .ok_or_else(backup_integrity)?
    .to_owned();
    row.insert(
        "availability".to_owned(),
        serde_json::Value::String("imported_unavailable".to_owned()),
    );
    row.insert(
        "backup_directory".to_owned(),
        serde_json::Value::String(String::new()),
    );
    row.insert(
        "source_backup_directory".to_owned(),
        serde_json::Value::String(source_directory),
    );
    Ok(())
}

fn row_is_owned_by_run(row: &serde_json::Value, run_id: &str) -> bool {
    ["run_id", "head_run_id", "origin_run_id"]
        .into_iter()
        .any(|field| row.get(field).and_then(serde_json::Value::as_str) == Some(run_id))
}

fn canonical_incremental_change_table_name(table_name: &str) -> &str {
    // PostgreSQL executes a cloned row trigger on the physical child table of
    // the formal-memory range partition. Incremental backup entries always
    // identify the logical recovery relation, never its monthly storage shard.
    if is_formal_memory_partition_table_name(table_name) {
        "formal_memory_records"
    } else {
        table_name
    }
}

fn is_formal_memory_partition_table_name(table_name: &str) -> bool {
    let Some(suffix) = table_name.strip_prefix("formal_memory_records_") else {
        return false;
    };
    let bytes = suffix.as_bytes();
    if bytes.len() != 6 || !bytes.iter().all(u8::is_ascii_digit) {
        return false;
    }
    matches!(
        &suffix[4..],
        "01" | "02" | "03" | "04" | "05" | "06" | "07" | "08" | "09" | "10" | "11" | "12"
    )
}

fn lock_restore_tables(transaction: &mut Transaction<'_>) -> Result<(), XingshiFormalError> {
    let mut tables = vec![
        "yichen_runtime.schema_migrations".to_owned(),
        "yichen_jobs.queue".to_owned(),
        "yichen_xingshi.restore_receipts".to_owned(),
    ];
    for spec in BACKUP_SPECS {
        tables.push(backup_relation_name(spec.table_name)?);
    }
    transaction
        .batch_execute(&format!(
            "LOCK TABLE {} IN ACCESS EXCLUSIVE MODE",
            tables.join(", ")
        ))
        .map_err(backup_database)
}

fn clear_rebuildable_cognition_fast_map(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<(), XingshiFormalError> {
    transaction
        .execute(
            "DELETE FROM yichen_xingshi.cognition_fast_map WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(backup_database)?;
    Ok(())
}

fn rebuild_cognition_fast_map_from_authoritative_rows(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<(), XingshiFormalError> {
    clear_rebuildable_cognition_fast_map(transaction, workspace_id)?;
    let incomplete = transaction
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.cognition_records
             WHERE workspace_id = $1
               AND (short_summary = '' OR domain = '' OR action_hint = '')",
            &[&workspace_id],
        )
        .map_err(backup_database)?
        .get::<_, i64>(0);
    if incomplete != 0 {
        return Err(backup_integrity());
    }
    transaction
        .execute(
            "INSERT INTO yichen_xingshi.cognition_fast_map
             (workspace_id, cognition_id, short_summary, tags_json, domain,
              action_hint, cognition_revision, updated_at_unix_ms)
             SELECT workspace_id, cognition_id, short_summary, tags_json, domain,
                    action_hint, revision, updated_at_unix_ms
             FROM yichen_xingshi.cognition_records
             WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(backup_database)?;
    Ok(())
}

fn clear_rebuildable_person_projections(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<(), XingshiFormalError> {
    transaction
        .execute(
            "DELETE FROM yichen_xingshi.relationship_person_edges WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(backup_database)?;
    transaction
        .execute(
            "DELETE FROM yichen_xingshi.relationship_account_bindings WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(backup_database)?;
    Ok(())
}

fn rebuild_person_projections_from_authoritative_rows(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<(), XingshiFormalError> {
    clear_rebuildable_person_projections(transaction, workspace_id)?;
    transaction
        .execute(
            "INSERT INTO yichen_xingshi.relationship_account_bindings
             (workspace_id, account_key, account_value, record_id, person_id,
              created_at_unix_ms, updated_at_unix_ms)
             SELECT relationship.workspace_id, identity.key, identity.value,
                    relationship.record_id, relationship.person_id,
                    relationship.created_at_unix_ms, relationship.updated_at_unix_ms
             FROM yichen_xingshi.relationship_records AS relationship
             CROSS JOIN LATERAL jsonb_each_text(relationship.channel_identity_index_json)
                 AS identity(key, value)
             WHERE relationship.workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(backup_database)?;
    transaction
        .execute(
            "WITH derived AS (
                 SELECT source.workspace_id, source.record_id AS source_record_id,
                        target.record_id AS target_record_id,
                        edge.value -> 'relation_labels' AS relation_labels_json,
                        edge.value -> 'source_refs' AS source_refs_json,
                        NULL::text AS origin_run_id,
                        NULL::text AS origin_step_id,
                        NULL::integer AS origin_item_index,
                        NULL::text AS mutation_id,
                        source.revision, source.created_at_unix_ms,
                        source.updated_at_unix_ms
                 FROM yichen_xingshi.relationship_records AS source
                 CROSS JOIN LATERAL jsonb_array_elements(source.person_relationships_json)
                     WITH ORDINALITY AS edge(value, ordinal)
                 JOIN yichen_xingshi.relationship_records AS target
                   ON target.workspace_id = source.workspace_id
                  AND target.person_id = edge.value ->> 'target_person_id'
                 WHERE source.workspace_id = $1
             )
             INSERT INTO yichen_xingshi.relationship_person_edges
                 (workspace_id, source_record_id, target_record_id,
                  relation_labels_json, source_refs_json, origin_run_id,
                  origin_step_id, origin_item_index, mutation_id, revision,
                  created_at_unix_ms, updated_at_unix_ms)
             SELECT workspace_id, source_record_id, target_record_id,
                    relation_labels_json, source_refs_json, origin_run_id,
                    origin_step_id, origin_item_index, mutation_id, revision,
                    created_at_unix_ms, updated_at_unix_ms
             FROM derived",
            &[&workspace_id],
        )
        .map_err(backup_database)?;
    Ok(())
}

/// Records the exact post-restore gap instead of fabricating the LLM-authored
/// `short_summary`, `domain`, or `action_hint` fields from cognition core rows.
fn reject_active_xingshi_work(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<(), XingshiFormalError> {
    let active = transaction
        .query_one(
            "SELECT EXISTS (
                 SELECT 1
                 FROM yichen_xingshi.formal_runs
                 WHERE workspace_id = $1
                   AND status IN ('pending', 'running', 'blocked')
             ) OR EXISTS (
                 SELECT 1
                 FROM yichen_xingshi.formal_steps AS step
                 JOIN yichen_xingshi.formal_runs AS run USING (run_id)
                 WHERE run.workspace_id = $1
                   AND step.status IN ('pending', 'running', 'blocked')
             ) OR EXISTS (
                 SELECT 1
                 FROM yichen_jobs.queue
                 WHERE workspace_id = $1
                   AND (
                       record_json ->> 'job_type' LIKE 'xingshi.formal.%'
                       OR record_json ->> 'task_group_id' = 'xingshi_graph'
                   )
                   AND state NOT IN ('cancelled', 'succeeded', 'failed')
             )",
            &[&workspace_id],
        )
        .map_err(backup_database)?
        .get::<_, bool>(0);
    if active {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    Ok(())
}

fn workspace_has_xingshi_jobs(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<bool, XingshiFormalError> {
    transaction
        .query_one(
            "SELECT EXISTS (
                 SELECT 1
                 FROM yichen_jobs.queue
                 WHERE workspace_id = $1
                   AND (
                       record_json ->> 'job_type' LIKE 'xingshi.formal.%'
                       OR record_json ->> 'task_group_id' = 'xingshi_graph'
                   )
             )",
            &[&workspace_id],
        )
        .map(|row| row.get(0))
        .map_err(backup_database)
}

fn delete_terminal_xingshi_jobs(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<(), XingshiFormalError> {
    transaction
        .execute(
            "DELETE FROM yichen_jobs.queue
             WHERE workspace_id = $1
               AND (
                   record_json ->> 'job_type' LIKE 'xingshi.formal.%'
                   OR record_json ->> 'task_group_id' = 'xingshi_graph'
               )
               AND state IN ('cancelled', 'succeeded', 'failed')",
            &[&workspace_id],
        )
        .map_err(backup_database)?;
    Ok(())
}

fn load_existing_restore_receipt(
    client: &mut impl GenericClient,
    request: &XingshiOfflineRestoreRequest,
    request_sha256: &str,
) -> Result<Option<XingshiRestoreReceipt>, XingshiFormalError> {
    let Some(row) = client
        .query_opt(
            "SELECT workspace_id, backup_id, source_run_id, period_key,
                    expected_manifest_sha256, manifest_sha256, offline_fence_id,
                    restore_mode, request_sha256,
                    restored_row_counts_json::text AS restored_row_counts_json,
                    restored_row_error_counts_json::text AS restored_row_error_counts_json,
                    restored_at_unix_ms
             FROM yichen_xingshi.restore_receipts
             WHERE restore_id = $1",
            &[&request.restore_id],
        )
        .map_err(backup_database)?
    else {
        return Ok(None);
    };
    let restored_at_unix_ms =
        u64::try_from(row.get::<_, i64>("restored_at_unix_ms")).map_err(|_| backup_integrity())?;
    if row.get::<_, String>("workspace_id") != request.backup.workspace_id
        || row.get::<_, String>("backup_id") != request.backup.backup_id
        || row.get::<_, String>("source_run_id") != request.backup.run_id
        || row.get::<_, String>("period_key") != request.backup.period_key
        || row.get::<_, String>("expected_manifest_sha256") != request.expected_manifest_sha256
        || row.get::<_, String>("manifest_sha256") != request.expected_manifest_sha256
        || row.get::<_, String>("offline_fence_id") != request.offline_fence_id
        || row.get::<_, String>("restore_mode") != request.mode.as_str()
        || row.get::<_, String>("request_sha256") != request_sha256
        || restored_at_unix_ms != request.restored_at_unix_ms
    {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    let restored_row_counts_json: String = row.get("restored_row_counts_json");
    let restored_row_counts: BTreeMap<String, u64> =
        serde_json::from_str(&restored_row_counts_json).map_err(|_| backup_integrity())?;
    let restored_row_error_counts_json: String = row.get("restored_row_error_counts_json");
    let restored_row_error_counts: BTreeMap<String, u64> =
        serde_json::from_str(&restored_row_error_counts_json).map_err(|_| backup_integrity())?;
    if restored_row_counts.keys().any(|table| !XINGSHI_FORMAL_BACKUP_TABLES.contains(&table.as_str()))
        || XINGSHI_FORMAL_BACKUP_TABLES
            .iter()
            .any(|table_name| *table_name != FORMAL_KNOWLEDGE_TABLE && !restored_row_counts.contains_key(*table_name))
        || restored_row_error_counts
            .keys()
            .any(|table_name| !is_known_backup_table(table_name))
    {
        return Err(backup_integrity());
    }
    Ok(Some(XingshiRestoreReceipt {
        disposition: if restored_row_error_counts.is_empty() {
            XingshiRestoreDisposition::Existing
        } else {
            XingshiRestoreDisposition::RestoredWithRowErrors
        },
        restore_id: request.restore_id.clone(),
        backup_id: request.backup.backup_id.clone(),
        source_run_id: request.backup.run_id.clone(),
        workspace_id: request.backup.workspace_id.clone(),
        manifest_sha256: request.expected_manifest_sha256.clone(),
        restored_row_counts,
        restored_row_error_counts,
        mode: request.mode,
        offline_fence_id: request.offline_fence_id.clone(),
        restored_at_unix_ms,
    }))
}

fn persist_restore_receipt(
    transaction: &mut Transaction<'_>,
    request: &XingshiOfflineRestoreRequest,
    request_sha256: &str,
    receipt: &XingshiRestoreReceipt,
) -> Result<(), XingshiFormalError> {
    let restored_row_counts_json =
        String::from_utf8(canonical_json_bytes(&receipt.restored_row_counts)?)
            .map_err(|_| backup_integrity())?;
    let restored_row_error_counts_json =
        String::from_utf8(canonical_json_bytes(&receipt.restored_row_error_counts)?)
            .map_err(|_| backup_integrity())?;
    let restored_at_unix_ms = to_i64(receipt.restored_at_unix_ms)?;
    let inserted = transaction
        .execute(
            "INSERT INTO yichen_xingshi.restore_receipts
             (restore_id, workspace_id, backup_id, source_run_id, period_key,
              expected_manifest_sha256, manifest_sha256, offline_fence_id,
              restore_mode, request_sha256, restored_row_counts_json,
              restored_row_error_counts_json, restored_at_unix_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
                     ($11::text)::jsonb, ($12::text)::jsonb, $13)",
            &[
                &request.restore_id,
                &request.backup.workspace_id,
                &request.backup.backup_id,
                &request.backup.run_id,
                &request.backup.period_key,
                &request.expected_manifest_sha256,
                &receipt.manifest_sha256,
                &request.offline_fence_id,
                &request.mode.as_str(),
                &request_sha256,
                &restored_row_counts_json,
                &restored_row_error_counts_json,
                &restored_at_unix_ms,
            ],
        )
        .map_err(backup_database)?;
    if inserted != 1 {
        return Err(backup_integrity());
    }
    Ok(())
}

fn restore_verified_backup_row(
    client: &mut Client,
    request: &XingshiRowRestoreRequest,
    request_sha256: &str,
    directory: &Path,
    manifest: &XingshiBackupManifest,
    manifest_sha256: &str,
) -> Result<XingshiRowRestoreReceipt, XingshiFormalError> {
    let target_key_sha256 = sha256_bytes(&canonical_json_bytes(&request.target_key)?);
    let policy = row_restore_table_policy(&request.table_name)
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
    let table_manifest = if policy == RowRestoreTablePolicy::Authoritative {
        Some(
            manifest
                .tables
                .iter()
                .find(|table| table.table_name == request.table_name)
                .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?,
        )
    } else {
        None
    };

    let mut transaction = client
        .build_transaction()
        .isolation_level(IsolationLevel::Serializable)
        .start()
        .map_err(backup_database)?;
    lock_row_restore_attempt(&mut transaction, request, &target_key_sha256)?;
    if let Some(receipt) = load_existing_row_restore_receipt(
        &mut transaction,
        request,
        request_sha256,
        manifest_sha256,
        &target_key_sha256,
    )? {
        transaction.commit().map_err(backup_database)?;
        return Ok(receipt);
    }

    let metadata = load_restore_table_metadata(&mut transaction, &request.table_name)?;
    validate_row_restore_target_key(request, &metadata)?;
    let current = load_current_row_for_restore(
        &mut transaction,
        &request.table_name,
        &metadata,
        &request.target_key,
    )?;
    let expected_current = current_row_expectation(current.as_ref())?;
    if expected_current != request.expected_current { return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict)); }
    if request.table_name == "relationship_records" {
        require_ordinary_relationship_restore(current.as_ref())?;
    }
    if policy == RowRestoreTablePolicy::RebuildRequired {
        let receipt = row_restore_receipt(
            request,
            manifest_sha256,
            &target_key_sha256,
            &expected_current,
            RowRestoreReceiptDetails {
                disposition: XingshiRowRestoreDisposition::RebuildRequired,
                manifest_sha256: Some(manifest_sha256),
                source_row_key: None,
                source_row_sha256: None,
                restored_row_sha256: None,
                error_code: None,
            },
        );
        persist_row_restore_receipt(&mut transaction, request_sha256, &receipt)?;
        transaction.commit().map_err(backup_database)?;
        return Ok(receipt);
    }

    let table_manifest = table_manifest.ok_or_else(backup_integrity)?;
    let spec = BACKUP_SPECS
        .iter()
        .find(|spec| spec.table_name == request.table_name)
        .ok_or_else(backup_integrity)?;
    if table_manifest.file_name != spec.file_name {
        return Err(backup_integrity());
    }

    if is_governance_backup_table(&request.table_name) {
        let source_governance_root =
            match load_source_governance_root(directory, manifest, &request.backup.workspace_id) {
                Ok(Some(root)) => root,
                Ok(None) => {
                    let marker = row_restore_failure_marker(request);
                    let receipt = complete_row_restore_failure(
                        &mut transaction,
                        request,
                        request_sha256,
                        manifest_sha256,
                        &target_key_sha256,
                        &expected_current,
                        Some(manifest_sha256),
                        &row_restore_failure_source_key(&target_key_sha256),
                        &marker,
                        None,
                        "xingshi.restore.row_invalid",
                    )?;
                    transaction.commit().map_err(backup_database)?;
                    return Ok(receipt);
                }
                Err(error) => {
                    let marker = row_restore_failure_marker(request);
                    let receipt = complete_row_restore_failure(
                        &mut transaction,
                        request,
                        request_sha256,
                        manifest_sha256,
                        &target_key_sha256,
                        &expected_current,
                        Some(manifest_sha256),
                        &row_restore_failure_source_key(&target_key_sha256),
                        &marker,
                        None,
                        restore_row_error_code(&error),
                    )?;
                    transaction.commit().map_err(backup_database)?;
                    return Ok(receipt);
                }
            };
        validate_target_governance_root(&mut transaction, Some(&source_governance_root))?;
    }

    let source =
        match find_verified_backup_row(directory, table_manifest, &metadata, &request.target_key) {
            Ok(Some(row)) => row,
            Ok(None) => {
                let marker = row_restore_failure_marker(request);
                let receipt = complete_row_restore_failure(
                    &mut transaction,
                    request,
                    request_sha256,
                    manifest_sha256,
                    &target_key_sha256,
                    &expected_current,
                    Some(manifest_sha256),
                    &row_restore_failure_source_key(&target_key_sha256),
                    &marker,
                    None,
                    "xingshi.restore.row_source_not_found",
                )?;
                transaction.commit().map_err(backup_database)?;
                return Ok(receipt);
            }
            Err(error) => {
                let marker = row_restore_failure_marker(request);
                let receipt = complete_row_restore_failure(
                    &mut transaction,
                    request,
                    request_sha256,
                    manifest_sha256,
                    &target_key_sha256,
                    &expected_current,
                    Some(manifest_sha256),
                    &row_restore_failure_source_key(&target_key_sha256),
                    &marker,
                    None,
                    restore_row_error_code(&error),
                )?;
                transaction.commit().map_err(backup_database)?;
                return Ok(receipt);
            }
        };
    // A precise repair checks the typed row envelope and lets PostgreSQL
    // constraints decide structural validity. It deliberately does not add a
    // semantic-suspicion filter over an otherwise valid backup row.
    if request.table_name == "relationship_records" {
        require_ordinary_relationship_restore(Some(&source.row))?;
        validate_relationship_restore_identity(&source.row, &request.backup.workspace_id)?;
    }
    if let Err(error) = validate_incremental_restore_row(
        &request.table_name,
        &source.row,
        &request.backup.workspace_id,
    ) {
        let receipt = complete_row_restore_failure(
            &mut transaction,
            request,
            request_sha256,
            manifest_sha256,
            &target_key_sha256,
            &expected_current,
            Some(manifest_sha256),
            &source.source_row_key,
            &source.row,
            Some(&source.source_row_sha256),
            restore_row_error_code(&error),
        )?;
        transaction.commit().map_err(backup_database)?;
        return Ok(receipt);
    }

    transaction
        .batch_execute("SAVEPOINT xingshi_row_restore")
        .map_err(backup_database)?;
    let applied = (|| {
        apply_restore_row(
            &mut transaction,
            &request.table_name,
            &metadata,
            "snapshot",
            &source.row,
            false,
            manifest.postgres_migration_version,
        )?;
        let restored = load_current_row_for_restore(
            &mut transaction,
            &request.table_name,
            &metadata,
            &request.target_key,
        )?
        .ok_or_else(backup_integrity)?;
        row_restore_row_sha256(&restored)
    })();
    match applied {
        Err(error) if error.diagnostic_code() == relationship_lifecycle::PERSON_LIFECYCLE_CONFLICT => return Err(error),
        Ok(restored_row_sha256) => {
            transaction
                .batch_execute("RELEASE SAVEPOINT xingshi_row_restore")
                .map_err(backup_database)?;
            clear_restore_row_error(
                &mut transaction,
                &request.backup.workspace_id,
                &request.table_name,
                &target_key_sha256,
            )?;
            let receipt = row_restore_receipt(
                request,
                manifest_sha256,
                &target_key_sha256,
                &expected_current,
                RowRestoreReceiptDetails {
                    disposition: XingshiRowRestoreDisposition::Restored,
                    manifest_sha256: Some(manifest_sha256),
                    source_row_key: Some(&source.source_row_key),
                    source_row_sha256: Some(&source.source_row_sha256),
                    restored_row_sha256: Some(&restored_row_sha256),
                    error_code: None,
                },
            );
            persist_row_restore_receipt(&mut transaction, request_sha256, &receipt)?;
            transaction.commit().map_err(backup_database)?;
            Ok(receipt)
        }
        Err(error) => {
            transaction
                .batch_execute("ROLLBACK TO SAVEPOINT xingshi_row_restore")
                .map_err(backup_database)?;
            let receipt = complete_row_restore_failure(
                &mut transaction,
                request,
                request_sha256,
                manifest_sha256,
                &target_key_sha256,
                &expected_current,
                Some(manifest_sha256),
                &source.source_row_key,
                &source.row,
                Some(&source.source_row_sha256),
                restore_row_error_code(&error),
            )?;
            transaction
                .batch_execute("RELEASE SAVEPOINT xingshi_row_restore")
                .map_err(backup_database)?;
            transaction.commit().map_err(backup_database)?;
            Ok(receipt)
        }
    }
}

fn lock_row_restore_attempt(
    transaction: &mut Transaction<'_>,
    request: &XingshiRowRestoreRequest,
    target_key_sha256: &str,
) -> Result<(), XingshiFormalError> {
    let attempt_lock = format!("xingshi-row-restore-attempt:{}", request.restore_attempt_id);
    let target_lock = format!(
        "xingshi-row-restore-target:{}:{}:{}",
        request.backup.workspace_id, request.table_name, target_key_sha256
    );
    for lock_key in [attempt_lock, target_lock] {
        transaction
            .query_one(
                "SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))",
                &[&lock_key],
            )
            .map_err(backup_database)?;
    }
    Ok(())
}

fn validate_row_restore_target_key(
    request: &XingshiRowRestoreRequest,
    metadata: &RestoreTableMetadata,
) -> Result<(), XingshiFormalError> {
    validate_restore_target_key(&request.target_key,metadata)?;
    if request.table_name == "relationship_records"
        && let Some(record_id) = request.target_key.get("record_id").and_then(serde_json::Value::as_str)
    {
        crate::self_identity::require_ordinary_person(record_id)?;
    }
    Ok(())
}

fn validate_restore_target_key(target_key:&serde_json::Value,metadata:&RestoreTableMetadata)->Result<(),XingshiFormalError>{
    let target = target_key
        .as_object()
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest))?;
    if target.len() != metadata.primary_key_columns.len()
        || metadata
            .primary_key_columns
            .iter()
            .any(|column| target.get(column).is_none_or(serde_json::Value::is_null))
        || target
            .keys()
            .any(|column| !metadata.primary_key_columns.contains(column))
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

fn current_row_expectation(row:Option<&serde_json::Value>)->Result<XingshiRowRestoreExpectedCurrent,XingshiFormalError>{
    row.map(|row|row_restore_row_sha256(row).map(|row_sha256|XingshiRowRestoreExpectedCurrent::RowSha256{row_sha256}))
        .unwrap_or(Ok(XingshiRowRestoreExpectedCurrent::Absent))
}

fn validate_reference_row_schema(client:&mut impl GenericClient,table_name:&str,metadata:&RestoreTableMetadata,header:&serde_json::Value,row:&serde_json::Value)
    ->Result<(),XingshiFormalError>{
    let fields=row.as_object().ok_or_else(backup_integrity)?;
    if fields.len()!=metadata.columns.len() || metadata.columns.iter().any(|column|!fields.contains_key(column)) {
        return Err(XingshiFormalError::with_diagnostic_code(XingshiFormalErrorKind::InvalidRequest,"xingshi.repair.unsupported_field"));
    }
    let relation=backup_relation_name(table_name)?;
    let columns=client.query("SELECT attname,pg_catalog.format_type(atttypid,atttypmod) AS data_type FROM pg_catalog.pg_attribute
        WHERE attrelid=to_regclass($1) AND attnum>0 AND NOT attisdropped ORDER BY attnum",&[&relation]).map_err(backup_database)?;
    let original=header["source"]["schema"]["columns"].as_array().ok_or_else(backup_integrity)?;
    if original.len()!=columns.len() || columns.iter().any(|column|{
        let name:String=column.get("attname");let data_type:String=column.get("data_type");
        !original.iter().any(|item|item["name"]==name && item["type"]==data_type)
    }){return Err(XingshiFormalError::with_diagnostic_code(XingshiFormalErrorKind::InvalidRequest,"xingshi.repair.unsupported_schema"));}
    Ok(())
}

fn find_verified_backup_row(
    directory: &Path,
    table: &XingshiBackupTableManifest,
    metadata: &RestoreTableMetadata,
    target_key: &serde_json::Value,
) -> Result<Option<VerifiedBackupRow>, XingshiFormalError> {
    let mut found = None;
    stream_verified_table(directory, table, |envelope| {
        let candidate_key = restore_target_key(metadata, &envelope.row, &envelope.key)?;
        if candidate_key == *target_key {
            if found.is_some() {
                return Err(backup_integrity());
            }
            found = Some(VerifiedBackupRow {
                source_row_key: envelope.key.clone(),
                source_row_sha256: row_restore_row_sha256(&envelope.row)?,
                row: envelope.row.clone(),
            });
        }
        Ok(())
    })?;
    Ok(found)
}

fn load_current_row_for_restore(
    transaction: &mut Transaction<'_>,
    table_name: &str,
    metadata: &RestoreTableMetadata,
    target_key: &serde_json::Value,
) -> Result<Option<serde_json::Value>, XingshiFormalError> {
    let target_key_json =
        String::from_utf8(canonical_json_bytes(target_key)?).map_err(|_| backup_integrity())?;
    let predicates = metadata
        .primary_key_columns
        .iter()
        .map(|column| format!("target.{column} IS NOT DISTINCT FROM source.{column}"))
        .collect::<Vec<_>>()
        .join(" AND ");
    let qualified = backup_relation_name(table_name)?;
    let row = transaction
        .query_opt(
            &format!(
                "SELECT row_to_json(target)::text AS row_json
                 FROM {qualified} AS target
                 CROSS JOIN json_populate_record(
                     NULL::{qualified}, ($1::text)::json
                 ) AS source
                 WHERE {predicates}
                 FOR UPDATE OF target"
            ),
            &[&target_key_json],
        )
        .map_err(backup_database)?;
    row.map(|row| {
        let row_json: String = row.get("row_json");
        let value: serde_json::Value =
            serde_json::from_str(&row_json).map_err(|_| backup_integrity())?;
        if !value.is_object() {
            return Err(backup_integrity());
        }
        Ok(value)
    })
    .transpose()
}

fn row_restore_row_sha256(row: &serde_json::Value) -> Result<String, XingshiFormalError> {
    Ok(sha256_bytes(&canonical_json_bytes(row)?))
}

fn row_restore_failure_source_key(target_key_sha256: &str) -> String {
    format!("row_restore_unavailable:{target_key_sha256}")
}

fn row_restore_failure_marker(request: &XingshiRowRestoreRequest) -> serde_json::Value {
    serde_json::json!({
        "restore_attempt_id": request.restore_attempt_id.clone(),
        "backup_id": request.backup.backup_id.clone(),
        "target_key": request.target_key.clone(),
    })
}

struct RowRestoreReceiptDetails<'a> {
    disposition: XingshiRowRestoreDisposition,
    manifest_sha256: Option<&'a str>,
    source_row_key: Option<&'a str>,
    source_row_sha256: Option<&'a str>,
    restored_row_sha256: Option<&'a str>,
    error_code: Option<&'a str>,
}

fn row_restore_receipt(
    request: &XingshiRowRestoreRequest,
    expected_manifest_sha256: &str,
    target_key_sha256: &str,
    expected_current: &XingshiRowRestoreExpectedCurrent,
    details: RowRestoreReceiptDetails<'_>,
) -> XingshiRowRestoreReceipt {
    let RowRestoreReceiptDetails {
        disposition,
        manifest_sha256,
        source_row_key,
        source_row_sha256,
        restored_row_sha256,
        error_code,
    } = details;
    XingshiRowRestoreReceipt {
        disposition,
        restore_attempt_id: request.restore_attempt_id.clone(),
        backup_id: request.backup.backup_id.clone(),
        source_run_id: request.backup.run_id.clone(),
        workspace_id: request.backup.workspace_id.clone(),
        period_key: request.backup.period_key.clone(),
        backup_created_at_unix_ms: request.backup.created_at_unix_ms,
        expected_manifest_sha256: expected_manifest_sha256.to_owned(),
        manifest_sha256: manifest_sha256.map(str::to_owned),
        table_name: request.table_name.clone(),
        target_key: request.target_key.clone(),
        target_key_sha256: target_key_sha256.to_owned(),
        source_row_key: source_row_key.map(str::to_owned),
        source_row_sha256: source_row_sha256.map(str::to_owned),
        expected_current: expected_current.clone(),
        restored_row_sha256: restored_row_sha256.map(str::to_owned),
        error_code: error_code.map(str::to_owned),
        restored_at_unix_ms: request.restored_at_unix_ms,
    }
}

#[allow(clippy::too_many_arguments)]
fn complete_row_restore_failure(
    transaction: &mut Transaction<'_>,
    request: &XingshiRowRestoreRequest,
    request_sha256: &str,
    expected_manifest_sha256: &str,
    target_key_sha256: &str,
    expected_current: &XingshiRowRestoreExpectedCurrent,
    manifest_sha256: Option<&str>,
    source_row_key: &str,
    source_row: &serde_json::Value,
    source_row_sha256: Option<&str>,
    error_code: &str,
) -> Result<XingshiRowRestoreReceipt, XingshiFormalError> {
    record_restore_row_error(
        transaction,
        &request.backup.workspace_id,
        &request.table_name,
        target_key_sha256,
        &request.target_key,
        source_row_key,
        RestoreSourceKind::Baseline,
        &request.backup.backup_id,
        "snapshot",
        error_code,
        source_row,
        request.restored_at_unix_ms,
    )?;
    let receipt = row_restore_receipt(
        request,
        expected_manifest_sha256,
        target_key_sha256,
        expected_current,
        RowRestoreReceiptDetails {
            disposition: XingshiRowRestoreDisposition::RowError,
            manifest_sha256,
            source_row_key: Some(source_row_key),
            source_row_sha256,
            restored_row_sha256: None,
            error_code: Some(error_code),
        },
    );
    persist_row_restore_receipt(transaction, request_sha256, &receipt)?;
    Ok(receipt)
}

fn load_existing_row_restore_receipt(
    client: &mut impl GenericClient,
    request: &XingshiRowRestoreRequest,
    request_sha256: &str,
    expected_manifest_sha256: &str,
    target_key_sha256: &str,
) -> Result<Option<XingshiRowRestoreReceipt>, XingshiFormalError> {
    let Some(row) = client
        .query_opt(
            "SELECT workspace_id, backup_id, source_run_id, period_key,
                    backup_created_at_unix_ms,
                    expected_manifest_sha256, manifest_sha256, table_name,
                    target_key_sha256, target_key_json::text AS target_key_json,
                    source_row_key, source_row_sha256,
                    expected_current_state, expected_current_row_sha256,
                    result_disposition, restored_row_sha256, error_code,
                    request_sha256, restored_at_unix_ms
             FROM yichen_xingshi.row_restore_receipts
             WHERE restore_attempt_id = $1",
            &[&request.restore_attempt_id],
        )
        .map_err(backup_database)?
    else {
        return Ok(None);
    };
    let target_key_json: String = row.get("target_key_json");
    let target_key: serde_json::Value =
        serde_json::from_str(&target_key_json).map_err(|_| backup_integrity())?;
    let stored_target_key_sha256: String = row.get("target_key_sha256");
    let stored_expected_current = row_restore_expected_current_from_record(
        row.get("expected_current_state"),
        row.get("expected_current_row_sha256"),
    )?;
    let manifest_sha256: Option<String> = row.get("manifest_sha256");
    let source_row_key: Option<String> = row.get("source_row_key");
    let source_row_sha256: Option<String> = row.get("source_row_sha256");
    let restored_row_sha256: Option<String> = row.get("restored_row_sha256");
    let error_code: Option<String> = row.get("error_code");
    let restored_at_unix_ms = to_u64(row.get::<_, i64>("restored_at_unix_ms"))?;
    if row.get::<_, String>("workspace_id") != request.backup.workspace_id
        || row.get::<_, String>("backup_id") != request.backup.backup_id
        || row.get::<_, String>("source_run_id") != request.backup.run_id
        || row.get::<_, String>("period_key") != request.backup.period_key
        || to_u64(row.get::<_, i64>("backup_created_at_unix_ms"))?
            != request.backup.created_at_unix_ms
        || row.get::<_, String>("expected_manifest_sha256") != expected_manifest_sha256
        || row.get::<_, String>("table_name") != request.table_name
        || stored_target_key_sha256 != target_key_sha256
        || target_key != request.target_key
        || row.get::<_, String>("request_sha256") != request_sha256
        || restored_at_unix_ms != request.restored_at_unix_ms
    {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    if !target_key.is_object()
        || sha256_bytes(&canonical_json_bytes(&target_key)?) != stored_target_key_sha256
        || row_restore_table_policy(&request.table_name).is_none()
    {
        return Err(backup_integrity());
    }
    for value in [
        manifest_sha256.as_deref(),
        source_row_sha256.as_deref(),
        restored_row_sha256.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        validate_sha256(value).map_err(|_| backup_integrity())?;
    }
    if source_row_key
        .as_deref()
        .is_some_and(|value| validate_backup_logical_key(value).is_err())
        || error_code
            .as_deref()
            .is_some_and(|value| value.is_empty() || value.len() > 160)
    {
        return Err(backup_integrity());
    }

    let stored_disposition: String = row.get("result_disposition");
    let disposition = match stored_disposition.as_str() {
        "restored"
            if manifest_sha256.as_deref() == Some(expected_manifest_sha256)
                && source_row_key.is_some()
                && source_row_sha256.is_some()
                && restored_row_sha256.is_some()
                && error_code.is_none() =>
        {
            XingshiRowRestoreDisposition::Existing
        }
        "row_error"
            if source_row_key.is_some()
                && restored_row_sha256.is_none()
                && error_code.is_some() =>
        {
            XingshiRowRestoreDisposition::RowError
        }
        "rebuild_required"
            if manifest_sha256.as_deref() == Some(expected_manifest_sha256)
                && source_row_key.is_none()
                && source_row_sha256.is_none()
                && restored_row_sha256.is_none()
                && error_code.is_none() =>
        {
            XingshiRowRestoreDisposition::RebuildRequired
        }
        _ => return Err(backup_integrity()),
    };
    Ok(Some(XingshiRowRestoreReceipt {
        disposition,
        restore_attempt_id: request.restore_attempt_id.clone(),
        backup_id: request.backup.backup_id.clone(),
        source_run_id: request.backup.run_id.clone(),
        workspace_id: request.backup.workspace_id.clone(),
        period_key: request.backup.period_key.clone(),
        backup_created_at_unix_ms: request.backup.created_at_unix_ms,
        expected_manifest_sha256: expected_manifest_sha256.to_owned(),
        manifest_sha256,
        table_name: request.table_name.clone(),
        target_key,
        target_key_sha256: target_key_sha256.to_owned(),
        source_row_key,
        source_row_sha256,
        expected_current: stored_expected_current,
        restored_row_sha256,
        error_code,
        restored_at_unix_ms,
    }))
}

fn row_restore_expected_current_from_record(
    state: String,
    row_sha256: Option<String>,
) -> Result<XingshiRowRestoreExpectedCurrent, XingshiFormalError> {
    match (state.as_str(), row_sha256) {
        ("absent", None) => Ok(XingshiRowRestoreExpectedCurrent::Absent),
        ("row_sha256", Some(row_sha256)) => {
            validate_sha256(&row_sha256).map_err(|_| backup_integrity())?;
            Ok(XingshiRowRestoreExpectedCurrent::RowSha256 { row_sha256 })
        }
        _ => Err(backup_integrity()),
    }
}

fn persisted_row_restore_disposition(
    receipt: &XingshiRowRestoreReceipt,
) -> Result<&'static str, XingshiFormalError> {
    match receipt.disposition {
        XingshiRowRestoreDisposition::Restored
            if receipt.manifest_sha256.is_some()
                && receipt.source_row_key.is_some()
                && receipt.source_row_sha256.is_some()
                && receipt.restored_row_sha256.is_some()
                && receipt.error_code.is_none() =>
        {
            Ok("restored")
        }
        XingshiRowRestoreDisposition::RowError
            if receipt.source_row_key.is_some()
                && receipt.restored_row_sha256.is_none()
                && receipt.error_code.is_some() =>
        {
            Ok("row_error")
        }
        XingshiRowRestoreDisposition::RebuildRequired
            if receipt.manifest_sha256.is_some()
                && receipt.source_row_key.is_none()
                && receipt.source_row_sha256.is_none()
                && receipt.restored_row_sha256.is_none()
                && receipt.error_code.is_none() =>
        {
            Ok("rebuild_required")
        }
        _ => Err(backup_integrity()),
    }
}

fn persist_row_restore_receipt(
    transaction: &mut Transaction<'_>,
    request_sha256: &str,
    receipt: &XingshiRowRestoreReceipt,
) -> Result<(), XingshiFormalError> {
    let result_disposition = persisted_row_restore_disposition(receipt)?;
    let target_key_json = String::from_utf8(canonical_json_bytes(&receipt.target_key)?)
        .map_err(|_| backup_integrity())?;
    let (expected_current_state, expected_current_row_sha256) =
        receipt.expected_current.state_and_hash();
    let expected_current_row_sha256 = expected_current_row_sha256.map(str::to_owned);
    let backup_created_at_unix_ms = to_i64(receipt.backup_created_at_unix_ms)?;
    let restored_at_unix_ms = to_i64(receipt.restored_at_unix_ms)?;
    let inserted = transaction
        .execute(
            "INSERT INTO yichen_xingshi.row_restore_receipts
                (restore_attempt_id, workspace_id, backup_id, source_run_id,
                 period_key, backup_created_at_unix_ms, expected_manifest_sha256, manifest_sha256,
                 table_name, target_key_sha256, target_key_json,
                 source_row_key, source_row_sha256,
                 expected_current_state, expected_current_row_sha256,
                 result_disposition, restored_row_sha256, error_code,
                 request_sha256, restored_at_unix_ms)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, ($11::text)::jsonb,
                     $12, $13, $14, $15, $16, $17, $18, $19, $20)",
            &[
                &receipt.restore_attempt_id,
                &receipt.workspace_id,
                &receipt.backup_id,
                &receipt.source_run_id,
                &receipt.period_key,
                &backup_created_at_unix_ms,
                &receipt.expected_manifest_sha256,
                &receipt.manifest_sha256,
                &receipt.table_name,
                &receipt.target_key_sha256,
                &target_key_json,
                &receipt.source_row_key,
                &receipt.source_row_sha256,
                &expected_current_state,
                &expected_current_row_sha256,
                &result_disposition,
                &receipt.restored_row_sha256,
                &receipt.error_code,
                &request_sha256,
                &restored_at_unix_ms,
            ],
        )
        .map_err(backup_database)?;
    if inserted != 1 {
        return Err(backup_integrity());
    }
    Ok(())
}

fn workspace_has_restore_row_errors(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<bool, XingshiFormalError> {
    transaction
        .query_one(
            "SELECT EXISTS (
                 SELECT 1 FROM yichen_xingshi.restore_row_errors
                 WHERE workspace_id = $1
             )",
            &[&workspace_id],
        )
        .map(|row| row.get(0))
        .map_err(backup_database)
}

fn delete_workspace_restore_row_errors(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<(), XingshiFormalError> {
    transaction
        .execute(
            "DELETE FROM yichen_xingshi.restore_row_errors WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(backup_database)?;
    Ok(())
}

fn load_restore_row_error_counts(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<BTreeMap<String, u64>, XingshiFormalError> {
    let rows = transaction
        .query(
            "SELECT table_name, count(*) AS row_count
             FROM yichen_xingshi.restore_row_errors
             WHERE workspace_id = $1
             GROUP BY table_name
             ORDER BY table_name",
            &[&workspace_id],
        )
        .map_err(backup_database)?;
    let mut counts = BTreeMap::new();
    for row in rows {
        let table_name: String = row.get("table_name");
        if !is_known_backup_table(&table_name) {
            return Err(backup_integrity());
        }
        if counts
            .insert(table_name, to_u64(row.get::<_, i64>("row_count"))?)
            .is_some()
        {
            return Err(backup_integrity());
        }
    }
    Ok(counts)
}

fn collect_terminal_run_ids_from_database(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
) -> Result<BTreeSet<String>, XingshiFormalError> {
    let rows = transaction
        .query(
            "SELECT run_id, status
             FROM yichen_xingshi.formal_runs
             WHERE workspace_id = $1
             ORDER BY run_id",
            &[&workspace_id],
        )
        .map_err(backup_database)?;
    let mut run_ids = BTreeSet::new();
    for row in rows {
        let run_id: String = row.get("run_id");
        let status: String = row.get("status");
        if !matches!(
            status.as_str(),
            "completed" | "completed_noop" | "failed" | "cancelled"
        ) || !run_ids.insert(run_id)
        {
            return Err(backup_integrity());
        }
    }
    Ok(run_ids)
}

fn quarantine_nonterminal_restored_runs(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    restored_at_unix_ms: u64,
) -> Result<(), XingshiFormalError> {
    transaction
        .execute(
            "UPDATE yichen_xingshi.formal_runs
             SET status = 'failed',
                 error_code = 'xingshi.restore.row_error',
                 revision = revision + 1,
                 updated_at_unix_ms = GREATEST(updated_at_unix_ms + 1, $2)
             WHERE workspace_id = $1
               AND status IN ('pending', 'running', 'blocked')",
            &[&workspace_id, &to_i64(restored_at_unix_ms)?],
        )
        .map_err(backup_database)?;
    Ok(())
}

fn workspace_has_backup_rows(
    transaction: &mut Transaction<'_>,
    spec: &BackupTableSpec,
    workspace_id: &str,
) -> Result<bool, XingshiFormalError> {
    transaction
        .query_one(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM ({}) AS scoped_backup_rows LIMIT 1)",
                spec.query
            ),
            &[&workspace_id],
        )
        .map(|row| row.get(0))
        .map_err(backup_database)
}

fn delete_workspace_backup_rows(
    transaction: &mut Transaction<'_>,
    spec: &BackupTableSpec,
    workspace_id: &str,
) -> Result<(), XingshiFormalError> {
    if matches!(
        spec.table_name,
        "relationship_person_identity_registry" | "beichen_governance.installation_root_binding"
    ) {
        return Ok(());
    }
    if spec.table_name == "relationship_records" {
        let reserved = crate::BEICHEN_SELF_PERSON_ID;
        let self_rows = transaction.query(
            "SELECT to_jsonb(relationship), EXISTS(
                SELECT 1 FROM yichen_xingshi.relationship_person_identity_registry AS identity
                WHERE identity.workspace_id=$1 AND identity.person_id=$2
                  AND identity.identity_kind='current' AND identity.lifecycle_status='active')
             FROM yichen_xingshi.relationship_records relationship
             WHERE workspace_id=$1 AND (record_id=$2 OR person_id=$2)",
            &[&workspace_id, &reserved],
        ).map_err(backup_database)?;
        if self_rows.is_empty() && transaction.query_one(
            "SELECT EXISTS(SELECT 1 FROM yichen_xingshi.relationship_person_identity_registry
             WHERE workspace_id=$1 AND person_id=$2)",
            &[&workspace_id, &reserved],
        ).map_err(backup_database)?.get::<_, bool>(0) {
            return Err(self_identity_restore_conflict());
        }
        for entry in self_rows {
            if !entry.get::<_, bool>(1) {
                return Err(self_identity_restore_conflict());
            }
            let row: serde_json::Value = entry.get(0);
            let person_id = row.get("person_id").and_then(serde_json::Value::as_str).ok_or_else(backup_integrity)?;
            crate::self_identity::validate_current_row(workspace_id, person_id, &row)
                .map_err(|_| self_identity_restore_conflict())?;
        }
        // An older snapshot cannot contain a row for the already-issued
        // self PID. Preserve its authoritative row along with the immutable
        // registry entry; derived bindings are rebuilt from the restored set.
        transaction.execute(
            "DELETE FROM yichen_xingshi.relationship_records
             WHERE workspace_id=$1 AND record_id<>$2",
            &[&workspace_id, &reserved],
        ).map_err(backup_database)?;
        return Ok(());
    }
    let query = workspace_delete_query(spec)?;
    #[cfg(test)]
    backup_audit_tests::set_current_restore_test_row(spec.table_name, workspace_id);
    transaction
        .execute(&query, &[&workspace_id])
        .map_err(backup_database)?;
    Ok(())
}

fn workspace_delete_query(spec: &BackupTableSpec) -> Result<String, XingshiFormalError> {
    let relation = backup_relation_name(spec.table_name)?;
    Ok(match spec.table_name {
        "formal_steps" | "formal_barriers" | "commit_receipts" | "run_receipts" => format!(
            "DELETE FROM yichen_xingshi.{}
             WHERE run_id IN (
                 SELECT run_id FROM yichen_xingshi.formal_runs WHERE workspace_id = $1
             )",
            spec.table_name
        ),
        "formal_run_input_manifest_members" => {
            "DELETE FROM yichen_xingshi.formal_run_input_manifest_members
             WHERE run_id IN (
                 SELECT run_id FROM yichen_xingshi.formal_run_input_manifests
                 WHERE workspace_id = $1
             )"
            .to_owned()
        }
        table_name if is_governance_backup_table(table_name) => format!(
            "DELETE FROM {relation}
             WHERE EXISTS (
                SELECT 1 FROM beichen_governance.installation_root_binding
                WHERE singleton AND workspace_id = $1
             )"
        ),
        _ => format!("DELETE FROM {relation} WHERE workspace_id = $1"),
    })
}

fn load_source_governance_root(
    directory: &Path,
    manifest: &XingshiBackupManifest,
    workspace_id: &str,
) -> Result<Option<GovernanceRootBackupIdentity>, XingshiFormalError> {
    if manifest.schema_version != XINGSHI_JSONL_BACKUP_SCHEMA_VERSION {
        return Ok(None);
    }
    let table = manifest
        .tables
        .iter()
        .find(|table| table.table_name == "beichen_governance.installation_root_binding")
        .ok_or_else(backup_integrity)?;
    let mut root = None;
    let row_count = stream_verified_table(directory, table, |envelope| {
        if root.is_some() {
            return Err(backup_integrity());
        }
        let row = envelope.row.as_object().ok_or_else(backup_integrity)?;
        if row.get("singleton").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err(backup_integrity());
        }
        let candidate = GovernanceRootBackupIdentity {
            yichen_identity_id: row
                .get("yichen_identity_id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(backup_integrity)?
                .to_owned(),
            workspace_id: row
                .get("workspace_id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(backup_integrity)?
                .to_owned(),
            person_id: row
                .get("person_id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(backup_integrity)?
                .to_owned(),
        };
        if candidate.workspace_id != workspace_id {
            return Err(backup_integrity());
        }
        root = Some(candidate);
        Ok(())
    })?;
    if row_count != table.logical_row_count || row_count > 1 {
        return Err(backup_integrity());
    }
    if root.is_none()
        && manifest.tables.iter().any(|table| {
            is_governance_backup_table(&table.table_name) && table.logical_row_count != 0
        })
    {
        return Err(backup_integrity());
    }
    Ok(root)
}

fn validate_target_governance_root(
    transaction: &mut Transaction<'_>,
    source: Option<&GovernanceRootBackupIdentity>,
) -> Result<(), XingshiFormalError> {
    let Some(source) = source else {
        return Ok(());
    };
    let target = transaction
        .query_opt(
            "SELECT yichen_identity_id, workspace_id, person_id
             FROM beichen_governance.installation_root_binding
             WHERE singleton FOR SHARE",
            &[],
        )
        .map_err(backup_database)?;
    if target.is_some_and(|target| {
        target.get::<_, String>("yichen_identity_id") != source.yichen_identity_id
            || target.get::<_, String>("workspace_id") != source.workspace_id
            || target.get::<_, String>("person_id") != source.person_id
    }) {
        Err(backup_integrity())
    } else {
        Ok(())
    }
}

fn collect_restorable_run_ids(
    directory: &Path,
    manifest: &XingshiBackupManifest,
    workspace_id: &str,
) -> Result<BTreeSet<String>, XingshiFormalError> {
    let table = manifest
        .tables
        .iter()
        .find(|table| table.table_name == "formal_runs")
        .ok_or_else(backup_integrity)?;
    let mut run_ids = BTreeSet::new();
    stream_verified_table(directory, table, |envelope| {
        let row = envelope.row.as_object().ok_or_else(backup_integrity)?;
        if row.get("workspace_id").and_then(serde_json::Value::as_str) != Some(workspace_id) {
            return Err(backup_integrity());
        }
        let run_id = row
            .get("run_id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(backup_integrity)?;
        let status = row
            .get("status")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(backup_integrity)?;
        if !matches!(
            status,
            "completed" | "completed_noop" | "failed" | "cancelled"
        ) || run_id == manifest.source_run_id
            || !run_ids.insert(run_id.to_owned())
        {
            return Err(backup_integrity());
        }
        Ok(())
    })?;
    Ok(run_ids)
}

struct RestoreTableContext<'a> {
    workspace_id: &'a str,
    restored_run_ids: &'a BTreeSet<String>,
    source_kind: RestoreSourceKind,
    source_id: &'a str,
    source_schema_version: u32,
    restored_at_unix_ms: u64,
}

fn restore_table(
    transaction: &mut Transaction<'_>,
    directory: &Path,
    spec: &BackupTableSpec,
    table_manifest: &XingshiBackupTableManifest,
    context: RestoreTableContext<'_>,
    row_error_counts: &mut BTreeMap<String, u64>,
) -> Result<u64, XingshiFormalError> {
    let RestoreTableContext {
        workspace_id,
        restored_run_ids,
        source_kind,
        source_id,
        source_schema_version,
        restored_at_unix_ms,
    } = context;
    if table_manifest.table_name != spec.table_name || table_manifest.file_name != spec.file_name {
        return Err(backup_integrity());
    }
    let metadata = load_restore_table_metadata(transaction, spec.table_name)?;
    let mut restored = 0_u64;
    stream_verified_table(directory, table_manifest, |envelope| {
        let written = restore_one_row_with_error_projection(
            transaction,
            spec.table_name,
            &metadata,
            &envelope.key,
            &envelope.row,
            workspace_id,
            restored_run_ids,
            source_kind,
            source_id,
            source_schema_version,
            "snapshot",
            restored_at_unix_ms,
            true,
        )?;
        if written {
            restored = restored.checked_add(1).ok_or_else(backup_integrity)?;
        } else {
            increment_restore_row_error_count(row_error_counts, spec.table_name)?;
        }
        Ok(())
    })?;
    Ok(restored)
}

fn apply_incremental_backup_segment(
    transaction: &mut Transaction<'_>,
    segment: &LoadedIncrementalBackupSegment,
    workspace_id: &str,
    restored_at_unix_ms: u64,
    restore_governance: bool,
    source_schema_version: u32,
    row_error_counts: &mut BTreeMap<String, u64>,
) -> Result<(), XingshiFormalError> {
    let backup_specs = backup_specs_for_version(source_schema_version)?;
    let metadata_by_table = backup_specs
        .iter()
        .map(|spec| {
            Ok((
                spec.table_name,
                load_restore_table_metadata(transaction, spec.table_name)?,
            ))
        })
        .collect::<Result<BTreeMap<_, _>, XingshiFormalError>>()?;
    let no_baseline_run_constraints = BTreeSet::new();
    stream_verified_incremental_changes(&segment.directory, &segment.manifest, |change| {
        if is_governance_backup_table(&change.table_name) && !restore_governance {
            return Err(backup_integrity());
        }
        let spec = backup_specs
            .iter()
            .find(|spec| spec.table_name == change.table_name)
            .ok_or_else(backup_integrity)?;
        let metadata = metadata_by_table
            .get(spec.table_name)
            .ok_or_else(backup_integrity)?;
        let written = restore_one_row_with_error_projection(
            transaction,
            spec.table_name,
            metadata,
            &change.row_key,
            &change.row,
            workspace_id,
            &no_baseline_run_constraints,
            RestoreSourceKind::Incremental,
            &segment.manifest.segment_id,
            source_schema_version,
            &change.operation,
            restored_at_unix_ms,
            false,
        )?;
        if !written {
            increment_restore_row_error_count(row_error_counts, spec.table_name)?;
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
fn restore_one_row_with_error_projection(
    transaction: &mut Transaction<'_>,
    table_name: &str,
    metadata: &RestoreTableMetadata,
    source_row_key: &str,
    row: &serde_json::Value,
    workspace_id: &str,
    restored_run_ids: &BTreeSet<String>,
    source_kind: RestoreSourceKind,
    source_id: &str,
    source_schema_version: u32,
    operation: &str,
    restored_at_unix_ms: u64,
    strict_baseline_validation: bool,
) -> Result<bool, XingshiFormalError> {
    validate_backup_logical_key(source_row_key)?;
    validate_restore_error_operation(operation)?;
    if !row.is_object() {
        return Err(backup_integrity());
    }
    if table_name == "relationship_records" {
        validate_relationship_restore_identity(row, workspace_id)?;
        if operation == "delete"
            && row.get("person_id").and_then(serde_json::Value::as_str)
                .is_some_and(crate::self_identity::is_self_person)
        {
            return Err(self_identity_restore_conflict());
        }
    }
    let target_key = restore_target_key(metadata, row, source_row_key)?;
    let target_key_sha256 = sha256_bytes(&canonical_json_bytes(&target_key)?);
    #[cfg(test)]
    backup_audit_tests::set_current_restore_test_row(table_name, source_row_key);
    transaction
        .batch_execute("SAVEPOINT xingshi_restore_row")
        .map_err(backup_database)?;
    let restored = (|| {
        if strict_baseline_validation {
            validate_restore_row(table_name, row, workspace_id, restored_run_ids)?;
        } else {
            validate_incremental_restore_row(table_name, row, workspace_id)?;
        }
        apply_restore_row(transaction, table_name, metadata, operation, row, true, source_schema_version)
    })();
    match restored {
        Err(error) if matches!(error.diagnostic_code(),
            relationship_lifecycle::PERSON_LIFECYCLE_CONFLICT | "xingshi.restore.self_identity_conflict") => Err(error),
        Ok(()) => {
            transaction
                .batch_execute("RELEASE SAVEPOINT xingshi_restore_row")
                .map_err(backup_database)?;
            clear_restore_row_error(transaction, workspace_id, table_name, &target_key_sha256)?;
            Ok(true)
        }
        Err(error) => {
            transaction
                .batch_execute("ROLLBACK TO SAVEPOINT xingshi_restore_row")
                .map_err(backup_database)?;
            record_restore_row_error(
                transaction,
                workspace_id,
                table_name,
                &target_key_sha256,
                &target_key,
                source_row_key,
                source_kind,
                source_id,
                operation,
                restore_row_error_code(&error),
                row,
                restored_at_unix_ms,
            )?;
            transaction
                .batch_execute("RELEASE SAVEPOINT xingshi_restore_row")
                .map_err(backup_database)?;
            Ok(false)
        }
    }
}

fn load_restore_table_metadata(
    transaction: &mut Transaction<'_>,
    table_name: &str,
) -> Result<RestoreTableMetadata, XingshiFormalError> {
    if !is_known_backup_table(table_name) {
        return Err(backup_integrity());
    }
    let qualified = backup_relation_name(table_name)?;
    let primary_key_columns = transaction
        .query(
            "SELECT attribute.attname AS column_name
             FROM pg_catalog.pg_index AS index_record
             JOIN LATERAL unnest(index_record.indkey) WITH ORDINALITY
                 AS key_column(attnum, ordinal) ON true
             JOIN pg_catalog.pg_attribute AS attribute
               ON attribute.attrelid = index_record.indrelid
              AND attribute.attnum = key_column.attnum
             WHERE index_record.indrelid = $1::text::regclass
               AND index_record.indisprimary
             ORDER BY key_column.ordinal",
            &[&qualified],
        )
        .map_err(backup_database)?
        .into_iter()
        .map(|row| row.get::<_, String>("column_name"))
        .collect::<Vec<_>>();
    let columns = transaction
        .query(
            "SELECT attribute.attname AS column_name
             FROM pg_catalog.pg_attribute AS attribute
             WHERE attribute.attrelid = $1::text::regclass
               AND attribute.attnum > 0
               AND NOT attribute.attisdropped
               AND attribute.attgenerated = ''
             ORDER BY attribute.attnum",
            &[&qualified],
        )
        .map_err(backup_database)?
        .into_iter()
        .map(|row| row.get::<_, String>("column_name"))
        .collect::<Vec<_>>();
    if primary_key_columns.is_empty()
        || columns.is_empty()
        || primary_key_columns
            .iter()
            .chain(columns.iter())
            .any(|column| !is_safe_restore_sql_identifier(column))
        || primary_key_columns
            .iter()
            .any(|column| !columns.contains(column))
    {
        return Err(backup_integrity());
    }
    let mutable_columns = if matches!(
        table_name,
        "relationship_person_identity_registry" | "beichen_governance.installation_root_binding"
    ) {
        Vec::new()
    } else {
        columns
            .iter()
            .filter(|column| !primary_key_columns.contains(column))
            .cloned()
            .collect()
    };
    Ok(RestoreTableMetadata {
        primary_key_columns,
        columns,
        mutable_columns,
    })
}

fn is_safe_restore_sql_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_lowercase() || byte == b'_' || (index > 0 && byte.is_ascii_digit())
        })
}

fn restore_target_key(
    metadata: &RestoreTableMetadata,
    row: &serde_json::Value,
    source_row_key: &str,
) -> Result<serde_json::Value, XingshiFormalError> {
    let object = row.as_object().ok_or_else(backup_integrity)?;
    let mut key = serde_json::Map::new();
    for column in &metadata.primary_key_columns {
        let Some(value) = object.get(column).filter(|value| !value.is_null()) else {
            return Ok(serde_json::json!({
                "unresolved_source_row_key": source_row_key,
            }));
        };
        key.insert(column.clone(), value.clone());
    }
    Ok(serde_json::Value::Object(key))
}

fn validate_restore_error_operation(operation: &str) -> Result<(), XingshiFormalError> {
    if matches!(operation, "snapshot" | "insert" | "update" | "delete") {
        Ok(())
    } else {
        Err(backup_integrity())
    }
}

fn validate_current_restore_row_shape(
    metadata: &RestoreTableMetadata,
    row: &serde_json::Value,
) -> Result<(), XingshiFormalError> {
    let object = row.as_object().ok_or_else(backup_integrity)?;
    if object.len() != metadata.columns.len()
        || metadata
            .columns
            .iter()
            .any(|column| !object.contains_key(column))
    {
        return Err(backup_integrity());
    }
    Ok(())
}

fn normalize_inline_memory_restore_row<'a>(
    table_name: &str,
    metadata: &RestoreTableMetadata,
    row: &'a serde_json::Value,
) -> Result<std::borrow::Cow<'a, serde_json::Value>, XingshiFormalError> {
    if !matches!(table_name, "formal_memory_records" | "formal_memory_organizer_inputs") {
        return Ok(std::borrow::Cow::Borrowed(row));
    }
    let object = row.as_object().ok_or_else(backup_integrity)?;
    let legacy_inline = !object.contains_key("payload_storage")
        && !object.contains_key("payload_manifest_json")
        && !object.contains_key("payload_write_fields")
        && object.len().checked_add(3) == Some(metadata.columns.len());
    if !legacy_inline
        && (object.get("payload_storage").and_then(serde_json::Value::as_str) != Some("inline")
            || !object.get("payload_manifest_json").is_some_and(serde_json::Value::is_null)
            || object.get("payload_write_fields") != Some(&serde_json::json!([])))
    {
        return Err(backup_integrity());
    }
    // A raw segmented parent must not be relabelled as an inline empty/full
    // memory when its manifest or segments have gone missing.
    let full = if table_name == "formal_memory_records" {
        object.get("content").and_then(serde_json::Value::as_str)
            .is_some_and(|value| !value.is_empty())
            && object.get("final_standard_information_json")
                .and_then(serde_json::Value::as_object).is_some_and(|value| !value.is_empty())
            && object.get("body_parts_json").and_then(serde_json::Value::as_array)
                .is_some_and(|value| !value.is_empty())
    } else {
        object.get("organizer_input_json").and_then(|value| value.get("zones"))
            .and_then(|value| value.get("body_parts")).and_then(serde_json::Value::as_array)
            .is_some_and(|value| !value.is_empty())
    };
    if !full {
        return Err(backup_integrity());
    }
    if legacy_inline {
        let mut upgraded = row.clone();
        let upgraded_object = upgraded.as_object_mut().ok_or_else(backup_integrity)?;
        upgraded_object.insert("payload_storage".to_owned(), serde_json::json!("inline"));
        upgraded_object.insert("payload_manifest_json".to_owned(), serde_json::Value::Null);
        upgraded_object.insert("payload_write_fields".to_owned(), serde_json::json!([]));
        Ok(std::borrow::Cow::Owned(upgraded))
    } else {
        Ok(std::borrow::Cow::Borrowed(row))
    }
}

fn apply_restore_row(
    transaction: &mut Transaction<'_>,
    table_name: &str,
    metadata: &RestoreTableMetadata,
    operation: &str,
    row: &serde_json::Value,
    workspace_restore: bool,
    source_schema_version: u32,
) -> Result<(), XingshiFormalError> {
    let mut normalized = normalize_inline_memory_restore_row(table_name, metadata, row)?;
    if table_name == "temporary_knowledge_records" && source_schema_version < KNOWLEDGE_BACKUP_VERSION {
        let fields = normalized.to_mut().as_object_mut().ok_or_else(backup_integrity)?;
        for column in TEMP_KNOWLEDGE_COLUMNS {
            if fields.insert(column.to_owned(), serde_json::Value::Null).is_some() {
                return Err(backup_integrity());
            }
        }
    }
    let legacy_knowledge_extensions = is_knowledge_table(table_name)
        && source_schema_version < KNOWLEDGE_EXTENSIONS_BACKUP_VERSION;
    if legacy_knowledge_extensions {
        let fields = normalized.to_mut().as_object_mut().ok_or_else(backup_integrity)?;
        for (column, default) in KNOWLEDGE_EXTENSION_COLUMNS.into_iter()
            .zip([serde_json::json!({}), serde_json::json!([])])
        {
            if fields.insert(column.to_owned(), default).is_some() {
                return Err(backup_integrity());
            }
        }
    }
    if matches!(table_name, "formal_memory_records" | "formal_memory_organizer_inputs") {
        let fields = if table_name == "formal_memory_records" {
            serde_json::json!(["content", "context_json", "source_refs_json",
                "final_standard_information_json", "path_json", "source_identity_json",
                "body_parts_json", "relations_json", "status_report_json",
                "source_thread_id", "source_run_id", "source_event_id"])
        } else {
            serde_json::json!(["organizer_input_json"])
        };
        normalized.to_mut().as_object_mut().ok_or_else(backup_integrity)?
            .insert("payload_write_fields".to_owned(), fields);
    }
    let row = normalized.as_ref();
    validate_current_restore_row_shape(metadata, row)?;
    relationship_lifecycle::guard_restore(transaction, table_name, operation, row, workspace_restore)?;
    let row_json = String::from_utf8(canonical_json_bytes(row)?).map_err(|_| backup_integrity())?;
    let qualified = backup_relation_name(table_name)?;
    let replay_history_head = if table_name == "formal_memory_records"
        && matches!(operation, "insert" | "update" | "delete")
    {
        let workspace_id = row.get("workspace_id").and_then(serde_json::Value::as_str)
            .ok_or_else(backup_integrity)?;
        let head = transaction.query_opt(
            "SELECT active_generation, maintenance_revision, pending_operation_id, updated_at_unix_ms
             FROM yichen_xingshi.formal_memory_history_heads WHERE workspace_id=$1 FOR UPDATE",
            &[&workspace_id],
        ).map_err(backup_database)?;
        Some((workspace_id, head))
    } else {
        None
    };
    match operation {
        "snapshot" | "insert" | "update" => {
            if table_name == "formal_memory_records" {
                let experienced_at_unix_ms = row
                    .get("experienced_at_unix_ms")
                    .and_then(serde_json::Value::as_i64)
                    .filter(|value| *value > 0)
                    .ok_or_else(backup_integrity)?;
                transaction
                    .query_one(
                        "SELECT yichen_xingshi.ensure_formal_memory_partition($1)",
                        &[&experienced_at_unix_ms],
                    )
                    .map_err(backup_database)?;
            }
            // BEFORE INSERT may turn a full logical memory into physical
            // placeholders before ON CONFLICT sees EXCLUDED. Restore already
            // holds exclusive table locks; update directly from the full row.
            if matches!(table_name, "formal_memory_records" | "formal_memory_organizer_inputs") {
                let assignments = metadata.mutable_columns.iter()
                    .map(|column| format!("{column} = source.{column}"))
                    .collect::<Vec<_>>().join(", ");
                let predicates = metadata.primary_key_columns.iter()
                    .map(|column| format!("target.{column} IS NOT DISTINCT FROM source.{column}"))
                    .collect::<Vec<_>>().join(" AND ");
                let statement = format!(
                    "UPDATE {qualified} AS target SET {assignments}
                     FROM json_populate_record(NULL::{qualified}, ($1::text)::json) AS source
                     WHERE {predicates}"
                );
                let affected = transaction.execute(&statement, &[&row_json]).map_err(backup_database)?;
                if affected == 1 {
                    if let Some((workspace_id, head)) = &replay_history_head {
                        restore_replayed_memory_history_head(transaction, workspace_id, head.as_ref())?;
                    }
                    return Ok(());
                }
                if affected != 0 {
                    return Err(backup_integrity());
                }
                let statement = format!(
                    "INSERT INTO {qualified} SELECT * FROM json_populate_record(
                        NULL::{qualified}, ($1::text)::json)"
                );
                if transaction.execute(&statement, &[&row_json]).map_err(backup_database)? != 1 {
                    return Err(backup_integrity());
                }
                return Ok(());
            }
            let primary_key = metadata.primary_key_columns.join(", ");
            let update = if metadata.mutable_columns.is_empty() {
                "DO NOTHING".to_owned()
            } else {
                format!(
                    "DO UPDATE SET {}",
                    metadata
                        .mutable_columns
                        .iter()
                        // A precise repair from an older snapshot cannot replace fields it never held.
                        .filter(|column| workspace_restore || !legacy_knowledge_extensions
                            || !KNOWLEDGE_EXTENSION_COLUMNS.contains(&column.as_str()))
                        .map(|column| format!("{column} = EXCLUDED.{column}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            let statement = format!(
                "INSERT INTO {qualified}
                 SELECT * FROM json_populate_record(
                     NULL::{qualified}, ($1::text)::json
                 )
                 ON CONFLICT ({primary_key}) {update}"
            );
            let affected = transaction
                .execute(&statement, &[&row_json])
                .map_err(backup_database)?;
            if affected != 1
                && !(matches!(
                    table_name,
                    "relationship_person_identity_registry"
                        | "beichen_governance.installation_root_binding"
                ) && affected == 0
                    && immutable_restore_row_matches(transaction, table_name, metadata, &row_json)?)
            {
                return Err(backup_integrity());
            }
            Ok(())
        }
        "delete" => {
            let predicates = metadata
                .primary_key_columns
                .iter()
                .map(|column| format!("target.{column} IS NOT DISTINCT FROM source.{column}"))
                .collect::<Vec<_>>()
                .join(" AND ");
            let statement = format!(
                "DELETE FROM {qualified} AS target
                 USING json_populate_record(
                     NULL::{qualified}, ($1::text)::json
                 ) AS source
                 WHERE {predicates}"
            );
            let affected = transaction
                .execute(&statement, &[&row_json])
                .map_err(backup_database)?;
            if affected > 0 {
                if let Some((workspace_id, head)) = &replay_history_head {
                    restore_replayed_memory_history_head(transaction, workspace_id, head.as_ref())?;
                }
            }
            Ok(())
        }
        _ => Err(backup_integrity()),
    }
}

fn restore_replayed_memory_history_head(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    head: Option<&postgres::Row>,
) -> Result<(), XingshiFormalError> {
    // Incremental head events already carry the source maintenance fence.
    // Replaying a record is not another maintenance operation; keep the exact
    // preceding head within the record's savepoint without disabling triggers.
    let affected = if let Some(head) = head {
        let active_generation: i64 = head.get(0);
        let maintenance_revision: i64 = head.get(1);
        let pending_operation_id: Option<String> = head.get(2);
        let updated_at_unix_ms: i64 = head.get(3);
        transaction.execute(
            "UPDATE yichen_xingshi.formal_memory_history_heads SET active_generation=$2,
                 maintenance_revision=$3, pending_operation_id=$4, updated_at_unix_ms=$5
             WHERE workspace_id=$1",
            &[&workspace_id, &active_generation, &maintenance_revision, &pending_operation_id, &updated_at_unix_ms],
        ).map_err(backup_database)?
    } else {
        transaction.execute(
            "DELETE FROM yichen_xingshi.formal_memory_history_heads WHERE workspace_id=$1",
            &[&workspace_id],
        ).map_err(backup_database)?
    };
    if affected != 1 {
        return Err(backup_integrity());
    }
    Ok(())
}

fn validate_incremental_restore_row(
    table_name: &str,
    row: &serde_json::Value,
    workspace_id: &str,
) -> Result<(), XingshiFormalError> {
    let row = row.as_object().ok_or_else(backup_integrity)?;
    let indirect_workspace = is_governance_backup_table(table_name)
        || matches!(
            table_name,
            "formal_steps" | "formal_barriers" | "commit_receipts" | "run_receipts"
        );
    if !indirect_workspace
        && row.get("workspace_id").and_then(serde_json::Value::as_str) != Some(workspace_id)
    {
        return Err(backup_integrity());
    }
    Ok(())
}

fn self_identity_restore_conflict() -> XingshiFormalError {
    XingshiFormalError::with_diagnostic_code(
        XingshiFormalErrorKind::Conflict, "xingshi.restore.self_identity_conflict",
    )
}

fn require_ordinary_relationship_restore(row: Option<&serde_json::Value>) -> Result<(), XingshiFormalError> {
    if let Some(row) = row
        && ["record_id", "person_id"].into_iter().any(|field|
            row.get(field).and_then(serde_json::Value::as_str).is_some_and(crate::self_identity::is_self_person))
    {
        return Err(self_identity_restore_conflict());
    }
    Ok(())
}

fn validate_relationship_restore_identity(
    row: &serde_json::Value,
    workspace_id: &str,
) -> Result<(), XingshiFormalError> {
    if let Some(person_id) = row.get("person_id").and_then(serde_json::Value::as_str) {
        crate::self_identity::validate_current_row(workspace_id, person_id, row)
            .map_err(|_| self_identity_restore_conflict())?;
        if let Some(index) = row.get("channel_identity_index_json")
            && let Ok(index) = serde_json::from_value(index.clone())
        {
            crate::self_identity::validate_account_ownership(person_id, &index)
                .map_err(|_| self_identity_restore_conflict())?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn record_restore_row_error(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    table_name: &str,
    target_key_sha256: &str,
    target_key: &serde_json::Value,
    source_row_key: &str,
    source_kind: RestoreSourceKind,
    source_id: &str,
    operation: &str,
    error_code: &str,
    source_row: &serde_json::Value,
    restored_at_unix_ms: u64,
) -> Result<(), XingshiFormalError> {
    let target_key_json =
        String::from_utf8(canonical_json_bytes(target_key)?).map_err(|_| backup_integrity())?;
    let source_row_json =
        String::from_utf8(canonical_json_bytes(source_row)?).map_err(|_| backup_integrity())?;
    transaction
        .execute(
            "INSERT INTO yichen_xingshi.restore_row_errors
                (workspace_id, table_name, target_key_sha256, target_key_json,
                 source_row_key, source_kind, source_id, operation, error_code,
                 source_row_json, created_at_unix_ms, updated_at_unix_ms)
             VALUES ($1, $2, $3, ($4::text)::jsonb, $5, $6, $7, $8, $9,
                     ($10::text)::jsonb, $11, $11)
             ON CONFLICT (workspace_id, table_name, target_key_sha256) DO UPDATE
             SET target_key_json = EXCLUDED.target_key_json,
                 source_row_key = EXCLUDED.source_row_key,
                 source_kind = EXCLUDED.source_kind,
                 source_id = EXCLUDED.source_id,
                 operation = EXCLUDED.operation,
                 error_code = EXCLUDED.error_code,
                 source_row_json = EXCLUDED.source_row_json,
                 updated_at_unix_ms = EXCLUDED.updated_at_unix_ms",
            &[
                &workspace_id,
                &table_name,
                &target_key_sha256,
                &target_key_json,
                &source_row_key,
                &source_kind.as_str(),
                &source_id,
                &operation,
                &error_code,
                &source_row_json,
                &to_i64(restored_at_unix_ms)?,
            ],
        )
        .map_err(backup_database)?;
    Ok(())
}

fn clear_restore_row_error(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    table_name: &str,
    target_key_sha256: &str,
) -> Result<(), XingshiFormalError> {
    transaction
        .execute(
            "DELETE FROM yichen_xingshi.restore_row_errors
             WHERE workspace_id = $1 AND table_name = $2 AND target_key_sha256 = $3",
            &[&workspace_id, &table_name, &target_key_sha256],
        )
        .map_err(backup_database)?;
    Ok(())
}

fn restore_row_error_code(error: &XingshiFormalError) -> &'static str {
    match error.kind() {
        XingshiFormalErrorKind::BackupUnavailable => "xingshi.restore.row_write_failed",
        XingshiFormalErrorKind::BackupIntegrity => "xingshi.restore.row_invalid",
        _ => "xingshi.restore.row_rejected",
    }
}

fn increment_restore_row_error_count(
    counts: &mut BTreeMap<String, u64>,
    table_name: &str,
) -> Result<(), XingshiFormalError> {
    let count = counts.entry(table_name.to_owned()).or_insert(0);
    *count = count.checked_add(1).ok_or_else(backup_integrity)?;
    Ok(())
}

fn immutable_restore_row_matches(
    transaction: &mut Transaction<'_>,
    table_name: &str,
    metadata: &RestoreTableMetadata,
    row_json: &str,
) -> Result<bool, XingshiFormalError> {
    if table_name == "relationship_person_identity_registry" {
        let mut source: serde_json::Value = serde_json::from_str(row_json).map_err(|_| backup_integrity())?;
        if source.get("person_id").and_then(serde_json::Value::as_str)
            .is_some_and(crate::self_identity::is_self_person)
        {
            let workspace_id = source.get("workspace_id").and_then(serde_json::Value::as_str)
                .ok_or_else(backup_integrity)?;
            let reserved = crate::BEICHEN_SELF_PERSON_ID;
            let existing = transaction.query_opt(
                "SELECT to_jsonb(identity), to_jsonb(relationship)
                 FROM yichen_xingshi.relationship_person_identity_registry AS identity
                 JOIN yichen_xingshi.relationship_records AS relationship
                   ON relationship.workspace_id=identity.workspace_id AND relationship.person_id=identity.person_id
                 WHERE identity.workspace_id=$1 AND identity.person_id=$2
                   AND identity.identity_kind='current' AND identity.lifecycle_status='active'",
                &[&workspace_id, &reserved],
            ).map_err(backup_database)?.ok_or_else(self_identity_restore_conflict)?;
            let target: serde_json::Value = existing.get(0);
            crate::self_identity::validate_current_row(workspace_id, reserved, &existing.get(1))
                .map_err(|_| self_identity_restore_conflict())?;
            if source.get("created_at_unix_ms").and_then(serde_json::Value::as_i64).is_none_or(|value| value <= 0) {
                return Err(self_identity_restore_conflict());
            }
            // Both installations may already have issued this same reserved
            // workspace identity. Preserve the target's immutable issue time.
            source["created_at_unix_ms"] = target["created_at_unix_ms"].clone();
            return if source == target { Ok(true) } else { Err(self_identity_restore_conflict()) };
        }
    }
    let predicates = metadata
        .primary_key_columns
        .iter()
        .map(|column| format!("target.{column} IS NOT DISTINCT FROM source.{column}"))
        .collect::<Vec<_>>()
        .join(" AND ");
    let qualified = backup_relation_name(table_name)?;
    transaction
        .query_one(
            &format!(
                "SELECT EXISTS (
                     SELECT 1 FROM {qualified} AS target,
                     json_populate_record(NULL::{qualified}, ($1::text)::json) AS source
                     WHERE {predicates} AND to_jsonb(target) = to_jsonb(source)
                 )"
            ),
            &[&row_json],
        )
        .map(|row| row.get(0))
        .map_err(backup_database)
}

fn validate_restore_row(
    table_name: &str,
    row: &serde_json::Value,
    workspace_id: &str,
    restored_run_ids: &BTreeSet<String>,
) -> Result<(), XingshiFormalError> {
    let row = row.as_object().ok_or_else(backup_integrity)?;
    let indirect_workspace = is_governance_backup_table(table_name)
        || matches!(
            table_name,
            "formal_steps" | "formal_barriers" | "commit_receipts" | "run_receipts"
        );
    if !indirect_workspace
        && row.get("workspace_id").and_then(serde_json::Value::as_str) != Some(workspace_id)
    {
        return Err(backup_integrity());
    }
    for field in [
        "run_id",
        "head_run_id",
        "origin_run_id",
        "supersedes_run_id",
    ] {
        let Some(value) = row.get(field) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        let run_id = value.as_str().ok_or_else(backup_integrity)?;
        if !restored_run_ids.contains(run_id) {
            return Err(backup_integrity());
        }
    }
    if table_name == "formal_runs" {
        let status = row
            .get("status")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(backup_integrity)?;
        if !matches!(
            status,
            "completed" | "completed_noop" | "failed" | "cancelled"
        ) {
            return Err(backup_integrity());
        }
    }
    if table_name == "cognition_records" && row.contains_key("short_summary") {
        for field in ["short_summary", "domain", "action_hint"] {
            if row
                .get(field)
                .and_then(serde_json::Value::as_str)
                .is_none_or(|value| value.trim().is_empty())
            {
                return Err(backup_integrity());
            }
        }
    }
    if table_name == "relationship_records" && row.contains_key("person_id") {
        if let Some(details) = row.get("channel_identities_json") {
            let index = serde_json::from_value(
                row.get("channel_identity_index_json")
                    .cloned()
                    .ok_or_else(backup_integrity)?,
            )
            .map_err(|_| backup_integrity())?;
            let groups = crate::channel_identities::hydrate_channel_identities(
                serde_json::from_value(details.clone()).map_err(|_| backup_integrity())?,
                &index,
            );
            crate::channel_identities::validate_channel_identities(&groups, &index)
                .map_err(|_| backup_integrity())?;
        }
        if row
            .get("person_id")
            .and_then(serde_json::Value::as_str)
            .is_none_or(str::is_empty)
            || row
                .get("objective_identity_attributes_json")
                .is_none_or(|value| !value.is_object())
            || row
                .get("channel_identity_index_json")
                .is_none_or(|value| !value.is_object())
            || ![
                "objective_relationships_json",
                "subjective_relationships_json",
                "knowledge_and_experiences_json",
                "person_relationships_json",
            ]
            .into_iter()
            .all(|field| row.get(field).is_some_and(serde_json::Value::is_array))
            || row
                .get("subjective_affinity")
                .and_then(serde_json::Value::as_i64)
                .is_none_or(|value| !(-100..=200).contains(&value))
        {
            return Err(backup_integrity());
        }
        let relationships = row
            .get("person_relationships_json")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(backup_integrity)?;
        for relationship in relationships {
            let edge = relationship.as_object().ok_or_else(backup_integrity)?;
            if edge
                .get("target_person_id")
                .and_then(serde_json::Value::as_str)
                .is_none_or(str::is_empty)
                || edge
                    .get("relation_labels")
                    .and_then(serde_json::Value::as_array)
                    .is_none_or(Vec::is_empty)
                || edge
                    .get("source_refs")
                    .and_then(serde_json::Value::as_array)
                    .is_none_or(Vec::is_empty)
            {
                return Err(backup_integrity());
            }
        }
    }
    Ok(())
}

fn stream_verified_table(
    directory: &Path,
    table: &XingshiBackupTableManifest,
    mut visit: impl FnMut(&BackupJsonlEnvelope) -> Result<(), XingshiFormalError>,
) -> Result<u64, XingshiFormalError> {
    let path = directory.join(&table.file_name);
    require_direct_child(directory, &path)?;
    require_plain_file_in_directory(directory, &path)?;
    let file = File::open(&path).map_err(backup_io)?;
    let mut reader = BufReader::new(file);
    let mut digest = Sha256::new();
    let mut buffer = Vec::new();
    let mut byte_count = 0_u64;
    let mut logical_row_count = 0_u64;
    let mut physical_entry_count = 0_u64;
    let mut first_key = None;
    let mut last_key = None;
    let mut chunk_assembly: Option<BackupChunkAssembly> = None;
    loop {
        buffer.clear();
        let read = read_bounded_jsonl_line(&mut reader, &mut buffer)?;
        if read == 0 {
            break;
        }
        byte_count = byte_count
            .checked_add(read as u64)
            .ok_or_else(backup_integrity)?;
        digest.update(&buffer);
        if buffer.last() != Some(&b'\n') {
            return Err(backup_integrity());
        }
        buffer.pop();
        if buffer.is_empty() {
            return Err(backup_integrity());
        }
        let entry: BackupJsonlEntry =
            serde_json::from_slice(&buffer).map_err(|_| backup_integrity())?;
        if canonical_json_bytes(&entry)? != buffer {
            return Err(backup_integrity());
        }
        physical_entry_count = physical_entry_count
            .checked_add(1)
            .ok_or_else(backup_integrity)?;

        match entry {
            BackupJsonlEntry::Row {
                entry_key,
                logical_key,
                row_sha256,
                row,
            } => {
                if chunk_assembly.is_some() {
                    return Err(backup_integrity());
                }
                validate_backup_logical_key(&logical_key)?;
                if entry_key != backup_row_entry_key(&logical_key)
                    || validate_sha256(&row_sha256).is_err()
                {
                    return Err(backup_integrity());
                }
                let row_bytes = canonical_value_bytes(&row)?;
                if row_bytes.len() > MAX_XINGSHI_BACKUP_INLINE_ROW_BYTES
                    || row_bytes.len() as u64 > MAX_XINGSHI_BACKUP_LOGICAL_ROW_BYTES
                    || sha256_bytes(&row_bytes) != row_sha256
                {
                    return Err(backup_integrity());
                }
                visit_verified_logical_row(
                    logical_key,
                    row,
                    &mut logical_row_count,
                    &mut first_key,
                    &mut last_key,
                    &mut visit,
                )?;
            }
            BackupJsonlEntry::RowChunk {
                entry_key,
                logical_key,
                chunk_ordinal,
                chunk_count,
                row_byte_count,
                row_sha256,
                chunk_sha256,
                row_bytes_base64,
            } => {
                validate_backup_logical_key(&logical_key)?;
                if entry_key != backup_chunk_entry_key(&logical_key, chunk_ordinal)
                    || validate_sha256(&row_sha256).is_err()
                    || validate_sha256(&chunk_sha256).is_err()
                    || row_byte_count <= MAX_XINGSHI_BACKUP_INLINE_ROW_BYTES as u64
                    || row_byte_count > MAX_XINGSHI_BACKUP_LOGICAL_ROW_BYTES
                {
                    return Err(backup_integrity());
                }
                let expected_chunk_count =
                    row_byte_count.div_ceil(XINGSHI_BACKUP_CHUNK_BYTES as u64);
                if expected_chunk_count == 0
                    || u64::from(chunk_count) != expected_chunk_count
                    || chunk_ordinal >= chunk_count
                {
                    return Err(backup_integrity());
                }
                let chunk = BASE64_STANDARD
                    .decode(row_bytes_base64.as_bytes())
                    .map_err(|_| backup_integrity())?;
                if BASE64_STANDARD.encode(&chunk) != row_bytes_base64
                    || sha256_bytes(&chunk) != chunk_sha256
                {
                    return Err(backup_integrity());
                }
                let chunk_offset = u64::from(chunk_ordinal)
                    .checked_mul(XINGSHI_BACKUP_CHUNK_BYTES as u64)
                    .ok_or_else(backup_integrity)?;
                let expected_chunk_bytes = row_byte_count
                    .checked_sub(chunk_offset)
                    .ok_or_else(backup_integrity)?
                    .min(XINGSHI_BACKUP_CHUNK_BYTES as u64);
                if chunk.len() as u64 != expected_chunk_bytes {
                    return Err(backup_integrity());
                }

                if chunk_assembly.is_none() {
                    if chunk_ordinal != 0 {
                        return Err(backup_integrity());
                    }
                    let capacity =
                        usize::try_from(row_byte_count).map_err(|_| backup_integrity())?;
                    let mut row_bytes = Vec::new();
                    row_bytes.try_reserve_exact(capacity).map_err(|_| {
                        XingshiFormalError::new(XingshiFormalErrorKind::BackupUnavailable)
                    })?;
                    chunk_assembly = Some(BackupChunkAssembly {
                        logical_key: logical_key.clone(),
                        next_ordinal: 0,
                        chunk_count,
                        row_byte_count,
                        row_sha256: row_sha256.clone(),
                        row_bytes,
                    });
                }
                let assembly = chunk_assembly.as_mut().ok_or_else(backup_integrity)?;
                if assembly.logical_key != logical_key
                    || assembly.next_ordinal != chunk_ordinal
                    || assembly.chunk_count != chunk_count
                    || assembly.row_byte_count != row_byte_count
                    || assembly.row_sha256 != row_sha256
                {
                    return Err(backup_integrity());
                }
                assembly.row_bytes.extend_from_slice(&chunk);
                if assembly.row_bytes.len() as u64 > assembly.row_byte_count {
                    return Err(backup_integrity());
                }
                assembly.next_ordinal = assembly
                    .next_ordinal
                    .checked_add(1)
                    .ok_or_else(backup_integrity)?;

                if assembly.next_ordinal == assembly.chunk_count {
                    let completed = chunk_assembly.take().ok_or_else(backup_integrity)?;
                    if completed.row_bytes.len() as u64 != completed.row_byte_count
                        || sha256_bytes(&completed.row_bytes) != completed.row_sha256
                    {
                        return Err(backup_integrity());
                    }
                    let row: serde_json::Value = serde_json::from_slice(&completed.row_bytes)
                        .map_err(|_| backup_integrity())?;
                    if canonical_value_bytes(&row)? != completed.row_bytes {
                        return Err(backup_integrity());
                    }
                    visit_verified_logical_row(
                        completed.logical_key,
                        row,
                        &mut logical_row_count,
                        &mut first_key,
                        &mut last_key,
                        &mut visit,
                    )?;
                }
            }
        }
    }
    if chunk_assembly.is_some()
        || byte_count != table.byte_count
        || logical_row_count != table.logical_row_count
        || physical_entry_count != table.physical_entry_count
        || format!("{:x}", digest.finalize()) != table.sha256
        || first_key != table.first_key
        || last_key != table.last_key
    {
        return Err(backup_integrity());
    }
    Ok(logical_row_count)
}

fn visit_verified_logical_row(
    logical_key: String,
    row: serde_json::Value,
    logical_row_count: &mut u64,
    first_key: &mut Option<String>,
    last_key: &mut Option<String>,
    visit: &mut impl FnMut(&BackupJsonlEnvelope) -> Result<(), XingshiFormalError>,
) -> Result<(), XingshiFormalError> {
    if last_key
        .as_ref()
        .is_some_and(|previous| previous >= &logical_key)
    {
        return Err(backup_integrity());
    }
    let next_count = logical_row_count
        .checked_add(1)
        .ok_or_else(backup_integrity)?;
    let envelope = BackupJsonlEnvelope {
        key: logical_key,
        row,
    };
    visit(&envelope)?;
    if first_key.is_none() {
        *first_key = Some(envelope.key.clone());
    }
    *last_key = Some(envelope.key);
    *logical_row_count = next_count;
    Ok(())
}

fn validate_restored_workspace(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    restored_run_ids: &BTreeSet<String>,
) -> Result<(), XingshiFormalError> {
    let run_count = transaction
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.formal_runs WHERE workspace_id = $1",
            &[&workspace_id],
        )
        .map_err(backup_database)?
        .get::<_, i64>(0);
    if u64::try_from(run_count).ok() != Some(restored_run_ids.len() as u64) {
        return Err(backup_integrity());
    }
    let invalid = transaction
        .query_one(
            "SELECT
                 EXISTS (
                     SELECT 1 FROM yichen_xingshi.formal_runs
                     WHERE workspace_id = $1
                       AND status IN ('pending', 'running', 'blocked')
                 )
                 OR EXISTS (
                     SELECT 1
                     FROM yichen_xingshi.relationship_records AS relationship
                     CROSS JOIN LATERAL jsonb_each_text(
                         relationship.channel_identity_index_json
                     )
                         AS account(key, value)
                     LEFT JOIN yichen_xingshi.relationship_account_bindings AS binding
                       ON binding.workspace_id = relationship.workspace_id
                      AND binding.account_key = account.key
                      AND binding.account_value = account.value
                      AND binding.record_id = relationship.record_id
                      AND binding.person_id = relationship.person_id
                     WHERE relationship.workspace_id = $1
                       AND binding.account_key IS NULL
                 )
                 OR EXISTS (
                     SELECT 1
                     FROM yichen_xingshi.relationship_account_bindings AS binding
                     JOIN yichen_xingshi.relationship_records AS relationship
                       ON relationship.workspace_id = binding.workspace_id
                      AND relationship.record_id = binding.record_id
                     WHERE binding.workspace_id = $1
                       AND (
                           binding.person_id <> relationship.person_id
                           OR relationship.channel_identity_index_json ->> binding.account_key
                                  IS DISTINCT FROM binding.account_value
                       )
                 )
                 OR EXISTS (
                     SELECT 1
                     FROM yichen_xingshi.organizer_plans
                     WHERE workspace_id = $1
                       AND status NOT IN ('completed', 'completed_noop', 'failed')
                 )
                 OR EXISTS (
                     SELECT 1
                     FROM yichen_xingshi.formal_memory_m01_origins AS origin
                     LEFT JOIN yichen_xingshi.formal_memory_records AS memory
                       ON memory.workspace_id = origin.workspace_id
                      AND memory.origin_m01_seq = origin.origin_m01_seq
                      AND memory.origin_m01_information_id = origin.information_id
                      AND memory.origin_m01_final_hash = origin.final_hash
                     WHERE origin.workspace_id = $1
                       AND origin.destination_kind <> 'audit_only'
                       AND (
                           memory.memory_id IS NULL
                           OR memory.memory_id <> origin.memory_id
                           OR memory.experienced_at_unix_ms <> origin.experienced_at_unix_ms
                       )
                 )
                 OR EXISTS (
                     SELECT 1 FROM yichen_xingshi.formal_memory_m01_origins AS origin
                     WHERE origin.workspace_id = $1 AND origin.destination_kind = 'audit_only'
                       AND (origin.memory_id IS NOT NULL
                            OR origin.destination_id IS DISTINCT FROM origin.information_id
                            OR origin.audit_job_id IS NULL
                            OR origin.audit_job_id !~ '^xjob_[0-9a-f]{32}$'
                            OR EXISTS (
                                SELECT 1 FROM yichen_xingshi.formal_memory_records AS memory
                                WHERE memory.workspace_id = origin.workspace_id
                                  AND memory.origin_m01_seq = origin.origin_m01_seq
                            ))
                 )
                 OR EXISTS (
                     SELECT 1
                     FROM yichen_xingshi.formal_memory_m01_watermarks AS watermark
                     WHERE watermark.workspace_id = $1
                       AND watermark.highest_contiguous_origin_m01_seq <> COALESCE(
                           (
                               SELECT max(origin_m01_seq)
                               FROM yichen_xingshi.formal_memory_m01_origins
                               WHERE workspace_id = $1
                           ),
                           0
                       )
                 )
                 OR EXISTS (
                     SELECT 1
                     FROM yichen_xingshi.formal_memory_organizer_commit_heads AS head
                     WHERE head.workspace_id = $1
                       AND head.highest_contiguous_organizer_input_seq <> COALESCE(
                           (SELECT max(organizer_input_seq)
                            FROM yichen_xingshi.formal_memory_organizer_inputs
                            WHERE workspace_id = $1), 0
                       )
                 )
                 OR EXISTS (
                     SELECT 1
                     FROM yichen_xingshi.formal_memory_organizer_inputs AS input
                     WHERE input.workspace_id = $1
                       AND NOT EXISTS (
                           SELECT 1
                           FROM yichen_xingshi.formal_memory_organizer_commit_heads AS head
                           WHERE head.workspace_id = input.workspace_id
                       )
                 )
                 OR EXISTS (
                     SELECT 1
                     FROM yichen_xingshi.formal_run_input_manifests AS manifest
                     WHERE manifest.workspace_id = $1
                       AND manifest.member_count <> (
                           SELECT count(*)
                           FROM yichen_xingshi.formal_run_input_manifest_members AS member
                           WHERE member.run_id = manifest.run_id
                       )
                 )
                 OR EXISTS (
                     SELECT 1
                     FROM yichen_xingshi.formal_run_source_activations AS activation
                     JOIN yichen_xingshi.formal_runs AS run ON run.run_id = activation.run_id
                     WHERE activation.workspace_id = $1
                       AND (run.workspace_id <> activation.workspace_id
                            OR run.task_kind <> activation.task_kind
                            OR run.period_key <> activation.period_key
                            OR run.status <> activation.status
                            OR run.status NOT IN ('completed', 'completed_noop'))
                 )
                 OR EXISTS (
                     SELECT 1
                     FROM yichen_xingshi.formal_run_input_consumptions AS consumption
                     JOIN yichen_xingshi.formal_run_source_activations AS activation
                       ON activation.run_id = consumption.run_id
                     LEFT JOIN yichen_xingshi.formal_run_input_manifest_members AS member
                       ON member.run_id = consumption.run_id
                      AND member.organizer_input_seq = consumption.organizer_input_seq
                     WHERE consumption.workspace_id = $1
                       AND (activation.workspace_id <> consumption.workspace_id
                            OR activation.task_kind <> consumption.period_kind
                            OR member.run_id IS NULL)
                 )",
            &[&workspace_id],
        )
        .map_err(backup_database)?
        .get::<_, bool>(0);
    if invalid {
        return Err(backup_integrity());
    }
    Ok(())
}

fn backup_advisory_lock_key(request: &BackupRequest) -> String {
    format!(
        "{}:{}{}:{}",
        request.workspace_id.len(),
        request.workspace_id,
        request.period_key.len(),
        request.period_key
    )
}

fn incremental_segment_id(request: &BackupRequest) -> String {
    format!(
        "xdelta_{}",
        sha256_bytes(
            format!(
                "xingshi.incremental.backup.segment.v1:{}:{}:{}",
                request.workspace_id, request.period_key, request.run_id
            )
            .as_bytes(),
        )
    )
}

fn incremental_manifest_id(segment_id: &str) -> String {
    format!(
        "xdeltamanifest_{}",
        sha256_bytes(format!("xingshi.incremental.backup.manifest.v1:{segment_id}").as_bytes())
    )
}

fn validate_backup_run_transaction(
    transaction: &mut Transaction<'_>,
    request: &BackupRequest,
) -> Result<(), XingshiFormalError> {
    let run = transaction
        .query_opt(
            "SELECT workspace_id, task_kind, period_key, status
             FROM yichen_xingshi.formal_runs WHERE run_id = $1 FOR SHARE",
            &[&request.run_id],
        )
        .map_err(backup_database)?
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
    if run.get::<_, String>("workspace_id") != request.workspace_id
        || run.get::<_, String>("task_kind") != "monthly_backup"
        || run.get::<_, String>("period_key") != request.period_key
        || !matches!(
            run.get::<_, String>("status").as_str(),
            "pending" | "running"
        )
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    Ok(())
}

fn reject_nonterminal_runs_other_than_exporter(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    exporter_run_id: &str,
) -> Result<(), XingshiFormalError> {
    let nonterminal_other_run = transaction
        .query_opt(
            "SELECT run_id
             FROM yichen_xingshi.formal_runs
             WHERE workspace_id = $1
               AND run_id <> $2
               AND status IN ('pending', 'running', 'blocked')
             ORDER BY run_id
             LIMIT 1",
            &[&workspace_id, &exporter_run_id],
        )
        .map_err(backup_database)?;
    if nonterminal_other_run.is_some() {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    Ok(())
}

fn validate_backup_run(
    client: &mut Client,
    request: &BackupRequest,
) -> Result<(), XingshiFormalError> {
    let run = client
        .query_opt(
            "SELECT workspace_id, task_kind, period_key, status
             FROM yichen_xingshi.formal_runs WHERE run_id = $1",
            &[&request.run_id],
        )
        .map_err(backup_database)?
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
    if run.get::<_, String>("workspace_id") != request.workspace_id
        || run.get::<_, String>("task_kind") != "monthly_backup"
        || run.get::<_, String>("period_key") != request.period_key
    {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    let status = run.get::<_, String>("status");
    if status == "completed" {
        let receipt_exists = client
            .query_opt(
                "SELECT 1 FROM yichen_xingshi.backup_receipts
                 WHERE run_id = $1 AND backup_id = $2",
                &[&request.run_id, &request.backup_id],
            )
            .map_err(backup_database)?
            .is_some();
        if receipt_exists {
            return Ok(());
        }
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    if matches!(status.as_str(), "completed_noop" | "cancelled") {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    let step_counts = client
        .query_one(
            "SELECT
                 count(*) FILTER (
                     WHERE step_kind = 'preflight'
                       AND status IN ('completed', 'completed_noop')
                 ) AS preflight_count,
                 count(*) FILTER (
                     WHERE step_kind = 'backup' AND status = 'running'
                 ) AS running_backup_count,
                 count(*) FILTER (WHERE step_kind = 'backup') AS backup_count
             FROM yichen_xingshi.formal_steps
             WHERE run_id = $1",
            &[&request.run_id],
        )
        .map_err(backup_database)?;
    if step_counts.get::<_, i64>("preflight_count") != 1
        || step_counts.get::<_, i64>("running_backup_count") != 1
        || step_counts.get::<_, i64>("backup_count") != 1
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    Ok(())
}

fn validate_run_receipt(
    client: &mut Client,
    request: &BackupRequest,
    final_path: &Path,
) -> Result<bool, XingshiFormalError> {
    let directory = final_path.to_str().ok_or_else(backup_integrity)?;
    let existing = client
        .query_opt(
            "SELECT backup_id, run_id, backup_directory,
                    availability, source_backup_directory
              FROM yichen_xingshi.backup_receipts
              WHERE run_id = $1",
            &[&request.run_id],
        )
        .map_err(backup_database)?;
    if let Some(existing) = &existing
        && (existing.get::<_, String>("backup_id") != request.backup_id
            || existing.get::<_, String>("run_id") != request.run_id
            || existing.get::<_, String>("backup_directory") != directory
            || existing.get::<_, String>("availability") != "local_verified"
            || existing
                .get::<_, Option<String>>("source_backup_directory")
                .is_some())
    {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    Ok(existing.is_some())
}

fn create_unique_staging_directory(
    backup_root: &Path,
    backup_id: &str,
) -> Result<PathBuf, XingshiFormalError> {
    for _ in 0..64 {
        let attempt = BACKUP_ATTEMPT_COUNTER.fetch_add(1, Ordering::Relaxed);
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| backup_io(std::io::Error::other("system time before epoch")))?
            .as_nanos();
        let staging = backup_root.join(format!(
            ".{backup_id}.staging-{}-{timestamp:x}-{attempt:x}",
            std::process::id()
        ));
        require_direct_child(backup_root, &staging)?;
        match fs::create_dir(&staging) {
            Ok(()) => {
                require_plain_directory(&staging)?;
                sync_directory(backup_root)?;
                return Ok(staging);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(backup_io(error)),
        }
    }
    Err(XingshiFormalError::new(
        XingshiFormalErrorKind::BackupUnavailable,
    ))
}

fn receipt(
    disposition: BackupCreateDisposition,
    request: &BackupRequest,
    final_path: &Path,
    manifest_sha256: String,
    manifest: XingshiBackupManifest,
) -> Result<XingshiBackupReceipt, XingshiFormalError> {
    Ok(XingshiBackupReceipt {
        disposition,
        availability: XingshiBackupAvailability::LocalVerified,
        backup_id: request.backup_id.clone(),
        run_id: request.run_id.clone(),
        workspace_id: request.workspace_id.clone(),
        period_key: request.period_key.clone(),
        directory: final_path.to_str().ok_or_else(backup_integrity)?.to_owned(),
        manifest_sha256,
        manifest,
        created_at_unix_ms: request.created_at_unix_ms,
    })
}

fn load_incremental_backup_chain(
    backup_root: &Path,
    baseline: &XingshiBackupManifest,
    baseline_manifest_sha256: &str,
) -> Result<Vec<LoadedIncrementalBackupSegment>, XingshiFormalError> {
    require_plain_directory(backup_root)?;
    validate_sha256(baseline_manifest_sha256)?;
    let baseline_high_watermark = baseline.change_ledger_high_watermark;
    let mut segments = BTreeMap::new();
    for entry in fs::read_dir(backup_root).map_err(backup_io)? {
        let entry = entry.map_err(backup_io)?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(backup_integrity)?;
        if !name.starts_with("xdelta_") {
            continue;
        }
        let path = entry.path();
        // A backup root can contain chains for other workspaces/baselines.
        // Probe only the small identity envelope first.  A damaged unrelated
        // directory must not prevent recovery of this baseline, while a
        // directory that *does* identify itself as part of this chain is
        // subsequently subject to the full fail-closed verifier below.
        let Some(identity) = probe_incremental_backup_identity(backup_root, &path, name)? else {
            continue;
        };
        if identity.baseline_backup_id != baseline.backup_id
            || identity.workspace_id != baseline.workspace_id
            || identity.baseline_manifest_sha256 != baseline_manifest_sha256
            || identity.baseline_change_ledger_high_watermark != baseline_high_watermark
        {
            continue;
        }
        let loaded = load_and_verify_incremental_backup_segment(&path, name)?;
        stream_verified_incremental_changes(&loaded.directory, &loaded.manifest, |_| Ok(()))?;
        if segments
            .insert(loaded.manifest.segment_id.clone(), loaded)
            .is_some()
        {
            return Err(backup_integrity());
        }
    }
    if segments.is_empty() {
        return Ok(Vec::new());
    }

    let mut children: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut roots = Vec::new();
    for segment in segments.values() {
        match &segment.manifest.previous_segment_id {
            Some(previous) => {
                if !segments.contains_key(previous) {
                    return Err(backup_integrity());
                }
                children
                    .entry(previous.clone())
                    .or_default()
                    .push(segment.manifest.segment_id.clone());
            }
            None => roots.push(segment.manifest.segment_id.clone()),
        }
    }
    if roots.len() != 1 {
        return Err(backup_integrity());
    }
    let mut chain = Vec::with_capacity(segments.len());
    let mut visited = BTreeSet::new();
    let mut current = roots.pop().ok_or_else(backup_integrity)?;
    let mut previous_cursor = baseline_high_watermark;
    loop {
        if !visited.insert(current.clone()) {
            return Err(backup_integrity());
        }
        let segment = segments.get(&current).ok_or_else(backup_integrity)?;
        let manifest = &segment.manifest;
        if manifest.change_count == 0 {
            if manifest.first_change_seq != manifest.last_change_seq
                || manifest.last_change_seq < previous_cursor
            {
                return Err(backup_integrity());
            }
        } else if manifest.first_change_seq <= previous_cursor
            || manifest.last_change_seq < manifest.first_change_seq
        {
            return Err(backup_integrity());
        }
        previous_cursor = manifest.last_change_seq;
        chain.push(segment.clone());
        match children.get(&current) {
            None => break,
            Some(next) if next.len() == 1 => current = next[0].clone(),
            Some(_) => return Err(backup_integrity()),
        }
    }
    if visited.len() != segments.len() {
        return Err(backup_integrity());
    }
    Ok(chain)
}

/// Reads only the bounded incremental identity envelope.  This deliberately
/// does not validate a directory's complete file set or change payload: that
/// work is reserved for a segment whose manifest declares the exact baseline
/// and workspace currently being restored.  It avoids an unrelated damaged
/// chain denying recovery of a valid target chain.
fn probe_incremental_backup_identity(
    backup_root: &Path,
    directory: &Path,
    expected_segment_id: &str,
) -> Result<Option<XingshiIncrementalBackupManifest>, XingshiFormalError> {
    if validate_backup_id(expected_segment_id).is_err()
        || require_direct_child(backup_root, directory).is_err()
        || require_plain_directory(directory).is_err()
    {
        return Ok(None);
    }
    let manifest_path = directory.join("manifest.json");
    if require_plain_file_in_directory(directory, &manifest_path).is_err() {
        return Ok(None);
    }
    let bytes = match read_bounded_file(&manifest_path, MAX_XINGSHI_BACKUP_MANIFEST_BYTES) {
        Ok(bytes) => bytes,
        Err(_) => return Ok(None),
    };
    let manifest: XingshiIncrementalBackupManifest = match serde_json::from_slice(&bytes) {
        Ok(manifest) => manifest,
        Err(_) => return Ok(None),
    };
    // Require the directory/manifest identity before treating this as any
    // chain at all. The full verifier repeats and strengthens every check.
    if manifest.segment_id != expected_segment_id {
        return Ok(None);
    }
    Ok(Some(manifest))
}

#[allow(clippy::too_many_arguments)]
fn load_and_verify_incremental_backup_segment(
    directory: &Path,
    expected_segment_id: &str,
) -> Result<LoadedIncrementalBackupSegment, XingshiFormalError> {
    require_plain_directory(directory)?;
    let allowed_files = BTreeSet::from(["manifest.json", "changes.jsonl"]);
    let mut entry_count = 0_u64;
    for entry in fs::read_dir(directory).map_err(backup_io)? {
        let entry = entry.map_err(backup_io)?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(backup_integrity)?;
        let metadata = fs::symlink_metadata(entry.path()).map_err(backup_io)?;
        if !metadata.is_file()
            || metadata_is_link_or_reparse(&metadata)
            || !allowed_files.contains(name)
        {
            return Err(backup_integrity());
        }
        entry_count = entry_count.checked_add(1).ok_or_else(backup_integrity)?;
    }
    if entry_count != allowed_files.len() as u64 {
        return Err(backup_integrity());
    }
    let manifest_path = directory.join("manifest.json");
    require_plain_file_in_directory(directory, &manifest_path)?;
    let bytes = read_bounded_file(&manifest_path, MAX_XINGSHI_BACKUP_MANIFEST_BYTES)?;
    let manifest: XingshiIncrementalBackupManifest =
        serde_json::from_slice(&bytes).map_err(|_| backup_integrity())?;
    let canonical = canonical_json_bytes(&manifest)?;
    let mut expected_bytes = canonical.clone();
    expected_bytes.push(b'\n');
    if expected_bytes != bytes
        || !matches!(manifest.schema_version, 1 | XINGSHI_INCREMENTAL_BACKUP_SCHEMA_VERSION)
        || manifest.segment_id != expected_segment_id
        || validate_backup_id(&manifest.segment_id).is_err()
        || validate_identifier(&manifest.run_id).is_err()
        || validate_identifier(&manifest.workspace_id).is_err()
        || validate_identifier(&manifest.period_key).is_err()
        || validate_backup_id(&manifest.baseline_backup_id).is_err()
        || validate_sha256(&manifest.baseline_manifest_sha256).is_err()
        || validate_sha256(&manifest.changes_sha256).is_err()
        || manifest.created_at_unix_ms == 0
        || manifest.last_change_seq < manifest.first_change_seq
        || manifest.baseline_change_ledger_high_watermark > manifest.last_change_seq
        || (manifest.change_count == 0 && manifest.first_change_seq != manifest.last_change_seq)
    {
        return Err(backup_integrity());
    }
    validate_incremental_changes_layout(&manifest)?;
    Ok(LoadedIncrementalBackupSegment {
        directory: directory.to_owned(),
        manifest,
    })
}

fn stream_verified_incremental_changes(
    directory: &Path,
    manifest: &XingshiIncrementalBackupManifest,
    mut visit: impl FnMut(&XingshiIncrementalBackupChange) -> Result<(), XingshiFormalError>,
) -> Result<(), XingshiFormalError> {
    validate_incremental_changes_layout(manifest)?;
    if manifest.schema_version == XINGSHI_INCREMENTAL_BACKUP_SCHEMA_VERSION {
        return stream_verified_chunked_incremental_changes(directory, manifest, visit);
    }
    let allowed_tables = XINGSHI_FORMAL_BACKUP_TABLES;
    let changes_path = directory.join("changes.jsonl");
    require_plain_file_in_directory(directory, &changes_path)?;
    let file = File::open(&changes_path).map_err(backup_io)?;
    let mut reader = BufReader::new(file);
    let mut digest = Sha256::new();
    let mut buffer = Vec::new();
    let mut first_change_seq = None;
    let mut last_change_seq = None;
    let mut count = 0_u64;
    loop {
        buffer.clear();
        let read = read_bounded_jsonl_line(&mut reader, &mut buffer)?;
        if read == 0 {
            break;
        }
        if buffer.last() != Some(&b'\n') {
            return Err(backup_integrity());
        }
        digest.update(&buffer);
        buffer.pop();
        if buffer.is_empty() {
            return Err(backup_integrity());
        }
        let change: XingshiIncrementalBackupChange =
            serde_json::from_slice(&buffer).map_err(|_| backup_integrity())?;
        if canonical_json_bytes(&change)? != buffer
            || !allowed_tables.contains(&change.table_name.as_str())
            || !matches!(change.operation.as_str(), "insert" | "update" | "delete")
            || validate_backup_logical_key(&change.row_key).is_err()
            || !change.row.is_object()
            || change.changed_at_unix_ms == 0
            || last_change_seq.is_some_and(|previous| change.change_seq <= previous)
        {
            return Err(backup_integrity());
        }
        if first_change_seq.is_none() {
            first_change_seq = Some(change.change_seq);
        }
        last_change_seq = Some(change.change_seq);
        count = count.checked_add(1).ok_or_else(backup_integrity)?;
        visit(&change)?;
    }
    if format!("{:x}", digest.finalize()) != manifest.changes_sha256
        || count != manifest.change_count
    {
        return Err(backup_integrity());
    }
    match (first_change_seq, last_change_seq) {
        (None, None) => {
            if manifest.first_change_seq != manifest.last_change_seq {
                return Err(backup_integrity());
            }
        }
        (Some(first), Some(last)) => {
            // The segment cursor may also advance over rows owned by the
            // exporter itself, which are intentionally omitted from changes.
            if manifest.first_change_seq != first || manifest.last_change_seq < last {
                return Err(backup_integrity());
            }
        }
        _ => return Err(backup_integrity()),
    }
    Ok(())
}

fn validate_incremental_changes_layout(
    manifest: &XingshiIncrementalBackupManifest,
) -> Result<(), XingshiFormalError> {
    if manifest.schema_version == 1 {
        return if manifest.changes_layout.is_none() { Ok(()) } else { Err(backup_integrity()) };
    }
    if manifest.schema_version != XINGSHI_INCREMENTAL_BACKUP_SCHEMA_VERSION {
        return Err(backup_integrity());
    }
    let layout = manifest.changes_layout.as_ref().ok_or_else(backup_integrity)?;
    if layout.table_name != "incremental_changes" || layout.file_name != "changes.jsonl"
        || layout.sha256 != manifest.changes_sha256
        || layout.logical_row_count != manifest.change_count
        || layout.physical_entry_count < layout.logical_row_count
        || layout.first_key != (manifest.change_count > 0).then(|| format!("{:020}", manifest.first_change_seq))
        || layout.last_key.is_none() != (manifest.change_count == 0)
    {
        return Err(backup_integrity());
    }
    Ok(())
}

fn stream_verified_chunked_incremental_changes(
    directory: &Path,
    manifest: &XingshiIncrementalBackupManifest,
    mut visit: impl FnMut(&XingshiIncrementalBackupChange) -> Result<(), XingshiFormalError>,
) -> Result<(), XingshiFormalError> {
    let layout = manifest.changes_layout.as_ref().ok_or_else(backup_integrity)?;
    let mut last_change_seq = None;
    stream_verified_table(directory, layout, |envelope| {
        let change: XingshiIncrementalBackupChange = serde_json::from_value(envelope.row.clone())
            .map_err(|_| backup_integrity())?;
        if envelope.key != format!("{:020}", change.change_seq)
            || !XINGSHI_FORMAL_BACKUP_TABLES.contains(&change.table_name.as_str())
            || !matches!(change.operation.as_str(), "insert" | "update" | "delete")
            || validate_backup_logical_key(&change.row_key).is_err()
            || !change.row.is_object() || change.changed_at_unix_ms == 0
            || last_change_seq.is_some_and(|previous| change.change_seq <= previous)
            || change.change_seq > manifest.last_change_seq
        {
            return Err(backup_integrity());
        }
        last_change_seq = Some(change.change_seq);
        visit(&change)
    })?;
    Ok(())
}

fn load_and_verify_backup(
    directory: &Path,
    request: &BackupRequest,
    application_version: &str,
) -> Result<(XingshiBackupManifest, String), XingshiFormalError> {
    require_plain_directory(directory)?;
    let manifest_path = directory.join("manifest.json");
    require_direct_child(directory, &manifest_path)?;
    require_plain_file_in_directory(directory, &manifest_path)?;
    let manifest_bytes = read_bounded_file(&manifest_path, MAX_XINGSHI_BACKUP_MANIFEST_BYTES)?;
    let manifest: XingshiBackupManifest =
        serde_json::from_slice(&manifest_bytes).map_err(|_| backup_integrity())?;
    if manifest.schema_version != XINGSHI_JSONL_BACKUP_SCHEMA_VERSION {
        return Err(backup_integrity());
    }
    let table_spec_fingerprint = backup_table_spec_fingerprint_for_memory_version_sha256(
        manifest.postgres_migration_version,
    )?;
    if validate_sha256(&manifest.postgres_schema_fingerprint_sha256).is_err()
        || manifest.table_spec_fingerprint_sha256 != table_spec_fingerprint
        || manifest.backup_id != request.backup_id
        || manifest.source_run_id != request.run_id
        || manifest.workspace_id != request.workspace_id
        || manifest.period_key != request.period_key
        || manifest.period_key_semantics != XingshiBackupPeriodKeySemantics::ScheduleLabel
        || manifest.application_version != application_version
        || manifest.created_at_unix_ms != request.created_at_unix_ms
        || manifest.export_purpose != XingshiBackupExportPurpose::RecoverySnapshot
        || manifest.recovery_capability != XingshiBackupRecoveryCapability::EmptyOrReplaceWorkspace
        || manifest.nonterminal_policy
            != XingshiBackupNonterminalPolicy::ExcludeExporterRequireOthersTerminal
        || !manifest.restore_requires_offline_worker_fence
        || manifest.restore_receipt_policy
            != XingshiRestoreReceiptPolicy::TargetLocalAppendOnlyExcluded
        || manifest.backup_receipt_path_semantics
            != XingshiBackupReceiptPathSemantics::ImportedPathsAuditOnlyUnavailable
        || manifest.includes_job_queue
        || manifest.includes_host_artifacts
        || manifest.includes_restore_receipts
    {
        return Err(backup_integrity());
    }
    let mut canonical_manifest = canonical_json_bytes(&manifest)?;
    canonical_manifest.push(b'\n');
    if canonical_manifest != manifest_bytes {
        return Err(backup_integrity());
    }
    verify_manifest_files(directory, &manifest)?;
    Ok((manifest, sha256_bytes(&manifest_bytes)))
}

fn update_anchor_tail_frame(digest: &mut Sha256, bytes: &[u8]) -> Result<(), XingshiFormalError> {
    digest.update(
        u64::try_from(bytes.len())
            .map_err(|_| backup_integrity())?
            .to_be_bytes(),
    );
    digest.update(bytes);
    Ok(())
}

fn incremental_anchor_tail_sha256(
    directory: &Path,
    tables: &[XingshiBackupTableManifest],
) -> Result<(String, u64), XingshiFormalError> {
    if tables.len() > MAX_XINGSHI_BACKUP_TABLES {
        return Err(backup_integrity());
    }
    let mut digest = Sha256::new();
    digest.update(b"yichen.incremental-anchor-tail.v1\0");
    digest.update(
        u64::try_from(tables.len())
            .map_err(|_| backup_integrity())?
            .to_be_bytes(),
    );
    let mut total_page_bytes = 0_u64;
    for table in tables {
        let path = directory.join(&table.file_name);
        require_plain_file_in_directory(directory, &path)?;
        let mut file = File::open(&path).map_err(backup_io)?;
        let metadata = file.metadata().map_err(backup_io)?;
        if metadata.len() != table.byte_count {
            return Err(backup_integrity());
        }
        let page_len = table.byte_count.min(INCREMENTAL_ANCHOR_TAIL_PAGE_BYTES);
        let page_len_usize = usize::try_from(page_len).map_err(|_| backup_integrity())?;
        let mut page = vec![0_u8; page_len_usize];
        if page_len > 0 {
            file.seek(SeekFrom::End(
                -i64::try_from(page_len).map_err(|_| backup_integrity())?,
            ))
            .map_err(backup_io)?;
            file.read_exact(&mut page).map_err(backup_io)?;
        }
        update_anchor_tail_frame(&mut digest, table.table_name.as_bytes())?;
        update_anchor_tail_frame(&mut digest, table.file_name.as_bytes())?;
        digest.update(table.byte_count.to_be_bytes());
        digest.update(page_len.to_be_bytes());
        digest.update(&page);
        total_page_bytes = total_page_bytes
            .checked_add(page_len)
            .ok_or_else(backup_integrity)?;
    }
    Ok((format!("{:x}", digest.finalize()), total_page_bytes))
}

fn verify_manifest_layout(
    directory: &Path,
    manifest: &XingshiBackupManifest,
) -> Result<(), XingshiFormalError> {
    require_plain_directory(directory)?;
    let backup_specs = backup_specs_for_version(manifest.postgres_migration_version)?;
    if manifest.tables.len() != backup_specs.len()
        || backup_specs.len() > MAX_XINGSHI_BACKUP_TABLES
    {
        return Err(backup_integrity());
    }
    let allowed_files = backup_specs
        .iter()
        .map(|spec| spec.file_name)
        .chain(std::iter::once("manifest.json"))
        .collect::<BTreeSet<_>>();
    let mut entry_count = 0_usize;
    for entry in fs::read_dir(directory).map_err(backup_io)? {
        let entry = entry.map_err(backup_io)?;
        let file_type = entry.file_type().map_err(backup_io)?;
        let metadata = fs::symlink_metadata(entry.path()).map_err(backup_io)?;
        let file_name = entry.file_name();
        let file_name = file_name.to_str().ok_or_else(backup_integrity)?;
        if !file_type.is_file()
            || metadata_is_link_or_reparse(&metadata)
            || !allowed_files.contains(file_name)
        {
            return Err(backup_integrity());
        }
        entry_count = entry_count.checked_add(1).ok_or_else(backup_integrity)?;
        if entry_count > allowed_files.len() {
            return Err(backup_integrity());
        }
    }
    if entry_count != allowed_files.len() {
        return Err(backup_integrity());
    }
    let mut table_names = BTreeSet::new();
    let mut file_names = BTreeSet::new();
    for (table, spec) in manifest.tables.iter().zip(backup_specs) {
        if table.table_name != spec.table_name
            || table.file_name != spec.file_name
            || !table_names.insert(table.table_name.as_str())
            || !file_names.insert(table.file_name.as_str())
            || validate_sha256(&table.sha256).is_err()
        {
            return Err(backup_integrity());
        }
    }
    Ok(())
}

fn verify_incremental_anchor_tail(
    directory: &Path,
    manifest: &XingshiBackupManifest,
) -> Result<u64, XingshiFormalError> {
    verify_manifest_layout(directory, manifest)?;
    let (actual_sha256, page_bytes) = incremental_anchor_tail_sha256(directory, &manifest.tables)?;
    if validate_sha256(&manifest.incremental_anchor_tail_sha256).is_err()
        || actual_sha256 != manifest.incremental_anchor_tail_sha256
    {
        return Err(backup_integrity());
    }
    Ok(page_bytes)
}

fn verify_manifest_files(
    directory: &Path,
    manifest: &XingshiBackupManifest,
) -> Result<(), XingshiFormalError> {
    verify_incremental_anchor_tail(directory, manifest)?;
    for table in &manifest.tables {
        stream_verified_table(directory, table, |_| Ok(()))?;
    }
    Ok(())
}

fn read_bounded_jsonl_line(
    reader: &mut BufReader<File>,
    buffer: &mut Vec<u8>,
) -> Result<usize, XingshiFormalError> {
    let mut limited = Read::take(
        reader,
        MAX_XINGSHI_BACKUP_JSONL_LINE_BYTES
            .checked_add(1)
            .ok_or_else(backup_integrity)?,
    );
    let read = limited.read_until(b'\n', buffer).map_err(backup_io)?;
    if read as u64 > MAX_XINGSHI_BACKUP_JSONL_LINE_BYTES {
        return Err(backup_integrity());
    }
    Ok(read)
}

fn read_bounded_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>, XingshiFormalError> {
    let metadata = fs::metadata(path).map_err(backup_io)?;
    if metadata.len() > max_bytes {
        return Err(backup_integrity());
    }
    let file = File::open(path).map_err(backup_io)?;
    let mut bytes =
        Vec::with_capacity(usize::try_from(metadata.len()).map_err(|_| backup_integrity())?);
    let mut limited = file.take(max_bytes.checked_add(1).ok_or_else(backup_integrity)?);
    limited.read_to_end(&mut bytes).map_err(backup_io)?;
    if bytes.len() as u64 > max_bytes {
        return Err(backup_integrity());
    }
    Ok(bytes)
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), XingshiFormalError> {
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(backup_io)?;
    file.write_all(bytes).map_err(backup_io)?;
    file.flush().map_err(backup_io)?;
    file.sync_all().map_err(backup_io)
}

fn finish_staged_backup_file(mut file: File) -> Result<(), XingshiFormalError> {
    file.flush().map_err(backup_io)?;
    file.sync_all().map_err(backup_io)?;
    // Consuming the handle makes the close-before-directory-rename contract
    // explicit on Windows.
    drop(file);
    Ok(())
}

fn sync_directory(path: &Path) -> Result<(), XingshiFormalError> {
    require_plain_directory(path)?;
    #[cfg(windows)]
    {
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .map_err(backup_io)?;
        // Windows filesystems do not consistently support FlushFileBuffers on
        // directory handles. Opening with backup semantics and attempting the
        // flush is the strongest portable std-only durability step available.
        let _ = directory.sync_all();
        Ok(())
    }
    #[cfg(not(windows))]
    {
        File::open(path)
            .and_then(|directory| directory.sync_all())
            .map_err(backup_io)
    }
}

fn validate_absolute_clean_path(path: &Path) -> Result<(), XingshiFormalError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

fn path_exists_no_follow(path: &Path) -> Result<bool, XingshiFormalError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(backup_io(error)),
    }
}

fn checked_backup_child(
    backup_root: &Path,
    backup_id: &str,
) -> Result<PathBuf, XingshiFormalError> {
    validate_backup_id(backup_id)?;
    let path = backup_root.join(backup_id);
    require_direct_child(backup_root, &path)?;
    reject_link_or_reparse_if_present(&path)?;
    Ok(path)
}

fn validate_backup_id(value: &str) -> Result<(), XingshiFormalError> {
    validate_identifier(value)?;
    if matches!(value, "." | "..")
        || value
            .bytes()
            .any(|byte| matches!(byte, b'/' | b'\\' | b':'))
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

fn reject_link_or_reparse_if_present(path: &Path) -> Result<(), XingshiFormalError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata_is_link_or_reparse(&metadata) => Err(backup_integrity()),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(backup_io(error)),
    }
}

fn require_plain_directory(path: &Path) -> Result<(), XingshiFormalError> {
    let metadata = fs::symlink_metadata(path).map_err(backup_io)?;
    if !metadata.is_dir() || metadata_is_link_or_reparse(&metadata) {
        return Err(backup_integrity());
    }
    Ok(())
}

fn require_plain_file_in_directory(
    directory: &Path,
    path: &Path,
) -> Result<(), XingshiFormalError> {
    require_direct_child(directory, path)?;
    let metadata = fs::symlink_metadata(path).map_err(backup_io)?;
    if !metadata.is_file() || metadata_is_link_or_reparse(&metadata) {
        return Err(backup_integrity());
    }
    let canonical_directory = directory.canonicalize().map_err(backup_io)?;
    let canonical_path = path.canonicalize().map_err(backup_io)?;
    if canonical_path.parent() != Some(canonical_directory.as_path()) {
        return Err(backup_integrity());
    }
    Ok(())
}

fn metadata_is_link_or_reparse(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn require_direct_child(parent: &Path, child: &Path) -> Result<(), XingshiFormalError> {
    if child.parent() != Some(parent) {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::BackupIntegrity,
        ));
    }
    Ok(())
}

fn validate_sha256(value: &str) -> Result<(), XingshiFormalError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidRequest,
        ));
    }
    Ok(())
}

fn backup_database(error: postgres::Error) -> XingshiFormalError {
    #[cfg(test)]
    backup_audit_tests::record_current_restore_test_sql_error(&error);
    if crate::model::formal_payload_storage_error(&error)
        .is_some_and(|error| error.kind() == XingshiFormalErrorKind::StorageIntegrity)
    {
        return backup_integrity_code("xingshi.formal_backup_integrity_memory_payload_invalid");
    }
    XingshiFormalError::new(XingshiFormalErrorKind::BackupUnavailable)
}

fn emit_restore_diagnostic(
    observer: &mut Option<&mut dyn FnMut(XingshiRestoreDiagnosticEvent)>,
    stage: &'static str,
    outcome: XingshiRestoreDiagnosticOutcome,
    table_name: Option<&'static str>,
    completed_units: Option<u32>,
    total_units: Option<u32>,
) {
    if let Some(observer) = observer.as_deref_mut() {
        let event = XingshiRestoreDiagnosticEvent {
            stage,
            outcome,
            table_name,
            completed_units,
            total_units,
        };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| observer(event)));
    }
}

fn observed_restore_stage<T>(
    observer: &mut Option<&mut dyn FnMut(XingshiRestoreDiagnosticEvent)>,
    stage: &'static str,
    table_name: Option<&'static str>,
    completed_units: Option<u32>,
    total_units: Option<u32>,
    operation: impl FnOnce() -> Result<T, XingshiFormalError>,
) -> Result<T, XingshiFormalError> {
    emit_restore_diagnostic(
        observer,
        stage,
        XingshiRestoreDiagnosticOutcome::Started,
        table_name,
        completed_units,
        total_units,
    );
    match operation() {
        Ok(value) => {
            emit_restore_diagnostic(
                observer,
                stage,
                XingshiRestoreDiagnosticOutcome::Passed,
                table_name,
                completed_units,
                total_units,
            );
            Ok(value)
        }
        Err(error) => {
            emit_restore_diagnostic(
                observer,
                stage,
                XingshiRestoreDiagnosticOutcome::Failed,
                table_name,
                completed_units,
                total_units,
            );
            Err(restore_diagnostic_stage(error, stage))
        }
    }
}

fn restore_diagnostic_stage(
    error: XingshiFormalError,
    diagnostic_stage: &'static str,
) -> XingshiFormalError {
    error.at_diagnostic_stage(diagnostic_stage)
}

fn backup_io(error: std::io::Error) -> XingshiFormalError {
    let _ = error;
    XingshiFormalError::new(XingshiFormalErrorKind::BackupUnavailable)
}

fn backup_integrity() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::BackupIntegrity)
}

fn backup_integrity_code(diagnostic_code: &'static str) -> XingshiFormalError {
    XingshiFormalError::with_diagnostic_code(
        XingshiFormalErrorKind::BackupIntegrity,
        diagnostic_code,
    )
}

fn backup_integrity_stage(
    error: XingshiFormalError,
    diagnostic_code: &'static str,
) -> XingshiFormalError {
    if error.kind() == XingshiFormalErrorKind::BackupIntegrity
        && error.diagnostic_code() == "xingshi.formal.backup_integrity"
    {
        XingshiFormalError::with_diagnostic_code(
            XingshiFormalErrorKind::BackupIntegrity,
            diagnostic_code,
        )
    } else {
        error
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observed_restore_stage_reports_bounded_success_without_changing_result() {
        let mut events = Vec::new();
        let mut observer = |event: XingshiRestoreDiagnosticEvent| events.push(event);
        let mut observer = Some(&mut observer as &mut dyn FnMut(XingshiRestoreDiagnosticEvent));

        let result = observed_restore_stage(
            &mut observer,
            "restore.test",
            Some("formal_runs"),
            Some(2),
            Some(4),
            || Ok(17_u32),
        );

        assert_eq!(result.expect("operation remains successful"), 17);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].outcome, XingshiRestoreDiagnosticOutcome::Started);
        assert_eq!(events[1].outcome, XingshiRestoreDiagnosticOutcome::Passed);
        assert_eq!(events[1].table_name, Some("formal_runs"));
        assert_eq!(events[1].completed_units, Some(2));
        assert_eq!(events[1].total_units, Some(4));
    }

    #[test]
    fn observed_restore_stage_preserves_failure_contract_and_adds_stage() {
        let mut events = Vec::new();
        let mut observer = |event: XingshiRestoreDiagnosticEvent| events.push(event);
        let mut observer = Some(&mut observer as &mut dyn FnMut(XingshiRestoreDiagnosticEvent));

        let error = observed_restore_stage(
            &mut observer,
            "restore.target_schema_fingerprint",
            None,
            None,
            None,
            || Err::<(), _>(backup_integrity()),
        )
        .expect_err("operation must remain failed");

        assert_eq!(error.kind(), XingshiFormalErrorKind::BackupIntegrity);
        assert_eq!(error.diagnostic_code(), "xingshi.formal.backup_integrity");
        assert_eq!(
            error.diagnostic_stage(),
            Some("restore.target_schema_fingerprint")
        );
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].outcome, XingshiRestoreDiagnosticOutcome::Failed);
    }

    #[test]
    fn diagnostic_observer_panic_cannot_replace_business_result() {
        let mut observer = |_event: XingshiRestoreDiagnosticEvent| -> () {
            panic!("diagnostic sink failed");
        };
        let mut observer = Some(&mut observer as &mut dyn FnMut(XingshiRestoreDiagnosticEvent));

        let result =
            observed_restore_stage(&mut observer, "restore.test", None, None, None, || {
                Ok(23_u32)
            });

        assert_eq!(result.expect("observer failure is isolated"), 23);
    }

    #[test]
    fn incremental_change_table_names_normalize_only_formal_memory_month_partitions() {
        assert_eq!(
            canonical_incremental_change_table_name("formal_memory_records_202609"),
            "formal_memory_records"
        );
        for table_name in [
            "formal_memory_records",
            "formal_memory_records_202600",
            "formal_memory_records_202613",
            "formal_memory_records_20269",
            "formal_memory_records_202609_extra",
            "other_records_202609",
        ] {
            assert_eq!(
                canonical_incremental_change_table_name(table_name),
                table_name
            );
        }
    }

    #[test]
    fn incremental_backup_stage_preserves_kind_and_adds_safe_location() {
        let staged = backup_integrity_stage(
            backup_integrity(),
            "xingshi.formal_backup_integrity_anchor_invalid",
        );
        assert_eq!(staged.kind(), XingshiFormalErrorKind::BackupIntegrity);
        assert_eq!(
            staged.diagnostic_code(),
            "xingshi.formal_backup_integrity_anchor_invalid"
        );

        let unavailable = XingshiFormalError::new(XingshiFormalErrorKind::BackupUnavailable);
        let preserved = backup_integrity_stage(
            unavailable,
            "xingshi.formal_backup_integrity_anchor_invalid",
        );
        assert_eq!(preserved.kind(), XingshiFormalErrorKind::BackupUnavailable);
        assert_eq!(
            preserved.diagnostic_code(),
            "xingshi.formal.backup_unavailable"
        );

        let precise = backup_integrity_code("xingshi.formal_backup_integrity_change_row_too_large");
        let preserved = backup_integrity_stage(
            precise,
            "xingshi.formal_backup_integrity_segment_append_failed",
        );
        assert_eq!(preserved.kind(), XingshiFormalErrorKind::BackupIntegrity);
        assert_eq!(
            preserved.diagnostic_code(),
            "xingshi.formal_backup_integrity_change_row_too_large"
        );
    }

    #[test]
    fn staged_backup_file_is_closed_before_directory_publish() {
        let parent = std::env::temp_dir().join(format!(
            "yichen-xingshi-backup-publish-{}-{}",
            std::process::id(),
            BACKUP_ATTEMPT_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let staging = parent.join("staging");
        let published = parent.join("published");
        fs::create_dir_all(&staging).expect("create staging directory");
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(staging.join("changes.jsonl"))
            .expect("create staged changes file");

        finish_staged_backup_file(file).expect("close staged changes file");
        fs::rename(&staging, &published).expect("publish staged directory");

        fs::remove_dir_all(parent).expect("remove publish fixture");
    }

    fn empty_backup_fixture(label: &str) -> (PathBuf, XingshiBackupManifest) {
        let directory = std::env::temp_dir().join(format!(
            "yichen-xingshi-backup-{label}-{}-{}",
            std::process::id(),
            BACKUP_ATTEMPT_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).expect("create backup fixture directory");
        let tables = current_backup_specs()
            .expect("current fixture backup format")
            .into_iter()
            .map(|spec| {
                File::create(directory.join(spec.file_name)).expect("create backup table file");
                XingshiBackupTableManifest {
                    table_name: spec.table_name.to_owned(),
                    file_name: spec.file_name.to_owned(),
                    logical_row_count: 0,
                    physical_entry_count: 0,
                    byte_count: 0,
                    sha256: sha256_bytes(&[]),
                    first_key: None,
                    last_key: None,
                }
            })
            .collect::<Vec<_>>();
        let (incremental_anchor_tail_sha256, _) =
            incremental_anchor_tail_sha256(&directory, &tables)
                .expect("fixture incremental anchor tail");
        let manifest = XingshiBackupManifest {
            schema_version: XINGSHI_JSONL_BACKUP_SCHEMA_VERSION,
            postgres_migration_version: XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION,
            postgres_schema_fingerprint_sha256: "a".repeat(64),
            table_spec_fingerprint_sha256: current_backup_table_spec_fingerprint_sha256()
                .expect("table spec fingerprint"),
            backup_id: "backup-test".to_owned(),
            source_run_id: "backup-run-test".to_owned(),
            workspace_id: "workspace-test".to_owned(),
            period_key: "2026-07".to_owned(),
            period_key_semantics: XingshiBackupPeriodKeySemantics::ScheduleLabel,
            application_version: "test".to_owned(),
            created_at_unix_ms: 1,
            export_purpose: XingshiBackupExportPurpose::RecoverySnapshot,
            recovery_capability: XingshiBackupRecoveryCapability::EmptyOrReplaceWorkspace,
            nonterminal_policy:
                XingshiBackupNonterminalPolicy::ExcludeExporterRequireOthersTerminal,
            restore_requires_offline_worker_fence: true,
            restore_receipt_policy: XingshiRestoreReceiptPolicy::TargetLocalAppendOnlyExcluded,
            backup_receipt_path_semantics:
                XingshiBackupReceiptPathSemantics::ImportedPathsAuditOnlyUnavailable,
            includes_job_queue: false,
            includes_host_artifacts: false,
            includes_restore_receipts: false,
            change_ledger_high_watermark: 0,
            incremental_anchor_tail_sha256,
            tables,
        };
        let mut manifest_bytes = canonical_json_bytes(&manifest).expect("encode fixture manifest");
        manifest_bytes.push(b'\n');
        fs::write(directory.join("manifest.json"), manifest_bytes).expect("write fixture manifest");
        (directory, manifest)
    }

    fn fixture_request(manifest: &XingshiBackupManifest) -> BackupRequest {
        BackupRequest {
            backup_id: manifest.backup_id.clone(),
            run_id: manifest.source_run_id.clone(),
            workspace_id: manifest.workspace_id.clone(),
            period_key: manifest.period_key.clone(),
            created_at_unix_ms: manifest.created_at_unix_ms,
        }
    }

    #[test]
    fn incremental_restore_ignores_damaged_unrelated_chain_before_verification() {
        let (root, baseline) = empty_backup_fixture("incremental-target-with-damaged-unrelated");
        let baseline_sha256 =
            sha256_bytes(&canonical_json_bytes(&baseline).expect("canonical baseline manifest"));
        let target_id = format!("xdelta_{}", "a".repeat(64));
        let target_directory = root.join(&target_id);
        fs::create_dir(&target_directory).expect("create target segment directory");
        let empty_changes = Vec::new();
        fs::write(target_directory.join("changes.jsonl"), &empty_changes)
            .expect("write target changes");
        let target_manifest = XingshiIncrementalBackupManifest {
            schema_version: 1,
            segment_id: target_id.clone(),
            workspace_id: baseline.workspace_id.clone(),
            run_id: "incremental-run".to_owned(),
            period_key: baseline.period_key.clone(),
            baseline_backup_id: baseline.backup_id.clone(),
            baseline_manifest_sha256: baseline_sha256.clone(),
            baseline_change_ledger_high_watermark: 0,
            previous_segment_id: None,
            first_change_seq: 0,
            last_change_seq: 0,
            change_count: 0,
            changes_sha256: sha256_bytes(&empty_changes),
            created_at_unix_ms: 2,
            changes_layout: None,
        };
        let mut target_manifest_bytes =
            canonical_json_bytes(&target_manifest).expect("canonical target segment manifest");
        target_manifest_bytes.push(b'\n');
        fs::write(
            target_directory.join("manifest.json"),
            target_manifest_bytes,
        )
        .expect("write target segment manifest");

        // This has a valid-looking segment directory name but no identity
        // envelope and no changes payload. It must not be fully verified when
        // restoring the baseline above.
        fs::create_dir(root.join("xdelta_unrelated_damaged"))
            .expect("create unrelated damaged segment directory");

        let chain = load_incremental_backup_chain(&root, &baseline, &baseline_sha256)
            .expect("valid target chain must survive unrelated damaged directory");
        assert_eq!(chain.len(), 1);
        assert_eq!(chain[0].manifest.segment_id, target_id);
        fs::remove_dir_all(root).expect("remove backup fixture");
    }

    fn encoded_inline_entry(logical_key: &str, row: &serde_json::Value) -> Vec<u8> {
        let row_bytes = canonical_value_bytes(row).expect("canonical test row");
        let row_sha256 = sha256_bytes(&row_bytes);
        let entry_key = backup_row_entry_key(logical_key);
        let entry = BackupJsonlEntryRef::Row {
            entry_key: &entry_key,
            logical_key,
            row_sha256: &row_sha256,
            row,
        };
        let mut line = canonical_json_bytes(&entry).expect("encode inline backup entry");
        line.push(b'\n');
        line
    }

    fn encoded_chunk_entries(logical_key: &str, row: &serde_json::Value) -> Vec<Vec<u8>> {
        let row_bytes = canonical_value_bytes(row).expect("canonical chunked test row");
        assert!(row_bytes.len() > MAX_XINGSHI_BACKUP_INLINE_ROW_BYTES);
        let row_sha256 = sha256_bytes(&row_bytes);
        let chunk_count = u32::try_from(row_bytes.len().div_ceil(XINGSHI_BACKUP_CHUNK_BYTES))
            .expect("test chunk count");
        row_bytes
            .chunks(XINGSHI_BACKUP_CHUNK_BYTES)
            .enumerate()
            .map(|(ordinal, chunk)| {
                let chunk_ordinal = u32::try_from(ordinal).expect("test chunk ordinal");
                let entry_key = backup_chunk_entry_key(logical_key, chunk_ordinal);
                let chunk_sha256 = sha256_bytes(chunk);
                let row_bytes_base64 = BASE64_STANDARD.encode(chunk);
                let entry = BackupJsonlEntryRef::RowChunk {
                    entry_key: &entry_key,
                    logical_key,
                    chunk_ordinal,
                    chunk_count,
                    row_byte_count: row_bytes.len() as u64,
                    row_sha256: &row_sha256,
                    chunk_sha256: &chunk_sha256,
                    row_bytes_base64: &row_bytes_base64,
                };
                let mut line = canonical_json_bytes(&entry).expect("encode chunk backup entry");
                line.push(b'\n');
                line
            })
            .collect()
    }

    fn install_table_entries(
        directory: &Path,
        table: &mut XingshiBackupTableManifest,
        entries: &[Vec<u8>],
        logical_row_count: u64,
        first_key: Option<&str>,
        last_key: Option<&str>,
    ) {
        let bytes = entries.concat();
        fs::write(directory.join(&table.file_name), &bytes).expect("write backup entries");
        table.logical_row_count = logical_row_count;
        table.physical_entry_count =
            u64::try_from(entries.len()).expect("physical test entry count");
        table.byte_count = bytes.len() as u64;
        table.sha256 = sha256_bytes(&bytes);
        table.first_key = first_key.map(str::to_owned);
        table.last_key = last_key.map(str::to_owned);
    }

    fn refresh_fixture_anchor_tail(directory: &Path, manifest: &mut XingshiBackupManifest) {
        manifest.incremental_anchor_tail_sha256 =
            incremental_anchor_tail_sha256(directory, &manifest.tables)
                .expect("refresh fixture anchor tail")
                .0;
    }

    fn rewrite_entry(
        line: &[u8],
        mutate: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
    ) -> Vec<u8> {
        let mut value: serde_json::Value =
            serde_json::from_slice(&line[..line.len() - 1]).expect("decode backup entry");
        mutate(value.as_object_mut().expect("backup entry object"));
        let mut rewritten = canonical_value_bytes(&value).expect("rewrite backup entry");
        rewritten.push(b'\n');
        rewritten
    }

    #[test]
    fn backup_allowlist_covers_durable_formal_memory_and_excludes_rebuildable_indexes() {
        assert_eq!(
            current_backup_specs().expect("current specs").len(),
            XINGSHI_FORMAL_BACKUP_TABLES.len()
        );
        assert_eq!(MAX_XINGSHI_BACKUP_TABLES, XINGSHI_FORMAL_BACKUP_TABLES.len());
        for table in [
            "formal_memory_records",
            "formal_memory_history_heads",
            "formal_memory_migration_candidates",
            "formal_memory_migration_sources",
            "temporary_knowledge_records",
            "social_organizations",
            "social_organization_memberships",
            "relationship_person_identity_registry",
            "business_mutation_receipts",
            "organizer_period_progress",
            "formal_memory_identity_registry",
            "formal_memory_identity_aliases",
            "formal_memory_local_date_ordinals",
            "formal_memory_source_receipts",
            "formal_memory_organizer_inputs",
            "formal_memory_revisions",
            "beichen_governance.installation_root_binding",
            "beichen_governance.governance_state",
            "beichen_governance.permission_groups",
            "beichen_governance.external_core_admins",
            "beichen_governance.governance_proposals",
            "beichen_governance.governance_proposal_voters",
            "beichen_governance.governance_votes",
            "beichen_governance.consumed_reauth_receipts",
            "beichen_governance.governance_apply_receipts",
        ] {
            assert!(XINGSHI_FORMAL_BACKUP_TABLES.contains(&table));
        }
        assert!(!XINGSHI_FORMAL_BACKUP_TABLES.contains(&"cognition_fast_map"));
        assert!(!XINGSHI_FORMAL_BACKUP_TABLES.contains(&"cognition_query_plans"));
        assert!(!XINGSHI_FORMAL_BACKUP_TABLES.contains(&"cognition_related_inputs"));
        assert!(!XINGSHI_FORMAL_BACKUP_TABLES.contains(&"system_log_entries"));
        assert!(!XINGSHI_FORMAL_BACKUP_TABLES.contains(&"relationship_person_edges"));
        assert!(!XINGSHI_FORMAL_BACKUP_TABLES.contains(&"relationship_account_bindings"));
        assert!(!XINGSHI_FORMAL_BACKUP_TABLES.contains(&"backup_change_ledger"));
        assert!(!XINGSHI_FORMAL_BACKUP_TABLES.contains(&"organizer_write_leases"));
        assert_eq!(
            backup_relation_name("beichen_governance.governance_votes")
                .expect("qualified governance relation"),
            "beichen_governance.governance_votes"
        );
    }

    #[test]
    fn manifest_members_are_deleted_through_their_workspace_owned_parent() {
        let spec = current_backup_specs()
            .expect("current specs")
            .into_iter()
            .find(|spec| spec.table_name == "formal_run_input_manifest_members")
            .expect("manifest member spec");
        let query = workspace_delete_query(spec).expect("workspace delete query");
        assert!(query.contains("formal_run_input_manifest_members"));
        assert!(query.contains("formal_run_input_manifests"));
        assert!(query.contains("WHERE workspace_id = $1"));
        assert!(!query.contains("manifest_members WHERE workspace_id"));
    }

    #[test]
    fn numeric_source_sequences_are_ordered_by_the_serialized_backup_key() {
        for table_name in [
            "formal_run_input_manifest_members",
            "formal_run_input_consumptions",
        ] {
            let spec = BACKUP_SPECS
                .iter()
                .find(|spec| spec.table_name == table_name)
                .expect("source progress backup spec");
            let order_by = spec
                .query
                .rsplit_once("ORDER BY")
                .expect("source progress key order")
                .1;
            assert!(order_by.contains("jsonb_build_array"));
            assert!(order_by.contains("::text"));
        }
    }

    fn row_restore_request_for(
        table_name: &str,
        target_key: serde_json::Value,
    ) -> XingshiRowRestoreRequest {
        XingshiRowRestoreRequest {
            restore_attempt_id: "row-restore-attempt".to_owned(),
            backup: BackupRequest {
                backup_id: "backup-test".to_owned(),
                run_id: "backup-run-test".to_owned(),
                workspace_id: "workspace-test".to_owned(),
                period_key: "2026-07".to_owned(),
                created_at_unix_ms: 1,
            },
            table_name: table_name.to_owned(),
            target_key,
            expected_current: XingshiRowRestoreExpectedCurrent::Absent,
            restored_at_unix_ms: 2,
        }
    }

    #[test]
    fn row_restore_request_is_fixed_to_a_canonical_authoritative_target() {
        let target_key = serde_json::json!({
            "workspace_id": "workspace-test",
            "record_id": "event-test",
        });
        let request = row_restore_request_for("event_records", target_key.clone());
        request.validate().expect("fixed row restore request");
        let metadata = RestoreTableMetadata {
            primary_key_columns: vec!["workspace_id".to_owned(), "record_id".to_owned()],
            columns: vec!["workspace_id".to_owned(), "record_id".to_owned()],
            mutable_columns: Vec::new(),
        };
        validate_row_restore_target_key(&request, &metadata)
            .expect("declared key must match the typed primary key");
        let encoded = serde_json::to_value(&request).expect("serialize current request");
        assert!(encoded.get("expected_manifest_sha256").is_none());
        assert!(encoded.get("target_key_sha256").is_none());
        assert_eq!(encoded["expected_current"],serde_json::json!({"kind":"absent"}));

        let mut extra_key = row_restore_request_for(
            "event_records",
            serde_json::json!({
                "workspace_id": "workspace-test",
                "record_id": "event-test",
                "unexpected": "nope",
            }),
        );
        extra_key
            .validate()
            .expect("request-level canonical JSON is valid");
        assert_eq!(
            validate_row_restore_target_key(&extra_key, &metadata)
                .expect_err("unknown primary-key field must fail")
                .kind(),
            XingshiFormalErrorKind::InvalidRequest
        );
        extra_key.table_name = "system_log_entries".to_owned();
        assert_eq!(
            extra_key
                .validate()
                .expect_err("excluded telemetry is not an authority target")
                .kind(),
            XingshiFormalErrorKind::InvalidRequest
        );
    }

    #[test]
    fn restore_rows_accept_only_the_current_database_shape() {
        let metadata = RestoreTableMetadata {
            primary_key_columns: vec!["workspace_id".to_owned(), "record_id".to_owned()],
            columns: vec![
                "workspace_id".to_owned(),
                "record_id".to_owned(),
                "notes".to_owned(),
                "score".to_owned(),
            ],
            mutable_columns: vec!["notes".to_owned(), "score".to_owned()],
        };
        assert!(
            validate_current_restore_row_shape(
                &metadata,
                &serde_json::json!({
                    "workspace_id": "workspace-test",
                    "record_id": "event-test",
                    "notes": null,
                    "score": null,
                }),
            )
            .is_ok()
        );
        for invalid in [
            serde_json::json!({
                "workspace_id": "workspace-test",
                "record_id": "event-test",
                "notes": null,
            }),
            serde_json::json!({
                "workspace_id": "workspace-test",
                "record_id": "event-test",
                "notes": null,
                "score": null,
                "unexpected_field": {},
            }),
        ] {
            assert_eq!(
                validate_current_restore_row_shape(&metadata, &invalid)
                    .expect_err("missing or obsolete fields must be rejected")
                    .kind(),
                XingshiFormalErrorKind::BackupIntegrity
            );
        }
    }

    #[test]
    fn row_restore_routes_only_known_derived_projections_to_rebuild() {
        assert_eq!(
            row_restore_table_policy("event_records"),
            Some(RowRestoreTablePolicy::Authoritative)
        );
        for table_name in [
            "cognition_fast_map",
            "relationship_account_bindings",
            "relationship_person_edges",
        ] {
            assert_eq!(
                row_restore_table_policy(table_name),
                Some(RowRestoreTablePolicy::RebuildRequired)
            );
        }
        assert_eq!(row_restore_table_policy("restore_row_errors"), None);
        assert_eq!(row_restore_table_policy("system_log_entries"), None);
    }

    #[test]
    fn row_restore_finds_only_one_verified_canonical_target_row() {
        let (directory, mut manifest) = empty_backup_fixture("row-restore-target");
        let table = manifest
            .tables
            .iter_mut()
            .find(|table| table.table_name == "event_records")
            .expect("event table manifest");
        let first = serde_json::json!({
            "workspace_id": "workspace-test",
            "record_id": "event-a",
            "payload": "first",
        });
        let second = serde_json::json!({
            "workspace_id": "workspace-test",
            "record_id": "event-b",
            "payload": "second",
        });
        let entries = [
            encoded_inline_entry("event-a", &first),
            encoded_inline_entry("event-b", &second),
        ];
        install_table_entries(
            &directory,
            table,
            &entries,
            2,
            Some("event-a"),
            Some("event-b"),
        );
        let metadata = RestoreTableMetadata {
            primary_key_columns: vec!["workspace_id".to_owned(), "record_id".to_owned()],
            columns: vec![
                "workspace_id".to_owned(),
                "record_id".to_owned(),
                "payload".to_owned(),
            ],
            mutable_columns: Vec::new(),
        };
        let target = serde_json::json!({
            "workspace_id": "workspace-test",
            "record_id": "event-b",
        });
        let found = find_verified_backup_row(&directory, table, &metadata, &target)
            .expect("verified exact lookup")
            .expect("target row");
        assert_eq!(found.source_row_key, "event-b");
        assert_eq!(found.row, second);

        let missing_target = serde_json::json!({
            "workspace_id": "workspace-test",
            "record_id": "event-missing",
        });
        assert!(
            find_verified_backup_row(&directory, table, &metadata, &missing_target)
                .expect("verified missing lookup")
                .is_none()
        );

        let duplicate_entries = [
            encoded_inline_entry("event-a", &first),
            encoded_inline_entry("event-b", &first),
        ];
        install_table_entries(
            &directory,
            table,
            &duplicate_entries,
            2,
            Some("event-a"),
            Some("event-b"),
        );
        let duplicate_target = serde_json::json!({
            "workspace_id": "workspace-test",
            "record_id": "event-a",
        });
        assert_eq!(
            find_verified_backup_row(&directory, table, &metadata, &duplicate_target)
                .expect_err("duplicate logical primary target must fail closed")
                .kind(),
            XingshiFormalErrorKind::BackupIntegrity
        );
        fs::remove_dir_all(directory).expect("remove backup fixture");
    }

    #[test]
    fn jsonl_manifest_freezes_the_recovery_boundary() {
        let (directory, manifest) = empty_backup_fixture("recovery-boundary");
        assert_eq!(manifest.schema_version, XINGSHI_JSONL_BACKUP_SCHEMA_VERSION);
        assert_eq!(
            manifest.postgres_migration_version,
            XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION
        );
        assert_eq!(
            manifest.table_spec_fingerprint_sha256,
            current_backup_table_spec_fingerprint_sha256().expect("table spec fingerprint")
        );
        assert_eq!(
            manifest.export_purpose,
            XingshiBackupExportPurpose::RecoverySnapshot
        );
        assert_eq!(
            manifest.recovery_capability,
            XingshiBackupRecoveryCapability::EmptyOrReplaceWorkspace
        );
        assert_eq!(
            manifest.period_key_semantics,
            XingshiBackupPeriodKeySemantics::ScheduleLabel
        );
        assert!(!manifest.includes_job_queue);
        assert!(!manifest.includes_host_artifacts);
        assert!(!manifest.includes_restore_receipts);
        assert_eq!(manifest.change_ledger_high_watermark, 0);
        assert!(manifest.restore_requires_offline_worker_fence);
        assert_eq!(
            manifest.restore_receipt_policy,
            XingshiRestoreReceiptPolicy::TargetLocalAppendOnlyExcluded
        );
        assert_eq!(
            manifest.backup_receipt_path_semantics,
            XingshiBackupReceiptPathSemantics::ImportedPathsAuditOnlyUnavailable
        );
        assert_eq!(
            manifest.nonterminal_policy,
            XingshiBackupNonterminalPolicy::ExcludeExporterRequireOthersTerminal
        );
        fs::remove_dir_all(directory).expect("remove backup fixture");
    }

    #[test]
    fn verifier_requires_exact_spec_order_and_file_mapping() {
        let (directory, mut manifest) = empty_backup_fixture("mapping");
        assert!(verify_manifest_files(&directory, &manifest).is_ok());

        let omitted = manifest.tables.pop().expect("current inventory is nonempty");
        assert!(verify_manifest_files(&directory, &manifest).is_err());
        manifest.tables.push(omitted);

        manifest.tables.push(manifest.tables[0].clone());
        assert!(incremental_anchor_tail_sha256(&directory, &manifest.tables).is_err());
        assert!(verify_manifest_files(&directory, &manifest).is_err());
        manifest.tables.pop();
        assert!(verify_manifest_files(&directory, &manifest).is_ok());

        manifest.tables.swap(0, 1);
        assert!(verify_manifest_files(&directory, &manifest).is_err());
        manifest.tables.swap(0, 1);

        manifest.tables[1].file_name = manifest.tables[0].file_name.clone();
        assert!(verify_manifest_files(&directory, &manifest).is_err());
        fs::remove_dir_all(directory).expect("remove backup fixture");
    }

    #[test]
    fn incremental_anchor_tail_is_bounded_and_defers_old_page_damage_to_full_verify() {
        let (directory, mut manifest) = empty_backup_fixture("bounded-anchor-tail");
        assert_eq!(manifest.tables.len(), MAX_XINGSHI_BACKUP_TABLES);
        let logical_key = "large-anchor-row";
        let row = serde_json::json!({"payload": "x".repeat(3 * INCREMENTAL_ANCHOR_TAIL_PAGE_BYTES as usize)});
        let entry = encoded_inline_entry(logical_key, &row);
        install_table_entries(
            &directory,
            &mut manifest.tables[0],
            std::slice::from_ref(&entry),
            1,
            Some(logical_key),
            Some(logical_key),
        );
        refresh_fixture_anchor_tail(&directory, &mut manifest);
        let expected_page_bytes = manifest
            .tables
            .iter()
            .map(|table| table.byte_count.min(INCREMENTAL_ANCHOR_TAIL_PAGE_BYTES))
            .sum::<u64>();
        assert_eq!(
            verify_incremental_anchor_tail(&directory, &manifest)
                .expect("current anchor tail must verify"),
            expected_page_bytes
        );
        assert!(
            expected_page_bytes
                <= u64::try_from(MAX_XINGSHI_BACKUP_TABLES).expect("table cap")
                    * INCREMENTAL_ANCHOR_TAIL_PAGE_BYTES
        );
        assert!(verify_manifest_files(&directory, &manifest).is_ok());

        let table_path = directory.join(&manifest.tables[0].file_name);
        let payload_marker = b"\"payload\":\"";
        let payload_offset = entry
            .windows(payload_marker.len())
            .position(|window| window == payload_marker)
            .expect("payload marker")
            + payload_marker.len();
        assert!(
            payload_offset + (INCREMENTAL_ANCHOR_TAIL_PAGE_BYTES as usize) < entry.len(),
            "the modified byte must be outside the bounded tail"
        );
        let mut middle_damaged = entry.clone();
        middle_damaged[payload_offset] = b'y';
        fs::write(&table_path, &middle_damaged).expect("write old-page damage");
        assert!(
            verify_incremental_anchor_tail(&directory, &manifest).is_ok(),
            "bounded append check must not claim to have scanned old pages"
        );
        assert!(
            verify_manifest_files(&directory, &manifest).is_err(),
            "full restore verification must still reject old-page damage"
        );

        fs::write(&table_path, &entry).expect("restore full table fixture");
        let mut tail_damaged = entry.clone();
        let last = tail_damaged.last_mut().expect("nonempty backup entry");
        *last ^= 1;
        fs::write(&table_path, &tail_damaged).expect("write tail damage");
        assert!(verify_incremental_anchor_tail(&directory, &manifest).is_err());

        fs::write(&table_path, &entry).expect("restore table before truncation");
        OpenOptions::new()
            .write(true)
            .open(&table_path)
            .expect("open table for truncation")
            .set_len(u64::try_from(entry.len() - 1).expect("truncated length"))
            .expect("truncate table");
        assert!(verify_incremental_anchor_tail(&directory, &manifest).is_err());

        fs::write(&table_path, &entry).expect("restore table before extra file");
        fs::write(directory.join("unexpected.jsonl"), b"unexpected")
            .expect("write unexpected backup file");
        assert!(verify_incremental_anchor_tail(&directory, &manifest).is_err());
        fs::remove_dir_all(directory).expect("remove backup fixture");
    }

    #[test]
    fn verifier_recomputes_jsonl_key_bounds_while_streaming() {
        let (directory, mut manifest) = empty_backup_fixture("keys");
        let entries = [
            encoded_inline_entry("first", &serde_json::json!({"value": 1})),
            encoded_inline_entry("last", &serde_json::json!({"value": 2})),
        ];
        install_table_entries(
            &directory,
            &mut manifest.tables[0],
            &entries,
            2,
            Some("first"),
            Some("last"),
        );
        refresh_fixture_anchor_tail(&directory, &mut manifest);
        assert!(verify_manifest_files(&directory, &manifest).is_ok());

        manifest.tables[0].last_key = Some("tampered".to_owned());
        assert!(verify_manifest_files(&directory, &manifest).is_err());
        fs::remove_dir_all(directory).expect("remove backup fixture");
    }

    #[test]
    fn current_chunked_rows_verify_chunk_and_whole_row_hashes_and_order() {
        let (directory, mut manifest) = empty_backup_fixture("chunked-current");
        let logical_key = "chunked-row";
        let row = serde_json::json!({
            "payload": "x".repeat(MAX_XINGSHI_BACKUP_INLINE_ROW_BYTES + 1024)
        });
        let entries = encoded_chunk_entries(logical_key, &row);
        assert!(entries.len() > 1);
        install_table_entries(
            &directory,
            &mut manifest.tables[0],
            &entries,
            1,
            Some(logical_key),
            Some(logical_key),
        );
        refresh_fixture_anchor_tail(&directory, &mut manifest);
        assert!(verify_manifest_files(&directory, &manifest).is_ok());
        let mut restored = None;
        assert_eq!(
            stream_verified_table(&directory, &manifest.tables[0], |envelope| {
                restored = Some(envelope.row.clone());
                Ok(())
            })
            .expect("stream valid chunked row"),
            1
        );
        assert_eq!(restored, Some(row));
        assert_eq!(manifest.tables[0].logical_row_count, 1);
        assert_eq!(
            manifest.tables[0].physical_entry_count,
            u64::try_from(entries.len()).expect("entry count")
        );

        let mut corrupted_chunk = entries.clone();
        corrupted_chunk[0] = rewrite_entry(&corrupted_chunk[0], |entry| {
            let encoded = entry
                .get_mut("row_bytes_base64")
                .and_then(|value| value.as_str())
                .expect("chunk base64")
                .to_owned();
            let mut changed = encoded;
            let replacement = if changed.starts_with('A') { "B" } else { "A" };
            changed.replace_range(0..1, replacement);
            entry.insert(
                "row_bytes_base64".to_owned(),
                serde_json::Value::String(changed),
            );
        });
        install_table_entries(
            &directory,
            &mut manifest.tables[0],
            &corrupted_chunk,
            1,
            Some(logical_key),
            Some(logical_key),
        );
        assert!(
            verify_manifest_files(&directory, &manifest).is_err(),
            "a file-level-consistent chunk payload with a stale chunk SHA must fail"
        );

        let wrong_row_sha = "0".repeat(64);
        let corrupted_whole_row = entries
            .iter()
            .map(|line| {
                rewrite_entry(line, |entry| {
                    entry.insert(
                        "row_sha256".to_owned(),
                        serde_json::Value::String(wrong_row_sha.clone()),
                    );
                })
            })
            .collect::<Vec<_>>();
        install_table_entries(
            &directory,
            &mut manifest.tables[0],
            &corrupted_whole_row,
            1,
            Some(logical_key),
            Some(logical_key),
        );
        assert!(
            verify_manifest_files(&directory, &manifest).is_err(),
            "individually valid chunks with a false whole-row SHA must fail"
        );

        let mut reordered = entries;
        reordered.swap(0, 1);
        install_table_entries(
            &directory,
            &mut manifest.tables[0],
            &reordered,
            1,
            Some(logical_key),
            Some(logical_key),
        );
        assert!(
            verify_manifest_files(&directory, &manifest).is_err(),
            "chunk ordinals must be contiguous and ordered"
        );
        fs::remove_dir_all(directory).expect("remove backup fixture");
    }

    #[test]
    fn loader_rejects_every_non_current_recovery_snapshot_version() {
        let (directory, mut manifest) = empty_backup_fixture("non-current-version");
        let request = fixture_request(&manifest);
        for schema_version in [0, 1, 5, 9, 10] {
            manifest.schema_version = schema_version;
            let mut manifest_bytes = canonical_json_bytes(&manifest).expect("encode manifest");
            manifest_bytes.push(b'\n');
            fs::write(directory.join("manifest.json"), manifest_bytes)
                .expect("write non-current manifest");
            assert_eq!(
                load_and_verify_backup(&directory, &request, "test")
                    .expect_err("every non-current snapshot must fail closed")
                    .kind(),
                XingshiFormalErrorKind::BackupIntegrity,
                "schema version {schema_version} was unexpectedly accepted"
            );
        }
        fs::remove_dir_all(directory).expect("remove backup fixture");
    }

    #[test]
    fn backup_receipt_export_is_portable_and_unavailable_by_default() {
        let source = r"I:\old-root\backups\backup-1";
        let mut row = serde_json::json!({
            "backup_directory": source,
            "availability": "local_verified",
            "source_backup_directory": null
        });
        make_backup_receipt_portable(&mut row).expect("portable receipt");
        assert_eq!(row["backup_directory"], "");
        assert_eq!(row["availability"], "imported_unavailable");
        assert_eq!(row["source_backup_directory"], source);

        make_backup_receipt_portable(&mut row).expect("portable transform is idempotent");
        assert_eq!(row["backup_directory"], "");
        assert_eq!(row["source_backup_directory"], source);
    }

    #[test]
    fn composite_backup_keys_use_structured_json_arrays() {
        for table in [
            "formal_runs",
            "formal_period_heads",
            "formal_steps",
            "formal_barriers",
            "organizer_plan_run_bindings",
        ] {
            let spec = BACKUP_SPECS
                .iter()
                .find(|spec| spec.table_name == table)
                .expect("composite-key table spec");
            assert!(spec.query.contains("jsonb_build_array"));
        }
        let current = current_backup_specs()
            .expect("current specs")
            .into_iter()
            .find(|spec| spec.table_name == "organizer_plan_run_bindings")
            .expect("current organizer binding spec");
        assert!(current.query.contains("data.claim_lease_id"));
        assert!(
            current
                .query
                .contains("ORDER BY binding.plan_id, binding.claim_lease_id")
        );
    }

    #[test]
    fn backup_id_path_cannot_escape_the_trusted_root() {
        let root = std::env::temp_dir().join("xingshi-trusted-backup-root");
        for invalid in [
            ".",
            "..",
            "../escape",
            r"..\escape",
            "nested/backup",
            r"nested\backup",
            r"C:\escape",
        ] {
            assert!(checked_backup_child(&root, invalid).is_err());
        }
    }

    #[test]
    fn jsonl_reader_rejects_an_overlong_line_without_unbounded_growth() {
        let (directory, manifest) = empty_backup_fixture("overlong-jsonl");
        let table = &manifest.tables[0];
        let path = directory.join(&table.file_name);
        let mut file = File::create(&path).expect("open overlong row");
        let chunk = vec![b'x'; 64 * 1024];
        let mut remaining = MAX_XINGSHI_BACKUP_JSONL_LINE_BYTES + 1;
        while remaining > 0 {
            let count = usize::try_from(remaining.min(chunk.len() as u64)).expect("chunk length");
            file.write_all(&chunk[..count]).expect("write overlong row");
            remaining -= count as u64;
        }
        file.sync_all().expect("sync overlong row");
        let mut reader = BufReader::new(File::open(path).expect("read overlong row"));
        let mut buffer = Vec::new();
        assert!(read_bounded_jsonl_line(&mut reader, &mut buffer).is_err());
        assert_eq!(buffer.len() as u64, MAX_XINGSHI_BACKUP_JSONL_LINE_BYTES + 1);
        fs::remove_dir_all(directory).expect("remove backup fixture");
    }

    #[test]
    fn manifest_reader_rejects_oversized_input() {
        let (directory, _manifest) = empty_backup_fixture("overlong-manifest");
        let path = directory.join("manifest.json");
        let file = OpenOptions::new()
            .write(true)
            .open(&path)
            .expect("open fixture manifest");
        file.set_len(MAX_XINGSHI_BACKUP_MANIFEST_BYTES + 1)
            .expect("extend manifest");
        assert!(read_bounded_file(&path, MAX_XINGSHI_BACKUP_MANIFEST_BYTES).is_err());
        fs::remove_dir_all(directory).expect("remove backup fixture");
    }

    #[cfg(windows)]
    #[test]
    fn verifier_rejects_file_symlink_or_reparse_point() {
        use std::os::windows::fs::symlink_file;

        let (directory, manifest) = empty_backup_fixture("windows-symlink");
        let target = directory.with_extension("outside.jsonl");
        fs::write(&target, b"outside").expect("write symlink target");
        let path = directory.join(&manifest.tables[0].file_name);
        fs::remove_file(&path).expect("remove regular fixture file");
        if symlink_file(&target, &path).is_ok() {
            assert!(verify_manifest_files(&directory, &manifest).is_err());
        }
        fs::remove_dir_all(directory).expect("remove backup fixture");
        fs::remove_file(target).expect("remove symlink target");
    }

    #[cfg(windows)]
    #[test]
    fn loader_rejects_manifest_and_backup_directory_reparse_points() {
        use std::os::windows::fs::{symlink_dir, symlink_file};

        let (directory, manifest) = empty_backup_fixture("windows-manifest-symlink");
        let request = fixture_request(&manifest);
        let manifest_path = directory.join("manifest.json");
        let outside_manifest = directory.with_extension("manifest-target.json");
        fs::copy(&manifest_path, &outside_manifest).expect("copy outside manifest");
        fs::remove_file(&manifest_path).expect("remove fixture manifest");
        if symlink_file(&outside_manifest, &manifest_path).is_ok() {
            assert!(load_and_verify_backup(&directory, &request, "test").is_err());
        }
        fs::remove_dir_all(&directory).expect("remove manifest fixture");
        fs::remove_file(outside_manifest).expect("remove outside manifest");

        let (outside_directory, manifest) = empty_backup_fixture("windows-directory-target");
        let request = fixture_request(&manifest);
        let parent = outside_directory.with_extension("link-parent");
        fs::create_dir(&parent).expect("create link parent");
        let linked_directory = parent.join(&request.backup_id);
        if symlink_dir(&outside_directory, &linked_directory).is_ok() {
            assert!(
                checked_backup_child(&parent, &request.backup_id).is_err(),
                "the create path guard must reject a backup-id reparse point"
            );
            assert!(load_and_verify_backup(&linked_directory, &request, "test").is_err());
            fs::remove_dir(&linked_directory).expect("remove directory symlink");
        }
        fs::remove_dir_all(parent).expect("remove link parent");
        fs::remove_dir_all(outside_directory).expect("remove directory target");
    }

    #[cfg(unix)]
    #[test]
    fn verifier_rejects_file_symlink() {
        use std::os::unix::fs::symlink;

        let (directory, manifest) = empty_backup_fixture("unix-symlink");
        let target = directory.with_extension("outside.jsonl");
        fs::write(&target, b"outside").expect("write symlink target");
        let path = directory.join(&manifest.tables[0].file_name);
        fs::remove_file(&path).expect("remove regular fixture file");
        symlink(&target, &path).expect("create symlink");
        assert!(verify_manifest_files(&directory, &manifest).is_err());
        fs::remove_dir_all(directory).expect("remove backup fixture");
        fs::remove_file(target).expect("remove symlink target");
    }
}
