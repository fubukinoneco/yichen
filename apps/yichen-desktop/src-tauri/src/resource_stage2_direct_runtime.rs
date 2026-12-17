use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use serde_json::Value;
use yichen_contracts::{
    ErrorEnvelope, LLM_WORKBENCH_RUN_GET_OPERATION, LLM_WORKBENCH_RUN_SCHEMA_VERSION,
    LlmToolboxRoute, LlmWorkbenchRunReference, LlmWorkbenchRunSnapshot, LlmWorkbenchRunState,
    LlmWorkbenchRunSubmitRequest, LlmWorkbenchToolPackageRef,
    RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS, RESOURCE_STAGE2_TOOL_PACKAGE_DIGEST,
    RESOURCE_STAGE2_TOOL_PACKAGE_ID, RESOURCE_STAGE2_TOOL_PACKAGE_VERSION,
    ResourceStage2SessionState, ResourceStage2Stage1SourceRef, ResourceStage2ToolTrustedContext,
    Retryability,
};
use yichen_resource::stage2::{
    PostgresStage2ExecutionStore, Stage2DomainError, Stage2DomainErrorKind,
    Stage2ExecutionContextPort, Stage2ExecutionService, Stage2InternalNodeResult,
    Stage2InternalOperationContext, Stage2InternalOperationRegistry, Stage2PolicyEvaluator,
    Stage2TickOutcome, Stage2TickTrigger, Stage2WorkbenchPort, Stage2WorkbenchRunSnapshot,
    Stage2WorkbenchRunState, Stage2WorkbenchSubmission,
};
use yichen_resource::stage2_storage::{
    Stage2ExecutionAuthority, Stage2PackageControl, Stage2PackageRunRecord, Stage2StorageError,
    Stage2StorageErrorKind,
};
use yichen_resource::workbench_cancel_outbox::{
    WorkbenchCancelEnqueueRequest, WorkbenchCancelTargetKind,
};
use yichen_resource::{
    PostgresResourceIdentityStore, ResourceIdentityError, ResourceIdentityErrorKind,
    read_stage1_direct_published_roster,
};

use crate::ipc;
use crate::llm_workbench::{
    DesktopLlmWorkbenchRuntimeBridge, LlmWorkbenchBackgroundHostRequestHandler,
    LlmWorkbenchBackgroundHostRoute,
};
use crate::resource_manager::{LOCAL_INDEX_STAGE2_ENABLED, STAGE2_EXECUTION_DISABLED};
use crate::resource_stage2_tool_gateway::ResourceStage2HostToolDispatcher;

const RUNTIME_CLOCK_UNAVAILABLE: &str = "resource.stage2.runtime_clock_unavailable";
const RUNTIME_GATE_UNAVAILABLE: &str = "resource.stage2.runtime_gate_unavailable";
const RUNTIME_STORAGE_UNAVAILABLE: &str = "resource.stage2.runtime_storage_unavailable";
const RUNTIME_STORAGE_INTEGRITY: &str = "resource.stage2.runtime_storage_integrity";
const RUNTIME_STATE_INVALID: &str = "resource.stage2.runtime_state_invalid";
const RUNTIME_SHUTDOWN: &str = "resource.stage2.runtime_shutdown";
const RUNTIME_SESSION_BUSY: &str = "resource.stage2.runtime_busy";
const RUNTIME_WORKBENCH_UNAVAILABLE: &str = "resource.stage2.runtime_workbench_unavailable";
const RUNTIME_WORKBENCH_RUN_LOST: &str = "resource.stage2.runtime_workbench_run_lost";
const STAGE2_WORKBENCH_TOOL_BUDGET: u64 = 64;
const STAGE2_PUMP_POLL_MS: u64 = 1_000;
const STAGE2_PUMP_MAX_BACKOFF_MS: u64 = 30_000;
const STAGE2_OWNER_MAX_ACTIVE_SESSIONS: usize = 16;
const STAGE2_EXECUTION_LEASE_MS: u64 = 120_000;
const STAGE2_EXECUTION_HEARTBEAT_MS: u64 = 30_000;

#[allow(dead_code)]
fn stage2_runtime_debug(event: &str, detail: impl std::fmt::Debug) {
    if std::env::var_os("YICHEN_RESOURCE_INDEX_DEBUG").is_some() {
        eprintln!("[resource-stage2-runtime] {event}: {detail:?}");
    }
}

fn stage2_runtime_lock<'a, T>(
    shutdown: &AtomicBool,
    gate_name: &'static str,
    gate: &'a Mutex<T>,
) -> Result<MutexGuard<'a, T>, &'static str> {
    gate.lock().map_err(|_| {
        shutdown.store(true, Ordering::Release);
        stage2_runtime_debug("runtime gate poisoned", gate_name);
        RUNTIME_GATE_UNAVAILABLE
    })
}

/// Runs synchronous PostgreSQL work outside the Tokio worker that owns a
/// Stage 2 scheduler pump. The synchronous `postgres` client enters its own
/// runtime, so calling it directly from the pump panics and can abort the
/// desktop process during cleanup.
async fn run_stage2_blocking<T>(
    operation: impl FnOnce() -> Result<T, &'static str> + Send + 'static,
) -> Result<T, &'static str>
where
    T: Send + 'static,
{
    match tauri::async_runtime::spawn_blocking(operation).await {
        Ok(result) => result,
        Err(_) => Err(RUNTIME_STORAGE_UNAVAILABLE),
    }
}

/// Starts cleanup that may touch synchronous infrastructure without making a
/// Tokio task (or a `Drop` during unwinding) enter that infrastructure itself.
/// The cleanup is best-effort because an execution lease is the durable
/// fallback when the process is already shutting down.
fn spawn_stage2_detached_cleanup(
    thread_name: &'static str,
    operation: impl FnOnce() + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name(thread_name.to_owned())
        .spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation));
        })
}

fn take_stage2_execution_claim(
    claims: &Mutex<BTreeMap<String, Stage2ExecutionAuthority>>,
    pump_key: &str,
) -> Option<Stage2ExecutionAuthority> {
    claims.lock().ok()?.remove(pump_key)
}

pub(crate) type ResourceStage2RuntimeOutcome =
    yichen_contracts::ResourceManagerStage2RuntimeOutcome;

#[derive(Clone, PartialEq, Eq)]
struct Stage2WorkbenchAuthority {
    owner_id: String,
    session_id: String,
    sidecar_process_id: u32,
    route: LlmWorkbenchBackgroundHostRoute,
}

struct Stage2ExecutionHeartbeat {
    stop: Arc<(Mutex<bool>, Condvar)>,
    authority_lost: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Stage2ExecutionHeartbeat {
    fn finish(mut self) -> bool {
        let (stop, changed) = self.stop.as_ref();
        if let Ok(mut stopped) = stop.lock() {
            *stopped = true;
            changed.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        self.authority_lost.load(Ordering::Acquire)
    }
}

impl Drop for Stage2ExecutionHeartbeat {
    fn drop(&mut self) {
        let (stop, changed) = self.stop.as_ref();
        if let Ok(mut stopped) = stop.lock() {
            *stopped = true;
            changed.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

enum Stage2TaskControl<'a> {
    Pause,
    Resume,
    Retry { node_id: &'a str },
}

pub(crate) struct ResourceStage2DirectRuntime {
    store: Arc<PostgresResourceIdentityStore>,
    workbench: DesktopLlmWorkbenchRuntimeBridge,
    authorities: Arc<Mutex<BTreeMap<String, Stage2WorkbenchAuthority>>>,
    shutdown: Arc<AtomicBool>,
    active_operations: Arc<(Mutex<u64>, Condvar)>,
    execution_gates: Mutex<BTreeSet<String>>,
    background_pumps: Mutex<BTreeSet<String>>,
    owner_refill_pumps: Mutex<BTreeSet<String>>,
    execution_claims: Mutex<BTreeMap<String, Stage2ExecutionAuthority>>,
    execution_worker_id: String,
    execution_claim_sequence: AtomicU64,
}

struct Stage2ExecutionGateGuard<'a> {
    shutdown: &'a AtomicBool,
    gates: &'a Mutex<BTreeSet<String>>,
    gate_key: String,
}

impl Drop for Stage2ExecutionGateGuard<'_> {
    fn drop(&mut self) {
        match self.gates.lock() {
            Ok(mut gates) => {
                gates.remove(&self.gate_key);
            }
            Err(poisoned) => {
                self.shutdown.store(true, Ordering::Release);
                stage2_runtime_debug("runtime gate poisoned", "execution_gates");
                poisoned.into_inner().remove(&self.gate_key);
            }
        }
    }
}

struct Stage2OwnerPumpGuard {
    runtime: Arc<ResourceStage2DirectRuntime>,
    owner_id: String,
}

impl Drop for Stage2OwnerPumpGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.runtime.shutdown.store(true, Ordering::Release);
            stage2_runtime_debug("owner refill worker panicked", &self.owner_id);
        }
        if let Ok(mut owners) = self.runtime.owner_refill_pumps.lock() {
            owners.remove(&self.owner_id);
        }
    }
}

struct Stage2SessionPumpGuard {
    runtime: Arc<ResourceStage2DirectRuntime>,
    pump_key: String,
}

impl Drop for Stage2SessionPumpGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.runtime.shutdown.store(true, Ordering::Release);
            stage2_runtime_debug("session pump worker panicked", &self.pump_key);
        }
        if let Ok(mut pumps) = self.runtime.background_pumps.lock() {
            pumps.remove(&self.pump_key);
        }
        let authority = take_stage2_execution_claim(&self.runtime.execution_claims, &self.pump_key);
        if let Some(authority) = authority {
            // Drop can run while the async task is unwinding. Never touch the
            // synchronous PostgreSQL client here: a second runtime-entry panic
            // during cleanup aborts the whole desktop process.
            self.runtime.release_execution_authority_detached(authority);
        }
    }
}

impl ResourceStage2DirectRuntime {
    pub(crate) fn new(
        store: Arc<PostgresResourceIdentityStore>,
        workbench: DesktopLlmWorkbenchRuntimeBridge,
        execution_worker_id: String,
    ) -> Self {
        Self {
            store,
            workbench,
            authorities: Arc::new(Mutex::new(BTreeMap::new())),
            shutdown: Arc::new(AtomicBool::new(false)),
            active_operations: Arc::new((Mutex::new(0), Condvar::new())),
            execution_gates: Mutex::new(BTreeSet::new()),
            background_pumps: Mutex::new(BTreeSet::new()),
            owner_refill_pumps: Mutex::new(BTreeSet::new()),
            execution_claims: Mutex::new(BTreeMap::new()),
            execution_worker_id,
            execution_claim_sequence: AtomicU64::new(1),
        }
    }

    pub(crate) fn is_healthy(&self) -> bool {
        stage2_runtime_accepts_work(&self.shutdown)
    }

    pub(crate) fn abandon_after_failure(&self) {
        self.shutdown.store(true, Ordering::Release);
        let execution_claims = self
            .execution_claims
            .lock()
            .ok()
            .map(|mut claims| std::mem::take(&mut *claims))
            .unwrap_or_default();
        for authority in execution_claims.into_values() {
            self.release_execution_authority_detached(authority);
        }
        let authorities = self
            .authorities
            .lock()
            .ok()
            .map(|mut authorities| std::mem::take(&mut *authorities))
            .unwrap_or_default();
        for authority in authorities.into_values() {
            if let Ok(trace) = ipc::fresh_trace() {
                let _ = self.workbench.unregister_background_host_route_for_actor(
                    &authority.owner_id,
                    &trace,
                    &authority.route,
                );
            }
        }
    }

    fn enter_execution_gate(
        &self,
        gate_key: String,
    ) -> Result<Option<Stage2ExecutionGateGuard<'_>>, &'static str> {
        let mut gates = stage2_runtime_lock(
            self.shutdown.as_ref(),
            "execution_gates",
            &self.execution_gates,
        )?;
        if !gates.insert(gate_key.clone()) {
            return Ok(None);
        }
        drop(gates);
        Ok(Some(Stage2ExecutionGateGuard {
            shutdown: self.shutdown.as_ref(),
            gates: &self.execution_gates,
            gate_key,
        }))
    }

