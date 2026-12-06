use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, State};
use yichen_contracts::{CommandEnvelope, CommandResponseEnvelope, TraceContext};
use yichen_xingshi_runtime::{
    BackupRequest, XingshiBackupAnchor, XingshiBackupReceipt, XingshiBackupVerificationReceipt,
    XingshiFormalErrorKind, XingshiOfflineRestoreRequest, XingshiRestoreDisposition, XingshiRestoreMode,
    XingshiRestoreReceipt,
};

use crate::auth::DesktopIdentityState;
use crate::beichen::{DesktopBeichenRecoveryAttemptLease, DesktopBeichenState};
use crate::beichen_recovery::{BeichenRecoveryAttemptRequest, BeichenRecoveryOwnerReceiptRef};
use crate::ipc;
use crate::mode::DesktopModeState;
use crate::postgres::DesktopPostgresState;
use crate::xingshi_formal::{DesktopXingshiFormalState, XingshiOfflineRecoveryToken};

const XINGSHI_BACKUP_REPAIR_RETRY_MS: u64 = 30 * 60 * 1_000;
const XINGSHI_BACKUP_REPAIR_CLAIM_LEASE_MS: u64 = 2 * 60 * 1_000;
const XINGSHI_OFFLINE_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(8);
const RECOVERY_HEALTH_SCHEMA_VERSION: u32 = 1;
const OFFLINE_FENCE_SCHEMA_VERSION: u32 = 1;
const MAX_RECOVERY_CONTROL_FILE_BYTES: u64 = 1_048_576;
const NOTEBOOK_RESTORE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const NOTEBOOK_RESTORE_MAX_STDOUT_BYTES: u64 = 1_048_576;
static RECOVERY_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum XingshiBackupRecoveryStatus {
    NotChecked,
    Verifying,
    Healthy,
    Warning,
    RepairScheduled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum XingshiBackupRecoveryErrorKind {
    Missing,
    ArtifactUnrecoverable,
    TemporarilyUnavailable,
    StateUnavailable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiBackupRecoveryWarning {
    pub code: String,
    pub kind: XingshiBackupRecoveryErrorKind,
    pub retryable: bool,
    pub artifact_unrecoverable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiBackupRecoveryHealth {
    pub workspace_id: Option<String>,
    pub status: XingshiBackupRecoveryStatus,
    pub last_checked_at_unix_ms: Option<u64>,
    pub next_check_at_unix_ms: Option<u64>,
    pub backup_id: Option<String>,
    #[serde(default)]
    pub backup_run_id: Option<String>,
    #[serde(default)]
    pub backup_period_key: Option<String>,
    pub manifest_sha256: Option<String>,
    pub error: Option<XingshiBackupRecoveryWarning>,
    pub repair_required: bool,
    pub repair_claimed: bool,
    #[serde(default)]
    pub repair_claim_id: Option<String>,
    #[serde(default)]
    pub repair_claim_expires_at_unix_ms: Option<u64>,
    pub repair_run_id: Option<String>,
    pub repair_retry_after_unix_ms: Option<u64>,
    pub consecutive_failures: u32,
    pub verification_in_flight: bool,
    #[serde(default)]
    pub offline_restore_blocked: bool,
    #[serde(default)]
    pub unresolved_restore_id: Option<String>,
}

impl Default for XingshiBackupRecoveryHealth {
    fn default() -> Self {
        Self {
            workspace_id: None,
            status: XingshiBackupRecoveryStatus::NotChecked,
            last_checked_at_unix_ms: None,
            next_check_at_unix_ms: None,
            backup_id: None,
            backup_run_id: None,
            backup_period_key: None,
            manifest_sha256: None,
            error: None,
            repair_required: false,
            repair_claimed: false,
            repair_claim_id: None,
            repair_claim_expires_at_unix_ms: None,
            repair_run_id: None,
            repair_retry_after_unix_ms: None,
            consecutive_failures: 0,
            verification_in_flight: false,
            offline_restore_blocked: false,
            unresolved_restore_id: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiBackupRepairRequest {
    pub claim_id: String,
    pub workspace_id: String,
    pub reason_code: String,
    pub corrupt_backup_id: Option<String>,
    pub corrupt_run_id: Option<String>,
    pub corrupt_period_key: Option<String>,
    pub corrupt_manifest_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiOfflineRestorePayload {
    pub restore_id: String,
    pub backup: BackupRequest,
    pub expected_manifest_sha256: String,
    pub expected_notebook_chain_sha256: String,
    pub mode: XingshiRestoreMode,
    pub requested_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiOfflineRestoreResult {
    pub receipt: XingshiRestoreReceipt,
    pub postgres_restore_receipt_sha256: String,
    pub notebook_restore_receipt: XingshiNotebookRestoreOperationReceipt,
    pub reconciliation_sha256: String,
    pub supervisor_restarted: bool,
    pub backup_verification_scheduled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiNotebookRestoreReceipt {
    pub schema_version: u32,
    pub mode: String,
    pub target_path_sha256: String,
    pub target_id: String,
    pub from_change_seq: u64,
    pub to_change_seq: u64,
    pub entry_count: u64,
    pub segment_count: u64,
    pub chain_sha256: String,
    pub logical_sha256: String,
    pub restored_at: String,
    pub receipt_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiNotebookRestoreOperationReceipt {
    pub protocol: String,
    pub status: String,
    pub operation: String,
    pub schema_version: u32,
    pub workspace_id: String,
    pub restore_id: String,
    pub mode: String,
    pub expected_chain_sha256: String,
    pub postgres_restore_receipt_sha256: String,
    pub verified: bool,
    pub notebook_restore_receipt: XingshiNotebookRestoreReceipt,
    pub notebook_restore_receipt_sha256: String,
    pub reconciliation_sha256: String,
    pub receipt_sha256: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct XingshiRecoveryEmptyRequest {}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedRecoveryHealth {
    schema_version: u32,
    generation: u64,
    health: XingshiBackupRecoveryHealth,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PreparedOfflineFence {
    schema_version: u32,
    payload_sha256: String,
    offline_fence_id: String,
    request: XingshiOfflineRestoreRequest,
    expected_notebook_chain_sha256: String,
    prepared_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CompletedOfflineFence {
    schema_version: u32,
    payload_sha256: String,
    receipt: XingshiRestoreReceipt,
    postgres_restore_receipt_sha256: String,
    notebook_restore_receipt: XingshiNotebookRestoreOperationReceipt,
    reconciliation_sha256: String,
    completed_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FailedOfflineFence {
    schema_version: u32,
    payload_sha256: String,
    error_code: String,
    failed_at_unix_ms: u64,
}

#[derive(Clone, Debug)]
enum BackupVerificationOutcome {
    Verified {
        anchor: XingshiBackupAnchor,
        receipt: XingshiBackupVerificationReceipt,
    },
    Failed {
        anchor: Option<XingshiBackupAnchor>,
        kind: XingshiFormalErrorKind,
    },
}

struct RecoveryInner {
    health: XingshiBackupRecoveryHealth,
}

struct DesktopOfflineRecoveryContext {
    token: XingshiOfflineRecoveryToken,
    beichen_person_id: Option<String>,
    beichen_recovery_attempt: DesktopBeichenRecoveryAttemptLease,
}

fn beichen_attempt_request_for_restore(
    payload: &XingshiOfflineRestorePayload,
) -> Result<BeichenRecoveryAttemptRequest, &'static str> {
    validate_restore_payload(payload)?;
    let evidence_sha256 = serialized_sha256(payload)?;
    Ok(BeichenRecoveryAttemptRequest {
        incident_id: format!("xingshi-offline-{}", &evidence_sha256[..32]),
        unit_id: "xingshi_cognition".to_owned(),
        fault_code: "xingshi.offline_restore_requested".to_owned(),
        generation_ref: format!("xingshi-backup-{}", &payload.expected_manifest_sha256[..32]),
        evidence_ref: format!("xingshi-offline-restore:{evidence_sha256}"),
        evidence_sha256,
    })
}

fn beichen_owner_receipt_for_restore(
    result: &XingshiOfflineRestoreResult,
) -> Result<BeichenRecoveryOwnerReceiptRef, &'static str> {
    let receipt = serde_json::json!({
        "postgres_restore_receipt_sha256": result.postgres_restore_receipt_sha256,
        "notebook_restore_receipt_sha256": result.notebook_restore_receipt.receipt_sha256,
        "reconciliation_sha256": result.reconciliation_sha256,
    });
    Ok(BeichenRecoveryOwnerReceiptRef {
        receipt_ref: format!("xingshi-offline-completed:{}", result.reconciliation_sha256),
        receipt_sha256: canonical_json_value_sha256(&receipt)?,
    })
}

pub struct DesktopXingshiRecoveryState {
    root: PathBuf,
    inner: Mutex<RecoveryInner>,
    verification_wake: Condvar,
    restore_guard: Mutex<()>,
    startup_restore: Mutex<Option<PreparedOfflineFence>>,
    startup_resume_started: AtomicBool,
}

impl DesktopXingshiRecoveryState {
    pub fn new(root: PathBuf) -> Result<Self, &'static str> {
        ensure_private_directory(&root)?;
        ensure_private_directory(&root.join("offline-fences"))?;
        let mut health =
            load_recovery_health(&root).unwrap_or_else(|_| XingshiBackupRecoveryHealth {
                status: XingshiBackupRecoveryStatus::Warning,
                error: Some(XingshiBackupRecoveryWarning {
                    code: "xingshi.recovery.health_state_unreadable".to_owned(),
                    kind: XingshiBackupRecoveryErrorKind::StateUnavailable,
                    retryable: true,
                    artifact_unrecoverable: false,
                }),
                ..Default::default()
            });
        let unresolved = scan_unresolved_fences(&root)?;
        apply_unresolved_health(&mut health, unresolved.first());
        let startup_restore = unresolved.into_iter().next();
        Ok(Self {
            root,
            inner: Mutex::new(RecoveryInner { health }),
            verification_wake: Condvar::new(),
            restore_guard: Mutex::new(()),
            startup_restore: Mutex::new(startup_restore),
            startup_resume_started: AtomicBool::new(false),
        })
    }

    pub fn health(&self) -> Result<XingshiBackupRecoveryHealth, &'static str> {
        self.inner
            .lock()
            .map_err(|_| "xingshi.recovery.state_unavailable")
            .map(|inner| inner.health.clone())
    }

    pub fn wait_for_verification_idle(&self, timeout: Duration) -> Result<(), &'static str> {
        let started_at = Instant::now();
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.recovery.state_unavailable")?;
        while inner.health.verification_in_flight {
            let remaining = timeout
                .checked_sub(started_at.elapsed())
                .filter(|remaining| !remaining.is_zero())
                .ok_or("xingshi.recovery.verification_drain_timed_out")?;
            let (next, wait) = self
                .verification_wake
                .wait_timeout(inner, remaining)
                .map_err(|_| "xingshi.recovery.state_unavailable")?;
            inner = next;
            if wait.timed_out() && inner.health.verification_in_flight {
                return Err("xingshi.recovery.verification_drain_timed_out");
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn has_unresolved_restore_fence(&self) -> Result<bool, &'static str> {
        scan_unresolved_fences(&self.root).map(|fences| !fences.is_empty())
    }

    pub fn startup_restore_pending(&self) -> Result<bool, &'static str> {
        self.startup_restore
            .lock()
            .map(|prepared| prepared.is_some())
            .map_err(|_| "xingshi.recovery.state_unavailable")
    }

    pub fn start_unresolved_restore_resume(&self, app: &AppHandle) -> Result<bool, &'static str> {
        let prepared = self
            .startup_restore
            .lock()
            .map_err(|_| "xingshi.recovery.state_unavailable")?
            .clone();
        let Some(prepared) = prepared else {
            return Ok(false);
        };
        if self
            .startup_resume_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(false);
        }
        let resume_app = app.clone();
        let spawn = thread::Builder::new()
            .name("yichen-xingshi-offline-restore-resume".to_owned())
            .spawn(move || run_startup_restore_resume(&resume_app, prepared));
        if spawn.is_err() {
            self.startup_resume_started.store(false, Ordering::Release);
            return Err("xingshi.recovery.resume_unavailable");
        }
        Ok(true)
    }

    /// Verifies the restored backup at the explicit offline-recovery boundary.
    /// Normal runtime health reads never inspect backup artifacts.
    pub fn reconcile_after_restore<R: tauri::Runtime>(
        &self,
        app: &AppHandle<R>,
        workspace_id: &str,
        now_unix_ms: u64,
    ) -> Result<XingshiBackupRecoveryHealth, &'static str> {
        if app
            .state::<DesktopXingshiFormalState>()
            .offline_recovery_active()
        {
            return self.health();
        }
        if !self.begin_verification(workspace_id, now_unix_ms, true)? {
            return self.health();
        }
        let verification_app = app.clone();
        let verification_workspace = workspace_id.to_owned();
        let spawn = thread::Builder::new()
            .name("yichen-xingshi-backup-verifier".to_owned())
            .spawn(move || {
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    verify_latest_backup(&verification_app, &verification_workspace, now_unix_ms)
                }))
                .unwrap_or(BackupVerificationOutcome::Failed {
                    anchor: None,
                    kind: XingshiFormalErrorKind::BackupUnavailable,
                });
                let state = verification_app.state::<DesktopXingshiRecoveryState>();
                let _ = state.finish_verification(&verification_workspace, now_unix_ms, outcome);
            });
        if spawn.is_err() {
            self.finish_verification(
                workspace_id,
                now_unix_ms,
                BackupVerificationOutcome::Failed {
                    anchor: None,
                    kind: XingshiFormalErrorKind::BackupUnavailable,
                },
            )?;
        }
        self.health()
    }

    pub fn reconcile_after_backup<R: tauri::Runtime>(
        &self,
        app: &AppHandle<R>,
        receipt: &XingshiBackupReceipt,
        repair_run_id: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<XingshiBackupRecoveryHealth, &'static str> {
        {
            let mut inner = self
                .inner
                .lock()
                .map_err(|_| "xingshi.recovery.state_unavailable")?;
            reset_for_workspace(&mut inner.health, &receipt.workspace_id);
            inner.health.backup_id = Some(receipt.backup_id.clone());
            inner.health.backup_run_id = Some(receipt.run_id.clone());
            inner.health.backup_period_key = Some(receipt.period_key.clone());
            inner.health.manifest_sha256 = Some(receipt.manifest_sha256.clone());
            if let Some(run_id) = repair_run_id {
                inner.health.repair_run_id = Some(run_id.to_owned());
            }
            inner.health.next_check_at_unix_ms = Some(now_unix_ms);
            inner.health.verification_in_flight = false;
            persist_recovery_health(&self.root, &inner.health)?;
        }
        if self.begin_verification(&receipt.workspace_id, now_unix_ms, true)? {
            let verification_app = app.clone();
            let workspace_id = receipt.workspace_id.clone();
            let spawn = thread::Builder::new()
                .name("yichen-xingshi-backup-repair-verifier".to_owned())
                .spawn(move || {
                    let outcome = catch_unwind(AssertUnwindSafe(|| {
                        verify_latest_backup(&verification_app, &workspace_id, now_unix_ms)
                    }))
                    .unwrap_or(BackupVerificationOutcome::Failed {
                        anchor: None,
                        kind: XingshiFormalErrorKind::BackupUnavailable,
                    });
                    let state = verification_app.state::<DesktopXingshiRecoveryState>();
                    let _ = state.finish_verification(&workspace_id, now_unix_ms, outcome);
                });
            if spawn.is_err() {
                self.finish_verification(
                    &receipt.workspace_id,
                    now_unix_ms,
                    BackupVerificationOutcome::Failed {
                        anchor: None,
                        kind: XingshiFormalErrorKind::BackupUnavailable,
                    },
                )?;
            }
        }
        self.health()
    }

    pub fn claim_repair_if_due(
        &self,
        workspace_id: &str,
        now_unix_ms: u64,
    ) -> Result<Option<XingshiBackupRepairRequest>, &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.recovery.state_unavailable")?;
        reset_for_workspace(&mut inner.health, workspace_id);
        if inner.health.repair_claimed
            && inner.health.repair_run_id.is_none()
            && inner
                .health
                .repair_claim_expires_at_unix_ms
                .is_some_and(|expires_at| now_unix_ms >= expires_at)
        {
            inner.health.repair_claimed = false;
            inner.health.repair_claim_id = None;
            inner.health.repair_claim_expires_at_unix_ms = None;
            inner.health.repair_required = true;
        }
        let retry_due = inner
            .health
            .repair_retry_after_unix_ms
            .is_none_or(|retry_at| now_unix_ms >= retry_at);
        if !inner.health.repair_required
            || inner.health.repair_claimed
            || inner.health.repair_run_id.is_some()
            || !retry_due
        {
            return Ok(None);
        }
        let reason_code = inner
            .health
            .error
            .as_ref()
            .map(|error| error.code.clone())
            .unwrap_or_else(|| "xingshi.recovery.backup_repair_required".to_owned());
        let claim_id = format!(
            "xrepair-{}",
            &sha256_parts(&[
                workspace_id,
                inner.health.backup_id.as_deref().unwrap_or("missing"),
                inner.health.manifest_sha256.as_deref().unwrap_or("missing"),
                &now_unix_ms.to_string(),
            ])[..32]
        );
        inner.health.repair_claimed = true;
        inner.health.repair_claim_id = Some(claim_id.clone());
        inner.health.repair_claim_expires_at_unix_ms =
            Some(now_unix_ms.saturating_add(XINGSHI_BACKUP_REPAIR_CLAIM_LEASE_MS));
        inner.health.repair_required = false;
        persist_recovery_health(&self.root, &inner.health)?;
        Ok(Some(XingshiBackupRepairRequest {
            claim_id,
            workspace_id: workspace_id.to_owned(),
            reason_code,
            corrupt_backup_id: inner.health.backup_id.clone(),
            corrupt_run_id: inner.health.backup_run_id.clone(),
            corrupt_period_key: inner.health.backup_period_key.clone(),
            corrupt_manifest_sha256: inner.health.manifest_sha256.clone(),
        }))
    }

    pub fn mark_repair_scheduled(
        &self,
        request: &XingshiBackupRepairRequest,
        repair_run_id: &str,
    ) -> Result<XingshiBackupRecoveryHealth, &'static str> {
        if repair_run_id.is_empty() || request.workspace_id.is_empty() {
            return Err("xingshi.recovery.repair_request_invalid");
        }
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.recovery.state_unavailable")?;
        if inner.health.workspace_id.as_deref() != Some(request.workspace_id.as_str())
            || !inner.health.repair_claimed
            || inner.health.repair_claim_id.as_deref() != Some(request.claim_id.as_str())
            || inner.health.backup_id != request.corrupt_backup_id
            || inner.health.backup_run_id != request.corrupt_run_id
            || inner.health.backup_period_key != request.corrupt_period_key
            || inner.health.manifest_sha256 != request.corrupt_manifest_sha256
        {
            return Err("xingshi.recovery.repair_claim_stale");
        }
        inner.health.repair_claimed = false;
        inner.health.repair_claim_id = None;
        inner.health.repair_claim_expires_at_unix_ms = None;
        inner.health.repair_required = false;
        inner.health.repair_run_id = Some(repair_run_id.to_owned());
        inner.health.repair_retry_after_unix_ms = None;
        inner.health.status = XingshiBackupRecoveryStatus::RepairScheduled;
        persist_recovery_health(&self.root, &inner.health)?;
        Ok(inner.health.clone())
    }

    pub fn mark_repair_claim_failed(
        &self,
        request: &XingshiBackupRepairRequest,
        now_unix_ms: u64,
    ) -> Result<XingshiBackupRecoveryHealth, &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.recovery.state_unavailable")?;
        if inner.health.workspace_id.as_deref() != Some(request.workspace_id.as_str())
            || !inner.health.repair_claimed
            || inner.health.repair_claim_id.as_deref() != Some(request.claim_id.as_str())
            || inner.health.backup_id != request.corrupt_backup_id
            || inner.health.backup_run_id != request.corrupt_run_id
            || inner.health.backup_period_key != request.corrupt_period_key
            || inner.health.manifest_sha256 != request.corrupt_manifest_sha256
        {
            return Err("xingshi.recovery.repair_claim_stale");
        }
        inner.health.repair_claimed = false;
        inner.health.repair_claim_id = None;
        inner.health.repair_claim_expires_at_unix_ms = None;
        inner.health.repair_required = true;
        inner.health.repair_retry_after_unix_ms =
            Some(now_unix_ms.saturating_add(XINGSHI_BACKUP_REPAIR_RETRY_MS));
        inner.health.status = XingshiBackupRecoveryStatus::Warning;
        persist_recovery_health(&self.root, &inner.health)?;
        Ok(inner.health.clone())
    }

    pub fn mark_repair_failed(
        &self,
        workspace_id: &str,
        repair_run_id: Option<&str>,
        now_unix_ms: u64,
    ) -> Result<XingshiBackupRecoveryHealth, &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.recovery.state_unavailable")?;
        if inner.health.workspace_id.as_deref() != Some(workspace_id)
            || repair_run_id.is_some() && inner.health.repair_run_id.as_deref() != repair_run_id
        {
            return Err("xingshi.recovery.repair_claim_stale");
        }
        inner.health.repair_claimed = false;
        inner.health.repair_claim_id = None;
        inner.health.repair_claim_expires_at_unix_ms = None;
        inner.health.repair_required = true;
        inner.health.repair_run_id = None;
        inner.health.repair_retry_after_unix_ms =
            Some(now_unix_ms.saturating_add(XINGSHI_BACKUP_REPAIR_RETRY_MS));
        inner.health.status = XingshiBackupRecoveryStatus::Warning;
        persist_recovery_health(&self.root, &inner.health)?;
        Ok(inner.health.clone())
    }

    fn begin_verification(
        &self,
        workspace_id: &str,
        now_unix_ms: u64,
        force: bool,
    ) -> Result<bool, &'static str> {
        if workspace_id.is_empty() || now_unix_ms == 0 {
            return Err("xingshi.recovery.verify_request_invalid");
        }
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.recovery.state_unavailable")?;
        reset_for_workspace(&mut inner.health, workspace_id);
        let due = force
            || inner
                .health
                .next_check_at_unix_ms
                .is_none_or(|next| now_unix_ms >= next);
        if inner.health.verification_in_flight || !due {
            return Ok(false);
        }
        inner.health.verification_in_flight = true;
        inner.health.status = XingshiBackupRecoveryStatus::Verifying;
        if persist_recovery_health(&self.root, &inner.health).is_err() {
            inner.health.verification_in_flight = false;
            inner.health.status = XingshiBackupRecoveryStatus::Warning;
            inner.health.error = Some(XingshiBackupRecoveryWarning {
                code: "xingshi.recovery.state_unavailable".to_owned(),
                kind: XingshiBackupRecoveryErrorKind::StateUnavailable,
                retryable: true,
                artifact_unrecoverable: false,
            });
            drop(inner);
            self.verification_wake.notify_all();
            return Err("xingshi.recovery.state_unavailable");
        }
        Ok(true)
    }

    fn finish_verification(
        &self,
        workspace_id: &str,
        now_unix_ms: u64,
        outcome: BackupVerificationOutcome,
    ) -> Result<XingshiBackupRecoveryHealth, &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.recovery.state_unavailable")?;
        if inner.health.workspace_id.as_deref() != Some(workspace_id) {
            let health = inner.health.clone();
            drop(inner);
            self.verification_wake.notify_all();
            return Ok(health);
        }
        inner.health.verification_in_flight = false;
        inner.health.last_checked_at_unix_ms = Some(now_unix_ms);
        match outcome {
            BackupVerificationOutcome::Verified { anchor, receipt } => {
                if anchor.backup_id != receipt.backup_id
                    || anchor.workspace_id != receipt.workspace_id
                    || anchor.manifest_sha256 != receipt.manifest_sha256
                {
                    apply_verification_failure(
                        &mut inner.health,
                        Some(anchor),
                        XingshiFormalErrorKind::BackupIntegrity,
                    );
                } else {
                    inner.health.status = XingshiBackupRecoveryStatus::Healthy;
                    inner.health.backup_id = Some(receipt.backup_id);
                    inner.health.backup_run_id = Some(anchor.run_id);
                    inner.health.backup_period_key = Some(anchor.period_key);
                    inner.health.manifest_sha256 = Some(receipt.manifest_sha256);
                    inner.health.error = None;
                    inner.health.repair_required = false;
                    inner.health.repair_claimed = false;
                    inner.health.repair_claim_id = None;
                    inner.health.repair_claim_expires_at_unix_ms = None;
                    inner.health.repair_run_id = None;
                    inner.health.repair_retry_after_unix_ms = None;
                    inner.health.consecutive_failures = 0;
                    inner.health.next_check_at_unix_ms = None;
                }
            }
            BackupVerificationOutcome::Failed { anchor, kind } => {
                apply_verification_failure(&mut inner.health, anchor, kind);
            }
        }
        let persisted = persist_recovery_health(&self.root, &inner.health);
        let health = inner.health.clone();
        drop(inner);
        self.verification_wake.notify_all();
        persisted?;
        Ok(health)
    }

    fn restore_offline_with_notebook_and_outcome<
        Context,
        Stop,
        RestorePostgres,
        RestoreNotebook,
        Restart,
    >(
        &self,
        payload: XingshiOfflineRestorePayload,
        now_unix_ms: u64,
        stop_and_join: Stop,
        restore_postgres: RestorePostgres,
        restore_notebook: RestoreNotebook,
        restart: Restart,
    ) -> Result<XingshiOfflineRestoreResult, &'static str>
    where
        Stop: FnOnce(Duration) -> Result<Context, &'static str>,
        RestorePostgres:
            FnOnce(XingshiOfflineRestoreRequest) -> Result<XingshiRestoreReceipt, &'static str>,
        RestoreNotebook: FnOnce(
            &PreparedOfflineFence,
            &XingshiRestoreReceipt,
            &str,
        )
            -> Result<XingshiNotebookRestoreOperationReceipt, &'static str>,
        Restart: FnOnce(
            Context,
            &Result<XingshiOfflineRestoreResult, &'static str>,
        ) -> Result<(), &'static str>,
    {
        let _guard = self
            .restore_guard
            .lock()
            .map_err(|_| "xingshi.recovery.restore_state_unavailable")?;
        validate_restore_payload(&payload)?;
        let context = stop_and_join(XINGSHI_OFFLINE_SHUTDOWN_TIMEOUT)?;
        let operation = (|| {
            let prepared = self.load_or_create_fence(&payload, now_unix_ms)?;
            let completed = self.load_completed_fence(&prepared)?;
            let (
                receipt,
                postgres_restore_receipt_sha256,
                notebook_restore_receipt,
                reconciliation_sha256,
            ) = match completed {
                Some(completed) => (
                    completed.receipt,
                    completed.postgres_restore_receipt_sha256,
                    completed.notebook_restore_receipt,
                    completed.reconciliation_sha256,
                ),
                None => {
                    let receipt = match restore_postgres(prepared.request.clone()) {
                        Ok(receipt) => receipt,
                        Err(error) => {
                            if restore_failure_is_confirmed_permanent(error) {
                                let _ = self.persist_failed_fence(&prepared, error, now_unix_ms);
                            }
                            return Err(error);
                        }
                    };
                    let binding = original_postgres_restore_receipt_sha256(&receipt)?;
                    let notebook_restore_receipt =
                        restore_notebook(&prepared, &receipt, &binding)?;
                    let postgres_restore_receipt_sha256 = verified_notebook_postgres_binding(
                        &prepared,
                        &receipt,
                        &notebook_restore_receipt,
                    )?;
                    let reconciliation_sha256 =
                        notebook_restore_receipt.reconciliation_sha256.clone();
                    (
                        receipt,
                        postgres_restore_receipt_sha256,
                        notebook_restore_receipt,
                        reconciliation_sha256,
                    )
                }
            };
            self.persist_completed_fence(
                &prepared,
                &receipt,
                &postgres_restore_receipt_sha256,
                &notebook_restore_receipt,
                &reconciliation_sha256,
                now_unix_ms,
            )?;
            {
                let mut inner = self
                    .inner
                    .lock()
                    .map_err(|_| "xingshi.recovery.state_unavailable")?;
                reset_for_workspace(&mut inner.health, &payload.backup.workspace_id);
                inner.health.backup_id = Some(payload.backup.backup_id);
                inner.health.backup_run_id = Some(payload.backup.run_id);
                inner.health.backup_period_key = Some(payload.backup.period_key);
                inner.health.manifest_sha256 = Some(payload.expected_manifest_sha256);
                inner.health.next_check_at_unix_ms = Some(now_unix_ms);
                persist_recovery_health(&self.root, &inner.health)?;
            }
            Ok(XingshiOfflineRestoreResult {
                receipt,
                postgres_restore_receipt_sha256,
                notebook_restore_receipt,
                reconciliation_sha256,
                supervisor_restarted: true,
                backup_verification_scheduled: true,
            })
        })();
        let restart_result = restart(context, &operation);
        match (operation, restart_result) {
            (Ok(result), Ok(())) => Ok(result),
            (Ok(_), Err(error)) => Err(error),
            (Err(original), _) => Err(original),
        }
    }

    #[cfg(test)]
    fn restore_offline_with_notebook<Context, Stop, RestorePostgres, RestoreNotebook, Restart>(
        &self,
        payload: XingshiOfflineRestorePayload,
        now_unix_ms: u64,
        stop_and_join: Stop,
        restore_postgres: RestorePostgres,
        restore_notebook: RestoreNotebook,
        restart: Restart,
    ) -> Result<XingshiOfflineRestoreResult, &'static str>
    where
        Stop: FnOnce(Duration) -> Result<Context, &'static str>,
        RestorePostgres:
            FnOnce(XingshiOfflineRestoreRequest) -> Result<XingshiRestoreReceipt, &'static str>,
        RestoreNotebook: FnOnce(
            &PreparedOfflineFence,
            &XingshiRestoreReceipt,
            &str,
        )
            -> Result<XingshiNotebookRestoreOperationReceipt, &'static str>,
        Restart: FnOnce(Context) -> Result<(), &'static str>,
    {
        self.restore_offline_with_notebook_and_outcome(
            payload,
            now_unix_ms,
            stop_and_join,
            restore_postgres,
            restore_notebook,
            |context, _| restart(context),
        )
    }

    #[cfg(test)]
    fn restore_offline_with<Context, Stop, RestorePostgres, Restart>(
        &self,
        payload: XingshiOfflineRestorePayload,
        now_unix_ms: u64,
        stop_and_join: Stop,
        restore_postgres: RestorePostgres,
        restart: Restart,
    ) -> Result<XingshiOfflineRestoreResult, &'static str>
    where
        Stop: FnOnce(Duration) -> Result<Context, &'static str>,
        RestorePostgres:
            FnOnce(XingshiOfflineRestoreRequest) -> Result<XingshiRestoreReceipt, &'static str>,
        Restart: FnOnce(Context) -> Result<(), &'static str>,
    {
        self.restore_offline_with_notebook(
            payload,
            now_unix_ms,
            stop_and_join,
            restore_postgres,
            |prepared, _postgres_receipt, postgres_receipt_sha256| {
                test_notebook_restore_receipt(prepared, postgres_receipt_sha256)
            },
            restart,
        )
    }

    fn load_or_create_fence(
        &self,
        payload: &XingshiOfflineRestorePayload,
        now_unix_ms: u64,
    ) -> Result<PreparedOfflineFence, &'static str> {
        let payload_sha256 = serialized_sha256(payload)?;
        let path = self.prepared_fence_path(&payload.restore_id);
        if path.exists() {
            match read_json::<PreparedOfflineFence>(&path) {
                Ok(prepared) => match validate_prepared_fence(prepared, &payload_sha256) {
                    Ok(prepared) => {
                        let failed_path = self.failed_fence_path(&payload.restore_id);
                        if failed_path.exists() {
                            match read_json::<FailedOfflineFence>(&failed_path) {
                                Ok(failed) if failed_fence_matches_prepared(&failed, &prepared) => {
                                    return Err("xingshi.recovery.restore_id_failed");
                                }
                                Ok(_) => return Err("xingshi.recovery.restore_id_conflict"),
                                Err(_) => quarantine_control_file(&failed_path)
                                    .map_err(|_| "xingshi.recovery.fence_integrity_failed")?,
                            }
                        }
                        return Ok(prepared);
                    }
                    Err("xingshi.recovery.fence_integrity_failed") => {
                        quarantine_control_file(&path)
                            .map_err(|_| "xingshi.recovery.fence_integrity_failed")?;
                    }
                    Err(error) => return Err(error),
                },
                Err(_) => quarantine_control_file(&path)
                    .map_err(|_| "xingshi.recovery.fence_integrity_failed")?,
            }
        }
        let offline_fence_id = format!(
            "xrfence-{}",
            &sha256_parts(&[
                &payload.restore_id,
                &payload.backup.workspace_id,
                &payload.expected_manifest_sha256,
                &payload.expected_notebook_chain_sha256,
            ])[..32]
        );
        let prepared = PreparedOfflineFence {
            schema_version: OFFLINE_FENCE_SCHEMA_VERSION,
            payload_sha256: payload_sha256.clone(),
            offline_fence_id: offline_fence_id.clone(),
            request: XingshiOfflineRestoreRequest {
                restore_id: payload.restore_id.clone(),
                backup: payload.backup.clone(),
                expected_manifest_sha256: payload.expected_manifest_sha256.clone(),
                offline_fence_id,
                mode: payload.mode,
                restored_at_unix_ms: payload.requested_at_unix_ms,
            },
            expected_notebook_chain_sha256: payload.expected_notebook_chain_sha256.clone(),
            prepared_at_unix_ms: now_unix_ms,
        };
        match write_json_create_new(&path, &prepared) {
            Ok(()) => {
                self.refresh_unresolved_health()?;
                Ok(prepared)
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                let prepared = load_prepared_fence(&path, &payload_sha256)?;
                self.refresh_unresolved_health()?;
                Ok(prepared)
            }
            Err(_) => Err("xingshi.recovery.fence_persist_failed"),
        }
    }

    fn load_completed_fence(
        &self,
        prepared: &PreparedOfflineFence,
    ) -> Result<Option<CompletedOfflineFence>, &'static str> {
        let path = self.completed_fence_path(&prepared.request.restore_id);
        if !path.exists() {
            return Ok(None);
        }
        let completed = match read_json::<CompletedOfflineFence>(&path) {
            Ok(completed) => completed,
            Err(_) => {
                quarantine_control_file(&path)
                    .map_err(|_| "xingshi.recovery.fence_integrity_failed")?;
                return Ok(None);
            }
        };
        if completed.schema_version != OFFLINE_FENCE_SCHEMA_VERSION
            || completed.payload_sha256 != prepared.payload_sha256
        {
            return Err("xingshi.recovery.restore_id_conflict");
        }
        if !completed_fence_matches_prepared(&completed, prepared) {
            quarantine_control_file(&path)
                .map_err(|_| "xingshi.recovery.fence_integrity_failed")?;
            return Ok(None);
        }
        Ok(Some(completed))
    }

    fn persist_completed_fence(
        &self,
        prepared: &PreparedOfflineFence,
        receipt: &XingshiRestoreReceipt,
        postgres_restore_receipt_sha256: &str,
        notebook_restore_receipt: &XingshiNotebookRestoreOperationReceipt,
        reconciliation_sha256: &str,
        now_unix_ms: u64,
    ) -> Result<(), &'static str> {
        if receipt.restore_id != prepared.request.restore_id
            || receipt.offline_fence_id != prepared.offline_fence_id
            || receipt.workspace_id != prepared.request.backup.workspace_id
            || receipt.backup_id != prepared.request.backup.backup_id
            || receipt.source_run_id != prepared.request.backup.run_id
            || receipt.manifest_sha256 != prepared.request.expected_manifest_sha256
            || receipt.mode != prepared.request.mode
            || receipt.restored_at_unix_ms != prepared.request.restored_at_unix_ms
            || !postgres_restore_receipt_binding_matches(receipt, postgres_restore_receipt_sha256)
            || validate_notebook_restore_receipt(
                notebook_restore_receipt,
                prepared,
                postgres_restore_receipt_sha256,
            )
            .is_err()
            || notebook_restore_receipt.reconciliation_sha256 != reconciliation_sha256
        {
            return Err("xingshi.recovery.restore_receipt_integrity_failed");
        }
        let completed = CompletedOfflineFence {
            schema_version: OFFLINE_FENCE_SCHEMA_VERSION,
            payload_sha256: prepared.payload_sha256.clone(),
            receipt: receipt.clone(),
            postgres_restore_receipt_sha256: postgres_restore_receipt_sha256.to_owned(),
            notebook_restore_receipt: notebook_restore_receipt.clone(),
            reconciliation_sha256: reconciliation_sha256.to_owned(),
            completed_at_unix_ms: now_unix_ms,
        };
        let path = self.completed_fence_path(&prepared.request.restore_id);
        match write_json_create_new(&path, &completed) {
            Ok(()) => {
                self.refresh_unresolved_health()?;
                Ok(())
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                let existing = self
                    .load_completed_fence(prepared)?
                    .ok_or("xingshi.recovery.fence_integrity_failed")?;
                if existing.receipt == *receipt {
                    self.refresh_unresolved_health()?;
                    Ok(())
                } else {
                    Err("xingshi.recovery.restore_id_conflict")
                }
            }
            Err(_) => Err("xingshi.recovery.fence_persist_failed"),
        }
    }

    fn prepared_fence_path(&self, restore_id: &str) -> PathBuf {
        self.root.join("offline-fences").join(format!(
            "{}.prepared.json",
            sha256_bytes(restore_id.as_bytes())
        ))
    }

    fn completed_fence_path(&self, restore_id: &str) -> PathBuf {
        self.root.join("offline-fences").join(format!(
            "{}.completed.json",
            sha256_bytes(restore_id.as_bytes())
        ))
    }

    fn failed_fence_path(&self, restore_id: &str) -> PathBuf {
        self.root.join("offline-fences").join(format!(
            "{}.failed.json",
            sha256_bytes(restore_id.as_bytes())
        ))
    }

    fn has_confirmed_failed_fence(&self, restore_id: &str) -> bool {
        let prepared = read_json::<PreparedOfflineFence>(&self.prepared_fence_path(restore_id));
        let failed = read_json::<FailedOfflineFence>(&self.failed_fence_path(restore_id));
        matches!((prepared, failed), (Ok(prepared), Ok(failed))
            if prepared_fence_is_internally_valid(&prepared)
                && failed_fence_matches_prepared(&failed, &prepared))
    }

    fn persist_failed_fence(
        &self,
        prepared: &PreparedOfflineFence,
        error_code: &'static str,
        now_unix_ms: u64,
    ) -> Result<(), &'static str> {
        if !restore_failure_is_confirmed_permanent(error_code) || now_unix_ms == 0 {
            return Err("xingshi.recovery.restore_failure_invalid");
        }
        let failed = FailedOfflineFence {
            schema_version: OFFLINE_FENCE_SCHEMA_VERSION,
            payload_sha256: prepared.payload_sha256.clone(),
            error_code: error_code.to_owned(),
            failed_at_unix_ms: now_unix_ms,
        };
        let path = self.failed_fence_path(&prepared.request.restore_id);
        match write_json_create_new(&path, &failed) {
            Ok(()) => self.refresh_unresolved_health(),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                let existing = read_json::<FailedOfflineFence>(&path)
                    .map_err(|_| "xingshi.recovery.fence_integrity_failed")?;
                if failed_fence_matches_prepared(&existing, prepared) {
                    self.refresh_unresolved_health()
                } else {
                    Err("xingshi.recovery.restore_id_conflict")
                }
            }
            Err(_) => Err("xingshi.recovery.fence_persist_failed"),
        }
    }

    fn refresh_unresolved_health(&self) -> Result<(), &'static str> {
        let unresolved = scan_unresolved_fences(&self.root)?;
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.recovery.state_unavailable")?;
        apply_unresolved_health(&mut inner.health, unresolved.first());
        persist_recovery_health(&self.root, &inner.health)
    }

    fn record_resume_failure(
        &self,
        code: &'static str,
        retryable: bool,
    ) -> Result<(), &'static str> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "xingshi.recovery.state_unavailable")?;
        inner.health.offline_restore_blocked = true;
        inner.health.status = XingshiBackupRecoveryStatus::Warning;
        inner.health.error = Some(XingshiBackupRecoveryWarning {
            code: code.to_owned(),
            kind: XingshiBackupRecoveryErrorKind::StateUnavailable,
            retryable,
            artifact_unrecoverable: false,
        });
        persist_recovery_health(&self.root, &inner.health)
    }
}

