use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, TryLockError};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const ACTIVE_CAPTURE_TTL_MS: u64 = 5 * 60 * 1_000;
const COMPLETED_CAPTURE_RETENTION_MS: u64 = 10 * 60 * 1_000;
const MAX_RETAINED_CAPTURES: usize = 8;
const MAX_CORRELATED_GATEWAY_REQUESTS: usize = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CognitionChainCaptureTarget {
    #[default]
    Conversation,
    FormalCommit,
    RecoveryCache,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CognitionChainCaptureArmReceipt {
    pub schema_version: u8,
    pub owner_scope: &'static str,
    pub workspace_scope: &'static str,
    pub request_alias: String,
    pub target: CognitionChainCaptureTarget,
    pub active_until_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CognitionChainEvidenceProjection {
    pub schema_version: u8,
    pub owner_scope: &'static str,
    pub workspace_scope: &'static str,
    pub request_alias: String,
    pub target: CognitionChainCaptureTarget,
    pub capture_state: &'static str,
    pub armed_at_unix_ms: u64,
    pub active_until_unix_ms: u64,
    pub completed_at_unix_ms: Option<u64>,
    pub formal_memory: FormalMemoryEvidence,
    pub cognition_context: CognitionContextEvidence,
    pub formal_commit: FormalCommitEvidence,
    pub recovery_cache: RecoveryCacheEvidence,
    pub evidence_gaps: Vec<&'static str>,
    pub observation_incomplete: bool,
    pub dropped_observation_count: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormalCommitEvidence {
    pub attempted: bool,
    pub outcome: Option<&'static str>,
    pub formal_run_alias: Option<String>,
    pub formal_step_alias: Option<String>,
    pub attempt: Option<u32>,
    pub source_manifest_sha256: Option<String>,
    pub source_fingerprint_sha256: Option<String>,
    pub proposal_count: Option<u32>,
    pub commit_noop: Option<bool>,
    pub commit_receipt_sha256: Option<String>,
    pub committed_row_count: Option<u32>,
    pub commit_applied_barrier: Option<bool>,
    pub cognition_epoch: Option<u64>,
    pub error_code: Option<&'static str>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecoveryCacheEvidence {
    pub attempted: bool,
    pub outcome: Option<&'static str>,
    pub activation_alias: Option<String>,
    pub initial_state: Option<&'static str>,
    pub draining_observed: Option<bool>,
    pub closed_observed: Option<bool>,
    pub drain_pages: Option<u32>,
    pub drained_entries: Option<u32>,
    pub replay_confirmed_entries: Option<u32>,
    pub expected_watermark: Option<u64>,
    pub confirmed_watermark: Option<u64>,
    pub tail_stable: Option<bool>,
    pub owner_probe_receipt_sha256: Option<String>,
    pub close_receipt_sha256: Option<String>,
    pub owner_receipt_sha256: Option<String>,
    pub error_code: Option<&'static str>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormalMemoryEvidence {
    pub attempted: bool,
    pub outcome: Option<&'static str>,
    pub conversation_trace_alias: Option<String>,
    pub pre_m01_watermark: Option<u64>,
    pub post_m01_watermark: Option<u64>,
    pub pages_attempted: Option<u32>,
    pub pages_ingested: Option<u32>,
    pub entries_observed: Option<u32>,
    pub entries_inserted: Option<u32>,
    pub duplicate_entries: Option<u32>,
    pub last_source_cursor: Option<u64>,
    pub last_next_source_cursor: Option<u64>,
    pub source_high_watermark: Option<u64>,
    pub first_journal_content_sha256: Option<String>,
    pub last_journal_content_sha256: Option<String>,
    pub source_receipt_sha256: Option<String>,
    pub source_fingerprint_sha256: Option<String>,
    pub error_code: Option<&'static str>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CognitionContextEvidence {
    pub attempted: bool,
    pub outcome: Option<&'static str>,
    pub conversation_trace_alias: Option<String>,
    pub gateway_request_alias: Option<String>,
    pub run_alias: Option<String>,
    pub trusted_binding_match: Option<bool>,
    pub result_count: Option<u32>,
    pub truncated: Option<bool>,
    pub output_bytes: Option<u32>,
    pub context_receipt_sha256: Option<String>,
    pub error_code: Option<&'static str>,
}

#[derive(Debug)]
struct Capture {
    owner_scope_alias: String,
    workspace_scope_alias: String,
    request_alias: String,
    target: CognitionChainCaptureTarget,
    gateway_request_aliases: Vec<String>,
    armed_at_unix_ms: u64,
    active_until_unix_ms: u64,
    completed_at_unix_ms: Option<u64>,
    retain_until_unix_ms: u64,
    dropped_observation_count_at_arm: u64,
    dropped_observation_count_at_completion: Option<u64>,
    formal_memory: FormalMemoryEvidence,
    cognition_context: CognitionContextEvidence,
    formal_commit: FormalCommitEvidence,
    recovery_cache: RecoveryCacheEvidence,
}

#[derive(Clone, Copy)]
pub(crate) struct FormalCommitAppliedObservation<'a> {
    pub owner_person_id: &'a str,
    pub personal_workspace_id: &'a str,
    pub run_id: &'a str,
    pub commit_noop: bool,
    pub commit_receipt_sha256: Option<&'a str>,
    pub committed_row_count: u32,
    pub observed_at_unix_ms: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct FormalCommitFinishedObservation<'a> {
    pub owner_person_id: &'a str,
    pub personal_workspace_id: &'a str,
    pub run_id: &'a str,
    pub barrier_applied: bool,
    pub outcome: &'static str,
    pub error_code: Option<&'static str>,
    pub observed_at_unix_ms: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct RecoveryFinishedObservation<'a> {
    pub owner_person_id: &'a str,
    pub personal_workspace_id: &'a str,
    pub correlation_id: &'a str,
    pub confirmed_watermark: Option<u64>,
    pub owner_receipt_sha256: Option<&'a str>,
    pub outcome: &'static str,
    pub error_code: Option<&'static str>,
    pub observed_at_unix_ms: u64,
}

#[derive(Debug, Default)]
pub(crate) struct CognitionChainDiagnostics {
    captures: Mutex<VecDeque<Capture>>,
    dropped_observation_count: AtomicU64,
}

impl CognitionChainDiagnostics {
    #[allow(
        dead_code,
        reason = "Retained legacy unscoped diagnostics adapter; active callers use target-scoped capture."
    )]
    pub(crate) fn arm(
        &self,
        owner_person_id: &str,
        personal_workspace_id: &str,
        request_id: &str,
        now_unix_ms: u64,
    ) -> Result<CognitionChainCaptureArmReceipt, &'static str> {
        self.arm_for_target(
            owner_person_id,
            personal_workspace_id,
            request_id,
            CognitionChainCaptureTarget::Conversation,
            now_unix_ms,
        )
    }

    pub(crate) fn arm_for_target(
        &self,
        owner_person_id: &str,
        personal_workspace_id: &str,
        request_id: &str,
        target: CognitionChainCaptureTarget,
        now_unix_ms: u64,
    ) -> Result<CognitionChainCaptureArmReceipt, &'static str> {
        if !valid_scope_component(owner_person_id, 256)
            || !valid_scope_component(personal_workspace_id, 256)
            || !valid_scope_component(request_id, 128)
            || now_unix_ms == 0
        {
            return Err("beichen.cognition_chain_diagnostics_request_invalid");
        }
        let active_until_unix_ms = now_unix_ms
            .checked_add(ACTIVE_CAPTURE_TTL_MS)
            .ok_or("beichen.cognition_chain_diagnostics_request_invalid")?;
        let retain_until_unix_ms = active_until_unix_ms
            .checked_add(COMPLETED_CAPTURE_RETENTION_MS)
            .ok_or("beichen.cognition_chain_diagnostics_request_invalid")?;
        let owner_scope_alias = alias("owner_scope", owner_person_id);
        let workspace_scope_alias = alias("workspace_scope", personal_workspace_id);
        let request_alias = alias("request", request_id);
        let mut captures = self
            .captures
            .try_lock()
            .map_err(map_diagnostic_lock_error)?;
        prune_expired(&mut captures, now_unix_ms);
        if captures.iter().any(|capture| {
            capture.completed_at_unix_ms.is_none() && now_unix_ms < capture.active_until_unix_ms
        }) {
            return Err("beichen.cognition_chain_diagnostics_busy");
        }
        if captures.iter().any(|capture| {
            capture.owner_scope_alias == owner_scope_alias
                && capture.workspace_scope_alias == workspace_scope_alias
                && capture.request_alias == request_alias
                && capture.target == target
        }) {
            return Err("beichen.cognition_chain_diagnostics_request_exists");
        }
        while captures.len() >= MAX_RETAINED_CAPTURES {
            captures.pop_front();
        }
        captures.push_back(Capture {
            owner_scope_alias,
            workspace_scope_alias,
            request_alias: request_alias.clone(),
            target,
            gateway_request_aliases: Vec::new(),
            armed_at_unix_ms: now_unix_ms,
            active_until_unix_ms,
            completed_at_unix_ms: None,
            retain_until_unix_ms,
            dropped_observation_count_at_arm: self
                .dropped_observation_count
                .load(Ordering::Acquire),
            dropped_observation_count_at_completion: None,
            formal_memory: FormalMemoryEvidence::default(),
            cognition_context: CognitionContextEvidence::default(),
            formal_commit: FormalCommitEvidence::default(),
            recovery_cache: RecoveryCacheEvidence::default(),
        });
        Ok(CognitionChainCaptureArmReceipt {
            schema_version: 1,
            owner_scope: "current_authenticated_person",
            workspace_scope: "current_personal_workspace",
            request_alias,
            target,
            active_until_unix_ms,
        })
    }

    #[allow(
        dead_code,
        reason = "Retained legacy unscoped diagnostics adapter; active callers use target-scoped capture."
    )]
    pub(crate) fn read(
        &self,
        owner_person_id: &str,
        personal_workspace_id: &str,
        request_id: &str,
        now_unix_ms: u64,
    ) -> Result<CognitionChainEvidenceProjection, &'static str> {
        self.read_for_target(
            owner_person_id,
            personal_workspace_id,
            request_id,
            CognitionChainCaptureTarget::Conversation,
            now_unix_ms,
        )
    }

    pub(crate) fn read_for_target(
        &self,
        owner_person_id: &str,
        personal_workspace_id: &str,
        request_id: &str,
        target: CognitionChainCaptureTarget,
        now_unix_ms: u64,
    ) -> Result<CognitionChainEvidenceProjection, &'static str> {
        if !valid_scope_component(owner_person_id, 256)
            || !valid_scope_component(personal_workspace_id, 256)
            || !valid_scope_component(request_id, 128)
            || now_unix_ms == 0
        {
            return Err("beichen.cognition_chain_diagnostics_request_invalid");
        }
        let mut captures = self
            .captures
            .try_lock()
            .map_err(map_diagnostic_lock_error)?;
        prune_expired(&mut captures, now_unix_ms);
        let owner_scope_alias = alias("owner_scope", owner_person_id);
        let workspace_scope_alias = alias("workspace_scope", personal_workspace_id);
        let request_alias = alias("request", request_id);
        let capture = captures
            .iter()
            .find(|capture| {
                capture.owner_scope_alias == owner_scope_alias
                    && capture.workspace_scope_alias == workspace_scope_alias
                    && capture.request_alias == request_alias
                    && capture.target == target
            })
            .ok_or("beichen.cognition_chain_diagnostics_not_found")?;
        let capture_state = if capture.completed_at_unix_ms.is_some() {
            "completed"
        } else if now_unix_ms < capture.active_until_unix_ms {
            "active"
        } else {
            "expired"
        };
        let dropped_observation_count_at_arm = capture.dropped_observation_count_at_arm;
        let dropped_observation_count_at_completion =
            capture.dropped_observation_count_at_completion;
        let mut projection = CognitionChainEvidenceProjection {
            schema_version: 1,
            owner_scope: "current_authenticated_person",
            workspace_scope: "current_personal_workspace",
            request_alias,
            target,
            capture_state,
            armed_at_unix_ms: capture.armed_at_unix_ms,
            active_until_unix_ms: capture.active_until_unix_ms,
            completed_at_unix_ms: capture.completed_at_unix_ms,
            formal_memory: capture.formal_memory.clone(),
            cognition_context: capture.cognition_context.clone(),
            formal_commit: capture.formal_commit.clone(),
            recovery_cache: capture.recovery_cache.clone(),
            evidence_gaps: evidence_gaps(capture),
            observation_incomplete: false,
            dropped_observation_count: 0,
        };
        drop(captures);
        let dropped = dropped_observation_count_at_completion
            .unwrap_or_else(|| self.dropped_observation_count.load(Ordering::Acquire))
            .saturating_sub(dropped_observation_count_at_arm);
        projection.dropped_observation_count = u32::try_from(dropped).unwrap_or(u32::MAX);
        projection.observation_incomplete = dropped > 0;
        Ok(projection)
    }

    pub(crate) fn record_formal_started(&self, scope: ObservationScope<'_>, trace_id: &str) {
        self.with_capture(
            scope,
            CognitionChainCaptureTarget::Conversation,
            |capture| {
                capture.formal_memory.attempted = true;
                capture.formal_memory.outcome = Some("in_progress");
                capture.formal_memory.conversation_trace_alias = Some(alias("trace", trace_id));
                capture.formal_memory.pages_attempted = Some(0);
                capture.formal_memory.pages_ingested = Some(0);
                capture.formal_memory.entries_observed = Some(0);
                capture.formal_memory.entries_inserted = Some(0);
                capture.formal_memory.duplicate_entries = Some(0);
                capture.formal_memory.error_code = None;
            },
        );
    }

    pub(crate) fn record_formal_watermark(&self, scope: ObservationScope<'_>, watermark: u64) {
        self.with_capture(
            scope,
            CognitionChainCaptureTarget::Conversation,
            |capture| {
                capture
                    .formal_memory
                    .pre_m01_watermark
                    .get_or_insert(watermark);
            },
        );
    }

    pub(crate) fn record_formal_page_attempt(
        &self,
        scope: ObservationScope<'_>,
        source_cursor: u64,
    ) {
        self.with_capture(
            scope,
            CognitionChainCaptureTarget::Conversation,
            |capture| {
                increment(&mut capture.formal_memory.pages_attempted, 1);
                capture.formal_memory.last_source_cursor = Some(source_cursor);
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_formal_page(
        &self,
        scope: ObservationScope<'_>,
        source_cursor: u64,
        next_source_cursor: u64,
        source_high_watermark: u64,
        entry_count: u32,
        first_journal_content_sha256: Option<&str>,
        last_journal_content_sha256: Option<&str>,
    ) {
        self.with_capture(
            scope,
            CognitionChainCaptureTarget::Conversation,
            |capture| {
                increment(&mut capture.formal_memory.entries_observed, entry_count);
                capture.formal_memory.last_source_cursor = Some(source_cursor);
                capture.formal_memory.last_next_source_cursor = Some(next_source_cursor);
                capture.formal_memory.source_high_watermark = Some(source_high_watermark);
                if capture.formal_memory.first_journal_content_sha256.is_none() {
                    capture.formal_memory.first_journal_content_sha256 =
                        first_journal_content_sha256.map(str::to_owned);
                }
                if let Some(hash) = last_journal_content_sha256 {
                    capture.formal_memory.last_journal_content_sha256 = Some(hash.to_owned());
                }
            },
        );
    }

    pub(crate) fn record_formal_page_ingested(
        &self,
        scope: ObservationScope<'_>,
        inserted_count: u32,
        duplicate_count: u32,
        post_m01_watermark: u64,
    ) {
        self.with_capture(
            scope,
            CognitionChainCaptureTarget::Conversation,
            |capture| {
                increment(&mut capture.formal_memory.pages_ingested, 1);
                increment(&mut capture.formal_memory.entries_inserted, inserted_count);
                increment(
                    &mut capture.formal_memory.duplicate_entries,
                    duplicate_count,
                );
                capture.formal_memory.post_m01_watermark = Some(post_m01_watermark);
            },
        );
    }

    pub(crate) fn record_formal_finished(
        &self,
        scope: ObservationScope<'_>,
        outcome: &'static str,
        error_code: Option<&'static str>,
        now_unix_ms: u64,
    ) {
        self.with_capture(
            scope,
            CognitionChainCaptureTarget::Conversation,
            |capture| {
                capture.formal_memory.outcome = Some(outcome);
                capture.formal_memory.error_code = error_code;
                maybe_complete(
                    capture,
                    now_unix_ms,
                    self.dropped_observation_count.load(Ordering::Acquire),
                );
            },
        );
    }

    pub(crate) fn record_context_started(
        &self,
        scope: ObservationScope<'_>,
        trace_id: &str,
        gateway_request_id: &str,
    ) {
        self.with_capture(
            scope,
            CognitionChainCaptureTarget::Conversation,
            |capture| {
                capture.cognition_context.attempted = true;
                capture.cognition_context.outcome = Some("in_progress");
                capture.cognition_context.conversation_trace_alias = Some(alias("trace", trace_id));
                capture.cognition_context.gateway_request_alias =
                    Some(alias("gateway_request", gateway_request_id));
                capture.cognition_context.error_code = None;
            },
        );
    }

    pub(crate) fn record_context_binding(
        &self,
        scope: ObservationScope<'_>,
        trusted_binding_match: bool,
    ) {
        self.with_capture(
            scope,
            CognitionChainCaptureTarget::Conversation,
            |capture| {
                capture.cognition_context.trusted_binding_match = Some(trusted_binding_match);
            },
        );
    }

    pub(crate) fn record_context_succeeded(
        &self,
        scope: ObservationScope<'_>,
        result_count: u32,
        truncated: bool,
        output_bytes: u32,
        now_unix_ms: u64,
    ) {
        self.with_capture(
            scope,
            CognitionChainCaptureTarget::Conversation,
            |capture| {
                capture.cognition_context.outcome = Some("succeeded");
                capture.cognition_context.result_count = Some(result_count);
                capture.cognition_context.truncated = Some(truncated);
                capture.cognition_context.output_bytes = Some(output_bytes);
                capture.cognition_context.error_code = None;
                maybe_complete(
                    capture,
                    now_unix_ms,
                    self.dropped_observation_count.load(Ordering::Acquire),
                );
            },
        );
    }

    pub(crate) fn record_context_failed(
        &self,
        scope: ObservationScope<'_>,
        error_code: &'static str,
        now_unix_ms: u64,
    ) {
        self.with_capture(
            scope,
            CognitionChainCaptureTarget::Conversation,
            |capture| {
                capture.cognition_context.outcome = Some("failed");
                capture.cognition_context.error_code = Some(error_code);
                maybe_complete(
                    capture,
                    now_unix_ms,
                    self.dropped_observation_count.load(Ordering::Acquire),
                );
            },
        );
    }

    pub(crate) fn record_gateway_correlation(
        &self,
        scope: ObservationScope<'_>,
        target: CognitionChainCaptureTarget,
        gateway_request_id: &str,
    ) {
        self.with_capture(scope, target, |capture| {
            let gateway_alias = alias("gateway_request", gateway_request_id);
            if !capture.gateway_request_aliases.contains(&gateway_alias)
                && capture.gateway_request_aliases.len() < MAX_CORRELATED_GATEWAY_REQUESTS
            {
                capture.gateway_request_aliases.push(gateway_alias);
            }
        });
    }

    pub(crate) fn record_formal_run_bound(
        &self,
        owner_person_id: &str,
        personal_workspace_id: &str,
        correlation_id: &str,
        run_id: &str,
        observed_at_unix_ms: u64,
    ) {
        self.with_correlated_capture(
            owner_person_id,
            personal_workspace_id,
            correlation_id,
            CognitionChainCaptureTarget::FormalCommit,
            observed_at_unix_ms,
            |capture| {
                capture.formal_commit.formal_run_alias = Some(alias("formal_run", run_id));
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_formal_commit_started(
        &self,
        owner_person_id: &str,
        personal_workspace_id: &str,
        run_id: &str,
        step_id: &str,
        attempt: u32,
        source_manifest_sha256: Option<&str>,
        source_fingerprint_sha256: Option<&str>,
        proposal_count: u32,
        observed_at_unix_ms: u64,
    ) {
        self.with_formal_run_capture(
            owner_person_id,
            personal_workspace_id,
            run_id,
            observed_at_unix_ms,
            |capture| {
                capture.formal_commit.attempted = true;
                capture.formal_commit.outcome = Some("in_progress");
                capture.formal_commit.formal_step_alias = Some(alias("formal_step", step_id));
                capture.formal_commit.attempt = Some(attempt);
                capture.formal_commit.source_manifest_sha256 =
                    source_manifest_sha256.and_then(safe_sha256);
                capture.formal_commit.source_fingerprint_sha256 =
                    source_fingerprint_sha256.and_then(safe_sha256);
                capture.formal_commit.proposal_count = Some(proposal_count);
                capture.formal_commit.error_code = None;
            },
        );
    }

    pub(crate) fn record_formal_commit_applied(
        &self,
        observation: FormalCommitAppliedObservation<'_>,
    ) {
        let FormalCommitAppliedObservation {
            owner_person_id,
            personal_workspace_id,
            run_id,
            commit_noop,
            commit_receipt_sha256,
            committed_row_count,
            observed_at_unix_ms,
        } = observation;
        self.with_formal_run_capture(
            owner_person_id,
            personal_workspace_id,
            run_id,
            observed_at_unix_ms,
            |capture| {
                capture.formal_commit.commit_noop = Some(commit_noop);
                capture.formal_commit.commit_receipt_sha256 =
                    commit_receipt_sha256.and_then(safe_sha256);
                capture.formal_commit.committed_row_count = Some(committed_row_count);
            },
        );
    }

    pub(crate) fn record_formal_commit_finished(
        &self,
        observation: FormalCommitFinishedObservation<'_>,
    ) {
        let FormalCommitFinishedObservation {
            owner_person_id,
            personal_workspace_id,
            run_id,
            barrier_applied,
            outcome,
            error_code,
            observed_at_unix_ms,
        } = observation;
        let dropped = self.dropped_observation_count.load(Ordering::Acquire);
        self.with_formal_run_capture(
            owner_person_id,
            personal_workspace_id,
            run_id,
            observed_at_unix_ms,
            |capture| {
                capture.formal_commit.attempted = true;
                capture.formal_commit.commit_applied_barrier = Some(barrier_applied);
                capture.formal_commit.outcome = Some(outcome);
                capture.formal_commit.error_code = error_code;
                maybe_complete(capture, observed_at_unix_ms, dropped);
            },
        );
    }

    pub(crate) fn record_formal_terminated_before_commit(
        &self,
        owner_person_id: &str,
        personal_workspace_id: &str,
        run_id: &str,
        observed_at_unix_ms: u64,
    ) {
        let dropped = self.dropped_observation_count.load(Ordering::Acquire);
        self.with_formal_run_capture(
            owner_person_id,
            personal_workspace_id,
            run_id,
            observed_at_unix_ms,
            |capture| {
                if !capture.formal_commit.attempted {
                    capture.formal_commit.outcome = Some("not_reached");
                    capture.formal_commit.error_code =
                        Some("xingshi.formal.terminated_before_commit");
                    maybe_complete(capture, observed_at_unix_ms, dropped);
                }
            },
        );
    }

    pub(crate) fn record_recovery_started(
        &self,
        owner_person_id: &str,
        personal_workspace_id: &str,
        correlation_id: &str,
        observed_at_unix_ms: u64,
    ) {
        self.with_correlated_capture(
            owner_person_id,
            personal_workspace_id,
            correlation_id,
            CognitionChainCaptureTarget::RecoveryCache,
            observed_at_unix_ms,
            |capture| {
                capture.recovery_cache.attempted = true;
                capture.recovery_cache.outcome = Some("in_progress");
                capture.recovery_cache.drain_pages = Some(0);
                capture.recovery_cache.drained_entries = Some(0);
                capture.recovery_cache.replay_confirmed_entries = Some(0);
                capture.recovery_cache.error_code = None;
            },
        );
    }

    pub(crate) fn record_recovery_status(
        &self,
        owner_person_id: &str,
        personal_workspace_id: &str,
        correlation_id: &str,
        state: &'static str,
        activation_id: Option<&str>,
        observed_at_unix_ms: u64,
    ) {
        self.with_correlated_capture(
            owner_person_id,
            personal_workspace_id,
            correlation_id,
            CognitionChainCaptureTarget::RecoveryCache,
            observed_at_unix_ms,
            |capture| {
                capture.recovery_cache.initial_state.get_or_insert(state);
                capture.recovery_cache.activation_alias =
                    activation_id.map(|value| alias("recovery_activation", value));
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_recovery_drain_page(
        &self,
        owner_person_id: &str,
        personal_workspace_id: &str,
        correlation_id: &str,
        expected_watermark: u64,
        entry_count: u32,
        tail_stable: bool,
        observed_at_unix_ms: u64,
    ) {
        self.with_correlated_capture(
            owner_person_id,
            personal_workspace_id,
            correlation_id,
            CognitionChainCaptureTarget::RecoveryCache,
            observed_at_unix_ms,
            |capture| {
                increment(&mut capture.recovery_cache.drain_pages, 1);
                increment(&mut capture.recovery_cache.drained_entries, entry_count);
                capture.recovery_cache.draining_observed = Some(true);
                capture.recovery_cache.expected_watermark = Some(expected_watermark);
                if tail_stable {
                    capture.recovery_cache.tail_stable = Some(true);
                }
            },
        );
    }

    pub(crate) fn record_recovery_replay_confirmed(
        &self,
        owner_person_id: &str,
        personal_workspace_id: &str,
        correlation_id: &str,
        entry_count: u32,
        observed_at_unix_ms: u64,
    ) {
        self.with_correlated_capture(
            owner_person_id,
            personal_workspace_id,
            correlation_id,
            CognitionChainCaptureTarget::RecoveryCache,
            observed_at_unix_ms,
            |capture| {
                increment(
                    &mut capture.recovery_cache.replay_confirmed_entries,
                    entry_count,
                );
            },
        );
    }

    pub(crate) fn record_recovery_owner_probe(
        &self,
        owner_person_id: &str,
        personal_workspace_id: &str,
        correlation_id: &str,
        owner_probe_receipt_sha256: &str,
        observed_at_unix_ms: u64,
    ) {
        self.with_correlated_capture(
            owner_person_id,
            personal_workspace_id,
            correlation_id,
            CognitionChainCaptureTarget::RecoveryCache,
            observed_at_unix_ms,
            |capture| {
                capture.recovery_cache.owner_probe_receipt_sha256 =
                    safe_sha256(owner_probe_receipt_sha256);
            },
        );
    }

    pub(crate) fn record_recovery_finished(&self, observation: RecoveryFinishedObservation<'_>) {
        let RecoveryFinishedObservation {
            owner_person_id,
            personal_workspace_id,
            correlation_id,
            confirmed_watermark,
            owner_receipt_sha256,
            outcome,
            error_code,
            observed_at_unix_ms,
        } = observation;
        let dropped = self.dropped_observation_count.load(Ordering::Acquire);
        self.with_correlated_capture(
            owner_person_id,
            personal_workspace_id,
            correlation_id,
            CognitionChainCaptureTarget::RecoveryCache,
            observed_at_unix_ms,
            |capture| {
                capture.recovery_cache.confirmed_watermark = confirmed_watermark;
                capture.recovery_cache.owner_receipt_sha256 =
                    owner_receipt_sha256.and_then(safe_sha256);
                capture.recovery_cache.closed_observed = (outcome == "recovered").then_some(true);
                capture.recovery_cache.outcome = Some(outcome);
                capture.recovery_cache.error_code = error_code;
                maybe_complete(capture, observed_at_unix_ms, dropped);
            },
        );
    }

    pub(crate) fn record_observation_gap(&self) {
        let _ = self.dropped_observation_count.fetch_update(
            Ordering::AcqRel,
            Ordering::Acquire,
            |value| Some(value.saturating_add(1)),
        );
    }

    fn with_capture(
        &self,
        scope: ObservationScope<'_>,
        target: CognitionChainCaptureTarget,
        update: impl FnOnce(&mut Capture),
    ) {
        let mut captures = match self.captures.try_lock() {
            Ok(captures) => captures,
            Err(TryLockError::WouldBlock) => {
                self.record_observation_gap();
                return;
            }
            Err(TryLockError::Poisoned(_)) => {
                self.record_observation_gap();
                return;
            }
        };
        prune_expired(&mut captures, scope.observed_at_unix_ms);
        if !captures.iter().any(|capture| {
            capture.completed_at_unix_ms.is_none()
                && scope.observed_at_unix_ms < capture.active_until_unix_ms
                && capture.target == target
        }) {
            return;
        }
        let owner_scope_alias = alias("owner_scope", scope.owner_person_id);
        let workspace_scope_alias = alias("workspace_scope", scope.personal_workspace_id);
        let request_alias = alias("request", scope.request_id);
        let Some(capture) = captures.iter_mut().find(|capture| {
            capture.completed_at_unix_ms.is_none()
                && scope.observed_at_unix_ms < capture.active_until_unix_ms
                && capture.owner_scope_alias == owner_scope_alias
                && capture.workspace_scope_alias == workspace_scope_alias
                && capture.request_alias == request_alias
                && capture.target == target
        }) else {
            return;
        };
        update(capture);
    }

    fn with_correlated_capture(
        &self,
        owner_person_id: &str,
        personal_workspace_id: &str,
        correlation_id: &str,
        target: CognitionChainCaptureTarget,
        observed_at_unix_ms: u64,
        update: impl FnOnce(&mut Capture),
    ) {
        self.with_matching_capture(
            owner_person_id,
            personal_workspace_id,
            target,
            observed_at_unix_ms,
            |capture| {
                capture.request_alias == alias("request", correlation_id)
                    || capture
                        .gateway_request_aliases
                        .contains(&alias("gateway_request", correlation_id))
            },
            update,
        );
    }

    fn with_formal_run_capture(
        &self,
        owner_person_id: &str,
        personal_workspace_id: &str,
        run_id: &str,
        observed_at_unix_ms: u64,
        update: impl FnOnce(&mut Capture),
    ) {
        self.with_matching_capture(
            owner_person_id,
            personal_workspace_id,
            CognitionChainCaptureTarget::FormalCommit,
            observed_at_unix_ms,
            |capture| {
                capture.formal_commit.formal_run_alias.as_ref()
                    == Some(&alias("formal_run", run_id))
            },
            update,
        );
    }

    fn with_matching_capture(
        &self,
        owner_person_id: &str,
        personal_workspace_id: &str,
        target: CognitionChainCaptureTarget,
        observed_at_unix_ms: u64,
        matches: impl Fn(&Capture) -> bool,
        update: impl FnOnce(&mut Capture),
    ) {
        let mut captures = match self.captures.try_lock() {
            Ok(captures) => captures,
            Err(TryLockError::WouldBlock) | Err(TryLockError::Poisoned(_)) => {
                self.record_observation_gap();
                return;
            }
        };
        prune_expired(&mut captures, observed_at_unix_ms);
        if !captures.iter().any(|capture| {
            capture.completed_at_unix_ms.is_none()
                && observed_at_unix_ms < capture.active_until_unix_ms
                && capture.target == target
        }) {
            return;
        }
        let owner_scope_alias = alias("owner_scope", owner_person_id);
        let workspace_scope_alias = alias("workspace_scope", personal_workspace_id);
        let Some(capture) = captures.iter_mut().find(|capture| {
            capture.completed_at_unix_ms.is_none()
                && observed_at_unix_ms < capture.active_until_unix_ms
                && capture.target == target
                && capture.owner_scope_alias == owner_scope_alias
                && capture.workspace_scope_alias == workspace_scope_alias
                && matches(capture)
        }) else {
            return;
        };
        update(capture);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ObservationScope<'a> {
    pub owner_person_id: &'a str,
    pub personal_workspace_id: &'a str,
    pub request_id: &'a str,
    pub observed_at_unix_ms: u64,
}

fn maybe_complete(capture: &mut Capture, now_unix_ms: u64, dropped_observation_count: u64) {
    let formal_terminal = matches!(
        capture.formal_memory.outcome,
        Some("caught_up" | "catch_up_pending" | "reading_increment_fenced" | "failed")
    );
    let context_terminal = matches!(
        capture.cognition_context.outcome,
        Some("succeeded" | "failed")
    );
    let target_terminal = match capture.target {
        CognitionChainCaptureTarget::Conversation => formal_terminal && context_terminal,
        CognitionChainCaptureTarget::FormalCommit => matches!(
            capture.formal_commit.outcome,
            Some("committed" | "noop" | "failed" | "not_reached")
        ),
        CognitionChainCaptureTarget::RecoveryCache => {
            matches!(capture.recovery_cache.outcome, Some("recovered" | "failed"))
        }
    };
    if target_terminal && capture.completed_at_unix_ms.is_none() {
        capture.completed_at_unix_ms = Some(now_unix_ms);
        capture.dropped_observation_count_at_completion = Some(dropped_observation_count);
        capture.retain_until_unix_ms = now_unix_ms.saturating_add(COMPLETED_CAPTURE_RETENTION_MS);
    }
}

fn increment(value: &mut Option<u32>, amount: u32) {
    *value = Some(value.unwrap_or(0).saturating_add(amount));
}

fn prune_expired(captures: &mut VecDeque<Capture>, now_unix_ms: u64) {
    captures.retain(|capture| now_unix_ms <= capture.retain_until_unix_ms);
}

fn valid_scope_component(value: &str, max_len: usize) -> bool {
    !value.is_empty() && value.len() <= max_len && !value.chars().any(char::is_control)
}

fn map_diagnostic_lock_error<T>(error: TryLockError<T>) -> &'static str {
    match error {
        TryLockError::WouldBlock => "beichen.cognition_chain_diagnostics_busy",
        TryLockError::Poisoned(_) => "beichen.cognition_chain_diagnostics_unavailable",
    }
}

fn evidence_gaps(capture: &Capture) -> Vec<&'static str> {
    let mut gaps = Vec::new();
    match capture.target {
        CognitionChainCaptureTarget::Conversation => {
            if capture.cognition_context.run_alias.is_none() {
                gaps.push("cognition_run_alias_not_exposed_at_host_boundary");
            }
            if capture.cognition_context.context_receipt_sha256.is_none() {
                gaps.push("cognition_context_receipt_not_exposed");
            }
            if capture.formal_memory.source_receipt_sha256.is_none() {
                gaps.push("formal_source_receipt_not_exposed");
            }
            if capture.formal_memory.source_fingerprint_sha256.is_none() {
                gaps.push("formal_source_fingerprint_not_exposed");
            }
        }
        CognitionChainCaptureTarget::FormalCommit => {
            if capture.formal_commit.cognition_epoch.is_none() {
                gaps.push("cognition_epoch_not_exposed");
            }
            if capture.formal_commit.attempted
                && capture.formal_commit.source_fingerprint_sha256.is_none()
            {
                gaps.push("formal_source_fingerprint_not_exposed");
            }
            if capture.formal_commit.commit_noop == Some(false)
                && capture.formal_commit.commit_receipt_sha256.is_none()
            {
                gaps.push("formal_commit_receipt_not_observed");
            }
        }
        CognitionChainCaptureTarget::RecoveryCache => {
            gaps.push("repair_worker_live_status_not_exposed");
            if capture.recovery_cache.close_receipt_sha256.is_none() {
                gaps.push("recovery_cache_close_receipt_not_exposed");
            }
        }
    }
    gaps
}

fn safe_sha256(value: &str) -> Option<String> {
    (value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    .then(|| value.to_owned())
}

fn alias(kind: &str, value: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"yichen.cognition_chain_diagnostics.v1\0");
    digest.update(kind.as_bytes());
    digest.update(b"\0");
    digest.update(value.as_bytes());
    hex::encode(digest.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope<'a>(request_id: &'a str, now: u64) -> ObservationScope<'a> {
        ObservationScope {
            owner_person_id: "person-1",
            personal_workspace_id: "personal-1",
            request_id,
            observed_at_unix_ms: now,
        }
    }

    #[test]
    fn capture_is_explicit_single_active_and_scope_bound() {
        let diagnostics = CognitionChainDiagnostics::default();
        let arm = diagnostics
            .arm("person-1", "personal-1", "request-1", 1_000)
            .expect("arm");
        assert_eq!(arm.request_alias.len(), 64);
        assert_eq!(
            diagnostics.arm("person-1", "personal-1", "request-2", 1_001),
            Err("beichen.cognition_chain_diagnostics_busy")
        );
        assert_eq!(
            diagnostics.read("person-2", "personal-1", "request-1", 1_002),
            Err("beichen.cognition_chain_diagnostics_not_found")
        );
    }

    #[test]
    fn capture_projects_only_safe_authoritative_formal_and_context_fields() {
        let diagnostics = CognitionChainDiagnostics::default();
        diagnostics
            .arm("person-1", "personal-1", "request-1", 1_000)
            .expect("arm");
        diagnostics.record_formal_started(scope("request-1", 1_001), "trace-secret");
        diagnostics.record_formal_watermark(scope("request-1", 1_002), 7);
        diagnostics.record_formal_page_attempt(scope("request-1", 1_003), 7);
        diagnostics.record_formal_page(
            scope("request-1", 1_003),
            7,
            9,
            9,
            2,
            Some(&"a".repeat(64)),
            Some(&"b".repeat(64)),
        );
        diagnostics.record_formal_page_ingested(scope("request-1", 1_004), 1, 1, 9);
        diagnostics.record_formal_finished(scope("request-1", 1_005), "caught_up", None, 1_005);
        diagnostics.record_context_started(
            scope("request-1", 1_006),
            "trace-secret",
            "gateway-secret",
        );
        diagnostics.record_context_binding(scope("request-1", 1_007), true);
        diagnostics.record_context_succeeded(scope("request-1", 1_008), 3, true, 512, 1_008);

        let projection = diagnostics
            .read("person-1", "personal-1", "request-1", 1_009)
            .expect("projection");
        assert_eq!(projection.capture_state, "completed");
        assert_eq!(projection.formal_memory.pre_m01_watermark, Some(7));
        assert_eq!(projection.formal_memory.post_m01_watermark, Some(9));
        assert_eq!(projection.formal_memory.entries_inserted, Some(1));
        assert_eq!(projection.formal_memory.duplicate_entries, Some(1));
        assert_eq!(projection.cognition_context.result_count, Some(3));
        assert_eq!(projection.cognition_context.truncated, Some(true));
        assert!(!projection.observation_incomplete);
        assert_eq!(projection.dropped_observation_count, 0);
        let serialized = serde_json::to_string(&projection).expect("serialize");
        assert!(!serialized.contains("person-1"));
        assert!(!serialized.contains("personal-1"));
        assert!(!serialized.contains("request-1"));
        assert!(!serialized.contains("trace-secret"));
        assert!(!serialized.contains("gateway-secret"));
    }

    #[test]
    fn inactive_or_expired_capture_silently_ignores_observer_hooks() {
        let diagnostics = CognitionChainDiagnostics::default();
        diagnostics.record_context_started(scope("missing", 10), "trace", "gateway");
        diagnostics
            .arm("person-1", "personal-1", "request-1", 1_000)
            .expect("arm");
        diagnostics.record_context_started(
            scope("request-1", 1_000 + ACTIVE_CAPTURE_TTL_MS),
            "trace",
            "gateway",
        );
        let projection = diagnostics
            .read(
                "person-1",
                "personal-1",
                "request-1",
                1_000 + ACTIVE_CAPTURE_TTL_MS,
            )
            .expect("retained expired projection");
        assert_eq!(projection.capture_state, "expired");
        assert!(!projection.cognition_context.attempted);
    }

    #[test]
    fn contended_observer_never_blocks_and_marks_the_projection_incomplete() {
        let diagnostics = CognitionChainDiagnostics::default();
        diagnostics
            .arm("person-1", "personal-1", "request-1", 1_000)
            .expect("arm");
        let captures = diagnostics.captures.lock().expect("hold recorder lock");
        diagnostics.record_context_started(scope("request-1", 1_001), "trace", "gateway");
        drop(captures);

        let projection = diagnostics
            .read("person-1", "personal-1", "request-1", 1_002)
            .expect("projection");
        assert!(projection.observation_incomplete);
        assert_eq!(projection.dropped_observation_count, 1);
        assert!(!projection.cognition_context.attempted);
    }

    #[test]
    fn formal_commit_capture_binds_parent_gateway_and_run_without_raw_identifiers() {
        let diagnostics = CognitionChainDiagnostics::default();
        diagnostics
            .arm_for_target(
                "person-1",
                "personal-1",
                "parent-request",
                CognitionChainCaptureTarget::FormalCommit,
                1_000,
            )
            .expect("arm formal capture");
        diagnostics.record_gateway_correlation(
            scope("parent-request", 1_001),
            CognitionChainCaptureTarget::FormalCommit,
            "generated-gateway-request",
        );
        diagnostics.record_formal_run_bound(
            "person-1",
            "personal-1",
            "generated-gateway-request",
            "formal-run-secret",
            1_002,
        );
        diagnostics.record_formal_commit_started(
            "person-1",
            "personal-1",
            "formal-run-secret",
            "04-contribution-commit",
            2,
            Some(&"a".repeat(64)),
            Some(&"b".repeat(64)),
            3,
            1_003,
        );
        diagnostics.record_formal_commit_applied(FormalCommitAppliedObservation {
            owner_person_id: "person-1",
            personal_workspace_id: "personal-1",
            run_id: "formal-run-secret",
            commit_noop: false,
            commit_receipt_sha256: Some(&"c".repeat(64)),
            committed_row_count: 3,
            observed_at_unix_ms: 1_004,
        });
        diagnostics.record_formal_commit_finished(FormalCommitFinishedObservation {
            owner_person_id: "person-1",
            personal_workspace_id: "personal-1",
            run_id: "formal-run-secret",
            barrier_applied: true,
            outcome: "committed",
            error_code: None,
            observed_at_unix_ms: 1_005,
        });

        let projection = diagnostics
            .read_for_target(
                "person-1",
                "personal-1",
                "parent-request",
                CognitionChainCaptureTarget::FormalCommit,
                1_006,
            )
            .expect("formal projection");
        assert_eq!(projection.capture_state, "completed");
        assert_eq!(projection.formal_commit.outcome, Some("committed"));
        assert_eq!(projection.formal_commit.attempt, Some(2));
        assert_eq!(projection.formal_commit.committed_row_count, Some(3));
        assert_eq!(projection.formal_commit.cognition_epoch, None);
        assert!(
            projection
                .evidence_gaps
                .contains(&"cognition_epoch_not_exposed")
        );
        let serialized = serde_json::to_string(&projection).expect("serialize");
        for raw in [
            "person-1",
            "personal-1",
            "parent-request",
            "generated-gateway-request",
            "formal-run-secret",
            "04-contribution-commit",
        ] {
            assert!(!serialized.contains(raw));
        }
        assert_eq!(
            diagnostics.read("person-1", "personal-1", "parent-request", 1_006,),
            Err("beichen.cognition_chain_diagnostics_not_found")
        );
        diagnostics
            .arm_for_target(
                "person-1",
                "personal-1",
                "parent-request",
                CognitionChainCaptureTarget::RecoveryCache,
                1_007,
            )
            .expect("a completed target does not block another explicit target");
    }

    #[test]
    fn precommit_terminal_capture_is_exact_run_bound_and_releases_only_its_slot() {
        let diagnostics = CognitionChainDiagnostics::default();
        let target = CognitionChainCaptureTarget::FormalCommit;
        diagnostics
            .arm_for_target("person-1", "personal-1", "request-1", target, 1_000)
            .expect("expected a value in test precommit terminal capture is exact run bound and releases only its slot");
        diagnostics.record_formal_run_bound("person-1", "personal-1", "request-1", "run-1", 1_001);
        for (owner, workspace, run) in [
            ("person-2", "personal-1", "run-1"),
            ("person-1", "personal-2", "run-1"),
            ("person-1", "personal-1", "run-2"),
        ] {
            diagnostics.record_formal_terminated_before_commit(owner, workspace, run, 1_002);
        }
        let before = diagnostics
            .read_for_target("person-1", "personal-1", "request-1", target, 1_003)
            .expect("expected a value in test precommit terminal capture is exact run bound and releases only its slot");
        assert_eq!(before.capture_state, "active");
        diagnostics.record_formal_terminated_before_commit(
            "person-1",
            "personal-1",
            "run-1",
            1_004,
        );
        let after = diagnostics
            .read_for_target("person-1", "personal-1", "request-1", target, 1_005)
            .expect("expected a value in test precommit terminal capture is exact run bound and releases only its slot");
        assert_eq!(after.capture_state, "completed");
        assert_eq!(after.formal_commit.outcome, Some("not_reached"));
        assert!(!after.formal_commit.attempted);
        assert_eq!(after.formal_commit.committed_row_count, None);
        assert_eq!(after.formal_commit.commit_applied_barrier, None);
        assert_eq!(after.formal_commit.commit_receipt_sha256, None);
        diagnostics
            .arm_for_target("person-1", "personal-1", "request-2", target, 1_006)
            .expect("a terminal precommit failure releases the diagnostic slot");
        diagnostics.record_formal_run_bound("person-1", "personal-1", "request-2", "run-2", 1_007);
        diagnostics.record_formal_commit_started(
            "person-1",
            "personal-1",
            "run-2",
            "commit",
            1,
            None,
            None,
            1,
            1_008,
        );
        diagnostics.record_formal_terminated_before_commit(
            "person-1",
            "personal-1",
            "run-2",
            1_009,
        );
        let started = diagnostics
            .read_for_target("person-1", "personal-1", "request-2", target, 1_010)
            .expect("expected a value in test precommit terminal capture is exact run bound and releases only its slot");
        assert_eq!(started.capture_state, "active");
        assert_eq!(started.formal_commit.outcome, Some("in_progress"));
    }

    #[test]
    fn recovery_capture_projects_typed_counts_and_preserves_repair_worker_gap() {
        let diagnostics = CognitionChainDiagnostics::default();
        diagnostics
            .arm_for_target(
                "person-1",
                "personal-1",
                "recovery-parent",
                CognitionChainCaptureTarget::RecoveryCache,
                1_000,
            )
            .expect("arm recovery capture");
        diagnostics.record_gateway_correlation(
            scope("recovery-parent", 1_001),
            CognitionChainCaptureTarget::RecoveryCache,
            "recovery-gateway",
        );
        diagnostics.record_recovery_started("person-1", "personal-1", "recovery-gateway", 1_002);
        diagnostics.record_recovery_status(
            "person-1",
            "personal-1",
            "recovery-gateway",
            "active",
            Some("activation-secret"),
            1_003,
        );
        diagnostics.record_recovery_drain_page(
            "person-1",
            "personal-1",
            "recovery-gateway",
            9,
            2,
            false,
            1_004,
        );
        diagnostics.record_recovery_replay_confirmed(
            "person-1",
            "personal-1",
            "recovery-gateway",
            2,
            1_005,
        );
        diagnostics.record_recovery_owner_probe(
            "person-1",
            "personal-1",
            "recovery-gateway",
            &"d".repeat(64),
            1_006,
        );
        diagnostics.record_recovery_finished(RecoveryFinishedObservation {
            owner_person_id: "person-1",
            personal_workspace_id: "personal-1",
            correlation_id: "recovery-gateway",
            confirmed_watermark: Some(9),
            owner_receipt_sha256: Some(&"e".repeat(64)),
            outcome: "recovered",
            error_code: None,
            observed_at_unix_ms: 1_007,
        });

        let projection = diagnostics
            .read_for_target(
                "person-1",
                "personal-1",
                "recovery-parent",
                CognitionChainCaptureTarget::RecoveryCache,
                1_008,
            )
            .expect("recovery projection");
        assert_eq!(projection.capture_state, "completed");
        assert_eq!(projection.recovery_cache.drain_pages, Some(1));
        assert_eq!(projection.recovery_cache.drained_entries, Some(2));
        assert_eq!(projection.recovery_cache.replay_confirmed_entries, Some(2));
        assert_eq!(projection.recovery_cache.confirmed_watermark, Some(9));
        assert!(
            projection
                .evidence_gaps
                .contains(&"repair_worker_live_status_not_exposed")
        );
        let serialized = serde_json::to_string(&projection).expect("serialize");
        assert!(!serialized.contains("activation-secret"));
        assert!(!serialized.contains("recovery-gateway"));
    }

    #[test]
    fn targeted_observer_contention_is_nonblocking_and_visible() {
        let diagnostics = CognitionChainDiagnostics::default();
        diagnostics
            .arm_for_target(
                "person-1",
                "personal-1",
                "request-1",
                CognitionChainCaptureTarget::FormalCommit,
                1_000,
            )
            .expect("arm");
        let captures = diagnostics.captures.lock().expect("hold recorder lock");
        diagnostics.record_gateway_correlation(
            scope("request-1", 1_001),
            CognitionChainCaptureTarget::FormalCommit,
            "gateway",
        );
        drop(captures);

        let projection = diagnostics
            .read_for_target(
                "person-1",
                "personal-1",
                "request-1",
                CognitionChainCaptureTarget::FormalCommit,
                1_002,
            )
            .expect("projection");
        assert!(projection.observation_incomplete);
        assert_eq!(projection.dropped_observation_count, 1);
        assert!(!projection.formal_commit.attempted);
    }
}