    pub(crate) fn schedule_owner_refill(
        self: &Arc<Self>,
        owner_id: String,
    ) -> Result<(), &'static str> {
        if !stage2_runtime_accepts_work(&self.shutdown) {
            return Err(RUNTIME_SHUTDOWN);
        }
        if !stage2_runtime_lock(
            self.shutdown.as_ref(),
            "owner_refill_pumps",
            &self.owner_refill_pumps,
        )?
        .insert(owner_id.clone())
        {
            return Ok(());
        }
        let runtime = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            let _worker_guard = Stage2OwnerPumpGuard {
                runtime: Arc::clone(&runtime),
                owner_id: owner_id.clone(),
            };
            let mut consecutive_failures = 0_u32;
            while stage2_runtime_accepts_work(&runtime.shutdown) {
                let active_count = match stage2_runtime_lock(
                    runtime.shutdown.as_ref(),
                    "background_pumps",
                    &runtime.background_pumps,
                ) {
                    Ok(pumps) => stage2_owner_active_pump_count(&pumps, &owner_id),
                    Err(_) => break,
                };
                let available = stage2_owner_available_slots(active_count);
                let mut claimed_any = false;
                for _ in 0..available {
                    let claim_runtime = Arc::clone(&runtime);
                    let claim_owner = owner_id.clone();
                    let claimed = tauri::async_runtime::spawn_blocking(move || {
                        claim_runtime.claim_next_execution(&claim_owner)
                    })
                    .await;
                    match claimed {
                        Ok(Ok(Some(authority))) => {
                            claimed_any = true;
                            consecutive_failures = 0;
                            let schedule_runtime = Arc::clone(&runtime);
                            if run_stage2_blocking(move || {
                                schedule_runtime.schedule_claimed_until_terminal(authority)
                            })
                            .await
                            .is_err()
                            {
                                break;
                            }
                        }
                        Ok(Ok(None)) => break,
                        Ok(Err(_)) | Err(_) => {
                            consecutive_failures = consecutive_failures.saturating_add(1);
                            break;
                        }
                    }
                }
                if consecutive_failures != 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(stage2_pump_backoff_ms(
                        consecutive_failures,
                    )))
                    .await;
                    continue;
                }
                if !claimed_any {
                    tokio::time::sleep(std::time::Duration::from_millis(STAGE2_PUMP_POLL_MS)).await;
                }
            }
        });
        Ok(())
    }

    pub(crate) fn schedule_until_terminal(
        self: &Arc<Self>,
        owner_id: String,
        session_id: String,
    ) -> Result<(), &'static str> {
        let pump_key = format!("{owner_id}:{session_id}");
        if stage2_runtime_lock(
            self.shutdown.as_ref(),
            "background_pumps",
            &self.background_pumps,
        )?
        .contains(&pump_key)
        {
            return Ok(());
        }
        let parsed_session_id = session_id
            .parse::<u64>()
            .map_err(|_| RUNTIME_STATE_INVALID)?;
        let Some(authority) = self.claim_execution(&owner_id, parsed_session_id)? else {
            return Ok(());
        };
        self.schedule_claimed_until_terminal(authority)
    }

    /// This method can release an execution claim, so callers running inside
    /// a Tokio task must invoke it through `run_stage2_blocking`.
    fn schedule_claimed_until_terminal(
        self: &Arc<Self>,
        authority: Stage2ExecutionAuthority,
    ) -> Result<(), &'static str> {
        if !stage2_runtime_accepts_work(&self.shutdown) {
            let _ = self.release_execution_authority(&authority);
            return Err(RUNTIME_SHUTDOWN);
        }
        let owner_id = authority.owner_id.clone();
        let session_id = authority.session_id.to_string();
        let pump_key = format!("{owner_id}:{session_id}");
        let mut pumps = match stage2_runtime_lock(
            self.shutdown.as_ref(),
            "background_pumps",
            &self.background_pumps,
        ) {
            Ok(pumps) => pumps,
            Err(error) => {
                let _ = self.release_execution_authority(&authority);
                return Err(error);
            }
        };
        if pumps.contains(&pump_key) {
            let claims = match stage2_runtime_lock(
                self.shutdown.as_ref(),
                "execution_claims",
                &self.execution_claims,
            ) {
                Ok(claims) => claims,
                Err(error) => {
                    drop(pumps);
                    let _ = self.release_execution_authority(&authority);
                    return Err(error);
                }
            };
            let same_authority_is_running = claims.get(&pump_key).is_some_and(|running| {
                stage2_execution_authority_identity_matches(running, &authority)
            });
            drop(claims);
            if !same_authority_is_running {
                let _ = self.release_execution_authority(&authority);
            }
            return Ok(());
        }
        if stage2_owner_active_pump_count(&pumps, &owner_id) >= STAGE2_OWNER_MAX_ACTIVE_SESSIONS {
            let _ = self.release_execution_authority(&authority);
            return Ok(());
        }
        pumps.insert(pump_key.clone());
        drop(pumps);
        let mut claims = match stage2_runtime_lock(
            self.shutdown.as_ref(),
            "execution_claims",
            &self.execution_claims,
        ) {
            Ok(claims) => claims,
            Err(_) => {
                if let Ok(mut pumps) = stage2_runtime_lock(
                    self.shutdown.as_ref(),
                    "background_pumps",
                    &self.background_pumps,
                ) {
                    pumps.remove(&pump_key);
                }
                let _ = self.release_execution_authority(&authority);
                return Err(RUNTIME_GATE_UNAVAILABLE);
            }
        };
        claims.insert(pump_key.clone(), authority);
        drop(claims);
        let runtime = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            let _worker_guard = Stage2SessionPumpGuard {
                runtime: Arc::clone(&runtime),
                pump_key: pump_key.clone(),
            };
            let mut consecutive_failures = stage2_runtime_lock(
                runtime.shutdown.as_ref(),
                "execution_claims",
                &runtime.execution_claims,
            )
            .ok()
            .and_then(|claims| {
                claims
                    .get(&pump_key)
                    .map(|claim| claim.resume_attempt_count)
            })
            .and_then(|attempts| u32::try_from(attempts).ok())
            .unwrap_or(u32::MAX)
            .saturating_sub(1);
            let mut stopped_on_terminal = false;
            let mut release_delay_ms = 0_u64;
            loop {
                if !stage2_runtime_accepts_work(&runtime.shutdown) {
                    break;
                }
                let tick_runtime = Arc::clone(&runtime);
                let tick_owner = owner_id.clone();
                let tick_session = session_id.clone();
                let tick = tauri::async_runtime::spawn_blocking(move || {
                    tick_runtime.run_once(&tick_owner, &tick_session, Stage2TickTrigger::Scheduled)
                })
                .await;
                let (retry_delay_ms, tick_failed) = match tick {
                    Ok(Ok(_)) => (STAGE2_PUMP_POLL_MS, false),
                    Ok(Err(error)) if stage2_pump_error_is_retryable(error) => {
                        consecutive_failures = consecutive_failures.saturating_add(1);
                        release_delay_ms = stage2_pump_backoff_ms(consecutive_failures);
                        break;
                    }
                    Ok(Err(error)) => {
                        if !LOCAL_INDEX_STAGE2_ENABLED {
                            release_delay_ms = stage2_pump_backoff_ms(consecutive_failures);
                            stage2_runtime_debug("legacy cancellation remains pending", error);
                            break;
                        }
                        if !stage2_pump_error_requires_isolation(error) {
                            stage2_runtime_debug("pump stopped on permanent error", error);
                            break;
                        }
                        let isolate_runtime = Arc::clone(&runtime);
                        let isolate_owner = owner_id.clone();
                        let isolate_session = session_id.clone();
                        match tauri::async_runtime::spawn_blocking(move || {
                            isolate_runtime.isolate_permanent_session_failure(
                                &isolate_owner,
                                &isolate_session,
                                error,
                            )
                        })
                        .await
                        {
                            Ok(Ok(_)) => break,
                            Ok(Err(isolation_error))
                                if stage2_pump_error_is_retryable(isolation_error) =>
                            {
                                consecutive_failures = consecutive_failures.saturating_add(1);
                                release_delay_ms = stage2_pump_backoff_ms(consecutive_failures);
                                break;
                            }
                            Ok(Err(isolation_error)) => {
                                stage2_runtime_debug(
                                    "pump permanent-error isolation failed",
                                    isolation_error,
                                );
                                break;
                            }
                            Err(join_error) => {
                                stage2_runtime_debug(
                                    "pump permanent-error isolation task failed",
                                    join_error,
                                );
                                break;
                            }
                        }
                    }
                    Err(error) => {
                        stage2_runtime_debug("pump task join failed", error);
                        break;
                    }
                };
                let terminal_runtime = Arc::clone(&runtime);
                let terminal_owner = owner_id.clone();
                let terminal_session = session_id.clone();
                let terminal = run_stage2_blocking(move || {
                    terminal_runtime.session_is_terminal(&terminal_owner, &terminal_session)
                })
                .await;
                match terminal {
                    Ok(true) => {
                        stopped_on_terminal = true;
                        break;
                    }
                    Ok(false) if !tick_failed => consecutive_failures = 0,
                    Ok(false) => {}
                    Err(error) if stage2_pump_error_is_retryable(error) => {
                        consecutive_failures = consecutive_failures.saturating_add(1);
                        release_delay_ms = stage2_pump_backoff_ms(consecutive_failures);
                        break;
                    }
                    Err(error) => {
                        if stage2_pump_error_requires_isolation(error) {
                            let isolate_runtime = Arc::clone(&runtime);
                            let isolate_owner = owner_id.clone();
                            let isolate_session = session_id.clone();
                            let _ = tauri::async_runtime::spawn_blocking(move || {
                                isolate_runtime.isolate_permanent_session_failure(
                                    &isolate_owner,
                                    &isolate_session,
                                    error,
                                )
                            })
                            .await;
                        } else {
                            stage2_runtime_debug("pump status check failed permanently", error);
                        }
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(retry_delay_ms)).await;
            }
            if let Ok(mut pumps) = stage2_runtime_lock(
                runtime.shutdown.as_ref(),
                "background_pumps",
                &runtime.background_pumps,
            ) {
                pumps.remove(&pump_key);
            }
            if let Some(authority) =
                take_stage2_execution_claim(&runtime.execution_claims, &pump_key)
            {
                let release_runtime = Arc::clone(&runtime);
                if let Err(error) = run_stage2_blocking(move || {
                    release_runtime.release_execution_authority_after(&authority, release_delay_ms)
                })
                .await
                {
                    stage2_runtime_debug("pump execution-claim release failed", error);
                }
            }
            if stopped_on_terminal {
                let _ = release_stage2_session_authorities(
                    &runtime.workbench,
                    runtime.authorities.as_ref(),
                    runtime.shutdown.as_ref(),
                    &owner_id,
                    &session_id,
                );
            }
            if stopped_on_terminal {
                let terminal_runtime = Arc::clone(&runtime);
                let terminal_owner = owner_id;
                let terminal_session = session_id;
                let _ = run_stage2_blocking(move || {
                    if terminal_runtime.session_is_terminal(&terminal_owner, &terminal_session)? {
                        return Ok(());
                    }
                    terminal_runtime.schedule_until_terminal(terminal_owner, terminal_session)
                })
                .await;
            }
        });
        Ok(())
    }

    fn next_execution_token(&self) -> String {
        format!(
            "stage2-exec-{}",
            self.execution_claim_sequence
                .fetch_add(1, Ordering::Relaxed)
        )
    }

    fn claim_next_execution(
        &self,
        owner_id: &str,
    ) -> Result<Option<Stage2ExecutionAuthority>, &'static str> {
        let now_unix_ms = ipc::unix_time_ms()
            .map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?
            .max(1);
        let expires = now_unix_ms.saturating_add(STAGE2_EXECUTION_LEASE_MS);
        let token = self.next_execution_token();
        let claim = if LOCAL_INDEX_STAGE2_ENABLED {
            self.store.claim_next_stage2_execution(
                owner_id,
                &self.execution_worker_id,
                &token,
                now_unix_ms,
                expires,
            )
        } else {
            self.store.claim_next_cancelling_stage2_execution(
                owner_id,
                None,
                &self.execution_worker_id,
                &token,
                now_unix_ms,
                expires,
            )
        };
        claim.map_err(|error| map_stage2_storage_error(error.kind()))
    }

    fn session_is_cancelling(&self, owner_id: &str, session_id: u64) -> Result<bool, &'static str> {
        self.store
            .load_stage2_session(owner_id, session_id)
            .map(|session| session.is_some_and(|s| s.state == ResourceStage2SessionState::Cancelling))
            .map_err(|error| map_stage2_storage_error(error.kind()))
    }

    fn claim_execution(
        &self,
        owner_id: &str,
        session_id: u64,
    ) -> Result<Option<Stage2ExecutionAuthority>, &'static str> {
        let pump_key = format!("{owner_id}:{session_id}");
        if let Some(authority) = stage2_runtime_lock(
            self.shutdown.as_ref(),
            "execution_claims",
            &self.execution_claims,
        )?
        .get(&pump_key)
        .cloned()
        {
            return Ok(Some(authority));
        }
        let now_unix_ms = ipc::unix_time_ms()
            .map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?
            .max(1);
        let expires = now_unix_ms.saturating_add(STAGE2_EXECUTION_LEASE_MS);
        let token = self.next_execution_token();
        let claim = if LOCAL_INDEX_STAGE2_ENABLED {
            self.store.claim_stage2_execution(
                owner_id,
                session_id,
                &self.execution_worker_id,
                &token,
                now_unix_ms,
                expires,
            )
        } else {
            self.store.claim_next_cancelling_stage2_execution(
                owner_id,
                Some(session_id),
                &self.execution_worker_id,
                &token,
                now_unix_ms,
                expires,
            )
        };
        claim.map_err(|error| map_stage2_storage_error(error.kind()))
    }

    fn renew_execution_claim(
        &self,
        owner_id: &str,
        session_id: &str,
    ) -> Result<Stage2ExecutionAuthority, &'static str> {
        let pump_key = format!("{owner_id}:{session_id}");
        let authority = stage2_runtime_lock(
            self.shutdown.as_ref(),
            "execution_claims",
            &self.execution_claims,
        )?
        .get(&pump_key)
        .cloned()
        .ok_or(RUNTIME_SESSION_BUSY)?;
        let now_unix_ms = ipc::unix_time_ms()
            .map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?
            .max(1);
        let renewed = self
            .store
            .renew_stage2_execution(
                &authority,
                now_unix_ms,
                now_unix_ms.saturating_add(STAGE2_EXECUTION_LEASE_MS),
            )
            .map_err(|error| map_stage2_storage_error(error.kind()))?;
        let mut claims = match stage2_runtime_lock(
            self.shutdown.as_ref(),
            "execution_claims",
            &self.execution_claims,
        ) {
            Ok(claims) => claims,
            Err(error) => {
                let _ = self.release_execution_authority(&renewed);
                return Err(error);
            }
        };
        claims.insert(pump_key, renewed.clone());
        Ok(renewed)
    }

    fn ensure_execution_claim(
        &self,
        owner_id: &str,
        session_id: &str,
    ) -> Result<Stage2ExecutionAuthority, &'static str> {
        let pump_key = format!("{owner_id}:{session_id}");
        if stage2_runtime_lock(
            self.shutdown.as_ref(),
            "execution_claims",
            &self.execution_claims,
        )?
        .contains_key(&pump_key)
        {
            return self.renew_execution_claim(owner_id, session_id);
        }
        let parsed_session_id = session_id
            .parse::<u64>()
            .map_err(|_| RUNTIME_STATE_INVALID)?;
        let authority = self
            .claim_execution(owner_id, parsed_session_id)?
            .ok_or(RUNTIME_SESSION_BUSY)?;
        let mut claims = match stage2_runtime_lock(
            self.shutdown.as_ref(),
            "execution_claims",
            &self.execution_claims,
        ) {
            Ok(claims) => claims,
            Err(error) => {
                let _ = self.release_execution_authority(&authority);
                return Err(error);
            }
        };
        claims.insert(pump_key, authority.clone());
        Ok(authority)
    }

    fn release_execution_authority(
        &self,
        authority: &Stage2ExecutionAuthority,
    ) -> Result<(), &'static str> {
        self.release_execution_authority_after(authority, 0)
    }

    fn release_execution_authority_after(
        &self,
        authority: &Stage2ExecutionAuthority,
        delay_ms: u64,
    ) -> Result<(), &'static str> {
        let now_unix_ms = ipc::unix_time_ms().unwrap_or(1).max(1);
        self.store
            .release_stage2_execution(authority, now_unix_ms.saturating_add(delay_ms))
            .map_err(|error| map_stage2_storage_error(error.kind()))?;
        Ok(())
    }

    fn release_execution_authority_detached(&self, authority: Stage2ExecutionAuthority) {
        let store = Arc::clone(&self.store);
        if let Err(error) =
            spawn_stage2_detached_cleanup("yichen-stage2-claim-release", move || {
                let now_unix_ms = ipc::unix_time_ms().unwrap_or(1).max(1);
                let _ = store.release_stage2_execution(&authority, now_unix_ms);
            })
        {
            stage2_runtime_debug("detached execution-claim release unavailable", error);
        }
    }

    fn begin_execution_heartbeat(
        &self,
        authority: &Stage2ExecutionAuthority,
    ) -> Stage2ExecutionHeartbeat {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let authority_lost = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let worker_lost = Arc::clone(&authority_lost);
        let store = Arc::clone(&self.store);
        let authority = authority.clone();
        let worker = std::thread::spawn(move || {
            loop {
                let (stopped, changed) = worker_stop.as_ref();
                let Ok(stopped) = stopped.lock() else {
                    worker_lost.store(true, Ordering::Release);
                    break;
                };
                let Ok((stopped, _)) = changed.wait_timeout(
                    stopped,
                    std::time::Duration::from_millis(STAGE2_EXECUTION_HEARTBEAT_MS),
                ) else {
                    worker_lost.store(true, Ordering::Release);
                    break;
                };
                if *stopped {
                    break;
                }
                drop(stopped);
                let now_unix_ms = ipc::unix_time_ms().unwrap_or(0);
                if now_unix_ms == 0
                    || store
                        .renew_stage2_execution(
                            &authority,
                            now_unix_ms,
                            now_unix_ms.saturating_add(STAGE2_EXECUTION_LEASE_MS),
                        )
                        .is_err()
                {
                    worker_lost.store(true, Ordering::Release);
                    break;
                }
            }
        });
        Stage2ExecutionHeartbeat {
            stop,
            authority_lost,
            worker: Some(worker),
        }
    }

    fn isolate_permanent_session_failure(
        &self,
        owner_id: &str,
        session_id: &str,
        error_code: &str,
    ) -> Result<bool, &'static str> {
        let pump_key = format!("{owner_id}:{session_id}");
        let authority = stage2_runtime_lock(
            self.shutdown.as_ref(),
            "execution_claims",
            &self.execution_claims,
        )?
        .get(&pump_key)
        .cloned()
        .ok_or(RUNTIME_SESSION_BUSY)?;
        let now_unix_ms = ipc::unix_time_ms()
            .map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?
            .max(1);
        let frozen = self
            .store
            .freeze_stage2_session_after_runtime_failure(&authority, error_code, now_unix_ms)
            .map_err(|error| map_stage2_storage_error(error.kind()))?;
        if frozen {
            release_stage2_session_authorities(
                &self.workbench,
                self.authorities.as_ref(),
                self.shutdown.as_ref(),
                owner_id,
                session_id,
            )?;
        }
        Ok(frozen)
    }

    pub(crate) fn shutdown(&self) -> Result<(), &'static str> {
        self.shutdown.store(true, Ordering::Release);
        let (active_operations, operations_changed) = self.active_operations.as_ref();
        let mut active = stage2_runtime_lock(
            self.shutdown.as_ref(),
            "active_operations",
            active_operations,
        )?;
        while *active != 0 {
            active = operations_changed.wait(active).map_err(|_| {
                stage2_runtime_debug("runtime gate poisoned", "active_operations");
                RUNTIME_GATE_UNAVAILABLE
            })?;
        }
        drop(active);
        let route_result = revoke_stage2_authorities(
            self.authorities.as_ref(), self.shutdown.as_ref(), |_| true,
            |authority| unregister_stage2_authority(&self.workbench, authority),
        );
        let execution_claims = {
            let mut claims = stage2_runtime_lock(
                self.shutdown.as_ref(),
                "execution_claims",
                &self.execution_claims,
            )?;
            std::mem::take(&mut *claims)
        };
        for authority in execution_claims.into_values() {
            self.release_execution_authority_detached(authority);
        }
        route_result
    }

    fn session_is_terminal(&self, owner_id: &str, session_id: &str) -> Result<bool, &'static str> {
        let session_id = session_id
            .parse::<u64>()
            .map_err(|_| RUNTIME_STATE_INVALID)?;
        let session = self
            .store
            .load_stage2_session(owner_id, session_id)
            .map_err(|error| map_stage2_storage_error(error.kind()))?;
        Ok(session.is_none_or(|session| {
            let has_running_node = session
                .nodes
                .iter()
                .any(|node| node.status == yichen_contracts::ResourceStage2NodeStatus::Running);
            stage2_background_pump_can_stop(session.state, has_running_node)
        }))
    }

    pub(crate) fn run_once(
        &self,
        owner_id: &str,
        session_id: &str,
        trigger: Stage2TickTrigger,
    ) -> Result<ResourceStage2RuntimeOutcome, &'static str> {
        let _operation =
            begin_stage2_runtime_operation(self.shutdown.as_ref(), &self.active_operations)?;
        let gate_key = format!("{owner_id}:{session_id}");
        let Some(_gate) = self.enter_execution_gate(gate_key)? else {
            return Ok(ResourceStage2RuntimeOutcome::Deferred);
        };
        self.ensure_execution_claim(owner_id, session_id)
            .and_then(|authority| {
                let heartbeat = self.begin_execution_heartbeat(&authority);
                let result = self.run_once_locked(owner_id, session_id, trigger, &authority);
                if heartbeat.finish() {
                    Err(RUNTIME_SESSION_BUSY)
                } else {
                    result
                }
            })
    }

    fn run_once_locked(
        &self,
        owner_id: &str,
        session_id: &str,
        trigger: Stage2TickTrigger,
        execution_authority: &Stage2ExecutionAuthority,
    ) -> Result<ResourceStage2RuntimeOutcome, &'static str> {
        if !LOCAL_INDEX_STAGE2_ENABLED
            && (!matches!(trigger, Stage2TickTrigger::Scheduled)
                || !self.session_is_cancelling(owner_id, execution_authority.session_id)?)
        {
            return Err(STAGE2_EXECUTION_DISABLED);
        }
        let store = PostgresStage2ExecutionStore::new_claimed(
            (*self.store).clone(),
            execution_authority.clone(),
        )
        .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        let mut service = Stage2ExecutionService::new(
            store,
            DesktopStage2WorkbenchPort {
                owner_id: owner_id.to_owned(),
                runtime: Arc::new(ResourceStage2DirectRuntimeRef {
                    store: Arc::clone(&self.store),
                    workbench: self.workbench.clone(),
                    authorities: Arc::clone(&self.authorities),
                    shutdown: Arc::clone(&self.shutdown),
                    active_operations: Arc::clone(&self.active_operations),
                    execution_authority: Some(execution_authority.clone()),
                }),
            },
            DesktopStage2ExecutionContextPort {
                store: Arc::clone(&self.store),
                owner_id: owner_id.to_owned(),
            },
            Stage2InternalOperationRegistry::new(),
            NoPolicies,
        );
        let outcome = service
            .tick(session_id, trigger)
            .map_err(|error| map_runtime_domain_error(&error))?;
        release_reconciled_stage2_authorities(
            self.store.as_ref(),
            &self.workbench,
            self.authorities.as_ref(),
            self.shutdown.as_ref(),
            owner_id,
            session_id,
        )?;
        Ok(map_tick_outcome(outcome))
    }

    #[allow(dead_code)]
    pub(crate) fn request_cancellation(
        &self,
        owner_id: &str,
        session_id: &str,
    ) -> Result<ResourceStage2RuntimeOutcome, &'static str> {
        self.request_cancellation_inner(owner_id, session_id, None)
    }

    pub(crate) fn request_cancellation_at_revision(
        &self,
        owner_id: &str,
        session_id: &str,
        expected_revision: u64,
    ) -> Result<ResourceStage2RuntimeOutcome, &'static str> {
        if expected_revision == 0 {
            return Err(RUNTIME_STATE_INVALID);
        }
        self.request_cancellation_inner(owner_id, session_id, Some(expected_revision))
    }

    fn request_cancellation_inner(
        &self,
        owner_id: &str,
        session_id: &str,
        expected_revision: Option<u64>,
    ) -> Result<ResourceStage2RuntimeOutcome, &'static str> {
        let _operation =
            begin_stage2_runtime_operation(self.shutdown.as_ref(), &self.active_operations)?;
        let store = PostgresStage2ExecutionStore::new((*self.store).clone(), owner_id)
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        let mut service = Stage2ExecutionService::new(
            store,
            DesktopStage2WorkbenchPort {
                owner_id: owner_id.to_owned(),
                runtime: Arc::new(ResourceStage2DirectRuntimeRef {
                    store: Arc::clone(&self.store),
                    workbench: self.workbench.clone(),
                    authorities: Arc::clone(&self.authorities),
                    shutdown: Arc::clone(&self.shutdown),
                    active_operations: Arc::clone(&self.active_operations),
                    execution_authority: None,
                }),
            },
            DesktopStage2ExecutionContextPort {
                store: Arc::clone(&self.store),
                owner_id: owner_id.to_owned(),
            },
            Stage2InternalOperationRegistry::new(),
            NoPolicies,
        );
        let outcome = match expected_revision {
            Some(expected_revision) => {
                service.request_cancellation_at_revision(session_id, expected_revision)
            }
            None => service.request_cancellation(session_id),
        }
        .map_err(|error| map_runtime_domain_error(&error))?;
        Ok(map_tick_outcome(outcome))
    }

    pub(crate) fn pause_at_revision(
        &self,
        owner_id: &str,
        session_id: &str,
        expected_revision: u64,
    ) -> Result<ResourceStage2RuntimeOutcome, &'static str> {
        self.control_at_revision(
            owner_id,
            session_id,
            expected_revision,
            Stage2TaskControl::Pause,
        )
    }

    pub(crate) fn resume_at_revision(
        &self,
        owner_id: &str,
        session_id: &str,
        expected_revision: u64,
    ) -> Result<ResourceStage2RuntimeOutcome, &'static str> {
        self.control_at_revision(
            owner_id,
            session_id,
            expected_revision,
            Stage2TaskControl::Resume,
        )
    }

    pub(crate) fn retry_failed_node_at_revision(
        &self,
        owner_id: &str,
        session_id: &str,
        expected_revision: u64,
        node_id: &str,
    ) -> Result<ResourceStage2RuntimeOutcome, &'static str> {
        self.control_at_revision(
            owner_id,
            session_id,
            expected_revision,
            Stage2TaskControl::Retry { node_id },
        )
    }

    pub(crate) fn control_package_at_revision(
        self: &Arc<Self>,
        owner_id: &str,
        package_run_id: u64,
        expected_revision: u64,
        control: Stage2PackageControl,
    ) -> Result<Stage2PackageRunRecord, &'static str> {
        if !LOCAL_INDEX_STAGE2_ENABLED && control != Stage2PackageControl::Cancel {
            return Err(STAGE2_EXECUTION_DISABLED);
        }
        let _operation =
            begin_stage2_runtime_operation(self.shutdown.as_ref(), &self.active_operations)?;
        let now_unix_ms = ipc::unix_time_ms()
            .map_err(|_| RUNTIME_CLOCK_UNAVAILABLE)?
            .max(1);
        let record = self
            .store
            .control_stage2_package_run(
                owner_id,
                package_run_id,
                expected_revision,
                control,
                now_unix_ms,
            )
            .map_err(|error| map_stage2_storage_error(error.kind()))?;
        let owner_refill = self.schedule_owner_refill(owner_id.to_owned());
        let mut targeted_wake = Ok(());
        if control == Stage2PackageControl::Cancel {
            for session_id in &record.session_ids {
                if let Err(error) =
                    self.schedule_until_terminal(owner_id.to_owned(), session_id.to_string())
                {
                    if targeted_wake.is_ok() {
                        targeted_wake = Err(error);
                    }
                }
            }
        }
        targeted_wake?;
        owner_refill?;
        Ok(record)
    }

    fn control_at_revision(
        &self,
        owner_id: &str,
        session_id: &str,
        expected_revision: u64,
        action: Stage2TaskControl<'_>,
    ) -> Result<ResourceStage2RuntimeOutcome, &'static str> {
        if !LOCAL_INDEX_STAGE2_ENABLED {
            return Err(STAGE2_EXECUTION_DISABLED);
        }
        if expected_revision == 0 {
            return Err(RUNTIME_STATE_INVALID);
        }
        let _operation =
            begin_stage2_runtime_operation(self.shutdown.as_ref(), &self.active_operations)?;
        let gate_key = format!("{owner_id}:{session_id}");
        let Some(_gate) = self.enter_execution_gate(gate_key)? else {
            return Err(RUNTIME_SESSION_BUSY);
        };
        self.control_at_revision_locked(owner_id, session_id, expected_revision, action)
    }

    fn control_at_revision_locked(
        &self,
        owner_id: &str,
        session_id: &str,
        expected_revision: u64,
        action: Stage2TaskControl<'_>,
    ) -> Result<ResourceStage2RuntimeOutcome, &'static str> {
        let store = PostgresStage2ExecutionStore::new((*self.store).clone(), owner_id)
            .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?;
        let mut service = Stage2ExecutionService::new(
            store,
            DesktopStage2WorkbenchPort {
                owner_id: owner_id.to_owned(),
                runtime: Arc::new(ResourceStage2DirectRuntimeRef {
                    store: Arc::clone(&self.store),
                    workbench: self.workbench.clone(),
                    authorities: Arc::clone(&self.authorities),
                    shutdown: Arc::clone(&self.shutdown),
                    active_operations: Arc::clone(&self.active_operations),
                    execution_authority: None,
                }),
            },
            DesktopStage2ExecutionContextPort {
                store: Arc::clone(&self.store),
                owner_id: owner_id.to_owned(),
            },
            Stage2InternalOperationRegistry::new(),
            NoPolicies,
        );
        let outcome = match action {
            Stage2TaskControl::Pause => service.pause_at_revision(session_id, expected_revision),
            Stage2TaskControl::Resume => service.resume_at_revision(session_id, expected_revision),
            Stage2TaskControl::Retry { node_id } => {
                service.retry_failed_node_at_revision(session_id, expected_revision, node_id)
            }
        }
        .map_err(|error| map_runtime_domain_error(&error))?;
        Ok(map_tick_outcome(outcome))
    }
}