fn retry_startup_beichen_pause<IsShuttingDown, Pause, Failure, Wait>(
    mut is_shutting_down: IsShuttingDown,
    mut pause: Pause,
    mut on_failure: Failure,
    mut wait: Wait,
) -> Option<Option<String>>
where
    IsShuttingDown: FnMut() -> bool,
    Pause: FnMut() -> Result<Option<String>, &'static str>,
    Failure: FnMut(),
    Wait: FnMut(),
{
    loop {
        if is_shutting_down() {
            return None;
        }
        match pause() {
            Ok(person_id) => return Some(person_id),
            Err(_) => {
                on_failure();
                wait();
            }
        }
    }
}

fn run_startup_restore_resume(app: &AppHandle, prepared: PreparedOfflineFence) {
    let recovery = app.state::<DesktopXingshiRecoveryState>();
    let payload = XingshiOfflineRestorePayload {
        restore_id: prepared.request.restore_id.clone(),
        backup: prepared.request.backup.clone(),
        expected_manifest_sha256: prepared.request.expected_manifest_sha256.clone(),
        expected_notebook_chain_sha256: prepared.expected_notebook_chain_sha256.clone(),
        mode: prepared.request.mode,
        requested_at_unix_ms: prepared.request.restored_at_unix_ms,
    };
    let attempt_request = match beichen_attempt_request_for_restore(&payload) {
        Ok(request) => request,
        Err(code) => {
            let _ = recovery.record_resume_failure(code, false);
            return;
        }
    };
    let (token, restore_person_id) = loop {
        if app.state::<DesktopBeichenState>().is_shutting_down() {
            return;
        }
        let authenticated_person_id = app
            .state::<DesktopIdentityState>()
            .authenticated_person_id()
            .ok()
            .flatten();
        let authenticated_workspace = authenticated_person_id.as_ref().and_then(|person_id| {
            crate::authenticated_workspace_database_key_for_person(app, person_id).ok()
        });
        let active_workspace = app
            .state::<DesktopPostgresState>()
            .active_workspace_database_key()
            .ok()
            .flatten();
        if authenticated_workspace.as_deref() != Some(prepared.request.backup.workspace_id.as_str())
            || active_workspace.as_deref() != Some(prepared.request.backup.workspace_id.as_str())
        {
            let _ =
                recovery.record_resume_failure("xingshi.recovery.resume_database_waiting", true);
            thread::sleep(Duration::from_secs(1));
            continue;
        }
        match app
            .state::<DesktopXingshiFormalState>()
            .adopt_startup_offline_recovery()
        {
            Ok(token) => {
                let Some(person_id) = authenticated_person_id else {
                    let _ = recovery
                        .record_resume_failure("xingshi.recovery.resume_identity_waiting", true);
                    thread::sleep(Duration::from_secs(1));
                    continue;
                };
                break (token, person_id);
            }
            Err("xingshi.startup_identity_transition_active") => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(_) => {
                let _ = recovery
                    .record_resume_failure("xingshi.recovery.resume_gate_unavailable", true);
                return;
            }
        }
    };
    let beichen_person_id = match retry_startup_beichen_pause(
        || app.state::<DesktopBeichenState>().is_shutting_down(),
        || {
            app.state::<DesktopBeichenState>()
                .pause_for_offline_recovery(XINGSHI_OFFLINE_SHUTDOWN_TIMEOUT)
        },
        || {
            let _ =
                recovery.record_resume_failure("xingshi.recovery.resume_sidecar_unavailable", true);
        },
        || thread::sleep(Duration::from_secs(1)),
    ) {
        Some(person_id) => person_id,
        None => return,
    };
    let beichen_recovery_attempt = loop {
        if app.state::<DesktopBeichenState>().is_shutting_down() {
            return;
        }
        match app
            .state::<DesktopBeichenState>()
            .begin_paused_recovery_attempt(&restore_person_id, attempt_request.clone())
        {
            Ok(attempt) => break attempt,
            Err(_) => {
                let _ = recovery
                    .record_resume_failure("xingshi.recovery.resume_attempt_lease_waiting", true);
                thread::sleep(Duration::from_secs(1));
            }
        }
    };
    let mut context = DesktopOfflineRecoveryContext {
        token,
        beichen_person_id,
        beichen_recovery_attempt,
    };
    loop {
        if app.state::<DesktopBeichenState>().is_shutting_down() {
            return;
        }
        let postgres = app.state::<DesktopPostgresState>();
        let active_workspace = match postgres.active_workspace_database_key() {
            Ok(active_workspace) => active_workspace,
            Err(_) => {
                let _ = recovery
                    .record_resume_failure("xingshi.recovery.resume_database_waiting", true);
                thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        if let Err(code) = validate_active_restore_workspace(
            active_workspace.as_deref(),
            &prepared.request.backup.workspace_id,
        ) {
            let _ = recovery.record_resume_failure(code, true);
            thread::sleep(Duration::from_secs(1));
            continue;
        }
        let restore = postgres
            .with_active_xingshi_formal_backup(&prepared.request.backup.workspace_id, |backup| {
                backup.restore_backup_offline(prepared.request.clone())
            });
        let restore = match restore {
            Ok(restore) => restore,
            Err(_) => {
                let _ = recovery
                    .record_resume_failure("xingshi.recovery.resume_database_waiting", true);
                thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        match restore {
            Ok(receipt) => {
                let binding = match original_postgres_restore_receipt_sha256(&receipt) {
                    Ok(hash) => hash,
                    Err(code) => {
                        let _ = recovery.record_resume_failure(code, true);
                        thread::sleep(Duration::from_secs(1));
                        continue;
                    }
                };
                let notebook_receipt = match run_notebook_restore_after_postgres(
                    app,
                    &restore_person_id,
                    &prepared,
                    &receipt,
                    &binding,
                ) {
                    Ok(receipt) => receipt,
                    Err(code) => {
                        let _ = recovery.record_resume_failure(code, true);
                        thread::sleep(Duration::from_secs(5));
                        continue;
                    }
                };
                let postgres_receipt_sha256 = match verified_notebook_postgres_binding(
                    &prepared,
                    &receipt,
                    &notebook_receipt,
                ) {
                    Ok(hash) => hash,
                    Err(code) => {
                        let _ = recovery.record_resume_failure(code, false);
                        thread::sleep(Duration::from_secs(30));
                        continue;
                    }
                };
                let reconciliation_sha256 = notebook_receipt.reconciliation_sha256.clone();
                let completed_at = ipc::unix_time_ms().unwrap_or(1);
                if recovery
                    .persist_completed_fence(
                        &prepared,
                        &receipt,
                        &postgres_receipt_sha256,
                        &notebook_receipt,
                        &reconciliation_sha256,
                        completed_at,
                    )
                    .is_err()
                {
                    let _ = recovery.record_resume_failure(
                        "xingshi.recovery.resume_receipt_persist_failed",
                        true,
                    );
                    thread::sleep(Duration::from_secs(1));
                    continue;
                }
                let result = XingshiOfflineRestoreResult {
                    receipt,
                    postgres_restore_receipt_sha256: postgres_receipt_sha256,
                    notebook_restore_receipt: notebook_receipt,
                    reconciliation_sha256,
                    supervisor_restarted: true,
                    backup_verification_scheduled: true,
                };
                if finish_desktop_offline_recovery(app, context, &Ok(result), false).is_err() {
                    let _ = recovery
                        .record_resume_failure("xingshi.recovery.resume_restart_failed", true);
                    return;
                }
                let _ = recovery.reconcile_after_restore(
                    app,
                    &prepared.request.backup.workspace_id,
                    completed_at,
                );
                return;
            }
            Err(error) => {
                let code = map_restore_error(error);
                if restore_failure_is_confirmed_permanent(code) {
                    let failed_at = ipc::unix_time_ms().unwrap_or(1);
                    if recovery
                        .persist_failed_fence(&prepared, code, failed_at)
                        .is_ok()
                    {
                        if finish_desktop_offline_recovery(app, context, &Err(code), true).is_err()
                        {
                            let _ = recovery.record_resume_failure(
                                "xingshi.recovery.resume_restart_failed",
                                true,
                            );
                        }
                        return;
                    }
                }
                let retryable = matches!(
                    code,
                    "xingshi.recovery.restore_unavailable"
                        | "xingshi.recovery.restore_conflict_active_work"
                );
                let _ = context.beichen_recovery_attempt.wait_for_beichen();
                let _ = recovery.record_resume_failure(code, retryable);
                thread::sleep(if retryable {
                    Duration::from_secs(5)
                } else {
                    Duration::from_secs(30)
                });
            }
        }
    }
}

fn verify_latest_backup<R: tauri::Runtime>(
    app: &AppHandle<R>,
    workspace_id: &str,
    now_unix_ms: u64,
) -> BackupVerificationOutcome {
    let postgres = app.state::<DesktopPostgresState>();
    let active_workspace = match postgres.active_workspace_database_key() {
        Ok(active_workspace) => active_workspace,
        Err(_) => {
            return BackupVerificationOutcome::Failed {
                anchor: None,
                kind: XingshiFormalErrorKind::StorageUnavailable,
            };
        }
    };
    if validate_active_restore_workspace(active_workspace.as_deref(), workspace_id).is_err() {
        return BackupVerificationOutcome::Failed {
            anchor: None,
            kind: XingshiFormalErrorKind::StorageUnavailable,
        };
    }
    match postgres.with_active_xingshi_formal_backup(workspace_id, |service| {
        let anchor = match service.latest_local_backup_anchor(workspace_id) {
            Ok(anchor) => anchor,
            Err(error) => {
                return BackupVerificationOutcome::Failed {
                    anchor: None,
                    kind: error.kind(),
                };
            }
        };
        match service.verify_latest_backup(workspace_id, now_unix_ms) {
            Ok(receipt) => BackupVerificationOutcome::Verified { anchor, receipt },
            Err(error) => BackupVerificationOutcome::Failed {
                anchor: Some(anchor),
                kind: error.kind(),
            },
        }
    }) {
        Ok(outcome) => outcome,
        Err(_) => BackupVerificationOutcome::Failed {
            anchor: None,
            kind: XingshiFormalErrorKind::BackupUnavailable,
        },
    }
}

fn apply_verification_failure(
    health: &mut XingshiBackupRecoveryHealth,
    anchor: Option<XingshiBackupAnchor>,
    kind: XingshiFormalErrorKind,
) {
    let previous_target = (health.backup_id.clone(), health.manifest_sha256.clone());
    if let Some(anchor) = anchor {
        health.backup_id = Some(anchor.backup_id);
        health.backup_run_id = Some(anchor.run_id);
        health.backup_period_key = Some(anchor.period_key);
        health.manifest_sha256 = Some(anchor.manifest_sha256);
    } else if kind == XingshiFormalErrorKind::NotFound {
        health.backup_id = None;
        health.backup_run_id = None;
        health.backup_period_key = None;
        health.manifest_sha256 = None;
    }
    let (code, warning_kind, retryable, artifact_unrecoverable, repairable) = match kind {
        XingshiFormalErrorKind::NotFound => (
            "xingshi.recovery.latest_backup_missing",
            XingshiBackupRecoveryErrorKind::Missing,
            false,
            false,
            true,
        ),
        XingshiFormalErrorKind::BackupIntegrity | XingshiFormalErrorKind::StorageIntegrity => (
            "xingshi.recovery.latest_backup_unrecoverable",
            XingshiBackupRecoveryErrorKind::ArtifactUnrecoverable,
            false,
            true,
            true,
        ),
        XingshiFormalErrorKind::BackupUnavailable | XingshiFormalErrorKind::StorageUnavailable => (
            "xingshi.recovery.backup_verification_unavailable",
            XingshiBackupRecoveryErrorKind::TemporarilyUnavailable,
            true,
            false,
            false,
        ),
        _ => (
            "xingshi.recovery.backup_verification_failed",
            XingshiBackupRecoveryErrorKind::StateUnavailable,
            true,
            false,
            false,
        ),
    };
    let current_target = (health.backup_id.clone(), health.manifest_sha256.clone());
    if previous_target != current_target {
        health.repair_claimed = false;
        health.repair_claim_id = None;
        health.repair_claim_expires_at_unix_ms = None;
        health.repair_run_id = None;
        health.repair_retry_after_unix_ms = None;
    }
    health.status = if health.repair_run_id.is_some() {
        XingshiBackupRecoveryStatus::RepairScheduled
    } else {
        XingshiBackupRecoveryStatus::Warning
    };
    health.error = Some(XingshiBackupRecoveryWarning {
        code: code.to_owned(),
        kind: warning_kind,
        retryable,
        artifact_unrecoverable,
    });
    health.repair_required = repairable && !health.repair_claimed && health.repair_run_id.is_none();
    health.consecutive_failures = health.consecutive_failures.saturating_add(1);
    health.next_check_at_unix_ms = None;
}

fn reset_for_workspace(health: &mut XingshiBackupRecoveryHealth, workspace_id: &str) {
    if health.workspace_id.as_deref() != Some(workspace_id) {
        *health = XingshiBackupRecoveryHealth {
            workspace_id: Some(workspace_id.to_owned()),
            ..XingshiBackupRecoveryHealth::default()
        };
    }
}

fn validate_restore_payload(payload: &XingshiOfflineRestorePayload) -> Result<(), &'static str> {
    if !safe_sidecar_id(&payload.restore_id)
        || !safe_sidecar_id(&payload.backup.backup_id)
        || !safe_sidecar_id(&payload.backup.run_id)
        || !safe_sidecar_id(&payload.backup.workspace_id)
        || payload.backup.period_key.is_empty()
        || payload.backup.created_at_unix_ms == 0
        || payload.requested_at_unix_ms == 0
        || payload.expected_manifest_sha256.len() != 64
        || !is_sha256(&payload.expected_manifest_sha256)
        || !is_sha256(&payload.expected_notebook_chain_sha256)
    {
        return Err("xingshi.recovery.restore_request_invalid");
    }
    Ok(())
}

fn safe_sidecar_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphanumeric()
                || (index != 0 && matches!(byte, b'.' | b'_' | b':' | b'-'))
        })
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn restore_mode_for_notebook(
    mode: XingshiRestoreMode,
) -> crate::vision_utility::XingshiNotebookRestoreMode {
    match mode {
        XingshiRestoreMode::RequireEmpty => {
            crate::vision_utility::XingshiNotebookRestoreMode::Empty
        }
        XingshiRestoreMode::ReplaceWorkspace => {
            crate::vision_utility::XingshiNotebookRestoreMode::Replace
        }
    }
}

fn run_notebook_restore_after_postgres(
    app: &AppHandle,
    person_id: &str,
    prepared: &PreparedOfflineFence,
    postgres_receipt: &XingshiRestoreReceipt,
    postgres_restore_receipt_sha256: &str,
) -> Result<XingshiNotebookRestoreOperationReceipt, &'static str> {
    let legacy_sha256 = legacy_postgres_restore_receipt_sha256(postgres_receipt)?;
    let output = crate::vision_utility::run_xingshi_notebook_restore(
        &app.state::<DesktopBeichenState>(),
        crate::vision_utility::XingshiNotebookRestoreRequest::new(
            person_id,
            &prepared.request.backup.workspace_id,
            &prepared.request.restore_id,
            restore_mode_for_notebook(prepared.request.mode),
            &prepared.expected_notebook_chain_sha256,
            postgres_restore_receipt_sha256,
        ).with_legacy_postgres_restore_receipt(legacy_sha256.as_deref()),
        NOTEBOOK_RESTORE_TIMEOUT,
        NOTEBOOK_RESTORE_MAX_STDOUT_BYTES,
    )
    .map_err(|_| "xingshi.recovery.notebook_restore_unavailable")?;
    if !output.status.success() {
        return Err("xingshi.recovery.notebook_restore_failed");
    }
    serde_json::from_slice::<XingshiNotebookRestoreOperationReceipt>(&output.stdout)
        .map_err(|_| "xingshi.recovery.notebook_restore_receipt_integrity_failed")
}

