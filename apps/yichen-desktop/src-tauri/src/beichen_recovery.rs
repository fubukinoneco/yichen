use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_runtime::{DataDirectory, DataRootLayout};

#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use yichen_webview_native::{durable_move, filesystem_name};

const RECOVERY_SCHEMA_VERSION: u32 = 1;
const GENERATION_MARKER: &str = ".yichen-generation.v1";
const REPAIR_SHELL_MARKER: &str = ".yichen-repair-shell.v1";
const JOURNAL_FILE: &str = "generation-transactions.jsonl";
const ROLLBACK_INTENT_FILE: &str = "rollback-intent.json";
const ACTIVE_INCIDENT_FILE: &str = "active-incident.json";
const CLEARED_ACTIVE_INCIDENT_FILE: &str = "cleared-active-incident.json";
const REPAIR_EFFECTS_GRANT_FILE: &str = "effects-grant-receipt.json";
const RECOVERY_ATTEMPTS_DIRECTORY: &str = "recovery-attempts";
const BEICHEN_CRASH_ERROR_LOG_FILE: &str = "beichen-crash-errors.jsonl";
const MAX_CRASH_ERROR_LOG_RECORD_BYTES: usize = 64 * 1024;
const MAX_JOURNAL_LINE_BYTES: usize = 64 * 1024;
const MAX_JOURNAL_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_RETAINED_TERMINAL_TRANSACTIONS: usize = 512;
const MAX_INCIDENT_DETAIL_BYTES: usize = 4 * 1024;
const MAX_RECOVERY_ATTEMPT_RECEIPT_BYTES: u64 = 16 * 1024;
const MAX_RECOVERY_ATTEMPT_RECEIPTS: usize = 1024;
const MAX_RECOVERY_REFERENCE_BYTES: usize = 512;
const MAX_RECOVERY_FAULT_CODE_BYTES: usize = 256;
const ORDINARY_ROLLBACK_RETENTION: usize = 2;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
const FILE_ATTRIBUTE_ENCRYPTED: u32 = 0x0000_4000;

static TRANSACTION_SEQUENCE: AtomicU64 = AtomicU64::new(1);
static CRASH_ERROR_LOG_WRITER: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BeichenCrashErrorLastExit {
    pub cause: String,
    pub exit_code: Option<i32>,
    pub observed_at_unix_ms: u64,
    pub diagnostic_code: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BeichenCrashErrorProcessDiagnostic {
    pub exit_code: Option<i32>,
    pub stderr_total_bytes: u64,
    pub stderr_truncated: bool,
    pub stderr_tail: Option<String>,
    pub stderr_kind: Option<String>,
    pub error_code: Option<String>,
    pub stage: Option<String>,
    pub exception_type: Option<String>,
    pub errno: Option<i64>,
    pub winerror: Option<i64>,
    pub sqlite_errorcode: Option<i64>,
    pub sqlite_errorname: Option<String>,
    pub start_component: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BeichenCrashErrorBootstrap {
    pub stage: Option<String>,
    pub component: Option<String>,
    pub progress_sequence: Option<u64>,
    pub supervised_stage: Option<String>,
    pub supervised_progress_sequence: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BeichenCrashErrorRecord {
    pub schema_version: u32,
    pub error_id: String,
    pub recorded_at_unix_ms: u64,
    pub person_id: String,
    pub identity_epoch: u64,
    pub desktop_worker_generation: u64,
    pub desktop_lifecycle: String,
    pub worker_mode: String,
    pub managed_worker_generation: u64,
    pub managed_phase: String,
    pub managed_readiness: String,
    pub failure_code: String,
    pub last_exit: Option<BeichenCrashErrorLastExit>,
    pub process_diagnostic: Option<BeichenCrashErrorProcessDiagnostic>,
    pub bootstrap: BeichenCrashErrorBootstrap,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BeichenGenerationKind {
    FirstProfile,
    ProtectedNormal,
    LegacyAdoption,
    RepairShell,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BeichenTransactionStage {
    Begun,
    PrimaryParked,
    CandidateCopied,
    CandidateInstalled,
    PrepareFailed,
    EffectsGranted,
    NormalReady,
    RolledBack,
    ForwardRepairRequired,
}

impl BeichenTransactionStage {
    fn has_effects_commit(self) -> bool {
        matches!(
            self,
            Self::EffectsGranted | Self::NormalReady | Self::ForwardRepairRequired
        )
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BeichenIncidentState {
    RepairRequired,
    RepairReady,
    Publishing,
    Resolved,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BeichenRecoveryTier {
    Lifecycle,
    IsolatedRepair,
    BasicStorage,
    MinimalDialogue,
    ToolPermission,
    Cognition,
    NonSystem,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BeichenRecoveryApproach {
    OwnerDeterministicAction,
    GuidedRepair,
}

// Only variants backed by methods on this coordinator may appear here. Owner
// self-repair methods in other modules remain guide-only until a typed adapter
// is actually connected; a string naming such a method is not an action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BeichenWiredRecoveryAction {
    RecoverInterruptedTransactions,
    PrepareRepairShell,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BeichenRecoveryUnit {
    pub unit_id: &'static str,
    pub owner: &'static str,
    pub tier: BeichenRecoveryTier,
    pub order: u16,
    pub prerequisites: &'static [&'static str],
    pub probe_ref: &'static str,
    pub guide_ref: &'static str,
    pub approach: BeichenRecoveryApproach,
    wired_action: Option<BeichenWiredRecoveryAction>,
    pub requires_normal_freeze: bool,
    pub requires_effect_confirmation: bool,
    pub success_invariant: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BeichenRecoveryCheckState {
    Healthy,
    NeedsAttention,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct BeichenRecoveryCheck<'a> {
    pub unit_id: &'a str,
    pub state: BeichenRecoveryCheckState,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct BeichenRecoveryObservedCheck {
    pub unit_id: String,
    pub state: BeichenRecoveryCheckState,
}

// Probe and guide references are descriptive identifiers, not a generic
// dispatch plan. `wired_action` is present only for an action already executed
// through this coordinator by the desktop supervisor.
const BEICHEN_RECOVERY_UNITS: &[BeichenRecoveryUnit] = &[
    BeichenRecoveryUnit {
        unit_id: "profile_generation",
        owner: "desktop_supervisor",
        tier: BeichenRecoveryTier::Lifecycle,
        order: 10,
        prerequisites: &[],
        probe_ref: "beichen.profile_generation",
        guide_ref: "adr0011.profile_generation",
        approach: BeichenRecoveryApproach::OwnerDeterministicAction,
        wired_action: Some(BeichenWiredRecoveryAction::RecoverInterruptedTransactions),
        requires_normal_freeze: true,
        requires_effect_confirmation: true,
        success_invariant: "canonical_generation_and_transaction_history_agree",
    },
    BeichenRecoveryUnit {
        unit_id: "lifecycle_runtime_artifacts",
        owner: "desktop_supervisor",
        tier: BeichenRecoveryTier::Lifecycle,
        order: 20,
        prerequisites: &[],
        probe_ref: "beichen.runtime_artifact_manifest",
        guide_ref: "beichen.lifecycle.same_version_replacement",
        approach: BeichenRecoveryApproach::GuidedRepair,
        wired_action: None,
        requires_normal_freeze: true,
        requires_effect_confirmation: true,
        success_invariant: "runtime_artifacts_match_the_verified_active_release_manifest",
    },
    BeichenRecoveryUnit {
        unit_id: "repair_shell",
        owner: "desktop_supervisor",
        tier: BeichenRecoveryTier::IsolatedRepair,
        order: 10,
        prerequisites: &["profile_generation", "lifecycle_runtime_artifacts"],
        probe_ref: "beichen.repair_shell",
        guide_ref: "adr0011.repair_shell",
        approach: BeichenRecoveryApproach::OwnerDeterministicAction,
        wired_action: Some(BeichenWiredRecoveryAction::PrepareRepairShell),
        requires_normal_freeze: true,
        requires_effect_confirmation: false,
        success_invariant: "repair_shell_is_isolated_and_text_only",
    },
    BeichenRecoveryUnit {
        unit_id: "xingshi_basic_store",
        owner: "xingshi_graph",
        tier: BeichenRecoveryTier::BasicStorage,
        order: 10,
        prerequisites: &["profile_generation", "lifecycle_runtime_artifacts"],
        probe_ref: "xingshi.formal.basic_store.probe",
        guide_ref: "xingshi.basic_store.recovery",
        approach: BeichenRecoveryApproach::OwnerDeterministicAction,
        wired_action: None,
        requires_normal_freeze: true,
        requires_effect_confirmation: true,
        success_invariant: "replacement_roundtrip_passes_and_m01_replay_is_read_back_before_recovery_cache_close",
    },
    BeichenRecoveryUnit {
        unit_id: "runtime_state",
        owner: "beichen_runtime_state",
        tier: BeichenRecoveryTier::MinimalDialogue,
        order: 10,
        prerequisites: &["repair_shell"],
        probe_ref: "RuntimeStateService::health",
        guide_ref: "beichen.runtime_state.recovery",
        approach: BeichenRecoveryApproach::GuidedRepair,
        wired_action: None,
        requires_normal_freeze: true,
        requires_effect_confirmation: true,
        success_invariant: "runtime_state_integrity_holds_and_started_effects_are_reconciled",
    },
    BeichenRecoveryUnit {
        unit_id: "llm_gateway",
        owner: "beichen_llm_gateway",
        tier: BeichenRecoveryTier::MinimalDialogue,
        order: 20,
        prerequisites: &["runtime_state"],
        probe_ref: "GatewayMaintenanceTarget::health",
        guide_ref: "beichen.llm_gateway.recovery",
        approach: BeichenRecoveryApproach::OwnerDeterministicAction,
        wired_action: None,
        requires_normal_freeze: false,
        requires_effect_confirmation: false,
        success_invariant: "llm_gateway_health_is_healthy",
    },
    BeichenRecoveryUnit {
        unit_id: "native_dialogue",
        owner: "beichen_native_connector",
        tier: BeichenRecoveryTier::MinimalDialogue,
        order: 30,
        prerequisites: &["llm_gateway"],
        probe_ref: "beichen.native_dialogue.round_trip",
        guide_ref: "beichen.native_dialogue.recovery",
        approach: BeichenRecoveryApproach::GuidedRepair,
        wired_action: None,
        requires_normal_freeze: false,
        requires_effect_confirmation: false,
        success_invariant: "native_text_round_trip_succeeds_without_optional_modules",
    },
    BeichenRecoveryUnit {
        unit_id: "capability_registry",
        owner: "beichen_capability_registry",
        tier: BeichenRecoveryTier::ToolPermission,
        order: 10,
        prerequisites: &["native_dialogue"],
        probe_ref: "CapabilityRegistry::health",
        guide_ref: "beichen.capability_registry.recovery",
        approach: BeichenRecoveryApproach::OwnerDeterministicAction,
        wired_action: None,
        requires_normal_freeze: false,
        requires_effect_confirmation: false,
        success_invariant: "one_valid_capability_generation_is_active",
    },
    BeichenRecoveryUnit {
        unit_id: "sequence_protocol",
        owner: "beichen_sequence_protocol",
        tier: BeichenRecoveryTier::ToolPermission,
        order: 20,
        prerequisites: &["capability_registry"],
        probe_ref: "AbilityProtocolRegistry::health",
        guide_ref: "beichen.sequence_protocol.recovery",
        approach: BeichenRecoveryApproach::OwnerDeterministicAction,
        wired_action: None,
        requires_normal_freeze: false,
        requires_effect_confirmation: true,
        success_invariant: "published_protocol_catalog_is_valid_and_unknown_effects_are_not_replayed",
    },
    BeichenRecoveryUnit {
        unit_id: "authorization_governance",
        owner: "beichen_authorization_governance",
        tier: BeichenRecoveryTier::ToolPermission,
        order: 30,
        prerequisites: &["sequence_protocol"],
        probe_ref: "beichen.authorization_governance",
        guide_ref: "beichen.authorization_governance.recovery",
        approach: BeichenRecoveryApproach::GuidedRepair,
        wired_action: None,
        requires_normal_freeze: true,
        requires_effect_confirmation: true,
        success_invariant: "hard_effects_fail_closed_and_governance_receipts_validate",
    },
    BeichenRecoveryUnit {
        unit_id: "xingshi_cognition",
        owner: "xingshi_graph",
        tier: BeichenRecoveryTier::Cognition,
        order: 10,
        prerequisites: &["authorization_governance", "xingshi_basic_store"],
        probe_ref: "xingshi.formal.health",
        guide_ref: "xingshi.recovery.handbook",
        approach: BeichenRecoveryApproach::GuidedRepair,
        wired_action: None,
        requires_normal_freeze: true,
        requires_effect_confirmation: true,
        success_invariant: "canonical_memory_and_notebook_share_a_verified_restore_fence",
    },
    BeichenRecoveryUnit {
        unit_id: "experience_journal",
        owner: "beichen_experience_journal",
        tier: BeichenRecoveryTier::Cognition,
        order: 20,
        prerequisites: &["authorization_governance"],
        probe_ref: "ExperienceJournalService::health",
        guide_ref: "beichen.experience_journal.recovery",
        approach: BeichenRecoveryApproach::GuidedRepair,
        wired_action: None,
        requires_normal_freeze: true,
        requires_effect_confirmation: true,
        success_invariant: "experience_journal_integrity_holds_or_appends_remain_blocked",
    },
    BeichenRecoveryUnit {
        unit_id: "automation",
        owner: "beichen_automation",
        tier: BeichenRecoveryTier::NonSystem,
        order: 10,
        prerequisites: &["xingshi_cognition"],
        probe_ref: "beichen.automation.health",
        guide_ref: "beichen.automation.recovery",
        approach: BeichenRecoveryApproach::GuidedRepair,
        wired_action: None,
        requires_normal_freeze: false,
        requires_effect_confirmation: true,
        success_invariant: "one_scheduler_owner_runs_and_uncertain_occurrences_are_not_replayed",
    },
    BeichenRecoveryUnit {
        unit_id: "agent_tasks",
        owner: "beichen_agent_tasks",
        tier: BeichenRecoveryTier::NonSystem,
        order: 20,
        prerequisites: &["authorization_governance"],
        probe_ref: "AgentTaskMaintenance::health",
        guide_ref: "beichen.agent_tasks.recovery",
        approach: BeichenRecoveryApproach::OwnerDeterministicAction,
        wired_action: None,
        requires_normal_freeze: false,
        requires_effect_confirmation: true,
        success_invariant: "waiting_tasks_and_feedback_are_transactionally_reconciled",
    },
    BeichenRecoveryUnit {
        unit_id: "external_connectors",
        owner: "beichen_connector_runtime",
        tier: BeichenRecoveryTier::NonSystem,
        order: 30,
        prerequisites: &["native_dialogue", "authorization_governance"],
        probe_ref: "beichen.connectors.health",
        guide_ref: "beichen.connectors.recovery",
        approach: BeichenRecoveryApproach::GuidedRepair,
        wired_action: None,
        requires_normal_freeze: false,
        requires_effect_confirmation: true,
        success_invariant: "native_dialogue_stays_available_and_connector_unknown_sends_are_not_replayed",
    },
];

pub(crate) fn beichen_recovery_unit_directory()
-> Result<&'static [BeichenRecoveryUnit], BeichenRecoveryError> {
    validate_recovery_unit_directory(BEICHEN_RECOVERY_UNITS)?;
    Ok(BEICHEN_RECOVERY_UNITS)
}

pub(crate) fn select_beichen_recovery_unit<'a>(
    checks: &[BeichenRecoveryCheck<'a>],
) -> Result<Option<&'static BeichenRecoveryUnit>, BeichenRecoveryError> {
    select_recovery_unit_from(BEICHEN_RECOVERY_UNITS, checks)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct BeichenRecoveryDirectoryEntry {
    pub unit_id: &'static str,
    pub owner: &'static str,
    pub tier: BeichenRecoveryTier,
    pub prerequisites: &'static [&'static str],
    pub probe_ref: &'static str,
    pub guide_ref: &'static str,
    pub approach: BeichenRecoveryApproach,
    /// A typed owner command that is registered outside this coordinator. The
    /// coordinator only orders and advertises it; the module owner still
    /// performs and verifies the effect.
    pub owner_action_ref: Option<&'static str>,
    pub deterministic_action_available: bool,
    pub requires_normal_freeze: bool,
    pub requires_effect_confirmation: bool,
    pub success_invariant: &'static str,
}

impl From<&'static BeichenRecoveryUnit> for BeichenRecoveryDirectoryEntry {
    fn from(unit: &'static BeichenRecoveryUnit) -> Self {
        Self {
            unit_id: unit.unit_id,
            owner: unit.owner,
            tier: unit.tier,
            prerequisites: unit.prerequisites,
            probe_ref: unit.probe_ref,
            guide_ref: unit.guide_ref,
            approach: unit.approach,
            owner_action_ref: owner_recovery_action_ref(unit.unit_id),
            deterministic_action_available: unit.wired_action.is_some()
                || owner_recovery_action_ref(unit.unit_id).is_some(),
            requires_normal_freeze: unit.requires_normal_freeze,
            requires_effect_confirmation: unit.requires_effect_confirmation,
            success_invariant: unit.success_invariant,
        }
    }
}

fn owner_recovery_action_ref(unit_id: &str) -> Option<&'static str> {
    match unit_id {
        "xingshi_basic_store" => Some("xingshi.formal.basic_store.recover"),
        _ => None,
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct BeichenRecoveryDirectoryStatus {
    pub schema_version: u32,
    pub units: Vec<BeichenRecoveryDirectoryEntry>,
    pub checks: Vec<BeichenRecoveryObservedCheck>,
    pub selected_unit_id: Option<&'static str>,
    pub selection_reason: Option<&'static str>,
}

/// Projects the static owner directory into the existing desktop status read.
/// The desktop supervisor only owns lifecycle evidence, so it must not infer
/// cognition or feature health on behalf of their modules.
#[cfg(test)]
pub(crate) fn beichen_recovery_directory_status(
    lifecycle_unit_id: Option<&str>,
) -> Result<BeichenRecoveryDirectoryStatus, BeichenRecoveryError> {
    let checks = lifecycle_unit_id
        .map(|unit_id| {
            vec![BeichenRecoveryCheck {
                unit_id,
                state: BeichenRecoveryCheckState::NeedsAttention,
            }]
        })
        .unwrap_or_default();
    beichen_recovery_directory_status_from_checks(
        &checks,
        lifecycle_unit_id.map(|_| "desktop_lifecycle_attention"),
    )
}

pub(crate) fn beichen_recovery_directory_status_from_checks(
    checks: &[BeichenRecoveryCheck<'_>],
    selection_reason: Option<&'static str>,
) -> Result<BeichenRecoveryDirectoryStatus, BeichenRecoveryError> {
    let units = beichen_recovery_unit_directory()?
        .iter()
        .map(BeichenRecoveryDirectoryEntry::from)
        .collect::<Vec<_>>();
    let selected = select_beichen_recovery_unit(checks)?;
    Ok(BeichenRecoveryDirectoryStatus {
        schema_version: RECOVERY_SCHEMA_VERSION,
        units,
        checks: checks
            .iter()
            .map(|check| BeichenRecoveryObservedCheck {
                unit_id: check.unit_id.to_owned(),
                state: check.state,
            })
            .collect(),
        selected_unit_id: selected.map(|unit| unit.unit_id),
        selection_reason: selected.and(selection_reason),
    })
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BeichenRecoveryAttemptState {
    Open,
    WaitingBeichen,
    WaitingHuman,
    Closed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BeichenRecoveryAttemptRequest {
    pub incident_id: String,
    pub unit_id: String,
    pub fault_code: String,
    pub generation_ref: String,
    pub evidence_ref: String,
    pub evidence_sha256: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BeichenRecoveryAttemptGuard {
    pub attempt_id: String,
    pub generation_ref: String,
    pub expected_revision: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct BeichenRecoveryOwnerReceiptRef {
    /// A module-owned action receipt or a fresh health/probe receipt. The
    /// coordinator stores only this reference and its digest.
    pub receipt_ref: String,
    pub receipt_sha256: String,
}

impl BeichenRecoveryAttemptRequest {
    fn unit(&self) -> Result<&'static BeichenRecoveryUnit, BeichenRecoveryError> {
        let unit = recovery_unit_by_id(&self.unit_id)?;
        if !valid_identifier(&self.incident_id, 128)
            || !valid_identifier(&self.fault_code, MAX_RECOVERY_FAULT_CODE_BYTES)
            || !valid_identifier(&self.generation_ref, 128)
            || !valid_recovery_reference(&self.evidence_ref)
            || !valid_sha256(&self.evidence_sha256)
        {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_attempt_request_invalid",
            ));
        }
        Ok(unit)
    }
}

impl BeichenRecoveryAttemptGuard {
    fn validate(&self) -> Result<(), BeichenRecoveryError> {
        if !valid_identifier(&self.attempt_id, 128)
            || !valid_identifier(&self.generation_ref, 128)
            || self.expected_revision == 0
        {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_attempt_guard_invalid",
            ));
        }
        Ok(())
    }
}

impl BeichenRecoveryOwnerReceiptRef {
    fn validate(&self) -> Result<(), BeichenRecoveryError> {
        if !valid_recovery_reference(&self.receipt_ref) || !valid_sha256(&self.receipt_sha256) {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_owner_receipt_invalid",
            ));
        }
        Ok(())
    }
}

/// Durable coordination metadata for one owner-controlled recovery attempt.
/// It deliberately contains only bounded identifiers, hashes, and references;
/// module diagnostics, data, and repair parameters remain with the owner.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BeichenRecoveryAttemptReceipt {
    pub schema_version: u32,
    pub attempt_id: String,
    pub person_id: String,
    pub incident_id: String,
    pub unit_id: String,
    pub fault_code: String,
    pub generation_ref: String,
    pub evidence_ref: String,
    pub evidence_sha256: String,
    pub guide_ref: String,
    pub state: BeichenRecoveryAttemptState,
    pub revision: u64,
    pub owner_receipt_ref: Option<String>,
    pub owner_receipt_sha256: Option<String>,
    pub opened_at_unix_ms: u64,
    pub updated_at_unix_ms: u64,
    pub closed_at_unix_ms: Option<u64>,
    pub receipt_sha256: String,
}

impl BeichenRecoveryAttemptReceipt {
    fn is_current(&self) -> bool {
        self.state != BeichenRecoveryAttemptState::Closed
    }

    fn validate(&self, person_id: &str) -> Result<(), BeichenRecoveryError> {
        let unit = recovery_unit_by_id(&self.unit_id)?;
        let owner_receipt_valid = match (
            self.owner_receipt_ref.as_deref(),
            self.owner_receipt_sha256.as_deref(),
        ) {
            (None, None) => true,
            (Some(receipt_ref), Some(receipt_sha256)) => {
                valid_recovery_reference(receipt_ref) && valid_sha256(receipt_sha256)
            }
            _ => false,
        };
        let close_time_valid = match (self.state, self.closed_at_unix_ms) {
            (BeichenRecoveryAttemptState::Closed, Some(closed_at)) => {
                closed_at >= self.opened_at_unix_ms && closed_at == self.updated_at_unix_ms
            }
            (BeichenRecoveryAttemptState::Closed, None) => false,
            (_, None) => true,
            (_, Some(_)) => false,
        };
        let closed_has_owner_verification =
            self.state != BeichenRecoveryAttemptState::Closed || self.owner_receipt_ref.is_some();
        if self.schema_version != RECOVERY_SCHEMA_VERSION
            || self.person_id != person_id
            || !valid_person_id(&self.person_id)
            || !valid_identifier(&self.incident_id, 128)
            || !valid_identifier(&self.unit_id, 128)
            || !valid_identifier(&self.fault_code, MAX_RECOVERY_FAULT_CODE_BYTES)
            || !valid_identifier(&self.generation_ref, 128)
            || !valid_recovery_reference(&self.evidence_ref)
            || !valid_sha256(&self.evidence_sha256)
            || self.guide_ref != unit.guide_ref
            || !valid_recovery_reference(&self.guide_ref)
            || self.revision == 0
            || !owner_receipt_valid
            || !closed_has_owner_verification
            || self.updated_at_unix_ms < self.opened_at_unix_ms
            || !close_time_valid
            || !valid_sha256(&self.receipt_sha256)
            || self.attempt_id != recovery_attempt_id(self)
            || self.receipt_sha256 != recovery_attempt_receipt_sha256(self)?
        {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_attempt_receipt_invalid",
            ));
        }
        Ok(())
    }
}

fn validate_recovery_unit_directory(
    units: &[BeichenRecoveryUnit],
) -> Result<(), BeichenRecoveryError> {
    let mut by_id = BTreeMap::new();
    for unit in units {
        if by_id.insert(unit.unit_id, unit).is_some() {
            return Err(BeichenRecoveryError::new("beichen.recovery_unit_duplicate"));
        }
    }
    for unit in units {
        for prerequisite_id in unit.prerequisites {
            let Some(prerequisite) = by_id.get(prerequisite_id) else {
                return Err(BeichenRecoveryError::new(
                    "beichen.recovery_prerequisite_missing",
                ));
            };
            if prerequisite.tier > unit.tier
                || (prerequisite.tier == unit.tier && prerequisite.order >= unit.order)
            {
                return Err(BeichenRecoveryError::new(
                    "beichen.recovery_prerequisite_inverted",
                ));
            }
        }
    }
    Ok(())
}

fn recovery_unit_by_id(
    unit_id: &str,
) -> Result<&'static BeichenRecoveryUnit, BeichenRecoveryError> {
    beichen_recovery_unit_directory()?
        .iter()
        .find(|unit| unit.unit_id == unit_id)
        .ok_or_else(|| BeichenRecoveryError::new("beichen.recovery_attempt_unit_unknown"))
}

fn select_recovery_unit_from<'units>(
    units: &'units [BeichenRecoveryUnit],
    checks: &[BeichenRecoveryCheck<'_>],
) -> Result<Option<&'units BeichenRecoveryUnit>, BeichenRecoveryError> {
    validate_recovery_unit_directory(units)?;
    let unit_ids = units
        .iter()
        .map(|unit| (unit.unit_id, ()))
        .collect::<BTreeMap<_, _>>();
    let mut states = BTreeMap::new();
    for check in checks {
        if !unit_ids.contains_key(check.unit_id) {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_check_unit_unknown",
            ));
        }
        if states.insert(check.unit_id, check.state).is_some() {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_check_duplicate",
            ));
        }
    }

    Ok(units
        .iter()
        .filter(|unit| {
            states.get(unit.unit_id) == Some(&BeichenRecoveryCheckState::NeedsAttention)
                && unit.prerequisites.iter().all(|prerequisite_id| {
                    states.get(prerequisite_id) == Some(&BeichenRecoveryCheckState::Healthy)
                })
        })
        .min_by_key(|unit| (unit.tier, unit.order, unit.unit_id)))
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct BeichenIncidentSummary {
    pub schema_version: u32,
    pub incident_id: String,
    pub person_id: String,
    pub state: BeichenIncidentState,
    pub diagnostic_code: String,
    pub component: Option<String>,
    pub logical_path: Option<String>,
    pub transaction_id: Option<String>,
    pub occurred_at_unix_ms: u64,
}