fn stage2_background_pump_can_stop(
    state: yichen_contracts::ResourceStage2SessionState,
    has_running_node: bool,
) -> bool {
    match state {
        yichen_contracts::ResourceStage2SessionState::Paused => !has_running_node,
        yichen_contracts::ResourceStage2SessionState::ReadyForReview
        | yichen_contracts::ResourceStage2SessionState::Failed
        | yichen_contracts::ResourceStage2SessionState::Cancelled
        | yichen_contracts::ResourceStage2SessionState::Frozen => true,
        yichen_contracts::ResourceStage2SessionState::Prepared
        | yichen_contracts::ResourceStage2SessionState::Running
        | yichen_contracts::ResourceStage2SessionState::Cancelling => false,
    }
}

struct ResourceStage2DirectRuntimeRef {
    store: Arc<PostgresResourceIdentityStore>,
    workbench: DesktopLlmWorkbenchRuntimeBridge,
    authorities: Arc<Mutex<BTreeMap<String, Stage2WorkbenchAuthority>>>,
    shutdown: Arc<AtomicBool>,
    active_operations: Arc<(Mutex<u64>, Condvar)>,
    execution_authority: Option<Stage2ExecutionAuthority>,
}

impl ResourceStage2DirectRuntimeRef {
    fn frozen_route(
        &self,
        owner_id: &str,
        session_id: &str,
    ) -> Result<LlmToolboxRoute, Stage2DomainError> {
        let session_id = session_id.parse::<u64>().map_err(|_| {
            Stage2DomainError::new(
                Stage2DomainErrorKind::Validation,
                "Stage 2 Workbench submission has an invalid session ID",
            )
        })?;
        self.store
            .load_stage2_frozen_route_for_session(owner_id, session_id)
            .map_err(map_stage2_storage_domain_error)?
            .ok_or_else(|| {
                Stage2DomainError::new(
                    Stage2DomainErrorKind::StorageIntegrity,
                    "resource.stage2.frozen_route_missing",
                )
            })
    }