fn original_postgres_restore_receipt_sha256(receipt: &XingshiRestoreReceipt) -> Result<String, &'static str> {
    if receipt.disposition == XingshiRestoreDisposition::Existing {
        // Existing describes the read path, not a different durable effect.
        // Preserve the exact original Restored hash used by v1 Notebook intents.
        let mut original = receipt.clone();
        original.disposition = XingshiRestoreDisposition::Restored;
        canonical_json_sha256(&original)
    } else {
        canonical_json_sha256(receipt)
    }
}

fn legacy_postgres_restore_receipt_sha256(receipt: &XingshiRestoreReceipt) -> Result<Option<String>, &'static str> {
    (receipt.disposition == XingshiRestoreDisposition::Existing)
        .then(|| canonical_json_sha256(receipt)).transpose()
}

fn postgres_restore_receipt_binding_matches(receipt: &XingshiRestoreReceipt, hash: &str) -> bool {
    original_postgres_restore_receipt_sha256(receipt).as_deref() == Ok(hash)
        || legacy_postgres_restore_receipt_sha256(receipt).ok().flatten().as_deref() == Some(hash)
}

fn verified_notebook_postgres_binding(
    prepared: &PreparedOfflineFence,
    postgres: &XingshiRestoreReceipt,
    notebook: &XingshiNotebookRestoreOperationReceipt,
) -> Result<String, &'static str> {
    let hash = &notebook.postgres_restore_receipt_sha256;
    if !postgres_restore_receipt_binding_matches(postgres, hash) {
        return Err("xingshi.recovery.notebook_restore_receipt_integrity_failed");
    }
    validate_notebook_restore_receipt(notebook, prepared, hash)?;
    Ok(hash.clone())
}