impl BeichenIncidentSummary {
    pub(crate) fn validate(&self) -> Result<(), BeichenRecoveryError> {
        if self.schema_version != RECOVERY_SCHEMA_VERSION
            || !valid_identifier(&self.incident_id, 128)
            || !valid_person_id(&self.person_id)
            || !valid_code(&self.diagnostic_code)
            || self
                .component
                .as_deref()
                .is_some_and(|value| !valid_identifier(value, 128))
            || self
                .logical_path
                .as_deref()
                .is_some_and(|value| !valid_logical_path(value))
            || self
                .transaction_id
                .as_deref()
                .is_some_and(|value| !valid_identifier(value, 128))
        {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_incident_invalid",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct GenerationMarker {
    schema_version: u32,
    generation_id: String,
    generation_kind: BeichenGenerationKind,
    owner_digest: String,
    origin_role: String,
    origin_transaction_id: String,
    person_id: String,
    created_at_unix_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct RepairShellMarker {
    schema_version: u32,
    repair_generation: String,
    incident_id: String,
    generation_kind: BeichenGenerationKind,
    owner_digest: String,
    origin_role: String,
    origin_transaction_id: String,
    person_id: String,
    created_at_unix_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct RepairEffectsGrantReceipt {
    schema_version: u32,
    incident_id: String,
    repair_generation: String,
    person_id: String,
    occurred_at_unix_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct GenerationReceipt {
    schema_version: u32,
    sequence: u64,
    transaction_id: String,
    person_id: String,
    stage: BeichenTransactionStage,
    generation_kind: BeichenGenerationKind,
    source_name: Option<String>,
    candidate_name: Option<String>,
    incident_id: Option<String>,
    diagnostic_code: Option<String>,
    copied_files: Option<u64>,
    copied_bytes: Option<u64>,
    tree_sha256: Option<String>,
    occurred_at_unix_ms: u64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct RollbackIntent {
    schema_version: u32,
    transaction_id: String,
    person_id: String,
    source_name: String,
    observed_stage: BeichenTransactionStage,
    source_files: u64,
    source_bytes: u64,
    source_tree_sha256: String,
    created_at_unix_ms: u64,
}

impl GenerationReceipt {
    fn validate(&self, person_id: &str) -> Result<(), BeichenRecoveryError> {
        if self.schema_version != RECOVERY_SCHEMA_VERSION
            || self.person_id != person_id
            || !valid_identifier(&self.transaction_id, 128)
            || self
                .source_name
                .as_deref()
                .is_some_and(|value| !valid_directory_name(value))
            || self
                .candidate_name
                .as_deref()
                .is_some_and(|value| !valid_directory_name(value))
            || self
                .incident_id
                .as_deref()
                .is_some_and(|value| !valid_identifier(value, 128))
            || self
                .diagnostic_code
                .as_deref()
                .is_some_and(|value| !valid_code(value))
            || self
                .tree_sha256
                .as_deref()
                .is_some_and(|value| !valid_sha256(value))
        {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_journal_invalid",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PreparedBeichenGeneration {
    pub transaction_id: String,
    pub canonical_root: PathBuf,
    pub source_generation: Option<PathBuf>,
    pub generation_kind: BeichenGenerationKind,
    pub candidate_receipt_sha256: String,
    effects_granted: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PreparedBeichenRepairShell {
    pub incident_id: String,
    pub repair_generation: String,
    pub root: PathBuf,
    pub marker_receipt_sha256: String,
}

impl PreparedBeichenGeneration {
    #[allow(dead_code)]
    pub(crate) fn effects_granted(&self) -> bool {
        self.effects_granted
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct CopySummary {
    files: u64,
    bytes: u64,
    tree_sha256: String,
}

#[derive(Debug)]
struct JournalSnapshot {
    receipts: Vec<GenerationReceipt>,
    committed_len: u64,
    incomplete_tail: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ManagedDirectoryState {
    Missing,
    Directory,
}

#[derive(Debug)]
pub(crate) struct BeichenProfileWriterLease {
    _file: File,
    pub lock_path: PathBuf,
    journal_writer: Arc<Mutex<()>>,
}

#[derive(Clone, Debug)]
pub(crate) struct BeichenRecoveryCoordinator {
    person_id: String,
    canonical_root: PathBuf,
    crash_error_log_path: PathBuf,
    control_root: PathBuf,
    transactions_root: PathBuf,
    generations_root: PathBuf,
    incidents_root: PathBuf,
    repair_shells_root: PathBuf,
    recovery_attempts_root: PathBuf,
    journal_path: PathBuf,
    active_incident_path: PathBuf,
    writer_lock_path: PathBuf,
    journal_writer: Arc<Mutex<()>>,
}

#[derive(Debug)]
pub(crate) struct BeichenRecoveryError {
    code: &'static str,
    source: Option<std::io::Error>,
}

impl BeichenRecoveryError {
    fn new(code: &'static str) -> Self {
        Self { code, source: None }
    }

    fn io(code: &'static str, source: std::io::Error) -> Self {
        Self {
            code,
            source: Some(source),
        }
    }

    pub(crate) const fn code(&self) -> &'static str {
        self.code
    }
}

impl std::fmt::Display for BeichenRecoveryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.source {
            Some(source) => write!(formatter, "{}: {source}", self.code),
            None => formatter.write_str(self.code),
        }
    }
}

impl std::error::Error for BeichenRecoveryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_ref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

impl BeichenRecoveryCoordinator {
    pub(crate) fn new(
        layout: &DataRootLayout,
        person_id: &str,
    ) -> Result<Self, BeichenRecoveryError> {
        if !valid_person_id(person_id) {
            return Err(BeichenRecoveryError::new("beichen.person_id_invalid"));
        }
        let beichen_root = layout.directory(DataDirectory::BeichenSidecar);
        let canonical_root = beichen_root.join(person_id);
        let control_root = layout
            .data_root()
            .join("sidecars")
            .join("beichen-control")
            .join(person_id);
        Ok(Self {
            person_id: person_id.to_owned(),
            canonical_root,
            crash_error_log_path: layout.data_root().join(BEICHEN_CRASH_ERROR_LOG_FILE),
            transactions_root: control_root.join("transactions"),
            generations_root: control_root.join("generations"),
            incidents_root: control_root.join("incidents"),
            repair_shells_root: control_root.join("repair-shells"),
            recovery_attempts_root: control_root.join(RECOVERY_ATTEMPTS_DIRECTORY),
            journal_path: control_root.join(JOURNAL_FILE),
            active_incident_path: control_root.join(ACTIVE_INCIDENT_FILE),
            writer_lock_path: control_root.join("profile-writer.lock"),
            journal_writer: Arc::new(Mutex::new(())),
            control_root,
        })
    }

    pub(crate) fn canonical_root(&self) -> &Path {
        &self.canonical_root
    }

    pub(crate) fn append_crash_error(
        &self,
        record: &BeichenCrashErrorRecord,
    ) -> Result<(), BeichenRecoveryError> {
        if record.schema_version != RECOVERY_SCHEMA_VERSION
            || record.person_id != self.person_id
            || record.error_id.is_empty()
            || record.failure_code.is_empty()
            || record.desktop_worker_generation == 0
            || record.managed_worker_generation == 0
        {
            return Err(BeichenRecoveryError::new(
                "beichen.crash_error_record_invalid",
            ));
        }
        let mut encoded = serde_json::to_vec(record)
            .map_err(|_| BeichenRecoveryError::new("beichen.crash_error_record_invalid"))?;
        if encoded.len() > MAX_CRASH_ERROR_LOG_RECORD_BYTES {
            return Err(BeichenRecoveryError::new(
                "beichen.crash_error_record_invalid",
            ));
        }
        encoded.push(b'\n');

        let _writer = CRASH_ERROR_LOG_WRITER
            .lock()
            .map_err(|_| BeichenRecoveryError::new("beichen.crash_error_log_unavailable"))?;
        if let Ok(metadata) = fs::symlink_metadata(&self.crash_error_log_path)
            && (!metadata.is_file()
                || is_unsafe_filesystem_entry(&self.crash_error_log_path, &metadata))
        {
            return Err(BeichenRecoveryError::new(
                "beichen.crash_error_log_unavailable",
            ));
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.crash_error_log_path)
            .map_err(|error| {
                BeichenRecoveryError::io("beichen.crash_error_log_write_failed", error)
            })?;
        file.write_all(&encoded).map_err(|error| {
            BeichenRecoveryError::io("beichen.crash_error_log_write_failed", error)
        })?;
        file.sync_all().map_err(|error| {
            BeichenRecoveryError::io("beichen.crash_error_log_write_failed", error)
        })
    }

    #[allow(dead_code)]
    pub(crate) fn control_root(&self) -> &Path {
        &self.control_root
    }

    pub(crate) fn acquire_writer_lease(
        &self,
    ) -> Result<BeichenProfileWriterLease, BeichenRecoveryError> {
        self.materialize_control_root()?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(windows)]
        options.share_mode(0);
        let file = options.open(&self.writer_lock_path).map_err(|error| {
            BeichenRecoveryError::io("beichen.profile_writer_lease_unavailable", error)
        })?;
        Ok(BeichenProfileWriterLease {
            _file: file,
            lock_path: self.writer_lock_path.clone(),
            journal_writer: self.journal_writer.clone(),
        })
    }

    pub(crate) fn open_or_resume_recovery_attempt(
        &self,
        lease: &BeichenProfileWriterLease,
        request: &BeichenRecoveryAttemptRequest,
    ) -> Result<BeichenRecoveryAttemptReceipt, BeichenRecoveryError> {
        self.assert_lease(lease)?;
        let unit = request.unit()?;
        let _writer = lease
            .journal_writer
            .lock()
            .map_err(|_| BeichenRecoveryError::new("beichen.recovery_attempt_write_failed"))?;
        self.materialize_control_root()?;
        let attempt_id = recovery_attempt_id_for_request(&self.person_id, request, unit.guide_ref);
        if let Some(receipt) = self.read_recovery_attempt(&attempt_id)? {
            if receipt.incident_id == request.incident_id
                && receipt.unit_id == request.unit_id
                && receipt.fault_code == request.fault_code
                && receipt.generation_ref == request.generation_ref
                && receipt.evidence_ref == request.evidence_ref
                && receipt.evidence_sha256 == request.evidence_sha256
                && receipt.guide_ref == unit.guide_ref
            {
                return Ok(receipt);
            }
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_attempt_identity_conflict",
            ));
        }
        let (current, count) = self.inspect_recovery_attempts()?;
        if current.is_some() {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_attempt_already_open",
            ));
        }
        if count >= MAX_RECOVERY_ATTEMPT_RECEIPTS {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_attempt_capacity_exhausted",
            ));
        }
        let now = unix_time_ms();
        let mut receipt = BeichenRecoveryAttemptReceipt {
            schema_version: RECOVERY_SCHEMA_VERSION,
            attempt_id,
            person_id: self.person_id.clone(),
            incident_id: request.incident_id.clone(),
            unit_id: request.unit_id.clone(),
            fault_code: request.fault_code.clone(),
            generation_ref: request.generation_ref.clone(),
            evidence_ref: request.evidence_ref.clone(),
            evidence_sha256: request.evidence_sha256.clone(),
            guide_ref: unit.guide_ref.to_owned(),
            state: BeichenRecoveryAttemptState::Open,
            revision: 1,
            owner_receipt_ref: None,
            owner_receipt_sha256: None,
            opened_at_unix_ms: now,
            updated_at_unix_ms: now,
            closed_at_unix_ms: None,
            receipt_sha256: String::new(),
        };
        seal_recovery_attempt_receipt(&mut receipt)?;
        self.write_recovery_attempt(lease, &receipt)?;
        Ok(receipt)
    }

    pub(crate) fn record_recovery_owner_receipt(
        &self,
        lease: &BeichenProfileWriterLease,
        guard: &BeichenRecoveryAttemptGuard,
        owner_receipt: &BeichenRecoveryOwnerReceiptRef,
    ) -> Result<BeichenRecoveryAttemptReceipt, BeichenRecoveryError> {
        self.assert_lease(lease)?;
        guard.validate()?;
        owner_receipt.validate()?;
        let _writer = lease
            .journal_writer
            .lock()
            .map_err(|_| BeichenRecoveryError::new("beichen.recovery_attempt_write_failed"))?;
        let mut receipt = self.require_recovery_attempt(guard)?;
        if let (Some(receipt_ref), Some(receipt_sha256)) = (
            receipt.owner_receipt_ref.as_deref(),
            receipt.owner_receipt_sha256.as_deref(),
        ) {
            if receipt_ref == owner_receipt.receipt_ref
                && receipt_sha256 == owner_receipt.receipt_sha256
            {
                return Ok(receipt);
            }
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_owner_receipt_conflict",
            ));
        }
        if receipt.state == BeichenRecoveryAttemptState::Closed {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_attempt_transition_invalid",
            ));
        }
        self.require_recovery_attempt_revision(&receipt, guard)?;
        receipt.owner_receipt_ref = Some(owner_receipt.receipt_ref.clone());
        receipt.owner_receipt_sha256 = Some(owner_receipt.receipt_sha256.clone());
        advance_recovery_attempt_receipt(&mut receipt, false)?;
        self.write_recovery_attempt(lease, &receipt)?;
        Ok(receipt)
    }

    pub(crate) fn close_recovery_attempt(
        &self,
        lease: &BeichenProfileWriterLease,
        guard: &BeichenRecoveryAttemptGuard,
    ) -> Result<BeichenRecoveryAttemptReceipt, BeichenRecoveryError> {
        self.transition_recovery_attempt(lease, guard, BeichenRecoveryAttemptState::Closed)
    }

    pub(crate) fn upgrade_recovery_attempt_to_beichen(
        &self,
        lease: &BeichenProfileWriterLease,
        guard: &BeichenRecoveryAttemptGuard,
    ) -> Result<BeichenRecoveryAttemptReceipt, BeichenRecoveryError> {
        self.transition_recovery_attempt(lease, guard, BeichenRecoveryAttemptState::WaitingBeichen)
    }

    pub(crate) fn require_manual_recovery(
        &self,
        lease: &BeichenProfileWriterLease,
        guard: &BeichenRecoveryAttemptGuard,
    ) -> Result<BeichenRecoveryAttemptReceipt, BeichenRecoveryError> {
        self.transition_recovery_attempt(lease, guard, BeichenRecoveryAttemptState::WaitingHuman)
    }

    pub(crate) fn current_recovery_attempt(
        &self,
    ) -> Result<Option<BeichenRecoveryAttemptReceipt>, BeichenRecoveryError> {
        self.inspect_recovery_attempts().map(|(current, _)| current)
    }

    fn transition_recovery_attempt(
        &self,
        lease: &BeichenProfileWriterLease,
        guard: &BeichenRecoveryAttemptGuard,
        target: BeichenRecoveryAttemptState,
    ) -> Result<BeichenRecoveryAttemptReceipt, BeichenRecoveryError> {
        self.assert_lease(lease)?;
        guard.validate()?;
        let _writer = lease
            .journal_writer
            .lock()
            .map_err(|_| BeichenRecoveryError::new("beichen.recovery_attempt_write_failed"))?;
        let mut receipt = self.require_recovery_attempt(guard)?;
        if receipt.state == target {
            return Ok(receipt);
        }
        let transition_valid = match target {
            BeichenRecoveryAttemptState::Open => false,
            BeichenRecoveryAttemptState::WaitingBeichen => {
                receipt.state == BeichenRecoveryAttemptState::Open
            }
            BeichenRecoveryAttemptState::WaitingHuman => matches!(
                receipt.state,
                BeichenRecoveryAttemptState::Open | BeichenRecoveryAttemptState::WaitingBeichen
            ),
            BeichenRecoveryAttemptState::Closed => receipt.is_current(),
        };
        if !transition_valid {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_attempt_transition_invalid",
            ));
        }
        if target == BeichenRecoveryAttemptState::Closed && receipt.owner_receipt_ref.is_none() {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_attempt_close_unverified",
            ));
        }
        self.require_recovery_attempt_revision(&receipt, guard)?;
        receipt.state = target;
        advance_recovery_attempt_receipt(
            &mut receipt,
            target == BeichenRecoveryAttemptState::Closed,
        )?;
        self.write_recovery_attempt(lease, &receipt)?;
        Ok(receipt)
    }

    fn require_recovery_attempt(
        &self,
        guard: &BeichenRecoveryAttemptGuard,
    ) -> Result<BeichenRecoveryAttemptReceipt, BeichenRecoveryError> {
        let receipt = self
            .read_recovery_attempt(&guard.attempt_id)?
            .ok_or_else(|| BeichenRecoveryError::new("beichen.recovery_attempt_not_found"))?;
        if receipt.generation_ref != guard.generation_ref {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_attempt_generation_stale",
            ));
        }
        Ok(receipt)
    }

    fn require_recovery_attempt_revision(
        &self,
        receipt: &BeichenRecoveryAttemptReceipt,
        guard: &BeichenRecoveryAttemptGuard,
    ) -> Result<(), BeichenRecoveryError> {
        if receipt.revision != guard.expected_revision {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_attempt_revision_conflict",
            ));
        }
        Ok(())
    }

    fn recovery_attempt_path(&self, attempt_id: &str) -> PathBuf {
        self.recovery_attempts_root
            .join(format!("{attempt_id}.json"))
    }

    fn read_recovery_attempt(
        &self,
        attempt_id: &str,
    ) -> Result<Option<BeichenRecoveryAttemptReceipt>, BeichenRecoveryError> {
        if !valid_identifier(attempt_id, 128) {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_attempt_guard_invalid",
            ));
        }
        self.validate_recovery_attempts_directory()?;
        let path = self.recovery_attempt_path(attempt_id);
        read_recovery_attempt_file(&path, &self.person_id)
    }

    fn validate_recovery_attempts_directory(&self) -> Result<(), BeichenRecoveryError> {
        let metadata = fs::symlink_metadata(&self.recovery_attempts_root).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_attempt_read_failed", error)
        })?;
        if !metadata.is_dir() || is_unsafe_filesystem_entry(&self.recovery_attempts_root, &metadata)
        {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_attempt_directory_invalid",
            ));
        }
        Ok(())
    }

    fn inspect_recovery_attempts(
        &self,
    ) -> Result<(Option<BeichenRecoveryAttemptReceipt>, usize), BeichenRecoveryError> {
        match fs::symlink_metadata(&self.recovery_attempts_root) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok((None, 0)),
            Err(error) => {
                return Err(BeichenRecoveryError::io(
                    "beichen.recovery_attempt_read_failed",
                    error,
                ));
            }
        }
        self.validate_recovery_attempts_directory()?;
        let mut entries = fs::read_dir(&self.recovery_attempts_root)
            .map_err(|error| {
                BeichenRecoveryError::io("beichen.recovery_attempt_read_failed", error)
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| {
                BeichenRecoveryError::io("beichen.recovery_attempt_read_failed", error)
            })?;
        entries.sort_unstable_by_key(|entry| entry.file_name());
        let mut current = None;
        let mut receipt_count = 0_usize;
        for entry in entries {
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                return Err(BeichenRecoveryError::new(
                    "beichen.recovery_attempt_directory_invalid",
                ));
            };
            if file_name.starts_with(".metadata-") && file_name.ends_with(".tmp") {
                continue;
            }
            let Some(attempt_id) = file_name.strip_suffix(".json") else {
                return Err(BeichenRecoveryError::new(
                    "beichen.recovery_attempt_directory_invalid",
                ));
            };
            if !valid_identifier(attempt_id, 128) {
                return Err(BeichenRecoveryError::new(
                    "beichen.recovery_attempt_directory_invalid",
                ));
            }
            receipt_count = receipt_count.checked_add(1).ok_or_else(|| {
                BeichenRecoveryError::new("beichen.recovery_attempt_capacity_exhausted")
            })?;
            if receipt_count > MAX_RECOVERY_ATTEMPT_RECEIPTS {
                return Err(BeichenRecoveryError::new(
                    "beichen.recovery_attempt_capacity_exhausted",
                ));
            }
            let receipt =
                read_recovery_attempt_file(&entry.path(), &self.person_id)?.ok_or_else(|| {
                    BeichenRecoveryError::new("beichen.recovery_attempt_directory_invalid")
                })?;
            if receipt.attempt_id != attempt_id {
                return Err(BeichenRecoveryError::new(
                    "beichen.recovery_attempt_directory_invalid",
                ));
            }
            if receipt.is_current() && current.replace(receipt).is_some() {
                return Err(BeichenRecoveryError::new(
                    "beichen.recovery_attempt_multiple_open",
                ));
            }
        }
        Ok((current, receipt_count))
    }

    fn write_recovery_attempt(
        &self,
        lease: &BeichenProfileWriterLease,
        receipt: &BeichenRecoveryAttemptReceipt,
    ) -> Result<(), BeichenRecoveryError> {
        self.assert_lease(lease)?;
        self.validate_recovery_attempts_directory()?;
        receipt.validate(&self.person_id)?;
        let encoded = serde_json::to_vec(receipt)
            .map_err(|_| BeichenRecoveryError::new("beichen.recovery_attempt_receipt_invalid"))?;
        if encoded.len() as u64 > MAX_RECOVERY_ATTEMPT_RECEIPT_BYTES {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_attempt_receipt_invalid",
            ));
        }
        write_json_atomic(&self.recovery_attempt_path(&receipt.attempt_id), receipt)
    }

    pub(crate) fn recover_interrupted_transactions(
        &self,
        lease: &BeichenProfileWriterLease,
    ) -> Result<(), BeichenRecoveryError> {
        self.assert_lease(lease)?;
        self.materialize_control_root()?;
        self.repair_incomplete_journal_tail(lease)?;
        let receipts = self.read_journal()?;
        self.reconcile_incident_with_journal(&receipts)?;
        let mut latest = BTreeMap::<String, GenerationReceipt>::new();
        for receipt in receipts {
            latest.insert(receipt.transaction_id.clone(), receipt);
        }
        let mut pending = latest.into_values().collect::<Vec<_>>();
        pending.sort_unstable_by_key(|receipt| receipt.sequence);
        for receipt in &pending {
            if matches!(
                receipt.stage,
                BeichenTransactionStage::NormalReady
                    | BeichenTransactionStage::RolledBack
                    | BeichenTransactionStage::ForwardRepairRequired
            ) {
                continue;
            }
            let source = receipt
                .source_name
                .as_deref()
                .map(|name| self.generations_root.join(name));
            let transaction_root = self.transactions_root.join(&receipt.transaction_id);
            let candidate = receipt
                .candidate_name
                .as_deref()
                .map(|name| transaction_root.join(name));

            if receipt.stage.has_effects_commit() {
                if managed_directory_state(&self.canonical_root)?
                    != ManagedDirectoryState::Directory
                {
                    return Err(BeichenRecoveryError::new(
                        "beichen.recovery_committed_generation_missing",
                    ));
                }
                continue;
            }

            if receipt.generation_kind == BeichenGenerationKind::FirstProfile
                && receipt.source_name.is_none()
            {
                if managed_directory_state(&self.canonical_root)?
                    != ManagedDirectoryState::Directory
                {
                    return Err(BeichenRecoveryError::new(
                        "beichen.recovery_first_profile_missing",
                    ));
                }
                self.append_recovery_rollback(
                    lease,
                    receipt,
                    "beichen.recovery_first_profile_interrupted",
                )?;
                continue;
            }

            let source = source.ok_or_else(|| {
                BeichenRecoveryError::new("beichen.recovery_source_generation_missing")
            })?;
            let canonical_state = managed_directory_state(&self.canonical_root)?;
            let source_state = managed_directory_state(&source)?;
            let has_rollback_intent = self.rollback_intent_exists(receipt)?;
            match receipt.stage {
                BeichenTransactionStage::Begun
                | BeichenTransactionStage::PrimaryParked
                | BeichenTransactionStage::CandidateCopied
                | BeichenTransactionStage::CandidateInstalled
                    if canonical_state == ManagedDirectoryState::Directory
                        && source_state == ManagedDirectoryState::Missing
                        && has_rollback_intent =>
                {
                    if !self.restored_canonical_matches_intent(receipt)? {
                        return Err(BeichenRecoveryError::new(
                            "beichen.recovery_generation_state_ambiguous",
                        ));
                    }
                    self.freeze_staged_candidate(receipt, candidate.as_deref())?;
                }
                BeichenTransactionStage::Begun
                    if canonical_state == ManagedDirectoryState::Directory
                        && source_state == ManagedDirectoryState::Missing
                        && !has_rollback_intent =>
                {
                    let staged_candidate = candidate.as_deref().ok_or_else(|| {
                        BeichenRecoveryError::new("beichen.recovery_generation_state_ambiguous")
                    })?;
                    if managed_directory_state(staged_candidate)? != ManagedDirectoryState::Missing
                        || managed_directory_state(&self.staged_candidate_path(receipt))?
                            != ManagedDirectoryState::Missing
                        || managed_directory_state(&self.installed_candidate_path(receipt))?
                            != ManagedDirectoryState::Missing
                    {
                        return Err(BeichenRecoveryError::new(
                            "beichen.recovery_generation_state_ambiguous",
                        ));
                    }
                }
                BeichenTransactionStage::Begun
                | BeichenTransactionStage::PrimaryParked
                | BeichenTransactionStage::CandidateCopied
                    if canonical_state == ManagedDirectoryState::Missing
                        && source_state == ManagedDirectoryState::Directory =>
                {
                    self.freeze_staged_candidate(receipt, candidate.as_deref())?;
                    self.restore_source_generation(receipt, &source)?;
                }
                BeichenTransactionStage::CandidateCopied
                    if canonical_state == ManagedDirectoryState::Directory
                        && source_state == ManagedDirectoryState::Directory =>
                {
                    let staged_candidate = candidate.as_deref().ok_or_else(|| {
                        BeichenRecoveryError::new("beichen.recovery_generation_state_ambiguous")
                    })?;
                    if managed_directory_state(staged_candidate)? != ManagedDirectoryState::Missing
                        || !self.canonical_matches_installed_candidate(receipt)?
                    {
                        return Err(BeichenRecoveryError::new(
                            "beichen.recovery_generation_state_ambiguous",
                        ));
                    }
                    self.freeze_installed_candidate(receipt)?;
                    self.restore_source_generation(receipt, &source)?;
                }
                BeichenTransactionStage::CandidateInstalled
                    if canonical_state == ManagedDirectoryState::Directory
                        && source_state == ManagedDirectoryState::Directory =>
                {
                    if !self.canonical_matches_installed_candidate(receipt)? {
                        return Err(BeichenRecoveryError::new(
                            "beichen.recovery_generation_state_ambiguous",
                        ));
                    }
                    self.freeze_staged_candidate(receipt, candidate.as_deref())?;
                    self.freeze_installed_candidate(receipt)?;
                    self.restore_source_generation(receipt, &source)?;
                }
                BeichenTransactionStage::CandidateInstalled
                    if canonical_state == ManagedDirectoryState::Missing
                        && source_state == ManagedDirectoryState::Directory
                        && managed_directory_state(&self.installed_candidate_path(receipt))?
                            == ManagedDirectoryState::Directory =>
                {
                    self.freeze_staged_candidate(receipt, candidate.as_deref())?;
                    self.restore_source_generation(receipt, &source)?;
                }
                BeichenTransactionStage::CandidateInstalled
                    if canonical_state == ManagedDirectoryState::Missing
                        && source_state == ManagedDirectoryState::Directory =>
                {
                    let staged_candidate = candidate.as_deref().ok_or_else(|| {
                        BeichenRecoveryError::new("beichen.recovery_generation_state_ambiguous")
                    })?;
                    if managed_directory_state(staged_candidate)?
                        != ManagedDirectoryState::Directory
                        || !self.generation_root_matches_candidate(staged_candidate, receipt)?
                    {
                        return Err(BeichenRecoveryError::new(
                            "beichen.recovery_generation_state_ambiguous",
                        ));
                    }
                    self.freeze_staged_candidate(receipt, Some(staged_candidate))?;
                    self.restore_source_generation(receipt, &source)?;
                }
                _ => {
                    return Err(BeichenRecoveryError::new(
                        "beichen.recovery_generation_state_ambiguous",
                    ));
                }
            }
            self.append_recovery_rollback(
                lease,
                receipt,
                "beichen.recovery_interrupted_before_grant",
            )?;
        }
        Ok(())
    }

    fn canonical_matches_installed_candidate(
        &self,
        receipt: &GenerationReceipt,
    ) -> Result<bool, BeichenRecoveryError> {
        self.generation_root_matches_candidate(&self.canonical_root, receipt)
    }

    fn generation_root_matches_candidate(
        &self,
        root: &Path,
        receipt: &GenerationReceipt,
    ) -> Result<bool, BeichenRecoveryError> {
        let marker_path = root.join(GENERATION_MARKER);
        let metadata = match fs::symlink_metadata(&marker_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(BeichenRecoveryError::io(
                    "beichen.recovery_generation_state_ambiguous",
                    error,
                ));
            }
        };
        if !metadata.is_file()
            || is_unsafe_filesystem_entry(&marker_path, &metadata)
            || metadata.len() > MAX_JOURNAL_LINE_BYTES as u64
        {
            return Ok(false);
        }
        let encoded = fs::read(&marker_path).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_generation_state_ambiguous", error)
        })?;
        let Ok(marker) = serde_json::from_slice::<GenerationMarker>(&encoded) else {
            return Ok(false);
        };
        Ok(marker.schema_version == RECOVERY_SCHEMA_VERSION
            && marker.generation_id == receipt.transaction_id
            && marker.generation_kind == receipt.generation_kind
            && marker.owner_digest == owner_digest(&self.person_id)
            && marker.origin_role == "normal_candidate"
            && marker.origin_transaction_id == receipt.transaction_id
            && marker.person_id == self.person_id)
    }

    fn rollback_intent_path(&self, receipt: &GenerationReceipt) -> PathBuf {
        self.transactions_root
            .join(&receipt.transaction_id)
            .join(ROLLBACK_INTENT_FILE)
    }

    fn rollback_intent_exists(
        &self,
        receipt: &GenerationReceipt,
    ) -> Result<bool, BeichenRecoveryError> {
        let intent_path = self.rollback_intent_path(receipt);
        match fs::symlink_metadata(&intent_path) {
            Ok(metadata)
                if metadata.is_file() && !is_unsafe_filesystem_entry(&intent_path, &metadata) =>
            {
                Ok(true)
            }
            Ok(_) => Err(BeichenRecoveryError::new(
                "beichen.recovery_generation_state_ambiguous",
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(BeichenRecoveryError::io(
                "beichen.recovery_generation_state_ambiguous",
                error,
            )),
        }
    }

    fn read_rollback_intent(
        &self,
        receipt: &GenerationReceipt,
    ) -> Result<RollbackIntent, BeichenRecoveryError> {
        let path = self.rollback_intent_path(receipt);
        let bytes = fs::read(&path).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_generation_state_ambiguous", error)
        })?;
        if bytes.len() > MAX_JOURNAL_LINE_BYTES {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_generation_state_ambiguous",
            ));
        }
        let intent: RollbackIntent = serde_json::from_slice(&bytes).map_err(|_| {
            BeichenRecoveryError::new("beichen.recovery_generation_state_ambiguous")
        })?;
        let source_name = receipt.source_name.as_deref().ok_or_else(|| {
            BeichenRecoveryError::new("beichen.recovery_generation_state_ambiguous")
        })?;
        if intent.schema_version != RECOVERY_SCHEMA_VERSION
            || intent.transaction_id != receipt.transaction_id
            || intent.person_id != self.person_id
            || intent.source_name != source_name
            || intent.observed_stage != receipt.stage
            || !valid_sha256(&intent.source_tree_sha256)
        {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_generation_state_ambiguous",
            ));
        }
        Ok(intent)
    }

    fn ensure_rollback_intent(
        &self,
        receipt: &GenerationReceipt,
        source: &Path,
    ) -> Result<RollbackIntent, BeichenRecoveryError> {
        let summary = summarize_tree(source)?;
        if self.rollback_intent_exists(receipt)? {
            let intent = self.read_rollback_intent(receipt)?;
            if !summary_matches_intent(&summary, &intent) {
                return Err(BeichenRecoveryError::new(
                    "beichen.recovery_generation_state_ambiguous",
                ));
            }
            return Ok(intent);
        }
        let source_name = receipt.source_name.as_deref().ok_or_else(|| {
            BeichenRecoveryError::new("beichen.recovery_generation_state_ambiguous")
        })?;
        let intent = RollbackIntent {
            schema_version: RECOVERY_SCHEMA_VERSION,
            transaction_id: receipt.transaction_id.clone(),
            person_id: self.person_id.clone(),
            source_name: source_name.to_owned(),
            observed_stage: receipt.stage,
            source_files: summary.files,
            source_bytes: summary.bytes,
            source_tree_sha256: summary.tree_sha256,
            created_at_unix_ms: unix_time_ms(),
        };
        write_json_atomic(&self.rollback_intent_path(receipt), &intent)?;
        Ok(intent)
    }

    fn restored_canonical_matches_intent(
        &self,
        receipt: &GenerationReceipt,
    ) -> Result<bool, BeichenRecoveryError> {
        let intent = self.read_rollback_intent(receipt)?;
        let summary = summarize_tree(&self.canonical_root)?;
        Ok(summary_matches_intent(&summary, &intent))
    }

    fn restore_source_generation(
        &self,
        receipt: &GenerationReceipt,
        source: &Path,
    ) -> Result<(), BeichenRecoveryError> {
        self.ensure_rollback_intent(receipt, source)?;
        durable_rename(source, &self.canonical_root).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_source_restore_failed", error)
        })
    }

    fn freeze_installed_candidate(
        &self,
        receipt: &GenerationReceipt,
    ) -> Result<(), BeichenRecoveryError> {
        fs::create_dir_all(&self.incidents_root).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_control_unavailable", error)
        })?;
        let frozen = self.installed_candidate_path(receipt);
        match fs::symlink_metadata(&frozen) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => {
                return Err(BeichenRecoveryError::new(
                    "beichen.recovery_generation_state_ambiguous",
                ));
            }
            Err(error) => {
                return Err(BeichenRecoveryError::io(
                    "beichen.recovery_generation_state_ambiguous",
                    error,
                ));
            }
        }
        durable_rename(&self.canonical_root, &frozen).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_candidate_freeze_failed", error)
        })
    }

    fn installed_candidate_path(&self, receipt: &GenerationReceipt) -> PathBuf {
        self.incidents_root
            .join(format!("{}-interrupted-candidate", receipt.transaction_id))
    }

    fn staged_candidate_path(&self, receipt: &GenerationReceipt) -> PathBuf {
        self.incidents_root
            .join(format!("{}-staged-candidate", receipt.transaction_id))
    }

    fn freeze_staged_candidate(
        &self,
        receipt: &GenerationReceipt,
        candidate: Option<&Path>,
    ) -> Result<(), BeichenRecoveryError> {
        let Some(candidate) = candidate else {
            return Ok(());
        };
        match managed_directory_state(candidate)? {
            ManagedDirectoryState::Missing => Ok(()),
            ManagedDirectoryState::Directory => {
                fs::create_dir_all(&self.incidents_root).map_err(|error| {
                    BeichenRecoveryError::io("beichen.recovery_control_unavailable", error)
                })?;
                let frozen = self.staged_candidate_path(receipt);
                match fs::symlink_metadata(&frozen) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Ok(_) => {
                        return Err(BeichenRecoveryError::new(
                            "beichen.recovery_generation_state_ambiguous",
                        ));
                    }
                    Err(error) => {
                        return Err(BeichenRecoveryError::io(
                            "beichen.recovery_generation_state_ambiguous",
                            error,
                        ));
                    }
                }
                durable_rename(candidate, &frozen).map_err(|error| {
                    BeichenRecoveryError::io("beichen.recovery_candidate_freeze_failed", error)
                })
            }
        }
    }

    fn append_recovery_rollback(
        &self,
        lease: &BeichenProfileWriterLease,
        receipt: &GenerationReceipt,
        diagnostic_code: &str,
    ) -> Result<(), BeichenRecoveryError> {
        self.append_receipt(
            lease,
            GenerationReceipt {
                schema_version: RECOVERY_SCHEMA_VERSION,
                sequence: 0,
                transaction_id: receipt.transaction_id.clone(),
                person_id: self.person_id.clone(),
                stage: BeichenTransactionStage::RolledBack,
                generation_kind: receipt.generation_kind,
                source_name: receipt.source_name.clone(),
                candidate_name: receipt.candidate_name.clone(),
                incident_id: receipt.incident_id.clone(),
                diagnostic_code: Some(diagnostic_code.to_owned()),
                copied_files: receipt.copied_files,
                copied_bytes: receipt.copied_bytes,
                tree_sha256: receipt.tree_sha256.clone(),
                occurred_at_unix_ms: unix_time_ms(),
            },
        )?;
        Ok(())
    }

    pub(crate) fn prepare_normal_generation(
        &self,
        lease: &BeichenProfileWriterLease,
    ) -> Result<PreparedBeichenGeneration, BeichenRecoveryError> {
        self.assert_lease(lease)?;
        self.recover_interrupted_transactions(lease)?;
        self.verify_supported_filesystem()?;
        self.materialize_control_root()?;

        if managed_directory_state(&self.canonical_root)? == ManagedDirectoryState::Missing {
            if self.has_recovery_evidence()? {
                return Err(BeichenRecoveryError::new(
                    "beichen.recovery_canonical_missing_with_history",
                ));
            }
            fs::create_dir_all(&self.canonical_root).map_err(|error| {
                BeichenRecoveryError::io("beichen.profile_initialize_failed", error)
            })?;
            let transaction_id = new_identifier("first");
            write_generation_marker(
                &self.canonical_root,
                &GenerationMarker {
                    schema_version: RECOVERY_SCHEMA_VERSION,
                    generation_id: transaction_id.clone(),
                    generation_kind: BeichenGenerationKind::FirstProfile,
                    owner_digest: owner_digest(&self.person_id),
                    origin_role: "normal_candidate".to_owned(),
                    origin_transaction_id: transaction_id.clone(),
                    person_id: self.person_id.clone(),
                    created_at_unix_ms: unix_time_ms(),
                },
            )?;
            let installed_receipt = GenerationReceipt {
                schema_version: RECOVERY_SCHEMA_VERSION,
                sequence: 0,
                transaction_id: transaction_id.clone(),
                person_id: self.person_id.clone(),
                stage: BeichenTransactionStage::CandidateInstalled,
                generation_kind: BeichenGenerationKind::FirstProfile,
                source_name: None,
                candidate_name: None,
                incident_id: None,
                diagnostic_code: None,
                copied_files: Some(0),
                copied_bytes: Some(0),
                tree_sha256: None,
                occurred_at_unix_ms: unix_time_ms(),
            };
            let candidate_receipt_sha256 = self.append_receipt(lease, installed_receipt)?;
            return Ok(PreparedBeichenGeneration {
                transaction_id,
                canonical_root: self.canonical_root.clone(),
                source_generation: None,
                generation_kind: BeichenGenerationKind::FirstProfile,
                candidate_receipt_sha256,
                effects_granted: false,
            });
        }

        let legacy = !self.canonical_root.join(GENERATION_MARKER).is_file();
        let generation_kind = if legacy {
            BeichenGenerationKind::LegacyAdoption
        } else {
            BeichenGenerationKind::ProtectedNormal
        };
        let transaction_id = new_identifier("normal");
        let source_name = format!("{transaction_id}-source");
        let candidate_name = "candidate".to_owned();
        let transaction_root = self.transactions_root.join(&transaction_id);
        let candidate_root = transaction_root.join(&candidate_name);
        let source_root = self.generations_root.join(&source_name);
        fs::create_dir_all(&transaction_root).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_transaction_create_failed", error)
        })?;
        self.append_receipt(
            lease,
            GenerationReceipt {
                schema_version: RECOVERY_SCHEMA_VERSION,
                sequence: 0,
                transaction_id: transaction_id.clone(),
                person_id: self.person_id.clone(),
                stage: BeichenTransactionStage::Begun,
                generation_kind,
                source_name: Some(source_name.clone()),
                candidate_name: Some(candidate_name.clone()),
                incident_id: None,
                diagnostic_code: None,
                copied_files: None,
                copied_bytes: None,
                tree_sha256: None,
                occurred_at_unix_ms: unix_time_ms(),
            },
        )?;

        durable_rename(&self.canonical_root, &source_root).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_primary_park_failed", error)
        })?;
        let parked_receipt = GenerationReceipt {
            schema_version: RECOVERY_SCHEMA_VERSION,
            sequence: 0,
            transaction_id: transaction_id.clone(),
            person_id: self.person_id.clone(),
            stage: BeichenTransactionStage::PrimaryParked,
            generation_kind,
            source_name: Some(source_name.clone()),
            candidate_name: Some(candidate_name.clone()),
            incident_id: None,
            diagnostic_code: None,
            copied_files: None,
            copied_bytes: None,
            tree_sha256: None,
            occurred_at_unix_ms: unix_time_ms(),
        };
        self.append_receipt(lease, parked_receipt.clone())?;

        let summary = match copy_tree_verified(&source_root, &candidate_root) {
            Ok(summary) => summary,
            Err(error) => {
                // Preserve the same crash-reentrant rollback protocol used at
                // startup. A best-effort rename here can otherwise strand a
                // PrimaryParked receipt with no source and no durable intent.
                self.freeze_staged_candidate(&parked_receipt, Some(&candidate_root))?;
                self.restore_source_generation(&parked_receipt, &source_root)?;
                self.append_recovery_rollback(
                    lease,
                    &parked_receipt,
                    "beichen.recovery_copy_failed_before_grant",
                )?;
                return Err(error);
            }
        };
        write_generation_marker(
            &candidate_root,
            &GenerationMarker {
                schema_version: RECOVERY_SCHEMA_VERSION,
                generation_id: transaction_id.clone(),
                generation_kind,
                owner_digest: owner_digest(&self.person_id),
                origin_role: "normal_candidate".to_owned(),
                origin_transaction_id: transaction_id.clone(),
                person_id: self.person_id.clone(),
                created_at_unix_ms: unix_time_ms(),
            },
        )?;
        self.append_receipt(
            lease,
            GenerationReceipt {
                schema_version: RECOVERY_SCHEMA_VERSION,
                sequence: 0,
                transaction_id: transaction_id.clone(),
                person_id: self.person_id.clone(),
                stage: BeichenTransactionStage::CandidateCopied,
                generation_kind,
                source_name: Some(source_name.clone()),
                candidate_name: Some(candidate_name.clone()),
                incident_id: None,
                diagnostic_code: None,
                copied_files: Some(summary.files),
                copied_bytes: Some(summary.bytes),
                tree_sha256: Some(summary.tree_sha256.clone()),
                occurred_at_unix_ms: unix_time_ms(),
            },
        )?;

        durable_rename(&candidate_root, &self.canonical_root).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_candidate_install_failed", error)
        })?;
        let installed_receipt = GenerationReceipt {
            schema_version: RECOVERY_SCHEMA_VERSION,
            sequence: 0,
            transaction_id: transaction_id.clone(),
            person_id: self.person_id.clone(),
            stage: BeichenTransactionStage::CandidateInstalled,
            generation_kind,
            source_name: Some(source_name),
            candidate_name: Some(candidate_name),
            incident_id: None,
            diagnostic_code: None,
            copied_files: Some(summary.files),
            copied_bytes: Some(summary.bytes),
            tree_sha256: Some(summary.tree_sha256),
            occurred_at_unix_ms: unix_time_ms(),
        };
        let candidate_receipt_sha256 = self.append_receipt(lease, installed_receipt)?;
        Ok(PreparedBeichenGeneration {
            transaction_id,
            canonical_root: self.canonical_root.clone(),
            source_generation: Some(source_root),
            generation_kind,
            candidate_receipt_sha256,
            effects_granted: false,
        })
    }

    fn has_recovery_evidence(&self) -> Result<bool, BeichenRecoveryError> {
        if self.journal_path.exists() || self.active_incident_path.exists() {
            return Ok(true);
        }
        for directory in [
            &self.transactions_root,
            &self.generations_root,
            &self.incidents_root,
            &self.repair_shells_root,
            &self.recovery_attempts_root,
        ] {
            let mut entries = fs::read_dir(directory).map_err(|error| {
                BeichenRecoveryError::io("beichen.recovery_control_unavailable", error)
            })?;
            if entries
                .next()
                .transpose()
                .map_err(|error| {
                    BeichenRecoveryError::io("beichen.recovery_control_unavailable", error)
                })?
                .is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn record_effects_granted(
        &self,
        lease: &BeichenProfileWriterLease,
        prepared: &mut PreparedBeichenGeneration,
    ) -> Result<String, BeichenRecoveryError> {
        self.assert_lease(lease)?;
        self.validate_prepared(prepared)?;
        // Once the commit receipt write begins, an I/O error cannot prove that
        // the receipt was not durably appended. Keep the transaction on the
        // forward-repair path rather than risking restoration over committed
        // state after an ambiguous sync result.
        prepared.effects_granted = true;
        self.append_transition(
            lease,
            prepared,
            BeichenTransactionStage::EffectsGranted,
            None,
            None,
        )
    }

    pub(crate) fn record_normal_ready(
        &self,
        lease: &BeichenProfileWriterLease,
        prepared: &PreparedBeichenGeneration,
    ) -> Result<Option<String>, BeichenRecoveryError> {
        self.assert_lease(lease)?;
        self.validate_prepared(prepared)?;
        if !prepared.effects_granted {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_effects_grant_missing",
            ));
        }
        // Bind the incident to this publication before the NormalReady receipt.
        // Startup can then decide either side of every crash window from the
        // receipt for this exact transaction rather than from wall-clock time.
        let publishing_incident = if let Some(mut incident) = self.current_incident()? {
            incident.state = BeichenIncidentState::Publishing;
            incident.transaction_id = Some(prepared.transaction_id.clone());
            self.write_incident(&incident)?;
            Some(incident)
        } else {
            None
        };
        self.append_transition(
            lease,
            prepared,
            BeichenTransactionStage::NormalReady,
            None,
            None,
        )?;
        let resolved_incident_id = if let Some(mut incident) = publishing_incident {
            incident.state = BeichenIncidentState::Resolved;
            self.write_incident(&incident)?;
            Some(incident.incident_id)
        } else {
            None
        };
        Ok(resolved_incident_id)
    }

    pub(crate) fn record_start_failure(
        &self,
        lease: &BeichenProfileWriterLease,
        prepared: &PreparedBeichenGeneration,
        diagnostic_code: &str,
        component: Option<&str>,
        logical_path: Option<&str>,
    ) -> Result<BeichenIncidentSummary, BeichenRecoveryError> {
        self.assert_lease(lease)?;
        self.validate_prepared(prepared)?;
        let diagnostic_code = normalized_code(diagnostic_code);
        let incident = self.new_incident(
            &diagnostic_code,
            component,
            logical_path,
            Some(&prepared.transaction_id),
        )?;
        if prepared.effects_granted {
            self.append_transition(
                lease,
                prepared,
                BeichenTransactionStage::ForwardRepairRequired,
                Some(&incident.incident_id),
                Some(&diagnostic_code),
            )?;
        } else {
            self.rollback_before_grant(
                lease,
                prepared,
                Some(&incident.incident_id),
                &diagnostic_code,
            )?;
        }
        self.write_incident(&incident)?;
        Ok(incident)
    }

    pub(crate) fn record_framework_failure(
        &self,
        diagnostic_code: &str,
        component: Option<&str>,
        logical_path: Option<&str>,
    ) -> Result<BeichenIncidentSummary, BeichenRecoveryError> {
        self.materialize_control_root()?;
        let incident = self.new_incident(
            &normalized_code(diagnostic_code),
            component,
            logical_path,
            None,
        )?;
        self.write_incident(&incident)?;
        Ok(incident)
    }

    pub(crate) fn prepare_repair_shell(
        &self,
        lease: &BeichenProfileWriterLease,
        incident: &mut BeichenIncidentSummary,
    ) -> Result<PreparedBeichenRepairShell, BeichenRecoveryError> {
        self.assert_lease(lease)?;
        incident.validate()?;
        if incident.person_id != self.person_id {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_incident_owner_mismatch",
            ));
        }
        if matches!(
            incident.state,
            BeichenIncidentState::Publishing | BeichenIncidentState::Resolved
        ) {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_incident_state_invalid",
            ));
        }
        if incident.state != BeichenIncidentState::RepairRequired {
            incident.state = BeichenIncidentState::RepairRequired;
        }
        self.write_incident(incident)?;
        let shell_root = self.repair_shells_root.join(&incident.incident_id);
        let repair_generation = format!("repair-{}", incident.incident_id);
        match managed_directory_state(&shell_root)? {
            ManagedDirectoryState::Missing => {
                fs::create_dir_all(&shell_root).map_err(|error| {
                    BeichenRecoveryError::io("beichen.repair_shell_create_failed", error)
                })?;
            }
            ManagedDirectoryState::Directory => {}
        }
        write_repair_shell_marker(
            &shell_root,
            &RepairShellMarker {
                schema_version: RECOVERY_SCHEMA_VERSION,
                repair_generation: repair_generation.clone(),
                incident_id: incident.incident_id.clone(),
                generation_kind: BeichenGenerationKind::RepairShell,
                owner_digest: owner_digest(&self.person_id),
                origin_role: "repair_shell".to_owned(),
                origin_transaction_id: incident
                    .transaction_id
                    .clone()
                    .unwrap_or_else(|| incident.incident_id.clone()),
                person_id: self.person_id.clone(),
                created_at_unix_ms: incident.occurred_at_unix_ms,
            },
        )?;
        let context = shell_root.join("incident-context.json");
        write_json_atomic(&context, incident)?;
        let marker_path = shell_root.join(REPAIR_SHELL_MARKER);
        let marker_receipt_sha256 = sha256_file(&marker_path)?;
        Ok(PreparedBeichenRepairShell {
            incident_id: incident.incident_id.clone(),
            repair_generation,
            root: shell_root,
            marker_receipt_sha256,
        })
    }

    pub(crate) fn record_repair_ready(
        &self,
        incident: &BeichenIncidentSummary,
    ) -> Result<BeichenIncidentSummary, BeichenRecoveryError> {
        incident.validate()?;
        if incident.person_id != self.person_id
            || !matches!(
                incident.state,
                BeichenIncidentState::RepairRequired | BeichenIncidentState::RepairReady
            )
        {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_incident_state_invalid",
            ));
        }
        if incident.state == BeichenIncidentState::RepairReady {
            return Ok(incident.clone());
        }
        let mut ready = incident.clone();
        ready.state = BeichenIncidentState::RepairReady;
        self.write_incident(&ready)?;
        Ok(ready)
    }

    pub(crate) fn current_incident(
        &self,
    ) -> Result<Option<BeichenIncidentSummary>, BeichenRecoveryError> {
        let incident = self.read_incident_file()?;
        let receipts = self.read_journal()?;
        authoritative_incident_view(&self.person_id, incident, &receipts)
    }

    pub(crate) fn recover_startup_state(
        &self,
        lease: &BeichenProfileWriterLease,
    ) -> Result<Option<BeichenIncidentSummary>, BeichenRecoveryError> {
        self.assert_lease(lease)?;
        self.recover_interrupted_transactions(lease)?;
        let incident = self.current_incident()?;
        if let Some(incident) = incident.as_ref()
            && incident.diagnostic_code == "beichen.recovery_cleanup_pending"
        {
            self.cleanup_after_stable_normal(Some(&incident.incident_id))?;
            return self.current_incident();
        }
        Ok(incident)
    }

    fn read_incident_file(&self) -> Result<Option<BeichenIncidentSummary>, BeichenRecoveryError> {
        if !self.active_incident_path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(&self.active_incident_path).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_incident_read_failed", error)
        })?;
        if bytes.len() > MAX_JOURNAL_LINE_BYTES {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_incident_invalid",
            ));
        }
        let incident: BeichenIncidentSummary = serde_json::from_slice(&bytes)
            .map_err(|_| BeichenRecoveryError::new("beichen.recovery_incident_invalid"))?;
        incident.validate()?;
        if incident.person_id != self.person_id {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_incident_owner_mismatch",
            ));
        }
        Ok(Some(incident))
    }

    fn reconcile_incident_with_journal(
        &self,
        receipts: &[GenerationReceipt],
    ) -> Result<(), BeichenRecoveryError> {
        let current = self.read_incident_file()?;
        let authoritative =
            authoritative_incident_view(&self.person_id, current.clone(), receipts)?;
        if authoritative != current
            && let Some(authoritative) = authoritative
        {
            self.write_incident(&authoritative)?;
        }
        Ok(())
    }

    pub(crate) fn record_repair_effects_granted(
        &self,
        prepared: &PreparedBeichenRepairShell,
    ) -> Result<String, BeichenRecoveryError> {
        if !valid_identifier(&prepared.incident_id, 128)
            || !valid_identifier(&prepared.repair_generation, 128)
            || prepared.root != self.repair_shells_root.join(&prepared.incident_id)
            || !prepared.root.is_dir()
        {
            return Err(BeichenRecoveryError::new(
                "beichen.repair_shell_binding_invalid",
            ));
        }
        let receipt = RepairEffectsGrantReceipt {
            schema_version: RECOVERY_SCHEMA_VERSION,
            incident_id: prepared.incident_id.clone(),
            repair_generation: prepared.repair_generation.clone(),
            person_id: self.person_id.clone(),
            occurred_at_unix_ms: unix_time_ms(),
        };
        let path = prepared.root.join(REPAIR_EFFECTS_GRANT_FILE);
        write_json_atomic(&path, &receipt)?;
        sha256_file(&path)
    }

    pub(crate) fn cleanup_after_stable_normal(
        &self,
        incident_id: Option<&str>,
    ) -> Result<(), BeichenRecoveryError> {
        if incident_id.is_some_and(|incident_id| !valid_identifier(incident_id, 128)) {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_incident_invalid",
            ));
        }
        for entry in fs::read_dir(&self.repair_shells_root)
            .map_err(|error| BeichenRecoveryError::io("beichen.recovery_cleanup_failed", error))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| BeichenRecoveryError::io("beichen.recovery_cleanup_failed", error))?
        {
            let shell = entry.path();
            if self.repair_shell_is_owned(&shell)? {
                remove_managed_tree(&self.control_root, &shell)?;
            }
        }
        let removable_incident = self.current_incident()?.filter(|incident| {
            incident_id.is_none_or(|expected| expected == incident.incident_id)
                && (incident.state == BeichenIncidentState::Resolved
                    || (incident_id.is_some()
                        && incident.diagnostic_code == "beichen.recovery_cleanup_pending"))
        });
        self.retain_recent_rollbacks(ORDINARY_ROLLBACK_RETENTION)?;
        if let Some(removable_incident) = removable_incident {
            let _writer = self
                .journal_writer
                .lock()
                .map_err(|_| BeichenRecoveryError::new("beichen.recovery_cleanup_failed"))?;
            if self.read_incident_file()?.as_ref() == Some(&removable_incident) {
                let cleared_path = self
                    .incidents_root
                    .join(&removable_incident.incident_id)
                    .join(CLEARED_ACTIVE_INCIDENT_FILE);
                durable_replace_file(&self.active_incident_path, &cleared_path).map_err(
                    |error| BeichenRecoveryError::io("beichen.recovery_cleanup_failed", error),
                )?;
            }
        }
        Ok(())
    }

    fn repair_shell_is_owned(&self, shell: &Path) -> Result<bool, BeichenRecoveryError> {
        let Some(directory_name) = shell.file_name().and_then(|name| name.to_str()) else {
            return Ok(false);
        };
        if !valid_identifier(directory_name, 128) {
            return Ok(false);
        }
        let metadata = fs::symlink_metadata(shell)
            .map_err(|error| BeichenRecoveryError::io("beichen.recovery_cleanup_failed", error))?;
        if !metadata.is_dir() || is_unsafe_filesystem_entry(shell, &metadata) {
            return Ok(false);
        }
        let marker_path = shell.join(REPAIR_SHELL_MARKER);
        let marker_metadata = match fs::symlink_metadata(&marker_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => {
                return Err(BeichenRecoveryError::io(
                    "beichen.recovery_cleanup_failed",
                    error,
                ));
            }
        };
        if !marker_metadata.is_file()
            || is_unsafe_filesystem_entry(&marker_path, &marker_metadata)
            || marker_metadata.len() > MAX_JOURNAL_LINE_BYTES as u64
        {
            return Ok(false);
        }
        let encoded = fs::read(marker_path)
            .map_err(|error| BeichenRecoveryError::io("beichen.recovery_cleanup_failed", error))?;
        let Ok(marker) = serde_json::from_slice::<RepairShellMarker>(&encoded) else {
            return Ok(false);
        };
        Ok(marker.schema_version == RECOVERY_SCHEMA_VERSION
            && marker.incident_id == directory_name
            && marker.generation_kind == BeichenGenerationKind::RepairShell
            && marker.owner_digest == owner_digest(&self.person_id)
            && marker.origin_role == "repair_shell"
            && marker.person_id == self.person_id)
    }

    fn materialize_control_root(&self) -> Result<(), BeichenRecoveryError> {
        for directory in [
            &self.control_root,
            &self.transactions_root,
            &self.generations_root,
            &self.incidents_root,
            &self.repair_shells_root,
            &self.recovery_attempts_root,
        ] {
            fs::create_dir_all(directory).map_err(|error| {
                BeichenRecoveryError::io("beichen.recovery_control_unavailable", error)
            })?;
        }
        Ok(())
    }

    fn verify_supported_filesystem(&self) -> Result<(), BeichenRecoveryError> {
        if !same_windows_volume(&self.canonical_root, &self.control_root) {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_cross_volume_unsupported",
            ));
        }
        #[cfg(windows)]
        {
            let filesystem = windows_filesystem_name(&self.control_root)?;
            if filesystem != "NTFS" && filesystem != "REFS" {
                return Err(BeichenRecoveryError::new(
                    "beichen.recovery_filesystem_unsupported",
                ));
            }
        }
        Ok(())
    }

    fn assert_lease(&self, lease: &BeichenProfileWriterLease) -> Result<(), BeichenRecoveryError> {
        if lease.lock_path != self.writer_lock_path
            || !Arc::ptr_eq(&lease.journal_writer, &self.journal_writer)
        {
            return Err(BeichenRecoveryError::new(
                "beichen.profile_writer_lease_mismatch",
            ));
        }
        Ok(())
    }

    fn validate_prepared(
        &self,
        prepared: &PreparedBeichenGeneration,
    ) -> Result<(), BeichenRecoveryError> {
        if prepared.canonical_root != self.canonical_root
            || !valid_identifier(&prepared.transaction_id, 128)
            || !valid_sha256(&prepared.candidate_receipt_sha256)
            || !self.canonical_root.is_dir()
        {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_generation_mismatch",
            ));
        }
        Ok(())
    }

    fn append_transition(
        &self,
        lease: &BeichenProfileWriterLease,
        prepared: &PreparedBeichenGeneration,
        stage: BeichenTransactionStage,
        incident_id: Option<&str>,
        diagnostic_code: Option<&str>,
    ) -> Result<String, BeichenRecoveryError> {
        let source_name = prepared.source_generation.as_ref().and_then(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
        });
        self.append_receipt(
            lease,
            GenerationReceipt {
                schema_version: RECOVERY_SCHEMA_VERSION,
                sequence: 0,
                transaction_id: prepared.transaction_id.clone(),
                person_id: self.person_id.clone(),
                stage,
                generation_kind: prepared.generation_kind,
                source_name,
                candidate_name: Some("candidate".to_owned()),
                incident_id: incident_id.map(str::to_owned),
                diagnostic_code: diagnostic_code.map(normalized_code),
                copied_files: None,
                copied_bytes: None,
                tree_sha256: None,
                occurred_at_unix_ms: unix_time_ms(),
            },
        )
    }

    fn rollback_before_grant(
        &self,
        lease: &BeichenProfileWriterLease,
        prepared: &PreparedBeichenGeneration,
        incident_id: Option<&str>,
        diagnostic_code: &str,
    ) -> Result<(), BeichenRecoveryError> {
        let Some(source) = prepared.source_generation.as_ref() else {
            self.append_transition(
                lease,
                prepared,
                BeichenTransactionStage::PrepareFailed,
                incident_id,
                Some(diagnostic_code),
            )?;
            return Ok(());
        };
        let incident_id = incident_id
            .ok_or_else(|| BeichenRecoveryError::new("beichen.recovery_incident_invalid"))?;
        if !source.is_dir() {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_source_generation_missing",
            ));
        }
        let source_name = source
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                BeichenRecoveryError::new("beichen.recovery_generation_state_ambiguous")
            })?;
        let recovery_receipt = GenerationReceipt {
            schema_version: RECOVERY_SCHEMA_VERSION,
            sequence: 0,
            transaction_id: prepared.transaction_id.clone(),
            person_id: self.person_id.clone(),
            stage: BeichenTransactionStage::CandidateInstalled,
            generation_kind: prepared.generation_kind,
            source_name: Some(source_name.to_owned()),
            candidate_name: Some("candidate".to_owned()),
            incident_id: Some(incident_id.to_owned()),
            diagnostic_code: Some(normalized_code(diagnostic_code)),
            copied_files: None,
            copied_bytes: None,
            tree_sha256: None,
            occurred_at_unix_ms: unix_time_ms(),
        };
        self.ensure_rollback_intent(&recovery_receipt, source)?;
        if managed_directory_state(&self.canonical_root)? == ManagedDirectoryState::Directory {
            if !self.canonical_matches_installed_candidate(&recovery_receipt)? {
                return Err(BeichenRecoveryError::new(
                    "beichen.recovery_generation_state_ambiguous",
                ));
            }
            self.freeze_installed_candidate(&recovery_receipt)?;
        } else if managed_directory_state(&self.installed_candidate_path(&recovery_receipt))?
            != ManagedDirectoryState::Directory
        {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_generation_state_ambiguous",
            ));
        }
        self.restore_source_generation(&recovery_receipt, source)?;
        self.append_transition(
            lease,
            prepared,
            BeichenTransactionStage::RolledBack,
            Some(incident_id),
            Some(diagnostic_code),
        )
        .map(|_| ())
    }

    fn new_incident(
        &self,
        diagnostic_code: &str,
        component: Option<&str>,
        logical_path: Option<&str>,
        transaction_id: Option<&str>,
    ) -> Result<BeichenIncidentSummary, BeichenRecoveryError> {
        let incident = BeichenIncidentSummary {
            schema_version: RECOVERY_SCHEMA_VERSION,
            incident_id: new_identifier("incident"),
            person_id: self.person_id.clone(),
            state: BeichenIncidentState::RepairRequired,
            diagnostic_code: normalized_code(diagnostic_code),
            component: component.map(|value| bounded_token(value, 128)),
            logical_path: logical_path.map(normalized_logical_path),
            transaction_id: transaction_id.map(str::to_owned),
            occurred_at_unix_ms: unix_time_ms(),
        };
        incident.validate()?;
        Ok(incident)
    }

    fn write_incident(
        &self,
        incident: &BeichenIncidentSummary,
    ) -> Result<(), BeichenRecoveryError> {
        incident.validate()?;
        let _writer = self
            .journal_writer
            .lock()
            .map_err(|_| BeichenRecoveryError::new("beichen.recovery_incident_write_failed"))?;
        let incident_root = self.incidents_root.join(&incident.incident_id);
        fs::create_dir_all(&incident_root).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_incident_write_failed", error)
        })?;
        write_json_atomic(&incident_root.join("incident.json"), incident)?;
        write_json_atomic(&self.active_incident_path, incident)
    }

    fn repair_incomplete_journal_tail(
        &self,
        lease: &BeichenProfileWriterLease,
    ) -> Result<(), BeichenRecoveryError> {
        self.assert_lease(lease)?;
        let _writer = lease
            .journal_writer
            .lock()
            .map_err(|_| BeichenRecoveryError::new("beichen.recovery_journal_write_failed"))?;
        let snapshot = self.inspect_journal()?;
        let Some(incomplete_tail) = snapshot.incomplete_tail else {
            return Ok(());
        };

        let quarantine_root = self.incidents_root.join("journal-tail-quarantine");
        fs::create_dir_all(&quarantine_root).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_control_unavailable", error)
        })?;
        if managed_directory_state(&quarantine_root)? != ManagedDirectoryState::Directory {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_generation_state_ambiguous",
            ));
        }
        let quarantine_path =
            quarantine_root.join(format!("{}.jsonl.partial", new_identifier("journal-tail")));
        let mut quarantine = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&quarantine_path)
            .map_err(|error| {
                BeichenRecoveryError::io("beichen.recovery_journal_write_failed", error)
            })?;
        quarantine.write_all(&incomplete_tail).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_journal_write_failed", error)
        })?;
        quarantine.sync_all().map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_journal_write_failed", error)
        })?;
        drop(quarantine);

        let mut options = OpenOptions::new();
        options.read(true).write(true);
        #[cfg(windows)]
        options.share_mode(0);
        let journal = options.open(&self.journal_path).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_journal_write_failed", error)
        })?;
        journal.set_len(snapshot.committed_len).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_journal_write_failed", error)
        })?;
        journal.sync_all().map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_journal_write_failed", error)
        })?;
        Ok(())
    }

    fn append_receipt(
        &self,
        lease: &BeichenProfileWriterLease,
        mut receipt: GenerationReceipt,
    ) -> Result<String, BeichenRecoveryError> {
        self.assert_lease(lease)?;
        if receipt.sequence != 0 {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_journal_invalid",
            ));
        }
        let _writer = lease
            .journal_writer
            .lock()
            .map_err(|_| BeichenRecoveryError::new("beichen.recovery_journal_write_failed"))?;
        let mut receipts = self.read_journal()?;
        receipt.sequence = receipts.last().map_or(Ok(1), |last| {
            last.sequence
                .checked_add(1)
                .ok_or_else(|| BeichenRecoveryError::new("beichen.recovery_journal_invalid"))
        })?;
        receipt.validate(&self.person_id)?;
        let encoded = serde_json::to_vec(&receipt)
            .map_err(|_| BeichenRecoveryError::new("beichen.recovery_journal_invalid"))?;
        if encoded.len() > MAX_JOURNAL_LINE_BYTES {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_journal_invalid",
            ));
        }
        let mut journal = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.journal_path)
            .map_err(|error| {
                BeichenRecoveryError::io("beichen.recovery_journal_write_failed", error)
            })?;
        journal.write_all(&encoded).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_journal_write_failed", error)
        })?;
        journal.write_all(b"\n").map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_journal_write_failed", error)
        })?;
        journal.sync_all().map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_journal_write_failed", error)
        })?;
        let journal_bytes = journal
            .metadata()
            .map_err(|error| {
                BeichenRecoveryError::io("beichen.recovery_journal_write_failed", error)
            })?
            .len();
        let receipt_hash = receipt_sha256(&receipt)?;
        let may_compact = matches!(
            receipt.stage,
            BeichenTransactionStage::NormalReady
                | BeichenTransactionStage::RolledBack
                | BeichenTransactionStage::ForwardRepairRequired
        );
        receipts.push(receipt);
        drop(journal);
        if may_compact
            && (journal_bytes > MAX_JOURNAL_FILE_BYTES
                || receipts.len() > MAX_RETAINED_TERMINAL_TRANSACTIONS * 2)
        {
            self.compact_journal_locked(&receipts)?;
        }
        Ok(receipt_hash)
    }

    fn compact_journal_locked(
        &self,
        receipts: &[GenerationReceipt],
    ) -> Result<(), BeichenRecoveryError> {
        let mut latest = BTreeMap::<String, GenerationReceipt>::new();
        for receipt in receipts {
            latest.insert(receipt.transaction_id.clone(), receipt.clone());
        }
        let mut nonterminal = Vec::new();
        let mut terminal = Vec::new();
        for receipt in latest.into_values() {
            if matches!(
                receipt.stage,
                BeichenTransactionStage::NormalReady
                    | BeichenTransactionStage::RolledBack
                    | BeichenTransactionStage::ForwardRepairRequired
            ) {
                terminal.push(receipt);
            } else {
                nonterminal.push(receipt);
            }
        }
        if nonterminal.len() > MAX_RETAINED_TERMINAL_TRANSACTIONS {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_journal_invalid",
            ));
        }
        terminal.sort_unstable_by_key(|receipt| receipt.sequence);
        let terminal_start = terminal
            .len()
            .saturating_sub(MAX_RETAINED_TERMINAL_TRANSACTIONS);
        let mut retained = nonterminal;
        retained.extend(terminal.into_iter().skip(terminal_start));
        retained.sort_unstable_by_key(|receipt| receipt.sequence);

        let temporary = self
            .control_root
            .join(format!(".{}.tmp", new_identifier("journal-compaction")));
        let mut compacted = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|error| {
                BeichenRecoveryError::io("beichen.recovery_journal_write_failed", error)
            })?;
        for (index, receipt) in retained.iter_mut().enumerate() {
            receipt.sequence = u64::try_from(index)
                .ok()
                .and_then(|index| index.checked_add(1))
                .ok_or_else(|| BeichenRecoveryError::new("beichen.recovery_journal_invalid"))?;
            receipt.validate(&self.person_id)?;
            let encoded = serde_json::to_vec(receipt)
                .map_err(|_| BeichenRecoveryError::new("beichen.recovery_journal_invalid"))?;
            if encoded.len() > MAX_JOURNAL_LINE_BYTES {
                return Err(BeichenRecoveryError::new(
                    "beichen.recovery_journal_invalid",
                ));
            }
            compacted.write_all(&encoded).map_err(|error| {
                BeichenRecoveryError::io("beichen.recovery_journal_write_failed", error)
            })?;
            compacted.write_all(b"\n").map_err(|error| {
                BeichenRecoveryError::io("beichen.recovery_journal_write_failed", error)
            })?;
        }
        compacted.sync_all().map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_journal_write_failed", error)
        })?;
        drop(compacted);
        atomic_replace(&temporary, &self.journal_path)
    }

    fn read_journal(&self) -> Result<Vec<GenerationReceipt>, BeichenRecoveryError> {
        let snapshot = self.inspect_journal()?;
        if snapshot.incomplete_tail.is_some() {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_journal_invalid",
            ));
        }
        Ok(snapshot.receipts)
    }

    fn inspect_journal(&self) -> Result<JournalSnapshot, BeichenRecoveryError> {
        let metadata = match fs::symlink_metadata(&self.journal_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(JournalSnapshot {
                    receipts: Vec::new(),
                    committed_len: 0,
                    incomplete_tail: None,
                });
            }
            Err(error) => {
                return Err(BeichenRecoveryError::io(
                    "beichen.recovery_journal_read_failed",
                    error,
                ));
            }
        };
        if !metadata.is_file() || is_unsafe_filesystem_entry(&self.journal_path, &metadata) {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_journal_invalid",
            ));
        }
        if metadata.len() > MAX_JOURNAL_FILE_BYTES.saturating_mul(4) {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_journal_invalid",
            ));
        }
        let file = File::open(&self.journal_path).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_journal_read_failed", error)
        })?;
        let mut receipts = Vec::new();
        let mut expected_sequence = 1_u64;
        let mut committed_len = 0_u64;
        let mut reader = BufReader::new(file);
        loop {
            let mut line = Vec::new();
            let read = read_bounded_journal_line(&mut reader, &mut line)?;
            if read == 0 {
                break;
            }
            let terminated = line.last() == Some(&b'\n');
            if !terminated {
                if line.len() > MAX_JOURNAL_LINE_BYTES {
                    return Err(BeichenRecoveryError::new(
                        "beichen.recovery_journal_invalid",
                    ));
                }
                return Ok(JournalSnapshot {
                    receipts,
                    committed_len,
                    incomplete_tail: Some(line),
                });
            }
            committed_len = committed_len
                .checked_add(read as u64)
                .ok_or_else(|| BeichenRecoveryError::new("beichen.recovery_journal_invalid"))?;
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.len() > MAX_JOURNAL_LINE_BYTES {
                return Err(BeichenRecoveryError::new(
                    "beichen.recovery_journal_invalid",
                ));
            }
            if line.is_empty() {
                continue;
            }
            let receipt: GenerationReceipt = match serde_json::from_slice(&line) {
                Ok(receipt) => receipt,
                Err(_) => {
                    return Err(BeichenRecoveryError::new(
                        "beichen.recovery_journal_invalid",
                    ));
                }
            };
            receipt.validate(&self.person_id)?;
            if receipt.sequence != expected_sequence {
                return Err(BeichenRecoveryError::new(
                    "beichen.recovery_journal_invalid",
                ));
            }
            expected_sequence = expected_sequence
                .checked_add(1)
                .ok_or_else(|| BeichenRecoveryError::new("beichen.recovery_journal_invalid"))?;
            receipts.push(receipt);
        }
        Ok(JournalSnapshot {
            receipts,
            committed_len,
            incomplete_tail: None,
        })
    }

    fn retain_recent_rollbacks(&self, retain: usize) -> Result<(), BeichenRecoveryError> {
        let receipts = self.read_journal()?;
        let mut ready = receipts
            .iter()
            .filter(|receipt| receipt.stage == BeichenTransactionStage::NormalReady)
            .filter_map(|receipt| {
                receipt
                    .source_name
                    .as_ref()
                    .map(|name| (receipt.sequence, name.clone()))
            })
            .collect::<Vec<_>>();
        ready.sort_unstable_by_key(|(sequence, _)| *sequence);
        let remove_count = ready.len().saturating_sub(retain);
        for (_, name) in ready.into_iter().take(remove_count) {
            let path = self.generations_root.join(name);
            if path.exists() {
                remove_managed_tree(&self.control_root, &path)?;
            }
        }
        Ok(())
    }
}