    fn submitted_run_still_authorized(
        &self,
        owner_id: &str,
        session_id: &str,
        node_id: &str,
        run_id: &str,
        generation: u64,
    ) -> Result<bool, Stage2DomainError> {
        let session_id = session_id.parse::<u64>().map_err(|_| {
            Stage2DomainError::new(
                Stage2DomainErrorKind::Validation,
                "Stage 2 Workbench submission has an invalid session ID",
            )
        })?;
        if let Some(authority) = self.execution_authority.as_ref() {
            if authority.owner_id != owner_id || authority.session_id != session_id {
                return Ok(false);
            }
            let now_unix_ms = ipc::unix_time_ms().map_err(|_| {
                Stage2DomainError::new(Stage2DomainErrorKind::Gateway, RUNTIME_CLOCK_UNAVAILABLE)
            })?;
            let current = self
                .store
                .stage2_execution_authority_is_current(authority, now_unix_ms.max(1))
                .map_err(map_stage2_storage_domain_error)?;
            if !current {
                return Ok(false);
            }
        }
        let session = self
            .store
            .load_stage2_session(owner_id, session_id)
            .map_err(map_stage2_storage_domain_error)?
            .ok_or_else(|| {
                Stage2DomainError::new(
                    Stage2DomainErrorKind::NotFound,
                    "Stage 2 session disappeared after Workbench submission",
                )
            })?;
        Ok(session.generation == generation
            && matches!(
                session.state,
                yichen_contracts::ResourceStage2SessionState::Running
                    | yichen_contracts::ResourceStage2SessionState::Paused
            )
            && session.nodes.iter().any(|node| {
                node.node_id == node_id
                    && node.status == yichen_contracts::ResourceStage2NodeStatus::Running
                    && node.writer_run_id.as_deref() == Some(run_id)
            }))
    }

    fn host_handler(
        &self,
        context: ResourceStage2ToolTrustedContext,
        execution_authority: Stage2ExecutionAuthority,
    ) -> Result<LlmWorkbenchBackgroundHostRequestHandler, Stage2DomainError> {
        let dispatcher = ResourceStage2HostToolDispatcher::new(
            Arc::clone(&self.store),
            context,
            execution_authority.clone(),
        )
        .map_err(|error| {
            Stage2DomainError::new(Stage2DomainErrorKind::Forbidden, error.to_owned())
        })?;
        let shutdown = Arc::clone(&self.shutdown);
        let active_operations = Arc::clone(&self.active_operations);
        let authority_store = Arc::clone(&self.store);
        Ok(Arc::new(move |host_request| {
            let _operation = begin_stage2_runtime_operation(shutdown.as_ref(), &active_operations)
                .map_err(str::to_owned)?;
            let now_unix_ms = ipc::unix_time_ms()
                .map_err(|_| RUNTIME_CLOCK_UNAVAILABLE.to_owned())?
                .max(1);
            if !authority_store
                .stage2_execution_authority_is_current(&execution_authority, now_unix_ms)
                .map_err(|error| error.code().to_owned())?
            {
                return Err("resource.stage2.execution_authority_lost".to_owned());
            }
            dispatcher.dispatch(host_request).map_err(str::to_owned)
        }))
    }
}

struct DesktopStage2WorkbenchPort {
    owner_id: String,
    runtime: Arc<ResourceStage2DirectRuntimeRef>,
}

impl DesktopStage2WorkbenchPort {
    fn assert_run_authority_current(
        &self,
        run_id: &str,
        trace: &yichen_contracts::TraceContext,
    ) -> Result<(), Stage2DomainError> {
        let execution_authority = self.runtime.execution_authority.as_ref().ok_or_else(|| {
            Stage2DomainError::new(
                Stage2DomainErrorKind::Conflict,
                "Stage 2 execution authority is missing",
            )
        })?;
        let now_unix_ms = ipc::unix_time_ms().map_err(|_| {
            Stage2DomainError::new(Stage2DomainErrorKind::Gateway, RUNTIME_CLOCK_UNAVAILABLE)
        })?;
        if !self
            .runtime
            .store
            .stage2_execution_authority_is_current(execution_authority, now_unix_ms.max(1))
            .map_err(map_stage2_storage_domain_error)?
        {
            return Err(Stage2DomainError::new(
                Stage2DomainErrorKind::Conflict,
                "Stage 2 execution authority was superseded",
            ));
        }
        let current_process_id = self
            .runtime
            .workbench
            .sidecar_process_id_for_actor(&self.owner_id, trace)
            .map_err(|error| map_stage2_workbench_port_error(error.as_ref()))?;
        let authority_is_bound = {
            let authorities = stage2_runtime_lock(
                self.runtime.shutdown.as_ref(),
                "workbench_authorities",
                self.runtime.authorities.as_ref(),
            )
            .map_err(|error| Stage2DomainError::new(Stage2DomainErrorKind::Gateway, error))?;
            matches!(
                (authorities.get(run_id), current_process_id),
                (Some(authority), Some(process_id))
                    if authority.owner_id == self.owner_id
                        && authority.session_id == execution_authority.session_id.to_string()
                        && authority.sidecar_process_id == process_id
            )
        };
        if !authority_is_bound {
            self.recover_authority(run_id, trace)?;
        }
        Ok(())
    }