fn validate_notebook_restore_receipt(
    receipt: &XingshiNotebookRestoreOperationReceipt,
    prepared: &PreparedOfflineFence,
    postgres_restore_receipt_sha256: &str,
) -> Result<(), &'static str> {
    let notebook = &receipt.notebook_restore_receipt;
    let expected_mode = restore_mode_for_notebook(prepared.request.mode).as_str();
    let expected_target_id = format!(
        "notebook_monthly_{}",
        &sha256_bytes(prepared.request.backup.workspace_id.as_bytes())[..24]
    );
    if receipt.protocol != "beichen-sidecar-bootstrap.v1"
        || receipt.status != "completed"
        || receipt.operation != "xingshi.notebook.restore_offline"
        || receipt.schema_version != 1
        || receipt.workspace_id != prepared.request.backup.workspace_id
        || receipt.restore_id != prepared.request.restore_id
        || receipt.mode != expected_mode
        || receipt.expected_chain_sha256 != prepared.expected_notebook_chain_sha256
        || receipt.postgres_restore_receipt_sha256 != postgres_restore_receipt_sha256
        || !receipt.verified
        || notebook.schema_version != 1
        || notebook.mode != expected_mode
        || notebook.target_id != expected_target_id
        || notebook.from_change_seq != 1
        || notebook.chain_sha256 != prepared.expected_notebook_chain_sha256
        || !is_sha256(&notebook.target_path_sha256)
        || !is_sha256(&notebook.logical_sha256)
        || notebook.restored_at.is_empty()
        || notebook.restored_at.len() > 128
        || !is_sha256(&notebook.receipt_sha256)
        || notebook.receipt_sha256 != receipt.notebook_restore_receipt_sha256
        || !is_sha256(&receipt.reconciliation_sha256)
        || !is_sha256(&receipt.receipt_sha256)
        || canonical_json_sha256_without_receipt(notebook)? != notebook.receipt_sha256
        || canonical_json_sha256_without_receipt(receipt)? != receipt.receipt_sha256
    {
        return Err("xingshi.recovery.notebook_restore_receipt_integrity_failed");
    }
    let reconciliation = serde_json::json!({
        "workspace_id": receipt.workspace_id,
        "restore_id": receipt.restore_id,
        "postgres_restore_receipt_sha256": receipt.postgres_restore_receipt_sha256,
        "notebook_restore_receipt_sha256": receipt.notebook_restore_receipt_sha256,
    });
    if canonical_json_value_sha256(&reconciliation)? != receipt.reconciliation_sha256 {
        return Err("xingshi.recovery.notebook_restore_receipt_integrity_failed");
    }
    Ok(())
}

fn canonical_json_sha256<T: Serialize>(value: &T) -> Result<String, &'static str> {
    let value = serde_json::to_value(value)
        .map_err(|_| "xingshi.recovery.restore_receipt_integrity_failed")?;
    canonical_json_value_sha256(&value)
}

fn canonical_json_sha256_without_receipt<T: Serialize>(value: &T) -> Result<String, &'static str> {
    let mut value = serde_json::to_value(value)
        .map_err(|_| "xingshi.recovery.restore_receipt_integrity_failed")?;
    let object = value
        .as_object_mut()
        .ok_or("xingshi.recovery.restore_receipt_integrity_failed")?;
    object
        .remove("receipt_sha256")
        .ok_or("xingshi.recovery.restore_receipt_integrity_failed")?;
    canonical_json_value_sha256(&value)
}

fn canonical_json_value_sha256(value: &Value) -> Result<String, &'static str> {
    let mut output = Vec::new();
    write_canonical_json(value, &mut output)?;
    Ok(sha256_bytes(&output))
}

fn write_canonical_json(value: &Value, output: &mut Vec<u8>) -> Result<(), &'static str> {
    match value {
        Value::Object(object) => {
            output.push(b'{');
            let mut keys = object.keys().collect::<Vec<_>>();
            keys.sort_unstable();
            for (index, key) in keys.into_iter().enumerate() {
                if index != 0 {
                    output.push(b',');
                }
                output.extend_from_slice(
                    serde_json::to_string(key)
                        .map_err(|_| "xingshi.recovery.restore_receipt_integrity_failed")?
                        .as_bytes(),
                );
                output.push(b':');
                write_canonical_json(&object[key], output)?;
            }
            output.push(b'}');
        }
        Value::Array(items) => {
            output.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index != 0 {
                    output.push(b',');
                }
                write_canonical_json(item, output)?;
            }
            output.push(b']');
        }
        _ => output.extend_from_slice(
            serde_json::to_string(value)
                .map_err(|_| "xingshi.recovery.restore_receipt_integrity_failed")?
                .as_bytes(),
        ),
    }
    Ok(())
}

#[cfg(test)]
fn test_notebook_restore_receipt(
    prepared: &PreparedOfflineFence,
    postgres_restore_receipt_sha256: &str,
) -> Result<XingshiNotebookRestoreOperationReceipt, &'static str> {
    let mode = restore_mode_for_notebook(prepared.request.mode)
        .as_str()
        .to_owned();
    let mut notebook = XingshiNotebookRestoreReceipt {
        schema_version: 1,
        mode: mode.clone(),
        target_path_sha256: "a".repeat(64),
        target_id: format!(
            "notebook_monthly_{}",
            &sha256_bytes(prepared.request.backup.workspace_id.as_bytes())[..24]
        ),
        from_change_seq: 1,
        to_change_seq: 0,
        entry_count: 0,
        segment_count: 0,
        chain_sha256: prepared.expected_notebook_chain_sha256.clone(),
        logical_sha256: "b".repeat(64),
        restored_at: "2026-08-27T00:00:00+00:00".to_owned(),
        receipt_sha256: String::new(),
    };
    notebook.receipt_sha256 = canonical_json_sha256_without_receipt(&notebook)?;
    let reconciliation = serde_json::json!({
        "workspace_id": prepared.request.backup.workspace_id,
        "restore_id": prepared.request.restore_id,
        "postgres_restore_receipt_sha256": postgres_restore_receipt_sha256,
        "notebook_restore_receipt_sha256": notebook.receipt_sha256,
    });
    let mut operation = XingshiNotebookRestoreOperationReceipt {
        protocol: "beichen-sidecar-bootstrap.v1".to_owned(),
        status: "completed".to_owned(),
        operation: "xingshi.notebook.restore_offline".to_owned(),
        schema_version: 1,
        workspace_id: prepared.request.backup.workspace_id.clone(),
        restore_id: prepared.request.restore_id.clone(),
        mode,
        expected_chain_sha256: prepared.expected_notebook_chain_sha256.clone(),
        postgres_restore_receipt_sha256: postgres_restore_receipt_sha256.to_owned(),
        verified: true,
        notebook_restore_receipt_sha256: notebook.receipt_sha256.clone(),
        notebook_restore_receipt: notebook,
        reconciliation_sha256: canonical_json_value_sha256(&reconciliation)?,
        receipt_sha256: String::new(),
    };
    operation.receipt_sha256 = canonical_json_sha256_without_receipt(&operation)?;
    Ok(operation)
}

fn validate_active_restore_workspace(
    active_workspace_id: Option<&str>,
    expected_workspace_id: &str,
) -> Result<(), &'static str> {
    match active_workspace_id {
        Some(active_workspace_id) if active_workspace_id == expected_workspace_id => Ok(()),
        Some(_) => Err("xingshi.recovery.resume_workspace_mismatch"),
        None => Err("xingshi.recovery.resume_database_waiting"),
    }
}

fn validate_recovery_command<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<TraceContext, &'static str> {
    request
        .validate()
        .map_err(|_| "desktop.invalid_command_envelope")?;
    if request.command != expected_command {
        return Err("desktop.invalid_command_name");
    }
    request
        .trace
        .child(ipc::random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

#[tauri::command]
pub(crate) fn xingshi_recovery_health(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    state: State<'_, DesktopXingshiRecoveryState>,
    request: CommandEnvelope<XingshiRecoveryEmptyRequest>,
) -> Result<CommandResponseEnvelope<XingshiBackupRecoveryHealth>, &'static str> {
    let trace = validate_recovery_command(&request, "xingshi.recovery.health")?;
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let _workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let health = state.health()?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, health)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[tauri::command]
pub(crate) fn xingshi_restore_backup_offline(
    app: AppHandle,
    identity: State<'_, DesktopIdentityState>,
    mode: State<'_, DesktopModeState>,
    state: State<'_, DesktopXingshiRecoveryState>,
    request: CommandEnvelope<XingshiOfflineRestorePayload>,
) -> Result<CommandResponseEnvelope<XingshiOfflineRestoreResult>, &'static str> {
    let trace = validate_recovery_command(&request, "xingshi.recovery.restore_offline")?;
    if !mode.personal_beichen_available()? {
        return Err("beichen.personal_mode_required");
    }
    let person_id = identity
        .authenticated_person_id()?
        .ok_or("identity.authentication_required")?;
    let workspace_id = crate::authenticated_workspace_database_key_for_person(&app, &person_id)?;
    let access = crate::xingshi_formal::external_access::require(&app, &person_id, &workspace_id)?;
    crate::ensure_authenticated_resource_store(&app, &person_id)?;
    if request.payload.backup.workspace_id != workspace_id {
        return Err("xingshi.recovery.workspace_mismatch");
    }
    let postgres = app.state::<DesktopPostgresState>();
    validate_active_restore_workspace(
        postgres.active_workspace_database_key()?.as_deref(),
        &workspace_id,
    )
    .map_err(|_| "xingshi.recovery.workspace_mismatch")?;
    let stop_app = app.clone();
    let restart_app = app.clone();
    let notebook_app = app.clone();
    let notebook_person_id = person_id.clone();
    let payload = request.payload;
    let beichen_attempt_request = beichen_attempt_request_for_restore(&payload)?;
    let restore_id = payload.restore_id.clone();
    access.recheck(&app)?;
    let result = state.restore_offline_with_notebook_and_outcome(
        payload,
        ipc::unix_time_ms()?,
        |timeout| {
            enter_desktop_offline_recovery(
                &stop_app,
                timeout,
                &person_id,
                beichen_attempt_request.clone(),
            )
        },
        |restore_request| {
            postgres
                .with_active_xingshi_formal_backup(&workspace_id, |backup| {
                    backup
                        .restore_backup_offline(restore_request)
                        .map_err(map_restore_error)
                })
                .and_then(|result| result)
        },
        |prepared, postgres_receipt, postgres_receipt_sha256| {
            run_notebook_restore_after_postgres(
                &notebook_app,
                &notebook_person_id,
                prepared,
                postgres_receipt,
                postgres_receipt_sha256,
            )
        },
        |context, outcome| {
            let failed_fence_confirmed =
                outcome.is_err() && state.has_confirmed_failed_fence(&restore_id);
            finish_desktop_offline_recovery(&restart_app, context, outcome, failed_fence_confirmed)
        },
    )?;
    let _ = state.reconcile_after_restore(&app, &workspace_id, ipc::unix_time_ms()?);
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn enter_desktop_offline_recovery(
    app: &AppHandle,
    timeout: Duration,
    person_id: &str,
    attempt_request: BeichenRecoveryAttemptRequest,
) -> Result<DesktopOfflineRecoveryContext, &'static str> {
    let formal = app.state::<DesktopXingshiFormalState>();
    let started_at = Instant::now();
    let token = formal.enter_offline_recovery(app, timeout)?;
    let remaining = timeout
        .checked_sub(started_at.elapsed())
        .filter(|remaining| !remaining.is_zero());
    let Some(remaining) = remaining else {
        let _ = formal.exit_offline_recovery_and_restart(app, token);
        return Err("xingshi.recovery.offline_shutdown_timed_out");
    };
    if let Err(error) = app
        .state::<DesktopXingshiRecoveryState>()
        .wait_for_verification_idle(remaining)
    {
        let _ = formal.exit_offline_recovery_and_restart(app, token);
        return Err(error);
    }
    let remaining = timeout
        .checked_sub(started_at.elapsed())
        .filter(|remaining| !remaining.is_zero());
    let Some(remaining) = remaining else {
        let _ = formal.exit_offline_recovery_and_restart(app, token);
        return Err("xingshi.recovery.offline_shutdown_timed_out");
    };
    match app
        .state::<DesktopBeichenState>()
        .pause_for_offline_recovery(remaining)
    {
        Ok(beichen_person_id) => {
            let beichen_recovery_attempt = match app
                .state::<DesktopBeichenState>()
                .begin_paused_recovery_attempt(person_id, attempt_request)
            {
                Ok(attempt) => attempt,
                Err(error) => {
                    if let Some(person_id) = beichen_person_id.as_deref() {
                        let _ = app
                            .state::<DesktopBeichenState>()
                            .activate_person(person_id);
                    }
                    let _ = formal.exit_offline_recovery_and_restart(app, token);
                    return Err(error);
                }
            };
            Ok(DesktopOfflineRecoveryContext {
                token,
                beichen_person_id,
                beichen_recovery_attempt,
            })
        }
        Err(error) => {
            let _ = formal.exit_offline_recovery_and_restart(app, token);
            Err(error)
        }
    }
}

fn finish_desktop_offline_recovery(
    app: &AppHandle,
    mut context: DesktopOfflineRecoveryContext,
    outcome: &Result<XingshiOfflineRestoreResult, &'static str>,
    failed_fence_confirmed: bool,
) -> Result<(), &'static str> {
    let mut first_error = match outcome {
        Ok(result) => beichen_owner_receipt_for_restore(result)
            .and_then(|owner_receipt| {
                context
                    .beichen_recovery_attempt
                    .record_owner_receipt_and_close(owner_receipt)
            })
            .err(),
        Err(_) if failed_fence_confirmed => context.beichen_recovery_attempt.wait_for_human().err(),
        Err(_) => context.beichen_recovery_attempt.wait_for_beichen().err(),
    };
    let DesktopOfflineRecoveryContext {
        token,
        beichen_person_id,
        beichen_recovery_attempt,
    } = context;
    drop(beichen_recovery_attempt);
    if let Some(person_id) = beichen_person_id
        && let Err(error) = app
            .state::<DesktopBeichenState>()
            .activate_person(&person_id)
        && first_error.is_none()
    {
        first_error = Some(error);
    }
    let formal = app.state::<DesktopXingshiFormalState>();
    if let Err(error) = formal.exit_offline_recovery_and_restart(app, token)
        && first_error.is_none()
    {
        first_error = Some(error);
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn map_restore_error(error: yichen_xingshi_runtime::XingshiFormalError) -> &'static str {
    match error.kind() {
        XingshiFormalErrorKind::InvalidRequest => "xingshi.recovery.restore_request_invalid",
        XingshiFormalErrorKind::NotFound => "xingshi.recovery.backup_not_found",
        XingshiFormalErrorKind::Conflict | XingshiFormalErrorKind::InvalidTransition => {
            "xingshi.recovery.restore_conflict_active_work"
        }
        XingshiFormalErrorKind::StorageIntegrity | XingshiFormalErrorKind::BackupIntegrity => {
            "xingshi.recovery.backup_unrecoverable"
        }
        _ => "xingshi.recovery.restore_unavailable",
    }
}