fn read_bounded_journal_line<R: BufRead>(
    reader: &mut R,
    line: &mut Vec<u8>,
) -> Result<usize, BeichenRecoveryError> {
    let mut read = 0_usize;
    loop {
        let available = reader.fill_buf().map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_journal_read_failed", error)
        })?;
        if available.is_empty() {
            return Ok(read);
        }
        let chunk_len = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |index| index + 1);
        if line.len().saturating_add(chunk_len) > MAX_JOURNAL_LINE_BYTES + 2 {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_journal_invalid",
            ));
        }
        let terminated = available.get(chunk_len.saturating_sub(1)) == Some(&b'\n');
        line.extend_from_slice(&available[..chunk_len]);
        reader.consume(chunk_len);
        read = read
            .checked_add(chunk_len)
            .ok_or_else(|| BeichenRecoveryError::new("beichen.recovery_journal_invalid"))?;
        if terminated {
            return Ok(read);
        }
    }
}

fn copy_tree_verified(source: &Path, target: &Path) -> Result<CopySummary, BeichenRecoveryError> {
    if target.exists() || !source.is_dir() {
        return Err(BeichenRecoveryError::new(
            "beichen.recovery_copy_precondition_failed",
        ));
    }
    fs::create_dir_all(target)
        .map_err(|error| BeichenRecoveryError::io("beichen.recovery_copy_failed", error))?;
    let mut relative_files = Vec::new();
    collect_tree(source, source, target, &mut relative_files)?;
    relative_files.sort();
    let mut aggregate = Sha256::new();
    let mut summary = CopySummary::default();
    for relative in relative_files {
        let source_file = source.join(&relative);
        let target_file = target.join(&relative);
        let source_hash = sha256_file(&source_file)?;
        let target_hash = sha256_file(&target_file)?;
        if source_hash != target_hash {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_copy_verification_failed",
            ));
        }
        let metadata = fs::metadata(&source_file)
            .map_err(|error| BeichenRecoveryError::io("beichen.recovery_copy_failed", error))?;
        aggregate.update(relative.to_string_lossy().as_bytes());
        aggregate.update([0]);
        aggregate.update(source_hash.as_bytes());
        aggregate.update(metadata.len().to_le_bytes());
        summary.files = summary.files.saturating_add(1);
        summary.bytes = summary.bytes.saturating_add(metadata.len());
    }
    summary.tree_sha256 = format!("{:x}", aggregate.finalize());
    Ok(summary)
}