    fn recover_authority(
        &self,
        run_id: &str,
        trace: &yichen_contracts::TraceContext,
    ) -> Result<(), Stage2DomainError> {
        let execution_authority = self.runtime.execution_authority.clone().ok_or_else(|| {
            Stage2DomainError::new(
                Stage2DomainErrorKind::Conflict,
                "Stage 2 execution authority is missing",
            )
        })?;
        let frozen_route = self
            .runtime
            .frozen_route(&self.owner_id, &execution_authority.session_id.to_string())?;
        let context = self
            .runtime
            .store
            .load_stage2_workbench_context(&self.owner_id, execution_authority.session_id, run_id)
            .map_err(map_stage2_storage_domain_error)?
            .ok_or_else(|| {
                Stage2DomainError::new(
                    Stage2DomainErrorKind::NotFound,
                    "Stage 2 persisted Workbench context is missing",
                )
            })?;
        let handler = self
            .runtime
            .host_handler(context, execution_authority.clone())?;
        let process_id = self
            .runtime
            .workbench
            .sidecar_process_id_for_actor(&self.owner_id, trace)
            .map_err(|error| map_stage2_workbench_port_error(error.as_ref()))?
            .ok_or_else(|| {
                Stage2DomainError::new(
                    Stage2DomainErrorKind::Gateway,
                    "llm.workbench.runtime_unavailable",
                )
            })?;
        let (snapshot, route) = self
            .runtime
            .workbench
            .recover_stage1_run_with_background_host_route_for_actor(
                &self.owner_id,
                LLM_WORKBENCH_RUN_GET_OPERATION,
                trace,
                &LlmWorkbenchRunReference {
                    run_id: run_id.to_owned(),
                },
                handler,
            )
            .map_err(|error| map_stage2_workbench_port_error(error.as_ref()))?;
        let route_matches = stage2_workbench_run_uses_route(&snapshot, &frozen_route);
        if snapshot.run_id != run_id
            || !route_matches
            || self
                .runtime
                .workbench
                .sidecar_process_id_for_actor(&self.owner_id, trace)
                .map_err(|error| map_stage2_workbench_port_error(error.as_ref()))?
                != Some(process_id)
        {
            self.compensate_submitted_run(
                run_id,
                "resource.stage2.recover_process_changed",
                trace,
                Some(&route),
            );
            return Err(Stage2DomainError::new(
                Stage2DomainErrorKind::InvalidState,
                if !route_matches {
                    "resource.stage2.frozen_route_mismatch"
                } else {
                    "llm.workbench.process_id_mismatch"
                },
            ));
        }
        self.install_authority(
            run_id,
            Stage2WorkbenchAuthority {
                owner_id: self.owner_id.clone(),
                session_id: execution_authority.session_id.to_string(),
                sidecar_process_id: process_id,
                route,
            },
            trace,
        )
    }

    fn compensate_submitted_run(
        &self,
        run_id: &str,
        reason_code: &str,
        trace: &yichen_contracts::TraceContext,
        route: Option<&LlmWorkbenchBackgroundHostRoute>,
    ) {
        let now_unix_ms = ipc::unix_time_ms().unwrap_or(1).max(1);
        let _ = self
            .runtime
            .store
            .enqueue_workbench_cancel(&WorkbenchCancelEnqueueRequest {
                owner_id: self.owner_id.clone(),
                target_kind: WorkbenchCancelTargetKind::Run,
                target_id: run_id.to_owned(),
                reason_code: reason_code.to_owned(),
                now_unix_ms,
            });
        let _ = self.runtime.workbench.cancel_run_for_actor(
            &self.owner_id,
            trace,
            &LlmWorkbenchRunReference {
                run_id: run_id.to_owned(),
            },
        );
        if let Some(route) = route {
            let _ = self
                .runtime
                .workbench
                .unregister_background_host_route_for_actor(&self.owner_id, trace, route);
        }
    }

    fn install_authority(
        &self,
        run_id: &str,
        authority: Stage2WorkbenchAuthority,
        trace: &yichen_contracts::TraceContext,
    ) -> Result<(), Stage2DomainError> {
        let mut authorities = match stage2_runtime_lock(
            self.runtime.shutdown.as_ref(),
            "workbench_authorities",
            self.runtime.authorities.as_ref(),
        ) {
            Ok(authorities) => authorities,
            Err(_) => {
                let _ = self
                    .runtime
                    .workbench
                    .unregister_background_host_route_for_actor(
                        &self.owner_id,
                        trace,
                        &authority.route,
                    );
                return Err(Stage2DomainError::new(
                    Stage2DomainErrorKind::Gateway,
                    "Stage 2 authority registry unavailable",
                ));
            }
        };
        if !stage2_runtime_accepts_work(&self.runtime.shutdown) {
            drop(authorities);
            let _ = self
                .runtime
                .workbench
                .unregister_background_host_route_for_actor(
                    &self.owner_id,
                    trace,
                    &authority.route,
                );
            return Err(Stage2DomainError::new(
                Stage2DomainErrorKind::Gateway,
                RUNTIME_SHUTDOWN,
            ));
        }
        let replaced = authorities.insert(run_id.to_owned(), authority);
        drop(authorities);
        if let Some(replaced) = replaced {
            let _ = self
                .runtime
                .workbench
                .unregister_background_host_route_for_actor(
                    &replaced.owner_id,
                    trace,
                    &replaced.route,
                );
        }
        Ok(())
    }

    fn submit_with_route(
        &self,
        request: Stage2WorkbenchSubmission,
    ) -> Result<(), Stage2DomainError> {
        let run_id = request.trusted_context.run_id.clone();
        let session_id = request.trusted_context.session_id.clone().ok_or_else(|| {
            Stage2DomainError::new(
                Stage2DomainErrorKind::Validation,
                "Stage 2 Workbench submission has no session ID",
            )
        })?;
        let node_id = request.trusted_context.node_id.clone().ok_or_else(|| {
            Stage2DomainError::new(
                Stage2DomainErrorKind::Validation,
                "Stage 2 Workbench submission has no node ID",
            )
        })?;
        let generation = request.trusted_context.generation.ok_or_else(|| {
            Stage2DomainError::new(
                Stage2DomainErrorKind::Validation,
                "Stage 2 Workbench submission has no generation",
            )
        })?;
        let trace = ipc::fresh_trace().map_err(|_| {
            Stage2DomainError::new(Stage2DomainErrorKind::Gateway, RUNTIME_CLOCK_UNAVAILABLE)
        })?;
        let route = self.runtime.frozen_route(&self.owner_id, &session_id)?;
        let submit_process_id = self
            .runtime
            .workbench
            .sidecar_process_id_for_actor(&self.owner_id, &trace)
            .map_err(|error| map_stage2_workbench_port_error(error.as_ref()))?
            .ok_or_else(|| {
                Stage2DomainError::new(
                    Stage2DomainErrorKind::Gateway,
                    "llm.workbench.runtime_unavailable",
                )
            })?;
        let execution_authority = self.runtime.execution_authority.clone().ok_or_else(|| {
            Stage2DomainError::new(
                Stage2DomainErrorKind::Conflict,
                "Stage 2 execution authority is missing",
            )
        })?;
        let now_unix_ms = ipc::unix_time_ms()
            .map_err(|_| {
                Stage2DomainError::new(Stage2DomainErrorKind::Gateway, RUNTIME_CLOCK_UNAVAILABLE)
            })?
            .max(1);
        self.runtime
            .store
            .bind_stage2_workbench_context(
                &execution_authority,
                &request.trusted_context,
                now_unix_ms,
            )
            .map_err(map_stage2_storage_domain_error)?;
        let handler = self
            .runtime
            .host_handler(request.trusted_context.clone(), execution_authority)?;
        let features = if request
            .required_features
            .iter()
            .any(|feature| feature == "web_search")
        {
            serde_json::json!({"thinking": false, "web_search": true})
        } else {
            serde_json::json!({"thinking": false})
        };
        let llm_request = LlmWorkbenchRunSubmitRequest {
            schema_version: LLM_WORKBENCH_RUN_SCHEMA_VERSION.to_owned(),
            run_id: run_id.clone(),
            goal: request.prompt,
            execution_profile: Default::default(),
            context: None,
            task_files: Vec::new(),
            asset_bindings: Vec::new(),
            channel_id: Some(route.channel_id.clone()),
            model_id: Some(route.model_id.clone()),
            definition_fingerprint: Some(route.definition_fingerprint.clone()),
            required_capabilities: vec!["resource_classification".to_owned()],
            parameters: stage2_workbench_parameters(features),
            tool_packages: vec![LlmWorkbenchToolPackageRef {
                package_id: RESOURCE_STAGE2_TOOL_PACKAGE_ID.to_owned(),
                package_version: RESOURCE_STAGE2_TOOL_PACKAGE_VERSION,
                package_digest: RESOURCE_STAGE2_TOOL_PACKAGE_DIGEST.to_owned(),
            }],
        };
        let (snapshot, host_route) = self
            .runtime
            .workbench
            .submit_stage2_run_with_background_host_route_for_actor(
                &self.owner_id,
                &trace,
                &llm_request,
                &request.trusted_context,
                handler,
            )
            .map_err(|error| map_stage2_workbench_port_error(error.as_ref()))?;
        if snapshot.run_id != run_id {
            self.compensate_submitted_run(
                &snapshot.run_id,
                "resource.stage2.submit_run_id_mismatch",
                &trace,
                Some(&host_route),
            );
            self.compensate_submitted_run(
                &run_id,
                "resource.stage2.submit_run_id_mismatch",
                &trace,
                None,
            );
            return Err(stage2_submit_run_id_mismatch_error());
        }
        if !stage2_workbench_run_uses_route(&snapshot, &route) {
            self.compensate_submitted_run(
                &run_id,
                "resource.stage2.frozen_route_mismatch",
                &trace,
                Some(&host_route),
            );
            return Err(Stage2DomainError::new(
                Stage2DomainErrorKind::InvalidState,
                "resource.stage2.frozen_route_mismatch",
            ));
        }
        let process_still_current = self
            .runtime
            .workbench
            .sidecar_process_id_for_actor(&self.owner_id, &trace)
            .map_err(|error| map_stage2_workbench_port_error(error.as_ref()));
        if !matches!(process_still_current, Ok(Some(process_id)) if process_id == submit_process_id)
        {
            self.compensate_submitted_run(
                &run_id,
                "resource.stage2.submit_process_changed",
                &trace,
                Some(&host_route),
            );
            return Err(Stage2DomainError::new(
                Stage2DomainErrorKind::Gateway,
                "llm.workbench.process_id_mismatch",
            ));
        }
        let authorized = self.runtime.submitted_run_still_authorized(
            &self.owner_id,
            &session_id,
            &node_id,
            &run_id,
            generation,
        );
        match authorized {
            Ok(true) => {}
            Ok(false) => {
                self.compensate_submitted_run(
                    &run_id,
                    "resource.stage2.submit_authority_lost",
                    &trace,
                    Some(&host_route),
                );
                return Err(Stage2DomainError::new(
                    Stage2DomainErrorKind::Conflict,
                    "Stage 2 session authority changed during Workbench submission",
                ));
            }
            Err(error) => {
                self.compensate_submitted_run(
                    &run_id,
                    "resource.stage2.submit_authority_unknown",
                    &trace,
                    Some(&host_route),
                );
                return Err(error);
            }
        }
        let install = self.install_authority(
            &run_id,
            Stage2WorkbenchAuthority {
                owner_id: self.owner_id.clone(),
                session_id,
                sidecar_process_id: submit_process_id,
                route: host_route.clone(),
            },
            &trace,
        );
        if install.is_err() {
            self.compensate_submitted_run(
                &run_id,
                "resource.stage2.submit_authority_install_failed",
                &trace,
                Some(&host_route),
            );
        }
        install
    }
}

fn stage2_workbench_parameters(features: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "tool_budget": STAGE2_WORKBENCH_TOOL_BUDGET,
        "max_output_tokens": RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
        "features": features,
    })
}

impl Stage2WorkbenchPort for DesktopStage2WorkbenchPort {
    fn submit(&mut self, request: Stage2WorkbenchSubmission) -> Result<(), Stage2DomainError> {
        if !LOCAL_INDEX_STAGE2_ENABLED {
            return Err(Stage2DomainError::new(Stage2DomainErrorKind::InvalidState, STAGE2_EXECUTION_DISABLED));
        }
        self.submit_with_route(request)
    }

    fn get_run(&mut self, run_id: &str) -> Result<Stage2WorkbenchRunSnapshot, Stage2DomainError> {
        if !LOCAL_INDEX_STAGE2_ENABLED {
            return Err(Stage2DomainError::new(Stage2DomainErrorKind::InvalidState, STAGE2_EXECUTION_DISABLED));
        }
        let trace = ipc::fresh_trace().map_err(|_| {
            Stage2DomainError::new(Stage2DomainErrorKind::Gateway, RUNTIME_CLOCK_UNAVAILABLE)
        })?;
        self.assert_run_authority_current(run_id, &trace)?;
        let snapshot = self
            .runtime
            .workbench
            .get_run_for_actor(
                &self.owner_id,
                &trace,
                &LlmWorkbenchRunReference {
                    run_id: run_id.to_owned(),
                },
            )
            .map_err(|error| map_stage2_workbench_port_error(error.as_ref()))?;
        Ok(map_workbench_run_snapshot(snapshot))
    }

    fn cancel(&mut self, run_id: &str) -> Result<(), Stage2DomainError> {
        let trace = ipc::fresh_trace().map_err(|_| {
            Stage2DomainError::new(Stage2DomainErrorKind::Gateway, RUNTIME_CLOCK_UNAVAILABLE)
        })?;
        self.assert_run_authority_current(run_id, &trace)?;
        self.runtime
            .workbench
            .cancel_run_for_actor(
                &self.owner_id,
                &trace,
                &LlmWorkbenchRunReference {
                    run_id: run_id.to_owned(),
                },
            )
            .map_err(|error| map_stage2_workbench_port_error(error.as_ref()))?;
        Ok(())
    }
}