fn load_recovery_health(root: &Path) -> Result<XingshiBackupRecoveryHealth, &'static str> {
    let mut snapshots = recovery_health_snapshots(root)?;
    let Some((_, persisted)) = snapshots.pop() else {
        return Ok(XingshiBackupRecoveryHealth::default());
    };
    let mut health = persisted.health;
    if health.verification_in_flight {
        health.verification_in_flight = false;
        health.status = XingshiBackupRecoveryStatus::Warning;
        health.error = Some(XingshiBackupRecoveryWarning {
            code: "xingshi.recovery.verification_interrupted".to_owned(),
            kind: XingshiBackupRecoveryErrorKind::TemporarilyUnavailable,
            retryable: true,
            artifact_unrecoverable: false,
        });
        health.next_check_at_unix_ms = None;
    }
    if health.repair_claimed && health.repair_run_id.is_none() {
        health.repair_claimed = false;
        health.repair_claim_id = None;
        health.repair_claim_expires_at_unix_ms = None;
        health.repair_required = true;
        health.repair_retry_after_unix_ms = Some(
            ipc::unix_time_ms()
                .unwrap_or(1)
                .saturating_add(XINGSHI_BACKUP_REPAIR_RETRY_MS),
        );
    } else if !health.repair_claimed {
        health.repair_claim_id = None;
        health.repair_claim_expires_at_unix_ms = None;
    }
    Ok(health)
}

fn persist_recovery_health(
    root: &Path,
    health: &XingshiBackupRecoveryHealth,
) -> Result<(), &'static str> {
    let generation = highest_occupied_health_generation(root)?.saturating_add(1);
    let persisted = PersistedRecoveryHealth {
        schema_version: RECOVERY_HEALTH_SCHEMA_VERSION,
        generation,
        health: health.clone(),
    };
    let bytes = serde_json::to_vec(&persisted).map_err(|_| "xingshi.recovery.state_unavailable")?;
    let path = root.join(format!("backup-health-{generation:020}.v1.json"));
    atomic_publish_bytes(&path, &bytes).map_err(|_| "xingshi.recovery.state_unavailable")?;
    quarantine_invalid_health_snapshots(root, &path);
    let mut retained = recovery_health_snapshots(root)?;
    while retained.len() > 2 {
        let (stale, _) = retained.remove(0);
        let _ = fs::remove_file(stale);
    }
    sync_directory_best_effort(root);
    Ok(())
}

fn highest_occupied_health_generation(root: &Path) -> Result<u64, &'static str> {
    let mut highest = 0_u64;
    for entry in fs::read_dir(root).map_err(|_| "xingshi.recovery.state_unavailable")? {
        let entry = entry.map_err(|_| "xingshi.recovery.state_unavailable")?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(generation) = name
            .strip_prefix("backup-health-")
            .and_then(|name| name.strip_suffix(".v1.json"))
            .and_then(|value| value.parse::<u64>().ok())
        else {
            continue;
        };
        highest = highest.max(generation);
    }
    Ok(highest)
}

fn quarantine_invalid_health_snapshots(root: &Path, newest: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path == newest {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with("backup-health-")
            && name.ends_with(".v1.json")
            && read_json::<PersistedRecoveryHealth>(&path).is_err()
        {
            let _ = quarantine_control_file(&path);
        }
    }
}

fn recovery_health_snapshots(
    root: &Path,
) -> Result<Vec<(PathBuf, PersistedRecoveryHealth)>, &'static str> {
    let mut snapshots = Vec::new();
    let mut observed_snapshot = false;
    let entries = fs::read_dir(root).map_err(|_| "xingshi.recovery.state_unavailable")?;
    for entry in entries {
        let entry = entry.map_err(|_| "xingshi.recovery.state_unavailable")?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with("backup-health-") || !name.ends_with(".v1.json") {
            continue;
        }
        observed_snapshot = true;
        let Some(file_generation) = name
            .strip_prefix("backup-health-")
            .and_then(|name| name.strip_suffix(".v1.json"))
            .and_then(|value| value.parse::<u64>().ok())
        else {
            continue;
        };
        let Ok(persisted) = read_json::<PersistedRecoveryHealth>(&entry.path()) else {
            continue;
        };
        if persisted.schema_version == RECOVERY_HEALTH_SCHEMA_VERSION
            && persisted.generation > 0
            && persisted.generation == file_generation
        {
            snapshots.push((entry.path(), persisted));
        }
    }
    snapshots.sort_by_key(|(_, persisted)| persisted.generation);
    if observed_snapshot && snapshots.is_empty() {
        return Err("xingshi.recovery.state_unavailable");
    }
    Ok(snapshots)
}

fn ensure_private_directory(path: &Path) -> Result<(), &'static str> {
    fs::create_dir_all(path).map_err(|_| "xingshi.recovery.storage_unavailable")?;
    let metadata =
        fs::symlink_metadata(path).map_err(|_| "xingshi.recovery.storage_unavailable")?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
        return Err("xingshi.recovery.storage_integrity_failed");
    }
    Ok(())
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;

    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_: &fs::Metadata) -> bool {
    false
}

fn write_json_create_new<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    atomic_publish_bytes(path, &bytes)
}

fn atomic_publish_bytes(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if bytes.len().saturating_add(1) > MAX_RECOVERY_CONTROL_FILE_BYTES as usize {
        return Err(std::io::Error::other("recovery control file is too large"));
    }
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("recovery control parent is missing"))?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| std::io::Error::other("recovery control file name is invalid"))?;
    let temporary = parent.join(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        RECOVERY_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let write_result = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        fs::hard_link(&temporary, path)?;
        sync_directory_best_effort(parent);
        Ok(())
    })();
    let _ = fs::remove_file(&temporary);
    write_result
}

fn sync_directory_best_effort(path: &Path) {
    if let Ok(directory) = File::open(path) {
        let _ = directory.sync_all();
    }
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, std::io::Error> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
        return Err(std::io::Error::other("unsafe recovery file"));
    }
    if metadata.len() == 0 || metadata.len() > MAX_RECOVERY_CONTROL_FILE_BYTES {
        return Err(std::io::Error::other(
            "recovery control file size is invalid",
        ));
    }
    let bytes = fs::read(path)?;
    serde_json::from_slice(&bytes).map_err(std::io::Error::other)
}

fn load_prepared_fence(
    path: &Path,
    expected_payload_sha256: &str,
) -> Result<PreparedOfflineFence, &'static str> {
    let prepared = read_json::<PreparedOfflineFence>(path)
        .map_err(|_| "xingshi.recovery.fence_integrity_failed")?;
    validate_prepared_fence(prepared, expected_payload_sha256)
}

fn validate_prepared_fence(
    prepared: PreparedOfflineFence,
    expected_payload_sha256: &str,
) -> Result<PreparedOfflineFence, &'static str> {
    if !prepared_fence_is_internally_valid(&prepared) {
        return Err("xingshi.recovery.fence_integrity_failed");
    }
    if prepared.payload_sha256 != expected_payload_sha256 {
        return Err("xingshi.recovery.restore_id_conflict");
    }
    Ok(prepared)
}

fn prepared_fence_is_internally_valid(prepared: &PreparedOfflineFence) -> bool {
    let payload = XingshiOfflineRestorePayload {
        restore_id: prepared.request.restore_id.clone(),
        backup: prepared.request.backup.clone(),
        expected_manifest_sha256: prepared.request.expected_manifest_sha256.clone(),
        expected_notebook_chain_sha256: prepared.expected_notebook_chain_sha256.clone(),
        mode: prepared.request.mode,
        requested_at_unix_ms: prepared.request.restored_at_unix_ms,
    };
    if prepared.schema_version != OFFLINE_FENCE_SCHEMA_VERSION
        || prepared.prepared_at_unix_ms == 0
        || validate_restore_payload(&payload).is_err()
        || prepared.request.offline_fence_id != prepared.offline_fence_id
    {
        return false;
    }
    let expected_fence_id = format!(
        "xrfence-{}",
        &sha256_parts(&[
            &payload.restore_id,
            &payload.backup.workspace_id,
            &payload.expected_manifest_sha256,
            &payload.expected_notebook_chain_sha256,
        ])[..32]
    );
    serialized_sha256(&payload).is_ok_and(|hash| hash == prepared.payload_sha256)
        && prepared.offline_fence_id == expected_fence_id
}

fn completed_fence_matches_prepared(
    completed: &CompletedOfflineFence,
    prepared: &PreparedOfflineFence,
) -> bool {
    let receipt = &completed.receipt;
    completed.completed_at_unix_ms > 0
        && receipt.restore_id == prepared.request.restore_id
        && receipt.offline_fence_id == prepared.offline_fence_id
        && receipt.workspace_id == prepared.request.backup.workspace_id
        && receipt.backup_id == prepared.request.backup.backup_id
        && receipt.source_run_id == prepared.request.backup.run_id
        && receipt.manifest_sha256 == prepared.request.expected_manifest_sha256
        && receipt.mode == prepared.request.mode
        && receipt.restored_at_unix_ms == prepared.request.restored_at_unix_ms
        && postgres_restore_receipt_binding_matches(receipt, &completed.postgres_restore_receipt_sha256)
        && validate_notebook_restore_receipt(
            &completed.notebook_restore_receipt,
            prepared,
            &completed.postgres_restore_receipt_sha256,
        )
        .is_ok()
        && completed.reconciliation_sha256
            == completed.notebook_restore_receipt.reconciliation_sha256
}

fn failed_fence_matches_prepared(
    failed: &FailedOfflineFence,
    prepared: &PreparedOfflineFence,
) -> bool {
    failed.schema_version == OFFLINE_FENCE_SCHEMA_VERSION
        && failed.payload_sha256 == prepared.payload_sha256
        && failed.failed_at_unix_ms > 0
        && restore_failure_is_confirmed_permanent(&failed.error_code)
}

fn restore_failure_is_confirmed_permanent(error_code: &str) -> bool {
    matches!(
        error_code,
        "xingshi.recovery.restore_request_invalid"
            | "xingshi.recovery.backup_not_found"
            | "xingshi.recovery.backup_unrecoverable"
    )
}

fn scan_unresolved_fences(root: &Path) -> Result<Vec<PreparedOfflineFence>, &'static str> {
    let directory = root.join("offline-fences");
    ensure_private_directory(&directory)?;
    let mut unresolved = Vec::new();
    for entry in fs::read_dir(&directory).map_err(|_| "xingshi.recovery.fence_unavailable")? {
        let entry = entry.map_err(|_| "xingshi.recovery.fence_unavailable")?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(prefix) = name.strip_suffix(".prepared.json") else {
            continue;
        };
        if prefix.len() != 64 || !prefix.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("xingshi.recovery.fence_integrity_failed");
        }
        let prepared = read_json::<PreparedOfflineFence>(&entry.path())
            .map_err(|_| "xingshi.recovery.fence_integrity_failed")?;
        if !prepared_fence_is_internally_valid(&prepared)
            || sha256_bytes(prepared.request.restore_id.as_bytes()) != prefix
        {
            return Err("xingshi.recovery.fence_integrity_failed");
        }
        let completed_path = directory.join(format!("{prefix}.completed.json"));
        if completed_path.exists() {
            match read_json::<CompletedOfflineFence>(&completed_path) {
                Ok(completed)
                    if completed.schema_version == OFFLINE_FENCE_SCHEMA_VERSION
                        && completed.payload_sha256 == prepared.payload_sha256
                        && completed_fence_matches_prepared(&completed, &prepared) =>
                {
                    continue;
                }
                Ok(completed)
                    if completed.schema_version != OFFLINE_FENCE_SCHEMA_VERSION
                        || completed.payload_sha256 != prepared.payload_sha256 =>
                {
                    return Err("xingshi.recovery.fence_integrity_failed");
                }
                Ok(_) => {
                    quarantine_control_file(&completed_path)
                        .map_err(|_| "xingshi.recovery.fence_integrity_failed")?;
                }
                Err(_) => {
                    quarantine_control_file(&completed_path)
                        .map_err(|_| "xingshi.recovery.fence_integrity_failed")?;
                }
            }
        }
        let failed_path = directory.join(format!("{prefix}.failed.json"));
        if failed_path.exists() {
            match read_json::<FailedOfflineFence>(&failed_path) {
                Ok(failed) if failed_fence_matches_prepared(&failed, &prepared) => continue,
                Ok(failed)
                    if failed.schema_version != OFFLINE_FENCE_SCHEMA_VERSION
                        || failed.payload_sha256 != prepared.payload_sha256 =>
                {
                    return Err("xingshi.recovery.fence_integrity_failed");
                }
                Ok(_) | Err(_) => {
                    quarantine_control_file(&failed_path)
                        .map_err(|_| "xingshi.recovery.fence_integrity_failed")?;
                }
            }
        }
        unresolved.push(prepared);
    }
    unresolved.sort_by_key(|fence| fence.prepared_at_unix_ms);
    Ok(unresolved)
}

fn apply_unresolved_health(
    health: &mut XingshiBackupRecoveryHealth,
    unresolved: Option<&PreparedOfflineFence>,
) {
    let Some(unresolved) = unresolved else {
        health.offline_restore_blocked = false;
        health.unresolved_restore_id = None;
        if health.error.as_ref().is_some_and(|error| {
            matches!(
                error.code.as_str(),
                "xingshi.recovery.offline_restore_interrupted"
                    | "xingshi.recovery.offline_fence_unreadable"
            )
        }) {
            health.error = None;
            health.status = XingshiBackupRecoveryStatus::NotChecked;
        }
        return;
    };
    health.offline_restore_blocked = true;
    health.unresolved_restore_id = Some(unresolved.request.restore_id.clone());
    health.workspace_id = Some(unresolved.request.backup.workspace_id.clone());
    health.status = XingshiBackupRecoveryStatus::Warning;
    health.error = Some(XingshiBackupRecoveryWarning {
        code: "xingshi.recovery.offline_restore_interrupted".to_owned(),
        kind: XingshiBackupRecoveryErrorKind::StateUnavailable,
        retryable: true,
        artifact_unrecoverable: false,
    });
}

fn quarantine_control_file(path: &Path) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("recovery control parent is missing"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| std::io::Error::other("recovery control file name is invalid"))?;
    let quarantine = parent.join(format!(
        "{name}.corrupt-{}-{}",
        std::process::id(),
        RECOVERY_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::rename(path, quarantine)?;
    sync_directory_best_effort(parent);
    Ok(())
}

fn serialized_sha256<T: Serialize>(value: &T) -> Result<String, &'static str> {
    serde_json::to_vec(value)
        .map(|bytes| sha256_bytes(&bytes))
        .map_err(|_| "xingshi.recovery.restore_request_invalid")
}