fn summarize_tree(root: &Path) -> Result<CopySummary, BeichenRecoveryError> {
    if managed_directory_state(root)? != ManagedDirectoryState::Directory {
        return Err(BeichenRecoveryError::new(
            "beichen.recovery_generation_state_ambiguous",
        ));
    }
    let mut relative_files = Vec::new();
    collect_existing_tree(root, root, &mut relative_files)?;
    relative_files.sort();
    let mut aggregate = Sha256::new();
    let mut summary = CopySummary::default();
    for relative in relative_files {
        let file = root.join(&relative);
        let hash = sha256_file(&file)?;
        let metadata = fs::metadata(&file).map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_generation_state_ambiguous", error)
        })?;
        aggregate.update(relative.to_string_lossy().as_bytes());
        aggregate.update([0]);
        aggregate.update(hash.as_bytes());
        aggregate.update(metadata.len().to_le_bytes());
        summary.files = summary.files.saturating_add(1);
        summary.bytes = summary.bytes.saturating_add(metadata.len());
    }
    summary.tree_sha256 = format!("{:x}", aggregate.finalize());
    Ok(summary)
}

fn collect_existing_tree(
    root: &Path,
    current: &Path,
    relative_files: &mut Vec<PathBuf>,
) -> Result<(), BeichenRecoveryError> {
    let metadata = fs::symlink_metadata(current).map_err(|error| {
        BeichenRecoveryError::io("beichen.recovery_generation_state_ambiguous", error)
    })?;
    if is_unsafe_filesystem_entry(current, &metadata) {
        return Err(BeichenRecoveryError::new(
            "beichen.recovery_generation_state_ambiguous",
        ));
    }
    if metadata.is_file() {
        let relative = current.strip_prefix(root).map_err(|_| {
            BeichenRecoveryError::new("beichen.recovery_generation_state_ambiguous")
        })?;
        validate_relative_path(relative)?;
        relative_files.push(relative.to_path_buf());
        return Ok(());
    }
    if !metadata.is_dir() {
        return Err(BeichenRecoveryError::new(
            "beichen.recovery_generation_state_ambiguous",
        ));
    }
    let entries = fs::read_dir(current)
        .map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_generation_state_ambiguous", error)
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_generation_state_ambiguous", error)
        })?;
    for entry in entries {
        collect_existing_tree(root, &entry.path(), relative_files)?;
    }
    Ok(())
}