fn release_reconciled_stage2_authorities(
    store: &PostgresResourceIdentityStore,
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    authorities: &Mutex<BTreeMap<String, Stage2WorkbenchAuthority>>,
    shutdown: &AtomicBool,
    owner_id: &str,
    session_id: &str,
) -> Result<(), &'static str> {
    let parsed_session_id = session_id
        .parse::<u64>()
        .map_err(|_| RUNTIME_STATE_INVALID)?;
    let active_writer_ids = store
        .load_stage2_session(owner_id, parsed_session_id)
        .map_err(|_| RUNTIME_STORAGE_UNAVAILABLE)?
        .into_iter()
        .flat_map(|session| session.nodes)
        .filter(|node| node.status == yichen_contracts::ResourceStage2NodeStatus::Running)
        .filter_map(|node| node.writer_run_id)
        .collect::<BTreeSet<_>>();
    let mut authorities = stage2_runtime_lock(shutdown, "workbench_authorities", authorities)?;
    let completed_run_ids =
        reconciled_authority_run_ids(&authorities, owner_id, session_id, &active_writer_ids);
    let completed = completed_run_ids
        .into_iter()
        .filter_map(|run_id| {
            authorities
                .remove(&run_id)
                .map(|authority| (run_id, authority))
        })
        .collect::<Vec<_>>();
    drop(authorities);
    for (run_id, authority) in completed {
        let _ = store.clear_stage2_workbench_context(owner_id, parsed_session_id, &run_id);
        if let Ok(trace) = ipc::fresh_trace() {
            let _ = workbench.unregister_background_host_route_for_actor(
                owner_id,
                &trace,
                &authority.route,
            );
        }
    }
    Ok(())
}

fn release_stage2_session_authorities(
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    authorities: &Mutex<BTreeMap<String, Stage2WorkbenchAuthority>>,
    shutdown: &AtomicBool,
    owner_id: &str,
    session_id: &str,
) -> Result<(), &'static str> {
    revoke_stage2_authorities(authorities, shutdown,
        |authority| authority.owner_id == owner_id && authority.session_id == session_id,
        |authority| unregister_stage2_authority(workbench, authority))
}

fn unregister_stage2_authority(
    workbench: &DesktopLlmWorkbenchRuntimeBridge,
    authority: &Stage2WorkbenchAuthority,
) -> Result<(), &'static str> {
    let trace = ipc::fresh_trace()?;
    workbench.unregister_background_host_route_for_actor(
        &authority.owner_id, &trace, &authority.route,
    ).map(|_| ()).map_err(|error| {
        stage2_runtime_debug("route revocation failed", error);
        RUNTIME_WORKBENCH_UNAVAILABLE
    })
}

fn revoke_stage2_authorities(
    authorities: &Mutex<BTreeMap<String, Stage2WorkbenchAuthority>>,
    shutdown: &AtomicBool,
    selected: impl Fn(&Stage2WorkbenchAuthority) -> bool,
    mut revoke: impl FnMut(&Stage2WorkbenchAuthority) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let pending = stage2_runtime_lock(shutdown, "workbench_authorities", authorities)?
        .iter()
        .filter(|(_, authority)| selected(authority))
        .map(|(run_id, authority)| (run_id.clone(), authority.clone()))
        .collect::<Vec<_>>();
    let mut first_error = None;
    for (run_id, authority) in pending {
        if let Err(code) = revoke(&authority) {
            first_error.get_or_insert(code);
            continue;
        }
        let mut current = stage2_runtime_lock(shutdown, "workbench_authorities", authorities)?;
        if current.get(&run_id) == Some(&authority) {
            current.remove(&run_id);
        }
    }
    first_error.map_or(Ok(()), Err)
}

fn reconciled_authority_run_ids(
    authorities: &BTreeMap<String, Stage2WorkbenchAuthority>,
    owner_id: &str,
    session_id: &str,
    active_writer_ids: &BTreeSet<String>,
) -> Vec<String> {
    authorities
        .iter()
        .filter(|(run_id, authority)| {
            stage2_authority_is_reconciled(
                run_id,
                &authority.owner_id,
                &authority.session_id,
                owner_id,
                session_id,
                active_writer_ids,
            )
        })
        .map(|(run_id, _)| run_id.clone())
        .collect()
}

fn stage2_authority_is_reconciled(
    run_id: &str,
    authority_owner_id: &str,
    authority_session_id: &str,
    owner_id: &str,
    session_id: &str,
    active_writer_ids: &BTreeSet<String>,
) -> bool {
    authority_owner_id == owner_id
        && authority_session_id == session_id
        && !active_writer_ids.contains(run_id)
}

struct Stage2RuntimeOperationGuard {
    active_operations: Arc<(Mutex<u64>, Condvar)>,
}

impl Drop for Stage2RuntimeOperationGuard {
    fn drop(&mut self) {
        let (active_operations, operations_changed) = self.active_operations.as_ref();
        let mut active = active_operations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *active = active.saturating_sub(1);
        operations_changed.notify_all();
    }
}

fn begin_stage2_runtime_operation(
    shutdown: &AtomicBool,
    active_operations: &Arc<(Mutex<u64>, Condvar)>,
) -> Result<Stage2RuntimeOperationGuard, &'static str> {
    let (active, _) = active_operations.as_ref();
    let mut active = stage2_runtime_lock(shutdown, "active_operations", active)?;
    if !stage2_runtime_accepts_work(shutdown) {
        return Err(RUNTIME_SHUTDOWN);
    }
    *active = active.checked_add(1).ok_or(RUNTIME_GATE_UNAVAILABLE)?;
    drop(active);
    Ok(Stage2RuntimeOperationGuard {
        active_operations: Arc::clone(active_operations),
    })
}

fn stage2_runtime_accepts_work(shutdown: &AtomicBool) -> bool {
    !shutdown.load(Ordering::Acquire)
}

fn stage2_owner_active_pump_count(pumps: &BTreeSet<String>, owner_id: &str) -> usize {
    pumps
        .iter()
        .filter(|pump_key| {
            pump_key
                .rsplit_once(':')
                .is_some_and(|(owner, _)| owner == owner_id)
        })
        .count()
}

const fn stage2_owner_available_slots(active_count: usize) -> usize {
    STAGE2_OWNER_MAX_ACTIVE_SESSIONS.saturating_sub(active_count)
}

fn stage2_execution_authority_identity_matches(
    left: &Stage2ExecutionAuthority,
    right: &Stage2ExecutionAuthority,
) -> bool {
    left.owner_id == right.owner_id
        && left.session_id == right.session_id
        && left.worker_id == right.worker_id
        && left.execution_token == right.execution_token
        && left.execution_epoch == right.execution_epoch
}

const fn stage2_workbench_domain_error_kind(retryability: Retryability) -> Stage2DomainErrorKind {
    match retryability {
        Retryability::Automatic | Retryability::AfterCondition => Stage2DomainErrorKind::Gateway,
        Retryability::Never | Retryability::Manual => Stage2DomainErrorKind::InvalidState,
    }
}

fn map_stage2_workbench_port_error(error: &ErrorEnvelope) -> Stage2DomainError {
    Stage2DomainError::new(
        stage2_workbench_domain_error_kind(error.retryability),
        error.code.clone(),
    )
}

fn map_stage2_storage_domain_error(error: Stage2StorageError) -> Stage2DomainError {
    let kind = match error.kind() {
        Stage2StorageErrorKind::InvalidInput | Stage2StorageErrorKind::SourceNotVerified => {
            Stage2DomainErrorKind::InvalidState
        }
        Stage2StorageErrorKind::NotFound => Stage2DomainErrorKind::NotFound,
        Stage2StorageErrorKind::ReviewPending | Stage2StorageErrorKind::RevisionConflict => {
            Stage2DomainErrorKind::Conflict
        }
        Stage2StorageErrorKind::StorageUnavailable => Stage2DomainErrorKind::Storage,
        Stage2StorageErrorKind::StorageIntegrity => Stage2DomainErrorKind::StorageIntegrity,
    };
    Stage2DomainError::new(kind, error.to_string())
}

fn map_stage2_identity_domain_error(error: ResourceIdentityError) -> Stage2DomainError {
    let kind = match error.kind() {
        ResourceIdentityErrorKind::StorageUnavailable => Stage2DomainErrorKind::Storage,
        ResourceIdentityErrorKind::StorageIntegrity | ResourceIdentityErrorKind::InvalidRecord => {
            Stage2DomainErrorKind::StorageIntegrity
        }
        ResourceIdentityErrorKind::RevisionConflict
        | ResourceIdentityErrorKind::BindingConflict
        | ResourceIdentityErrorKind::ReviewPending
        | ResourceIdentityErrorKind::LocationConflict
        | ResourceIdentityErrorKind::CatalogConflict
        | ResourceIdentityErrorKind::BatchConflict => Stage2DomainErrorKind::Conflict,
    };
    Stage2DomainError::new(kind, error.to_string())
}

fn stage2_pump_error_is_retryable(error: &str) -> bool {
    matches!(
        error,
        RUNTIME_STORAGE_UNAVAILABLE
            | RUNTIME_WORKBENCH_UNAVAILABLE
            | RUNTIME_SESSION_BUSY
            | RUNTIME_CLOCK_UNAVAILABLE
            | RUNTIME_GATE_UNAVAILABLE
            | "resource.stage2.session_conflict"
    )
}

fn stage2_pump_error_requires_isolation(error: &str) -> bool {
    matches!(
        error,
        RUNTIME_STORAGE_INTEGRITY
            | RUNTIME_STATE_INVALID
            | RUNTIME_WORKBENCH_RUN_LOST
            | "resource.stage2.session_not_found"
            | "resource.stage2.session_invalid_state"
    )
}

const fn map_stage2_storage_error(kind: Stage2StorageErrorKind) -> &'static str {
    match kind {
        Stage2StorageErrorKind::StorageUnavailable => RUNTIME_STORAGE_UNAVAILABLE,
        Stage2StorageErrorKind::StorageIntegrity => RUNTIME_STORAGE_INTEGRITY,
        Stage2StorageErrorKind::ReviewPending => RUNTIME_GATE_UNAVAILABLE,
        Stage2StorageErrorKind::RevisionConflict => RUNTIME_SESSION_BUSY,
        Stage2StorageErrorKind::NotFound => "resource.stage2.session_not_found",
        Stage2StorageErrorKind::InvalidInput | Stage2StorageErrorKind::SourceNotVerified => {
            RUNTIME_STATE_INVALID
        }
    }
}

fn stage2_pump_backoff_ms(consecutive_failures: u32) -> u64 {
    let shift = consecutive_failures.saturating_sub(1).min(5);
    STAGE2_PUMP_POLL_MS
        .saturating_mul(1_u64 << shift)
        .min(STAGE2_PUMP_MAX_BACKOFF_MS)
}

struct DesktopStage2ExecutionContextPort {
    store: Arc<PostgresResourceIdentityStore>,
    owner_id: String,
}

impl Stage2ExecutionContextPort for DesktopStage2ExecutionContextPort {
    fn current_stage1_source(
        &mut self,
        session: &yichen_contracts::ResourceStage2Session,
    ) -> Result<Option<ResourceStage2Stage1SourceRef>, Stage2DomainError> {
        let catalog = self
            .store
            .load_catalog(&self.owner_id)
            .map_err(map_stage2_identity_domain_error)?;
        let Some(resource) = catalog.as_ref().and_then(|catalog| {
            catalog
                .resources
                .iter()
                .find(|resource| resource.resource_id == session.resource_id)
        }) else {
            return Ok(None);
        };
        let roster = read_stage1_direct_published_roster(
            Path::new(&resource.credential_absolute_path),
            resource.resource_id,
        )
        .map_err(|error| {
            Stage2DomainError::new(Stage2DomainErrorKind::InvalidState, error.to_string())
        })?;
        Ok(roster.and_then(|roster| {
            roster
                .entries()
                .find(|entry| entry.item_id == session.item_id)
                .map(|entry| ResourceStage2Stage1SourceRef {
                    record_id: entry.record_id.clone(),
                    publication_revision: entry.publication_revision,
                    data_revision: entry.data_revision,
                    index_revision: entry.index_revision,
                    stage_id: entry.stage_id.clone(),
                    schema_manifest_sha256: entry.schema_manifest_sha256.clone(),
                })
        }))
    }

    fn upstream_visible_values(
        &mut self,
        session: &yichen_contracts::ResourceStage2Session,
        _pipeline: &yichen_contracts::ResourceStage2PipelineVersion,
        _node_id: &str,
    ) -> Result<BTreeMap<String, Vec<Value>>, Stage2DomainError> {
        let completed_writers = session
            .nodes
            .iter()
            .filter(|node| node.status == yichen_contracts::ResourceStage2NodeStatus::Succeeded)
            .filter_map(|node| node.writer_run_id.clone())
            .collect::<BTreeSet<_>>();
        let session_id = session.session_id.parse::<u64>().map_err(|_| {
            Stage2DomainError::new(
                Stage2DomainErrorKind::Validation,
                "invalid Stage 2 session ID",
            )
        })?;
        let pending = self
            .store
            .load_stage2_pending_fields(session_id)
            .map_err(map_stage2_storage_domain_error)?;
        let mut result = BTreeMap::<String, Vec<Value>>::new();
        for field in pending {
            if field
                .candidate_writer_run_id
                .as_deref()
                .is_some_and(|writer| completed_writers.contains(writer))
            {
                result
                    .entry(field.field_id.clone())
                    .or_default()
                    .extend(field.candidate_values);
            }
        }
        Ok(result)
    }