fn sha256_parts(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::{BufRead, BufReader};
    use std::path::{Path, PathBuf};

    use serde::Deserialize;
    use serde_json::json;
    use yichen_jobs::job_migration_set;
    use yichen_postgres_runtime::{
        BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
        WorkspaceDatabaseKey,
    };
    use yichen_runtime::StopReason;
    use yichen_xingshi_runtime::{
        BarrierStatus, ClaimPeriodRequest, FinishStepRequest, FormalBarrierKind,
        FormalMemoryM01PageEntry, FormalMemoryM01PageRequest, FormalRunRecord, FormalRunStatus,
        FormalStepKind, FormalStepStatus, FormalTaskKind, OrganizerWriteLeaseRequest,
        OrganizerWriteScope, PostgresXingshiFormalStore, RecordBarrierRequest,
        ReleaseOrganizerWriteLeaseRequest, StartStepRequest, UpsertFormalSettingsRequest,
        XINGSHI_FORMAL_BINDING_PROFILE_ID, XingshiJsonlBackupService, XingshiRestoreDisposition,
        beichen_governance_migration_set, xingshi_formal_migration_set,
    };

    use super::*;

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RealAcceptanceInput {
        schema_version: u32,
        source_build: String,
        formal: RealAcceptanceFormalInput,
        notebook: RealAcceptanceNotebookInput,
    }

    #[allow(
        dead_code,
        reason = "Deserialize the complete acceptance fixture contract; only workspace_id is consumed by the current probe."
    )]
    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RealAcceptanceFormalInput {
        workspace_id: String,
        backup_id: String,
        source_run_id: String,
        period_key: String,
        created_at_unix_ms: u64,
        expected_manifest_sha256: String,
        baseline_change_ledger_high_watermark: u64,
        expected_restored_change_ledger_high_watermark: u64,
        incremental_segment_count: u64,
        incremental_change_count: u64,
    }

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RealAcceptanceNotebookInput {
        target_id: String,
        expected_chain_sha256: String,
        to_change_seq: u64,
        segment_count: u64,
        entry_count: u64,
    }

    #[derive(Debug)]
    pub(crate) struct RealAcceptanceMemorySeed {
        pub(crate) workspace_id: String,
        pub(crate) inserted_count: u32,
        pub(crate) highest_contiguous_origin_m01_seq: u64,
        pub(crate) original_origin_m01_seq_start: u64,
        pub(crate) original_origin_m01_seq_end: u64,
        pub(crate) query_case_path: PathBuf,
        pub(crate) notebook_backup_directory: PathBuf,
        pub(crate) notebook_target_id: String,
        pub(crate) expected_notebook_chain_sha256: String,
        pub(crate) notebook_to_change_seq: u64,
    }

    #[derive(Debug, Deserialize)]
    struct RealAcceptanceDeltaChange {
        table_name: String,
        operation: String,
        row: Option<Value>,
    }

    /// Imports one small, real formal-memory day through the current M01 write
    /// API. This deliberately does not restore historical jobs, runs, heads, or
    /// backup identity into the fresh acceptance workspace.
    pub(crate) fn import_real_acceptance_memory_seed(
        store: &PostgresXingshiFormalStore,
        input_root: &Path,
        target_workspace_id: &str,
        now_unix_ms: u64,
    ) -> Result<RealAcceptanceMemorySeed, String> {
        const WINDOW_START_UNIX_MS: u64 = 1_789_142_400_000; // 2026-09-12 00:00 +08:00
        const WINDOW_END_UNIX_MS: u64 = 1_789_228_800_000; // 2026-09-13 00:00 +08:00
        const EXPECTED_RECORD_COUNT: usize = 32;

        let input_root = input_root
            .canonicalize()
            .map_err(|_| "real_acceptance.input_root_unavailable".to_owned())?;
        let metadata_path = input_root.join("acceptance-input.json");
        let query_case_path = input_root.join("formal_memory_query_case.json");
        let formal_input = input_root.join("formal");
        let notebook_backup_directory = input_root.join("notebook");
        if !metadata_path.is_file()
            || !query_case_path.is_file()
            || !formal_input.is_dir()
            || !notebook_backup_directory.is_dir()
        {
            return Err("real_acceptance.input_layout_invalid".to_owned());
        }
        let metadata: RealAcceptanceInput = serde_json::from_slice(
            &fs::read(&metadata_path)
                .map_err(|_| "real_acceptance.input_metadata_unavailable".to_owned())?,
        )
        .map_err(|_| "real_acceptance.input_metadata_invalid".to_owned())?;
        if metadata.schema_version != 1
            || metadata.source_build != "acceptance-20260908-r12"
            || metadata.formal.workspace_id != target_workspace_id
            || metadata.notebook.segment_count != 2
            || metadata.notebook.entry_count != metadata.notebook.to_change_seq
            || metadata.notebook.to_change_seq != 101
            || now_unix_ms == 0
        {
            return Err("real_acceptance.input_metadata_invalid".to_owned());
        }

        let mut delta_directories = fs::read_dir(&formal_input)
            .map_err(|_| "real_acceptance.formal_input_unavailable".to_owned())?
            .filter_map(Result::ok)
            .filter(|entry| {
                entry.file_type().is_ok_and(|kind| kind.is_dir())
                    && entry.file_name().to_string_lossy().starts_with("xdelta_")
            })
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        delta_directories.sort();
        let mut source_rows = BTreeMap::<u64, Value>::new();
        for directory in delta_directories {
            let changes_path = directory.join("changes.jsonl");
            let reader = BufReader::new(
                File::open(&changes_path)
                    .map_err(|_| "real_acceptance.delta_changes_unavailable".to_owned())?,
            );
            for line in reader.lines() {
                let line =
                    line.map_err(|_| "real_acceptance.delta_changes_unavailable".to_owned())?;
                let change: RealAcceptanceDeltaChange = serde_json::from_str(&line)
                    .map_err(|_| "real_acceptance.delta_change_invalid".to_owned())?;
                if change.table_name != "formal_memory_records"
                    || !matches!(change.operation.as_str(), "insert" | "update")
                {
                    continue;
                }
                let Some(row) = change.row else { continue };
                let experienced_at_unix_ms = row
                    .get("experienced_at_unix_ms")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| "real_acceptance.formal_memory_row_invalid".to_owned())?;
                if !(WINDOW_START_UNIX_MS..WINDOW_END_UNIX_MS).contains(&experienced_at_unix_ms) {
                    continue;
                }
                if row.get("workspace_id").and_then(Value::as_str) != Some(target_workspace_id) {
                    return Err("real_acceptance.formal_memory_scope_mismatch".to_owned());
                }
                let source_sequence = row
                    .get("origin_m01_seq")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| "real_acceptance.formal_memory_row_invalid".to_owned())?;
                source_rows.insert(source_sequence, row);
            }
        }
        if source_rows.len() != EXPECTED_RECORD_COUNT
            || source_rows.first_key_value().map(|(seq, _)| *seq) != Some(70)
            || source_rows.last_key_value().map(|(seq, _)| *seq) != Some(101)
        {
            return Err("real_acceptance.formal_memory_window_invalid".to_owned());
        }

        let entries = source_rows
            .values()
            .enumerate()
            .map(|(index, row)| {
                Ok(FormalMemoryM01PageEntry {
                    // The fresh test source starts at one; the returned receipt
                    // retains the original 70..101 range for provenance.
                    origin_m01_seq: u64::try_from(index)
                        .map_err(|_| "real_acceptance.formal_memory_window_invalid".to_owned())?
                        + 1,
                    information_id: required_real_memory_text(row, "origin_m01_information_id")?,
                    final_hash: required_real_memory_text(row, "origin_m01_final_hash")?,
                    journal_content_hash: required_real_memory_text(
                        row,
                        "origin_m01_journal_content_hash",
                    )?,
                    inline_snapshot: row
                        .get("final_standard_information_json")
                        .filter(|value| value.is_object())
                        .cloned()
                        .ok_or_else(|| "real_acceptance.formal_memory_row_invalid".to_owned())?,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;

        store
            .upsert_settings(UpsertFormalSettingsRequest {
                workspace_id: target_workspace_id.to_owned(),
                enabled: true,
                timezone_name: "Asia/Hong_Kong".to_owned(),
                binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
                expected_revision: None,
                now_unix_ms,
            })
            .map_err(|error| format!("real_acceptance.settings_failed:{:?}", error.kind()))?;
        let lease_id = "real-acceptance-memory-seed".to_owned();
        let holder_id = "real-acceptance-host".to_owned();
        store
            .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
                workspace_id: target_workspace_id.to_owned(),
                lease_id: lease_id.clone(),
                holder_id: holder_id.clone(),
                scope: OrganizerWriteScope::FormalMemory,
                lease_duration_ms: 60_000,
                now_unix_ms,
            })
            .map_err(|error| format!("real_acceptance.lease_failed:{:?}", error.kind()))?
            .ok_or_else(|| "real_acceptance.lease_contended".to_owned())?;
        let ingest_result = store.ingest_formal_memory_page(FormalMemoryM01PageRequest {
            workspace_id: target_workspace_id.to_owned(),
            write_lease_id: lease_id.clone(),
            source_cursor: 0,
            next_source_cursor: EXPECTED_RECORD_COUNT as u64,
            source_high_watermark: EXPECTED_RECORD_COUNT as u64,
            entries,
            ingested_at_unix_ms: now_unix_ms,
        });
        let release_result =
            store.release_organizer_write_lease(ReleaseOrganizerWriteLeaseRequest {
                workspace_id: target_workspace_id.to_owned(),
                lease_id,
                holder_id,
                released_at_unix_ms: now_unix_ms.saturating_add(1),
            });
        let ingest = ingest_result
            .map_err(|error| format!("real_acceptance.memory_ingest_failed:{:?}", error.kind()))?;
        release_result
            .map_err(|error| format!("real_acceptance.lease_release_failed:{:?}", error.kind()))?;
        if ingest.inserted_count != EXPECTED_RECORD_COUNT as u32
            || ingest.formal_memory_inserted_count != EXPECTED_RECORD_COUNT as u32
            || ingest.duplicate_count != 0
        {
            return Err("real_acceptance.memory_ingest_result_invalid".to_owned());
        }

        Ok(RealAcceptanceMemorySeed {
            workspace_id: target_workspace_id.to_owned(),
            inserted_count: ingest.inserted_count,
            highest_contiguous_origin_m01_seq: ingest.highest_contiguous_origin_m01_seq,
            original_origin_m01_seq_start: 70,
            original_origin_m01_seq_end: 101,
            query_case_path,
            notebook_backup_directory,
            notebook_target_id: metadata.notebook.target_id,
            expected_notebook_chain_sha256: metadata.notebook.expected_chain_sha256,
            notebook_to_change_seq: metadata.notebook.to_change_seq,
        })
    }

    fn required_real_memory_text(row: &Value, field: &str) -> Result<String, String> {
        row.get(field)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "real_acceptance.formal_memory_row_invalid".to_owned())
    }

    fn test_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "yichen-xingshi-recovery-{label}-{}-{}",
            std::process::id(),
            RECOVERY_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).expect("test root");
        root
    }

    fn payload(restore_id: &str) -> XingshiOfflineRestorePayload {
        XingshiOfflineRestorePayload {
            restore_id: restore_id.to_owned(),
            backup: BackupRequest {
                backup_id: "xbackup-test".to_owned(),
                run_id: "formal-backup-run-test".to_owned(),
                workspace_id: "workspace-test".to_owned(),
                period_key: "2026-07".to_owned(),
                created_at_unix_ms: 10_000,
            },
            expected_manifest_sha256: "a".repeat(64),
            expected_notebook_chain_sha256: "c".repeat(64),
            mode: XingshiRestoreMode::ReplaceWorkspace,
            requested_at_unix_ms: 20_000,
        }
    }

    #[test]
    fn health_projection_does_not_schedule_backup_verification() {
        let root = test_root("idle-health");
        let state = DesktopXingshiRecoveryState::new(root.clone()).expect("state");
        let before = fs::read_dir(&root)
            .expect("read root")
            .map(|entry| entry.expect("entry").file_name())
            .collect::<Vec<_>>();

        let first = state.health().expect("first health");
        let second = state.health().expect("second health");
        let after = fs::read_dir(&root)
            .expect("read root")
            .map(|entry| entry.expect("entry").file_name())
            .collect::<Vec<_>>();

        assert_eq!(first, second);
        assert!(!second.verification_in_flight);
        assert_eq!(second.next_check_at_unix_ms, None);
        assert_eq!(before, after);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn recovery_attempt_identity_is_derived_from_the_validated_restore_payload() {
        let first_payload = payload("restore-attempt-derived");
        let first = beichen_attempt_request_for_restore(&first_payload).expect("first request");
        let replay =
            beichen_attempt_request_for_restore(&first_payload).expect("deterministic replay");
        assert_eq!(first, replay);
        assert_eq!(first.unit_id, "xingshi_cognition");
        assert_eq!(
            first.evidence_sha256,
            serialized_sha256(&first_payload).expect("expected a value in test recovery attempt identity is derived from the validated restore payload")
        );
        assert!(first.evidence_ref.ends_with(&first.evidence_sha256));

        let second = beichen_attempt_request_for_restore(&payload("restore-attempt-other"))
            .expect("different payload");
        assert_ne!(first.incident_id, second.incident_id);
        assert_ne!(first.evidence_ref, second.evidence_ref);
        assert_ne!(first.evidence_sha256, second.evidence_sha256);
        assert_eq!(first.generation_ref, second.generation_ref);
    }

    #[test]
    fn startup_restore_plan_uses_the_constructed_fence_snapshot() {
        let root = test_root("startup-restore-plan");
        let state = DesktopXingshiRecoveryState::new(root.clone()).expect("state");
        assert!(!state.startup_restore_pending().expect("empty startup plan"));
        let request = payload("restore-startup-plan");
        state
            .load_or_create_fence(&request, 1_000)
            .expect("persist prepared fence");
        drop(state);

        let restarted = DesktopXingshiRecoveryState::new(root.clone()).expect("restart");
        assert!(
            restarted
                .startup_restore_pending()
                .expect("prepared startup plan")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    fn receipt(payload: &XingshiOfflineRestorePayload, fence_id: &str) -> XingshiRestoreReceipt {
        XingshiRestoreReceipt {
            disposition: XingshiRestoreDisposition::Restored,
            restore_id: payload.restore_id.clone(),
            backup_id: payload.backup.backup_id.clone(),
            source_run_id: payload.backup.run_id.clone(),
            workspace_id: payload.backup.workspace_id.clone(),
            manifest_sha256: payload.expected_manifest_sha256.clone(),
            restored_row_counts: BTreeMap::new(),
            restored_row_error_counts: BTreeMap::new(),
            mode: payload.mode,
            offline_fence_id: fence_id.to_owned(),
            restored_at_unix_ms: payload.requested_at_unix_ms,
        }
    }

    #[test]
    fn canonical_receipt_hash_matches_python_sorted_key_json() {
        let value = serde_json::json!({
            "z": 1,
            "a": {"c": "value", "b": true},
            "list": [3, "x"],
        });
        assert_eq!(
            canonical_json_value_sha256(&value).expect("canonical hash"),
            "b1f629d80d03b183333090f42b18c2a9df193380fe8bd789cdcefa3674810a8a"
        );
    }

    #[test]
    fn notebook_receipt_is_exactly_bound_to_postgres_and_the_trusted_chain() {
        let root = test_root("notebook-receipt-binding");
        let state = DesktopXingshiRecoveryState::new(root.clone()).expect("state");
        let request = payload("restore-notebook-binding");
        let prepared = state
            .load_or_create_fence(&request, 10_000)
            .expect("prepared");
        let postgres = receipt(&request, &prepared.offline_fence_id);
        let postgres_hash = canonical_json_sha256(&postgres).expect("postgres hash");
        let valid = test_notebook_restore_receipt(&prepared, &postgres_hash).expect("notebook");
        validate_notebook_restore_receipt(&valid, &prepared, &postgres_hash)
            .expect("valid receipt");

        let mut wrong_chain = valid.clone();
        wrong_chain.expected_chain_sha256 = "d".repeat(64);
        assert_eq!(
            validate_notebook_restore_receipt(&wrong_chain, &prepared, &postgres_hash),
            Err("xingshi.recovery.notebook_restore_receipt_integrity_failed")
        );
        let mut wrong_postgres = valid;
        wrong_postgres.postgres_restore_receipt_sha256 = "e".repeat(64);
        assert_eq!(
            validate_notebook_restore_receipt(&wrong_postgres, &prepared, &postgres_hash),
            Err("xingshi.recovery.notebook_restore_receipt_integrity_failed")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn restore_effect_hash_preserves_original_clean_binding_and_only_the_exact_legacy_alias() {
        let request = payload("restore-binding");
        let original = receipt(&request, "fence-binding");
        let mut replay = original.clone();
        replay.disposition = XingshiRestoreDisposition::Existing;
        let canonical = canonical_json_sha256(&original).unwrap();
        let legacy = canonical_json_sha256(&replay).unwrap();
        assert_ne!(canonical, legacy);
        assert_eq!(original_postgres_restore_receipt_sha256(&replay).unwrap(), canonical);
        assert!(postgres_restore_receipt_binding_matches(&replay, &legacy));
        assert!(!postgres_restore_receipt_binding_matches(&original, &legacy));

        replay.restored_at_unix_ms += 1;
        assert!(!postgres_restore_receipt_binding_matches(&replay, &canonical));
        assert!(!postgres_restore_receipt_binding_matches(&replay, &legacy));
        let mut row_errors = original;
        row_errors.disposition = XingshiRestoreDisposition::RestoredWithRowErrors;
        row_errors.restored_row_error_counts.insert("event_records".into(), 1);
        assert_eq!(original_postgres_restore_receipt_sha256(&row_errors).unwrap(), canonical_json_sha256(&row_errors).unwrap());
        assert_eq!(legacy_postgres_restore_receipt_sha256(&row_errors).unwrap(), None);
    }

    #[test]
    fn completed_fence_requires_both_receipts_and_replays_neither_side() {
        let root = test_root("two-sided-completed-fence");
        let state = DesktopXingshiRecoveryState::new(root.clone()).expect("state");
        let request = payload("restore-two-sided");
        let postgres_calls = Cell::new(0_u32);
        let notebook_calls = Cell::new(0_u32);
        let first = state.restore_offline_with_notebook(
            request.clone(),
            20_000,
            |_| Ok(()),
            |runtime_request| {
                postgres_calls.set(postgres_calls.get() + 1);
                Ok(receipt(&request, &runtime_request.offline_fence_id))
            },
            |prepared, _, postgres_hash| {
                notebook_calls.set(notebook_calls.get() + 1);
                test_notebook_restore_receipt(prepared, postgres_hash)
            },
            |_| Err("xingshi.recovery.restart_failed"),
        );
        assert_eq!(first, Err("xingshi.recovery.restart_failed"));
        assert_eq!(postgres_calls.get(), 1);
        assert_eq!(notebook_calls.get(), 1);

        let replay = state
            .restore_offline_with_notebook(
                request.clone(),
                21_000,
                |_| Ok(()),
                |_| {
                    postgres_calls.set(postgres_calls.get() + 1);
                    Err("postgres must not replay")
                },
                |_, _, _| {
                    notebook_calls.set(notebook_calls.get() + 1);
                    Err("notebook must not replay")
                },
                |_| Ok(()),
            )
            .expect("completed replay");
        assert_eq!(replay.receipt.restore_id, request.restore_id);
        assert_eq!(
            replay.notebook_restore_receipt.expected_chain_sha256,
            request.expected_notebook_chain_sha256
        );
        assert_eq!(postgres_calls.get(), 1);
        assert_eq!(notebook_calls.get(), 1);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn notebook_failure_never_completes_the_fence_and_always_restarts() {
        let root = test_root("notebook-failure-fence");
        let state = DesktopXingshiRecoveryState::new(root.clone()).expect("state");
        let request = payload("restore-notebook-failure");
        let restart_calls = Cell::new(0_u32);
        let result = state.restore_offline_with_notebook(
            request.clone(),
            22_000,
            |_| Ok(()),
            |runtime_request| Ok(receipt(&request, &runtime_request.offline_fence_id)),
            |_, _, _| Err("xingshi.recovery.notebook_restore_failed"),
            |_| {
                restart_calls.set(restart_calls.get() + 1);
                Ok(())
            },
        );
        assert_eq!(result, Err("xingshi.recovery.notebook_restore_failed"));
        assert_eq!(restart_calls.get(), 1);
        assert!(state.has_unresolved_restore_fence().expect("unresolved"));
        assert!(!state.completed_fence_path(&request.restore_id).exists());
        fs::remove_dir_all(root).expect("cleanup");
    }

    fn anchor(backup_id: &str, hash: &str) -> XingshiBackupAnchor {
        XingshiBackupAnchor {
            backup_id: backup_id.to_owned(),
            run_id: "formal-backup-run-test".to_owned(),
            workspace_id: "workspace-test".to_owned(),
            period_key: "2026-07".to_owned(),
            manifest_sha256: hash.to_owned(),
            created_at_unix_ms: 10_000,
        }
    }

    fn verification(backup_id: &str, hash: &str, now: u64) -> XingshiBackupVerificationReceipt {
        XingshiBackupVerificationReceipt {
            backup_id: backup_id.to_owned(),
            workspace_id: "workspace-test".to_owned(),
            manifest_sha256: hash.to_owned(),
            verified_at_unix_ms: now,
        }
    }

    #[test]
    fn restore_workspace_fence_rejects_absent_and_mismatched_active_databases() {
        assert_eq!(
            validate_active_restore_workspace(None, "workspace-test"),
            Err("xingshi.recovery.resume_database_waiting")
        );
        assert_eq!(
            validate_active_restore_workspace(Some("workspace-other"), "workspace-test"),
            Err("xingshi.recovery.resume_workspace_mismatch")
        );
        assert_eq!(
            validate_active_restore_workspace(Some("workspace-test"), "workspace-test"),
            Ok(())
        );
    }

    #[test]
    fn repair_claim_survives_crash_and_a_second_damage_can_schedule_again() {
        let root = test_root("repair-crash");
        let state = DesktopXingshiRecoveryState::new(root.clone()).expect("state");
        state
            .begin_verification("workspace-test", 1_000, true)
            .expect("begin");
        state
            .finish_verification(
                "workspace-test",
                1_000,
                BackupVerificationOutcome::Failed {
                    anchor: Some(anchor("backup-a", &"a".repeat(64))),
                    kind: XingshiFormalErrorKind::BackupIntegrity,
                },
            )
            .expect("corruption");
        let first_claim = state
            .claim_repair_if_due("workspace-test", 1_001)
            .expect("claim")
            .expect("repair claim");
        drop(state);

        let restarted = DesktopXingshiRecoveryState::new(root.clone()).expect("restart");
        let recovered = restarted.health().expect("health");
        assert!(recovered.repair_required);
        assert!(!recovered.repair_claimed);
        let retry_at = recovered.repair_retry_after_unix_ms.expect("retry");
        assert!(
            restarted
                .claim_repair_if_due("workspace-test", retry_at.saturating_sub(1))
                .expect("early claim")
                .is_none()
        );
        let replay_claim = restarted
            .claim_repair_if_due("workspace-test", retry_at)
            .expect("replay claim")
            .expect("recovered repair claim");
        assert_eq!(replay_claim.corrupt_backup_id.as_deref(), Some("backup-a"));
        restarted
            .mark_repair_scheduled(&replay_claim, "repair-run-a")
            .expect("schedule repair");
        restarted
            .begin_verification("workspace-test", retry_at + 1, true)
            .expect("begin healthy verification");
        restarted
            .finish_verification(
                "workspace-test",
                retry_at + 1,
                BackupVerificationOutcome::Verified {
                    anchor: anchor("backup-b", &"b".repeat(64)),
                    receipt: verification("backup-b", &"b".repeat(64), retry_at + 1),
                },
            )
            .expect("repair verified");
        assert!(restarted.health().expect("healthy").repair_run_id.is_none());

        restarted
            .begin_verification("workspace-test", retry_at + 2, true)
            .expect("begin second corruption");
        restarted
            .finish_verification(
                "workspace-test",
                retry_at + 2,
                BackupVerificationOutcome::Failed {
                    anchor: Some(anchor("backup-b", &"b".repeat(64))),
                    kind: XingshiFormalErrorKind::BackupIntegrity,
                },
            )
            .expect("second corruption");
        let second_claim = restarted
            .claim_repair_if_due("workspace-test", retry_at + 3)
            .expect("second claim")
            .expect("second repair generation");
        assert_ne!(first_claim.claim_id, second_claim.claim_id);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn repair_claim_lease_recovers_in_process_and_rejects_stale_claims() {
        let root = test_root("repair-claim-lease");
        let state = DesktopXingshiRecoveryState::new(root.clone()).expect("state");
        state
            .begin_verification("workspace-test", 10_000, true)
            .expect("begin");
        state
            .finish_verification(
                "workspace-test",
                10_000,
                BackupVerificationOutcome::Failed {
                    anchor: Some(anchor("backup-a", &"a".repeat(64))),
                    kind: XingshiFormalErrorKind::BackupIntegrity,
                },
            )
            .expect("corruption");

        let first = state
            .claim_repair_if_due("workspace-test", 10_001)
            .expect("first claim")
            .expect("claim");
        let first_health = state.health().expect("claimed health");
        let expires_at = first_health
            .repair_claim_expires_at_unix_ms
            .expect("claim expiry");
        assert_eq!(
            first_health.repair_claim_id.as_deref(),
            Some(first.claim_id.as_str())
        );
        assert!(
            state
                .claim_repair_if_due("workspace-test", expires_at.saturating_sub(1))
                .expect("claim before expiry")
                .is_none()
        );

        let second = state
            .claim_repair_if_due("workspace-test", expires_at)
            .expect("claim after expiry")
            .expect("replacement claim");
        assert_ne!(first.claim_id, second.claim_id);
        assert_eq!(
            state.mark_repair_scheduled(&first, "repair-run-stale"),
            Err("xingshi.recovery.repair_claim_stale")
        );
        state
            .mark_repair_claim_failed(&second, expires_at.saturating_add(1))
            .expect("record enqueue failure");
        let failed = state.health().expect("failed claim health");
        assert!(failed.repair_required);
        assert!(!failed.repair_claimed);
        assert!(failed.repair_claim_id.is_none());
        assert!(failed.repair_claim_expires_at_unix_ms.is_none());
        assert!(failed.repair_retry_after_unix_ms.is_some());
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn verification_drain_is_bounded_and_wakes_when_the_verifier_finishes() {
        let root = test_root("verification-drain");
        let state =
            std::sync::Arc::new(DesktopXingshiRecoveryState::new(root.clone()).expect("state"));
        {
            let mut inner = state.inner.lock().expect("recovery state");
            reset_for_workspace(&mut inner.health, "workspace-test");
            inner.health.verification_in_flight = true;
        }
        let release_state = std::sync::Arc::clone(&state);
        let release = thread::spawn(move || {
            thread::sleep(Duration::from_millis(25));
            let mut inner = release_state.inner.lock().expect("recovery state");
            inner.health.verification_in_flight = false;
            drop(inner);
            release_state.verification_wake.notify_all();
        });
        state
            .wait_for_verification_idle(Duration::from_millis(500))
            .expect("drain completed");
        release.join().expect("join verifier release");

        {
            let mut inner = state.inner.lock().expect("recovery state");
            inner.health.verification_in_flight = true;
        }
        let started_at = Instant::now();
        assert_eq!(
            state.wait_for_verification_idle(Duration::from_millis(20)),
            Err("xingshi.recovery.verification_drain_timed_out")
        );
        assert!(started_at.elapsed() < Duration::from_millis(250));
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn every_post_stop_failure_restarts_and_response_loss_retry_is_idempotent() {
        let root = test_root("restart-finally");
        let state = DesktopXingshiRecoveryState::new(root.clone()).expect("state");
        let request = payload("restore-finally");
        let restarts = Cell::new(0_u32);
        let committed_receipt = Cell::new(None::<XingshiRestoreReceipt>);
        let first = state.restore_offline_with(
            request.clone(),
            30_000,
            |_| Ok(()),
            |runtime_request| {
                let restored = receipt(&request, &runtime_request.offline_fence_id);
                committed_receipt.set(Some(restored));
                Err("desktop.simulated_response_loss")
            },
            |_| {
                restarts.set(restarts.get() + 1);
                Ok(())
            },
        );
        assert_eq!(first, Err("desktop.simulated_response_loss"));
        assert_eq!(restarts.get(), 1);
        assert!(state.has_unresolved_restore_fence().expect("unresolved"));

        drop(state);
        let restarted_state =
            DesktopXingshiRecoveryState::new(root.clone()).expect("restarted state");
        assert!(
            restarted_state
                .health()
                .expect("health")
                .offline_restore_blocked
        );
        let expected = committed_receipt.take().expect("durable runtime receipt");
        let replay_calls = Cell::new(0_u32);
        let replay = restarted_state
            .restore_offline_with(
                request.clone(),
                31_000,
                |_| Ok(()),
                |runtime_request| {
                    replay_calls.set(replay_calls.get() + 1);
                    assert_eq!(
                        runtime_request.restored_at_unix_ms,
                        request.requested_at_unix_ms
                    );
                    let mut existing = expected.clone();
                    existing.disposition = XingshiRestoreDisposition::Existing;
                    Ok(existing)
                },
                |_| {
                    restarts.set(restarts.get() + 1);
                    Ok(())
                },
            )
            .expect("response-loss replay");
        assert_eq!(
            replay.receipt.disposition,
            XingshiRestoreDisposition::Existing
        );
        assert_eq!(replay_calls.get(), 1);
        assert_eq!(restarts.get(), 2);
        assert!(
            !restarted_state
                .has_unresolved_restore_fence()
                .expect("completed")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn fence_write_and_completed_write_failures_restart_without_entering_twice() {
        let root = test_root("fence-failures");
        let state = DesktopXingshiRecoveryState::new(root.clone()).expect("state");
        let request = payload("restore-write-failure");
        let fences = root.join("offline-fences");
        fs::remove_dir(&fences).expect("remove empty fences");
        fs::write(&fences, b"not-a-directory").expect("block fence directory");
        let restore_called = Cell::new(false);
        let restart_called = Cell::new(false);
        let failure = state.restore_offline_with(
            request.clone(),
            40_000,
            |_| Ok(()),
            |_| {
                restore_called.set(true);
                Err("unexpected")
            },
            |_| {
                restart_called.set(true);
                Ok(())
            },
        );
        assert_eq!(failure, Err("xingshi.recovery.fence_persist_failed"));
        assert!(!restore_called.get());
        assert!(restart_called.get());
        fs::remove_file(&fences).expect("remove blocker");
        fs::create_dir(&fences).expect("restore fences");

        let completed_restart = Cell::new(false);
        let durable_notebook_receipt = Cell::new(None);
        let holding = root.join("held-fences");
        let committed = state.restore_offline_with_notebook(
            request.clone(),
            41_000,
            |_| Ok(()),
            |runtime_request| {
                let restored = receipt(&request, &runtime_request.offline_fence_id);
                fs::rename(&fences, &holding).expect("move fences after commit");
                fs::write(&fences, b"block-completed").expect("block completed parent");
                Ok(restored)
            },
            |prepared, _, hash| {
                let restored = test_notebook_restore_receipt(prepared, hash)?;
                durable_notebook_receipt.set(Some(restored.clone()));
                Ok(restored)
            },
            |_| {
                completed_restart.set(true);
                Ok(())
            },
        );
        assert_eq!(committed, Err("xingshi.recovery.fence_persist_failed"));
        assert!(completed_restart.get());
        fs::remove_file(&fences).expect("remove completed blocker");
        fs::rename(&holding, &fences).expect("restore fence directory");

        let replay_restore_called = Cell::new(false);
        let repaired = DesktopXingshiRecoveryState::new(root.clone()).expect("restart")
            .restore_offline_with_notebook(
                request.clone(),
                42_000,
                |_| Ok(()),
                |runtime_request| {
                    replay_restore_called.set(true);
                    let mut existing = receipt(&request, &runtime_request.offline_fence_id);
                    existing.disposition = XingshiRestoreDisposition::Existing;
                    Ok(existing)
                },
                |_, _, hash| {
                    let original = durable_notebook_receipt.take().expect("Notebook applied before fence failure");
                    assert_eq!(original.postgres_restore_receipt_sha256, hash);
                    Ok(original)
                },
                |_| Ok(()),
            )
            .expect("repair missing completed receipt");
        assert!(replay_restore_called.get());
        assert_eq!(
            repaired.receipt.disposition,
            XingshiRestoreDisposition::Existing
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn corrupt_or_oversized_control_files_are_bounded_and_rebuilt_from_stable_payload() {
        let root = test_root("bounded-controls");
        let state = DesktopXingshiRecoveryState::new(root.clone()).expect("state");
        let request = payload("restore-bounded");
        let prepared_path = state.prepared_fence_path(&request.restore_id);
        fs::write(
            &prepared_path,
            vec![b'x'; MAX_RECOVERY_CONTROL_FILE_BYTES as usize + 1],
        )
        .expect("oversized prepared");
        let restored = state
            .restore_offline_with(
                request.clone(),
                50_000,
                |_| Ok(()),
                |runtime_request| {
                    assert_eq!(
                        runtime_request.restored_at_unix_ms,
                        request.requested_at_unix_ms
                    );
                    Ok(receipt(&request, &runtime_request.offline_fence_id))
                },
                |_| Ok(()),
            )
            .expect("rebuild oversized prepared");
        assert_eq!(restored.receipt.restore_id, request.restore_id);

        let completed_path = state.completed_fence_path(&request.restore_id);
        fs::remove_file(&completed_path).expect("remove completed");
        fs::write(&completed_path, b"{partial").expect("partial completed");
        let runtime_replayed = Cell::new(false);
        state
            .restore_offline_with(
                request.clone(),
                51_000,
                |_| Ok(()),
                |runtime_request| {
                    runtime_replayed.set(true);
                    let mut existing = receipt(&request, &runtime_request.offline_fence_id);
                    existing.disposition = XingshiRestoreDisposition::Existing;
                    Ok(existing)
                },
                |_| Ok(()),
            )
            .expect("quarantine and rebuild partial completed");
        assert!(runtime_replayed.get());

        let tampered_request = payload("restore-valid-json-tamper");
        let tampered_prepared = state
            .load_or_create_fence(&tampered_request, 52_000)
            .expect("prepared fence");
        let mut altered = tampered_prepared;
        altered.offline_fence_id = "xrfence-valid-json-but-wrong".to_owned();
        fs::write(
            state.prepared_fence_path(&tampered_request.restore_id),
            serde_json::to_vec(&altered).expect("serialize altered prepared"),
        )
        .expect("tamper prepared with valid JSON");
        let rebuilt = state
            .restore_offline_with(
                tampered_request.clone(),
                52_100,
                |_| Ok(()),
                |runtime_request| {
                    assert_ne!(
                        runtime_request.offline_fence_id,
                        "xrfence-valid-json-but-wrong"
                    );
                    Ok(receipt(
                        &tampered_request,
                        &runtime_request.offline_fence_id,
                    ))
                },
                |_| Ok(()),
            )
            .expect("rebuild internally inconsistent prepared fence");
        assert_eq!(rebuilt.receipt.restore_id, tampered_request.restore_id);
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn permanent_restore_failure_is_audited_without_blocking_a_new_restore_id() {
        let root = test_root("permanent-restore-failure");
        let state = DesktopXingshiRecoveryState::new(root.clone()).expect("state");
        let failed_request = payload("restore-wrong-hash");
        let restarts = Cell::new(0_u32);
        let failure = state.restore_offline_with(
            failed_request.clone(),
            55_000,
            |_| Ok(()),
            |_| Err("xingshi.recovery.backup_unrecoverable"),
            |_| {
                restarts.set(restarts.get() + 1);
                Ok(())
            },
        );
        assert_eq!(failure, Err("xingshi.recovery.backup_unrecoverable"));
        assert_eq!(restarts.get(), 1);
        assert!(
            !state
                .has_unresolved_restore_fence()
                .expect("permanent failure is terminal")
        );
        assert!(
            state
                .failed_fence_path(&failed_request.restore_id)
                .is_file()
        );
        assert!(state.has_confirmed_failed_fence(&failed_request.restore_id));
        drop(state);

        let restarted = DesktopXingshiRecoveryState::new(root.clone()).expect("restart");
        assert!(!restarted.health().expect("health").offline_restore_blocked);
        let mut corrected_request = failed_request;
        corrected_request.restore_id = "restore-corrected-new-id".to_owned();
        let corrected = restarted
            .restore_offline_with(
                corrected_request.clone(),
                55_100,
                |_| Ok(()),
                |runtime_request| {
                    Ok(receipt(
                        &corrected_request,
                        &runtime_request.offline_fence_id,
                    ))
                },
                |_| Ok(()),
            )
            .expect("new restore id remains usable");
        assert_eq!(
            corrected.receipt.disposition,
            XingshiRestoreDisposition::Restored
        );

        let transient_request = payload("restore-transient-unavailable");
        let transient = restarted.restore_offline_with(
            transient_request,
            55_200,
            |_| Ok(()),
            |_| Err("xingshi.recovery.restore_unavailable"),
            |_| Ok(()),
        );
        assert_eq!(transient, Err("xingshi.recovery.restore_unavailable"));
        assert!(!restarted.has_confirmed_failed_fence("restore-transient-unavailable"));
        assert!(
            restarted
                .has_unresolved_restore_fence()
                .expect("transient failure remains resumable")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn health_snapshot_falls_back_to_previous_complete_generation() {
        let root = test_root("health-fallback");
        let state = DesktopXingshiRecoveryState::new(root.clone()).expect("state");
        state
            .begin_verification("workspace-test", 60_000, true)
            .expect("persist generation one");
        state
            .finish_verification(
                "workspace-test",
                60_001,
                BackupVerificationOutcome::Verified {
                    anchor: anchor("backup-health", &"c".repeat(64)),
                    receipt: verification("backup-health", &"c".repeat(64), 60_001),
                },
            )
            .expect("persist generation two");
        let snapshots = recovery_health_snapshots(&root).expect("snapshots");
        assert_eq!(snapshots.len(), 2);
        fs::write(&snapshots[1].0, b"{torn").expect("tear newest generation");
        drop(state);
        let recovered = DesktopXingshiRecoveryState::new(root.clone()).expect("fallback state");
        let health = recovered.health().expect("fallback health");
        assert_eq!(health.workspace_id.as_deref(), Some("workspace-test"));
        assert!(!health.verification_in_flight);
        assert_eq!(
            health.error.as_ref().map(|error| error.code.as_str()),
            Some("xingshi.recovery.verification_interrupted")
        );
        recovered
            .begin_verification("workspace-test", 60_002, true)
            .expect("persist after fallback");
        recovered
            .finish_verification(
                "workspace-test",
                60_003,
                BackupVerificationOutcome::Verified {
                    anchor: anchor("backup-health-recovered", &"d".repeat(64)),
                    receipt: verification("backup-health-recovered", &"d".repeat(64), 60_003),
                },
            )
            .expect("finish after fallback");
        drop(recovered);
        let reloaded =
            DesktopXingshiRecoveryState::new(root.clone()).expect("reload new generation");
        assert_eq!(
            reloaded.health().expect("new health").status,
            XingshiBackupRecoveryStatus::Healthy
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn health_snapshot_binds_the_payload_generation_to_its_file_name() {
        let root = test_root("health-generation-binding");
        let state = DesktopXingshiRecoveryState::new(root.clone()).expect("state");
        state
            .begin_verification("workspace-test", 61_000, true)
            .expect("persist first generation");
        state
            .finish_verification(
                "workspace-test",
                61_001,
                BackupVerificationOutcome::Verified {
                    anchor: anchor("backup-generation", &"e".repeat(64)),
                    receipt: verification("backup-generation", &"e".repeat(64), 61_001),
                },
            )
            .expect("persist second generation");
        let snapshots = recovery_health_snapshots(&root).expect("snapshots");
        let mut newest =
            read_json::<PersistedRecoveryHealth>(&snapshots[1].0).expect("newest health");
        newest.generation = newest.generation.saturating_add(100);
        fs::write(
            &snapshots[1].0,
            serde_json::to_vec(&newest).expect("serialize mismatched generation"),
        )
        .expect("write mismatched generation");
        drop(state);
        let recovered = DesktopXingshiRecoveryState::new(root.clone()).expect("fallback");
        assert_eq!(
            recovered
                .health()
                .expect("health")
                .error
                .as_ref()
                .map(|warning| warning.code.as_str()),
            Some("xingshi.recovery.verification_interrupted")
        );
        fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn startup_resume_retries_the_initial_beichen_pause_before_restoring() {
        let pause_calls = Cell::new(0_u32);
        let failures = Cell::new(0_u32);
        let waits = Cell::new(0_u32);
        let person_id = retry_startup_beichen_pause(
            || false,
            || {
                let call = pause_calls.get() + 1;
                pause_calls.set(call);
                if call == 1 {
                    Err("beichen.pause.transient_failure")
                } else {
                    Ok(Some("person-recovered".to_owned()))
                }
            },
            || failures.set(failures.get() + 1),
            || waits.set(waits.get() + 1),
        );
        assert_eq!(person_id, Some(Some("person-recovered".to_owned())));
        assert_eq!(pause_calls.get(), 2);
        assert_eq!(failures.get(), 1);
        assert_eq!(waits.get(), 1);
    }

    #[test]
    #[ignore = "requires the prepared PostgreSQL Windows runtime"]
    fn real_postgres_restore_repair_and_second_generation_round_trip() {
        let runtime = PathBuf::from(
            std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
        )
        .canonicalize()
        .expect("runtime");
        let root = test_root("real-postgres");
        let cluster = root.join("cluster");
        let credential =
            BootstrapCredential::from_secret("f".repeat(64)).expect("bootstrap credential");
        PostgresClusterInitializer::new(&runtime, &cluster)
            .expect("initializer")
            .initialize(&credential)
            .expect("cluster");
        let mut manager =
            PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
        manager.start().expect("start PostgreSQL");
        let key = WorkspaceDatabaseKey::new("a".repeat(32)).expect("workspace key");
        let target = DatabaseTarget::workspace(&key);
        let catalog = manager.database_catalog().expect("catalog");
        catalog
            .ensure_workspace_database(&key)
            .expect("workspace database");
        catalog
            .apply_migrations(&target, &job_migration_set().expect("job migrations"))
            .expect("apply job migrations");
        catalog
            .apply_migrations(
                &target,
                &xingshi_formal_migration_set().expect("xingshi migrations"),
            )
            .expect("apply xingshi migrations");
        catalog
            .apply_migrations(
                &target,
                &beichen_governance_migration_set().expect("governance migrations"),
            )
            .expect("apply governance migrations");

        let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("store"));
        let backup = XingshiJsonlBackupService::new(
            catalog.connect(&target).expect("backup"),
            &root.join("backups"),
            env!("CARGO_PKG_VERSION"),
        )
        .expect("backup service");
        store
            .upsert_settings(UpsertFormalSettingsRequest {
                workspace_id: "workspace-test".to_owned(),
                enabled: true,
                timezone_name: "Asia/Hong_Kong".to_owned(),
                binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
                expected_revision: None,
                now_unix_ms: 1_000,
            })
            .expect("initial settings");
        let source_run = claim_monthly_backup(&store, 1, "2026-07", 2_000);
        let source =
            execute_formal_backup(&store, &backup, &source_run, "xbackup-real-source", 3_000);
        backup
            .verify_latest_backup("workspace-test", 3_001)
            .expect("source verification");

        let active = claim_weekly_run(&store, 2, "2026-W31", 3_050);
        store
            .upsert_settings(UpsertFormalSettingsRequest {
                workspace_id: "workspace-test".to_owned(),
                enabled: false,
                timezone_name: "Asia/Hong_Kong".to_owned(),
                binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
                expected_revision: Some(1),
                now_unix_ms: 3_100,
            })
            .expect("mutate settings");
        let recovery_root = root.join("desktop-recovery");
        let recovery =
            DesktopXingshiRecoveryState::new(recovery_root.clone()).expect("recovery state");
        let restore_payload = XingshiOfflineRestorePayload {
            restore_id: "restore-real-response-loss".to_owned(),
            backup: BackupRequest {
                backup_id: source.backup_id.clone(),
                run_id: source.run_id.clone(),
                workspace_id: source.workspace_id.clone(),
                period_key: source.period_key.clone(),
                created_at_unix_ms: source.manifest.created_at_unix_ms,
            },
            expected_manifest_sha256: source.manifest_sha256.clone(),
            expected_notebook_chain_sha256: "c".repeat(64),
            mode: XingshiRestoreMode::ReplaceWorkspace,
            requested_at_unix_ms: 4_000,
        };
        let stopped = Cell::new(0_u32);
        let restarted = Cell::new(0_u32);
        let conflict = recovery.restore_offline_with(
            restore_payload.clone(),
            4_000,
            |_| {
                stopped.set(stopped.get() + 1);
                Ok(())
            },
            |request| {
                backup
                    .restore_backup_offline(request)
                    .map_err(map_restore_error)
            },
            |_| {
                restarted.set(restarted.get() + 1);
                Ok(())
            },
        );
        assert_eq!(
            conflict,
            Err("xingshi.recovery.restore_conflict_active_work")
        );
        assert_eq!(stopped.get(), 1);
        assert_eq!(restarted.get(), 1);
        store
            .cancel_run(&active.run_id, "allow-real-restore", 4_001)
            .expect("cancel active run");

        let durable_receipt = Cell::new(None::<XingshiRestoreReceipt>);
        let response_lost = recovery.restore_offline_with(
            restore_payload.clone(),
            4_100,
            |_| {
                stopped.set(stopped.get() + 1);
                Ok(())
            },
            |request| {
                let receipt = backup
                    .restore_backup_offline(request)
                    .map_err(map_restore_error)?;
                durable_receipt.set(Some(receipt));
                Err("desktop.simulated_response_loss")
            },
            |_| {
                restarted.set(restarted.get() + 1);
                Ok(())
            },
        );
        assert_eq!(response_lost, Err("desktop.simulated_response_loss"));
        assert!(
            store
                .get_settings("workspace-test")
                .expect("query after commit")
                .expect("restored settings")
                .enabled
        );
        let replay = recovery
            .restore_offline_with(
                restore_payload.clone(),
                4_200,
                |_| {
                    stopped.set(stopped.get() + 1);
                    Ok(())
                },
                |request| {
                    backup
                        .restore_backup_offline(request)
                        .map_err(map_restore_error)
                },
                |_| {
                    restarted.set(restarted.get() + 1);
                    Ok(())
                },
            )
            .expect("response-loss replay");
        assert_eq!(
            replay.receipt.disposition,
            XingshiRestoreDisposition::Existing
        );
        assert_eq!(replay.receipt, {
            let mut receipt = durable_receipt.take().expect("durable receipt");
            receipt.disposition = XingshiRestoreDisposition::Existing;
            receipt
        });
        assert_eq!(stopped.get(), 3);
        assert_eq!(restarted.get(), 3);

        let post_restore_run = claim_monthly_backup(&store, 3, "2026-08", 5_000);
        let post_restore = execute_formal_backup(
            &store,
            &backup,
            &post_restore_run,
            "xbackup-real-postrestore",
            5_100,
        );
        let post_verify = backup
            .verify_latest_backup("workspace-test", 5_101)
            .expect("post-restore verification");
        recovery
            .begin_verification("workspace-test", 5_101, true)
            .expect("begin healthy observation");
        recovery
            .finish_verification(
                "workspace-test",
                5_101,
                BackupVerificationOutcome::Verified {
                    anchor: backup
                        .latest_local_backup_anchor("workspace-test")
                        .expect("post-restore anchor"),
                    receipt: post_verify,
                },
            )
            .expect("healthy observation");
        let corrupt_table = post_restore
            .manifest
            .tables
            .first()
            .expect("backup table")
            .file_name
            .clone();
        let mut corrupt = OpenOptions::new()
            .append(true)
            .open(PathBuf::from(&post_restore.directory).join(corrupt_table))
            .expect("open backup table");
        corrupt.write_all(b"\n").expect("tamper backup");
        corrupt.sync_all().expect("sync tamper");
        let corrupt_anchor = backup
            .latest_local_backup_anchor("workspace-test")
            .expect("corrupt anchor remains queryable");
        let corruption_kind = backup
            .verify_latest_backup("workspace-test", 5_200)
            .expect_err("tampered backup must fail")
            .kind();
        recovery
            .begin_verification("workspace-test", 5_200, true)
            .expect("begin corruption observation");
        recovery
            .finish_verification(
                "workspace-test",
                5_200,
                BackupVerificationOutcome::Failed {
                    anchor: Some(corrupt_anchor),
                    kind: corruption_kind,
                },
            )
            .expect("record corruption");
        let repair = recovery
            .claim_repair_if_due("workspace-test", 5_201)
            .expect("repair claim")
            .expect("unique repair required");
        assert_eq!(
            repair.corrupt_backup_id.as_deref(),
            Some(post_restore.backup_id.as_str())
        );
        let repair_run = claim_monthly_backup(&store, 4, "2026-09", 5_300);
        recovery
            .mark_repair_scheduled(&repair, &repair_run.run_id)
            .expect("repair scheduled");
        let repaired =
            execute_formal_backup(&store, &backup, &repair_run, "xbackup-real-repaired", 5_400);
        let repaired_anchor = backup
            .latest_local_backup_anchor("workspace-test")
            .expect("repaired anchor");
        let repaired_verification = backup
            .verify_latest_backup("workspace-test", 5_401)
            .expect("repaired verification");
        recovery
            .begin_verification("workspace-test", 5_401, true)
            .expect("begin repair verification");
        recovery
            .finish_verification(
                "workspace-test",
                5_401,
                BackupVerificationOutcome::Verified {
                    anchor: repaired_anchor,
                    receipt: repaired_verification,
                },
            )
            .expect("complete repair verification");
        assert_eq!(
            recovery.health().expect("healthy after repair").status,
            XingshiBackupRecoveryStatus::Healthy
        );

        let repaired_table = repaired
            .manifest
            .tables
            .first()
            .expect("repaired table")
            .file_name
            .clone();
        let mut second_corruption = OpenOptions::new()
            .append(true)
            .open(PathBuf::from(&repaired.directory).join(repaired_table))
            .expect("open repaired table");
        second_corruption
            .write_all(b"\n")
            .expect("tamper repaired backup");
        second_corruption.sync_all().expect("sync second tamper");
        let second_anchor = backup
            .latest_local_backup_anchor("workspace-test")
            .expect("second anchor");
        let second_kind = backup
            .verify_latest_backup("workspace-test", 5_500)
            .expect_err("second tamper")
            .kind();
        recovery
            .begin_verification("workspace-test", 5_500, true)
            .expect("begin second corruption");
        recovery
            .finish_verification(
                "workspace-test",
                5_500,
                BackupVerificationOutcome::Failed {
                    anchor: Some(second_anchor),
                    kind: second_kind,
                },
            )
            .expect("record second corruption");
        assert!(
            recovery
                .claim_repair_if_due("workspace-test", 5_501)
                .expect("second repair claim")
                .is_some(),
            "a verified repair must not suppress a later repair generation"
        );

        drop(backup);
        drop(store);
        manager
            .stop(StopReason::ApplicationShutdown)
            .expect("stop PostgreSQL");
        fs::remove_dir_all(root).expect("cleanup");
    }

    fn claim_monthly_backup(
        store: &PostgresXingshiFormalStore,
        index: u32,
        period_key: &str,
        now_unix_ms: u64,
    ) -> FormalRunRecord {
        store
            .claim_period(ClaimPeriodRequest {
                run_id: format!("formal-backup-run-{index}"),
                job_id: format!("formal-backup-job-{index}"),
                workspace_id: "workspace-test".to_owned(),
                task_kind: FormalTaskKind::MonthlyBackup,
                period_key: period_key.to_owned(),
                trigger_kind: "manual".to_owned(),
                timezone_name: "Asia/Hong_Kong".to_owned(),
                window_start_unix_ms: now_unix_ms,
                window_end_exclusive_unix_ms: now_unix_ms + 100,
                graph_id: "default-memory".to_owned(),
                graph_hash: format!("{index:064x}"),
                binding_version: 1,
                prompt_bundle_hash: format!("{:064x}", index + 100),
                output_contract_version: 1,
                route: json!({"channel_id": "real-test", "model_id": "controlled"}),
                source_selection: None,
                supersession_kind: None,
                supersedes_run_id: None,
                source_fingerprint_sha256: None,
                now_unix_ms,
            })
            .expect("claim monthly backup")
            .run
    }

    fn execute_formal_backup(
        store: &PostgresXingshiFormalStore,
        backup: &XingshiJsonlBackupService,
        run: &FormalRunRecord,
        backup_id: &str,
        now_unix_ms: u64,
    ) -> XingshiBackupReceipt {
        let input_sha256 = "9".repeat(64);
        store
            .start_step(StartStepRequest {
                run_id: run.run_id.clone(),
                step_id: "backup-preflight".to_owned(),
                step_kind: FormalStepKind::Preflight,
                attempt: 1,
                input_sha256: input_sha256.clone(),
                input_artifact_refs: vec![],
                now_unix_ms,
            })
            .expect("start backup preflight");
        store
            .finish_step(FinishStepRequest {
                run_id: run.run_id.clone(),
                step_id: "backup-preflight".to_owned(),
                attempt: 1,
                input_sha256: input_sha256.clone(),
                status: FormalStepStatus::Completed,
                output_sha256: Some("a".repeat(64)),
                output_artifact_ref: Some("backup-preflight-artifact".to_owned()),
                beichen_run_id: None,
                error_code: None,
                now_unix_ms: now_unix_ms + 1,
            })
            .expect("finish backup preflight");
        store
            .start_step(StartStepRequest {
                run_id: run.run_id.clone(),
                step_id: "backup-export".to_owned(),
                step_kind: FormalStepKind::Backup,
                attempt: 1,
                input_sha256: input_sha256.clone(),
                input_artifact_refs: vec![],
                now_unix_ms: now_unix_ms + 2,
            })
            .expect("start backup export");
        let created = backup
            .create_backup(BackupRequest {
                backup_id: backup_id.to_owned(),
                run_id: run.run_id.clone(),
                workspace_id: "workspace-test".to_owned(),
                period_key: run.period_key.clone(),
                created_at_unix_ms: now_unix_ms + 4,
            })
            .expect("create real backup");
        store
            .finish_step(FinishStepRequest {
                run_id: run.run_id.clone(),
                step_id: "backup-export".to_owned(),
                attempt: 1,
                input_sha256,
                status: FormalStepStatus::Completed,
                output_sha256: Some(created.manifest_sha256.clone()),
                output_artifact_ref: Some(created.backup_id.clone()),
                beichen_run_id: None,
                error_code: None,
                now_unix_ms: now_unix_ms + 5,
            })
            .expect("finish backup export");
        store
            .record_barrier(RecordBarrierRequest {
                run_id: run.run_id.clone(),
                barrier_id: "barrier-backup-verified".to_owned(),
                barrier_kind: FormalBarrierKind::BackupVerified,
                status: BarrierStatus::Satisfied,
                evidence: json!({
                    "backup_id": created.backup_id.clone(),
                    "manifest_sha256": created.manifest_sha256.clone(),
                }),
                now_unix_ms: now_unix_ms + 6,
            })
            .expect("record backup verification barrier");
        store
            .start_step(StartStepRequest {
                run_id: run.run_id.clone(),
                step_id: "backup-finalize".to_owned(),
                step_kind: FormalStepKind::Finalize,
                attempt: 1,
                input_sha256: created.manifest_sha256.clone(),
                input_artifact_refs: vec![created.backup_id.clone()],
                now_unix_ms: now_unix_ms + 7,
            })
            .expect("start backup finalize");
        store
            .finalize_run(
                &run.run_id,
                FormalRunStatus::Completed,
                json!({"outcome": "backup-complete"}),
                now_unix_ms + 8,
            )
            .expect("finalize backup");
        created
    }

    fn claim_weekly_run(
        store: &PostgresXingshiFormalStore,
        index: u32,
        period_key: &str,
        now_unix_ms: u64,
    ) -> FormalRunRecord {
        store
            .claim_period(ClaimPeriodRequest {
                run_id: format!("formal-weekly-run-{index}"),
                job_id: format!("formal-weekly-job-{index}"),
                workspace_id: "workspace-test".to_owned(),
                task_kind: FormalTaskKind::WeeklyJournal,
                period_key: period_key.to_owned(),
                trigger_kind: "manual".to_owned(),
                timezone_name: "Asia/Hong_Kong".to_owned(),
                window_start_unix_ms: now_unix_ms,
                window_end_exclusive_unix_ms: now_unix_ms + 100,
                graph_id: "default-memory".to_owned(),
                graph_hash: format!("{index:064x}"),
                binding_version: 1,
                prompt_bundle_hash: format!("{:064x}", index + 100),
                output_contract_version: 1,
                route: json!({"channel_id": "real-test", "model_id": "controlled"}),
                supersession_kind: None,
                source_selection: None,
                supersedes_run_id: None,
                source_fingerprint_sha256: None,
                now_unix_ms,
            })
            .expect("claim weekly run")
            .run
    }
}