fn summary_matches_intent(summary: &CopySummary, intent: &RollbackIntent) -> bool {
    summary.files == intent.source_files
        && summary.bytes == intent.source_bytes
        && summary.tree_sha256 == intent.source_tree_sha256
}

fn authoritative_incident_view(
    person_id: &str,
    incident: Option<BeichenIncidentSummary>,
    receipts: &[GenerationReceipt],
) -> Result<Option<BeichenIncidentSummary>, BeichenRecoveryError> {
    let newest_normal = receipts
        .iter()
        .filter(|receipt| receipt.stage == BeichenTransactionStage::NormalReady)
        .max_by_key(|receipt| receipt.sequence);
    let newest_forward = receipts
        .iter()
        .filter(|receipt| receipt.stage == BeichenTransactionStage::ForwardRepairRequired)
        .max_by_key(|receipt| receipt.sequence);
    if let Some(mut publishing) = incident
        .as_ref()
        .filter(|incident| incident.state == BeichenIncidentState::Publishing)
        .cloned()
    {
        let matching_normal = publishing
            .transaction_id
            .as_deref()
            .and_then(|transaction_id| {
                receipts
                    .iter()
                    .filter(|receipt| {
                        receipt.transaction_id == transaction_id
                            && receipt.stage == BeichenTransactionStage::NormalReady
                    })
                    .max_by_key(|receipt| receipt.sequence)
            });
        publishing.state = if matching_normal.is_some_and(|normal| {
            newest_forward.is_none_or(|forward| forward.sequence <= normal.sequence)
        }) {
            BeichenIncidentState::Resolved
        } else {
            BeichenIncidentState::RepairRequired
        };
        return Ok(Some(publishing));
    }
    let forward_is_authoritative = newest_forward.is_some_and(|forward| {
        newest_normal.is_none_or(|normal| forward.sequence > normal.sequence)
    });

    if forward_is_authoritative {
        let Some(forward) = newest_forward else {
            return Err(BeichenRecoveryError::new(
                "beichen.recovery_journal_invalid",
            ));
        };
        let incident_id = forward
            .incident_id
            .as_deref()
            .ok_or_else(|| BeichenRecoveryError::new("beichen.recovery_journal_invalid"))?;
        let diagnostic_code = forward
            .diagnostic_code
            .as_deref()
            .ok_or_else(|| BeichenRecoveryError::new("beichen.recovery_journal_invalid"))?;
        if let Some(mut incident) = incident {
            if incident.incident_id == incident_id
                && incident.transaction_id.as_deref() == Some(&forward.transaction_id)
            {
                incident.state = BeichenIncidentState::RepairRequired;
                incident.diagnostic_code = diagnostic_code.to_owned();
                return Ok(Some(incident));
            }
            // A repair worker or framework shutdown can legitimately replace
            // the forward incident. Any valid unresolved incident is the
            // conservative authority; wall-clock rollback must not erase it.
            if incident.state != BeichenIncidentState::Resolved {
                return Ok(Some(incident));
            }
        }
        let reconstructed = BeichenIncidentSummary {
            schema_version: RECOVERY_SCHEMA_VERSION,
            incident_id: incident_id.to_owned(),
            person_id: person_id.to_owned(),
            state: BeichenIncidentState::RepairRequired,
            diagnostic_code: diagnostic_code.to_owned(),
            component: None,
            logical_path: None,
            transaction_id: Some(forward.transaction_id.clone()),
            occurred_at_unix_ms: forward.occurred_at_unix_ms,
        };
        reconstructed.validate()?;
        return Ok(Some(reconstructed));
    }

    let Some(mut incident) = incident else {
        return Ok(None);
    };
    let normal_committed_after_incident = newest_normal.is_some_and(|normal| {
        incident.transaction_id.as_deref() == Some(normal.transaction_id.as_str())
            || receipts.iter().any(|receipt| {
                receipt.stage == BeichenTransactionStage::ForwardRepairRequired
                    && receipt.sequence < normal.sequence
                    && incident.transaction_id.as_deref() == Some(receipt.transaction_id.as_str())
                    && receipt.incident_id.as_deref() == Some(incident.incident_id.as_str())
            })
    });
    if normal_committed_after_incident {
        incident.state = BeichenIncidentState::Resolved;
        return Ok(Some(incident));
    }
    if incident.state == BeichenIncidentState::Resolved {
        return Err(BeichenRecoveryError::new(
            "beichen.recovery_incident_invalid",
        ));
    }
    Ok(Some(incident))
}