    fn now_unix_ms(&mut self) -> Result<u64, Stage2DomainError> {
        ipc::unix_time_ms().map_err(|_| {
            Stage2DomainError::new(Stage2DomainErrorKind::Gateway, RUNTIME_CLOCK_UNAVAILABLE)
        })
    }
}

struct NoPolicies;

impl Stage2PolicyEvaluator for NoPolicies {
    fn supports(&self, _policy_id: &str) -> bool {
        false
    }

    fn evaluate(
        &self,
        policy_id: &str,
        _context: &Stage2InternalOperationContext<'_>,
    ) -> Result<Stage2InternalNodeResult, Stage2DomainError> {
        Err(Stage2DomainError::new(
            Stage2DomainErrorKind::NotFound,
            format!("policy is not registered: {policy_id}"),
        ))
    }
}

fn map_workbench_run_snapshot(snapshot: LlmWorkbenchRunSnapshot) -> Stage2WorkbenchRunSnapshot {
    let failure_code = first_stage2_workbench_error_code(&snapshot)
        .unwrap_or_else(|| "llm.workbench.run_failed".to_owned());
    let state = match snapshot.state {
        LlmWorkbenchRunState::Planning => Stage2WorkbenchRunState::Queued,
        LlmWorkbenchRunState::Running | LlmWorkbenchRunState::Reviewing => {
            Stage2WorkbenchRunState::Running
        }
        LlmWorkbenchRunState::Cancelling => Stage2WorkbenchRunState::Cancelling,
        LlmWorkbenchRunState::Succeeded => Stage2WorkbenchRunState::Succeeded,
        LlmWorkbenchRunState::Failed => Stage2WorkbenchRunState::Failed {
            error_code: failure_code,
        },
        LlmWorkbenchRunState::Cancelled => Stage2WorkbenchRunState::Cancelled,
    };
    Stage2WorkbenchRunSnapshot {
        run_id: snapshot.run_id,
        state,
        tool_finalized: false,
    }
}

fn first_stage2_workbench_error_code(snapshot: &LlmWorkbenchRunSnapshot) -> Option<String> {
    let mut candidates = Vec::<(u64, String)>::new();
    let mut collect = |attempts: &[yichen_contracts::LlmWorkbenchRunAttempt]| {
        for attempt in attempts {
            if let Some(code) = stable_stage2_workbench_error_code(attempt.error.as_ref()) {
                candidates.push((attempt.updated_at_unix_ms, code.to_owned()));
            }
        }
    };
    collect(&snapshot.planner_attempts);
    for task in &snapshot.tasks {
        collect(&task.attempts);
    }
    collect(&snapshot.reviewer_attempts);
    candidates.sort_by_key(|(updated_at_unix_ms, _)| *updated_at_unix_ms);
    candidates
        .into_iter()
        .next()
        .map(|(_, code)| code)
        .or_else(|| stable_stage2_workbench_error_code(snapshot.error.as_ref()).map(str::to_owned))
}

fn stable_stage2_workbench_error_code(error: Option<&Value>) -> Option<&str> {
    error
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str)
        .filter(|code| is_stable_stage2_workbench_error_code(code))
}

fn is_stable_stage2_workbench_error_code(code: &str) -> bool {
    code.len() <= 128
        && code.contains('.')
        && code.split('.').all(|component| {
            !component.is_empty()
                && component
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        })
}

fn map_tick_outcome(outcome: Stage2TickOutcome) -> ResourceStage2RuntimeOutcome {
    match outcome {
        Stage2TickOutcome::Waiting { .. } => ResourceStage2RuntimeOutcome::Waiting,
        Stage2TickOutcome::Progressed { .. } => ResourceStage2RuntimeOutcome::Progressed,
        Stage2TickOutcome::WorkbenchSubmitted { .. } => ResourceStage2RuntimeOutcome::Submitted,
        Stage2TickOutcome::ReadyForReview { .. } => ResourceStage2RuntimeOutcome::ReadyForReview,
        Stage2TickOutcome::Cancelled { .. } => ResourceStage2RuntimeOutcome::Cancelled,
        Stage2TickOutcome::Frozen { .. } => ResourceStage2RuntimeOutcome::Frozen,
    }
}

fn map_runtime_domain_error(error: &Stage2DomainError) -> &'static str {
    match error.kind() {
        Stage2DomainErrorKind::NotFound => "resource.stage2.session_not_found",
        Stage2DomainErrorKind::Validation | Stage2DomainErrorKind::Forbidden => {
            RUNTIME_STATE_INVALID
        }
        Stage2DomainErrorKind::Conflict => "resource.stage2.session_conflict",
        Stage2DomainErrorKind::Expired | Stage2DomainErrorKind::InvalidState => {
            "resource.stage2.session_invalid_state"
        }
        Stage2DomainErrorKind::Storage => RUNTIME_STORAGE_UNAVAILABLE,
        Stage2DomainErrorKind::StorageIntegrity => RUNTIME_STORAGE_INTEGRITY,
        Stage2DomainErrorKind::Gateway
            if matches!(
                error.message(),
                "llm.workbench.run_not_found" | "llm.workbench.request_invalid"
            ) =>
        {
            RUNTIME_WORKBENCH_RUN_LOST
        }
        Stage2DomainErrorKind::Gateway => RUNTIME_WORKBENCH_UNAVAILABLE,
    }
}

fn stage2_submit_run_id_mismatch_error() -> Stage2DomainError {
    Stage2DomainError::new(
        Stage2DomainErrorKind::InvalidState,
        "Stage 2 workbench returned the wrong run ID",
    )
}

fn stage2_workbench_run_uses_route(
    snapshot: &LlmWorkbenchRunSnapshot,
    frozen_route: &LlmToolboxRoute,
) -> bool {
    snapshot.resolved_route == *frozen_route
}

#[cfg(test)]
#[path = "resource_stage2_shutdown_fault_fixture.rs"]
pub(crate) mod shutdown_fault_fixture;

#[cfg(test)]
mod tests {
    use super::*;

    fn failed_workbench_snapshot(
        attempt_errors: Vec<(u64, Value)>,
        error: Value,
    ) -> LlmWorkbenchRunSnapshot {
        LlmWorkbenchRunSnapshot {
            schema_version: LLM_WORKBENCH_RUN_SCHEMA_VERSION.to_owned(),
            run_id: "stage2-failed-run".to_owned(),
            agent_name: "资源索引智能体".to_owned(),
            origin: yichen_contracts::LlmWorkbenchRunOrigin {
                kind: "resource_stage".to_owned(),
                source_id: "resource_stage2".to_owned(),
                display_label: "资源管理器：第二阶段索引".to_owned(),
            },
            state: LlmWorkbenchRunState::Failed,
            phase: None,
            goal: "index the bound Stage 2 node".to_owned(),
            planned_by_controller: false,
            resolved_route: LlmToolboxRoute {
                channel_id: "test".to_owned(),
                model_id: "test-model".to_owned(),
                definition_fingerprint: "a".repeat(64),
            },
            cancel_requested: false,
            active_deadline_at_unix_ms: None,
            tool_calls_used: None,
            protocol_corrections: None,
            usage: None,
            compaction_count: None,
            event_cursor: None,
            planner_attempts: Vec::new(),
            tasks: vec![yichen_contracts::LlmWorkbenchRunTaskSnapshot {
                task_id: "resource_package_agent_chain".to_owned(),
                title: "Stage 2".to_owned(),
                depends_on: Vec::new(),
                state: yichen_contracts::LlmWorkbenchRunTaskState::Failed,
                attempts: attempt_errors
                    .into_iter()
                    .enumerate()
                    .map(|(index, (updated_at_unix_ms, error))| {
                        yichen_contracts::LlmWorkbenchRunAttempt {
                            attempt_id: format!("worker-{index}"),
                            state: yichen_contracts::LlmWorkbenchRunAttemptState::Failed,
                            llm_task_id: None,
                            created_at_unix_ms: updated_at_unix_ms.saturating_sub(1),
                            updated_at_unix_ms,
                            error: Some(error),
                            usage: None,
                            tool_calls: None,
                            protocol_corrections: None,
                            compaction_count: None,
                            deadline_at_unix_ms: None,
                            execution_transcript: Some(Vec::new()),
                        }
                    })
                    .collect(),
                error: None,
            }],
            reviewer_attempts: Vec::new(),
            final_output: None,
            artifacts: Vec::new(),
            error: Some(error),
            created_at_unix_ms: 1,
            updated_at_unix_ms: 30,
            revision: 3,
        }
    }

    #[test]
    fn stage2_workbench_request_has_no_model_turn_timeout_override() {
        let parameters = stage2_workbench_parameters(serde_json::json!({"thinking": false}));
        assert!(parameters.get("timeout_ms").is_none());
        assert_eq!(parameters["tool_budget"], serde_json::json!(64));
    }

    #[test]
    fn workbench_snapshot_must_match_the_package_frozen_route() {
        let snapshot = failed_workbench_snapshot(
            Vec::new(),
            serde_json::json!({"code": "llm.workbench.task_graph_failed"}),
        );
        assert!(stage2_workbench_run_uses_route(
            &snapshot,
            &snapshot.resolved_route
        ));
        let mut changed_route = snapshot.resolved_route.clone();
        changed_route.model_id = "different-model".to_owned();
        assert!(!stage2_workbench_run_uses_route(&snapshot, &changed_route));
    }

    #[test]
    fn stage2_adapter_preserves_the_first_stable_workbench_failure_code() {
        let snapshot = failed_workbench_snapshot(
            vec![
                (
                    20,
                    serde_json::json!({"code": "llm.workbench.run_admission_failed"}),
                ),
                (
                    10,
                    serde_json::json!({
                        "code": "llm.provider_generation_timeout",
                        "message": "must not cross the adapter",
                    }),
                ),
            ],
            serde_json::json!({"code": "llm.workbench.task_graph_failed"}),
        );
        let projected = map_workbench_run_snapshot(snapshot);
        assert_eq!(
            projected.state,
            Stage2WorkbenchRunState::Failed {
                error_code: "llm.provider_generation_timeout".to_owned(),
            }
        );
    }

    #[test]
    fn stage2_adapter_preserves_model_protocol_terminal_codes() {
        for code in [
            "llm.agent_progress_exhausted",
            "llm.protocol_corrections_exhausted",
            "llm.terminal_tool_required",
            "llm.tool_no_progress",
        ] {
            let snapshot = failed_workbench_snapshot(
                vec![(10, serde_json::json!({"code": code}))],
                serde_json::json!({"code": "llm.workbench.task_graph_failed"}),
            );
            let projected = map_workbench_run_snapshot(snapshot);
            assert_eq!(
                projected.state,
                Stage2WorkbenchRunState::Failed {
                    error_code: code.to_owned(),
                },
                "{code}"
            );
        }
    }

    #[test]
    fn stage2_adapter_rejects_unstable_error_text_and_uses_a_safe_code() {
        let snapshot = failed_workbench_snapshot(
            Vec::new(),
            serde_json::json!({
                "code": "llm.provider_failure\nsecret text",
                "message": "raw provider response",
            }),
        );
        let projected = map_workbench_run_snapshot(snapshot);
        assert_eq!(
            projected.state,
            Stage2WorkbenchRunState::Failed {
                error_code: "llm.workbench.run_failed".to_owned(),
            }
        );
    }

    #[test]
    fn active_cancelling_writer_keeps_authority_until_durable_reconciliation() {
        let active = BTreeSet::from(["active-run".to_owned()]);
        assert!(!stage2_authority_is_reconciled(
            "active-run",
            "owner-1",
            "7",
            "owner-1",
            "7",
            &active,
        ));
        assert!(stage2_authority_is_reconciled(
            "completed-run",
            "owner-1",
            "7",
            "owner-1",
            "7",
            &active,
        ));
        assert!(!stage2_authority_is_reconciled(
            "completed-run",
            "owner-1",
            "8",
            "owner-1",
            "7",
            &active,
        ));
    }

    #[test]
    fn paused_pump_drains_the_active_writer_before_releasing_its_route() {
        use yichen_contracts::ResourceStage2SessionState;

        assert!(!stage2_background_pump_can_stop(
            ResourceStage2SessionState::Paused,
            true,
        ));
        assert!(stage2_background_pump_can_stop(
            ResourceStage2SessionState::Paused,
            false,
        ));
        assert!(!stage2_background_pump_can_stop(
            ResourceStage2SessionState::Running,
            false,
        ));
        assert!(!stage2_background_pump_can_stop(
            ResourceStage2SessionState::Cancelling,
            false,
        ));
        assert!(stage2_background_pump_can_stop(
            ResourceStage2SessionState::ReadyForReview,
            true,
        ));
    }

    #[test]
    fn pump_retries_transient_failures_with_bounded_backoff() {
        assert!(stage2_pump_error_is_retryable(
            RUNTIME_WORKBENCH_UNAVAILABLE
        ));
        assert!(stage2_pump_error_is_retryable(RUNTIME_STORAGE_UNAVAILABLE));
        assert!(stage2_pump_error_is_retryable(
            "resource.stage2.session_conflict"
        ));
        assert!(!stage2_pump_error_is_retryable(RUNTIME_STATE_INVALID));
        assert_eq!(stage2_pump_backoff_ms(1), STAGE2_PUMP_POLL_MS);
        assert_eq!(stage2_pump_backoff_ms(u32::MAX), STAGE2_PUMP_MAX_BACKOFF_MS);
    }

    #[test]
    fn poisoned_scheduler_gate_marks_the_runtime_unhealthy() {
        let gate = Arc::new(Mutex::new(BTreeSet::<String>::new()));
        let poisoned_gate = Arc::clone(&gate);
        let _ = std::thread::spawn(move || {
            let _guard = poisoned_gate.lock().expect("scheduler gate");
            panic!("injected scheduler panic");
        })
        .join();
        let shutdown = AtomicBool::new(false);

        assert_eq!(
            stage2_runtime_lock(&shutdown, "background_pumps", gate.as_ref()).err(),
            Some(RUNTIME_GATE_UNAVAILABLE)
        );
        assert!(!stage2_runtime_accepts_work(&shutdown));
    }

    #[test]
    fn execution_gate_is_released_during_unwind() {
        let shutdown = AtomicBool::new(false);
        let gates = Mutex::new(BTreeSet::from(["owner-1:7".to_owned()]));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = Stage2ExecutionGateGuard {
                shutdown: &shutdown,
                gates: &gates,
                gate_key: "owner-1:7".to_owned(),
            };
            panic!("injected execution panic");
        }));

        assert!(gates.lock().expect("execution gates").is_empty());
        assert!(stage2_runtime_accepts_work(&shutdown));
    }

    #[test]
    fn async_pump_runs_sync_storage_actions_on_a_blocking_thread() {
        let caller = std::thread::current().id();
        let worker = tauri::async_runtime::block_on(async move {
            run_stage2_blocking(|| Ok(std::thread::current().id())).await
        })
        .expect("blocking action");

        assert_ne!(worker, caller);
    }

    #[test]
    fn detached_cleanup_runs_off_the_caller_and_contains_unwind() {
        let caller = std::thread::current().id();
        let (sender, receiver) = std::sync::mpsc::channel();
        let worker = spawn_stage2_detached_cleanup("stage2-test-cleanup", move || {
            sender
                .send(std::thread::current().id())
                .expect("report cleanup worker");
        })
        .expect("start detached cleanup");
        let cleanup_thread = receiver
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("receive cleanup worker");
        assert_ne!(cleanup_thread, caller);
        worker.join().expect("successful cleanup worker");

        let panicking_worker = spawn_stage2_detached_cleanup("stage2-test-panic", || {
            panic!("injected detached cleanup panic");
        })
        .expect("start panicking cleanup worker");
        assert!(panicking_worker.join().is_ok());
    }

    #[test]
    fn terminal_cleanup_takes_each_execution_claim_once() {
        let authority = Stage2ExecutionAuthority {
            owner_id: "owner-1".to_owned(),
            session_id: 7,
            worker_id: "worker-1".to_owned(),
            execution_token: "token-1".to_owned(),
            execution_epoch: 1,
            lease_expires_at_unix_ms: 1_000,
            resume_attempt_count: 0,
        };
        let claims = Mutex::new(BTreeMap::from([(
            "owner-1:7".to_owned(),
            authority.clone(),
        )]));

        assert_eq!(
            take_stage2_execution_claim(&claims, "owner-1:7"),
            Some(authority)
        );
        assert_eq!(take_stage2_execution_claim(&claims, "owner-1:7"), None);
    }

    #[test]
    fn stage2_async_pump_and_unwind_cleanup_keep_postgres_off_the_tokio_worker() {
        let source = include_str!("resource_stage2_direct_runtime.rs");
        let owner_pump = source
            .split("pub(crate) fn schedule_owner_refill")
            .nth(1)
            .and_then(|section| {
                section
                    .split("pub(crate) fn schedule_until_terminal")
                    .next()
            })
            .expect("owner pump source");
        assert!(owner_pump.contains("run_stage2_blocking(move ||"));
        assert!(
            !owner_pump.contains("runtime.schedule_claimed_until_terminal(authority).is_err()")
        );

        let session_pump = source
            .split("fn schedule_claimed_until_terminal")
            .nth(1)
            .and_then(|section| section.split("fn next_execution_token").next())
            .expect("session pump source");
        assert!(session_pump.matches("run_stage2_blocking(move ||").count() >= 3);
        let terminal_check = session_pump
            .split("let terminal = run_stage2_blocking(move || {")
            .nth(1)
            .and_then(|section| section.split(".await;").next())
            .expect("terminal check runs on a blocking worker");
        assert!(terminal_check.contains("terminal_runtime.session_is_terminal"));
        let release = session_pump
            .split("if let Err(error) = run_stage2_blocking(move || {")
            .nth(1)
            .and_then(|section| section.split(".await").next())
            .expect("claim release runs on a blocking worker");
        assert!(release.contains("release_runtime.release_execution_authority_after"));
        let terminal_requeue = session_pump
            .split("let _ = run_stage2_blocking(move || {")
            .nth(1)
            .and_then(|section| section.split(".await;").next())
            .expect("terminal requeue runs on a blocking worker");
        assert!(terminal_requeue.contains("terminal_runtime.schedule_until_terminal"));

        let guard = source
            .split("impl Drop for Stage2SessionPumpGuard")
            .nth(1)
            .and_then(|section| section.split("impl ResourceStage2DirectRuntime").next())
            .expect("session guard source");
        assert!(guard.contains("release_execution_authority_detached(authority)"));
        assert!(!guard.contains("release_execution_authority(&authority)"));
        assert!(!guard.contains("release_stage2_execution("));
    }

    #[test]
    fn failed_shutdown_routes_remain_retryable_without_removing_rebound_routes() {
        let shutdown = AtomicBool::new(true);
        let authority = |session: &str| Stage2WorkbenchAuthority {
            owner_id: "owner".to_owned(), session_id: session.to_owned(), sidecar_process_id: 7,
            route: LlmWorkbenchBackgroundHostRoute::synthetic_for_test(session),
        };
        let failed = authority("failed");
        let rebound = authority("new-session");
        let authorities = Mutex::new(BTreeMap::from([
            ("a".to_owned(), failed.clone()),
            ("b".to_owned(), authority("old-session")),
            ("c".to_owned(), authority("successful")),
        ]));
        let mut attempts = Vec::new();
        assert_eq!(revoke_stage2_authorities(&authorities, &shutdown, |_| true, |entry| {
            attempts.push(entry.session_id.clone());
            match entry.session_id.as_str() {
                "failed" => Err("synthetic.revoke_failed"),
                "old-session" => {
                    authorities.lock().unwrap().insert("b".to_owned(), rebound.clone());
                    Ok(())
                }
                _ => Ok(()),
            }
        }), Err("synthetic.revoke_failed"));
        assert_eq!(attempts.len(), 3, "one failure must not skip later cleanup");
        {
            let pending = authorities.lock().unwrap();
            assert!(pending.get("a") == Some(&failed));
            assert!(pending.get("b") == Some(&rebound));
            assert!(!pending.contains_key("c"));
        }
        revoke_stage2_authorities(&authorities, &shutdown,
            |entry| entry.session_id == "failed", |_| Ok(())).unwrap();
        let remaining = authorities.lock().unwrap();
        assert_eq!(remaining.len(), 1);
        assert!(remaining.get("b") == Some(&rebound));
    }

    #[test]
    fn shutdown_paths_detach_execution_claim_cleanup() {
        let source = include_str!("resource_stage2_direct_runtime.rs");
        for (name, section) in [
            (
                "abandon",
                source
                    .split("pub(crate) fn abandon_after_failure")
                    .nth(1)
                    .and_then(|section| section.split("fn enter_execution_gate").next()),
            ),
            (
                "shutdown",
                source
                    .split("pub(crate) fn shutdown")
                    .nth(1)
                    .and_then(|section| section.split("fn session_is_terminal").next()),
            ),
        ] {
            let section = section.expect(name);
            assert!(section.contains("self.release_execution_authority_detached(authority)"));
            assert!(!section.contains("self.release_execution_authority(&authority)"));
        }
    }

    #[test]
    fn workbench_retryability_preserves_transient_and_permanent_taxonomy() {
        for retryability in [Retryability::Automatic, Retryability::AfterCondition] {
            assert_eq!(
                stage2_workbench_domain_error_kind(retryability),
                Stage2DomainErrorKind::Gateway
            );
        }
        for retryability in [Retryability::Never, Retryability::Manual] {
            assert_eq!(
                stage2_workbench_domain_error_kind(retryability),
                Stage2DomainErrorKind::InvalidState
            );
        }
    }

    #[test]
    fn execution_heartbeat_is_shorter_than_the_durable_lease() {
        const { assert!(STAGE2_EXECUTION_HEARTBEAT_MS < STAGE2_EXECUTION_LEASE_MS) };
        const {
            assert!(
                STAGE2_EXECUTION_LEASE_MS
                    <= yichen_resource::stage2_storage::RESOURCE_STAGE2_EXECUTION_LEASE_MS_MAX
            )
        };
    }

    #[test]
    fn resident_capacity_is_scoped_per_owner_and_duplicate_renewals_keep_authority() {
        let pumps = BTreeSet::from([
            "owner-a:1".to_owned(),
            "owner-a:2".to_owned(),
            "owner-b:3".to_owned(),
        ]);
        assert_eq!(stage2_owner_active_pump_count(&pumps, "owner-a"), 2);
        assert_eq!(stage2_owner_active_pump_count(&pumps, "owner-b"), 1);
        assert_eq!(stage2_owner_available_slots(16), 0);
        assert_eq!(stage2_owner_available_slots(15), 1);

        let first = Stage2ExecutionAuthority {
            owner_id: "owner-a".to_owned(),
            session_id: 1,
            worker_id: "worker-1".to_owned(),
            execution_token: "token-1".to_owned(),
            execution_epoch: 7,
            lease_expires_at_unix_ms: 100,
            resume_attempt_count: 1,
        };
        let mut renewed = first.clone();
        renewed.lease_expires_at_unix_ms = 200;
        assert!(stage2_execution_authority_identity_matches(
            &first, &renewed
        ));
        renewed.execution_epoch += 1;
        assert!(!stage2_execution_authority_identity_matches(
            &first, &renewed
        ));
    }

    #[test]
    fn permanent_poison_is_isolated_while_claim_contention_is_not() {
        for error in [
            RUNTIME_STORAGE_INTEGRITY,
            RUNTIME_STATE_INVALID,
            RUNTIME_WORKBENCH_RUN_LOST,
            "resource.stage2.session_not_found",
        ] {
            assert!(stage2_pump_error_requires_isolation(error));
            assert!(!stage2_pump_error_is_retryable(error));
        }
        for error in [
            RUNTIME_SESSION_BUSY,
            RUNTIME_CLOCK_UNAVAILABLE,
            RUNTIME_GATE_UNAVAILABLE,
        ] {
            assert!(!stage2_pump_error_requires_isolation(error));
            assert!(stage2_pump_error_is_retryable(error));
        }
    }

    #[test]
    fn workbench_run_id_mismatch_is_a_permanent_protocol_error() {
        let error = stage2_submit_run_id_mismatch_error();
        assert_eq!(error.kind(), Stage2DomainErrorKind::InvalidState);
        assert_eq!(
            map_runtime_domain_error(&error),
            "resource.stage2.session_invalid_state"
        );
        assert!(stage2_pump_error_requires_isolation(
            map_runtime_domain_error(&error)
        ));
    }

    #[test]
    fn shutdown_fence_rejects_new_runtime_and_host_work() {
        let shutdown = AtomicBool::new(false);
        let active_operations = Arc::new((Mutex::new(0), Condvar::new()));
        assert!(stage2_runtime_accepts_work(&shutdown));
        let operation =
            begin_stage2_runtime_operation(&shutdown, &active_operations).expect("active work");
        shutdown.store(true, Ordering::Release);
        assert!(!stage2_runtime_accepts_work(&shutdown));
        assert_eq!(
            begin_stage2_runtime_operation(&shutdown, &active_operations).err(),
            Some(RUNTIME_SHUTDOWN)
        );
        drop(operation);
        assert_eq!(
            *active_operations
                .as_ref()
                .0
                .lock()
                .expect("active operation counter"),
            0
        );
    }
}