// Windows read-only is a file attribute; clearing it does not broaden the file ACL.
#[cfg(windows)]
#[allow(clippy::permissions_set_readonly_false)]
fn set_writable_file_permissions(
    path: &Path,
    mut permissions: fs::Permissions,
) -> std::io::Result<()> {
    permissions.set_readonly(false);
    fs::set_permissions(path, permissions)
}

#[cfg(unix)]
fn set_writable_file_permissions(
    path: &Path,
    mut permissions: fs::Permissions,
) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    permissions.set_mode(permissions.mode() | 0o200);
    fs::set_permissions(path, permissions)
}

fn collect_tree(
    source_root: &Path,
    source: &Path,
    target: &Path,
    relative_files: &mut Vec<PathBuf>,
) -> Result<(), BeichenRecoveryError> {
    let metadata = fs::symlink_metadata(source)
        .map_err(|error| BeichenRecoveryError::io("beichen.recovery_copy_failed", error))?;
    if is_unsafe_filesystem_entry(source, &metadata) {
        return Err(BeichenRecoveryError::new(
            "beichen.recovery_unsafe_filesystem_entry",
        ));
    }
    if metadata.is_file() {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| BeichenRecoveryError::io("beichen.recovery_copy_failed", error))?;
        }
        fs::copy(source, target)
            .map_err(|error| BeichenRecoveryError::io("beichen.recovery_copy_failed", error))?;
        let writable_permissions = fs::metadata(target)
            .map_err(|error| BeichenRecoveryError::io("beichen.recovery_copy_failed", error))?
            .permissions();
        if writable_permissions.readonly() {
            set_writable_file_permissions(target, writable_permissions)
                .map_err(|error| BeichenRecoveryError::io("beichen.recovery_copy_failed", error))?;
        }
        let sync_error = OpenOptions::new()
            .read(true)
            .write(true)
            .open(target)
            .and_then(|file| file.sync_all())
            .err();
        fs::set_permissions(target, metadata.permissions())
            .map_err(|error| BeichenRecoveryError::io("beichen.recovery_copy_failed", error))?;
        if let Some(error) = sync_error {
            return Err(BeichenRecoveryError::io(
                "beichen.recovery_copy_failed",
                error,
            ));
        }
        let relative = source
            .strip_prefix(source_root)
            .map_err(|_| BeichenRecoveryError::new("beichen.recovery_copy_precondition_failed"))?;
        validate_relative_path(relative)?;
        relative_files.push(relative.to_path_buf());
        return Ok(());
    }
    if !metadata.is_dir() {
        return Err(BeichenRecoveryError::new(
            "beichen.recovery_unsafe_filesystem_entry",
        ));
    }
    fs::create_dir_all(target)
        .map_err(|error| BeichenRecoveryError::io("beichen.recovery_copy_failed", error))?;
    let mut entries = fs::read_dir(source)
        .map_err(|error| BeichenRecoveryError::io("beichen.recovery_copy_failed", error))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| BeichenRecoveryError::io("beichen.recovery_copy_failed", error))?;
    entries.sort_unstable_by_key(|entry| entry.file_name());
    for entry in entries {
        collect_tree(
            source_root,
            &entry.path(),
            &target.join(entry.file_name()),
            relative_files,
        )?;
    }
    Ok(())
}

fn is_unsafe_filesystem_entry(path: &Path, metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        let attributes = metadata.file_attributes();
        if attributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_ENCRYPTED) != 0 {
            return true;
        }
        if metadata.is_file() {
            let multiple_links = File::open(path)
                .and_then(|file| winapi_util::file::information(&file))
                .map(|information| information.number_of_links() > 1)
                .unwrap_or(true);
            if multiple_links {
                return true;
            }
        }
    }
    #[cfg(not(windows))]
    let _ = path;
    false
}

fn managed_directory_state(path: &Path) -> Result<ManagedDirectoryState, BeichenRecoveryError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ManagedDirectoryState::Missing);
        }
        Err(error) => {
            return Err(BeichenRecoveryError::io(
                "beichen.recovery_generation_state_ambiguous",
                error,
            ));
        }
    };
    if !metadata.is_dir() || is_unsafe_filesystem_entry(path, &metadata) {
        return Err(BeichenRecoveryError::new(
            "beichen.recovery_generation_state_ambiguous",
        ));
    }
    Ok(ManagedDirectoryState::Directory)
}

fn sha256_file(path: &Path) -> Result<String, BeichenRecoveryError> {
    let mut file = File::open(path)
        .map_err(|error| BeichenRecoveryError::io("beichen.recovery_copy_failed", error))?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 128 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| BeichenRecoveryError::io("beichen.recovery_copy_failed", error))?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

fn receipt_sha256(receipt: &GenerationReceipt) -> Result<String, BeichenRecoveryError> {
    let encoded = serde_json::to_vec(receipt)
        .map_err(|_| BeichenRecoveryError::new("beichen.recovery_journal_invalid"))?;
    Ok(format!("{:x}", Sha256::digest(encoded)))
}

fn owner_digest(person_id: &str) -> String {
    format!("{:x}", Sha256::digest(person_id.as_bytes()))
}

fn write_generation_marker(
    root: &Path,
    marker: &GenerationMarker,
) -> Result<(), BeichenRecoveryError> {
    if marker.schema_version != RECOVERY_SCHEMA_VERSION
        || !valid_identifier(&marker.generation_id, 128)
        || !valid_sha256(&marker.owner_digest)
        || !valid_identifier(&marker.origin_role, 128)
        || !valid_identifier(&marker.origin_transaction_id, 128)
        || !valid_person_id(&marker.person_id)
    {
        return Err(BeichenRecoveryError::new(
            "beichen.recovery_generation_marker_invalid",
        ));
    }
    write_json_atomic(&root.join(GENERATION_MARKER), marker)
}

fn write_repair_shell_marker(
    root: &Path,
    marker: &RepairShellMarker,
) -> Result<(), BeichenRecoveryError> {
    if marker.schema_version != RECOVERY_SCHEMA_VERSION
        || !valid_identifier(&marker.repair_generation, 128)
        || !valid_identifier(&marker.incident_id, 128)
        || marker.generation_kind != BeichenGenerationKind::RepairShell
        || !valid_sha256(&marker.owner_digest)
        || !valid_identifier(&marker.origin_role, 128)
        || !valid_identifier(&marker.origin_transaction_id, 128)
        || !valid_person_id(&marker.person_id)
    {
        return Err(BeichenRecoveryError::new(
            "beichen.recovery_generation_marker_invalid",
        ));
    }
    write_json_atomic(&root.join(REPAIR_SHELL_MARKER), marker)
}

fn recovery_attempt_id_for_request(
    person_id: &str,
    request: &BeichenRecoveryAttemptRequest,
    guide_ref: &str,
) -> String {
    recovery_attempt_id_from_fields(
        person_id,
        &request.incident_id,
        &request.unit_id,
        &request.fault_code,
        &request.generation_ref,
        &request.evidence_ref,
        &request.evidence_sha256,
        guide_ref,
    )
}

fn recovery_attempt_id(receipt: &BeichenRecoveryAttemptReceipt) -> String {
    recovery_attempt_id_from_fields(
        &receipt.person_id,
        &receipt.incident_id,
        &receipt.unit_id,
        &receipt.fault_code,
        &receipt.generation_ref,
        &receipt.evidence_ref,
        &receipt.evidence_sha256,
        &receipt.guide_ref,
    )
}

#[allow(clippy::too_many_arguments)]
fn recovery_attempt_id_from_fields(
    person_id: &str,
    incident_id: &str,
    unit_id: &str,
    fault_code: &str,
    generation_ref: &str,
    evidence_ref: &str,
    evidence_sha256: &str,
    guide_ref: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"yichen.beichen.recovery-attempt.v1");
    for value in [
        person_id,
        incident_id,
        unit_id,
        fault_code,
        generation_ref,
        evidence_ref,
        evidence_sha256,
        guide_ref,
    ] {
        hasher.update((value.len() as u64).to_le_bytes());
        hasher.update(value.as_bytes());
    }
    format!("recovery-{:x}", hasher.finalize())
}

fn recovery_attempt_receipt_sha256(
    receipt: &BeichenRecoveryAttemptReceipt,
) -> Result<String, BeichenRecoveryError> {
    let mut unsigned = receipt.clone();
    unsigned.receipt_sha256.clear();
    let encoded = serde_json::to_vec(&unsigned)
        .map_err(|_| BeichenRecoveryError::new("beichen.recovery_attempt_receipt_invalid"))?;
    Ok(format!("{:x}", Sha256::digest(encoded)))
}

fn seal_recovery_attempt_receipt(
    receipt: &mut BeichenRecoveryAttemptReceipt,
) -> Result<(), BeichenRecoveryError> {
    receipt.receipt_sha256.clear();
    receipt.receipt_sha256 = recovery_attempt_receipt_sha256(receipt)?;
    Ok(())
}

fn advance_recovery_attempt_receipt(
    receipt: &mut BeichenRecoveryAttemptReceipt,
    closed: bool,
) -> Result<(), BeichenRecoveryError> {
    receipt.revision = receipt
        .revision
        .checked_add(1)
        .ok_or_else(|| BeichenRecoveryError::new("beichen.recovery_attempt_revision_conflict"))?;
    receipt.updated_at_unix_ms = unix_time_ms().max(receipt.updated_at_unix_ms);
    receipt.closed_at_unix_ms = closed.then_some(receipt.updated_at_unix_ms);
    seal_recovery_attempt_receipt(receipt)
}

fn read_recovery_attempt_file(
    path: &Path,
    person_id: &str,
) -> Result<Option<BeichenRecoveryAttemptReceipt>, BeichenRecoveryError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(BeichenRecoveryError::io(
                "beichen.recovery_attempt_read_failed",
                error,
            ));
        }
    };
    if !metadata.is_file()
        || is_unsafe_filesystem_entry(path, &metadata)
        || metadata.len() > MAX_RECOVERY_ATTEMPT_RECEIPT_BYTES
    {
        return Err(BeichenRecoveryError::new(
            "beichen.recovery_attempt_receipt_invalid",
        ));
    }
    let encoded = fs::read(path)
        .map_err(|error| BeichenRecoveryError::io("beichen.recovery_attempt_read_failed", error))?;
    let receipt = serde_json::from_slice::<BeichenRecoveryAttemptReceipt>(&encoded)
        .map_err(|_| BeichenRecoveryError::new("beichen.recovery_attempt_receipt_invalid"))?;
    receipt.validate(person_id)?;
    Ok(Some(receipt))
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), BeichenRecoveryError> {
    let parent = path
        .parent()
        .ok_or_else(|| BeichenRecoveryError::new("beichen.recovery_control_unavailable"))?;
    fs::create_dir_all(parent)
        .map_err(|error| BeichenRecoveryError::io("beichen.recovery_control_unavailable", error))?;
    let encoded = serde_json::to_vec_pretty(value)
        .map_err(|_| BeichenRecoveryError::new("beichen.recovery_metadata_invalid"))?;
    let temporary = parent.join(format!(".{}.tmp", new_identifier("metadata")));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|error| {
            BeichenRecoveryError::io("beichen.recovery_metadata_write_failed", error)
        })?;
    file.write_all(&encoded).map_err(|error| {
        BeichenRecoveryError::io("beichen.recovery_metadata_write_failed", error)
    })?;
    file.sync_all().map_err(|error| {
        BeichenRecoveryError::io("beichen.recovery_metadata_write_failed", error)
    })?;
    drop(file);
    atomic_replace(&temporary, path)
}

#[cfg(windows)]
fn durable_rename(source: &Path, target: &Path) -> std::io::Result<()> {
    durable_move(source, target, false)
}

#[cfg(not(windows))]
fn durable_rename(source: &Path, target: &Path) -> std::io::Result<()> {
    fs::rename(source, target)
}

#[cfg(windows)]
fn atomic_replace(source: &Path, target: &Path) -> Result<(), BeichenRecoveryError> {
    durable_move(source, target, true)
        .map_err(|error| BeichenRecoveryError::io("beichen.recovery_metadata_write_failed", error))
}

#[cfg(not(windows))]
fn atomic_replace(source: &Path, target: &Path) -> Result<(), BeichenRecoveryError> {
    fs::rename(source, target)
        .map_err(|error| BeichenRecoveryError::io("beichen.recovery_metadata_write_failed", error))
}

#[cfg(windows)]
fn durable_replace_file(source: &Path, target: &Path) -> std::io::Result<()> {
    durable_move(source, target, true)
}

#[cfg(not(windows))]
fn durable_replace_file(source: &Path, target: &Path) -> std::io::Result<()> {
    fs::rename(source, target)
}

fn remove_managed_tree(control_root: &Path, target: &Path) -> Result<(), BeichenRecoveryError> {
    let control = control_root
        .canonicalize()
        .map_err(|error| BeichenRecoveryError::io("beichen.recovery_cleanup_failed", error))?;
    let target = target
        .canonicalize()
        .map_err(|error| BeichenRecoveryError::io("beichen.recovery_cleanup_failed", error))?;
    if target == control || !target.starts_with(&control) {
        return Err(BeichenRecoveryError::new(
            "beichen.recovery_cleanup_target_invalid",
        ));
    }
    fs::remove_dir_all(&target)
        .map_err(|error| BeichenRecoveryError::io("beichen.recovery_cleanup_failed", error))
}

fn validate_relative_path(path: &Path) -> Result<(), BeichenRecoveryError> {
    if path.as_os_str().is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(BeichenRecoveryError::new(
            "beichen.recovery_relative_path_invalid",
        ));
    }
    Ok(())
}

fn same_windows_volume(left: &Path, right: &Path) -> bool {
    fn drive(path: &Path) -> Option<String> {
        path.components().find_map(|component| match component {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                    Some((letter as char).to_ascii_uppercase().to_string())
                }
                _ => None,
            },
            _ => None,
        })
    }
    match (drive(left), drive(right)) {
        (Some(left), Some(right)) => left == right,
        #[cfg(not(windows))]
        (None, None) => true,
        _ => false,
    }
}

#[cfg(windows)]
fn windows_filesystem_name(path: &Path) -> Result<String, BeichenRecoveryError> {
    filesystem_name(path)
        .map(|name| name.to_ascii_uppercase())
        .map_err(|error| BeichenRecoveryError::io("beichen.recovery_filesystem_unavailable", error))
}

fn new_identifier(prefix: &str) -> String {
    let sequence = TRANSACTION_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!(
        "{prefix}-{:x}-{:x}-{sequence:x}",
        unix_time_ms(),
        std::process::id()
    )
}

fn unix_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn normalized_code(value: &str) -> String {
    let value = bounded_token(value, MAX_INCIDENT_DETAIL_BYTES);
    if valid_code(&value) {
        value
    } else {
        "beichen.recovery_unknown_failure".to_owned()
    }
}

fn normalized_logical_path(value: &str) -> String {
    let value = value.replace('\\', "/");
    if valid_logical_path(&value) {
        value
    } else {
        "redacted".to_owned()
    }
}

fn bounded_token(value: &str, max_bytes: usize) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .scan(0_usize, |bytes, character| {
            *bytes = bytes.saturating_add(character.len_utf8());
            (*bytes <= max_bytes).then_some(character)
        })
        .collect()
}

fn valid_person_id(value: &str) -> bool {
    valid_identifier(value, 128)
}

fn valid_identifier(value: &str, max_bytes: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_bytes
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn valid_directory_name(value: &str) -> bool {
    valid_identifier(value, 160) && value != "." && value != ".."
}

fn valid_code(value: &str) -> bool {
    valid_identifier(value, MAX_INCIDENT_DETAIL_BYTES)
}

fn valid_recovery_reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_RECOVERY_REFERENCE_BYTES
        && value.is_ascii()
        && !value
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_logical_path(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_INCIDENT_DETAIL_BYTES
        && !value.starts_with('/')
        && !value.contains(':')
        && !value.split('/').any(|segment| segment == "..")
        && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use yichen_runtime::DataRootLayout;

    use super::{
        BEICHEN_CRASH_ERROR_LOG_FILE, BeichenCrashErrorBootstrap, BeichenCrashErrorLastExit,
        BeichenCrashErrorProcessDiagnostic, BeichenCrashErrorRecord, BeichenGenerationKind,
        BeichenIncidentState, BeichenIncidentSummary, BeichenRecoveryAttemptGuard,
        BeichenRecoveryAttemptRequest, BeichenRecoveryAttemptState, BeichenRecoveryCheck,
        BeichenRecoveryCheckState, BeichenRecoveryCoordinator, BeichenRecoveryOwnerReceiptRef,
        BeichenRecoveryTier, BeichenRecoveryUnit, BeichenTransactionStage, GenerationMarker,
        GenerationReceipt, RECOVERY_SCHEMA_VERSION, authoritative_incident_view,
        beichen_recovery_directory_status, beichen_recovery_directory_status_from_checks,
        beichen_recovery_unit_directory, new_identifier, owner_digest,
        select_beichen_recovery_unit, select_recovery_unit_from, valid_logical_path,
        validate_recovery_unit_directory, write_generation_marker,
    };
    #[cfg(windows)]
    use super::{copy_tree_verified, set_writable_file_permissions};

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(new_identifier("beichen-recovery-test"));
            fs::create_dir_all(&path).expect("test root");
            Self(path)
        }

        fn coordinator(&self) -> BeichenRecoveryCoordinator {
            let control_root = self.0.join("control");
            BeichenRecoveryCoordinator {
                person_id: "person-1".to_owned(),
                canonical_root: self.0.join("canonical"),
                crash_error_log_path: self.0.join(BEICHEN_CRASH_ERROR_LOG_FILE),
                transactions_root: control_root.join("transactions"),
                generations_root: control_root.join("generations"),
                incidents_root: control_root.join("incidents"),
                repair_shells_root: control_root.join("repair-shells"),
                recovery_attempts_root: control_root.join("recovery-attempts"),
                journal_path: control_root.join("generation-transactions.jsonl"),
                active_incident_path: control_root.join("active-incident.json"),
                writer_lock_path: control_root.join("profile-writer.lock"),
                journal_writer: Arc::new(Mutex::new(())),
                control_root,
            }
        }
    }

    fn crash_error_record(stderr_tail: Option<String>) -> BeichenCrashErrorRecord {
        BeichenCrashErrorRecord {
            schema_version: RECOVERY_SCHEMA_VERSION,
            error_id: "beichen-crash-1".to_owned(),
            recorded_at_unix_ms: 10,
            person_id: "person-1".to_owned(),
            identity_epoch: 2,
            desktop_worker_generation: 3,
            desktop_lifecycle: "normal_ready".to_owned(),
            worker_mode: "normal".to_owned(),
            managed_worker_generation: 4,
            managed_phase: "restart_backoff".to_owned(),
            managed_readiness: "failed".to_owned(),
            failure_code: "beichen.process_exited".to_owned(),
            last_exit: Some(BeichenCrashErrorLastExit {
                cause: "exit_code".to_owned(),
                exit_code: Some(7),
                observed_at_unix_ms: 9,
                diagnostic_code: Some("beichen.process_exited".to_owned()),
            }),
            process_diagnostic: Some(BeichenCrashErrorProcessDiagnostic {
                exit_code: Some(7),
                stderr_total_bytes: 12,
                stderr_truncated: false,
                stderr_tail,
                stderr_kind: Some("structured_json".to_owned()),
                error_code: Some("beichen.bootstrap_failed".to_owned()),
                stage: Some("database".to_owned()),
                exception_type: Some("RuntimeError".to_owned()),
                errno: Some(5),
                winerror: Some(32),
                sqlite_errorcode: Some(10),
                sqlite_errorname: Some("SQLITE_IOERR".to_owned()),
                start_component: Some("postgres".to_owned()),
            }),
            bootstrap: BeichenCrashErrorBootstrap {
                stage: Some("normal_ready".to_owned()),
                component: Some("runtime".to_owned()),
                progress_sequence: Some(8),
                supervised_stage: Some("runtime_ready".to_owned()),
                supervised_progress_sequence: Some(9),
            },
        }
    }

    #[test]
    fn crash_error_log_is_absent_until_an_error_and_survives_coordinator_rebuild() {
        let root = TestRoot::new();
        let executable = std::env::current_exe().expect("test executable");
        let layout =
            DataRootLayout::initialize(&executable, Some(&root.0.join("data"))).expect("layout");
        let first = BeichenRecoveryCoordinator::new(&layout, "person-1").expect("coordinator");
        assert!(!first.crash_error_log_path.exists());

        first
            .append_crash_error(&crash_error_record(Some("fatal startup error".to_owned())))
            .expect("durable crash error append");
        assert_eq!(
            first.crash_error_log_path.parent(),
            Some(layout.data_root()),
            "the operator-facing error log must be directly under the data root"
        );
        assert!(
            !first
                .control_root
                .join(BEICHEN_CRASH_ERROR_LOG_FILE)
                .exists()
        );

        assert_eq!(
            first
                .control_root
                .file_name()
                .and_then(|name| name.to_str()),
            Some("person-1")
        );
        let rebuilt =
            BeichenRecoveryCoordinator::new(&layout, "person-1").expect("rebuilt coordinator");
        let bytes = fs::read(&rebuilt.crash_error_log_path).expect("crash log after rebuild");
        let lines = bytes
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>();
        assert_eq!(lines.len(), 1);
        let persisted: serde_json::Value =
            serde_json::from_slice(lines[0]).expect("complete JSONL record");
        assert_eq!(persisted["person_id"], "person-1");
        assert_eq!(persisted["process_diagnostic"]["winerror"], 32);
        assert_eq!(persisted["bootstrap"]["component"], "runtime");
        assert!(persisted.get("stdout").is_none());
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn test_receipt(transaction_id: &str, stage: BeichenTransactionStage) -> GenerationReceipt {
        GenerationReceipt {
            schema_version: RECOVERY_SCHEMA_VERSION,
            sequence: 0,
            transaction_id: transaction_id.to_owned(),
            person_id: "person-1".to_owned(),
            stage,
            generation_kind: BeichenGenerationKind::ProtectedNormal,
            source_name: None,
            candidate_name: None,
            incident_id: None,
            diagnostic_code: None,
            copied_files: None,
            copied_bytes: None,
            tree_sha256: None,
            occurred_at_unix_ms: 1,
        }
    }

    fn recovery_attempt_request(
        incident_id: &str,
        generation_ref: &str,
    ) -> BeichenRecoveryAttemptRequest {
        BeichenRecoveryAttemptRequest {
            incident_id: incident_id.to_owned(),
            unit_id: "runtime_state".to_owned(),
            fault_code: "beichen.runtime_state_unhealthy".to_owned(),
            generation_ref: generation_ref.to_owned(),
            evidence_ref: format!("runtime-evidence:{incident_id}"),
            evidence_sha256: "a".repeat(64),
        }
    }

    fn recovery_attempt_guard(
        receipt: &super::BeichenRecoveryAttemptReceipt,
    ) -> BeichenRecoveryAttemptGuard {
        BeichenRecoveryAttemptGuard {
            attempt_id: receipt.attempt_id.clone(),
            generation_ref: receipt.generation_ref.clone(),
            expected_revision: receipt.revision,
        }
    }

    fn recovery_unit(
        unit_id: &'static str,
        tier: BeichenRecoveryTier,
        order: u16,
        prerequisites: &'static [&'static str],
        wired_action: bool,
    ) -> BeichenRecoveryUnit {
        BeichenRecoveryUnit {
            unit_id,
            owner: "test_owner",
            tier,
            order,
            prerequisites,
            probe_ref: "test.probe",
            guide_ref: "test.guide",
            approach: super::BeichenRecoveryApproach::GuidedRepair,
            wired_action: wired_action
                .then_some(super::BeichenWiredRecoveryAction::RecoverInterruptedTransactions),
            requires_normal_freeze: false,
            requires_effect_confirmation: false,
            success_invariant: "test_invariant",
        }
    }

    fn healthy_recovery_checks() -> Vec<BeichenRecoveryCheck<'static>> {
        beichen_recovery_unit_directory()
            .expect("valid recovery directory")
            .iter()
            .map(|unit| BeichenRecoveryCheck {
                unit_id: unit.unit_id,
                state: BeichenRecoveryCheckState::Healthy,
            })
            .collect()
    }

    fn set_recovery_check(
        checks: &mut [BeichenRecoveryCheck<'_>],
        unit_id: &str,
        state: BeichenRecoveryCheckState,
    ) {
        checks
            .iter_mut()
            .find(|check| check.unit_id == unit_id)
            .expect("known recovery unit")
            .state = state;
    }

    #[test]
    fn recovery_directory_rejects_duplicate_missing_and_inverted_dependencies() {
        let duplicate = [
            recovery_unit("same", BeichenRecoveryTier::Lifecycle, 10, &[], false),
            recovery_unit("same", BeichenRecoveryTier::Lifecycle, 20, &[], false),
        ];
        assert_eq!(
            validate_recovery_unit_directory(&duplicate)
                .expect_err("duplicate unit")
                .code(),
            "beichen.recovery_unit_duplicate"
        );

        let missing = [recovery_unit(
            "dependent",
            BeichenRecoveryTier::MinimalDialogue,
            10,
            &["missing"],
            false,
        )];
        assert_eq!(
            validate_recovery_unit_directory(&missing)
                .expect_err("missing prerequisite")
                .code(),
            "beichen.recovery_prerequisite_missing"
        );

        let inverted = [
            recovery_unit(
                "dependent",
                BeichenRecoveryTier::Lifecycle,
                10,
                &["later"],
                false,
            ),
            recovery_unit(
                "later",
                BeichenRecoveryTier::MinimalDialogue,
                10,
                &[],
                false,
            ),
        ];
        assert_eq!(
            validate_recovery_unit_directory(&inverted)
                .expect_err("inverted prerequisite")
                .code(),
            "beichen.recovery_prerequisite_inverted"
        );
    }

    #[test]
    fn recovery_selection_prioritizes_the_lowest_tier() {
        let mut checks = healthy_recovery_checks();
        set_recovery_check(
            &mut checks,
            "profile_generation",
            BeichenRecoveryCheckState::NeedsAttention,
        );
        set_recovery_check(
            &mut checks,
            "xingshi_cognition",
            BeichenRecoveryCheckState::NeedsAttention,
        );

        let selected = select_beichen_recovery_unit(&checks)
            .expect("selection")
            .expect("recovery unit");

        assert_eq!(selected.unit_id, "profile_generation");
        assert_eq!(selected.tier, BeichenRecoveryTier::Lifecycle);
    }

    #[test]
    fn basic_store_attention_is_selected_after_healthy_lifecycle_without_upper_modules() {
        let checks = [
            BeichenRecoveryCheck {
                unit_id: "profile_generation",
                state: BeichenRecoveryCheckState::Healthy,
            },
            BeichenRecoveryCheck {
                unit_id: "lifecycle_runtime_artifacts",
                state: BeichenRecoveryCheckState::Healthy,
            },
            BeichenRecoveryCheck {
                unit_id: "xingshi_basic_store",
                state: BeichenRecoveryCheckState::NeedsAttention,
            },
        ];

        let status =
            beichen_recovery_directory_status_from_checks(&checks, Some("owner_probe_attention"))
                .expect("owner probe projection");

        assert_eq!(status.selected_unit_id, Some("xingshi_basic_store"));
        assert_eq!(status.selection_reason, Some("owner_probe_attention"));
        assert_eq!(status.checks.len(), 3);
        let unit = status
            .units
            .iter()
            .find(|unit| unit.unit_id == "xingshi_basic_store")
            .expect("basic store recovery unit");
        assert_eq!(unit.tier, BeichenRecoveryTier::BasicStorage);
        assert_eq!(
            unit.prerequisites,
            &["profile_generation", "lifecycle_runtime_artifacts"]
        );
        assert!(unit.deterministic_action_available);
        assert_eq!(
            unit.owner_action_ref,
            Some("xingshi.formal.basic_store.recover")
        );
    }

    #[test]
    fn recovery_selection_blocks_a_unit_until_its_prerequisite_is_healthy() {
        let units = [
            recovery_unit("root", BeichenRecoveryTier::Lifecycle, 10, &[], false),
            recovery_unit(
                "dependent",
                BeichenRecoveryTier::MinimalDialogue,
                10,
                &["root"],
                false,
            ),
        ];
        let checks = [BeichenRecoveryCheck {
            unit_id: "dependent",
            state: BeichenRecoveryCheckState::NeedsAttention,
        }];

        assert_eq!(
            select_recovery_unit_from(&units, &checks).expect("selection"),
            None
        );
    }

    #[test]
    fn recovery_selection_uses_stable_order_within_a_tier() {
        let units = [
            recovery_unit("later", BeichenRecoveryTier::NonSystem, 20, &[], false),
            recovery_unit("earlier", BeichenRecoveryTier::NonSystem, 10, &[], false),
        ];
        let checks = [
            BeichenRecoveryCheck {
                unit_id: "later",
                state: BeichenRecoveryCheckState::NeedsAttention,
            },
            BeichenRecoveryCheck {
                unit_id: "earlier",
                state: BeichenRecoveryCheckState::NeedsAttention,
            },
        ];

        assert_eq!(
            select_recovery_unit_from(&units, &checks)
                .expect("selection")
                .expect("recovery unit")
                .unit_id,
            "earlier"
        );
    }

    #[test]
    fn recovery_selection_returns_none_for_empty_or_healthy_results() {
        assert_eq!(
            select_beichen_recovery_unit(&[]).expect("empty selection"),
            None
        );
        assert_eq!(
            select_beichen_recovery_unit(&healthy_recovery_checks()).expect("healthy selection"),
            None
        );
    }

    #[test]
    fn guide_only_recovery_unit_is_selected_without_an_action() {
        let checks = [
            BeichenRecoveryCheck {
                unit_id: "profile_generation",
                state: BeichenRecoveryCheckState::Healthy,
            },
            BeichenRecoveryCheck {
                unit_id: "lifecycle_runtime_artifacts",
                state: BeichenRecoveryCheckState::Healthy,
            },
            BeichenRecoveryCheck {
                unit_id: "repair_shell",
                state: BeichenRecoveryCheckState::Healthy,
            },
            BeichenRecoveryCheck {
                unit_id: "runtime_state",
                state: BeichenRecoveryCheckState::NeedsAttention,
            },
        ];

        let selected = select_beichen_recovery_unit(&checks)
            .expect("selection")
            .expect("guide-only unit");

        assert_eq!(selected.unit_id, "runtime_state");
        assert_eq!(selected.wired_action, None);
        assert!(!selected.guide_ref.is_empty());
    }

    #[test]
    fn desktop_status_projection_exposes_owner_directory_without_dispatch_symbols() {
        let healthy = beichen_recovery_directory_status(None).expect("healthy projection");
        assert_eq!(healthy.schema_version, RECOVERY_SCHEMA_VERSION);
        assert_eq!(healthy.selected_unit_id, None);
        assert_eq!(healthy.selection_reason, None);
        assert!(healthy.units.len() > 10);

        let lifecycle = beichen_recovery_directory_status(Some("profile_generation"))
            .expect("lifecycle projection");
        assert_eq!(lifecycle.selected_unit_id, Some("profile_generation"));
        assert_eq!(
            lifecycle.selection_reason,
            Some("desktop_lifecycle_attention")
        );
        let profile = lifecycle
            .units
            .iter()
            .find(|unit| unit.unit_id == "profile_generation")
            .expect("profile generation unit");
        assert_eq!(profile.owner, "desktop_supervisor");
        assert!(profile.deterministic_action_available);
        assert_eq!(profile.tier, BeichenRecoveryTier::Lifecycle);

        let artifacts = lifecycle
            .units
            .iter()
            .find(|unit| unit.unit_id == "lifecycle_runtime_artifacts")
            .expect("runtime artifact unit");
        assert_eq!(
            artifacts.approach,
            super::BeichenRecoveryApproach::GuidedRepair
        );
        assert!(!artifacts.deterministic_action_available);

        let artifact_failure =
            beichen_recovery_directory_status(Some("lifecycle_runtime_artifacts"))
                .expect("runtime artifact projection");
        assert_eq!(
            artifact_failure.selected_unit_id,
            Some("lifecycle_runtime_artifacts")
        );

        let encoded = serde_json::to_string(&lifecycle).expect("serialize projection");
        assert!(encoded.contains("\"tier\":\"lifecycle\""));
        assert!(!encoded.contains("recover_interrupted_transactions"));
    }

    #[test]
    fn recovery_directory_orders_minimal_dialogue_and_only_advertises_wired_actions() {
        let units = beichen_recovery_unit_directory().expect("recovery directory");
        let repair_shell = units
            .iter()
            .find(|unit| unit.unit_id == "repair_shell")
            .expect("repair shell");
        let runtime_state = units
            .iter()
            .find(|unit| unit.unit_id == "runtime_state")
            .expect("runtime state");
        let llm = units
            .iter()
            .find(|unit| unit.unit_id == "llm_gateway")
            .expect("llm gateway");
        let native = units
            .iter()
            .find(|unit| unit.unit_id == "native_dialogue")
            .expect("native dialogue");

        assert_eq!(repair_shell.tier, BeichenRecoveryTier::IsolatedRepair);
        assert_eq!(runtime_state.tier, BeichenRecoveryTier::MinimalDialogue);
        assert_eq!(runtime_state.order, 10);
        assert_eq!(runtime_state.prerequisites, &["repair_shell"]);
        assert_eq!(llm.order, 20);
        assert_eq!(llm.prerequisites, &["runtime_state"]);
        assert_eq!(native.order, 30);
        assert_eq!(native.prerequisites, &["llm_gateway"]);
        let ordered_ids = units.iter().map(|unit| unit.unit_id).collect::<Vec<_>>();
        let position = |unit_id| {
            ordered_ids
                .iter()
                .position(|candidate| *candidate == unit_id)
                .expect("ordered recovery unit")
        };
        assert!(position("repair_shell") < position("runtime_state"));
        assert!(position("runtime_state") < position("llm_gateway"));
        assert!(position("llm_gateway") < position("native_dialogue"));

        let status = beichen_recovery_directory_status(None).expect("directory status");
        let available = status
            .units
            .iter()
            .filter(|unit| unit.deterministic_action_available)
            .map(|unit| unit.unit_id)
            .collect::<Vec<_>>();
        assert_eq!(
            available,
            vec!["profile_generation", "repair_shell", "xingshi_basic_store"]
        );
        let artifacts = status
            .units
            .iter()
            .find(|unit| unit.unit_id == "lifecycle_runtime_artifacts")
            .expect("runtime artifacts");
        assert_eq!(
            artifacts.approach,
            super::BeichenRecoveryApproach::GuidedRepair
        );
        assert!(!artifacts.deterministic_action_available);
    }

    #[test]
    fn recovery_attempt_is_durable_idempotent_and_restart_resumable() {
        let root = TestRoot::new();
        let request = recovery_attempt_request("incident-attempt", "generation-7");
        let recovery = root.coordinator();
        let lease = recovery.acquire_writer_lease().expect("writer lease");
        let opened = recovery
            .open_or_resume_recovery_attempt(&lease, &request)
            .expect("open attempt");
        assert_eq!(opened.state, BeichenRecoveryAttemptState::Open);
        assert_eq!(opened.revision, 1);
        assert_eq!(
            recovery
                .current_recovery_attempt()
                .expect("current attempt"),
            Some(opened.clone())
        );
        drop(lease);
        drop(recovery);

        let recovery = root.coordinator();
        let lease = recovery.acquire_writer_lease().expect("restart lease");
        let resumed = recovery
            .open_or_resume_recovery_attempt(&lease, &request)
            .expect("resume attempt");
        assert_eq!(resumed, opened);

        let owner_receipt = BeichenRecoveryOwnerReceiptRef {
            receipt_ref: "runtime-state-owner:receipt-1".to_owned(),
            receipt_sha256: "b".repeat(64),
        };
        let initial_guard = recovery_attempt_guard(&resumed);
        let owner_recorded = recovery
            .record_recovery_owner_receipt(&lease, &initial_guard, &owner_receipt)
            .expect("record owner receipt");
        assert_eq!(owner_recorded.revision, 2);
        assert_eq!(
            recovery
                .record_recovery_owner_receipt(&lease, &initial_guard, &owner_receipt)
                .expect("idempotent owner receipt"),
            owner_recorded
        );

        let owner_guard = recovery_attempt_guard(&owner_recorded);
        let waiting_beichen = recovery
            .upgrade_recovery_attempt_to_beichen(&lease, &owner_guard)
            .expect("upgrade to Beichen");
        assert_eq!(
            waiting_beichen.state,
            BeichenRecoveryAttemptState::WaitingBeichen
        );
        assert_eq!(waiting_beichen.revision, 3);
        assert_eq!(
            recovery
                .upgrade_recovery_attempt_to_beichen(&lease, &owner_guard)
                .expect("idempotent Beichen upgrade"),
            waiting_beichen
        );

        let waiting_guard = recovery_attempt_guard(&waiting_beichen);
        let waiting_human = recovery
            .require_manual_recovery(&lease, &waiting_guard)
            .expect("manual escalation");
        assert_eq!(
            waiting_human.state,
            BeichenRecoveryAttemptState::WaitingHuman
        );
        assert_eq!(waiting_human.revision, 4);

        let manual_guard = recovery_attempt_guard(&waiting_human);
        let closed = recovery
            .close_recovery_attempt(&lease, &manual_guard)
            .expect("close attempt");
        assert_eq!(closed.state, BeichenRecoveryAttemptState::Closed);
        assert_eq!(closed.revision, 5);
        assert!(closed.closed_at_unix_ms.is_some());
        assert_eq!(
            recovery
                .current_recovery_attempt()
                .expect("no current attempt"),
            None
        );
        assert_eq!(
            recovery
                .close_recovery_attempt(&lease, &manual_guard)
                .expect("idempotent close"),
            closed
        );
        assert_eq!(
            recovery
                .open_or_resume_recovery_attempt(&lease, &request)
                .expect("deduplicate closed attempt"),
            closed
        );
    }

    #[test]
    fn recovery_attempt_rejects_parallel_incidents_and_stale_generation_or_revision() {
        let root = TestRoot::new();
        let recovery = root.coordinator();
        let lease = recovery.acquire_writer_lease().expect("writer lease");
        let request = recovery_attempt_request("incident-current", "generation-9");
        let opened = recovery
            .open_or_resume_recovery_attempt(&lease, &request)
            .expect("open attempt");
        let path = recovery.recovery_attempt_path(&opened.attempt_id);
        let before = fs::read(&path).expect("attempt before rejected writes");

        let parallel = recovery_attempt_request("incident-parallel", "generation-9");
        assert_eq!(
            recovery
                .open_or_resume_recovery_attempt(&lease, &parallel)
                .expect_err("only one current attempt")
                .code(),
            "beichen.recovery_attempt_already_open"
        );
        let stale_generation = BeichenRecoveryAttemptGuard {
            attempt_id: opened.attempt_id.clone(),
            generation_ref: "generation-8".to_owned(),
            expected_revision: opened.revision,
        };
        assert_eq!(
            recovery
                .require_manual_recovery(&lease, &stale_generation)
                .expect_err("stale generation")
                .code(),
            "beichen.recovery_attempt_generation_stale"
        );
        let stale_revision = BeichenRecoveryAttemptGuard {
            attempt_id: opened.attempt_id.clone(),
            generation_ref: opened.generation_ref.clone(),
            expected_revision: opened.revision + 1,
        };
        assert_eq!(
            recovery
                .require_manual_recovery(&lease, &stale_revision)
                .expect_err("stale revision")
                .code(),
            "beichen.recovery_attempt_revision_conflict"
        );
        assert_eq!(
            fs::read(path).expect("attempt after rejected writes"),
            before
        );
    }

    #[test]
    fn recovery_attempt_writes_require_the_matching_profile_writer_lease() {
        let first_root = TestRoot::new();
        let second_root = TestRoot::new();
        let first = first_root.coordinator();
        let second = second_root.coordinator();
        let foreign_lease = second.acquire_writer_lease().expect("foreign lease");
        let request = recovery_attempt_request("incident-lease", "generation-1");

        assert_eq!(
            first
                .open_or_resume_recovery_attempt(&foreign_lease, &request)
                .expect_err("foreign lease must fail")
                .code(),
            "beichen.profile_writer_lease_mismatch"
        );
        assert_eq!(
            first
                .current_recovery_attempt()
                .expect("no attempted write"),
            None
        );
    }

    #[test]
    fn recovery_attempt_close_requires_an_owner_health_or_action_receipt() {
        let root = TestRoot::new();
        let recovery = root.coordinator();
        let lease = recovery.acquire_writer_lease().expect("writer lease");
        let opened = recovery
            .open_or_resume_recovery_attempt(
                &lease,
                &recovery_attempt_request("incident-verify", "generation-3"),
            )
            .expect("open attempt");
        let path = recovery.recovery_attempt_path(&opened.attempt_id);
        let before = fs::read(&path).expect("open receipt");

        assert_eq!(
            recovery
                .close_recovery_attempt(&lease, &recovery_attempt_guard(&opened))
                .expect_err("unverified close")
                .code(),
            "beichen.recovery_attempt_close_unverified"
        );
        assert_eq!(fs::read(&path).expect("open receipt remains"), before);

        let verified = recovery
            .record_recovery_owner_receipt(
                &lease,
                &recovery_attempt_guard(&opened),
                &BeichenRecoveryOwnerReceiptRef {
                    receipt_ref: "runtime-state-owner:health-probe-1".to_owned(),
                    receipt_sha256: "c".repeat(64),
                },
            )
            .expect("owner health receipt");
        let closed = recovery
            .close_recovery_attempt(&lease, &recovery_attempt_guard(&verified))
            .expect("verified close");
        assert_eq!(closed.state, BeichenRecoveryAttemptState::Closed);
    }

    #[test]
    fn recovery_attempt_tampering_fails_closed_without_overwrite() {
        let root = TestRoot::new();
        let recovery = root.coordinator();
        let lease = recovery.acquire_writer_lease().expect("writer lease");
        let opened = recovery
            .open_or_resume_recovery_attempt(
                &lease,
                &recovery_attempt_request("incident-tamper", "generation-4"),
            )
            .expect("open attempt");
        let path = recovery.recovery_attempt_path(&opened.attempt_id);
        let mut tampered: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).expect("attempt file")).expect("attempt JSON");
        tampered["evidence_ref"] = serde_json::Value::String("runtime-evidence:changed".to_owned());
        let tampered_bytes = serde_json::to_vec_pretty(&tampered).expect("tampered JSON");
        fs::write(&path, &tampered_bytes).expect("tamper attempt");

        assert_eq!(
            recovery
                .current_recovery_attempt()
                .expect_err("tampered current attempt")
                .code(),
            "beichen.recovery_attempt_receipt_invalid"
        );
        assert_eq!(
            recovery
                .close_recovery_attempt(&lease, &recovery_attempt_guard(&opened))
                .expect_err("tampered attempt must not be overwritten")
                .code(),
            "beichen.recovery_attempt_receipt_invalid"
        );
        assert_eq!(
            fs::read(path).expect("tampered bytes remain"),
            tampered_bytes
        );
    }

    #[test]
    fn recovery_attempt_replacement_is_whole_and_rejects_invalid_candidate_before_write() {
        let root = TestRoot::new();
        let recovery = root.coordinator();
        let lease = recovery.acquire_writer_lease().expect("writer lease");
        let opened = recovery
            .open_or_resume_recovery_attempt(
                &lease,
                &recovery_attempt_request("incident-atomic", "generation-2"),
            )
            .expect("open attempt");
        let path = recovery.recovery_attempt_path(&opened.attempt_id);
        let original = fs::read(&path).expect("original attempt");
        let mut invalid = opened.clone();
        invalid.revision += 1;
        assert_eq!(
            recovery
                .write_recovery_attempt(&lease, &invalid)
                .expect_err("unsealed candidate")
                .code(),
            "beichen.recovery_attempt_receipt_invalid"
        );
        assert_eq!(fs::read(&path).expect("original remains"), original);

        let updated = recovery
            .require_manual_recovery(&lease, &recovery_attempt_guard(&opened))
            .expect("atomic replacement");
        let persisted: super::BeichenRecoveryAttemptReceipt =
            serde_json::from_slice(&fs::read(&path).expect("updated attempt"))
                .expect("whole JSON receipt");
        assert_eq!(persisted, updated);
        let temporary_files = fs::read_dir(&recovery.recovery_attempts_root)
            .expect("attempt directory")
            .collect::<Result<Vec<_>, _>>()
            .expect("attempt entries")
            .into_iter()
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(temporary_files, 0);
    }

    #[test]
    fn recovery_attempt_directory_rejects_unmanaged_entries() {
        let root = TestRoot::new();
        let recovery = root.coordinator();
        let _lease = recovery.acquire_writer_lease().expect("writer lease");
        fs::write(
            recovery.recovery_attempts_root.join("unmanaged.txt"),
            b"not a recovery receipt",
        )
        .expect("unmanaged entry");

        assert_eq!(
            recovery
                .current_recovery_attempt()
                .expect_err("unmanaged entry must fail closed")
                .code(),
            "beichen.recovery_attempt_directory_invalid"
        );
    }

    #[test]
    fn logical_paths_are_relative_and_cannot_escape() {
        assert!(valid_logical_path("beichen_hub/runtime_state.sqlite3"));
        assert!(!valid_logical_path("C:/Users/example/secret"));
        assert!(!valid_logical_path("../secret"));
        assert!(!valid_logical_path("beichen_hub/../../secret"));
    }

    #[test]
    fn incident_contract_rejects_absolute_paths() {
        let incident = BeichenIncidentSummary {
            schema_version: RECOVERY_SCHEMA_VERSION,
            incident_id: "incident-1".to_owned(),
            person_id: "person-1".to_owned(),
            state: BeichenIncidentState::RepairRequired,
            diagnostic_code: "beichen.start_failed".to_owned(),
            component: Some("conversation_history".to_owned()),
            logical_path: Some("C:/private/history.sqlite3".to_owned()),
            transaction_id: Some("normal-1".to_owned()),
            occurred_at_unix_ms: 1,
        };
        assert!(incident.validate().is_err());
    }

    #[test]
    fn generation_marker_describes_origin_not_current_directory_role() {
        let marker = GenerationMarker {
            schema_version: RECOVERY_SCHEMA_VERSION,
            generation_id: "normal-1".to_owned(),
            generation_kind: BeichenGenerationKind::ProtectedNormal,
            owner_digest: owner_digest("person-1"),
            origin_role: "normal_candidate".to_owned(),
            origin_transaction_id: "normal-1".to_owned(),
            person_id: "person-1".to_owned(),
            created_at_unix_ms: 1,
        };
        assert_eq!(
            marker.generation_kind,
            BeichenGenerationKind::ProtectedNormal
        );
        assert!(BeichenTransactionStage::EffectsGranted.has_effects_commit());
        assert!(!BeichenTransactionStage::CandidateInstalled.has_effects_commit());
    }

    #[test]
    fn candidate_copied_with_installed_marker_is_frozen_and_source_is_restored() {
        let root = TestRoot::new();
        let recovery = root.coordinator();
        let lease = recovery.acquire_writer_lease().expect("writer lease");
        let transaction_id = "normal-crash-window";
        let source_name = "normal-crash-window-source";
        let candidate_name = "candidate";
        let source = recovery.generations_root.join(source_name);
        fs::create_dir_all(&source).expect("source generation");
        fs::write(source.join("profile.txt"), b"original").expect("source data");
        fs::create_dir_all(&recovery.canonical_root).expect("installed candidate");
        fs::write(recovery.canonical_root.join("profile.txt"), b"candidate")
            .expect("candidate data");
        write_generation_marker(
            &recovery.canonical_root,
            &GenerationMarker {
                schema_version: RECOVERY_SCHEMA_VERSION,
                generation_id: transaction_id.to_owned(),
                generation_kind: BeichenGenerationKind::ProtectedNormal,
                owner_digest: owner_digest("person-1"),
                origin_role: "normal_candidate".to_owned(),
                origin_transaction_id: transaction_id.to_owned(),
                person_id: "person-1".to_owned(),
                created_at_unix_ms: 1,
            },
        )
        .expect("candidate marker");
        let mut receipt = test_receipt(transaction_id, BeichenTransactionStage::CandidateCopied);
        receipt.source_name = Some(source_name.to_owned());
        receipt.candidate_name = Some(candidate_name.to_owned());
        recovery
            .append_receipt(&lease, receipt)
            .expect("candidate copied receipt");
        let receipt = recovery.read_journal().expect("journal")[0].clone();
        recovery
            .ensure_rollback_intent(&receipt, &source)
            .expect("rollback intent");
        recovery
            .freeze_installed_candidate(&receipt)
            .expect("freeze installed candidate");
        recovery
            .restore_source_generation(&receipt, &source)
            .expect("restore original generation");

        recovery
            .recover_interrupted_transactions(&lease)
            .expect("recover second crash before rollback receipt");

        assert_eq!(
            fs::read(recovery.canonical_root.join("profile.txt")).expect("restored profile"),
            b"original"
        );
        let frozen = recovery
            .incidents_root
            .join(format!("{transaction_id}-interrupted-candidate"));
        assert_eq!(
            fs::read(frozen.join("profile.txt")).expect("frozen candidate"),
            b"candidate"
        );
        assert_eq!(
            recovery
                .read_journal()
                .expect("journal")
                .last()
                .map(|entry| entry.stage),
            Some(BeichenTransactionStage::RolledBack)
        );
    }

    #[test]
    fn primary_parked_restore_is_reentrant_for_a_legacy_generation() {
        let root = TestRoot::new();
        let recovery = root.coordinator();
        let lease = recovery.acquire_writer_lease().expect("writer lease");
        let transaction_id = "legacy-primary-parked";
        let source_name = "legacy-primary-parked-source";
        let source = recovery.generations_root.join(source_name);
        fs::create_dir_all(&source).expect("legacy source");
        fs::write(source.join("legacy.sqlite3"), b"legacy-data").expect("legacy data");
        let mut receipt = test_receipt(transaction_id, BeichenTransactionStage::PrimaryParked);
        receipt.generation_kind = BeichenGenerationKind::LegacyAdoption;
        receipt.source_name = Some(source_name.to_owned());
        receipt.candidate_name = Some("candidate".to_owned());
        recovery
            .append_receipt(&lease, receipt)
            .expect("primary parked receipt");
        let receipt = recovery.read_journal().expect("journal")[0].clone();
        recovery
            .ensure_rollback_intent(&receipt, &source)
            .expect("rollback intent");
        recovery
            .restore_source_generation(&receipt, &source)
            .expect("first restore before simulated crash");

        recovery
            .recover_interrupted_transactions(&lease)
            .expect("reenter restored legacy generation");

        assert_eq!(
            fs::read(recovery.canonical_root.join("legacy.sqlite3")).expect("restored legacy data"),
            b"legacy-data"
        );
        assert_eq!(
            recovery
                .read_journal()
                .expect("journal")
                .last()
                .map(|entry| entry.stage),
            Some(BeichenTransactionStage::RolledBack)
        );
    }

    #[test]
    fn newer_normal_ready_receipt_resolves_a_stale_active_incident() {
        let incident = BeichenIncidentSummary {
            schema_version: RECOVERY_SCHEMA_VERSION,
            incident_id: "incident-forward".to_owned(),
            person_id: "person-1".to_owned(),
            state: BeichenIncidentState::RepairRequired,
            diagnostic_code: "beichen.runtime_failed".to_owned(),
            component: None,
            logical_path: None,
            transaction_id: Some("failed-generation".to_owned()),
            occurred_at_unix_ms: 10,
        };
        let mut forward = test_receipt(
            "failed-generation",
            BeichenTransactionStage::ForwardRepairRequired,
        );
        forward.sequence = 1;
        forward.incident_id = Some("incident-forward".to_owned());
        forward.diagnostic_code = Some("beichen.runtime_failed".to_owned());
        forward.occurred_at_unix_ms = 10;
        let mut ready = test_receipt(
            "replacement-generation",
            BeichenTransactionStage::NormalReady,
        );
        ready.sequence = 2;
        ready.occurred_at_unix_ms = 20;

        let reconciled = authoritative_incident_view("person-1", Some(incident), &[forward, ready])
            .expect("authoritative incident view")
            .expect("resolved incident evidence");

        assert_eq!(reconciled.state, BeichenIncidentState::Resolved);
    }

    #[test]
    fn publishing_incident_is_decided_by_its_bound_normal_ready_receipt() {
        let publishing = BeichenIncidentSummary {
            schema_version: RECOVERY_SCHEMA_VERSION,
            incident_id: "incident-publishing".to_owned(),
            person_id: "person-1".to_owned(),
            state: BeichenIncidentState::Publishing,
            diagnostic_code: "beichen.runtime_failed".to_owned(),
            component: None,
            logical_path: None,
            transaction_id: Some("replacement-generation".to_owned()),
            occurred_at_unix_ms: 10,
        };
        let mut effects = test_receipt(
            "replacement-generation",
            BeichenTransactionStage::EffectsGranted,
        );
        effects.sequence = 1;

        let before_commit =
            authoritative_incident_view("person-1", Some(publishing.clone()), &[effects.clone()])
                .expect("publishing view before normal ready")
                .expect("publishing incident before normal ready");
        assert_eq!(before_commit.state, BeichenIncidentState::RepairRequired);

        let mut ready = test_receipt(
            "replacement-generation",
            BeichenTransactionStage::NormalReady,
        );
        ready.sequence = 2;
        let after_commit =
            authoritative_incident_view("person-1", Some(publishing), &[effects, ready])
                .expect("publishing view after normal ready")
                .expect("publishing incident after normal ready");
        assert_eq!(after_commit.state, BeichenIncidentState::Resolved);
        assert_eq!(
            after_commit.transaction_id.as_deref(),
            Some("replacement-generation")
        );
    }

    #[test]
    fn unresolved_framework_incident_supersedes_forward_despite_clock_rollback() {
        let later = BeichenIncidentSummary {
            schema_version: RECOVERY_SCHEMA_VERSION,
            incident_id: "repair-shutdown-failure".to_owned(),
            person_id: "person-1".to_owned(),
            state: BeichenIncidentState::RepairRequired,
            diagnostic_code: "beichen.shutdown_forced".to_owned(),
            component: Some("sidecar_shutdown".to_owned()),
            logical_path: None,
            transaction_id: None,
            occurred_at_unix_ms: 5,
        };
        let mut forward = test_receipt(
            "failed-generation",
            BeichenTransactionStage::ForwardRepairRequired,
        );
        forward.sequence = 1;
        forward.incident_id = Some("incident-forward".to_owned());
        forward.diagnostic_code = Some("beichen.runtime_failed".to_owned());
        forward.occurred_at_unix_ms = 10;

        let reconciled = authoritative_incident_view("person-1", Some(later.clone()), &[forward])
            .expect("authoritative incident view")
            .expect("later framework incident");

        assert_eq!(reconciled, later);
    }

    #[test]
    fn incomplete_journal_tail_is_quarantined_before_truncation() {
        let root = TestRoot::new();
        let recovery = root.coordinator();
        let lease = recovery.acquire_writer_lease().expect("writer lease");
        recovery
            .append_receipt(
                &lease,
                test_receipt("completed-transaction", BeichenTransactionStage::RolledBack),
            )
            .expect("committed receipt");
        let incomplete = br#"{"schema_version":1,"sequence":2"#;
        let mut journal = OpenOptions::new()
            .append(true)
            .open(&recovery.journal_path)
            .expect("journal append");
        journal.write_all(incomplete).expect("partial receipt");
        journal.sync_all().expect("partial sync");
        drop(journal);

        recovery
            .repair_incomplete_journal_tail(&lease)
            .expect("tail repair");

        let repaired = fs::read(&recovery.journal_path).expect("repaired journal");
        assert_eq!(repaired.last(), Some(&b'\n'));
        assert_eq!(recovery.read_journal().expect("valid prefix").len(), 1);
        let quarantined = fs::read_dir(recovery.incidents_root.join("journal-tail-quarantine"))
            .expect("quarantine directory")
            .collect::<Result<Vec<_>, _>>()
            .expect("quarantine entries");
        assert_eq!(quarantined.len(), 1);
        assert_eq!(
            fs::read(quarantined[0].path()).expect("quarantined tail"),
            incomplete
        );
    }

    #[test]
    fn journal_tail_repair_refuses_a_corrupt_committed_line() {
        let root = TestRoot::new();
        let recovery = root.coordinator();
        let lease = recovery.acquire_writer_lease().expect("writer lease");
        recovery
            .append_receipt(
                &lease,
                test_receipt("completed-transaction", BeichenTransactionStage::RolledBack),
            )
            .expect("committed receipt");
        let mut journal = OpenOptions::new()
            .append(true)
            .open(&recovery.journal_path)
            .expect("journal append");
        journal
            .write_all(b"not-json\n{\"partial\"")
            .expect("corrupt journal");
        journal.sync_all().expect("corrupt sync");
        drop(journal);
        let before = fs::read(&recovery.journal_path).expect("journal before repair");

        let error = recovery
            .repair_incomplete_journal_tail(&lease)
            .expect_err("middle corruption must fail closed");

        assert_eq!(error.code(), "beichen.recovery_journal_invalid");
        assert_eq!(
            fs::read(&recovery.journal_path).expect("journal after refusal"),
            before
        );
    }

    #[test]
    fn failed_append_does_not_reserve_a_journal_sequence() {
        let root = TestRoot::new();
        let recovery = root.coordinator();
        let lease = recovery.acquire_writer_lease().expect("writer lease");
        fs::create_dir(&recovery.journal_path).expect("block journal file creation");
        assert!(
            recovery
                .append_receipt(
                    &lease,
                    test_receipt("failed-transaction", BeichenTransactionStage::RolledBack,)
                )
                .is_err()
        );
        fs::remove_dir(&recovery.journal_path).expect("unblock journal file creation");

        recovery
            .append_receipt(
                &lease,
                test_receipt(
                    "successful-transaction",
                    BeichenTransactionStage::RolledBack,
                ),
            )
            .expect("next append");

        assert_eq!(recovery.read_journal().expect("journal")[0].sequence, 1);
    }

    #[cfg(windows)]
    #[test]
    fn protected_copy_flushes_regular_files_with_a_writable_handle() {
        let root = TestRoot::new();
        let source = root.0.join("source");
        let target = root.0.join("target");
        fs::create_dir_all(source.join("nested")).expect("source directory");
        fs::write(source.join("first.json"), b"first").expect("first source file");
        let mut first_permissions = fs::metadata(source.join("first.json"))
            .expect("first source metadata")
            .permissions();
        first_permissions.set_readonly(true);
        fs::set_permissions(source.join("first.json"), first_permissions)
            .expect("readonly source fixture");
        fs::write(source.join("nested").join("second.sqlite3"), b"second")
            .expect("second source file");

        let summary = copy_tree_verified(&source, &target).expect("protected copy");

        assert_eq!(summary.files, 2);
        assert_eq!(summary.bytes, 11);
        assert_eq!(
            fs::read(target.join("first.json")).expect("first copy"),
            b"first"
        );
        assert!(
            fs::metadata(target.join("first.json"))
                .expect("first target metadata")
                .permissions()
                .readonly()
        );
        assert_eq!(
            fs::read(target.join("nested").join("second.sqlite3")).expect("second copy"),
            b"second"
        );

        for path in [source.join("first.json"), target.join("first.json")] {
            let permissions = fs::metadata(&path).expect("cleanup metadata").permissions();
            set_writable_file_permissions(&path, permissions).expect("cleanup readonly fixture");
        }
    }

    #[cfg(windows)]
    #[test]
    fn protected_copy_rejects_hard_linked_source_files() {
        let root = TestRoot::new();
        let source = root.0.join("source");
        let target = root.0.join("target");
        fs::create_dir_all(&source).expect("source directory");
        let first = source.join("first.sqlite3");
        fs::write(&first, b"database").expect("source file");
        fs::hard_link(&first, source.join("second.sqlite3")).expect("hard link");

        let error = copy_tree_verified(&source, &target)
            .expect_err("hard-linked recovery input must be rejected");

        assert_eq!(error.code(), "beichen.recovery_unsafe_filesystem_entry");
    }
}
