use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::json;
use yichen_contracts::{
    BEICHEN_FRONTEND_EMBED_OPERATION, SIDECAR_MAX_FRAME_BYTES, SIDECAR_MAX_HOST_PAYLOAD_BYTES,
    SIDECAR_MAX_IN_FLIGHT, SIDECAR_MAX_RESULT_BYTES, SIDECAR_PROTOCOL_VERSION, SidecarCancel, SidecarFailure,
    SidecarHello, SidecarHelloAccepted,
    SidecarHostFailure, SidecarHostRequest, SidecarHostResult, SidecarInboundFrame,
    SidecarOutboundFrame, SidecarRequest, SidecarShutdown, SidecarStreamEvent,
    SidecarStreamEventKind, TraceContext,
};
use yichen_runtime::{
    DesiredProcessState, ExitCause, ExitObservation, ManagedProcessId, ManagedProcessSnapshot,
    ProcessHealth, ProcessPhase, ProcessSupervisorPort, RestartBudget, RestartDecision,
    RestartPolicy, StopReason,
};
use yichen_process_native::KillOnCloseJob;

mod private_control;
mod runtime_lifetime;
#[cfg(all(test, windows))]
mod ordinary_recovery_tests;
use private_control::{PRIVATE_CHANNEL_REQUEST_PREFIX, PRIVATE_FURNACE_REQUEST_PREFIX, PRIVATE_SEQUENCE_REQUEST_PREFIX, PriorityInput, PriorityPipe};
pub use private_control::{
    MANAGED_SIDECAR_CHANNEL_STATE_OPERATION, ManagedSidecarChannelStatePort,
    MANAGED_SIDECAR_FURNACE_EFFECT_ROUTE, MANAGED_SIDECAR_FURNACE_HOST_ROUTE, MANAGED_SIDECAR_FURNACE_PAYLOAD_BYTES,
    ManagedSidecarFurnaceError, ManagedSidecarFurnaceOperation, ManagedSidecarFurnacePort,
    ManagedSidecarSequenceError, ManagedSidecarSequenceGatePort, ManagedSidecarSequenceOperation, ManagedSidecarSequencePort,
};
use runtime_lifetime::RuntimeLifetime;
pub use runtime_lifetime::{
    ManagedSidecarEndedProof, ManagedSidecarInterruptedProof, ManagedSidecarRuntimeSubscription,
    ManagedSidecarRuntimeWitness,
};

const SESSION_TOKEN_BYTES: usize = 32;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(8);
const WORKBENCH_COLD_STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const HEALTH_TIMEOUT: Duration = Duration::from_secs(8);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
const HEALTH_INTERVAL: Duration = Duration::from_secs(5);
const BOOTSTRAP_HEALTH_SPACING: Duration = Duration::from_secs(1);
const BOOTSTRAP_HEALTH_SLICE: Duration = Duration::from_millis(150);
const BOOTSTRAP_HEALTH_ATTEMPTS_PER_ACK: u8 = 4;
const HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(50);
const STABLE_BUDGET_RESET: Duration = Duration::from_secs(30);
const DEFAULT_MISSED_HEARTBEAT_LIMIT: u32 = 1;
const BOOTSTRAP_CONTROL_MAX_OUTPUT_BYTES: u32 = 4_096;
const SHA256_HEX_LENGTH: usize = 64;
/// Reserved authenticated supervisor control operation. It is deliberately
/// constructed only by `ManagedSidecarManager`; generic request dispatch
/// rejects it. The typed payload is transport-independent so a dedicated pipe
/// can replace the current authenticated stdio carrier without changing the
/// bootstrap state machine.
pub const MANAGED_SIDECAR_BOOTSTRAP_CONTROL_OPERATION: &str = "system.bootstrap_control";
pub const MANAGED_SIDECAR_BOOTSTRAP_CONTROL_CONTRACT: &str = "managed-sidecar.bootstrap-control.v1";
pub const MANAGED_SIDECAR_REPAIR_CHANNEL_CONTROL_OPERATION: &str = "system.repair_channel_control";
const PRIVATE_SYSTEM_REQUEST_MAX_PAYLOAD_BYTES: usize = 16 * 1024;
pub const MANAGED_SIDECAR_CHANNEL_OWNER_ROUTE: &str = "beichen-native-channel-authority";
const SEQUENCE_MCP_AUTHORITY_ROUTE: &str = "beichen-workbench-sequence-mcp-authority";
const SHARED_CHANNEL_FENCE_OPERATION: &str = "beichen.channels.fence";
const SHARED_CHANNEL_FENCE_REQUEST_PREFIX: &str = "private-beichen-channel-fence-";
/// Hard upper bound for a synchronous sidecar dispatch, including Workbench
/// run submission. The agent's own execution budget begins behind this API and
/// therefore cannot extend the dispatch window.
pub const MANAGED_SIDECAR_REQUEST_TIMEOUT: Duration = Duration::from_secs(180);
const REQUEST_TIMEOUT: Duration = MANAGED_SIDECAR_REQUEST_TIMEOUT;
const REQUEST_POLL_INTERVAL: Duration = Duration::from_millis(100);
const MIN_REQUEST_DISPATCH_BUDGET: Duration = REQUEST_POLL_INTERVAL;
const CANCEL_RESPONSE_TIMEOUT: Duration = Duration::from_secs(2);
const BEICHEN_BACKGROUND_REQUEST_PREFIX: &str = "private-beichen-background-";
const BEICHEN_BACKGROUND_REQUEST_BUSY: &str = "beichen.background_request_busy";
const BEICHEN_BACKGROUND_DRAIN_LIMIT: usize = 32;
const BEICHEN_REVALIDATION_HEALTH_PREFIX: &str = "private-beichen-recheck-";
const BEICHEN_MAX_DRAINED_REQUEST_IDS: usize = 256;
const BEICHEN_ORDINARY_SLOTS_EXHAUSTED: &str = "beichen.ordinary_request_slots_exhausted";
const BEICHEN_ORDINARY_STALL_CHECKS: u8 = 3;
const MAX_DIAGNOSTIC_STDERR_BYTES: usize = 16 * 1024;
const MAX_DIAGNOSTIC_FAILURE_HISTORY: usize = 8;
const MAX_DEFERRED_OUTPUT_FRAMES: usize = 4_096;
const MAX_BACKGROUND_HOST_REQUEST_ROUTES: usize = 1_024;
const HOST_GATEWAY_UNAVAILABLE_CODE: &str = "sidecar.host_gateway_unavailable";
const HOST_RESPONSE_TOO_LARGE_CODE: &str = "sidecar.host_response_too_large";
const HOST_GATEWAY_FAILED_CODE: &str = "sidecar.host_gateway_failed";
const HOST_GATEWAY_PANICKED_CODE: &str = "sidecar.host_gateway_panicked";
const TEST_CAPTURE_SESSION_ENVIRONMENT: &str = "YICHEN_TEST_CAPTURE_SESSION";
const TEST_CAPTURE_DEADLINE_ENVIRONMENT: &str = "YICHEN_TEST_CAPTURE_DEADLINE_UNIX_MS";
const TEST_CAPTURE_MAX_FUTURE_MS: u64 = 60 * 60 * 1_000;
fn migration_library_output_budget(operation: &str) -> Option<u32> {
    match operation {
        "beichen.xingshi.migration.library_capture"
        | "beichen.xingshi.migration.library_capture.status" => Some(65_536),
        // The payload budget is below the unchanged frame ceiling. Only this
        // fixed trusted operation carries complete passive M01/plan results.
        "beichen.xingshi.migration.target" => Some(SIDECAR_MAX_RESULT_BYTES as u32 - 4_096),
        _ => None,
    }
}

fn conversation_session_operation(operation: &str) -> bool {
    matches!(operation,
        "conversation.session_list" | "conversation.session_create" | "conversation.session_rename"
        | "conversation.session_close" | "conversation.session_admit" | "conversation.session_attachment_admit"
        | "conversation.session_citations"
        | "framework.session.list" | "framework.session.create"
        | "framework.session.rename" | "framework.session.close")
}

fn channel_owner_operation(operation: &str) -> bool {
    matches!(operation, "beichen.channels.fence" | "beichen.channels.snapshot" | "beichen.channels.apply"
        | "beichen.channels.test" | "beichen.search.channels.snapshot" | "beichen.search.channels.apply")
}

fn beichen_background_operation(operation: &str) -> bool {
    matches!(
        operation,
        "framework.responses.claim"
            | "framework.responses.settle"
            | "framework.pdi.responses.claim"
            | "framework.pdi.responses.settle"
            | "framework.data_chart.maintain"
            | "framework.media_retention.read"
            | "framework.settings.read"
            | "xingshi.formal.binding"
            | "xingshi.formal.time.resolve"
            | "xingshi.formal.time.lock"
            | "xingshi.formal.time.recover_from_history"
            | "xingshi.formal.health.update"
            | "beichen.xingshi.notice"
    )
}

/// Exact safe operation names for ordinary-request diagnostics, not a dispatch policy.
pub fn beichen_ordinary_diagnostic_operation_allowed(operation: &str) -> bool {
    matches!(operation,
        "settings.prompt.read" | "settings.notebook.read" | "settings.work_mode.read"
            | "settings.sequence.monitoring.read" | "framework.live_poll"
    )
}

fn beichen_private_response_id(id: &str) -> bool {
    id.starts_with(BEICHEN_BACKGROUND_REQUEST_PREFIX)
        || id.starts_with(BEICHEN_REVALIDATION_HEALTH_PREFIX)
}

fn beichen_preserves_durable_feedback_route(operation: &str, id: &str) -> bool {
    // These exact host-owned feedback routes carry their own TTL and scope.
    // Losing the submit receipt does not revoke an already-admitted delivery.
    id.starts_with("workbench-terminal-")
        && matches!(operation, "beichen.workbench.terminal" | "beichen.workbench.submission_rejected")
}

fn shared_service_host_request(request: &SidecarHostRequest) -> bool {
    matches!((request.parent_request_id.as_str(), request.operation.as_str()),
        (SEQUENCE_MCP_AUTHORITY_ROUTE, "host.workbench.sequence.mcp_gate")
            | ("beichen-sequence-edit-authority", "beichen.host.sequence_edit.issuer"))
}

const CONVERSATION_NATIVE_INVOKE: &str = "host.conversation.invoke";
const CONVERSATION_SCHEDULE_POLL: &str = "host.conversation.schedule_poll";
const CONVERSATION_SCHEDULE_AUTHORIZE: &str = "conversation.framework.schedule.authorize";
const CONVERSATION_SCHEDULE_EFFECT_ROUTE: &str = "conversation-framework-schedule-effect";
const CONVERSATION_SCHEDULE_EFFECT_CURRENT: &str = "conversation.framework.schedule.effect.current";
const PRIVATE_SCHEDULE_REQUEST_PREFIX: &str = "schedule-poll-";
const BEICHEN_CONVERSATION_CONTROL: &str = "host.conversation.beichen_control";
const BEICHEN_CONVERSATION_CONTROL_CURRENT: &str = "conversation.framework.beichen_control.current";
const PRIVATE_BEICHEN_CONTROL_PREFIX: &str = "beichen-control-";
const PROJECT_SKILL_FILES: &str = "conversation.framework.project.plugin.skill_files";
const PROJECT_SKILL_CURRENT: &str = "conversation.framework.project_skill.current";
const PRIVATE_PROJECT_SKILL_PREFIX: &str = "project-skill-files-";

fn conversation_schedule_reserved_operation(operation: &str, payload: &serde_json::Value) -> bool {
    let reserved = |operation| matches!(
        operation,
        CONVERSATION_SCHEDULE_POLL | CONVERSATION_SCHEDULE_AUTHORIZE | CONVERSATION_SCHEDULE_EFFECT_CURRENT
            | BEICHEN_CONVERSATION_CONTROL | BEICHEN_CONVERSATION_CONTROL_CURRENT | PROJECT_SKILL_FILES | PROJECT_SKILL_CURRENT
    );
    reserved(operation) || (operation == CONVERSATION_NATIVE_INVOKE
        && payload.get("operation").and_then(serde_json::Value::as_str).is_some_and(reserved))
}

const RESTART_POLICY: RestartPolicy = RestartPolicy {
    max_attempts: 3,
    window_ms: 60_000,
    initial_backoff_ms: 250,
    max_backoff_ms: 5_000,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedSidecarBootstrapMode {
    LegacyRuntimeReady,
    AuthenticatedRuntimeLoading,
    SupervisedCoreReady,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManagedSidecarSupervisionPolicy {
    core_startup_timeout: Duration,
    health_timeout: Duration,
    shutdown_timeout: Duration,
    heartbeat_interval: Duration,
    missed_heartbeat_limit: u32,
    stall_lease: Duration,
    stall_probe: Duration,
    cancellation_grace: Duration,
}

impl ManagedSidecarSupervisionPolicy {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        core_startup_timeout: Duration,
        health_timeout: Duration,
        shutdown_timeout: Duration,
        heartbeat_interval: Duration,
        missed_heartbeat_limit: u32,
        stall_lease: Duration,
        stall_probe: Duration,
        cancellation_grace: Duration,
    ) -> Result<Self, ManagedSidecarError> {
        if core_startup_timeout.is_zero()
            || health_timeout.is_zero()
            || shutdown_timeout.is_zero()
            || heartbeat_interval.is_zero()
            || missed_heartbeat_limit == 0
            || stall_lease.is_zero()
            || stall_probe.is_zero()
            || cancellation_grace.is_zero()
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::InvalidProfile,
            ));
        }
        Ok(Self {
            core_startup_timeout,
            health_timeout,
            shutdown_timeout,
            heartbeat_interval,
            missed_heartbeat_limit,
            stall_lease,
            stall_probe,
            cancellation_grace,
        })
    }

    #[must_use]
    pub const fn core_startup_timeout(self) -> Duration {
        self.core_startup_timeout
    }

    #[must_use]
    pub const fn health_timeout(self) -> Duration {
        self.health_timeout
    }

    #[must_use]
    pub const fn shutdown_timeout(self) -> Duration {
        self.shutdown_timeout
    }

    #[must_use]
    pub const fn heartbeat_interval(self) -> Duration {
        self.heartbeat_interval
    }

    #[must_use]
    pub const fn missed_heartbeat_limit(self) -> u32 {
        self.missed_heartbeat_limit
    }

    #[must_use]
    pub const fn stall_lease(self) -> Duration {
        self.stall_lease
    }

    #[must_use]
    pub const fn stall_probe(self) -> Duration {
        self.stall_probe
    }

    #[must_use]
    pub const fn cancellation_grace(self) -> Duration {
        self.cancellation_grace
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedSidecarReadiness {
    Stopped,
    Starting,
    CoreReady,
    Loading,
    AwaitingEffectsGrant,
    Activating,
    RuntimeReady,
    Failed,
    Stopping,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedSidecarStallState {
    NotApplicable,
    Monitoring,
    Probe,
    CancellationRequested,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedSidecarHealthSnapshot {
    pub observed_at_unix_ms: u64,
    pub worker_generation: u64,
    pub status: String,
    pub protocol: String,
    pub bootstrap_contract: Option<String>,
    pub worker_mode: Option<String>,
    pub runtime_state: Option<String>,
    pub data_generation: Option<String>,
    pub stage: Option<String>,
    pub progress_sequence: Option<u64>,
    pub incident_id: Option<String>,
    pub diagnostic_code: Option<String>,
    pub shared_services_ready: bool,
    pub payload: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedSidecarSupervisionSnapshot {
    pub readiness: ManagedSidecarReadiness,
    pub stall_state: ManagedSidecarStallState,
    pub worker_generation: u64,
    pub data_generation: Option<String>,
    pub consecutive_health_failures: u32,
    pub last_health_observed_at_unix_ms: Option<u64>,
    pub last_progress_observed_at_unix_ms: Option<u64>,
    pub progress_sequence: Option<u64>,
    pub stage: Option<String>,
    pub control_in_flight: Option<String>,
    pub process_tree_contained: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedSidecarBootstrapControlAck {
    pub command: String,
    pub worker_generation: u64,
    pub runtime_state: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedSidecarProfile {
    process_id: ManagedProcessId,
    session_token_environment: String,
    bootstrap_protocol: String,
    diagnostic_namespace: String,
    bootstrap_mode: ManagedSidecarBootstrapMode,
    bootstrap_contract: Option<String>,
    supervision_policy: Option<ManagedSidecarSupervisionPolicy>,
    legacy_authentication_timeout: Option<Duration>,
    legacy_startup_retry_limit: Option<u32>,
    runtime_initialization_timeout: Option<Duration>,
}

impl ManagedSidecarProfile {
    pub fn new(
        process_id: impl Into<String>,
        session_token_environment: impl Into<String>,
        bootstrap_protocol: impl Into<String>,
        diagnostic_namespace: impl Into<String>,
    ) -> Result<Self, ManagedSidecarError> {
        let process_id = ManagedProcessId::new(process_id)
            .map_err(|_| ManagedSidecarError::new(ManagedSidecarErrorKind::InvalidProfile))?;
        let session_token_environment = session_token_environment.into();
        let bootstrap_protocol = bootstrap_protocol.into();
        let diagnostic_namespace = diagnostic_namespace.into();
        if !valid_environment_name(&session_token_environment)
            || !valid_bootstrap_protocol(&bootstrap_protocol)
            || !valid_diagnostic_namespace(&diagnostic_namespace)
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::InvalidProfile,
            ));
        }
        Ok(Self {
            process_id,
            session_token_environment,
            bootstrap_protocol,
            diagnostic_namespace,
            bootstrap_mode: ManagedSidecarBootstrapMode::LegacyRuntimeReady,
            bootstrap_contract: None,
            supervision_policy: None,
            legacy_authentication_timeout: None,
            legacy_startup_retry_limit: None,
            runtime_initialization_timeout: None,
        })
    }

    /// Sets only the legacy hello wait, without changing readiness or health deadlines.
    pub fn with_legacy_authentication_timeout(
        mut self,
        timeout: Duration,
    ) -> Result<Self, ManagedSidecarError> {
        if timeout.is_zero()
            || self.bootstrap_mode != ManagedSidecarBootstrapMode::LegacyRuntimeReady
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::InvalidProfile,
            ));
        }
        self.legacy_authentication_timeout = Some(timeout);
        Ok(self)
    }

    /// Caps automatic retries before complete legacy readiness, independently of the time window.
    pub fn with_legacy_startup_retry_limit(
        mut self,
        max_retries: u32,
    ) -> Result<Self, ManagedSidecarError> {
        if max_retries == 0
            || self.bootstrap_mode != ManagedSidecarBootstrapMode::LegacyRuntimeReady
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::InvalidProfile,
            ));
        }
        self.legacy_startup_retry_limit = Some(max_retries);
        Ok(self)
    }

    pub fn with_supervised_bootstrap(
        mut self,
        bootstrap_contract: impl Into<String>,
        policy: ManagedSidecarSupervisionPolicy,
    ) -> Result<Self, ManagedSidecarError> {
        let bootstrap_contract = bootstrap_contract.into();
        if !valid_bootstrap_protocol(&bootstrap_contract)
            || self.legacy_authentication_timeout.is_some()
            || self.legacy_startup_retry_limit.is_some()
            || self.runtime_initialization_timeout.is_some()
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::InvalidProfile,
            ));
        }
        self.bootstrap_mode = ManagedSidecarBootstrapMode::SupervisedCoreReady;
        self.bootstrap_contract = Some(bootstrap_contract);
        self.supervision_policy = Some(policy);
        Ok(self)
    }

    /// Authenticate and serve health before runtime assembly, without effects grants.
    /// The deadline covers the whole initialization and is never renewed by health.
    pub fn with_staged_runtime_startup(
        mut self,
        initialization_timeout: Duration,
    ) -> Result<Self, ManagedSidecarError> {
        if initialization_timeout.is_zero()
            || self.bootstrap_mode != ManagedSidecarBootstrapMode::LegacyRuntimeReady
            || self.legacy_authentication_timeout.is_some()
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::InvalidProfile,
            ));
        }
        self.bootstrap_mode = ManagedSidecarBootstrapMode::AuthenticatedRuntimeLoading;
        self.runtime_initialization_timeout = Some(initialization_timeout);
        Ok(self)
    }

    #[must_use]
    pub fn process_id(&self) -> &ManagedProcessId {
        &self.process_id
    }

    #[must_use]
    pub fn session_token_environment(&self) -> &str {
        &self.session_token_environment
    }

    #[must_use]
    pub fn bootstrap_protocol(&self) -> &str {
        &self.bootstrap_protocol
    }

    #[must_use]
    pub fn diagnostic_namespace(&self) -> &str {
        &self.diagnostic_namespace
    }

    #[must_use]
    pub const fn bootstrap_mode(&self) -> ManagedSidecarBootstrapMode {
        self.bootstrap_mode
    }

    #[must_use]
    pub fn bootstrap_contract(&self) -> Option<&str> {
        self.bootstrap_contract.as_deref()
    }

    #[must_use]
    pub const fn supervision_policy(&self) -> Option<ManagedSidecarSupervisionPolicy> {
        self.supervision_policy
    }

    fn startup_timeout(&self) -> Duration {
        self.supervision_policy
            .map_or(STARTUP_TIMEOUT, |policy| policy.core_startup_timeout())
    }

    fn workbench_cold_startup_timeout(&self) -> Option<Duration> {
        if self.process_id.as_str() != "llm.workbench.sidecar"
            || self.bootstrap_mode != ManagedSidecarBootstrapMode::AuthenticatedRuntimeLoading
        {
            return None;
        }
        self.runtime_initialization_timeout
            .map(|initialization| WORKBENCH_COLD_STARTUP_TIMEOUT.min(initialization))
    }

    fn health_timeout(&self) -> Duration {
        self.supervision_policy
            .map_or(HEALTH_TIMEOUT, |policy| policy.health_timeout())
    }

    fn shutdown_timeout(&self) -> Duration {
        self.supervision_policy
            .map_or(SHUTDOWN_TIMEOUT, |policy| policy.shutdown_timeout())
    }

    fn heartbeat_interval(&self) -> Duration {
        self.supervision_policy
            .map_or(HEALTH_INTERVAL, |policy| policy.heartbeat_interval())
    }

    fn missed_heartbeat_limit(&self) -> u32 {
        self.supervision_policy
            .map_or(DEFAULT_MISSED_HEARTBEAT_LIMIT, |policy| {
                policy.missed_heartbeat_limit()
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedSidecarConfig {
    profile: ManagedSidecarProfile,
    executable: PathBuf,
    resource_root: PathBuf,
    data_root: PathBuf,
    startup_options: Vec<(String, OsString)>,
    channel_state_control: bool,
    external_sequence_control: bool,
    workbench_sequence_gate: bool,
    furnace_control: bool,
}

impl ManagedSidecarConfig {
    fn is_normal_beichen(&self) -> bool {
        self.profile.process_id().as_str() == "beichen.sidecar"
            && self.profile.bootstrap_mode() == ManagedSidecarBootstrapMode::SupervisedCoreReady
            && self
                .startup_options
                .iter()
                .find(|(name, _)| name == "--worker-mode")
                .is_none_or(|(_, mode)| mode == "normal")
    }

    pub fn new(
        profile: ManagedSidecarProfile,
        executable: impl Into<PathBuf>,
        resource_root: impl Into<PathBuf>,
        data_root: impl Into<PathBuf>,
    ) -> Result<Self, ManagedSidecarError> {
        let executable = normalize_existing_file(&executable.into())?;
        let resource_root = normalize_existing_directory(&resource_root.into())?;
        let data_root = data_root.into();
        let data_root = match profile.bootstrap_mode() {
            ManagedSidecarBootstrapMode::LegacyRuntimeReady
            | ManagedSidecarBootstrapMode::AuthenticatedRuntimeLoading => {
                normalize_writable_directory(&data_root)?
            }
            ManagedSidecarBootstrapMode::SupervisedCoreReady => {
                normalize_deferred_directory(&data_root)?
            }
        };
        let executable_root = executable
            .parent()
            .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::InvalidPath))?;
        if resource_root.parent() != Some(executable_root)
            || resource_root.file_name().and_then(|name| name.to_str()) != Some("_internal")
            || overlaps(&data_root, &resource_root)
            || overlaps(&data_root, executable_root)
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::InvalidPath,
            ));
        }
        Ok(Self {
            profile,
            executable,
            resource_root,
            data_root,
            startup_options: Vec::new(),
            channel_state_control: false,
            external_sequence_control: false,
            workbench_sequence_gate: false,
            furnace_control: false,
        })
    }

    /// Enables the native private lane and requires independently owned containment.
    #[must_use]
    pub fn with_channel_state_control(mut self) -> Self {
        self.channel_state_control = true;
        self
    }

    pub fn with_external_sequence_control(mut self) -> Result<Self, ManagedSidecarError> {
        if self.profile.process_id().as_str() != "beichen.sidecar"
            || self.profile.bootstrap_mode() != ManagedSidecarBootstrapMode::SupervisedCoreReady
        {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation));
        }
        self.external_sequence_control = true;
        Ok(self)
    }

    pub fn with_workbench_sequence_gate(mut self) -> Result<Self, ManagedSidecarError> {
        if self.profile.process_id().as_str() != "llm.workbench.sidecar"
            || self.profile.bootstrap_mode() != ManagedSidecarBootstrapMode::AuthenticatedRuntimeLoading
        {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation));
        }
        self.workbench_sequence_gate = true;
        Ok(self)
    }

    pub fn with_furnace_control(mut self) -> Result<Self, ManagedSidecarError> {
        if !matches!((self.profile.process_id().as_str(), self.profile.bootstrap_mode()),
            ("beichen.sidecar", ManagedSidecarBootstrapMode::SupervisedCoreReady)
            | ("llm.workbench.sidecar", ManagedSidecarBootstrapMode::AuthenticatedRuntimeLoading))
        {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation));
        }
        self.furnace_control = true;
        Ok(self)
    }

    pub fn with_startup_option(
        mut self,
        name: impl Into<String>,
        value: impl Into<OsString>,
    ) -> Result<Self, ManagedSidecarError> {
        let name = name.into();
        let value = value.into();
        let reserved = [
            "--stdio",
            "--staged-stdio",
            "--supervised-stdio",
            "--data-root",
            "--resource-root",
            "--bootstrap-protocol",
            "--bootstrap-contract",
            "--bootstrap-control-contract",
            "--bootstrap-control-operation",
            "--bootstrap-worker-generation",
        ];
        if !valid_option_name(&name)
            || reserved.contains(&name.as_str())
            || value.is_empty()
            || self
                .startup_options
                .iter()
                .any(|(current, _)| current == &name)
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::InvalidStartupArgument,
            ));
        }
        self.startup_options.push((name, value));
        Ok(self)
    }

    #[must_use]
    pub fn profile(&self) -> &ManagedSidecarProfile {
        &self.profile
    }

    #[must_use]
    pub fn executable(&self) -> &Path {
        &self.executable
    }

    #[must_use]
    pub fn resource_root(&self) -> &Path {
        &self.resource_root
    }

    #[must_use]
    pub fn data_root(&self) -> &Path {
        &self.data_root
    }

    /// Reads a startup option without changing the launch configuration.
    ///
    /// Returns `None` if the option is absent or its value is not valid UTF-8.
    #[must_use]
    pub fn startup_option_value(&self, name: &str) -> Option<&str> {
        self.startup_options
            .iter()
            .rev()
            .find_map(|(option, value)| {
                (option == name)
                    .then_some(value)
                    .and_then(|value| value.to_str())
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedSidecarHealth {
    CoreHealthy,
    Healthy,
    Unavailable,
}

impl ManagedSidecarHealth {
    #[must_use]
    pub const fn is_available(self) -> bool {
        matches!(self, Self::CoreHealthy | Self::Healthy)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedSidecarStartOutcome {
    CoreStarted,
    Started,
    AlreadyRunning,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedSidecarStopOutcome {
    Stopped,
    Forced,
    AlreadyStopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedSidecarMaintenanceOutcome {
    NoAction,
    StallProbeRequired,
    LoadingCancellationRequested,
    WorkerIsolated,
    RestartScheduled,
    Restarted,
    RestartExhausted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedSidecarStreamEvent {
    pub sequence: u32,
    pub event: SidecarStreamEventKind,
    pub payload: serde_json::Value,
}

enum SidecarInput {
    Direct(ChildStdin),
    Priority(PriorityInput),
    Closing(Option<JoinHandle<()>>),
}

impl SidecarInput {
    fn shutdown_before(&mut self, deadline: Instant) -> Result<(), ManagedSidecarError> {
        if Instant::now() >= deadline {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ProtocolTimedOut));
        }
        let frame = SidecarInboundFrame::Shutdown(SidecarShutdown {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
        });
        match self {
            Self::Priority(input) => return input.write_shutdown_before(&frame, deadline),
            Self::Closing(_) => {
                return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ProtocolDisconnected));
            }
            Self::Direct(_) => {}
        }
        let mut input = std::mem::replace(self, Self::Closing(None));
        let (sent, received) = mpsc::sync_channel(1);
        let writer = thread::Builder::new()
            .name("sidecar-shutdown-stdin".into())
            .spawn(move || {
                if Instant::now() < deadline {
                    let _ = sent.try_send(write_frame(&mut input, &frame));
                }
            })
            .map_err(|error| ManagedSidecarError::io(ManagedSidecarErrorKind::ShutdownFailed, error))?;
        *self = Self::Closing(Some(writer));
        received.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| ManagedSidecarError::new(match error {
                RecvTimeoutError::Timeout => ManagedSidecarErrorKind::ProtocolTimedOut,
                RecvTimeoutError::Disconnected => ManagedSidecarErrorKind::ProtocolDisconnected,
            }))?
    }

    fn retire(&mut self) -> Option<JoinHandle<()>> {
        match std::mem::replace(self, Self::Closing(None)) {
            Self::Direct(_) => None,
            Self::Priority(mut input) => input.retire(),
            Self::Closing(writer) => writer,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestPolicy {
    Ordinary,
    RepairChannel,
    BeichenBackground,
}

enum BeichenBackgroundSlot {
    Disabled,
    Idle,
    Unresolved(String),
}

impl BeichenBackgroundSlot {
    fn finish(&mut self, request_id: &str) {
        if matches!(self, Self::Unresolved(id) if id.as_str() == request_id) {
            *self = Self::Idle;
        }
    }

    fn discard_stale_reply(
        &mut self,
        frame: &SidecarOutboundFrame,
        waiting_for: Option<&str>,
    ) -> bool {
        if matches!(self, Self::Disabled) {
            return false;
        }
        let Some((id, terminal)) = response_frame_id(frame) else { return false; };
        if !id.starts_with(BEICHEN_BACKGROUND_REQUEST_PREFIX) || waiting_for == Some(id) {
            return false;
        }
        if terminal {
            self.finish(id);
        }
        // Wire IDs cannot be reused, so the reserved namespace also drains
        // post-terminal stragglers without keeping an unbounded tombstone list.
        true
    }
}

fn response_frame_id(frame: &SidecarOutboundFrame) -> Option<(&str, bool)> {
    match frame {
        SidecarOutboundFrame::Event(event) => Some((&event.request_id, false)),
        SidecarOutboundFrame::Result(result) => Some((&result.request_id, true)),
        SidecarOutboundFrame::Failure(failure) => Some((failure.request_id.as_deref()?, true)),
        SidecarOutboundFrame::CancelAccepted(cancel) => Some((&cancel.request_id, false)),
        _ => None,
    }
}

#[derive(Default)]
struct BeichenOrdinaryRecovery {
    unresolved: HashSet<String>,
    drained: VecDeque<String>,
    revalidation: Option<BeichenOrdinaryRevalidation>,
    protocol_failure: Option<ManagedSidecarErrorKind>,
    consecutive_saturated_checks: u8,
}

impl BeichenOrdinaryRecovery {
    fn contains(&self, id: &str) -> bool {
        self.unresolved.contains(id) || self.drained.iter().any(|retired| retired == id)
    }

    fn saturated(&self) -> bool {
        self.unresolved.len() >= usize::from(SIDECAR_MAX_IN_FLIGHT)
    }

    fn discard_late_reply(&mut self, frame: &SidecarOutboundFrame) -> bool {
        let Some((id, terminal)) = response_frame_id(frame) else { return false; };
        if self.unresolved.contains(id) {
            if terminal {
                self.unresolved.remove(id);
                self.consecutive_saturated_checks = 0;
                if self.drained.len() == BEICHEN_MAX_DRAINED_REQUEST_IDS {
                    self.drained.pop_front();
                }
                self.drained.push_back(id.to_owned());
            }
            return true;
        }
        self.drained.iter().any(|retired| retired == id)
    }
}

struct BeichenOrdinaryRevalidation {
    next_at: Instant,
    diagnostic_observer: Option<ManagedSidecarDiagnosticObserver>,
    request_sequence: u64,
    operation_class: &'static str,
    request_started_at: Instant,
}

impl BeichenOrdinaryRevalidation {
    fn observe(&self, generation: u64, error: Option<ManagedSidecarErrorKind>) {
        ManagedSidecarManager::emit_request_diagnostic(
            self.diagnostic_observer.as_ref(), generation, self.request_sequence, self.operation_class,
            "ordinary_revalidation_finished", elapsed_millis(self.request_started_at),
            Some(if error.is_some() { "failed" } else { "succeeded" }), error, None,
        );
    }
}

fn discard_stale_beichen_frame(
    background: &mut BeichenBackgroundSlot,
    ordinary: &mut BeichenOrdinaryRecovery,
    frame: &SidecarOutboundFrame,
    active_private_id: Option<&str>,
) -> bool {
    if matches!(background, BeichenBackgroundSlot::Disabled) {
        return false;
    }
    background.discard_stale_reply(frame, active_private_id)
        || ordinary.discard_late_reply(frame)
        || response_frame_id(frame).is_some_and(|(id, _)| {
            id.starts_with(BEICHEN_REVALIDATION_HEALTH_PREFIX) && active_private_id != Some(id)
        })
}

struct RunningSidecar {
    _job: Option<KillOnCloseJob>,
    child: Child,
    input: SidecarInput,
    output: Receiver<Result<SidecarOutboundFrame, ManagedSidecarErrorKind>>,
    deferred_output: VecDeque<Result<SidecarOutboundFrame, ManagedSidecarErrorKind>>,
    library_requests: HashSet<String>,
    retired_library_requests: HashSet<String>,
    beichen_background: BeichenBackgroundSlot,
    beichen_ordinary_recovery: BeichenOrdinaryRecovery,
    stderr: Arc<Mutex<BoundedStderr>>,
    stderr_reader: Option<JoinHandle<()>>,
    last_health_check: Instant,
    termination_requested: bool,
}

struct PendingStartupChild {
    _job: Option<KillOnCloseJob>,
    child: Child,
    failure_cause: ExitCause,
    diagnostic_suffix: &'static str,
}

enum ChildTerminationOutcome {
    Exited {
        status: std::process::ExitStatus,
        terminated: bool,
    },
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HealthPoll {
    Heartbeat,
    BootstrapProgress,
    BeichenOrdinaryRevalidation,
}

#[derive(Clone, Debug)]
struct BootstrapHealthPolls {
    worker_generation: u64,
    readiness: ManagedSidecarReadiness,
    next_at: Instant,
    remaining: u8,
}

#[derive(Clone, Debug)]
struct SupervisionTracker {
    readiness: ManagedSidecarReadiness,
    stall_state: ManagedSidecarStallState,
    data_generation: Option<String>,
    consecutive_health_failures: u32,
    last_health_observed_at_unix_ms: Option<u64>,
    last_progress_observed_at_unix_ms: Option<u64>,
    progress_sequence: Option<u64>,
    progress_changed_at: Option<Instant>,
    stage: Option<String>,
    control_in_flight: Option<BootstrapControlInFlight>,
    stall_probe_started_at: Option<Instant>,
    cancellation_requested_at: Option<Instant>,
    initialization_started_at: Option<Instant>,
    bootstrap_health_polls: Option<BootstrapHealthPolls>,
    pending_bootstrap_health: Option<String>,
}

impl Default for SupervisionTracker {
    fn default() -> Self {
        Self {
            readiness: ManagedSidecarReadiness::Stopped,
            stall_state: ManagedSidecarStallState::NotApplicable,
            data_generation: None,
            consecutive_health_failures: 0,
            last_health_observed_at_unix_ms: None,
            last_progress_observed_at_unix_ms: None,
            progress_sequence: None,
            progress_changed_at: None,
            stage: None,
            control_in_flight: None,
            stall_probe_started_at: None,
            cancellation_requested_at: None,
            initialization_started_at: None,
            bootstrap_health_polls: None,
            pending_bootstrap_health: None,
        }
    }
}

#[derive(Clone, Debug)]
enum BootstrapControlInFlight {
    BeginLoad { data_generation: String },
    GrantEffects,
    CancelLoading,
}

impl BootstrapControlInFlight {
    const fn command(&self) -> &'static str {
        match self {
            Self::BeginLoad { .. } => "begin_load",
            Self::GrantEffects => "grant_effects",
            Self::CancelLoading => "cancel_loading",
        }
    }
}

type BackgroundHostRequestHandler =
    Arc<dyn Fn(&SidecarHostRequest) -> Result<serde_json::Value, String> + Send + Sync + 'static>;

#[derive(Default)]
struct BackgroundHostRequestRoutes {
    handlers: HashMap<String, BackgroundHostRequestHandler>,
    asynchronous: HashSet<String>,
    pending: Mutex<Vec<PendingHostResponse>>,
    wakeup: Option<mpsc::SyncSender<()>>,
}

struct PendingHostResponse {
    parent_id: String,
    start_fence: Arc<AtomicBool>,
    response: Receiver<SidecarInboundFrame>,
}

impl BackgroundHostRequestRoutes {
    fn register(
        &mut self,
        parent_request_id: String,
        handler: BackgroundHostRequestHandler,
    ) -> Result<(), ManagedSidecarError> {
        if !valid_host_request_parent_id(&parent_request_id) {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::InvalidHostRequestRoute,
            ));
        }
        if self.handlers.contains_key(&parent_request_id) {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::HostRequestRouteAlreadyRegistered,
            ));
        }
        if self.handlers.len() >= MAX_BACKGROUND_HOST_REQUEST_ROUTES {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::HostRequestRouteLimitExceeded,
            ));
        }
        self.handlers.insert(parent_request_id, handler);
        Ok(())
    }

    fn unregister(&mut self, parent_request_id: &str) -> bool {
        self.asynchronous.remove(parent_request_id);
        self.handlers.remove(parent_request_id).is_some()
    }

    fn retire_parent(&mut self, parent_request_id: &str) {
        self.unregister(parent_request_id);
        self.pending
            .get_mut()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|pending| {
                if pending.parent_id != parent_request_id {
                    return true;
                }
                // An already started handler may have effects. Do not start
                // queued work or deliver a retained response after revocation.
                pending.start_fence.store(true, Ordering::Release);
                false
            });
    }

    fn clear(&mut self) {
        self.handlers.clear();
        self.asynchronous.clear();
        let pending = self.pending.get_mut().unwrap_or_else(|error| error.into_inner());
        for exchange in pending.drain(..) {
            exchange.start_fence.store(true, Ordering::Release);
        }
    }

    fn can_dispatch_without_sync(&self, request: &SidecarHostRequest) -> bool {
        self.asynchronous.contains(&request.parent_request_id)
            || !self.handlers.contains_key(&request.parent_request_id)
    }

    fn dispatch(&self, request: &SidecarHostRequest) -> Option<HostRequestDispatch> {
        if self.asynchronous.contains(&request.parent_request_id) {
            let mut pending = self
                .pending
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if pending.len() >= 16 {
                return Some(host_response_frame(
                    request,
                    Err(HOST_GATEWAY_FAILED_CODE.to_owned()),
                ));
            }
            let handler = Arc::clone(self.handlers.get(&request.parent_request_id)?);
            let owned_request = request.clone();
            let (sender, receiver) = mpsc::channel();
            let wakeup = self.wakeup.clone();
            let start_fence = Arc::new(AtomicBool::new(false));
            let handler_fence = Arc::clone(&start_fence);
            match thread::Builder::new()
                .name("yichen-conversation-host".to_owned())
                .spawn(move || {
                    if handler_fence.swap(true, Ordering::AcqRel) {
                        return;
                    }
                    let result = invoke_host_request_handler(|| handler(&owned_request));
                    if sender.send(host_response_frame(&owned_request, result).frame).is_ok()
                        && let Some(wakeup) = wakeup
                    {
                        let _ = wakeup.try_send(());
                    }
                }) {
                Ok(_) => {
                    pending.push(PendingHostResponse {
                        parent_id: request.parent_request_id.clone(),
                        start_fence,
                        response: receiver,
                    });
                    return None;
                }
                Err(_) => {
                    return Some(host_response_frame(
                        request,
                        Err(HOST_GATEWAY_FAILED_CODE.to_owned()),
                    ));
                }
            }
        }
        let response = self.handlers.get(&request.parent_request_id).map_or_else(
            || Err(HOST_GATEWAY_UNAVAILABLE_CODE.to_owned()),
            |handler| invoke_host_request_handler_on_worker(|| handler(request)),
        );
        Some(host_response_frame(request, response))
    }

    fn completed(&self) -> Vec<SidecarInboundFrame> {
        let mut frames = Vec::new();
        self.pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|pending| match pending.response.try_recv() {
                Ok(frame) => {
                    frames.push(frame);
                    false
                }
                Err(TryRecvError::Empty) => true,
                Err(TryRecvError::Disconnected) => false,
            });
        frames
    }
}

struct HostRequestDispatch {
    frame: SidecarInboundFrame,
    accepted: bool,
}

/// The result of a nonblocking background host-request drain.
///
/// `dispatched` counts handlers that returned a valid object payload. `rejected`
/// counts requests for which the manager sent a protocol `host_failure`, including
/// unknown routes and invalid handler responses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ManagedSidecarBackgroundHostRequestDrain {
    pub dispatched: u32,
    pub rejected: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedSidecarRecoveryEnvelopeDiagnostic {
    pub stage: String,
    pub reason: String,
    pub live_execution_count: Option<u32>,
    pub execution_ordinal: Option<u32>,
    pub open_prepared_step_count: Option<u32>,
    pub envelope_parse_valid: Option<bool>,
    pub envelope_type_valid: Option<bool>,
    pub execution_id_matches: Option<bool>,
    pub management_registry_sha256_matches: Option<bool>,
    pub descriptor_count: Option<u32>,
    pub descriptor_match_count: Option<u32>,
    pub descriptor_missing_count: Option<u32>,
    pub descriptor_mismatch_count: Option<u32>,
    pub current_catalog_descriptor_count: Option<u32>,
    pub health_only_mismatch_count: Option<u32>,
    pub health_checked_at_only_mismatch_count: Option<u32>,
    pub descriptor_non_health_mismatch_count: Option<u32>,
    pub registry_hash_only_unattributed: Option<bool>,
    pub failing_execution_alias: Option<String>,
    pub durable_registry_sha256_prefix: Option<String>,
    pub current_registry_sha256_prefix: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedSidecarProcessDiagnostic {
    pub exit_code: Option<i32>,
    pub stderr_total_bytes: u64,
    pub stderr_truncated: bool,
    pub stderr_tail: Option<String>,
    pub stderr_kind: Option<String>,
    pub error_code: Option<String>,
    pub stage: Option<String>,
    pub exception_type: Option<String>,
    pub frame_owner: Option<String>,
    pub frame_function: Option<String>,
    pub frame_line: Option<u32>,
    pub errno: Option<i64>,
    pub winerror: Option<i64>,
    pub sqlite_errorcode: Option<i64>,
    pub sqlite_errorname: Option<String>,
    pub start_component: Option<String>,
}

/// Bounded, content-free evidence for one managed process failure.
///
/// The generation binds a diagnostic to the process that produced it. This
/// prevents a later bootstrap attempt from replacing the reason the previous
/// worker disconnected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedSidecarFailureObservation {
    pub worker_generation: u64,
    pub cause: ExitCause,
    pub exit_code: Option<i32>,
    pub diagnostic_code: String,
    pub observed_at_unix_ms: u64,
    pub process_diagnostic: Option<ManagedSidecarProcessDiagnostic>,
    pub recovery_envelope: Option<ManagedSidecarRecoveryEnvelopeDiagnostic>,
}

type ManagedSidecarDiagnosticObserver = Arc<dyn Fn(serde_json::Value) + Send + Sync + 'static>;

#[derive(Default)]
struct BoundedStderr {
    bytes: VecDeque<u8>,
    total_bytes: u64,
}

impl BoundedStderr {
    fn append(&mut self, chunk: &[u8]) {
        self.total_bytes = self
            .total_bytes
            .saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
        if chunk.len() >= MAX_DIAGNOSTIC_STDERR_BYTES {
            self.bytes.clear();
            self.bytes.extend(
                chunk[chunk.len() - MAX_DIAGNOSTIC_STDERR_BYTES..]
                    .iter()
                    .copied(),
            );
            return;
        }
        while self.bytes.len() + chunk.len() > MAX_DIAGNOSTIC_STDERR_BYTES {
            self.bytes.pop_front();
        }
        self.bytes.extend(chunk.iter().copied());
    }

    fn diagnostic(&self, exit_code: Option<i32>) -> ManagedSidecarProcessDiagnostic {
        let bytes = self.bytes.iter().copied().collect::<Vec<_>>();
        let stderr_tail = (!bytes.is_empty()).then(|| {
            String::from_utf8_lossy(&bytes)
                .chars()
                .take(MAX_DIAGNOSTIC_STDERR_BYTES)
                .collect()
        });
        let mut diagnostic = ManagedSidecarProcessDiagnostic {
            exit_code,
            stderr_total_bytes: self.total_bytes,
            stderr_truncated: self.total_bytes
                > u64::try_from(self.bytes.len()).unwrap_or(u64::MAX),
            stderr_tail,
            stderr_kind: (self.total_bytes > 0).then(|| "unstructured".to_owned()),
            error_code: None,
            stage: None,
            exception_type: None,
            frame_owner: None,
            frame_function: None,
            frame_line: None,
            errno: None,
            winerror: None,
            sqlite_errorcode: None,
            sqlite_errorname: None,
            start_component: None,
        };
        for line in bytes.split(|byte| *byte == b'\n').rev() {
            let Ok(value) = serde_json::from_slice::<serde_json::Value>(line) else {
                continue;
            };
            let Some(object) = value.as_object() else {
                continue;
            };
            diagnostic.stderr_kind = Some("structured_json".to_owned());
            diagnostic.error_code = object
                .get("error")
                .and_then(serde_json::Value::as_str)
                .and_then(safe_diagnostic_token);
            let detail = object
                .get("diagnostic")
                .and_then(serde_json::Value::as_object);
            diagnostic.stage = detail
                .and_then(|value| value.get("stage"))
                .and_then(serde_json::Value::as_str)
                .and_then(safe_diagnostic_token);
            diagnostic.exception_type = detail
                .and_then(|value| value.get("exception_type"))
                .and_then(serde_json::Value::as_str)
                .and_then(safe_diagnostic_token);
            diagnostic.frame_owner = detail
                .and_then(|value| value.get("frame_owner"))
                .and_then(serde_json::Value::as_str)
                .and_then(safe_diagnostic_token);
            diagnostic.frame_function = detail
                .and_then(|value| value.get("frame_function"))
                .and_then(serde_json::Value::as_str)
                .and_then(safe_diagnostic_token);
            diagnostic.frame_line = detail
                .and_then(|value| value.get("frame_line"))
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .filter(|value| *value > 0);
            diagnostic.errno = detail
                .and_then(|value| value.get("errno"))
                .and_then(serde_json::Value::as_i64);
            diagnostic.winerror = detail
                .and_then(|value| value.get("winerror"))
                .and_then(serde_json::Value::as_i64);
            diagnostic.sqlite_errorcode = detail
                .and_then(|value| value.get("sqlite_errorcode"))
                .and_then(serde_json::Value::as_i64);
            diagnostic.sqlite_errorname = detail
                .and_then(|value| value.get("sqlite_errorname"))
                .and_then(serde_json::Value::as_str)
                .and_then(safe_diagnostic_token);
            diagnostic.start_component = detail
                .and_then(|value| value.get("start_component"))
                .and_then(serde_json::Value::as_str)
                .and_then(safe_diagnostic_token);
            break;
        }
        diagnostic
    }
}

pub struct ManagedSidecarManager {
    config: ManagedSidecarConfig,
    running: Option<RunningSidecar>,
    pending_startup_child: Option<PendingStartupChild>,
    stop_deadline: Option<Instant>,
    background_host_request_routes: BackgroundHostRequestRoutes,
    snapshot: ManagedProcessSnapshot,
    clock_origin: Instant,
    restart_budget: RestartBudget,
    consecutive_startup_failures: u32,
    healthy_since: Option<Instant>,
    last_process_diagnostic: Option<ManagedSidecarProcessDiagnostic>,
    last_process_diagnostic_generation: Option<u64>,
    last_recovery_envelope_diagnostic: Option<(u64, ManagedSidecarRecoveryEnvelopeDiagnostic)>,
    failure_history: VecDeque<ManagedSidecarFailureObservation>,
    diagnostic_observer: Option<ManagedSidecarDiagnosticObserver>,
    diagnostic_request_sequence: u64,
    diagnostic_caller_sequence: Option<u64>,
    worker_generation: u64,
    runtime_lifetime: RuntimeLifetime,
    last_health_snapshot: Option<ManagedSidecarHealthSnapshot>,
    supervision: SupervisionTracker,
    pending_task_observation: Option<(u64, String)>,
    pending_frontend_observation: Option<(u64, String)>,
}

/// An exact private request on one worker; not a serializable tool grant.
pub struct ManagedSidecarLibraryRequest {
    request_id: String,
    worker_generation: u64,
}

impl ManagedSidecarManager {
    pub fn new(config: ManagedSidecarConfig) -> Result<Self, ManagedSidecarError> {
        let process_id = config.profile.process_id.clone();
        Ok(Self {
            config,
            running: None,
            pending_startup_child: None,
            stop_deadline: None,
            background_host_request_routes: BackgroundHostRequestRoutes::default(),
            snapshot: ManagedProcessSnapshot {
                process_id,
                desired: DesiredProcessState::Stopped,
                phase: ProcessPhase::Stopped,
                health: ProcessHealth::NotApplicable,
                operating_system_pid: None,
                restart_attempts_in_window: 0,
                next_restart_at_ms: None,
                stop_reason: None,
                last_exit: None,
            },
            clock_origin: Instant::now(),
            restart_budget: RestartBudget::default(),
            consecutive_startup_failures: 0,
            healthy_since: None,
            last_process_diagnostic: None,
            last_process_diagnostic_generation: None,
            last_recovery_envelope_diagnostic: None,
            failure_history: VecDeque::new(),
            diagnostic_observer: None,
            diagnostic_request_sequence: 0,
            diagnostic_caller_sequence: None,
            worker_generation: 0,
            runtime_lifetime: RuntimeLifetime::default(),
            last_health_snapshot: None,
            supervision: SupervisionTracker::default(),
            pending_task_observation: None,
            pending_frontend_observation: None,
        })
    }

    /// Installs an optional, process-local observer for bounded transport phase
    /// evidence. Callers must make the callback nonblocking. No request IDs,
    /// payloads, results, trace values, paths, or stderr are emitted.
    pub fn set_diagnostic_observer(
        &mut self,
        observer: impl Fn(serde_json::Value) + Send + Sync + 'static,
    ) {
        self.diagnostic_observer = Some(Arc::new(observer));
    }

    /// Configure before starting the worker. A capacity-one channel wakes the owner
    /// to drain existing frames; it never carries a request, reply or authorization.
    pub fn set_background_host_request_wakeup(&mut self, wakeup: mpsc::SyncSender<()>) {
        self.background_host_request_routes.wakeup = Some(wakeup);
    }

    /// Correlates the next observed request with its caller's local sequence.
    /// This is a diagnostic alias only, never an authorization or request ID.
    pub fn set_diagnostic_caller_sequence(&mut self, sequence: u64) {
        self.diagnostic_caller_sequence = self.diagnostic_observer.as_ref().map(|_| sequence);
    }

    fn next_request_diagnostic_observer(&mut self) -> Option<ManagedSidecarDiagnosticObserver> {
        let caller_sequence = self.diagnostic_caller_sequence.take();
        self.diagnostic_observer.clone().map(|observer| {
            Arc::new(move |mut event: serde_json::Value| {
                event["caller_request_sequence"] = json!(caller_sequence);
                observer(event);
            }) as ManagedSidecarDiagnosticObserver
        })
    }

    #[must_use]
    pub fn failure_history(&self) -> Vec<ManagedSidecarFailureObservation> {
        self.failure_history.iter().cloned().collect()
    }

    fn record_process_diagnostic(&mut self, diagnostic: ManagedSidecarProcessDiagnostic) {
        self.last_recovery_envelope_diagnostic = diagnostic
            .stderr_tail
            .as_deref()
            .and_then(recovery_envelope_from_stderr_tail)
            .map(|recovery| (self.worker_generation, recovery));
        self.last_process_diagnostic = Some(diagnostic);
        self.last_process_diagnostic_generation = Some(self.worker_generation);
    }

    fn retain_failure_observation(
        &mut self,
        cause: ExitCause,
        exit_code: Option<i32>,
        diagnostic_code: String,
        observed_at_unix_ms: u64,
    ) {
        let process_diagnostic = (self.last_process_diagnostic_generation
            == Some(self.worker_generation))
        .then(|| self.last_process_diagnostic.clone())
        .flatten();
        let recovery_envelope = self
            .last_recovery_envelope_diagnostic
            .as_ref()
            .filter(|(generation, _)| *generation == self.worker_generation)
            .map(|(_, diagnostic)| diagnostic.clone());
        self.failure_history
            .push_front(ManagedSidecarFailureObservation {
                worker_generation: self.worker_generation,
                cause,
                exit_code,
                diagnostic_code,
                observed_at_unix_ms,
                process_diagnostic,
                recovery_envelope,
            });
        if let Some(observation) = self.failure_history.front() {
            self.emit_failure_diagnostic(observation);
        }
        while self.failure_history.len() > MAX_DIAGNOSTIC_FAILURE_HISTORY {
            self.failure_history.pop_back();
        }
    }

    // Keep the bounded wire fields explicit; this helper does not own request state.
    #[allow(clippy::too_many_arguments)]
    fn emit_request_diagnostic(
        observer: Option<&ManagedSidecarDiagnosticObserver>,
        worker_generation: u64,
        request_sequence: u64,
        operation_class: &'static str,
        phase: &'static str,
        elapsed_ms: u64,
        outcome: Option<&'static str>,
        error_kind: Option<ManagedSidecarErrorKind>,
        callback_type: Option<&'static str>,
    ) {
        let Some(observer) = observer else {
            return;
        };
        observer(json!({
            "source": "managed_sidecar",
            "worker_generation": worker_generation,
            "request_sequence": request_sequence,
            "operation_class": operation_class,
            "phase": phase,
            "elapsed_ms": elapsed_ms,
            "outcome": outcome,
            "error_kind": error_kind.map(diagnostic_error_kind),
            "callback_type": callback_type,
        }));
    }

    fn emit_failure_diagnostic(&self, observation: &ManagedSidecarFailureObservation) {
        let Some(observer) = self.diagnostic_observer.as_ref() else {
            return;
        };
        let process = observation.process_diagnostic.as_ref();
        observer(json!({
            "source": "managed_sidecar",
            "worker_generation": observation.worker_generation,
            "phase": "process_failure",
            "cause": format!("{:?}", observation.cause),
            "exit_code": observation.exit_code,
            "diagnostic_code": observation.diagnostic_code,
            "observed_at_unix_ms": observation.observed_at_unix_ms,
            "process_diagnostic": process.map(|diagnostic| json!({
                "exit_code": diagnostic.exit_code,
                "stderr_kind": diagnostic.stderr_kind,
                "error_code": diagnostic.error_code,
                "stage": diagnostic.stage,
                "exception_type": diagnostic.exception_type,
                "frame_owner": diagnostic.frame_owner,
                "frame_function": diagnostic.frame_function,
                "frame_line": diagnostic.frame_line,
                "errno": diagnostic.errno,
                "winerror": diagnostic.winerror,
                "sqlite_errorcode": diagnostic.sqlite_errorcode,
                "sqlite_errorname": diagnostic.sqlite_errorname,
                "start_component": diagnostic.start_component,
            })),
            "recovery_envelope": observation.recovery_envelope.as_ref().map(
                recovery_envelope_diagnostic_json
            ),
        }));
    }

    /// Registers a handler for host requests emitted after the original sidecar
    /// request has returned, such as a durable Workbench run using a fixed tool.
    ///
    /// Routes are exact matches on `SidecarHostRequest.parent_request_id`; there
    /// is deliberately no wildcard or operation-only fallback. Callers must
    /// unregister a route after its durable parent run reaches a terminal state.
    /// Ordinary handlers run on a scoped worker while the manager owns the
    /// protocol. Only the fixed, read-only dependencies of a live interactive
    /// Furnace check can instead use its worker's bounded private reply path.
    /// A handler must not call back into the same manager.
    pub fn register_background_host_request_handler(
        &mut self,
        parent_request_id: impl Into<String>,
        handler: impl Fn(&SidecarHostRequest) -> Result<serde_json::Value, String>
        + Send
        + Sync
        + 'static,
    ) -> Result<(), ManagedSidecarError> {
        let parent_request_id = parent_request_id.into();
        if self.config.is_normal_beichen()
            && (beichen_private_response_id(&parent_request_id)
                || self.running.as_ref().is_some_and(|running| {
                    running.beichen_ordinary_recovery.contains(&parent_request_id)
                }))
        {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation));
        }
        let handler: BackgroundHostRequestHandler = Arc::new(handler);
        self.background_host_request_routes.register(parent_request_id.clone(), Arc::clone(&handler))?;
        if let Some(input) = self.workbench_recheck_input() {
            input.set_recheck_handler(&parent_request_id, Some((handler, self.worker_generation_witness())));
        }
        Ok(())
    }

    /// Removes a previously registered durable host-request route.
    ///
    /// The method is idempotent: `false` means no matching route was retained.
    pub fn unregister_background_host_request_handler(&mut self, parent_request_id: &str) -> bool {
        if let Some(input) = self.workbench_recheck_input() {
            input.set_recheck_handler(parent_request_id, None);
        }
        self.background_host_request_routes
            .unregister(parent_request_id)
    }

    fn workbench_recheck_input(&self) -> Option<&PriorityInput> {
        if self.config.profile.process_id().as_str() != "llm.workbench.sidecar" || !self.config.furnace_control {
            return None;
        }
        match &self.running.as_ref()?.input {
            SidecarInput::Priority(input) => Some(input),
            SidecarInput::Direct(_) | SidecarInput::Closing(_) => None,
        }
    }

    /// Normal conversation routes opt into nonblocking host execution.
    /// Pipe ownership stays with this manager; workers return existing frames.
    pub fn register_conversation_host_request_handler(
        &mut self,
        parent_request_id: String,
        handler: impl Fn(&SidecarHostRequest) -> Result<serde_json::Value, String>
        + Send
        + Sync
        + 'static,
    ) -> Result<(), ManagedSidecarError> {
        self.register_background_host_request_handler(parent_request_id.clone(), handler)?;
        self.background_host_request_routes
            .asynchronous
            .insert(parent_request_id);
        Ok(())
    }

    /// Task-scoped private-tool callbacks may wait for their caller's executor.
    /// Opt in explicitly so that wait never owns the protocol manager or pipe;
    /// ordinary durable routes retain their original synchronous behavior.
    pub fn register_private_task_tool_host_request_handler(
        &mut self,
        parent_request_id: String,
        handler: impl Fn(&SidecarHostRequest) -> Result<serde_json::Value, String>
        + Send
        + Sync
        + 'static,
    ) -> Result<(), ManagedSidecarError> {
        self.register_background_host_request_handler(parent_request_id.clone(), handler)?;
        self.background_host_request_routes
            .asynchronous
            .insert(parent_request_id);
        Ok(())
    }

    /// Exact background route from a managed Beichen process, never a tool route.
    pub fn register_channel_owner_host_request_handler(
        &mut self,
        handler: impl Fn(&SidecarHostRequest) -> Result<serde_json::Value, String> + Send + Sync + 'static,
    ) -> Result<(), ManagedSidecarError> {
        if self.config.profile.process_id().as_str() != "beichen.sidecar" {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation));
        }
        let route = MANAGED_SIDECAR_CHANNEL_OWNER_ROUTE.to_owned();
        self.register_background_host_request_handler(route.clone(), handler)?;
        self.background_host_request_routes.asynchronous.insert(route);
        Ok(())
    }

    /// A normal supervised Beichen worker asks its native broker to recheck
    /// one pending Workbench operation. No permission is derived at this hop.
    pub fn register_workbench_mcp_effect_gate(
        &mut self,
        handler: impl Fn(&SidecarHostRequest) -> Result<serde_json::Value, String> + Send + Sync + 'static,
    ) -> Result<(), ManagedSidecarError> {
        if self.external_sequence_port().is_none() {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation));
        }
        self.register_conversation_host_request_handler(SEQUENCE_MCP_AUTHORITY_ROUTE.to_owned(), handler)
    }

    /// Drains already-emitted host requests without waiting for new output.
    ///
    /// Regular sidecar frames are preserved for the next synchronous exchange,
    /// except replies to retired Beichen background requests. An unknown host
    /// route or a handler failure receives a correlated `host_failure` response.
    pub fn drain_background_host_requests(
        &mut self,
    ) -> Result<ManagedSidecarBackgroundHostRequestDrain, ManagedSidecarError> {
        if self.pending_startup_child.is_some()
            || self
                .running
                .as_ref()
                .is_some_and(|running| running.termination_requested)
        {
            return Ok(ManagedSidecarBackgroundHostRequestDrain::default());
        }
        if self.running.is_none() {
            return Ok(ManagedSidecarBackgroundHostRequestDrain::default());
        }
        if self.process_exited()? {
            self.record_unexpected_exit();
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::NotRunning,
            ));
        }
        if let Some(kind) = self.beichen_runtime_protocol_failure() {
            return Err(ManagedSidecarError::new(kind));
        }

        let mut outcome = ManagedSidecarBackgroundHostRequestDrain::default();
        if let Some(running) = self.running.as_mut() {
            drain_deferred_stale_beichen_frames(running, None);
        }
        loop {
            for frame in self.background_host_request_routes.completed() {
                if let Some(running) = self.running.as_mut() {
                    write_frame(&mut running.input, &frame)?;
                }
            }
            let frame = {
                let running = self
                    .running
                    .as_mut()
                    .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::NotRunning))?;
                if let Some(frame) =
                    take_matching_deferred_frame(&mut running.deferred_output, &mut |frame| {
                        matches!(frame, SidecarOutboundFrame::HostRequest(_))
                    })
                {
                    Some(frame.map_err(ManagedSidecarError::new)?)
                } else {
                    match running.output.try_recv() {
                        Ok(Ok(frame)) => Some(frame),
                        Ok(Err(kind)) => return Err(ManagedSidecarError::new(kind)),
                        Err(TryRecvError::Empty) => None,
                        Err(TryRecvError::Disconnected) => {
                            return Err(ManagedSidecarError::new(
                                ManagedSidecarErrorKind::ProtocolDisconnected,
                            ));
                        }
                    }
                }
            };
            let Some(frame) = frame else {
                return Ok(outcome);
            };
            let SidecarOutboundFrame::HostRequest(host_request) = frame else {
                let running = self
                    .running
                    .as_mut()
                    .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::NotRunning))?;
                if is_private_schedule_cancel_ack(&frame)
                    || discard_stale_beichen_frame(&mut running.beichen_background,
                        &mut running.beichen_ordinary_recovery, &frame, None)
                {
                    continue;
                }
                if running.deferred_output.len() >= MAX_DEFERRED_OUTPUT_FRAMES {
                    return Err(ManagedSidecarError::new(
                        ManagedSidecarErrorKind::ProtocolFailed,
                    ));
                }
                running.deferred_output.push_back(Ok(frame));
                continue;
            };
            let dispatch = if !self.host_request_allowed(&host_request) {
                Some(host_response_frame(
                    &host_request,
                    Err(HOST_GATEWAY_UNAVAILABLE_CODE.to_owned()),
                ))
            } else {
                self.background_host_request_routes.dispatch(&host_request)
            };
            let Some(dispatch) = dispatch else {
                continue;
            };
            let running = self
                .running
                .as_mut()
                .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::NotRunning))?;
            write_frame(&mut running.input, &dispatch.frame)?;
            if dispatch.accepted {
                outcome.dispatched = outcome.dispatched.saturating_add(1);
            } else {
                outcome.rejected = outcome.rejected.saturating_add(1);
            }
        }
    }

    pub fn start(&mut self) -> Result<ManagedSidecarStartOutcome, ManagedSidecarError> {
        self.start_attempt(true)
    }

    fn start_attempt(
        &mut self,
        explicit_request: bool,
    ) -> Result<ManagedSidecarStartOutcome, ManagedSidecarError> {
        if self.pending_startup_child.is_some() && !self.reap_pending_startup_child()? {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::ShutdownTimedOut,
            ));
        }
        if explicit_request
            && matches!(
                self.snapshot.phase,
                ProcessPhase::RestartBackoff | ProcessPhase::RestartExhausted
            )
            && self.config.profile.bootstrap_mode()
                != ManagedSidecarBootstrapMode::SupervisedCoreReady
        {
            self.clear_restart_budget();
        }
        if self.running.is_some() {
            if self.process_exited()? {
                if self.snapshot.desired == DesiredProcessState::Stopped {
                    self.record_stopped_exit();
                } else {
                    self.record_unexpected_exit();
                }
                if !explicit_request {
                    return Err(ManagedSidecarError::new(
                        ManagedSidecarErrorKind::StartupFailed,
                    ));
                }
                if self.config.profile.bootstrap_mode()
                    != ManagedSidecarBootstrapMode::SupervisedCoreReady
                {
                    self.clear_restart_budget();
                }
            } else if self
                .running
                .as_ref()
                .is_some_and(|running| running.termination_requested)
            {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::ShutdownTimedOut,
                ));
            } else if self.health()?.is_available() {
                return Ok(ManagedSidecarStartOutcome::AlreadyRunning);
            }
        }

        self.snapshot.desired = DesiredProcessState::Running;
        self.snapshot.phase = ProcessPhase::Starting;
        self.snapshot.health = ProcessHealth::Pending;
        self.snapshot.operating_system_pid = None;
        self.snapshot.next_restart_at_ms = None;
        self.snapshot.stop_reason = None;
        self.snapshot.last_exit = None;
        self.worker_generation = self
            .worker_generation
            .checked_add(1)
            .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::StartupFailed))?;
        self.runtime_lifetime.advance(self.worker_generation);
        self.supervision = SupervisionTracker {
            readiness: ManagedSidecarReadiness::Starting,
            ..SupervisionTracker::default()
        };
        let startup_started_at = Instant::now();
        self.supervision.initialization_started_at = Some(startup_started_at);
        // Every newly spawned Workbench worker shares one transport deadline across hello and
        // its first health probe. Later health and the overall initialization keep their budgets.
        let cold_startup_timeout = self.config.profile.workbench_cold_startup_timeout();
        let cold_startup_budget = cold_startup_timeout
            .map(|timeout| ReplyBudget::ColdStartup(startup_started_at + timeout));
        let startup_observer = cold_startup_timeout.zip(self.diagnostic_observer.clone());
        let startup_generation = self.worker_generation;
        let startup_caller_sequence = self.diagnostic_caller_sequence;
        let observe_startup = |phase, outcome, error_kind: Option<ManagedSidecarErrorKind>| {
            if let Some((timeout, observer)) = &startup_observer {
                observer(json!({
                    "source": "managed_sidecar",
                    "worker_generation": startup_generation,
                    "caller_request_sequence": startup_caller_sequence,
                    "operation_class": "startup",
                    "phase": phase,
                    "elapsed_ms": elapsed_millis(startup_started_at),
                    "startup_timeout_ms": timeout.as_millis() as u64,
                    "outcome": outcome,
                    "error_kind": error_kind.map(diagnostic_error_kind),
                }));
            }
        };

        let token = random_hex(SESSION_TOKEN_BYTES)?;
        let mut command = hidden_command(&self.config.executable);
        command
            .arg(match self.config.profile.bootstrap_mode() {
                ManagedSidecarBootstrapMode::LegacyRuntimeReady => "--stdio",
                ManagedSidecarBootstrapMode::AuthenticatedRuntimeLoading => "--staged-stdio",
                ManagedSidecarBootstrapMode::SupervisedCoreReady => "--supervised-stdio",
            })
            .arg("--data-root")
            .arg(&self.config.data_root)
            .arg("--resource-root")
            .arg(&self.config.resource_root);
        for (name, value) in &self.config.startup_options {
            command.arg(name).arg(value);
        }
        command
            .env(self.config.profile.session_token_environment(), &token)
            .env_remove("PYTHONHOME")
            .env_remove("PYTHONPATH")
            .current_dir(
                self.config.executable.parent().ok_or_else(|| {
                    ManagedSidecarError::new(ManagedSidecarErrorKind::InvalidPath)
                })?,
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some((capture_session, capture_deadline)) = validated_test_capture_environment() {
            command
                .env(TEST_CAPTURE_SESSION_ENVIRONMENT, capture_session)
                .env(
                    TEST_CAPTURE_DEADLINE_ENVIRONMENT,
                    capture_deadline.to_string(),
                );
        } else {
            command
                .env_remove(TEST_CAPTURE_SESSION_ENVIRONMENT)
                .env_remove(TEST_CAPTURE_DEADLINE_ENVIRONMENT);
        }
        observe_startup("startup_spawn_started", None, None);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                observe_startup(
                    "startup_spawn_finished",
                    Some("failed"),
                    Some(ManagedSidecarErrorKind::StartupFailed),
                );
                self.record_start_failure(ExitCause::SpawnFailed, "spawn_failed");
                return Err(ManagedSidecarError::io(
                    ManagedSidecarErrorKind::StartupFailed,
                    error,
                ));
            }
        };
        observe_startup("startup_spawn_finished", Some("succeeded"), None);
        self.snapshot.operating_system_pid = Some(child.id());
        let job = match attach_kill_on_close_job(&child) {
            Ok(job) => job,
            Err(_)
                if self.config.profile.bootstrap_mode()
                    == ManagedSidecarBootstrapMode::LegacyRuntimeReady =>
            {
                None
            }
            Err(error) => {
                self.terminate_startup_child(
                    child,
                    None,
                    ExitCause::SpawnFailed,
                    "process_containment_failed",
                )?;
                return Err(error);
            }
        };
        let Some(input) = child.stdin.take() else {
            self.terminate_startup_child(child, job, ExitCause::SpawnFailed, "stdin_unavailable")?;
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::StartupFailed,
            ));
        };
        let Some(output) = child.stdout.take() else {
            self.terminate_startup_child(child, job, ExitCause::SpawnFailed, "stdout_unavailable")?;
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::StartupFailed,
            ));
        };
        let Some(stderr) = child.stderr.take() else {
            self.terminate_startup_child(child, job, ExitCause::SpawnFailed, "stderr_unavailable")?;
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::StartupFailed,
            ));
        };
        let (input, job) = if self.config.channel_state_control || self.config.external_sequence_control
            || self.config.workbench_sequence_gate || self.config.furnace_control {
            let Some(job) = job else {
                self.terminate_startup_child(child, None, ExitCause::SpawnFailed, "process_containment_failed")?;
                return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ProcessContainmentFailed));
            };
            match PriorityInput::start(input, job) {
                Ok(input) => (SidecarInput::Priority(input), None),
                Err((error, job)) => {
                    self.terminate_startup_child(child, Some(job), ExitCause::SpawnFailed, "stdin_worker_unavailable")?;
                    return Err(ManagedSidecarError::io(ManagedSidecarErrorKind::StartupFailed, error));
                }
            }
        } else {
            (SidecarInput::Direct(input), job)
        };
        let priority_reader = match &input {
            SidecarInput::Priority(input) => Some(input.reader()),
            SidecarInput::Direct(_) | SidecarInput::Closing(_) => None,
        };
        let (stderr, stderr_reader) = spawn_stderr_reader(stderr);
        let mut running = RunningSidecar {
            _job: job,
            child,
            input,
            output: spawn_protocol_reader(output, priority_reader, self.background_host_request_routes.wakeup.clone()),
            deferred_output: VecDeque::new(),
            library_requests: HashSet::new(),
            retired_library_requests: HashSet::new(),
            beichen_background: if self.config.is_normal_beichen() {
                BeichenBackgroundSlot::Idle
            } else {
                BeichenBackgroundSlot::Disabled
            },
            beichen_ordinary_recovery: BeichenOrdinaryRecovery::default(),
            stderr,
            stderr_reader: Some(stderr_reader),
            last_health_check: Instant::now(),
            termination_requested: false,
        };
        observe_startup("startup_hello_started", None, None);
        let authentication_budget = cold_startup_budget.unwrap_or_else(|| {
            ReplyBudget::Response(authentication_stage_timeout(
                &self.config.profile,
                startup_started_at,
            ))
        });
        if let Err(mut error) = authenticate(&mut running, token, authentication_budget) {
            observe_startup("startup_hello_finished", Some("failed"), Some(error.kind()));
            let diagnostic = self.terminate_failed_start(
                running,
                ExitCause::HealthFailed,
                diagnostic_for_error(error.kind()),
            )?;
            error.process_diagnostic = Some(Box::new(diagnostic.clone()));
            return Err(error);
        }
        observe_startup("startup_hello_finished", Some("succeeded"), None);
        observe_startup("startup_initial_health_started", None, None);
        let initial_health_budget = cold_startup_budget.unwrap_or_else(|| {
            ReplyBudget::Response(startup_stage_timeout(
                &self.config.profile,
                startup_started_at,
            ))
        });
        self.diagnostic_request_sequence = self.diagnostic_request_sequence.saturating_add(1);
        let diagnostic_observer = self.next_request_diagnostic_observer();
        let initial_health = match request_health(
            &mut running,
            self.config.profile.bootstrap_protocol(),
            self.config.profile.bootstrap_contract(),
            self.config.profile.bootstrap_mode(),
            self.worker_generation,
            initial_health_budget,
            false,
            &self.background_host_request_routes,
            self.config.profile.bootstrap_mode() == ManagedSidecarBootstrapMode::LegacyRuntimeReady,
            false,
            diagnostic_observer.as_ref(),
            self.diagnostic_request_sequence,
            None,
        ) {
            Ok(snapshot) => snapshot,
            Err(mut error) => {
                observe_startup("startup_initial_health_finished", Some("failed"), Some(error.kind()));
                let _ = initial_health_budget.write(
                    &mut running.input,
                    &SidecarInboundFrame::Shutdown(SidecarShutdown {
                        protocol_version: SIDECAR_PROTOCOL_VERSION,
                    }),
                );
                let diagnostic = self.terminate_failed_start(
                    running,
                    ExitCause::HealthFailed,
                    diagnostic_for_error(error.kind()),
                )?;
                error.process_diagnostic = Some(Box::new(diagnostic.clone()));
                return Err(error);
            }
        };
        let initial_readiness =
            match readiness_from_health(&initial_health, self.config.profile.bootstrap_mode()) {
                Ok(readiness) => readiness,
                Err(mut error) => {
                    observe_startup("startup_initial_health_finished", Some("failed"), Some(error.kind()));
                    let diagnostic = self.terminate_failed_start(
                        running,
                        ExitCause::HealthFailed,
                        "bootstrap_state_invalid",
                    )?;
                    error.process_diagnostic = Some(Box::new(diagnostic.clone()));
                    return Err(error);
                }
            };
        let valid_initial_readiness = match self.config.profile.bootstrap_mode() {
            ManagedSidecarBootstrapMode::LegacyRuntimeReady => {
                initial_readiness == ManagedSidecarReadiness::RuntimeReady
            }
            ManagedSidecarBootstrapMode::AuthenticatedRuntimeLoading => matches!(
                initial_readiness,
                ManagedSidecarReadiness::Loading | ManagedSidecarReadiness::RuntimeReady
            ),
            ManagedSidecarBootstrapMode::SupervisedCoreReady => {
                initial_readiness == ManagedSidecarReadiness::CoreReady
            }
        };
        if !valid_initial_readiness {
            observe_startup(
                "startup_initial_health_finished",
                Some("failed"),
                Some(ManagedSidecarErrorKind::BootstrapStateInvalid),
            );
            self.terminate_failed_start(
                running,
                ExitCause::HealthFailed,
                "bootstrap_state_invalid",
            )?;
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::BootstrapStateInvalid,
            ));
        }
        if let Err(mut error) = self.apply_health_snapshot(initial_health) {
            observe_startup("startup_initial_health_finished", Some("failed"), Some(error.kind()));
            let diagnostic = self.terminate_failed_start(
                running,
                ExitCause::HealthFailed,
                "bootstrap_state_invalid",
            )?;
            error.process_diagnostic = Some(Box::new(diagnostic.clone()));
            return Err(error);
        }
        observe_startup("startup_initial_health_finished", Some("succeeded"), None);
        self.running = Some(running);
        match initial_readiness {
            ManagedSidecarReadiness::RuntimeReady => {
                self.consecutive_startup_failures = 0;
                self.snapshot.phase = ProcessPhase::Running;
                self.snapshot.health = ProcessHealth::Healthy;
                self.healthy_since = Some(Instant::now());
                Ok(ManagedSidecarStartOutcome::Started)
            }
            ManagedSidecarReadiness::CoreReady | ManagedSidecarReadiness::Loading => {
                self.snapshot.phase = ProcessPhase::Starting;
                self.snapshot.health = ProcessHealth::Pending;
                self.healthy_since = None;
                Ok(ManagedSidecarStartOutcome::CoreStarted)
            }
            _ => Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::BootstrapStateInvalid,
            )),
        }
    }

    pub fn health(&mut self) -> Result<ManagedSidecarHealth, ManagedSidecarError> {
        self.health_for(HealthPoll::Heartbeat)
    }

    fn health_for(&mut self, poll: HealthPoll) -> Result<ManagedSidecarHealth, ManagedSidecarError> {
        if let Some(kind) = self.beichen_runtime_protocol_failure() {
            return Err(ManagedSidecarError::new(kind));
        }
        if self.pending_startup_child.is_some()
            || self
                .running
                .as_ref()
                .is_some_and(|running| running.termination_requested)
        {
            return Ok(ManagedSidecarHealth::Unavailable);
        }
        if self.running.is_none() {
            return Ok(ManagedSidecarHealth::Unavailable);
        }
        if self.process_exited()? {
            self.record_unexpected_exit();
            return Ok(ManagedSidecarHealth::Unavailable);
        }
        let bootstrap_protocol = self.config.profile.bootstrap_protocol().to_owned();
        let bootstrap_contract = self.config.profile.bootstrap_contract().map(str::to_owned);
        let bootstrap_mode = self.config.profile.bootstrap_mode();
        let timeout = match poll {
            HealthPoll::Heartbeat | HealthPoll::BeichenOrdinaryRevalidation =>
                self.config.profile.health_timeout(),
            HealthPoll::BootstrapProgress => BOOTSTRAP_HEALTH_SLICE,
        };
        let reply_budget = if poll == HealthPoll::BeichenOrdinaryRevalidation {
            ReplyBudget::BeichenRevalidation(Instant::now().checked_add(timeout).ok_or_else(|| {
                ManagedSidecarError::new(ManagedSidecarErrorKind::HealthCheckTimedOut)
            })?)
        } else {
            ReplyBudget::Response(timeout)
        };
        let worker_generation = self.worker_generation;
        let allow_host_requests = bootstrap_mode == ManagedSidecarBootstrapMode::LegacyRuntimeReady
            || self.supervision.readiness == ManagedSidecarReadiness::RuntimeReady;
        let allow_shared_host_requests = self.shared_services_ready();
        self.diagnostic_request_sequence = self.diagnostic_request_sequence.saturating_add(1);
        let diagnostic_observer = self.next_request_diagnostic_observer();
        let startup_request_in_flight = self.supervision.pending_bootstrap_health.is_some();
        let bootstrap_request = (poll == HealthPoll::BootstrapProgress || startup_request_in_flight)
            .then_some(&mut self.supervision.pending_bootstrap_health);
        let result = request_health(
            self.running
                .as_mut()
                .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::NotRunning))?,
            &bootstrap_protocol,
            bootstrap_contract.as_deref(),
            bootstrap_mode,
            worker_generation,
            reply_budget,
            self.supervision.readiness == ManagedSidecarReadiness::RuntimeReady,
            &self.background_host_request_routes,
            allow_host_requests,
            allow_shared_host_requests,
            diagnostic_observer.as_ref(),
            self.diagnostic_request_sequence,
            bootstrap_request,
        );
        if poll == HealthPoll::BootstrapProgress {
            if matches!(&result, Err(error) if transient_health_error(error.kind())) {
                // A short observation expiring is not a missed heartbeat. If the
                // reply is still pending, later waits use that exact request ID.
                if self.supervision.pending_bootstrap_health.is_none() {
                    self.supervision.bootstrap_health_polls = None;
                }
                return result.map(|_| ManagedSidecarHealth::Unavailable);
            }
            if let Some(polls) = self.supervision.bootstrap_health_polls.as_mut() {
                polls.next_at = Instant::now() + BOOTSTRAP_HEALTH_SPACING;
            }
        } else if startup_request_in_flight && result.is_err() {
            // The regular health budget has ended. Discard only this old
            // health reply if it arrives later; never replay a bootstrap ACK.
            self.retire_bootstrap_health();
        }
        match result {
            Ok(snapshot) => {
                if let Err(error) = self.apply_health_snapshot(snapshot) {
                    // Do not retain a previously granted private capability
                    // after a malformed or contradictory bootstrap snapshot.
                    if allow_shared_host_requests {
                        self.runtime_lifetime.invalidate();
                    }
                    self.supervision.consecutive_health_failures = self
                        .supervision
                        .consecutive_health_failures
                        .saturating_add(1);
                    self.snapshot.health = if self.snapshot.phase == ProcessPhase::Running {
                        ProcessHealth::Unhealthy
                    } else {
                        ProcessHealth::Pending
                    };
                    self.healthy_since = None;
                    return Err(error);
                }
                self.supervision.consecutive_health_failures = 0;
                if self.supervision.readiness == ManagedSidecarReadiness::Failed {
                    self.snapshot.health = if self.snapshot.phase == ProcessPhase::Running {
                        ProcessHealth::Unhealthy
                    } else {
                        ProcessHealth::Pending
                    };
                    self.healthy_since = None;
                    return Err(ManagedSidecarError::new(
                        ManagedSidecarErrorKind::HealthCheckFailed,
                    ));
                }
                if self.supervision.readiness == ManagedSidecarReadiness::RuntimeReady {
                    self.snapshot.phase = ProcessPhase::Running;
                    self.snapshot.health = ProcessHealth::Healthy;
                    self.healthy_since.get_or_insert_with(Instant::now);
                    Ok(ManagedSidecarHealth::Healthy)
                } else {
                    self.snapshot.phase = ProcessPhase::Starting;
                    self.snapshot.health = ProcessHealth::Pending;
                    self.healthy_since = None;
                    Ok(ManagedSidecarHealth::CoreHealthy)
                }
            }
            Err(error) => {
                if allow_shared_host_requests && !transient_health_error(error.kind()) {
                    self.runtime_lifetime.invalidate();
                }
                self.supervision.consecutive_health_failures = self
                    .supervision
                    .consecutive_health_failures
                    .saturating_add(1);
                self.snapshot.health = if self.snapshot.phase == ProcessPhase::Running {
                    ProcessHealth::Unhealthy
                } else {
                    ProcessHealth::Pending
                };
                self.healthy_since = None;
                Err(error)
            }
        }
    }

    fn take_health_poll(&mut self, now: Instant) -> Option<HealthPoll> {
        let running = self.running.as_mut()?;
        if let Some(revalidation) = running.beichen_ordinary_recovery.revalidation.as_mut() {
            if now < revalidation.next_at {
                return None;
            }
            running.last_health_check = now;
            revalidation.next_at = now + self.config.profile.heartbeat_interval();
            return Some(HealthPoll::BeichenOrdinaryRevalidation);
        }
        let remaining = self.config.profile.heartbeat_interval()
            .saturating_sub(now.saturating_duration_since(running.last_health_check));
        if remaining.is_zero() {
            running.last_health_check = now;
            if let Some(polls) = self.supervision.bootstrap_health_polls.as_mut() {
                polls.next_at = now + BOOTSTRAP_HEALTH_SPACING;
            }
            return Some(HealthPoll::Heartbeat);
        }
        let polls = self.supervision.bootstrap_health_polls.as_mut()?;
        if remaining <= BOOTSTRAP_HEALTH_SLICE
            || polls.worker_generation != self.worker_generation
            || polls.readiness != self.supervision.readiness
            || self.supervision.control_in_flight.is_some()
            || self.supervision.consecutive_health_failures != 0
        {
            return None;
        }
        if self.supervision.pending_bootstrap_health.is_some() {
            return Some(HealthPoll::BootstrapProgress);
        }
        if polls.remaining == 0 || now < polls.next_at {
            return None;
        }
        polls.remaining -= 1;
        polls.next_at = now + BOOTSTRAP_HEALTH_SPACING;
        Some(HealthPoll::BootstrapProgress)
    }

    fn beichen_runtime_protocol_failure(&self) -> Option<ManagedSidecarErrorKind> {
        self.running.as_ref()?.beichen_ordinary_recovery.protocol_failure
    }

    fn observe_beichen_revalidation(&self, error: Option<ManagedSidecarErrorKind>) {
        if let Some(revalidation) = self.running.as_ref()
            .and_then(|running| running.beichen_ordinary_recovery.revalidation.as_ref())
        {
            revalidation.observe(self.worker_generation, error);
        }
    }

    fn retire_bootstrap_health(&mut self) {
        self.supervision.bootstrap_health_polls = None;
        if let Some(id) = self.supervision.pending_bootstrap_health.take()
            && let Some(running) = self.running.as_mut()
        {
            running.retired_library_requests.insert(id);
        }
    }

    pub fn maintain(&mut self) -> Result<ManagedSidecarMaintenanceOutcome, ManagedSidecarError> {
        if self.pending_startup_child.is_some() && !self.reap_pending_startup_child()? {
            return Ok(ManagedSidecarMaintenanceOutcome::NoAction);
        }
        if self.running.is_some() {
            if self.process_exited()? {
                self.observe_beichen_revalidation(Some(ManagedSidecarErrorKind::NotRunning));
                if self.snapshot.desired == DesiredProcessState::Stopped {
                    self.record_stopped_exit();
                } else {
                    self.record_unexpected_exit();
                }
            } else if self
                .running
                .as_ref()
                .is_some_and(|running| running.termination_requested)
            {
                return Ok(ManagedSidecarMaintenanceOutcome::NoAction);
            } else {
                if let Some(kind) = self.beichen_runtime_protocol_failure() {
                    self.observe_beichen_revalidation(Some(kind));
                    self.terminate_running_and_capture_diagnostic()?;
                    self.schedule_failure(ExitCause::HealthFailed, None, diagnostic_for_beichen_revalidation(kind));
                    return Ok(ManagedSidecarMaintenanceOutcome::WorkerIsolated);
                }
                if self.initialization_expired() {
                    self.terminate_running_and_capture_diagnostic()?;
                    self.schedule_failure(
                        ExitCause::HealthFailed,
                        None,
                        "initialization_timed_out",
                    );
                    return Ok(ManagedSidecarMaintenanceOutcome::WorkerIsolated);
                }
                if let Some(poll) = self.take_health_poll(Instant::now()) {
                    let result = self.health_for(poll);
                    if poll == HealthPoll::BeichenOrdinaryRevalidation {
                        self.observe_beichen_revalidation(result.as_ref().err().map(ManagedSidecarError::kind));
                        if result.is_ok() && let Some(running) = self.running.as_mut() {
                            running.beichen_ordinary_recovery.revalidation = None;
                        }
                    }
                    if let Err(error) = result {
                        let heartbeat_limit_reached = poll != HealthPoll::BootstrapProgress
                            && self.supervision.consecutive_health_failures
                                >= self.config.profile.missed_heartbeat_limit();
                        if !transient_health_error(error.kind()) || heartbeat_limit_reached {
                            self.terminate_running_and_capture_diagnostic()?;
                            self.schedule_failure(
                                ExitCause::HealthFailed,
                                None,
                                if poll == HealthPoll::BeichenOrdinaryRevalidation {
                                    diagnostic_for_beichen_revalidation(error.kind())
                                } else {
                                    diagnostic_for_error(error.kind())
                                },
                            );
                        }
                    }
                    if let Some(running) = self.running.as_mut()
                        && let Some(diagnostic) = assess_beichen_ordinary_saturation(running)
                    {
                        self.terminate_running_and_capture_diagnostic()?;
                        self.schedule_failure(ExitCause::HealthFailed, None, diagnostic);
                        return Ok(ManagedSidecarMaintenanceOutcome::WorkerIsolated);
                    }
                }
                if self.running.is_some() {
                    if let Some(outcome) = self.evaluate_stall()? {
                        return Ok(outcome);
                    }
                    if self
                        .healthy_since
                        .is_some_and(|since| since.elapsed() >= STABLE_BUDGET_RESET)
                    {
                        self.clear_restart_budget();
                    }
                    return Ok(ManagedSidecarMaintenanceOutcome::NoAction);
                }
            }
        }

        match self.snapshot.phase {
            ProcessPhase::RestartBackoff => {
                if self.config.profile.bootstrap_mode()
                    == ManagedSidecarBootstrapMode::SupervisedCoreReady
                {
                    // A supervised worker cannot safely replay its owner/data
                    // generation or effects grant. The owner must explicitly
                    // re-enter the full generation transaction.
                    return Ok(ManagedSidecarMaintenanceOutcome::RestartScheduled);
                }
                let Some(next_restart_at_ms) = self.snapshot.next_restart_at_ms else {
                    self.record_blocked("restart_state_invalid");
                    return Ok(ManagedSidecarMaintenanceOutcome::RestartExhausted);
                };
                if self.now_ms() < next_restart_at_ms {
                    return Ok(ManagedSidecarMaintenanceOutcome::RestartScheduled);
                }
                match self.start_attempt(false) {
                    Ok(_) => Ok(ManagedSidecarMaintenanceOutcome::Restarted),
                    Err(_) => {
                        // Sliding-window length can stay unchanged after a recorded failure.
                        if self.snapshot.phase == ProcessPhase::Starting {
                            self.record_start_failure(ExitCause::SpawnFailed, "restart_failed");
                        }
                        if self.snapshot.phase == ProcessPhase::RestartExhausted {
                            Ok(ManagedSidecarMaintenanceOutcome::RestartExhausted)
                        } else {
                            Ok(ManagedSidecarMaintenanceOutcome::RestartScheduled)
                        }
                    }
                }
            }
            ProcessPhase::RestartExhausted => {
                Ok(ManagedSidecarMaintenanceOutcome::RestartExhausted)
            }
            _ => Ok(ManagedSidecarMaintenanceOutcome::NoAction),
        }
    }

    /// A bounded read of the existing task-list interface. Unlike a business RPC,
    /// an observation timeout must never cancel work or terminate the sidecar.
    /// Only one ordinary observation can remain outstanding; its eventual
    /// reply is discarded before a fresh read, never reused as a current snapshot.
    pub fn observe_task_list(
        &mut self,
        request_id: String,
        trace: TraceContext,
        timeout: Duration,
    ) -> Result<serde_json::Value, ManagedSidecarError> {
        self.observe_readonly_request(
            request_id,
            "llm.observation.task.list".to_owned(),
            trace,
            json!({
                "schema_version": "2.0",
                "operation": "llm.observation.task.list",
                "lifecycle_states": ["queued", "active", "waiting_for_beichen", "cancelling", "finalizing"],
                "limit": 200,
            }),
            timeout,
            || false,
        )
    }

    pub fn submit_library_request(
        &mut self,
        operation: &str,
        trace: TraceContext,
        payload: serde_json::Value,
    ) -> Result<ManagedSidecarLibraryRequest, ManagedSidecarError> {
        let max_output_bytes = migration_library_output_budget(operation)
            .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation))?;
        self.submit_correlated_request(operation, trace, payload, max_output_bytes)
    }

    /// This exact native host route uses correlation rather than the ordinary
    /// request timeout, which can terminate the process and its ongoing runs.
    pub fn submit_conversation_session_request(
        &mut self,
        operation: &str,
        trace: TraceContext,
        payload: serde_json::Value,
    ) -> Result<ManagedSidecarLibraryRequest, ManagedSidecarError> {
        if !conversation_session_operation(operation) {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation));
        }
        self.submit_correlated_request(operation, trace, payload, 65_536)
    }

    /// A timed-out owner management reply is unknown, never a Beichen process stop.
    pub fn submit_channel_owner_request(
        &mut self,
        operation: &str,
        trace: TraceContext,
        payload: serde_json::Value,
    ) -> Result<ManagedSidecarLibraryRequest, ManagedSidecarError> {
        if !channel_owner_operation(operation) || self.config.profile.process_id().as_str() != "beichen.sidecar" {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation));
        }
        if operation == SHARED_CHANNEL_FENCE_OPERATION {
            if !payload.as_object().is_some_and(|body| body.is_empty()) {
                return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation));
            }
            return self.submit_correlated_request_with_prefix(
                operation, trace, payload, 256 * 1024, SHARED_CHANNEL_FENCE_REQUEST_PREFIX,
            );
        }
        self.submit_correlated_request(operation, trace, payload, 256 * 1024)
    }

    /// Exact desktop-internal poll. Neither this route nor its callback is
    /// exposed through a generic synchronous request.
    pub fn submit_conversation_schedule_poll(
        &mut self,
        trace: TraceContext,
        owner_person_id: &str,
        subject_id: &str,
        workspace_id: &str,
        identity_epoch: &str,
    ) -> Result<ManagedSidecarLibraryRequest, ManagedSidecarError> {
        if self.config.profile.process_id().as_str() != "llm.workbench.sidecar" {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation));
        }
        if self.running.as_ref().is_some_and(|running| running.library_requests.iter().any(
            |id| id.starts_with(PRIVATE_SCHEDULE_REQUEST_PREFIX),
        )) {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::RequestFailed));
        }
        self.submit_correlated_request_with_prefix(CONVERSATION_NATIVE_INVOKE, trace, json!({
            "owner_person_id": owner_person_id,
            "subject_id": subject_id,
            "workspace_id": workspace_id,
            "identity_epoch": identity_epoch,
            "operation": CONVERSATION_SCHEDULE_POLL,
            "payload": {},
        }), 4096, PRIVATE_SCHEDULE_REQUEST_PREFIX)
    }

    /// Cooperative cancellation of only this request handler. The receipt for
    /// any already-admitted interactive turn is independent of all RPC frames.
    pub fn cancel_conversation_schedule_poll(
        &mut self,
        request: &ManagedSidecarLibraryRequest,
    ) -> Result<(), ManagedSidecarError> {
        self.cancel_correlated_control(request, PRIVATE_SCHEDULE_REQUEST_PREFIX)
    }

    pub fn submit_beichen_conversation_control(
        &mut self,
        trace: TraceContext,
        payload: serde_json::Value,
    ) -> Result<ManagedSidecarLibraryRequest, ManagedSidecarError> {
        if !self.beichen_control_slot_available() {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation));
        }
        self.submit_correlated_request_with_prefix(BEICHEN_CONVERSATION_CONTROL, trace, payload,
            65_536, PRIVATE_BEICHEN_CONTROL_PREFIX)
    }

    /// The native owner adapter uses the same correlation and deadline as
    /// conversation control, not an RPC timeout that could retire the worker.
    pub fn submit_beichen_workbench_task_control(
        &mut self,
        operation: &str,
        trace: TraceContext,
        payload: serde_json::Value,
    ) -> Result<ManagedSidecarLibraryRequest, ManagedSidecarError> {
        let exact = match operation {
            "llm.observation.task.list" | "llm.observation.task.get" | "llm.observation.task.transcript"
                | "llm.control.task.cancel" => payload["operation"] == operation,
            "beichen.llm_workbench.task.cancel" => payload.as_object().is_some_and(|envelope| envelope.len() == 2)
                && payload["caller_scope"].is_object() && payload["task"]["operation"] == "llm.task.cancel",
            _ => false,
        };
        if !self.beichen_control_slot_available() || !exact {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation));
        }
        self.submit_correlated_request_with_prefix(operation, trace, payload,
            SIDECAR_MAX_RESULT_BYTES as u32, PRIVATE_BEICHEN_CONTROL_PREFIX)
    }

    fn beichen_control_slot_available(&self) -> bool {
        self.config.profile.process_id().as_str() == "llm.workbench.sidecar"
            && !self.running.as_ref().is_some_and(|running| running.library_requests.iter()
                .any(|id| id.starts_with(PRIVATE_BEICHEN_CONTROL_PREFIX)))
    }

    pub fn submit_project_skill_read(
        &mut self, trace: TraceContext, payload: serde_json::Value,
    ) -> Result<ManagedSidecarLibraryRequest, ManagedSidecarError> {
        if self.config.profile.process_id().as_str() != "llm.workbench.sidecar"
            || payload["operation"] != PROJECT_SKILL_FILES || !payload["payload"].is_object()
            || !matches!(payload["payload"]["arguments"]["action"].as_str(), Some("roots" | "list" | "read"))
        {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation));
        }
        self.submit_correlated_request_with_prefix(CONVERSATION_NATIVE_INVOKE, trace, payload,
            65_536, PRIVATE_PROJECT_SKILL_PREFIX)
    }

    pub fn cancel_beichen_conversation_control(
        &mut self,
        request: &ManagedSidecarLibraryRequest,
    ) -> Result<(), ManagedSidecarError> {
        self.cancel_correlated_control(request, PRIVATE_BEICHEN_CONTROL_PREFIX)
    }

    fn cancel_correlated_control(&mut self, request: &ManagedSidecarLibraryRequest, prefix: &str)
        -> Result<(), ManagedSidecarError>
    {
        if !request.request_id.starts_with(prefix) {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation));
        }
        let request_id = self.library_request_parent(request)?.to_owned();
        let running = self.running.as_mut()
            .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::NotRunning))?;
        write_frame(&mut running.input, &SidecarInboundFrame::Cancel(SidecarCancel {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            request_id,
        }))
    }

    fn submit_correlated_request(
        &mut self,
        operation: &str,
        trace: TraceContext,
        payload: serde_json::Value,
        max_output_bytes: u32,
    ) -> Result<ManagedSidecarLibraryRequest, ManagedSidecarError> {
        self.submit_correlated_request_with_prefix(operation, trace, payload, max_output_bytes, "library-")
    }

    fn submit_correlated_request_with_prefix(
        &mut self,
        operation: &str,
        trace: TraceContext,
        mut payload: serde_json::Value,
        max_output_bytes: u32,
        prefix: &str,
    ) -> Result<ManagedSidecarLibraryRequest, ManagedSidecarError> {
        if let Some(kind) = self.beichen_runtime_protocol_failure() {
            return Err(ManagedSidecarError::new(kind));
        }
        let shared_fence = prefix == SHARED_CHANNEL_FENCE_REQUEST_PREFIX && self.shared_services_ready();
        if prefix == SHARED_CHANNEL_FENCE_REQUEST_PREFIX && !shared_fence {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::RuntimeNotReady));
        }
        if !shared_fence && (self.snapshot.phase != ProcessPhase::Running
            || (self.config.profile.bootstrap_mode()
                != ManagedSidecarBootstrapMode::LegacyRuntimeReady
                && self.supervision.readiness != ManagedSidecarReadiness::RuntimeReady))
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::RuntimeNotReady,
            ));
        }
        let nonce = random_hex(16)?;
        let request_id = format!("{prefix}{nonce}");
        if prefix == PRIVATE_PROJECT_SKILL_PREFIX {
            payload["payload"]["challenge"] = json!(nonce);
        }
        let running = self
            .running
            .as_mut()
            .filter(|running| !running.termination_requested)
            .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::NotRunning))?;
        if running.library_requests.len() >= 32 || running.retired_library_requests.len() >= 256 {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::RequestFailed,
            ));
        }
        write_frame(
            &mut running.input,
            &SidecarInboundFrame::Request(SidecarRequest {
                protocol_version: SIDECAR_PROTOCOL_VERSION,
                request_id: request_id.clone(),
                operation: operation.to_owned(),
                trace,
                payload,
                max_output_bytes,
            }),
        )?;
        running.library_requests.insert(request_id.clone());
        Ok(ManagedSidecarLibraryRequest {
            request_id,
            worker_generation: self.worker_generation,
        })
    }

    pub fn library_request_parent<'a>(
        &self,
        request: &'a ManagedSidecarLibraryRequest,
    ) -> Result<&'a str, ManagedSidecarError> {
        if request.worker_generation != self.worker_generation
            || self
                .running
                .as_ref()
                .is_none_or(|running| !running.library_requests.contains(&request.request_id))
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::RequestFailed,
            ));
        }
        Ok(&request.request_id)
    }

    /// Pending/timeout never cancels or terminates the source worker. Pipe
    /// ownership and unrelated replies remain with this manager.
    pub fn poll_library_request(
        &mut self,
        request: &ManagedSidecarLibraryRequest,
    ) -> Result<Option<serde_json::Value>, ManagedSidecarError> {
        self.library_request_parent(request)?;
        if request.request_id.starts_with(PRIVATE_SCHEDULE_REQUEST_PREFIX) {
            return self.poll_conversation_control_frames(request, true);
        }
        if request.request_id.starts_with(PRIVATE_BEICHEN_CONTROL_PREFIX) || request.request_id.starts_with(PRIVATE_PROJECT_SKILL_PREFIX) {
            return self.poll_conversation_control_frames(request, false);
        }
        self.drain_background_host_requests()?;
        let running = self
            .running
            .as_mut()
            .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::NotRunning))?;
        let frame = receive_matching_frame(running, Duration::from_millis(25), true, |frame| {
            frame_is_relevant_to_request(frame, &request.request_id)
        });
        match frame {
            Ok((SidecarOutboundFrame::Result(result), _)) => {
                running.library_requests.remove(&request.request_id);
                Ok(Some(result.payload))
            }
            Ok((SidecarOutboundFrame::Failure(failure), _)) => {
                running.library_requests.remove(&request.request_id);
                Err(ManagedSidecarError::request_failure(&failure))
            }
            Ok((SidecarOutboundFrame::HostRequest(host_request), _)) => {
                if running.deferred_output.len() >= MAX_DEFERRED_OUTPUT_FRAMES {
                    return Err(ManagedSidecarError::new(
                        ManagedSidecarErrorKind::ProtocolFailed,
                    ));
                }
                running
                    .deferred_output
                    .push_back(Ok(SidecarOutboundFrame::HostRequest(host_request)));
                self.drain_background_host_requests()?;
                Ok(None)
            }
            Err(error) if error.kind() == ManagedSidecarErrorKind::ProtocolTimedOut => Ok(None),
            Err(error) => Err(error),
            Ok(_) => Ok(None),
        }
    }

    fn poll_conversation_control_frames(
        &mut self, request: &ManagedSidecarLibraryRequest,
        schedule: bool,
    ) -> Result<Option<serde_json::Value>, ManagedSidecarError> {
        if self.process_exited()? {
            self.record_unexpected_exit();
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::NotRunning));
        }
        let running = self.running.as_mut()
            .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::NotRunning))?;
        let routes = &self.background_host_request_routes;
        let deadline = Instant::now() + Duration::from_millis(25);
        // Admit a bounded callback/response burst in the same native tick.
        // Leave other host calls for their existing foreground/maintenance
        // path (which may deliberately wait on user interaction).
        for _ in 0..16 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let frame = receive_matching_frame(running, remaining, true, |frame| match frame {
                SidecarOutboundFrame::Result(result) => result.request_id == request.request_id,
                SidecarOutboundFrame::Failure(failure) =>
                    failure.request_id.as_deref() == Some(request.request_id.as_str()),
                SidecarOutboundFrame::HostRequest(callback) =>
                    callback.parent_request_id == request.request_id
                    || (schedule && callback.parent_request_id == CONVERSATION_SCHEDULE_EFFECT_ROUTE
                        && callback.operation == CONVERSATION_SCHEDULE_EFFECT_CURRENT),
                _ => false,
            });
            match frame {
                Ok((SidecarOutboundFrame::Result(result), _)) => {
                    running.library_requests.remove(&request.request_id);
                    return Ok(Some(result.payload));
                }
                Ok((SidecarOutboundFrame::Failure(failure), _)) => {
                    running.library_requests.remove(&request.request_id);
                    return Err(ManagedSidecarError::request_failure(&failure));
                }
                Ok((SidecarOutboundFrame::HostRequest(callback), _)) => {
                    if let Some(response) = routes.dispatch(&callback) {
                        write_frame(&mut running.input, &response.frame)?;
                    }
                }
                Err(error) if error.kind() == ManagedSidecarErrorKind::ProtocolTimedOut => break,
                Err(error) => return Err(error),
                Ok(_) => break,
            }
        }
        Ok(None)
    }

    pub fn retire_library_request(&mut self, request: ManagedSidecarLibraryRequest) {
        if request.worker_generation != self.worker_generation {
            return;
        }
        if let Some(running) = self.running.as_mut() {
            if running.library_requests.remove(&request.request_id) {
                running
                    .retired_library_requests
                    .insert(request.request_id.clone());
                running.deferred_output.retain(|frame| {
                    !matches!(frame, Ok(frame)
                    if frame_is_relevant_to_request(frame, &request.request_id))
                });
            }
        }
    }

    /// A low-priority, read-only exchange. Yielding and deadlines release the
    /// observer without cancelling the request or terminating a business worker.
    /// Ordinary observations share one outstanding slot. Beichen's exact
    /// frontend read has its own slot so a timed-out history query cannot
    /// block it. Each slot discards its late result.
    #[allow(clippy::too_many_arguments)]
    pub fn observe_readonly_request(
        &mut self,
        request_id: String,
        operation: String,
        trace: TraceContext,
        payload: serde_json::Value,
        timeout: Duration,
        should_yield: impl Fn() -> bool,
    ) -> Result<serde_json::Value, ManagedSidecarError> {
        let frontend = operation == BEICHEN_FRONTEND_EMBED_OPERATION;
        let empty_payload = payload.as_object().is_some_and(|object| object.is_empty());
        let allowed = match operation.as_str() {
            BEICHEN_FRONTEND_EMBED_OPERATION => {
                self.config.profile.process_id().as_str() == "beichen.sidecar" && empty_payload
            }
            "beichen.self_identity.display_name" | "settings.plugin_channel_catalog.read" => {
                self.config.profile.process_id().as_str() == "beichen.sidecar" && empty_payload
            }
            "system.health" => empty_payload,
            "llm.observation.task.list"
            | "llm.control.snapshot"
            | "llm.role_status"
            | "conversation.history_list"
            | "conversation.history_messages"
            | "framework.profile.read"
            | "framework.history.messages"
            | "framework.content_history"
            | "framework.content_media_snapshot"
            | "framework.runs.observe"
            | "local.standard_task.list"
            | "local.standard_task.get"
            | "local.standard_task.report"
            | "remote-component.llm_workbench.task.get"
            | "remote-component.llm_workbench.task.list"
            | "remote-component.llm_workbench.task.admission-status"
            | "remote-component.llm_workbench.terminal-report.pull" => true,
            _ => false,
        };
        if !allowed
            || (self.config.is_normal_beichen()
                && beichen_private_response_id(&request_id))
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::ReservedOperation,
            ));
        }
        if should_yield() {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::RequestCancelled,
            ));
        }
        if let Some(kind) = self.beichen_runtime_protocol_failure() {
            return Err(ManagedSidecarError::new(kind));
        }
        if self.snapshot.phase != ProcessPhase::Running
            || self.pending_startup_child.is_some()
            || (self.config.profile.bootstrap_mode()
                != ManagedSidecarBootstrapMode::LegacyRuntimeReady
                && self.supervision.readiness != ManagedSidecarReadiness::RuntimeReady)
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::RuntimeNotReady,
            ));
        }
        let running = self
            .running
            .as_mut()
            .filter(|running| !running.termination_requested)
            .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::NotRunning))?;
        if running.beichen_ordinary_recovery.contains(&request_id) {
            return Err(beichen_ordinary_deadline());
        }
        let (pending, other_pending) = if frontend {
            (&mut self.pending_frontend_observation, &self.pending_task_observation)
        } else {
            (&mut self.pending_task_observation, &self.pending_frontend_observation)
        };
        if other_pending.as_ref().is_some_and(|(generation, id)| {
            *generation == self.worker_generation && id == &request_id
        }) {
            // The wire carries only the request ID, not the observation slot.
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::RequestFailed));
        }
        if let Some((generation, pending_id)) = pending.as_ref() {
            if *generation == self.worker_generation {
                // Poll only the old correlated reply. Business host calls remain queued
                // for their normal gateway instead of running inside an observation.
                if let Err(error) =
                    receive_task_observation(running, pending_id, Duration::from_millis(1), &|| {
                        false
                    })
                {
                    if !matches!(
                        error.kind(),
                        ManagedSidecarErrorKind::RequestFailed
                            | ManagedSidecarErrorKind::RequestCancelled
                    ) {
                        return Err(error);
                    }
                }
            }
            *pending = None;
        }
        if should_yield() {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::RequestCancelled,
            ));
        }
        write_frame(
            &mut running.input,
            &SidecarInboundFrame::Request(SidecarRequest {
                protocol_version: SIDECAR_PROTOCOL_VERSION,
                request_id: request_id.clone(),
                operation,
                trace,
                payload,
                max_output_bytes: SIDECAR_MAX_RESULT_BYTES as u32,
            }),
        )?;
        *pending = Some((self.worker_generation, request_id.clone()));
        let result = receive_task_observation(
            running,
            &request_id,
            timeout.min(Duration::from_millis(150)),
            &should_yield,
        );
        if !matches!(&result, Err(error) if matches!(error.kind(), ManagedSidecarErrorKind::ProtocolTimedOut | ManagedSidecarErrorKind::RequestCancelled))
        {
            *pending = None;
        }
        result
    }

    pub fn execute_request(
        &mut self,
        request_id: String,
        operation: String,
        trace: TraceContext,
        payload: serde_json::Value,
        cancelled: &AtomicBool,
        on_event: impl FnMut(ManagedSidecarStreamEvent),
    ) -> Result<serde_json::Value, ManagedSidecarError> {
        self.execute_request_with_timeout(
            request_id,
            operation,
            trace,
            payload,
            REQUEST_TIMEOUT,
            cancelled,
            on_event,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn execute_request_with_timeout(
        &mut self,
        request_id: String,
        operation: String,
        trace: TraceContext,
        payload: serde_json::Value,
        request_timeout: Duration,
        cancelled: &AtomicBool,
        on_event: impl FnMut(ManagedSidecarStreamEvent),
    ) -> Result<serde_json::Value, ManagedSidecarError> {
        self.execute_request_with_host_gateway_timeout(
            request_id,
            operation,
            trace,
            payload,
            request_timeout,
            cancelled,
            (on_event, |_| {
                Err("sidecar.host_gateway_unavailable".to_owned())
            }),
        )
    }

    /// Waits for an exact background operation on normal Beichen without
    /// converting a lost reply into a worker failure. A post-dispatch deadline
    /// or cancellation only ends the wait, not the underlying operation.
    /// Until that same wire request reaches a terminal result, another
    /// background submission is rejected without writing or replaying it.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_beichen_background_request_with_timeout(
        &mut self,
        request_id: String,
        operation: String,
        trace: TraceContext,
        payload: serde_json::Value,
        request_timeout: Duration,
        cancelled: &AtomicBool,
        on_event: impl FnMut(ManagedSidecarStreamEvent),
    ) -> Result<serde_json::Value, ManagedSidecarError> {
        self.execute_request_with_host_gateway_timeout_inner(
            request_id,
            operation,
            trace,
            payload,
            request_timeout,
            cancelled,
            (on_event, |_| Err(HOST_GATEWAY_UNAVAILABLE_CODE.to_owned())),
            RequestPolicy::BeichenBackground,
        )
    }

    pub fn execute_request_with_host_gateway(
        &mut self,
        request_id: String,
        operation: String,
        trace: TraceContext,
        payload: serde_json::Value,
        cancelled: &AtomicBool,
        callbacks: (
            impl FnMut(ManagedSidecarStreamEvent),
            impl FnMut(&SidecarHostRequest) -> Result<serde_json::Value, String> + Send,
        ),
    ) -> Result<serde_json::Value, ManagedSidecarError> {
        self.execute_request_with_host_gateway_timeout(
            request_id,
            operation,
            trace,
            payload,
            REQUEST_TIMEOUT,
            cancelled,
            callbacks,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn execute_request_with_host_gateway_timeout(
        &mut self,
        request_id: String,
        operation: String,
        trace: TraceContext,
        payload: serde_json::Value,
        request_timeout: Duration,
        cancelled: &AtomicBool,
        callbacks: (
            impl FnMut(ManagedSidecarStreamEvent),
            impl FnMut(&SidecarHostRequest) -> Result<serde_json::Value, String> + Send,
        ),
    ) -> Result<serde_json::Value, ManagedSidecarError> {
        self.execute_request_with_host_gateway_timeout_inner(
            request_id,
            operation,
            trace,
            payload,
            request_timeout,
            cancelled,
            callbacks,
            RequestPolicy::Ordinary,
        )
    }

    pub fn execute_repair_channel_control(
        &mut self,
        payload: serde_json::Value,
        cancelled: &AtomicBool,
    ) -> Result<serde_json::Value, ManagedSidecarError> {
        let payload_size = serde_json::to_vec(&payload)
            .map_err(|_| ManagedSidecarError::new(ManagedSidecarErrorKind::RequestFailed))?
            .len();
        if payload_size > PRIVATE_SYSTEM_REQUEST_MAX_PAYLOAD_BYTES {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::RequestFailed,
            ));
        }
        if self
            .last_health_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.worker_mode.as_deref())
            != Some("repair")
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::ReservedOperation,
            ));
        }
        let request_id = format!("repair-control-{}", random_hex(8)?);
        let trace = TraceContext::root(random_hex(16)?, random_hex(8)?)
            .map_err(|_| ManagedSidecarError::new(ManagedSidecarErrorKind::RandomUnavailable))?;
        self.execute_request_with_host_gateway_timeout_inner(
            request_id,
            MANAGED_SIDECAR_REPAIR_CHANNEL_CONTROL_OPERATION.to_owned(),
            trace,
            payload,
            REQUEST_TIMEOUT,
            cancelled,
            (|_| {}, |_| Err(HOST_GATEWAY_UNAVAILABLE_CODE.to_owned())),
            RequestPolicy::RepairChannel,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_request_with_host_gateway_timeout_inner(
        &mut self,
        request_id: String,
        operation: String,
        trace: TraceContext,
        payload: serde_json::Value,
        request_timeout: Duration,
        cancelled: &AtomicBool,
        callbacks: (
            impl FnMut(ManagedSidecarStreamEvent),
            impl FnMut(&SidecarHostRequest) -> Result<serde_json::Value, String> + Send,
        ),
        policy: RequestPolicy,
    ) -> Result<serde_json::Value, ManagedSidecarError> {
        let normal_beichen = self.config.is_normal_beichen();
        let normal_beichen_ordinary = normal_beichen && policy == RequestPolicy::Ordinary;
        let beichen_background = policy == RequestPolicy::BeichenBackground;
        let allowed_background_operation = beichen_background_operation(&operation);
        self.diagnostic_request_sequence = self.diagnostic_request_sequence.saturating_add(1);
        let diagnostic_request_sequence = self.diagnostic_request_sequence;
        let diagnostic_worker_generation = self.worker_generation;
        let diagnostic_operation_class = diagnostic_operation_class(&operation);
        let diagnostic_observer = self.next_request_diagnostic_observer().map(|observer| {
            if !normal_beichen {
                return observer;
            }
            let known_operation = (allowed_background_operation
                || (normal_beichen_ordinary && beichen_ordinary_diagnostic_operation_allowed(&operation)))
                .then(|| operation.clone());
            let timeout_ms = u64::try_from(request_timeout.as_millis()).unwrap_or(u64::MAX);
            Arc::new(move |mut evidence: serde_json::Value| {
                if beichen_background
                    || evidence["phase"].as_str().is_some_and(|phase| phase.starts_with("ordinary_"))
                {
                    evidence["request_policy"] = json!(if beichen_background {
                        "beichen_background"
                    } else {
                        "ordinary"
                    });
                    if let Some(operation) = &known_operation {
                        evidence["operation"] = json!(operation);
                    }
                    evidence["request_timeout_ms"] = json!(timeout_ms);
                }
                observer(evidence);
            }) as ManagedSidecarDiagnosticObserver
        });
        let diagnostic_started_at = Instant::now();
        Self::emit_request_diagnostic(
            diagnostic_observer.as_ref(),
            diagnostic_worker_generation,
            diagnostic_request_sequence,
            diagnostic_operation_class,
            "request_started",
            0,
            None,
            None,
            None,
        );
        let observe_ordinary_failure = |phase, kind| Self::emit_request_diagnostic(
            diagnostic_observer.as_ref(), diagnostic_worker_generation, diagnostic_request_sequence,
            diagnostic_operation_class, phase, elapsed_millis(diagnostic_started_at),
            Some("failed"), Some(kind), None,
        );
        let mut broken_protocol = None;
        let result = (|| {
            let (mut on_event, mut on_host_request) = callbacks;
            if (beichen_background && (!normal_beichen || !allowed_background_operation))
                || migration_library_output_budget(&operation).is_some()
                || conversation_session_operation(&operation)
                || channel_owner_operation(&operation)
                || conversation_schedule_reserved_operation(&operation, &payload)
                || operation == MANAGED_SIDECAR_CHANNEL_STATE_OPERATION
                || operation.starts_with("host.workbench.sequence.")
                || operation.starts_with("host.workbench.furnace.")
                || operation.starts_with("furnace.private.")
                || operation.starts_with("host.furnace.")
                || request_id.starts_with(PRIVATE_CHANNEL_REQUEST_PREFIX)
                || request_id.starts_with(PRIVATE_FURNACE_REQUEST_PREFIX)
                || request_id.starts_with(PRIVATE_SEQUENCE_REQUEST_PREFIX)
                || request_id.starts_with(SHARED_CHANNEL_FENCE_REQUEST_PREFIX)
                || request_id.starts_with(PRIVATE_SCHEDULE_REQUEST_PREFIX)
                || request_id.starts_with(PRIVATE_BEICHEN_CONTROL_PREFIX)
                || request_id.starts_with(PRIVATE_PROJECT_SKILL_PREFIX)
                || (normal_beichen && beichen_private_response_id(&request_id))
                || (operation.starts_with("system.")
                    && (policy != RequestPolicy::RepairChannel
                        || operation != MANAGED_SIDECAR_REPAIR_CHANNEL_CONTROL_OPERATION))
            {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::ReservedOperation,
                ));
            }
            if (beichen_background && self.snapshot.phase != ProcessPhase::Running)
                || (self.config.profile.bootstrap_mode()
                != ManagedSidecarBootstrapMode::LegacyRuntimeReady
                && self.supervision.readiness != ManagedSidecarReadiness::RuntimeReady)
            {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::RuntimeNotReady,
                ));
            }
            if request_timeout < MIN_REQUEST_DISPATCH_BUDGET {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::RequestTimedOut,
                ));
            }
            let deadline = Instant::now().checked_add(request_timeout).ok_or_else(|| {
                ManagedSidecarError::new(ManagedSidecarErrorKind::RequestTimedOut)
            })?;
            let termination_timeout = self.config.profile.shutdown_timeout();
            if self.pending_startup_child.is_some()
                || self
                    .running
                    .as_ref()
                    .is_some_and(|running| running.termination_requested)
            {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::ShutdownTimedOut,
                ));
            }
            if self.process_exited()? {
                self.observe_beichen_revalidation(Some(ManagedSidecarErrorKind::NotRunning));
                self.record_unexpected_exit();
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::NotRunning,
                ));
            }
            if let Some(kind) = self.beichen_runtime_protocol_failure() {
                return Err(ManagedSidecarError::new(kind));
            }
            Self::emit_request_diagnostic(
                diagnostic_observer.as_ref(),
                diagnostic_worker_generation,
                diagnostic_request_sequence,
                diagnostic_operation_class,
                "process_checked",
                elapsed_millis(diagnostic_started_at),
                None,
                None,
                None,
            );
            let preserve_feedback_route = normal_beichen_ordinary
                && beichen_preserves_durable_feedback_route(&operation, &request_id);
            let background_host_request_routes = &mut self.background_host_request_routes;
            let running = self
                .running
                .as_mut()
                .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::NotRunning))?;
            let request_id = if beichen_background {
                if !valid_host_request_parent_id(&request_id) {
                    return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ProtocolFailed));
                }
                ensure_beichen_background_slot_available(running)?;
                let id = format!("{BEICHEN_BACKGROUND_REQUEST_PREFIX}{}", random_hex(16)?);
                if cancelled.load(Ordering::Acquire) {
                    return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::RequestCancelled));
                }
                if Instant::now() >= deadline {
                    return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::RequestTimedOut));
                }
                id
            } else {
                if normal_beichen_ordinary {
                    let recovery = &running.beichen_ordinary_recovery;
                    let blocked = if recovery.contains(&request_id) {
                        Some(("ordinary_request_already_retired", beichen_ordinary_deadline()))
                    } else if recovery.revalidation.is_some() {
                        // Do not let a stream of new ordinary calls own the
                        // manager ahead of its independent supervision check.
                        Some(("ordinary_revalidation_pending", ManagedSidecarError {
                            failure_code: Some("beichen.operation_busy".to_owned()),
                            failure_retryable: Some(true),
                            ..ManagedSidecarError::new(ManagedSidecarErrorKind::RequestFailed)
                        }))
                    } else if recovery.saturated() {
                        Some(("ordinary_unresolved_limit", ManagedSidecarError {
                            failure_code: Some(BEICHEN_ORDINARY_SLOTS_EXHAUSTED.to_owned()),
                            failure_retryable: Some(false),
                            ..ManagedSidecarError::new(ManagedSidecarErrorKind::RequestFailed)
                        }))
                    } else {
                        None
                    };
                    if let Some((phase, error)) = blocked {
                        observe_ordinary_failure(phase, error.kind());
                        return Err(error);
                    }
                }
                request_id
            };
            write_ordinary_exchange_frame(
                &mut running.input,
                &SidecarInboundFrame::Request(SidecarRequest {
                    protocol_version: SIDECAR_PROTOCOL_VERSION,
                    request_id: request_id.clone(),
                    operation,
                    trace,
                    payload,
                    max_output_bytes: SIDECAR_MAX_RESULT_BYTES as u32,
                }),
                normal_beichen_ordinary,
                &mut broken_protocol,
            )?;
            if beichen_background {
                running.beichen_background = BeichenBackgroundSlot::Unresolved(request_id.clone());
            }
            Self::emit_request_diagnostic(
                diagnostic_observer.as_ref(),
                diagnostic_worker_generation,
                diagnostic_request_sequence,
                diagnostic_operation_class,
                "request_written",
                elapsed_millis(diagnostic_started_at),
                None,
                None,
                None,
            );
            let mut cancel_sent = false;
            let mut cancel_deadline = None;
            let mut scan_deferred = true;
            Self::emit_request_diagnostic(
                diagnostic_observer.as_ref(),
                diagnostic_worker_generation,
                diagnostic_request_sequence,
                diagnostic_operation_class,
                "response_wait_started",
                elapsed_millis(diagnostic_started_at),
                None,
                None,
                None,
            );
            loop {
                if normal_beichen_ordinary && Instant::now() >= deadline
                    && cancel_deadline.is_none_or(|cancel_deadline| cancel_deadline > deadline)
                {
                    observe_ordinary_failure("ordinary_response_deadline", ManagedSidecarErrorKind::RequestTimedOut);
                    if !preserve_feedback_route {
                        background_host_request_routes.retire_parent(&request_id);
                    }
                    let recovery = &mut running.beichen_ordinary_recovery;
                    recovery.unresolved.insert(request_id);
                    recovery.revalidation = Some(BeichenOrdinaryRevalidation {
                        next_at: Instant::now(),
                        diagnostic_observer: diagnostic_observer.clone(),
                        request_sequence: diagnostic_request_sequence,
                        operation_class: diagnostic_operation_class,
                        request_started_at: diagnostic_started_at,
                    });
                    return Err(beichen_ordinary_deadline());
                }
                if beichen_background {
                    let wait_failure = if cancelled.load(Ordering::Acquire) {
                        Some(("background_wait_cancelled", ManagedSidecarErrorKind::RequestCancelled))
                    } else if Instant::now() >= deadline {
                        Some(("background_response_deadline", ManagedSidecarErrorKind::RequestTimedOut))
                    } else {
                        None
                    };
                    if let Some((phase, error_kind)) = wait_failure {
                        Self::emit_request_diagnostic(
                            diagnostic_observer.as_ref(),
                            diagnostic_worker_generation,
                            diagnostic_request_sequence,
                            diagnostic_operation_class,
                            phase,
                            elapsed_millis(diagnostic_started_at),
                            Some("failed"),
                            Some(error_kind),
                            None,
                        );
                        // No cancel write here: stdin can be stalled too. Only
                        // the worker's exact terminal frame settles this slot.
                        return Err(ManagedSidecarError::new(error_kind));
                    }
                }
                for frame in background_host_request_routes.completed() {
                    write_ordinary_exchange_frame(&mut running.input, &frame,
                        normal_beichen_ordinary, &mut broken_protocol)?;
                }
                if !beichen_background && cancelled.load(Ordering::Acquire) && !cancel_sent {
                    write_ordinary_exchange_frame(
                        &mut running.input,
                        &SidecarInboundFrame::Cancel(SidecarCancel {
                            protocol_version: SIDECAR_PROTOCOL_VERSION,
                            request_id: request_id.clone(),
                        }),
                        normal_beichen_ordinary,
                        &mut broken_protocol,
                    )?;
                    cancel_sent = true;
                    cancel_deadline = Some(Instant::now() + CANCEL_RESPONSE_TIMEOUT);
                    Self::emit_request_diagnostic(
                        diagnostic_observer.as_ref(),
                        diagnostic_worker_generation,
                        diagnostic_request_sequence,
                        diagnostic_operation_class,
                        "cancel_written",
                        elapsed_millis(diagnostic_started_at),
                        None,
                        None,
                        None,
                    );
                }
                if cancel_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                    let (status, _) = terminate_running_sidecar(running, termination_timeout)?;
                    let diagnostic = finish_process_diagnostic(running, status.code());
                    self.record_process_diagnostic(diagnostic);
                    self.runtime_lifetime.observe_ended();
                    self.running = None;
                    self.schedule_failure(
                        ExitCause::HealthFailed,
                        None,
                        "cancel_response_timed_out",
                    );
                    return Err(ManagedSidecarError::new(
                        ManagedSidecarErrorKind::RequestCancelled,
                    ));
                }
                if !beichen_background && Instant::now() >= deadline {
                    if normal_beichen_ordinary {
                        // The deadline may have elapsed while a write above
                        // finished. Retire at the top before doing more I/O.
                        continue;
                    }
                    let (status, _) = terminate_running_sidecar(running, termination_timeout)?;
                    let diagnostic = finish_process_diagnostic(running, status.code());
                    self.record_process_diagnostic(diagnostic);
                    self.runtime_lifetime.observe_ended();
                    self.running = None;
                    self.schedule_failure(ExitCause::HealthFailed, None, "request_timed_out");
                    return Err(ManagedSidecarError::new(
                        ManagedSidecarErrorKind::RequestTimedOut,
                    ));
                }
                let next_deadline = cancel_deadline.map_or(deadline, |cancel_deadline: Instant| {
                    cancel_deadline.min(deadline)
                });
                let receive_timeout = next_deadline
                    .saturating_duration_since(Instant::now())
                    .min(REQUEST_POLL_INTERVAL);
                if receive_timeout.is_zero() {
                    continue;
                }
                let received = receive_matching_frame_with_active_id(
                    running,
                    receive_timeout,
                    scan_deferred,
                    beichen_background.then_some(request_id.as_str()),
                    |frame| {
                        if beichen_background
                            && let SidecarOutboundFrame::HostRequest(callback) = frame
                        {
                            // The notice path uses an existing async connector
                            // route. Never run a synchronous host route in a
                            // budgeted maintenance exchange.
                            return background_host_request_routes.can_dispatch_without_sync(callback);
                        }
                        frame_is_relevant_to_request(frame, &request_id)
                    },
                );
                if let Ok((_, scan_deferred_again)) = &received {
                    scan_deferred = *scan_deferred_again;
                }
                let received = match received {
                    Ok((frame, _)) if normal_beichen_ordinary && Instant::now() >= deadline => {
                        // Preserve the boundary frame for its original owner
                        // (or retirement), but do not authorize it past the deadline.
                        if running.deferred_output.len() >= MAX_DEFERRED_OUTPUT_FRAMES {
                            Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ProtocolFailed))
                        } else {
                            running.deferred_output.push_front(Ok(frame));
                            continue;
                        }
                    }
                    other => other.map(|(frame, _)| frame),
                };
                match received {
                    Ok(SidecarOutboundFrame::Event(SidecarStreamEvent {
                        request_id: event_request_id,
                        sequence,
                        event,
                        payload,
                        ..
                    })) if event_request_id == request_id => {
                        on_event(ManagedSidecarStreamEvent {
                            sequence,
                            event,
                            payload,
                        });
                    }
                    Ok(SidecarOutboundFrame::Result(result)) if result.request_id == request_id => {
                        if beichen_background {
                            running.beichen_background.finish(&request_id);
                        }
                        return Ok(result.payload);
                    }
                    Ok(SidecarOutboundFrame::Failure(failure))
                        if failure.request_id.as_deref() == Some(request_id.as_str()) =>
                    {
                        if beichen_background {
                            running.beichen_background.finish(&request_id);
                        }
                        return Err(ManagedSidecarError::request_failure(&failure));
                    }
                    Ok(SidecarOutboundFrame::CancelAccepted(cancel))
                        if cancel.request_id == request_id => {}
                    Ok(SidecarOutboundFrame::HostRequest(host_request))
                        if !beichen_background && host_request.parent_request_id == request_id
                            && !background_host_request_routes
                                .asynchronous
                                .contains(&request_id) =>
                    {
                        Self::emit_request_diagnostic(
                            diagnostic_observer.as_ref(),
                            diagnostic_worker_generation,
                            diagnostic_request_sequence,
                            diagnostic_operation_class,
                            "host_callback_begin",
                            elapsed_millis(diagnostic_started_at),
                            None,
                            None,
                            Some("foreground"),
                        );
                        let frame = synchronous_host_response_frame(
                            &host_request,
                            invoke_host_request_handler_on_worker(|| {
                                on_host_request(&host_request)
                            }),
                        );
                        Self::emit_request_diagnostic(
                            diagnostic_observer.as_ref(),
                            diagnostic_worker_generation,
                            diagnostic_request_sequence,
                            diagnostic_operation_class,
                            "host_callback_end",
                            elapsed_millis(diagnostic_started_at),
                            None,
                            None,
                            Some("foreground"),
                        );
                        if normal_beichen_ordinary && !preserve_feedback_route && Instant::now() >= deadline {
                            // An already invoked callback is not undone. Its
                            // request-scoped reply no longer conveys authority.
                            continue;
                        }
                        write_ordinary_exchange_frame(&mut running.input, &frame,
                            normal_beichen_ordinary, &mut broken_protocol)?;
                    }
                    Ok(SidecarOutboundFrame::HostRequest(host_request)) => {
                        Self::emit_request_diagnostic(
                            diagnostic_observer.as_ref(),
                            diagnostic_worker_generation,
                            diagnostic_request_sequence,
                            diagnostic_operation_class,
                            "host_callback_begin",
                            elapsed_millis(diagnostic_started_at),
                            None,
                            None,
                            Some("background"),
                        );
                        let dispatch = background_host_request_routes.dispatch(&host_request);
                        Self::emit_request_diagnostic(
                            diagnostic_observer.as_ref(),
                            diagnostic_worker_generation,
                            diagnostic_request_sequence,
                            diagnostic_operation_class,
                            "host_callback_end",
                            elapsed_millis(diagnostic_started_at),
                            None,
                            None,
                            Some("background"),
                        );
                        if let Some(dispatch) = dispatch {
                            write_ordinary_exchange_frame(&mut running.input, &dispatch.frame,
                                normal_beichen_ordinary, &mut broken_protocol)?;
                        }
                    }
                    Ok(_) => {
                        broken_protocol = normal_beichen_ordinary.then_some(ManagedSidecarErrorKind::ProtocolFailed);
                        return Err(ManagedSidecarError {
                            failure_retryable: normal_beichen_ordinary.then_some(false),
                            ..ManagedSidecarError::new(ManagedSidecarErrorKind::ProtocolFailed)
                        });
                    }
                    Err(error) if error.kind() == ManagedSidecarErrorKind::ProtocolTimedOut => {}
                    Err(mut error) => {
                        if normal_beichen_ordinary && matches!(error.kind(),
                            ManagedSidecarErrorKind::ProtocolFailed
                            | ManagedSidecarErrorKind::ProtocolDisconnected
                            | ManagedSidecarErrorKind::ProtocolFrameTooLarge)
                        {
                            broken_protocol = Some(error.kind());
                            error.failure_retryable = Some(false);
                        }
                        return Err(error);
                    }
                }
            }
        })();
        if let Some(kind) = broken_protocol && let Some(running) = self.running.as_mut() {
            running.beichen_ordinary_recovery.protocol_failure = Some(kind);
            self.runtime_lifetime.invalidate();
            self.background_host_request_routes.clear();
        }
        let (outcome, error_kind) = match &result {
            Ok(_) => (Some("succeeded"), None),
            Err(error) => (Some("failed"), Some(error.kind())),
        };
        Self::emit_request_diagnostic(
            diagnostic_observer.as_ref(),
            diagnostic_worker_generation,
            diagnostic_request_sequence,
            diagnostic_operation_class,
            "request_finished",
            elapsed_millis(diagnostic_started_at),
            outcome,
            error_kind,
            None,
        );
        result
    }

    pub fn stop(
        &mut self,
        reason: StopReason,
    ) -> Result<ManagedSidecarStopOutcome, ManagedSidecarError> {
        self.stop_with_timeout(reason, self.config.profile.shutdown_timeout())
    }

    pub fn stop_with_timeout(
        &mut self,
        reason: StopReason,
        timeout: Duration,
    ) -> Result<ManagedSidecarStopOutcome, ManagedSidecarError> {
        let deadline = Instant::now().checked_add(timeout).ok_or_else(|| {
            ManagedSidecarError::new(ManagedSidecarErrorKind::ShutdownFailed)
        })?;
        self.stop_before(reason, deadline)
    }

    fn stop_before(
        &mut self,
        reason: StopReason,
        deadline: Instant,
    ) -> Result<ManagedSidecarStopOutcome, ManagedSidecarError> {
        self.stop_deadline = Some(deadline);
        if self.pending_startup_child.is_some() {
            return self.stop_pending_startup_child(reason, deadline);
        }
        if self.running.is_none() {
            self.set_stopped();
            self.clear_restart_budget();
            return Ok(ManagedSidecarStopOutcome::AlreadyStopped);
        }
        self.snapshot.desired = DesiredProcessState::Stopped;
        self.snapshot.phase = ProcessPhase::Stopping;
        self.snapshot.health = ProcessHealth::NotApplicable;
        self.snapshot.stop_reason = Some(reason);
        self.supervision.readiness = ManagedSidecarReadiness::Stopping;
        let stop_started_at = Instant::now();
        let force_reap_budget = deadline.saturating_duration_since(stop_started_at).min(HEALTH_POLL_INTERVAL);
        let graceful_deadline = deadline
            .checked_sub(force_reap_budget)
            .unwrap_or(stop_started_at);
        let shutdown_failed_code = self.diagnostic_code("shutdown_failed");
        let running = self
            .running
            .as_mut()
            .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::NotRunning))?;
        let mut sent_shutdown = false;
        let mut force_diagnostic = "shutdown_timed_out";
        loop {
            let status = match running.child.try_wait() {
                Ok(status) => status,
                Err(_) => {
                    force_diagnostic = "shutdown_failed";
                    break;
                }
            };
            if let Some(status) = status {
                if running.termination_requested {
                    self.record_stopped_exit_before(deadline);
                    return Ok(ManagedSidecarStopOutcome::Forced);
                }
                self.runtime_lifetime.observe_ended();
                let diagnostic = finish_process_diagnostic_before(running, status.code(), deadline);
                self.record_process_diagnostic(diagnostic);
                self.snapshot.last_exit = Some(ExitObservation {
                    cause: if status.success() {
                        ExitCause::Clean
                    } else {
                        ExitCause::ExitCode
                    },
                    exit_code: if status.success() {
                        None
                    } else {
                        status.code()
                    },
                    observed_at_ms: now_unix_ms(),
                    diagnostic_code: if status.success() {
                        None
                    } else {
                        Some(shutdown_failed_code.clone())
                    },
                });
                let success = status.success();
                self.set_stopped();
                self.clear_restart_budget();
                return if success {
                    Ok(ManagedSidecarStopOutcome::Stopped)
                } else {
                    Err(ManagedSidecarError::new(
                        ManagedSidecarErrorKind::ShutdownFailed,
                    ))
                };
            }
            if running.termination_requested || Instant::now() >= graceful_deadline {
                break;
            }
            if !sent_shutdown {
                sent_shutdown = true;
                if let Err(error) = running.input.shutdown_before(graceful_deadline) {
                    if error.kind() != ManagedSidecarErrorKind::ProtocolTimedOut {
                        force_diagnostic = "shutdown_failed";
                    }
                    break;
                }
                continue;
            }
            thread::sleep(
                graceful_deadline
                    .saturating_duration_since(Instant::now())
                    .min(HEALTH_POLL_INTERVAL),
            );
        }
        if let SidecarInput::Priority(input) = &running.input {
            // Close transport admission without changing the lifetime proofs.
            // Existing consumers reconcile unknown effects with those proofs.
            input.close_admission();
        }
        self.force_terminate_with_diagnostic_before(force_diagnostic, deadline)?;
        Ok(ManagedSidecarStopOutcome::Forced)
    }

    /// Restart the owned sidecar, forcibly terminating it only when the
    /// authenticated graceful shutdown cannot finish within its deadline.
    pub fn restart(
        &mut self,
        reason: StopReason,
    ) -> Result<ManagedSidecarStartOutcome, ManagedSidecarError> {
        if self.running.is_some() || self.pending_startup_child.is_some() {
            let stop_result = self.stop(reason);
            if stop_result.is_err()
                && (self.running.is_some() || self.pending_startup_child.is_some())
            {
                return Err(stop_result.expect_err("stop failed while process remains owned"));
            }
        }
        self.start()
    }

    #[must_use]
    pub fn snapshot(&self) -> &ManagedProcessSnapshot {
        &self.snapshot
    }

    #[must_use]
    pub fn last_process_diagnostic(&self) -> Option<&ManagedSidecarProcessDiagnostic> {
        self.last_process_diagnostic.as_ref()
    }

    #[must_use]
    pub const fn readiness(&self) -> ManagedSidecarReadiness {
        self.supervision.readiness
    }

    #[must_use]
    pub const fn worker_generation(&self) -> u64 {
        self.worker_generation
    }

    #[must_use]
    pub fn worker_generation_witness(&self) -> ManagedSidecarRuntimeWitness {
        self.runtime_lifetime.witness()
    }

    #[must_use]
    pub fn channel_state_port(&self) -> Option<ManagedSidecarChannelStatePort> {
        if !self.config.channel_state_control || self.snapshot.phase != ProcessPhase::Running
            || self.supervision.readiness != ManagedSidecarReadiness::RuntimeReady
        {
            return None;
        }
        let running = self.running.as_ref().filter(|worker| !worker.termination_requested)?;
        let SidecarInput::Priority(input) = &running.input else { return None };
        let port = input.port(self.worker_generation_witness());
        port.is_current().then_some(port)
    }

    #[must_use]
    pub fn external_sequence_port(&self) -> Option<ManagedSidecarSequencePort> {
        if !self.config.external_sequence_control || !self.shared_services_ready() {
            return None;
        }
        let running = self.running.as_ref().filter(|worker| !worker.termination_requested)?;
        let SidecarInput::Priority(input) = &running.input else { return None };
        let port = input.sequence_port(self.worker_generation_witness());
        port.is_current().then_some(port)
    }

    #[must_use]
    pub fn furnace_port(&self) -> Option<ManagedSidecarFurnacePort> {
        if !self.config.furnace_control {
            return None;
        }
        let effect_gate = self.config.profile.process_id().as_str() == "llm.workbench.sidecar";
        if if effect_gate {
            self.snapshot.phase != ProcessPhase::Running
                || self.supervision.readiness != ManagedSidecarReadiness::RuntimeReady
        } else { !self.shared_services_ready() } {
            return None;
        }
        let running = self.running.as_ref().filter(|worker| !worker.termination_requested)?;
        let SidecarInput::Priority(input) = &running.input else { return None };
        let port = input.furnace_port(self.worker_generation_witness(), effect_gate);
        port.is_current().then_some(port)
    }

    pub fn register_furnace_host_request_handler(
        &mut self, handler: impl Fn(&SidecarHostRequest) -> Result<serde_json::Value, String>
            + Send + Sync + 'static,
    ) -> Result<(), ManagedSidecarError> {
        if self.furnace_port().is_none() {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation));
        }
        let Some(running) = self.running.as_ref() else { return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::NotRunning)); };
        let SidecarInput::Priority(input) = &running.input else { return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ReservedOperation)); };
        let route = if self.config.profile.process_id().as_str() == "llm.workbench.sidecar" {
            MANAGED_SIDECAR_FURNACE_HOST_ROUTE
        } else {
            MANAGED_SIDECAR_FURNACE_EFFECT_ROUTE
        };
        input.register_furnace_host(route, Arc::new(handler))
    }

    #[must_use]
    pub fn shared_services_ready(&self) -> bool {
        self.config.profile.process_id().as_str() == "beichen.sidecar"
            && self.config.profile.bootstrap_mode() == ManagedSidecarBootstrapMode::SupervisedCoreReady
            && matches!(self.snapshot.phase, ProcessPhase::Starting | ProcessPhase::Running)
            && matches!(self.supervision.readiness,
                ManagedSidecarReadiness::Activating | ManagedSidecarReadiness::RuntimeReady)
            && self.worker_generation_witness().is_current()
            && self.running.as_ref().is_some_and(|worker| !worker.termination_requested)
            && self.last_health_snapshot.as_ref().is_some_and(|snapshot| {
                snapshot.shared_services_ready && snapshot.worker_generation == self.worker_generation
                    && snapshot.data_generation == self.supervision.data_generation
            })
    }

    fn host_request_allowed(&self, request: &SidecarHostRequest) -> bool {
        self.config.profile.bootstrap_mode() == ManagedSidecarBootstrapMode::LegacyRuntimeReady
            || self.supervision.readiness == ManagedSidecarReadiness::RuntimeReady
            || (self.shared_services_ready() && shared_service_host_request(request))
    }

    #[must_use]
    pub fn workbench_sequence_gate_port(&self) -> Option<ManagedSidecarSequenceGatePort> {
        if !self.config.workbench_sequence_gate || self.snapshot.phase != ProcessPhase::Running
            || self.supervision.readiness != ManagedSidecarReadiness::RuntimeReady
        {
            return None;
        }
        let running = self.running.as_ref().filter(|worker| !worker.termination_requested)?;
        let SidecarInput::Priority(input) = &running.input else { return None };
        let port = ManagedSidecarSequenceGatePort::new(input.sequence_port(self.worker_generation_witness()));
        port.is_current().then_some(port)
    }

    #[must_use]
    pub fn last_health_snapshot(&self) -> Option<&ManagedSidecarHealthSnapshot> {
        self.last_health_snapshot.as_ref()
    }

    #[must_use]
    pub fn supervision_snapshot(&self) -> ManagedSidecarSupervisionSnapshot {
        ManagedSidecarSupervisionSnapshot {
            readiness: self.supervision.readiness,
            stall_state: self.supervision.stall_state,
            worker_generation: self.worker_generation,
            data_generation: self.supervision.data_generation.clone(),
            consecutive_health_failures: self.supervision.consecutive_health_failures,
            last_health_observed_at_unix_ms: self.supervision.last_health_observed_at_unix_ms,
            last_progress_observed_at_unix_ms: self.supervision.last_progress_observed_at_unix_ms,
            progress_sequence: self.supervision.progress_sequence,
            stage: self.supervision.stage.clone(),
            control_in_flight: self
                .supervision
                .control_in_flight
                .as_ref()
                .map(|control| control.command().to_owned()),
            process_tree_contained: self
                .running
                .as_ref()
                .is_some_and(|running| running._job.is_some() || matches!(&running.input, SidecarInput::Priority(input) if input.contained())),
        }
    }

    pub fn begin_supervised_load(
        &mut self,
        data_generation: impl Into<String>,
        receipt_sha256: impl Into<String>,
    ) -> Result<ManagedSidecarBootstrapControlAck, ManagedSidecarError> {
        self.begin_supervised_load_with_native_conversation_reset(
            data_generation,
            receipt_sha256,
            None,
        )
    }

    pub fn begin_supervised_load_with_native_conversation_reset(
        &mut self,
        data_generation: impl Into<String>,
        receipt_sha256: impl Into<String>,
        native_conversation_reset_owner_id: Option<&str>,
    ) -> Result<ManagedSidecarBootstrapControlAck, ManagedSidecarError> {
        self.begin_supervised_load_bound(data_generation, receipt_sha256, None, native_conversation_reset_owner_id)
    }

    pub fn begin_supervised_load_with_native_owner(
        &mut self,
        data_generation: impl Into<String>,
        receipt_sha256: impl Into<String>,
        owner_id: &str,
        reset_native_conversations: bool,
    ) -> Result<ManagedSidecarBootstrapControlAck, ManagedSidecarError> {
        self.begin_supervised_load_bound(
            data_generation, receipt_sha256, Some(owner_id),
            reset_native_conversations.then_some(owner_id),
        )
    }

    fn begin_supervised_load_bound(
        &mut self,
        data_generation: impl Into<String>,
        receipt_sha256: impl Into<String>,
        native_owner_person_id: Option<&str>,
        native_conversation_reset_owner_id: Option<&str>,
    ) -> Result<ManagedSidecarBootstrapControlAck, ManagedSidecarError> {
        self.require_supervised_state(ManagedSidecarReadiness::CoreReady)?;
        let data_generation = data_generation.into();
        let receipt_sha256 = receipt_sha256.into();
        if !valid_bootstrap_id(&data_generation)
            || !valid_sha256(&receipt_sha256)
            || native_conversation_reset_owner_id.is_some_and(|owner| !valid_bootstrap_id(owner))
            || native_owner_person_id.is_some_and(|owner| !valid_bootstrap_id(owner))
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::BootstrapControlInvalidState,
            ));
        }
        self.supervision.control_in_flight = Some(BootstrapControlInFlight::BeginLoad {
            data_generation: data_generation.clone(),
        });
        let payload = bootstrap_begin_load_payload(
            self.worker_generation,
            &data_generation,
            &receipt_sha256,
            native_owner_person_id,
            native_conversation_reset_owner_id,
        );
        let ack = match self.send_bootstrap_control(
            "begin_load",
            payload,
            &["loading", "awaiting_grant", "start_failed"],
        ) {
            Ok(ack) => ack,
            Err(error) => {
                self.clear_definitive_control_failure(error.kind());
                return Err(error);
            }
        };
        self.supervision.control_in_flight = None;
        self.supervision.data_generation = Some(data_generation);
        self.mark_loading_state(ManagedSidecarReadiness::Loading);
        Ok(ack)
    }

    pub fn grant_supervised_effects(
        &mut self,
        receipt_sha256: impl Into<String>,
    ) -> Result<ManagedSidecarBootstrapControlAck, ManagedSidecarError> {
        self.require_supervised_state(ManagedSidecarReadiness::AwaitingEffectsGrant)?;
        if self.supervision.data_generation.is_none() {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::BootstrapControlInvalidState,
            ));
        }
        let receipt_sha256 = receipt_sha256.into();
        if !valid_sha256(&receipt_sha256) {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::BootstrapControlInvalidState,
            ));
        }
        self.supervision.control_in_flight = Some(BootstrapControlInFlight::GrantEffects);
        let ack = match self.send_bootstrap_control(
            "grant_effects",
            json!({
                "contract": MANAGED_SIDECAR_BOOTSTRAP_CONTROL_CONTRACT,
                "command": "grant_effects",
                "worker_generation": self.worker_generation,
                "receipt_sha256": receipt_sha256,
            }),
            &["activating", "ready", "start_failed"],
        ) {
            Ok(ack) => ack,
            Err(error) => {
                self.clear_definitive_control_failure(error.kind());
                return Err(error);
            }
        };
        self.supervision.control_in_flight = None;
        self.mark_loading_state(ManagedSidecarReadiness::Activating);
        Ok(ack)
    }

    pub fn cancel_supervised_loading(
        &mut self,
        reason_code: impl Into<String>,
    ) -> Result<ManagedSidecarBootstrapControlAck, ManagedSidecarError> {
        self.require_supervised()?;
        if self.supervision.control_in_flight.is_some()
            || !matches!(
                self.supervision.readiness,
                ManagedSidecarReadiness::Loading
                    | ManagedSidecarReadiness::AwaitingEffectsGrant
                    | ManagedSidecarReadiness::Activating
            )
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::BootstrapControlInvalidState,
            ));
        }
        let reason_code = reason_code.into();
        if !valid_reason_code(&reason_code) {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::BootstrapControlInvalidState,
            ));
        }
        self.retire_bootstrap_health();
        self.supervision.control_in_flight = Some(BootstrapControlInFlight::CancelLoading);
        let ack = match self.send_bootstrap_control(
            "cancel_loading",
            json!({
                "contract": MANAGED_SIDECAR_BOOTSTRAP_CONTROL_CONTRACT,
                "command": "cancel_loading",
                "worker_generation": self.worker_generation,
                "reason_code": reason_code,
            }),
            &["stopping"],
        ) {
            Ok(ack) => ack,
            Err(error) => {
                self.clear_definitive_control_failure(error.kind());
                return Err(error);
            }
        };
        self.supervision.control_in_flight = None;
        self.supervision.readiness = ManagedSidecarReadiness::Stopping;
        if self.last_health_snapshot.as_ref().is_some_and(|snapshot| snapshot.shared_services_ready) {
            self.runtime_lifetime.invalidate();
        }
        self.supervision.stall_state = ManagedSidecarStallState::CancellationRequested;
        self.supervision.cancellation_requested_at = Some(Instant::now());
        Ok(ack)
    }

    fn require_supervised(&self) -> Result<(), ManagedSidecarError> {
        if self.config.profile.bootstrap_mode() != ManagedSidecarBootstrapMode::SupervisedCoreReady
            || self.config.profile.bootstrap_contract().is_none()
            || self.config.profile.supervision_policy().is_none()
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::BootstrapControlUnavailable,
            ));
        }
        Ok(())
    }

    fn clear_definitive_control_failure(&mut self, kind: ManagedSidecarErrorKind) {
        if matches!(
            kind,
            ManagedSidecarErrorKind::NotRunning
                | ManagedSidecarErrorKind::RandomUnavailable
                | ManagedSidecarErrorKind::HealthCheckFailed
                | ManagedSidecarErrorKind::BootstrapControlRejected
        ) {
            self.supervision.control_in_flight = None;
        }
    }

    fn require_supervised_state(
        &self,
        expected: ManagedSidecarReadiness,
    ) -> Result<(), ManagedSidecarError> {
        self.require_supervised()?;
        if self.supervision.readiness != expected || self.supervision.control_in_flight.is_some() {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::BootstrapControlInvalidState,
            ));
        }
        Ok(())
    }

    fn send_bootstrap_control(
        &mut self,
        command: &str,
        payload: serde_json::Value,
        allowed_runtime_states: &[&str],
    ) -> Result<ManagedSidecarBootstrapControlAck, ManagedSidecarError> {
        self.require_supervised()?;
        if self.pending_startup_child.is_some()
            || self
                .running
                .as_ref()
                .is_some_and(|running| running.termination_requested)
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::ShutdownTimedOut,
            ));
        }
        if self.process_exited()? {
            self.record_unexpected_exit();
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::NotRunning,
            ));
        }
        let request_id = format!(
            "bootstrap-{}-{command}-{}",
            self.worker_generation,
            random_hex(8)?
        );
        let request = SidecarRequest {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            request_id: request_id.clone(),
            operation: MANAGED_SIDECAR_BOOTSTRAP_CONTROL_OPERATION.to_owned(),
            trace: TraceContext::root(random_hex(16)?, random_hex(8)?).map_err(|_| {
                ManagedSidecarError::new(ManagedSidecarErrorKind::RandomUnavailable)
            })?,
            payload,
            max_output_bytes: BOOTSTRAP_CONTROL_MAX_OUTPUT_BYTES,
        };
        let timeout = self.config.profile.health_timeout();
        let running = self
            .running
            .as_mut()
            .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::NotRunning))?;
        write_frame(&mut running.input, &SidecarInboundFrame::Request(request))?;
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::ProtocolTimedOut))?;
        let mut scan_deferred = true;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::ProtocolTimedOut,
                ));
            }
            let (frame, scan_deferred_again) =
                receive_matching_frame(running, remaining, scan_deferred, |frame| {
                    frame_is_relevant_to_request(frame, &request_id)
                })?;
            scan_deferred = scan_deferred_again;
            match frame {
                SidecarOutboundFrame::Result(result) if result.request_id == request_id => {
                    return parse_bootstrap_control_ack(
                        result.payload,
                        command,
                        self.worker_generation,
                        allowed_runtime_states,
                    );
                }
                SidecarOutboundFrame::Failure(failure)
                    if failure.request_id.as_deref() == Some(request_id.as_str()) =>
                {
                    return Err(ManagedSidecarError::bootstrap_control_failure(&failure));
                }
                SidecarOutboundFrame::Event(event) if event.request_id == request_id => {}
                SidecarOutboundFrame::HostRequest(host_request) => {
                    write_frame(
                        &mut running.input,
                        &host_failure_frame(&host_request, HOST_GATEWAY_UNAVAILABLE_CODE),
                    )?;
                }
                _ => {
                    return Err(ManagedSidecarError::new(
                        ManagedSidecarErrorKind::ProtocolFailed,
                    ));
                }
            }
        }
    }

    fn mark_loading_state(&mut self, readiness: ManagedSidecarReadiness) {
        let now = Instant::now();
        self.supervision.readiness = readiness;
        if self.config.profile.process_id().as_str() == "beichen.sidecar"
            && self.config.profile.bootstrap_mode() == ManagedSidecarBootstrapMode::SupervisedCoreReady
            && self.config.startup_option_value("--worker-mode").unwrap_or("normal") == "normal"
            && matches!(readiness, ManagedSidecarReadiness::Loading | ManagedSidecarReadiness::Activating)
            && !self.supervision.bootstrap_health_polls.as_ref().is_some_and(|polls| {
                polls.worker_generation == self.worker_generation && polls.readiness == readiness
            })
        {
            // Only a validated begin_load or grant_effects acknowledgement reaches here.
            self.supervision.bootstrap_health_polls = Some(BootstrapHealthPolls {
                worker_generation: self.worker_generation,
                readiness,
                next_at: now + BOOTSTRAP_HEALTH_SPACING,
                remaining: BOOTSTRAP_HEALTH_ATTEMPTS_PER_ACK,
            });
        }
        if readiness == ManagedSidecarReadiness::RuntimeReady
            && self.config.profile.bootstrap_mode()
                == ManagedSidecarBootstrapMode::AuthenticatedRuntimeLoading
        {
            self.consecutive_startup_failures = 0;
        }
        self.supervision.stall_state = ManagedSidecarStallState::Monitoring;
        self.supervision.progress_changed_at = Some(now);
        self.supervision.stall_probe_started_at = None;
        self.supervision.cancellation_requested_at = None;
        self.snapshot.phase = ProcessPhase::Starting;
        self.snapshot.health = ProcessHealth::Pending;
        self.healthy_since = None;
    }

    fn apply_health_snapshot(
        &mut self,
        snapshot: ManagedSidecarHealthSnapshot,
    ) -> Result<(), ManagedSidecarError> {
        let readiness = readiness_from_health(&snapshot, self.config.profile.bootstrap_mode())?;
        if self.config.profile.bootstrap_mode()
            == ManagedSidecarBootstrapMode::AuthenticatedRuntimeLoading
            && (self.initialization_expired()
                || !matches!(
                    (self.supervision.readiness, readiness),
                    (
                        ManagedSidecarReadiness::Starting | ManagedSidecarReadiness::Loading,
                        ManagedSidecarReadiness::Loading
                            | ManagedSidecarReadiness::RuntimeReady
                            | ManagedSidecarReadiness::Failed
                    ) | (
                        ManagedSidecarReadiness::RuntimeReady,
                        ManagedSidecarReadiness::RuntimeReady | ManagedSidecarReadiness::Failed
                    ) | (
                        ManagedSidecarReadiness::Failed,
                        ManagedSidecarReadiness::Failed
                    )
                ))
        {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::BootstrapStateInvalid,
            ));
        }
        if self.config.profile.bootstrap_mode() == ManagedSidecarBootstrapMode::SupervisedCoreReady
        {
            let control_in_flight = self.supervision.control_in_flight.clone();
            let expected_worker_mode = self
                .config
                .startup_option_value("--worker-mode")
                .unwrap_or("normal");
            let expected_incident_id = self.config.startup_option_value("--incident-id");
            if snapshot.worker_mode.as_deref() != Some(expected_worker_mode)
                || snapshot.incident_id.as_deref() != expected_incident_id
            {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::BootstrapStateInvalid,
                ));
            }
            if !valid_readiness_transition(
                self.supervision.readiness,
                readiness,
                control_in_flight.as_ref(),
            ) {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::BootstrapStateInvalid,
                ));
            }
            let pending_data_generation = match control_in_flight.as_ref() {
                Some(BootstrapControlInFlight::BeginLoad { data_generation }) => {
                    Some(data_generation)
                }
                _ => None,
            };
            let expected_data_generation = self
                .supervision
                .data_generation
                .as_ref()
                .or(pending_data_generation);
            match (expected_data_generation, &snapshot.data_generation) {
                (Some(expected), Some(actual)) if expected == actual => {}
                (None, None) if readiness == ManagedSidecarReadiness::CoreReady => {}
                _ => {
                    return Err(ManagedSidecarError::new(
                        ManagedSidecarErrorKind::BootstrapStateInvalid,
                    ));
                }
            }
            if self.last_health_snapshot.as_ref().is_some_and(|previous| {
                previous.worker_generation == snapshot.worker_generation && previous.shared_services_ready
            }) && !snapshot.shared_services_ready {
                if matches!(readiness, ManagedSidecarReadiness::Activating | ManagedSidecarReadiness::RuntimeReady) {
                    return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::BootstrapStateInvalid));
                }
                self.runtime_lifetime.invalidate();
            }
        }

        let now = Instant::now();
        let progress_changed = match (
            self.supervision.progress_sequence,
            snapshot.progress_sequence,
        ) {
            (Some(previous), Some(current)) if current < previous => {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::BootstrapStateInvalid,
                ));
            }
            (Some(previous), Some(current)) => current > previous,
            (None, Some(_)) => true,
            _ => false,
        };
        // Publish only a snapshot that has passed the complete worker/profile,
        // generation, transition, and progress-sequence validation. An invalid
        // frame must not become an authorization input for private controls.
        self.last_health_snapshot = Some(snapshot.clone());
        if progress_changed {
            self.supervision.progress_changed_at = Some(now);
            self.supervision.last_progress_observed_at_unix_ms = Some(snapshot.observed_at_unix_ms);
            self.supervision.stall_probe_started_at = None;
            if self.supervision.stall_state != ManagedSidecarStallState::CancellationRequested {
                self.supervision.cancellation_requested_at = None;
            }
        }
        self.supervision.readiness = readiness;
        self.supervision.last_health_observed_at_unix_ms = Some(snapshot.observed_at_unix_ms);
        self.supervision.progress_sequence = snapshot.progress_sequence;
        self.supervision.stage.clone_from(&snapshot.stage);
        self.reconcile_in_flight_control(readiness);
        match readiness {
            ManagedSidecarReadiness::Loading | ManagedSidecarReadiness::Activating => {
                if self.supervision.progress_changed_at.is_none() {
                    self.supervision.progress_changed_at = Some(now);
                }
                if progress_changed
                    || self.supervision.stall_state == ManagedSidecarStallState::NotApplicable
                {
                    self.supervision.stall_state = ManagedSidecarStallState::Monitoring;
                }
            }
            ManagedSidecarReadiness::Stopping
                if self.supervision.stall_state
                    == ManagedSidecarStallState::CancellationRequested => {}
            _ => {
                self.supervision.stall_state = ManagedSidecarStallState::NotApplicable;
                self.supervision.progress_changed_at = None;
                self.supervision.stall_probe_started_at = None;
                self.supervision.cancellation_requested_at = None;
            }
        }
        Ok(())
    }

    fn initialization_expired(&self) -> bool {
        self.config
            .profile
            .runtime_initialization_timeout
            .is_some_and(|timeout| {
                self.supervision.readiness != ManagedSidecarReadiness::RuntimeReady
                    && self
                        .supervision
                        .initialization_started_at
                        .is_some_and(|started| started.elapsed() >= timeout)
            })
    }

    fn reconcile_in_flight_control(&mut self, readiness: ManagedSidecarReadiness) {
        let Some(control) = self.supervision.control_in_flight.clone() else {
            return;
        };
        match control {
            BootstrapControlInFlight::BeginLoad { data_generation }
                if matches!(
                    readiness,
                    ManagedSidecarReadiness::Loading
                        | ManagedSidecarReadiness::AwaitingEffectsGrant
                        | ManagedSidecarReadiness::Failed
                ) =>
            {
                self.supervision.data_generation = Some(data_generation);
                self.supervision.control_in_flight = None;
            }
            BootstrapControlInFlight::GrantEffects
                if matches!(
                    readiness,
                    ManagedSidecarReadiness::Activating
                        | ManagedSidecarReadiness::RuntimeReady
                        | ManagedSidecarReadiness::Failed
                ) =>
            {
                self.supervision.control_in_flight = None;
            }
            BootstrapControlInFlight::CancelLoading
                if readiness == ManagedSidecarReadiness::Stopping =>
            {
                self.supervision.control_in_flight = None;
                self.supervision.stall_state = ManagedSidecarStallState::CancellationRequested;
                self.supervision.cancellation_requested_at = Some(Instant::now());
            }
            BootstrapControlInFlight::CancelLoading
                if readiness == ManagedSidecarReadiness::Failed =>
            {
                self.supervision.control_in_flight = None;
            }
            _ => {}
        }
    }

    fn evaluate_stall(
        &mut self,
    ) -> Result<Option<ManagedSidecarMaintenanceOutcome>, ManagedSidecarError> {
        let Some(policy) = self.config.profile.supervision_policy() else {
            return Ok(None);
        };
        let now = Instant::now();
        if self.supervision.stall_state == ManagedSidecarStallState::CancellationRequested {
            if self
                .supervision
                .cancellation_requested_at
                .is_some_and(|started| started.elapsed() >= policy.cancellation_grace())
            {
                self.terminate_running_and_capture_diagnostic()?;
                self.schedule_failure(ExitCause::HealthFailed, None, "bootstrap_stalled");
                return Ok(Some(ManagedSidecarMaintenanceOutcome::WorkerIsolated));
            }
            return Ok(None);
        }
        if !matches!(
            self.supervision.readiness,
            ManagedSidecarReadiness::Loading | ManagedSidecarReadiness::Activating
        ) {
            return Ok(None);
        }
        match self.supervision.stall_state {
            ManagedSidecarStallState::NotApplicable => {
                self.supervision.stall_state = ManagedSidecarStallState::Monitoring;
                self.supervision.progress_changed_at = Some(now);
                Ok(None)
            }
            ManagedSidecarStallState::Monitoring => {
                if self
                    .supervision
                    .progress_changed_at
                    .is_some_and(|progress| progress.elapsed() >= policy.stall_lease())
                {
                    self.supervision.stall_state = ManagedSidecarStallState::Probe;
                    self.supervision.stall_probe_started_at = Some(now);
                    Ok(Some(ManagedSidecarMaintenanceOutcome::StallProbeRequired))
                } else {
                    Ok(None)
                }
            }
            ManagedSidecarStallState::Probe => {
                if self
                    .supervision
                    .stall_probe_started_at
                    .is_none_or(|started| started.elapsed() < policy.stall_probe())
                {
                    return Ok(None);
                }
                match self.cancel_supervised_loading("beichen.bootstrap_stalled") {
                    Ok(_) => Ok(Some(
                        ManagedSidecarMaintenanceOutcome::LoadingCancellationRequested,
                    )),
                    Err(_) => {
                        self.terminate_running_and_capture_diagnostic()?;
                        self.schedule_failure(
                            ExitCause::HealthFailed,
                            None,
                            "bootstrap_stall_cancel_failed",
                        );
                        Ok(Some(ManagedSidecarMaintenanceOutcome::WorkerIsolated))
                    }
                }
            }
            ManagedSidecarStallState::CancellationRequested => Ok(None),
        }
    }

    fn process_exited(&mut self) -> Result<bool, ManagedSidecarError> {
        let Some(running) = self.running.as_mut() else {
            return Ok(true);
        };
        let status = running.child.try_wait().map_err(|error| {
            ManagedSidecarError::io(ManagedSidecarErrorKind::HealthCheckFailed, error)
        })?;
        if status.is_some() {
            self.runtime_lifetime.observe_ended();
        }
        Ok(status.is_some())
    }

    fn terminate_startup_child(
        &mut self,
        mut child: Child,
        job: Option<KillOnCloseJob>,
        failure_cause: ExitCause,
        diagnostic_suffix: &'static str,
    ) -> Result<(), ManagedSidecarError> {
        match terminate_child(&mut child, self.config.profile.shutdown_timeout()) {
            Ok(ChildTerminationOutcome::Exited { .. }) => {
                self.runtime_lifetime.observe_ended();
                self.record_start_failure(failure_cause, diagnostic_suffix);
                Ok(())
            }
            Ok(ChildTerminationOutcome::TimedOut) => {
                self.pending_startup_child = Some(PendingStartupChild {
                    _job: job,
                    child,
                    failure_cause,
                    diagnostic_suffix,
                });
                Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::ShutdownTimedOut,
                ))
            }
            Err(error) => {
                self.pending_startup_child = Some(PendingStartupChild {
                    _job: job,
                    child,
                    failure_cause,
                    diagnostic_suffix,
                });
                Err(ManagedSidecarError::io(
                    ManagedSidecarErrorKind::ShutdownFailed,
                    error,
                ))
            }
        }
    }

    fn terminate_failed_start(
        &mut self,
        mut running: RunningSidecar,
        failure_cause: ExitCause,
        diagnostic_suffix: &'static str,
    ) -> Result<ManagedSidecarProcessDiagnostic, ManagedSidecarError> {
        match terminate_child(&mut running.child, self.config.profile.shutdown_timeout()) {
            Ok(ChildTerminationOutcome::Exited { status, .. }) => {
                self.runtime_lifetime.observe_ended();
                let diagnostic = finish_process_diagnostic(&mut running, status.code());
                self.record_process_diagnostic(diagnostic.clone());
                self.record_start_failure(failure_cause, diagnostic_suffix);
                Ok(diagnostic)
            }
            Ok(ChildTerminationOutcome::TimedOut) => {
                running.termination_requested = true;
                self.running = Some(running);
                Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::ShutdownTimedOut,
                ))
            }
            Err(error) => {
                running.termination_requested = true;
                self.running = Some(running);
                Err(ManagedSidecarError::io(
                    ManagedSidecarErrorKind::ShutdownFailed,
                    error,
                ))
            }
        }
    }

    fn reap_pending_startup_child(&mut self) -> Result<bool, ManagedSidecarError> {
        let Some(pending) = self.pending_startup_child.as_mut() else {
            return Ok(true);
        };
        let Some(status) = pending.child.try_wait().map_err(|error| {
            ManagedSidecarError::io(ManagedSidecarErrorKind::ShutdownFailed, error)
        })?
        else {
            return Ok(false);
        };
        let pending = self
            .pending_startup_child
            .take()
            .expect("pending startup child exists");
        self.runtime_lifetime.observe_ended();
        if self.snapshot.desired == DesiredProcessState::Stopped {
            self.snapshot.last_exit = Some(ExitObservation {
                cause: ExitCause::Terminated,
                exit_code: None,
                observed_at_ms: now_unix_ms(),
                diagnostic_code: Some(self.diagnostic_code(pending.diagnostic_suffix)),
            });
            self.set_stopped();
            self.clear_restart_budget();
        } else {
            self.snapshot.operating_system_pid = None;
            self.record_start_failure(pending.failure_cause, pending.diagnostic_suffix);
        }
        let _ = status;
        Ok(true)
    }

    fn stop_pending_startup_child(
        &mut self,
        reason: StopReason,
        deadline: Instant,
    ) -> Result<ManagedSidecarStopOutcome, ManagedSidecarError> {
        self.snapshot.desired = DesiredProcessState::Stopped;
        self.snapshot.phase = ProcessPhase::Stopping;
        self.snapshot.health = ProcessHealth::NotApplicable;
        self.snapshot.stop_reason = Some(reason);
        self.supervision.readiness = ManagedSidecarReadiness::Stopping;
        // Already issued shared ports must close before the shutdown frame,
        // not only when process exit is observed.
        self.runtime_lifetime.invalidate();
        let outcome = {
            let pending = self
                .pending_startup_child
                .as_mut()
                .expect("pending startup child exists");
            terminate_child_before(&mut pending.child, deadline)
        };
        match outcome {
            Ok(ChildTerminationOutcome::Exited { status, terminated }) => {
                self.runtime_lifetime.observe_ended();
                let diagnostic_suffix = self
                    .pending_startup_child
                    .as_ref()
                    .expect("pending startup child exists")
                    .diagnostic_suffix;
                self.pending_startup_child = None;
                let cause = if terminated {
                    ExitCause::Terminated
                } else if status.success() {
                    ExitCause::Clean
                } else {
                    ExitCause::ExitCode
                };
                self.snapshot.last_exit = Some(ExitObservation {
                    cause,
                    exit_code: (cause == ExitCause::ExitCode)
                        .then(|| status.code())
                        .flatten(),
                    observed_at_ms: now_unix_ms(),
                    diagnostic_code: (cause != ExitCause::Clean)
                        .then(|| self.diagnostic_code(diagnostic_suffix)),
                });
                self.set_stopped();
                self.clear_restart_budget();
                Ok(if terminated {
                    ManagedSidecarStopOutcome::Forced
                } else {
                    ManagedSidecarStopOutcome::Stopped
                })
            }
            Ok(ChildTerminationOutcome::TimedOut) => Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::ShutdownTimedOut,
            )),
            Err(error) => Err(ManagedSidecarError::io(
                ManagedSidecarErrorKind::ShutdownFailed,
                error,
            )),
        }
    }

    fn record_stopped_exit(&mut self) {
        self.record_stopped_exit_before(Instant::now() + HEALTH_POLL_INTERVAL);
    }

    fn record_stopped_exit_before(&mut self, deadline: Instant) {
        let Some(running) = self.running.as_mut() else {
            self.set_stopped();
            self.clear_restart_budget();
            return;
        };
        let status = running.child.try_wait().ok().flatten();
        if status.is_some() {
            self.runtime_lifetime.observe_ended();
        }
        let terminated = running.termination_requested;
        let exit_code = status.as_ref().and_then(std::process::ExitStatus::code);
        let diagnostic = finish_process_diagnostic_before(running, exit_code, deadline);
        self.record_process_diagnostic(diagnostic);
        let cause = if terminated {
            ExitCause::Terminated
        } else if status
            .as_ref()
            .is_some_and(std::process::ExitStatus::success)
        {
            ExitCause::Clean
        } else if status.is_some() {
            ExitCause::ExitCode
        } else {
            ExitCause::Lost
        };
        self.snapshot.last_exit = Some(ExitObservation {
            cause,
            exit_code: (cause == ExitCause::ExitCode)
                .then_some(exit_code)
                .flatten(),
            observed_at_ms: now_unix_ms(),
            diagnostic_code: (cause != ExitCause::Clean)
                .then(|| self.diagnostic_code("shutdown_failed")),
        });
        self.set_stopped();
        self.clear_restart_budget();
    }

    fn force_terminate_with_diagnostic_before(
        &mut self,
        diagnostic_suffix: &str,
        deadline: Instant,
    ) -> Result<(), ManagedSidecarError> {
        if self.running.is_none() {
            self.set_stopped();
            self.clear_restart_budget();
            return Ok(());
        }
        let (status, terminated) =
            self.terminate_running_and_capture_diagnostic_before(deadline)?;
        let cause = if terminated {
            ExitCause::Terminated
        } else if status.success() {
            ExitCause::Clean
        } else {
            ExitCause::ExitCode
        };
        self.snapshot.last_exit = Some(ExitObservation {
            cause,
            exit_code: (cause == ExitCause::ExitCode)
                .then(|| status.code())
                .flatten(),
            observed_at_ms: now_unix_ms(),
            diagnostic_code: Some(self.diagnostic_code(diagnostic_suffix)),
        });
        self.set_stopped();
        self.clear_restart_budget();
        Ok(())
    }

    fn terminate_running_and_capture_diagnostic(
        &mut self,
    ) -> Result<(std::process::ExitStatus, bool), ManagedSidecarError> {
        self.terminate_running_and_capture_diagnostic_before(
            Instant::now() + self.config.profile.shutdown_timeout(),
        )
    }

    fn terminate_running_and_capture_diagnostic_before(
        &mut self,
        deadline: Instant,
    ) -> Result<(std::process::ExitStatus, bool), ManagedSidecarError> {
        let running = self
            .running
            .as_mut()
            .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::NotRunning))?;
        let (status, terminated) = terminate_running_sidecar_before(running, deadline)?;
        self.runtime_lifetime.observe_ended();
        let diagnostic = finish_process_diagnostic_before(running, status.code(), deadline);
        self.record_process_diagnostic(diagnostic);
        Ok((status, terminated))
    }

    fn record_unexpected_exit(&mut self) {
        let status = self
            .running
            .as_mut()
            .and_then(|running| running.child.try_wait().ok().flatten());
        if status.is_some() {
            self.runtime_lifetime.observe_ended();
        }
        let exit_code = status.and_then(|status| status.code());
        if let Some(running) = self.running.as_mut() {
            let diagnostic = finish_process_diagnostic(running, exit_code);
            self.record_process_diagnostic(diagnostic);
        }
        self.schedule_failure(
            if exit_code.is_some() {
                ExitCause::ExitCode
            } else {
                ExitCause::Lost
            },
            exit_code,
            "process_exited",
        );
    }

    fn record_start_failure(&mut self, cause: ExitCause, diagnostic_suffix: &str) {
        self.schedule_failure(cause, None, diagnostic_suffix);
        if self.config.profile.bootstrap_mode()
            != ManagedSidecarBootstrapMode::AuthenticatedRuntimeLoading
        {
            self.record_startup_failure_budget();
        }
    }

    fn record_startup_failure_budget(&mut self) {
        if let Some(limit) = self.config.profile.legacy_startup_retry_limit {
            self.consecutive_startup_failures = self.consecutive_startup_failures.saturating_add(1);
            if self.consecutive_startup_failures > limit {
                self.snapshot.phase = ProcessPhase::RestartExhausted;
                self.snapshot.next_restart_at_ms = None;
            }
        }
    }

    fn schedule_failure(
        &mut self,
        cause: ExitCause,
        exit_code: Option<i32>,
        diagnostic_suffix: &str,
    ) {
        let staged_startup_failure = self.config.profile.bootstrap_mode()
            == ManagedSidecarBootstrapMode::AuthenticatedRuntimeLoading
            && self.snapshot.phase == ProcessPhase::Starting;
        self.close_protocol();
        // A restarted sidecar must not inherit a callback authorization from
        // the previous process. New work must register a fresh parent route.
        self.background_host_request_routes.clear();
        self.healthy_since = None;
        self.supervision.readiness = ManagedSidecarReadiness::Failed;
        self.supervision.stall_state = ManagedSidecarStallState::NotApplicable;
        self.supervision.control_in_flight = None;
        self.snapshot.desired = DesiredProcessState::Running;
        self.snapshot.health = ProcessHealth::NotApplicable;
        self.snapshot.operating_system_pid = None;
        self.snapshot.stop_reason = None;
        let observed_at_unix_ms = now_unix_ms();
        let diagnostic_code = self.diagnostic_code(diagnostic_suffix);
        self.snapshot.last_exit = Some(ExitObservation {
            cause,
            exit_code,
            observed_at_ms: observed_at_unix_ms,
            diagnostic_code: Some(diagnostic_code.clone()),
        });
        self.retain_failure_observation(cause, exit_code, diagnostic_code, observed_at_unix_ms);
        match self
            .restart_budget
            .record_failure(RESTART_POLICY, self.now_ms())
        {
            RestartDecision::RestartAfter { delay_ms, attempt } => {
                self.snapshot.phase = ProcessPhase::RestartBackoff;
                self.snapshot.restart_attempts_in_window = attempt;
                self.snapshot.next_restart_at_ms = Some(self.now_ms().saturating_add(delay_ms));
            }
            RestartDecision::Exhausted { .. } => {
                self.snapshot.phase = ProcessPhase::RestartExhausted;
                self.snapshot.restart_attempts_in_window =
                    u32::try_from(self.restart_budget.attempts_in_window()).unwrap_or(u32::MAX);
                self.snapshot.next_restart_at_ms = None;
            }
        }
        if staged_startup_failure {
            self.record_startup_failure_budget();
        }
    }

    fn record_blocked(&mut self, diagnostic_suffix: &str) {
        self.close_protocol();
        self.background_host_request_routes.clear();
        self.healthy_since = None;
        self.supervision.readiness = ManagedSidecarReadiness::Failed;
        self.supervision.stall_state = ManagedSidecarStallState::NotApplicable;
        self.supervision.control_in_flight = None;
        self.snapshot.desired = DesiredProcessState::Running;
        self.snapshot.phase = ProcessPhase::RestartExhausted;
        self.snapshot.health = ProcessHealth::NotApplicable;
        self.snapshot.operating_system_pid = None;
        self.snapshot.next_restart_at_ms = None;
        self.snapshot.stop_reason = None;
        let observed_at_unix_ms = now_unix_ms();
        let diagnostic_code = self.diagnostic_code(diagnostic_suffix);
        self.snapshot.last_exit = Some(ExitObservation {
            cause: ExitCause::HealthFailed,
            exit_code: None,
            observed_at_ms: observed_at_unix_ms,
            diagnostic_code: Some(diagnostic_code.clone()),
        });
        self.retain_failure_observation(
            ExitCause::HealthFailed,
            None,
            diagnostic_code,
            observed_at_unix_ms,
        );
    }

    fn close_protocol(&mut self) {
        self.runtime_lifetime.invalidate();
        if let Some(mut running) = self.running.take() {
            // Failure reporting is not another graceful exchange. Only the
            // still-owned process handle may be terminated here.
            if matches!(terminate_child_before(&mut running.child, Instant::now()),
                Ok(ChildTerminationOutcome::Exited { .. })) {
                self.runtime_lifetime.observe_ended();
            }
            let _ = running.input.retire();
        }
    }

    fn clear_restart_budget(&mut self) {
        self.restart_budget.clear();
        self.consecutive_startup_failures = 0;
        self.snapshot.restart_attempts_in_window = 0;
        self.snapshot.next_restart_at_ms = None;
    }

    fn set_stopped(&mut self) {
        self.stop_deadline = None;
        self.runtime_lifetime.invalidate();
        self.running = None;
        self.background_host_request_routes.clear();
        self.snapshot.desired = DesiredProcessState::Stopped;
        self.snapshot.phase = ProcessPhase::Stopped;
        self.snapshot.health = ProcessHealth::NotApplicable;
        self.snapshot.operating_system_pid = None;
        self.snapshot.stop_reason = None;
        self.snapshot.next_restart_at_ms = None;
        self.healthy_since = None;
        self.supervision.readiness = ManagedSidecarReadiness::Stopped;
        self.supervision.stall_state = ManagedSidecarStallState::NotApplicable;
        self.supervision.control_in_flight = None;
    }

    fn require_process_id(&self, process_id: &ManagedProcessId) -> Result<(), ManagedSidecarError> {
        if process_id == &self.snapshot.process_id {
            Ok(())
        } else {
            Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::ProcessIdMismatch,
            ))
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.clock_origin.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn diagnostic_code(&self, suffix: &str) -> String {
        format!("{}.{}", self.config.profile.diagnostic_namespace(), suffix)
    }
}

impl ProcessSupervisorPort for ManagedSidecarManager {
    type Error = ManagedSidecarError;

    fn request_start(&mut self, process_id: &ManagedProcessId) -> Result<(), Self::Error> {
        self.require_process_id(process_id)?;
        self.start().map(|_| ())
    }

    fn request_stop(
        &mut self,
        process_id: &ManagedProcessId,
        reason: StopReason,
    ) -> Result<(), Self::Error> {
        self.require_process_id(process_id)?;
        self.stop(reason).map(|_| ())
    }

    fn snapshot(
        &self,
        process_id: &ManagedProcessId,
    ) -> Result<ManagedProcessSnapshot, Self::Error> {
        self.require_process_id(process_id)?;
        Ok(self.snapshot.clone())
    }
}

impl Drop for ManagedSidecarManager {
    fn drop(&mut self) {
        if self.running.is_some() || self.pending_startup_child.is_some() {
            let deadline = self.stop_deadline.unwrap_or_else(|| {
                Instant::now() + self.config.profile.shutdown_timeout()
            });
            if self.running.is_some() && self.snapshot.phase == ProcessPhase::Stopping {
                let _ = self.force_terminate_with_diagnostic_before("drop_forced_termination", deadline);
            } else {
                let _ = self.stop_before(StopReason::ApplicationShutdown, deadline);
            }
        }
    }
}

fn authentication_stage_timeout(profile: &ManagedSidecarProfile, started_at: Instant) -> Duration {
    if profile.bootstrap_mode() == ManagedSidecarBootstrapMode::LegacyRuntimeReady {
        if let Some(timeout) = profile.legacy_authentication_timeout {
            return timeout;
        }
    }
    startup_stage_timeout(profile, started_at)
}

fn startup_stage_timeout(profile: &ManagedSidecarProfile, started_at: Instant) -> Duration {
    if profile.bootstrap_mode() == ManagedSidecarBootstrapMode::LegacyRuntimeReady {
        return profile.startup_timeout();
    }
    profile
        .startup_timeout()
        .saturating_sub(started_at.elapsed())
        .max(Duration::from_millis(1))
}

#[derive(Clone, Copy)]
enum ReplyBudget {
    Response(Duration),
    ColdStartup(Instant),
    BeichenRevalidation(Instant),
}

impl ReplyBudget {
    fn remaining(self, now: Instant) -> Duration {
        match self {
            Self::Response(timeout) => timeout,
            Self::ColdStartup(deadline) | Self::BeichenRevalidation(deadline) =>
                deadline.saturating_duration_since(now),
        }
    }

    fn write(
        self,
        input: &mut SidecarInput,
        frame: &SidecarInboundFrame,
    ) -> Result<(), ManagedSidecarError> {
        if let Self::ColdStartup(deadline) | Self::BeichenRevalidation(deadline) = self {
            if Instant::now() >= deadline {
                return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ProtocolTimedOut));
            }
            if let SidecarInput::Priority(input) = input {
                return input.write_normal_before(frame, deadline);
            }
        }
        write_frame(input, frame)
    }
}

#[cfg(windows)]
fn attach_kill_on_close_job(child: &Child) -> Result<Option<KillOnCloseJob>, ManagedSidecarError> {
    KillOnCloseJob::assign(child)
        .map(Some)
        .map_err(|_| ManagedSidecarError::new(ManagedSidecarErrorKind::ProcessContainmentFailed))
}

#[cfg(not(windows))]
fn attach_kill_on_close_job(_child: &Child) -> Result<Option<KillOnCloseJob>, ManagedSidecarError> {
    Ok(None)
}

fn authenticate(
    running: &mut RunningSidecar,
    token: String,
    budget: ReplyBudget,
) -> Result<(), ManagedSidecarError> {
    budget.write(
        &mut running.input,
        &SidecarInboundFrame::Hello(SidecarHello {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            session_token: token,
        }),
    )?;
    let remaining = budget.remaining(Instant::now());
    if remaining.is_zero() {
        return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ProtocolTimedOut));
    }
    match receive_frame(running, remaining)? {
        SidecarOutboundFrame::HelloAccepted(accepted)
            if accepted == SidecarHelloAccepted::current() =>
        {
            Ok(())
        }
        SidecarOutboundFrame::Failure(_) => Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::AuthenticationFailed,
        )),
        _ => Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::ProtocolFailed,
        )),
    }
}

struct HealthResponseBudget {
    timeout: Duration,
    awake_interval: Option<(Duration, Duration)>,
}

impl HealthResponseBudget {
    fn new(timeout: Duration, awake_start: Option<Duration>) -> Self {
        Self {
            timeout,
            awake_interval: awake_start.map(|start| (start, start)),
        }
    }

    fn remaining(&mut self, elapsed: Duration, awake_now: Option<Duration>) -> Duration {
        if let (Some((start, last)), Some(now)) = (self.awake_interval, awake_now)
            && now >= last
        {
            self.awake_interval = Some((start, now));
            return self.timeout.saturating_sub(now - start);
        }
        // Never extend the watchdog again after a missing or regressed clock sample.
        self.awake_interval = None;
        self.timeout.saturating_sub(elapsed)
    }
}

fn health_awake_time() -> Option<Duration> {
    #[cfg(windows)]
    {
        yichen_process_native::windows_awake_time()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

fn receive_health_frame<T>(
    retry_early_timeout: bool,
    mut remaining: impl FnMut() -> Duration,
    mut receive: impl FnMut(Duration) -> Result<T, ManagedSidecarError>,
) -> Result<T, ManagedSidecarError> {
    let mut limit = remaining();
    if limit.is_zero() {
        return Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::HealthCheckTimedOut,
        ));
    }
    let mut no_progress_retry = false;
    loop {
        match receive(limit) {
            Err(error)
                if retry_early_timeout
                    && error.kind() == ManagedSidecarErrorKind::ProtocolTimedOut =>
            {
                let next = remaining();
                if next.is_zero() || (next >= limit && no_progress_retry) {
                    return Err(error);
                }
                // A platform wait may expire during sleep. Continue receiving
                // the same request, with no probe resend or restart accounting.
                no_progress_retry = next >= limit;
                limit = next;
            }
            result => return result,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn request_health(
    running: &mut RunningSidecar,
    expected_bootstrap_protocol: &str,
    expected_bootstrap_contract: Option<&str>,
    bootstrap_mode: ManagedSidecarBootstrapMode,
    worker_generation: u64,
    reply_budget: ReplyBudget,
    exclude_sleep: bool,
    background_host_request_routes: &BackgroundHostRequestRoutes,
    allow_host_requests: bool,
    allow_shared_host_requests: bool,
    diagnostic_observer: Option<&ManagedSidecarDiagnosticObserver>,
    diagnostic_sequence: u64,
    mut pending_bootstrap_request: Option<&mut Option<String>>,
) -> Result<ManagedSidecarHealthSnapshot, ManagedSidecarError> {
    let started_at = Instant::now();
    let observe = |phase, outcome, error_kind| {
        ManagedSidecarManager::emit_request_diagnostic(
            diagnostic_observer,
            worker_generation,
            diagnostic_sequence,
            "health",
            phase,
            elapsed_millis(started_at),
            outcome,
            error_kind,
            None,
        );
    };
    observe("health_started", None, None);
    let result = (|| {
        let revalidation = matches!(reply_budget, ReplyBudget::BeichenRevalidation(_));
        let request_id = match pending_bootstrap_request.as_deref().and_then(Option::as_deref) {
            Some(id) => id.to_owned(),
            None => {
                let id_prefix = if revalidation { BEICHEN_REVALIDATION_HEALTH_PREFIX } else { "health-" };
                let id = format!("{id_prefix}{}", random_hex(8)?);
                let request = SidecarRequest {
                    protocol_version: SIDECAR_PROTOCOL_VERSION,
                    request_id: id.clone(),
                    operation: "system.health".to_owned(),
                    trace: TraceContext::root(random_hex(16)?, random_hex(8)?).map_err(|_| {
                        ManagedSidecarError::new(ManagedSidecarErrorKind::RandomUnavailable)
                    })?,
                    payload: json!({}),
                    max_output_bytes: 4096,
                };
                observe("health_dispatch_started", None, None);
                reply_budget.write(&mut running.input, &SidecarInboundFrame::Request(request))?;
                if let Some(pending) = pending_bootstrap_request.as_deref_mut() {
                    *pending = Some(id.clone());
                }
                id
            }
        };
        let wait_started = Instant::now();
        let timeout = reply_budget.remaining(wait_started);
        wait_started.checked_add(timeout).ok_or_else(|| {
            ManagedSidecarError::new(ManagedSidecarErrorKind::HealthCheckTimedOut)
        })?;
        let read_awake_time = || if exclude_sleep { health_awake_time() } else { None };
        let awake_started = read_awake_time();
        let mut budget = HealthResponseBudget::new(timeout, awake_started);
        observe("health_response_wait_started", None, None);
        let mut scan_deferred = true;
        loop {
            let (frame, scan_deferred_again) = receive_health_frame(
                awake_started.is_some(),
                || budget.remaining(wait_started.elapsed(), read_awake_time()),
                |remaining| {
                    receive_matching_frame_with_active_id(
                        running, remaining, scan_deferred, revalidation.then_some(&request_id),
                        |frame| {
                            if revalidation && let SidecarOutboundFrame::HostRequest(callback) = frame {
                                // The read-only check cannot wait on an unrelated
                                // synchronous host operation. The normal drain still owns it.
                                return background_host_request_routes.can_dispatch_without_sync(callback);
                            }
                            frame_is_relevant_to_request(frame, &request_id)
                        },
                    )
                },
            )?;
            scan_deferred = scan_deferred_again;
            match frame {
                SidecarOutboundFrame::Result(result) if result.request_id == request_id => {
                    observe("health_response_received", None, None);
                    let snapshot = parse_health_snapshot(
                        result.payload,
                        expected_bootstrap_protocol,
                        expected_bootstrap_contract,
                        bootstrap_mode,
                        worker_generation,
                    )?;
                    if !matches!(reply_budget, ReplyBudget::Response(_))
                        && reply_budget.remaining(Instant::now()).is_zero()
                    {
                        return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::HealthCheckTimedOut));
                    }
                    return Ok(snapshot);
                }
                SidecarOutboundFrame::Failure(failure)
                    if failure.request_id.as_deref() == Some(request_id.as_str()) =>
                {
                    return Err(ManagedSidecarError::new(
                        ManagedSidecarErrorKind::HealthCheckFailed,
                    ));
                }
                SidecarOutboundFrame::Event(event) if event.request_id == request_id => {}
                SidecarOutboundFrame::HostRequest(host_request) => {
                    let dispatch = if allow_host_requests
                        || (allow_shared_host_requests && shared_service_host_request(&host_request))
                    {
                        background_host_request_routes.dispatch(&host_request)
                    } else {
                        Some(host_response_frame(
                            &host_request,
                            Err(HOST_GATEWAY_UNAVAILABLE_CODE.to_owned()),
                        ))
                    };
                    if let Some(dispatch) = dispatch {
                        reply_budget.write(&mut running.input, &dispatch.frame)?;
                    }
                }
                _ => {
                    return Err(ManagedSidecarError::new(
                        ManagedSidecarErrorKind::ProtocolFailed,
                    ));
                }
            }
        }
    })();
    if !matches!(&result, Err(error) if matches!(
        error.kind(),
        ManagedSidecarErrorKind::ProtocolTimedOut | ManagedSidecarErrorKind::HealthCheckTimedOut
    )) && let Some(pending) = pending_bootstrap_request
    {
        *pending = None;
    }
    observe(
        "health_finished",
        Some(if result.is_ok() {
            "succeeded"
        } else {
            "failed"
        }),
        result.as_ref().err().map(ManagedSidecarError::kind),
    );
    result
}

fn parse_health_snapshot(
    payload: serde_json::Value,
    expected_bootstrap_protocol: &str,
    expected_bootstrap_contract: Option<&str>,
    bootstrap_mode: ManagedSidecarBootstrapMode,
    worker_generation: u64,
) -> Result<ManagedSidecarHealthSnapshot, ManagedSidecarError> {
    if serde_json::to_vec(&payload).map_or(true, |encoded| {
        encoded.len() > BOOTSTRAP_CONTROL_MAX_OUTPUT_BYTES as usize
    }) {
        return Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::HealthCheckFailed,
        ));
    }
    let object = payload
        .as_object()
        .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::HealthCheckFailed))?;
    let status = object
        .get("status")
        .and_then(serde_json::Value::as_str)
        .and_then(safe_diagnostic_token)
        .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::HealthCheckFailed))?;
    let protocol = object
        .get("protocol")
        .and_then(serde_json::Value::as_str)
        .and_then(safe_diagnostic_token)
        .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::HealthCheckFailed))?;
    if protocol != expected_bootstrap_protocol {
        return Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::BootstrapProtocolMismatch,
        ));
    }

    let mut bootstrap_contract = None;
    let mut worker_mode = None;
    let mut runtime_state = None;
    let mut data_generation = None;
    let mut stage = None;
    let mut progress_sequence = None;
    let mut incident_id = None;
    let mut diagnostic_code = None;
    let mut shared_services_ready = false;
    match bootstrap_mode {
        ManagedSidecarBootstrapMode::LegacyRuntimeReady => {
            if status != "ready" {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::HealthCheckFailed,
                ));
            }
        }
        ManagedSidecarBootstrapMode::AuthenticatedRuntimeLoading => {
            let (state, sequence) = match status.as_str() {
                "starting" => ("loading", 0),
                "ready" => ("runtime_ready", 1),
                "failed" => ("failed", 1),
                _ => {
                    return Err(ManagedSidecarError::new(
                        ManagedSidecarErrorKind::BootstrapStateInvalid,
                    ));
                }
            };
            runtime_state = Some(state.to_owned());
            stage = Some(format!("runtime.{state}"));
            progress_sequence = Some(sequence);
            diagnostic_code = if status == "failed" {
                Some(required_safe_string(object, "diagnostic_code")?)
            } else if object.contains_key("diagnostic_code") {
                optional_safe_string(object, "diagnostic_code")?
            } else {
                None
            };
        }
        ManagedSidecarBootstrapMode::SupervisedCoreReady => {
            let expected_contract = expected_bootstrap_contract
                .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::InvalidProfile))?;
            let actual_contract = required_safe_string(object, "bootstrap_contract")?;
            if actual_contract != expected_contract {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::BootstrapProtocolMismatch,
                ));
            }
            bootstrap_contract = Some(actual_contract);

            let actual_worker_mode = required_safe_string(object, "worker_mode")?;
            if !matches!(actual_worker_mode.as_str(), "normal" | "repair") {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::BootstrapStateInvalid,
                ));
            }
            let is_normal_worker = actual_worker_mode == "normal";
            worker_mode = Some(actual_worker_mode);
            let actual_runtime_state = required_safe_string(object, "runtime_state")?;
            let readiness = supervised_readiness(&actual_runtime_state)?;
            let expected_status = if readiness == ManagedSidecarReadiness::RuntimeReady {
                "ready"
            } else {
                "core_ready"
            };
            if status != expected_status {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::BootstrapStateInvalid,
                ));
            }
            runtime_state = Some(actual_runtime_state);
            stage = Some(required_safe_string(object, "stage")?);
            progress_sequence = Some(
                object
                    .get("progress_sequence")
                    .and_then(serde_json::Value::as_u64)
                    .ok_or_else(|| {
                        ManagedSidecarError::new(ManagedSidecarErrorKind::BootstrapStateInvalid)
                    })?,
            );
            incident_id = optional_bootstrap_id(object, "incident_id")?;
            diagnostic_code = optional_safe_string(object, "diagnostic_code")?;

            let reported_generation = optional_u64(object, "worker_generation")?;
            data_generation = optional_bootstrap_id(object, "data_generation")?;
            if readiness == ManagedSidecarReadiness::CoreReady {
                if reported_generation.is_some() || data_generation.is_some() {
                    return Err(ManagedSidecarError::new(
                        ManagedSidecarErrorKind::BootstrapStateInvalid,
                    ));
                }
            } else if reported_generation != Some(worker_generation)
                || data_generation
                    .as_deref()
                    .is_none_or(|value| !valid_bootstrap_id(value))
            {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::BootstrapStateInvalid,
                ));
            }

            let effects_enforced = object
                .get("effects_gate_enforced")
                .and_then(serde_json::Value::as_bool)
                .ok_or_else(|| {
                    ManagedSidecarError::new(ManagedSidecarErrorKind::BootstrapStateInvalid)
                })?;
            let effects_state = object
                .get("effects_gate_state")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    ManagedSidecarError::new(ManagedSidecarErrorKind::BootstrapStateInvalid)
                })?;
            let effects_valid = match readiness {
                ManagedSidecarReadiness::CoreReady => {
                    !effects_enforced && effects_state == "closed"
                }
                ManagedSidecarReadiness::Loading => effects_state == "closed",
                ManagedSidecarReadiness::AwaitingEffectsGrant => {
                    effects_enforced && effects_state == "closed"
                }
                ManagedSidecarReadiness::Activating => {
                    effects_enforced && matches!(effects_state, "closed" | "open")
                }
                ManagedSidecarReadiness::RuntimeReady => {
                    effects_enforced && effects_state == "open"
                }
                ManagedSidecarReadiness::Failed | ManagedSidecarReadiness::Stopping => {
                    matches!(effects_state, "closed" | "open" | "cancelled")
                }
                ManagedSidecarReadiness::Stopped | ManagedSidecarReadiness::Starting => false,
            };
            if !effects_valid {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::BootstrapStateInvalid,
                ));
            }
            if let Some(reported) = object.get("shared_services_ready") {
                shared_services_ready = reported.as_bool().ok_or_else(|| {
                    ManagedSidecarError::new(ManagedSidecarErrorKind::BootstrapStateInvalid)
                })?;
                if shared_services_ready && (!is_normal_worker || !effects_enforced || effects_state != "open"
                    || !matches!(readiness, ManagedSidecarReadiness::Activating | ManagedSidecarReadiness::RuntimeReady))
                {
                    return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::BootstrapStateInvalid));
                }
            }
        }
    }

    Ok(ManagedSidecarHealthSnapshot {
        observed_at_unix_ms: now_unix_ms(),
        worker_generation,
        status,
        protocol,
        bootstrap_contract,
        worker_mode,
        runtime_state,
        data_generation,
        stage,
        progress_sequence,
        incident_id,
        diagnostic_code,
        shared_services_ready,
        payload,
    })
}

fn required_safe_string(
    object: &serde_json::Map<String, serde_json::Value>,
    field: &str,
) -> Result<String, ManagedSidecarError> {
    object
        .get(field)
        .and_then(serde_json::Value::as_str)
        .and_then(safe_diagnostic_token)
        .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::BootstrapStateInvalid))
}

fn optional_safe_string(
    object: &serde_json::Map<String, serde_json::Value>,
    field: &str,
) -> Result<Option<String>, ManagedSidecarError> {
    match object.get(field) {
        Some(value) if value.is_null() => Ok(None),
        Some(value) => value
            .as_str()
            .and_then(safe_diagnostic_token)
            .map(Some)
            .ok_or_else(|| {
                ManagedSidecarError::new(ManagedSidecarErrorKind::BootstrapStateInvalid)
            }),
        None => Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::BootstrapStateInvalid,
        )),
    }
}

fn optional_bootstrap_id(
    object: &serde_json::Map<String, serde_json::Value>,
    field: &str,
) -> Result<Option<String>, ManagedSidecarError> {
    match object.get(field) {
        Some(value) if value.is_null() => Ok(None),
        Some(value) => value
            .as_str()
            .filter(|value| valid_bootstrap_id(value))
            .map(str::to_owned)
            .map(Some)
            .ok_or_else(|| {
                ManagedSidecarError::new(ManagedSidecarErrorKind::BootstrapStateInvalid)
            }),
        None => Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::BootstrapStateInvalid,
        )),
    }
}

fn optional_u64(
    object: &serde_json::Map<String, serde_json::Value>,
    field: &str,
) -> Result<Option<u64>, ManagedSidecarError> {
    match object.get(field) {
        Some(value) if value.is_null() => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|value| *value > 0)
            .map(Some)
            .ok_or_else(|| {
                ManagedSidecarError::new(ManagedSidecarErrorKind::BootstrapStateInvalid)
            }),
        None => Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::BootstrapStateInvalid,
        )),
    }
}

fn supervised_readiness(value: &str) -> Result<ManagedSidecarReadiness, ManagedSidecarError> {
    match value {
        "awaiting_data" => Ok(ManagedSidecarReadiness::CoreReady),
        "loading" => Ok(ManagedSidecarReadiness::Loading),
        "awaiting_grant" => Ok(ManagedSidecarReadiness::AwaitingEffectsGrant),
        "activating" => Ok(ManagedSidecarReadiness::Activating),
        "ready" => Ok(ManagedSidecarReadiness::RuntimeReady),
        "start_failed" => Ok(ManagedSidecarReadiness::Failed),
        "stopping" | "stopped" => Ok(ManagedSidecarReadiness::Stopping),
        _ => Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::BootstrapStateInvalid,
        )),
    }
}

fn readiness_from_health(
    snapshot: &ManagedSidecarHealthSnapshot,
    bootstrap_mode: ManagedSidecarBootstrapMode,
) -> Result<ManagedSidecarReadiness, ManagedSidecarError> {
    match bootstrap_mode {
        ManagedSidecarBootstrapMode::LegacyRuntimeReady => {
            Ok(ManagedSidecarReadiness::RuntimeReady)
        }
        ManagedSidecarBootstrapMode::AuthenticatedRuntimeLoading => {
            match snapshot.status.as_str() {
                "starting" => Ok(ManagedSidecarReadiness::Loading),
                "ready" => Ok(ManagedSidecarReadiness::RuntimeReady),
                "failed" => Ok(ManagedSidecarReadiness::Failed),
                _ => Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::BootstrapStateInvalid,
                )),
            }
        }
        ManagedSidecarBootstrapMode::SupervisedCoreReady => snapshot
            .runtime_state
            .as_deref()
            .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::BootstrapStateInvalid))
            .and_then(supervised_readiness),
    }
}

fn valid_readiness_transition(
    previous: ManagedSidecarReadiness,
    current: ManagedSidecarReadiness,
    control_in_flight: Option<&BootstrapControlInFlight>,
) -> bool {
    if current == ManagedSidecarReadiness::Failed {
        return !matches!(previous, ManagedSidecarReadiness::Stopped);
    }
    let control_advance_is_valid = match control_in_flight {
        Some(BootstrapControlInFlight::BeginLoad { .. })
            if previous == ManagedSidecarReadiness::CoreReady =>
        {
            matches!(
                current,
                ManagedSidecarReadiness::Loading | ManagedSidecarReadiness::AwaitingEffectsGrant
            )
        }
        Some(BootstrapControlInFlight::GrantEffects)
            if previous == ManagedSidecarReadiness::AwaitingEffectsGrant =>
        {
            matches!(
                current,
                ManagedSidecarReadiness::Activating | ManagedSidecarReadiness::RuntimeReady
            )
        }
        Some(BootstrapControlInFlight::CancelLoading)
            if matches!(
                previous,
                ManagedSidecarReadiness::Loading
                    | ManagedSidecarReadiness::AwaitingEffectsGrant
                    | ManagedSidecarReadiness::Activating
            ) =>
        {
            current == ManagedSidecarReadiness::Stopping
        }
        _ => false,
    };
    if control_advance_is_valid {
        return true;
    }
    match previous {
        ManagedSidecarReadiness::Starting => current == ManagedSidecarReadiness::CoreReady,
        ManagedSidecarReadiness::CoreReady => current == ManagedSidecarReadiness::CoreReady,
        ManagedSidecarReadiness::Loading => matches!(
            current,
            ManagedSidecarReadiness::Loading
                | ManagedSidecarReadiness::AwaitingEffectsGrant
                | ManagedSidecarReadiness::Stopping
        ),
        ManagedSidecarReadiness::AwaitingEffectsGrant => matches!(
            current,
            ManagedSidecarReadiness::AwaitingEffectsGrant | ManagedSidecarReadiness::Stopping
        ),
        ManagedSidecarReadiness::Activating => matches!(
            current,
            ManagedSidecarReadiness::Activating
                | ManagedSidecarReadiness::RuntimeReady
                | ManagedSidecarReadiness::Stopping
        ),
        ManagedSidecarReadiness::RuntimeReady => matches!(
            current,
            ManagedSidecarReadiness::RuntimeReady | ManagedSidecarReadiness::Stopping
        ),
        ManagedSidecarReadiness::Stopping => current == ManagedSidecarReadiness::Stopping,
        ManagedSidecarReadiness::Failed | ManagedSidecarReadiness::Stopped => false,
    }
}

fn bootstrap_begin_load_payload(
    worker_generation: u64,
    data_generation: &str,
    receipt_sha256: &str,
    native_owner_person_id: Option<&str>,
    native_conversation_reset_owner_id: Option<&str>,
) -> serde_json::Value {
    let mut payload = json!({
        "contract": MANAGED_SIDECAR_BOOTSTRAP_CONTROL_CONTRACT,
        "command": "begin_load",
        "worker_generation": worker_generation,
        "data_generation": data_generation,
        "receipt_sha256": receipt_sha256,
    });
    if let Some(owner_id) = native_owner_person_id {
        payload["native_owner_person_id"] = json!(owner_id);
    }
    if let Some(owner_id) = native_conversation_reset_owner_id {
        payload["native_conversation_reset_owner_id"] = json!(owner_id);
    }
    payload
}

fn parse_bootstrap_control_ack(
    payload: serde_json::Value,
    expected_command: &str,
    expected_worker_generation: u64,
    allowed_runtime_states: &[&str],
) -> Result<ManagedSidecarBootstrapControlAck, ManagedSidecarError> {
    if serde_json::to_vec(&payload).map_or(true, |encoded| {
        encoded.len() > BOOTSTRAP_CONTROL_MAX_OUTPUT_BYTES as usize
    }) {
        return Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::BootstrapControlProtocolInvalid,
        ));
    }
    let object = payload.as_object().ok_or_else(|| {
        ManagedSidecarError::new(ManagedSidecarErrorKind::BootstrapControlProtocolInvalid)
    })?;
    let runtime_state = object
        .get("runtime_state")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            ManagedSidecarError::new(ManagedSidecarErrorKind::BootstrapControlProtocolInvalid)
        })?;
    if object.len() != 5
        || object.get("contract").and_then(serde_json::Value::as_str)
            != Some(MANAGED_SIDECAR_BOOTSTRAP_CONTROL_CONTRACT)
        || object.get("accepted").and_then(serde_json::Value::as_bool) != Some(true)
        || object.get("command").and_then(serde_json::Value::as_str) != Some(expected_command)
        || object
            .get("worker_generation")
            .and_then(serde_json::Value::as_u64)
            != Some(expected_worker_generation)
        || !allowed_runtime_states.contains(&runtime_state)
    {
        return Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::BootstrapControlProtocolInvalid,
        ));
    }
    Ok(ManagedSidecarBootstrapControlAck {
        command: expected_command.to_owned(),
        worker_generation: expected_worker_generation,
        runtime_state: runtime_state.to_owned(),
    })
}

fn write_frame(
    input: &mut SidecarInput,
    frame: &SidecarInboundFrame,
) -> Result<(), ManagedSidecarError> {
    let input = match input {
        SidecarInput::Priority(input) => return input.write_normal(frame),
        SidecarInput::Direct(input) => input,
        SidecarInput::Closing(_) => {
            return Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ProtocolDisconnected));
        }
    };
    frame
        .validate()
        .map_err(|_| ManagedSidecarError::new(ManagedSidecarErrorKind::ProtocolFailed))?;
    serde_json::to_writer(&mut *input, frame)
        .map_err(|error| ManagedSidecarError::io(ManagedSidecarErrorKind::ProtocolFailed, error))?;
    input
        .write_all(b"\n")
        .map_err(|error| ManagedSidecarError::io(ManagedSidecarErrorKind::ProtocolFailed, error))?;
    input
        .flush()
        .map_err(|error| ManagedSidecarError::io(ManagedSidecarErrorKind::ProtocolFailed, error))
}

fn write_ordinary_exchange_frame(
    input: &mut SidecarInput,
    frame: &SidecarInboundFrame,
    track_transport_failure: bool,
    broken_protocol: &mut Option<ManagedSidecarErrorKind>,
) -> Result<(), ManagedSidecarError> {
    write_frame(input, frame).map_err(|mut error| {
        if track_transport_failure
            && (error.io_kind().is_some() || error.kind() == ManagedSidecarErrorKind::ProtocolDisconnected)
        {
            // Encoding/validation never touches the pipe. Write/flush failure
            // can leave a partial frame (or an already delivered request).
            *broken_protocol = Some(error.kind());
            error.failure_retryable = Some(false);
        }
        error
    })
}

fn spawn_protocol_reader(
    output: ChildStdout,
    priority: Option<Arc<PriorityPipe>>,
    wakeup: Option<mpsc::SyncSender<()>>,
) -> Receiver<Result<SidecarOutboundFrame, ManagedSidecarErrorKind>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut reader = BufReader::new(output);
        loop {
            let mut line = Vec::new();
            let read = reader
                .by_ref()
                .take((SIDECAR_MAX_FRAME_BYTES + 1) as u64)
                .read_until(b'\n', &mut line);
            let Ok(read) = read else {
                let _ = sender.send(Err(ManagedSidecarErrorKind::ProtocolFailed));
                break;
            };
            if read == 0 {
                break;
            }
            if line.len() > SIDECAR_MAX_FRAME_BYTES || !line.ends_with(b"\n") {
                let _ = sender.send(Err(ManagedSidecarErrorKind::ProtocolFrameTooLarge));
                break;
            }
            let frame = serde_json::from_slice::<SidecarOutboundFrame>(&line)
                .map_err(|_| ManagedSidecarErrorKind::ProtocolFailed)
                .and_then(|frame| {
                    frame
                        .validate()
                        .map(|()| frame)
                        .map_err(|_| ManagedSidecarErrorKind::ProtocolFailed)
                });
            if let (Ok(frame), Some(priority)) = (&frame, &priority)
                && (priority.receive_private_reply(frame) || priority.receive_furnace_host_request(frame)
                    || priority.receive_workbench_recheck(frame))
            {
                continue;
            }
            let ordinary_host_request = matches!(&frame, Ok(SidecarOutboundFrame::HostRequest(_)));
            if sender.send(frame).is_err() {
                break;
            }
            if ordinary_host_request && let Some(wakeup) = &wakeup {
                let _ = wakeup.try_send(());
            }
        }
        if let Some(priority) = priority {
            priority.reader_ended();
        }
    });
    receiver
}

fn spawn_stderr_reader(mut stderr: ChildStderr) -> (Arc<Mutex<BoundedStderr>>, JoinHandle<()>) {
    let captured = Arc::new(Mutex::new(BoundedStderr::default()));
    let writer = Arc::clone(&captured);
    let reader = thread::spawn(move || {
        let mut chunk = [0_u8; 1024];
        while let Ok(read) = stderr.read(&mut chunk) {
            if read == 0 {
                break;
            }
            let Ok(mut destination) = writer.lock() else {
                break;
            };
            destination.append(&chunk[..read]);
        }
    });
    (captured, reader)
}

fn finish_process_diagnostic(
    running: &mut RunningSidecar,
    exit_code: Option<i32>,
) -> ManagedSidecarProcessDiagnostic {
    finish_process_diagnostic_before(running, exit_code, Instant::now() + HEALTH_POLL_INTERVAL)
}

fn finish_process_diagnostic_before(
    running: &mut RunningSidecar,
    exit_code: Option<i32>,
    deadline: Instant,
) -> ManagedSidecarProcessDiagnostic {
    // Revoke only the original child's I/O and job. A legacy child may lack
    // a job, so even after its exit, an inherited pipe need not reach EOF.
    running._job.take();
    let workers = [running.input.retire(), running.stderr_reader.take()];
    while workers.iter().flatten().any(|worker| !worker.is_finished()) {
        let wait = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(5));
        if wait.is_zero() {
            break;
        }
        thread::sleep(wait);
    }
    let capture_incomplete = workers[1].as_ref().is_some_and(|worker| !worker.is_finished());
    for worker in workers.into_iter().flatten().filter(JoinHandle::is_finished) {
        let _ = worker.join();
    }
    running
        .stderr
        .try_lock()
        .map(|stderr| {
            let mut diagnostic = stderr.diagnostic(exit_code);
            diagnostic.stderr_truncated |= capture_incomplete;
            diagnostic
        })
        .unwrap_or(ManagedSidecarProcessDiagnostic {
            exit_code,
            stderr_total_bytes: 0,
            stderr_truncated: false,
            stderr_tail: None,
            stderr_kind: Some("capture_unavailable".to_owned()),
            error_code: None,
            stage: None,
            exception_type: None,
            frame_owner: None,
            frame_function: None,
            frame_line: None,
            errno: None,
            winerror: None,
            sqlite_errorcode: None,
            sqlite_errorname: None,
            start_component: None,
        })
}

fn elapsed_millis(started_at: Instant) -> u64 {
    u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn parse_recovery_envelope_diagnostic(
    value: &serde_json::Value,
) -> Option<ManagedSidecarRecoveryEnvelopeDiagnostic> {
    let object = value.as_object()?;
    if object.get("schema").and_then(serde_json::Value::as_str)
        != Some("workbench.recovery-envelope-check.v1")
    {
        return None;
    }
    let stage = object
        .get("stage")
        .and_then(serde_json::Value::as_str)
        .filter(|value| {
            matches!(
                *value,
                "open-step-scan" | "envelope-parse" | "catalog-compare"
            )
        })?
        .to_owned();
    let reason = object
        .get("reason")
        .and_then(serde_json::Value::as_str)
        .filter(|value| {
            matches!(
                *value,
                "open-step-count-invalid"
                    | "envelope-parse-invalid"
                    | "envelope-type-mismatch"
                    | "execution-id-mismatch"
                    | "registry-digest-mismatch"
                    | "descriptor-missing"
                    | "descriptor-mismatch"
            )
        })?
        .to_owned();
    let bounded_u32 = |name: &str| {
        object
            .get(name)
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| *value <= i32::MAX as u32)
    };
    let optional_bool = |name: &str| object.get(name).and_then(serde_json::Value::as_bool);
    let prefix = |name: &str| {
        object
            .get(name)
            .and_then(serde_json::Value::as_str)
            .filter(|value| {
                value.len() == 16
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
            .map(str::to_owned)
    };
    Some(ManagedSidecarRecoveryEnvelopeDiagnostic {
        stage,
        reason,
        live_execution_count: bounded_u32("live_execution_count"),
        execution_ordinal: bounded_u32("execution_ordinal"),
        open_prepared_step_count: bounded_u32("open_prepared_step_count"),
        envelope_parse_valid: optional_bool("envelope_parse_valid"),
        envelope_type_valid: optional_bool("envelope_type_valid"),
        execution_id_matches: optional_bool("execution_id_matches"),
        management_registry_sha256_matches: optional_bool("management_registry_sha256_matches"),
        descriptor_count: bounded_u32("descriptor_count"),
        descriptor_match_count: bounded_u32("descriptor_match_count"),
        descriptor_missing_count: bounded_u32("descriptor_missing_count"),
        descriptor_mismatch_count: bounded_u32("descriptor_mismatch_count"),
        current_catalog_descriptor_count: bounded_u32("current_catalog_descriptor_count"),
        health_only_mismatch_count: bounded_u32("health_only_mismatch_count"),
        health_checked_at_only_mismatch_count: bounded_u32("health_checked_at_only_mismatch_count"),
        descriptor_non_health_mismatch_count: bounded_u32("descriptor_non_health_mismatch_count"),
        registry_hash_only_unattributed: optional_bool("registry_hash_only_unattributed"),
        failing_execution_alias: prefix("failing_execution_alias"),
        durable_registry_sha256_prefix: prefix("durable_registry_sha256_prefix"),
        current_registry_sha256_prefix: prefix("current_registry_sha256_prefix"),
    })
}

fn recovery_envelope_from_stderr_tail(
    stderr_tail: &str,
) -> Option<ManagedSidecarRecoveryEnvelopeDiagnostic> {
    stderr_tail.lines().rev().find_map(|line| {
        serde_json::from_str::<serde_json::Value>(line)
            .ok()?
            .get("diagnostic")?
            .get("recovery_envelope")
            .and_then(parse_recovery_envelope_diagnostic)
    })
}

fn recovery_envelope_diagnostic_json(
    diagnostic: &ManagedSidecarRecoveryEnvelopeDiagnostic,
) -> serde_json::Value {
    json!({
        "schema": "workbench.recovery-envelope-check.v1",
        "stage": diagnostic.stage,
        "reason": diagnostic.reason,
        "live_execution_count": diagnostic.live_execution_count,
        "execution_ordinal": diagnostic.execution_ordinal,
        "open_prepared_step_count": diagnostic.open_prepared_step_count,
        "envelope_parse_valid": diagnostic.envelope_parse_valid,
        "envelope_type_valid": diagnostic.envelope_type_valid,
        "execution_id_matches": diagnostic.execution_id_matches,
        "management_registry_sha256_matches": diagnostic.management_registry_sha256_matches,
        "descriptor_count": diagnostic.descriptor_count,
        "descriptor_match_count": diagnostic.descriptor_match_count,
        "descriptor_missing_count": diagnostic.descriptor_missing_count,
        "descriptor_mismatch_count": diagnostic.descriptor_mismatch_count,
        "current_catalog_descriptor_count": diagnostic.current_catalog_descriptor_count,
        "health_only_mismatch_count": diagnostic.health_only_mismatch_count,
        "health_checked_at_only_mismatch_count": diagnostic.health_checked_at_only_mismatch_count,
        "descriptor_non_health_mismatch_count": diagnostic.descriptor_non_health_mismatch_count,
        "registry_hash_only_unattributed": diagnostic.registry_hash_only_unattributed,
        "failing_execution_alias": diagnostic.failing_execution_alias,
        "durable_registry_sha256_prefix": diagnostic.durable_registry_sha256_prefix,
        "current_registry_sha256_prefix": diagnostic.current_registry_sha256_prefix,
    })
}

fn safe_diagnostic_token(value: &str) -> Option<String> {
    (!value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')))
    .then(|| value.to_owned())
}

// Keep the established synchronous gateway behavior byte-for-byte equivalent:
// invalid caller-supplied failure codes still fail protocol validation in
// `write_frame`, just as they did before background routes existed.
fn synchronous_host_response_frame(
    request: &SidecarHostRequest,
    response: Result<serde_json::Value, String>,
) -> SidecarInboundFrame {
    match response {
        Ok(payload)
            if payload.is_object()
                && serde_json::to_vec(&payload)
                    .is_ok_and(|bytes| bytes.len() <= SIDECAR_MAX_HOST_PAYLOAD_BYTES) =>
        {
            SidecarInboundFrame::HostResult(SidecarHostResult {
                protocol_version: SIDECAR_PROTOCOL_VERSION,
                gateway_request_id: request.gateway_request_id.clone(),
                payload,
            })
        }
        Ok(_) => host_failure_frame_unchecked(request, HOST_RESPONSE_TOO_LARGE_CODE),
        Err(code) => host_failure_frame_unchecked(request, &code),
    }
}

fn invoke_host_request_handler(
    handler: impl FnOnce() -> Result<serde_json::Value, String>,
) -> Result<serde_json::Value, String> {
    catch_unwind(AssertUnwindSafe(handler))
        .unwrap_or_else(|_| Err(HOST_GATEWAY_PANICKED_CODE.to_owned()))
}

fn invoke_host_request_handler_on_worker(
    handler: impl FnOnce() -> Result<serde_json::Value, String> + Send,
) -> Result<serde_json::Value, String> {
    thread::scope(|scope| {
        let worker = thread::Builder::new()
            .name("yichen-sidecar-host-gateway".to_owned())
            .spawn_scoped(scope, move || invoke_host_request_handler(handler))
            .map_err(|_| HOST_GATEWAY_FAILED_CODE.to_owned())?;
        worker
            .join()
            .unwrap_or_else(|_| Err(HOST_GATEWAY_PANICKED_CODE.to_owned()))
    })
}

fn host_response_frame(
    request: &SidecarHostRequest,
    response: Result<serde_json::Value, String>,
) -> HostRequestDispatch {
    match response {
        Ok(payload)
            if payload.is_object()
                && serde_json::to_vec(&payload)
                    .is_ok_and(|bytes| bytes.len() <= SIDECAR_MAX_HOST_PAYLOAD_BYTES) =>
        {
            HostRequestDispatch {
                frame: SidecarInboundFrame::HostResult(SidecarHostResult {
                    protocol_version: SIDECAR_PROTOCOL_VERSION,
                    gateway_request_id: request.gateway_request_id.clone(),
                    payload,
                }),
                accepted: true,
            }
        }
        Ok(_) => HostRequestDispatch {
            frame: host_failure_frame(request, HOST_RESPONSE_TOO_LARGE_CODE),
            accepted: false,
        },
        Err(code) => HostRequestDispatch {
            frame: host_failure_frame(request, &code),
            accepted: false,
        },
    }
}

fn host_failure_frame(request: &SidecarHostRequest, code: &str) -> SidecarInboundFrame {
    let code = if valid_host_failure_code(code) {
        code
    } else {
        HOST_GATEWAY_FAILED_CODE
    };
    host_failure_frame_unchecked(request, code)
}

fn host_failure_frame_unchecked(request: &SidecarHostRequest, code: &str) -> SidecarInboundFrame {
    SidecarInboundFrame::HostFailure(SidecarHostFailure {
        protocol_version: SIDECAR_PROTOCOL_VERSION,
        gateway_request_id: request.gateway_request_id.clone(),
        code: code.to_owned(),
    })
}

fn valid_host_request_parent_id(value: &str) -> bool {
    SidecarOutboundFrame::HostRequest(SidecarHostRequest {
        protocol_version: SIDECAR_PROTOCOL_VERSION,
        parent_request_id: value.to_owned(),
        gateway_request_id: "background-route-validation".to_owned(),
        operation: "sidecar.background_route_validation".to_owned(),
        payload: json!({}),
    })
    .validate()
    .is_ok()
}

fn valid_host_failure_code(value: &str) -> bool {
    SidecarInboundFrame::HostFailure(SidecarHostFailure {
        protocol_version: SIDECAR_PROTOCOL_VERSION,
        gateway_request_id: "background-route-validation".to_owned(),
        code: value.to_owned(),
    })
    .validate()
    .is_ok()
}

fn receive_frame(
    running: &mut RunningSidecar,
    timeout: Duration,
) -> Result<SidecarOutboundFrame, ManagedSidecarError> {
    if let Some(frame) = running.deferred_output.pop_front() {
        return frame.map_err(ManagedSidecarError::new);
    }
    match running.output.recv_timeout(timeout) {
        Ok(Ok(frame)) => Ok(frame),
        Ok(Err(kind)) => Err(ManagedSidecarError::new(kind)),
        Err(RecvTimeoutError::Timeout) => Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::ProtocolTimedOut,
        )),
        Err(RecvTimeoutError::Disconnected) => Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::ProtocolDisconnected,
        )),
    }
}

fn frame_is_relevant_to_request(frame: &SidecarOutboundFrame, request_id: &str) -> bool {
    match frame {
        SidecarOutboundFrame::Event(event) => event.request_id == request_id,
        SidecarOutboundFrame::Result(result) => result.request_id == request_id,
        SidecarOutboundFrame::Failure(failure) => failure
            .request_id
            .as_deref()
            .is_none_or(|value| value == request_id),
        SidecarOutboundFrame::CancelAccepted(cancel) => cancel.request_id == request_id,
        // Host calls are synchronous from the sidecar's perspective. They must
        // be routed or rejected immediately even when another request is being
        // awaited, otherwise both peers can deadlock.
        SidecarOutboundFrame::HostRequest(_) => true,
        // Session-level frames are invalid after authentication and should be
        // surfaced immediately rather than hidden in the deferred queue.
        _ => true,
    }
}

fn receive_task_observation(
    running: &mut RunningSidecar,
    request_id: &str,
    timeout: Duration,
    should_yield: &dyn Fn() -> bool,
) -> Result<serde_json::Value, ManagedSidecarError> {
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::ProtocolTimedOut))?;
    let mut scan_deferred = true;
    loop {
        if should_yield() {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::RequestCancelled,
            ));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::ProtocolTimedOut,
            ));
        }
        let received = receive_matching_frame(
            running,
            remaining.min(Duration::from_millis(5)),
            scan_deferred,
            |frame| match frame {
                SidecarOutboundFrame::Result(result) => result.request_id == request_id,
                SidecarOutboundFrame::Failure(failure) => {
                    failure.request_id.as_deref() == Some(request_id)
                }
                SidecarOutboundFrame::Event(event) => event.request_id == request_id,
                SidecarOutboundFrame::CancelAccepted(cancel) => cancel.request_id == request_id,
                _ => false,
            },
        );
        scan_deferred = false;
        let (frame, scan_again) = match received {
            Err(error) if error.kind() == ManagedSidecarErrorKind::ProtocolTimedOut => continue,
            other => other?,
        };
        scan_deferred = scan_again;
        match frame {
            SidecarOutboundFrame::Result(result) => return Ok(result.payload),
            SidecarOutboundFrame::Failure(failure) => {
                return Err(ManagedSidecarError::request_failure(&failure));
            }
            SidecarOutboundFrame::Event(_) | SidecarOutboundFrame::CancelAccepted(_) => {}
            _ => unreachable!("only correlated task observation frames are selected"),
        }
    }
}

fn receive_matching_frame(
    running: &mut RunningSidecar,
    timeout: Duration,
    scan_deferred: bool,
    is_relevant: impl FnMut(&SidecarOutboundFrame) -> bool,
) -> Result<(SidecarOutboundFrame, bool), ManagedSidecarError> {
    receive_matching_frame_with_active_id(running, timeout, scan_deferred, None, is_relevant)
}

fn drain_deferred_stale_beichen_frames(running: &mut RunningSidecar, active_private_id: Option<&str>) {
    running.deferred_output.retain(|frame| {
        !matches!(frame, Ok(frame) if discard_stale_beichen_frame(
            &mut running.beichen_background, &mut running.beichen_ordinary_recovery, frame, active_private_id,
        ))
    });
}

fn receive_matching_frame_with_active_id(
    running: &mut RunningSidecar,
    timeout: Duration,
    scan_deferred: bool,
    active_private_id: Option<&str>,
    mut is_relevant: impl FnMut(&SidecarOutboundFrame) -> bool,
) -> Result<(SidecarOutboundFrame, bool), ManagedSidecarError> {
    // Inspect each retained frame at most once for this wait. Re-reading the
    // same unrelated front frame would otherwise spin until the caller's
    // deadline and starve the actual correlated response still on stdout.
    if scan_deferred {
        drain_deferred_stale_beichen_frames(running, active_private_id);
        running.deferred_output.retain(|frame| {
            !matches!(frame, Ok(frame)
            if is_retired_library_frame(&mut running.retired_library_requests, frame))
        });
        if let Some(frame) =
            take_matching_deferred_frame(&mut running.deferred_output, &mut is_relevant)
        {
            return frame
                .map(|frame| (frame, true))
                .map_err(ManagedSidecarError::new);
        }
    }

    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| ManagedSidecarError::new(ManagedSidecarErrorKind::ProtocolTimedOut))?;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::ProtocolTimedOut,
            ));
        }
        match running.output.recv_timeout(remaining) {
            Ok(Ok(frame))
                if discard_stale_beichen_frame(&mut running.beichen_background,
                        &mut running.beichen_ordinary_recovery, &frame, active_private_id)
                    || is_retired_library_frame(&mut running.retired_library_requests, &frame) =>
            {
                continue;
            }
            Ok(Ok(frame)) if is_relevant(&frame) => return Ok((frame, false)),
            Ok(Ok(frame)) => {
                if running.deferred_output.len() >= MAX_DEFERRED_OUTPUT_FRAMES {
                    return Err(ManagedSidecarError::new(
                        ManagedSidecarErrorKind::ProtocolFailed,
                    ));
                }
                running.deferred_output.push_back(Ok(frame));
            }
            Ok(Err(kind)) => return Err(ManagedSidecarError::new(kind)),
            Err(RecvTimeoutError::Timeout) => {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::ProtocolTimedOut,
                ));
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::ProtocolDisconnected,
                ));
            }
        }
    }
}

fn ensure_beichen_background_slot_available(
    running: &mut RunningSidecar,
) -> Result<(), ManagedSidecarError> {
    // A caller retry may be the first pipe owner since the deadline. Drain a
    // bounded number of queued frames without waiting or running host callbacks.
    for _ in 0..BEICHEN_BACKGROUND_DRAIN_LIMIT {
        if !matches!(running.beichen_background, BeichenBackgroundSlot::Unresolved(_))
            || !harvest_one_beichen_frame(running)?
        {
            break;
        }
    }
    if matches!(running.beichen_background, BeichenBackgroundSlot::Unresolved(_)) {
        return Err(ManagedSidecarError {
            failure_code: Some(BEICHEN_BACKGROUND_REQUEST_BUSY.to_owned()),
            failure_retryable: Some(true),
            ..ManagedSidecarError::new(ManagedSidecarErrorKind::RequestFailed)
        });
    }
    Ok(())
}

fn harvest_one_beichen_frame(running: &mut RunningSidecar) -> Result<bool, ManagedSidecarError> {
    if running.deferred_output.len() >= MAX_DEFERRED_OUTPUT_FRAMES {
        return Ok(false);
    }
    match running.output.try_recv() {
        Ok(Ok(frame)) => {
            if !discard_stale_beichen_frame(&mut running.beichen_background,
                    &mut running.beichen_ordinary_recovery, &frame, None)
                && !is_retired_library_frame(&mut running.retired_library_requests, &frame)
            {
                running.deferred_output.push_back(Ok(frame));
            }
            Ok(true)
        }
        Err(TryRecvError::Empty) => Ok(false),
        Ok(Err(kind)) => Err(ManagedSidecarError::new(kind)),
        Err(TryRecvError::Disconnected) => Err(ManagedSidecarError::new(ManagedSidecarErrorKind::ProtocolDisconnected)),
    }
}

fn assess_beichen_ordinary_saturation(running: &mut RunningSidecar) -> Option<&'static str> {
    let recovery = &mut running.beichen_ordinary_recovery;
    if !recovery.saturated() {
        recovery.consecutive_saturated_checks = 0;
        return None;
    }
    recovery.consecutive_saturated_checks = recovery.consecutive_saturated_checks.saturating_add(1);
    if recovery.consecutive_saturated_checks < BEICHEN_ORDINARY_STALL_CHECKS {
        return None;
    }
    // The independent health failure threshold has not been reached, but all
    // ordinary slots are still unconfirmed. Sweep queued terminals once more
    // without executing any detached host callback before isolating.
    for _ in 0..BEICHEN_BACKGROUND_DRAIN_LIMIT {
        if !running.beichen_ordinary_recovery.saturated() {
            return None;
        }
        match harvest_one_beichen_frame(running) {
            Ok(true) => {}
            Ok(false) => break,
            Err(error) => return Some(diagnostic_for_beichen_revalidation(error.kind())),
        }
    }
    running.beichen_ordinary_recovery.saturated().then_some("ordinary_slots_stalled")
}

fn is_retired_library_frame(retired: &mut HashSet<String>, frame: &SidecarOutboundFrame) -> bool {
    // Cancel can race after the handler has already sent its terminal reply.
    // The private request namespace never needs a Cancel ACK: it describes
    // only the inbound request thread, not any admitted turn.
    if is_private_schedule_cancel_ack(frame) {
        return true;
    }
    let id = match frame {
        SidecarOutboundFrame::Result(result) => Some(result.request_id.as_str()),
        SidecarOutboundFrame::Failure(failure) => failure.request_id.as_deref(),
        _ => None,
    };
    id.is_some_and(|id| retired.remove(id))
}

fn is_private_schedule_cancel_ack(frame: &SidecarOutboundFrame) -> bool {
    matches!(frame, SidecarOutboundFrame::CancelAccepted(ack)
        if ack.request_id.starts_with(PRIVATE_SCHEDULE_REQUEST_PREFIX))
}

fn take_matching_deferred_frame(
    deferred: &mut VecDeque<Result<SidecarOutboundFrame, ManagedSidecarErrorKind>>,
    is_relevant: &mut impl FnMut(&SidecarOutboundFrame) -> bool,
) -> Option<Result<SidecarOutboundFrame, ManagedSidecarErrorKind>> {
    let matching_index = deferred.iter().position(|frame| match frame {
        Ok(frame) => is_relevant(frame),
        Err(_) => true,
    })?;
    deferred.remove(matching_index)
}

fn random_hex(byte_length: usize) -> Result<String, ManagedSidecarError> {
    let mut bytes = vec![0_u8; byte_length];
    getrandom::fill(&mut bytes)
        .map_err(|_| ManagedSidecarError::new(ManagedSidecarErrorKind::RandomUnavailable))?;
    if bytes.iter().all(|byte| *byte == 0) {
        return Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::RandomUnavailable,
        ));
    }
    let mut output = String::with_capacity(byte_length * 2);
    for byte in bytes {
        use fmt::Write as _;
        write!(&mut output, "{byte:02x}")
            .map_err(|_| ManagedSidecarError::new(ManagedSidecarErrorKind::RandomUnavailable))?;
    }
    Ok(output)
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(1)
        .max(1)
}

fn validated_test_capture_environment() -> Option<(String, u64)> {
    let session = std::env::var(TEST_CAPTURE_SESSION_ENVIRONMENT).ok()?;
    if !(16..=32).contains(&session.len())
        || !session
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return None;
    }
    let deadline = std::env::var(TEST_CAPTURE_DEADLINE_ENVIRONMENT)
        .ok()?
        .parse::<u64>()
        .ok()?;
    let now = now_unix_ms();
    (deadline > now && deadline.saturating_sub(now) <= TEST_CAPTURE_MAX_FUTURE_MS)
        .then_some((session, deadline))
}

fn hidden_command(executable: &Path) -> Command {
    let mut command = Command::new(executable);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

fn terminate_child(
    child: &mut Child,
    timeout: Duration,
) -> std::io::Result<ChildTerminationOutcome> {
    terminate_child_before(child, Instant::now() + timeout)
}

fn terminate_child_before(
    child: &mut Child,
    deadline: Instant,
) -> std::io::Result<ChildTerminationOutcome> {
    if let Some(status) = child.try_wait()? {
        return Ok(ChildTerminationOutcome::Exited {
            status,
            terminated: false,
        });
    }
    let terminated = match child.kill() {
        Ok(()) => true,
        Err(error) => {
            if let Some(status) = child.try_wait()? {
                return Ok(ChildTerminationOutcome::Exited {
                    status,
                    terminated: false,
                });
            }
            return Err(error);
        }
    };
    if Instant::now() >= deadline {
        return Ok(ChildTerminationOutcome::TimedOut);
    }
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(ChildTerminationOutcome::Exited { status, terminated });
        }
        if Instant::now() >= deadline {
            return Ok(ChildTerminationOutcome::TimedOut);
        }
        thread::sleep(
            deadline
                .saturating_duration_since(Instant::now())
                .min(HEALTH_POLL_INTERVAL),
        );
    }
}

fn terminate_running_sidecar(
    running: &mut RunningSidecar,
    timeout: Duration,
) -> Result<(std::process::ExitStatus, bool), ManagedSidecarError> {
    terminate_running_sidecar_before(running, Instant::now() + timeout)
}

fn terminate_running_sidecar_before(
    running: &mut RunningSidecar,
    deadline: Instant,
) -> Result<(std::process::ExitStatus, bool), ManagedSidecarError> {
    match terminate_child_before(&mut running.child, deadline) {
        Ok(ChildTerminationOutcome::Exited { status, terminated }) => Ok((status, terminated)),
        Ok(ChildTerminationOutcome::TimedOut) => {
            running.termination_requested = true;
            Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::ShutdownTimedOut,
            ))
        }
        Err(error) => {
            running.termination_requested = true;
            Err(ManagedSidecarError::io(
                ManagedSidecarErrorKind::ShutdownFailed,
                error,
            ))
        }
    }
}

fn normalize_existing_file(path: &Path) -> Result<PathBuf, ManagedSidecarError> {
    validate_absolute_clean_path(path)?;
    let path = path.canonicalize().map_err(|error| {
        ManagedSidecarError::io(ManagedSidecarErrorKind::RuntimeUnavailable, error)
    })?;
    if !path.is_file() {
        return Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::RuntimeUnavailable,
        ));
    }
    Ok(path)
}

fn normalize_existing_directory(path: &Path) -> Result<PathBuf, ManagedSidecarError> {
    validate_absolute_clean_path(path)?;
    let path = path.canonicalize().map_err(|error| {
        ManagedSidecarError::io(ManagedSidecarErrorKind::RuntimeUnavailable, error)
    })?;
    if !path.is_dir() {
        return Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::RuntimeUnavailable,
        ));
    }
    Ok(path)
}

fn normalize_writable_directory(path: &Path) -> Result<PathBuf, ManagedSidecarError> {
    validate_absolute_clean_path(path)?;
    fs::create_dir_all(path).map_err(|error| {
        ManagedSidecarError::io(ManagedSidecarErrorKind::DataRootUnavailable, error)
    })?;
    let path = path.canonicalize().map_err(|error| {
        ManagedSidecarError::io(ManagedSidecarErrorKind::DataRootUnavailable, error)
    })?;
    let probe = path.join(format!(".write-probe-{}", random_hex(8)?));
    fs::write(&probe, b"ready").map_err(|error| {
        ManagedSidecarError::io(ManagedSidecarErrorKind::DataRootUnavailable, error)
    })?;
    fs::remove_file(probe).map_err(|error| {
        ManagedSidecarError::io(ManagedSidecarErrorKind::DataRootUnavailable, error)
    })?;
    Ok(path)
}

fn normalize_deferred_directory(path: &Path) -> Result<PathBuf, ManagedSidecarError> {
    validate_absolute_clean_path(path)?;
    if path.exists() {
        let normalized = path.canonicalize().map_err(|error| {
            ManagedSidecarError::io(ManagedSidecarErrorKind::DataRootUnavailable, error)
        })?;
        if !normalized.is_dir() {
            return Err(ManagedSidecarError::new(
                ManagedSidecarErrorKind::DataRootUnavailable,
            ));
        }
        return Ok(normalized);
    }

    let mut missing_parts = Vec::new();
    let mut ancestor = path;
    while !ancestor.exists() {
        let name = ancestor.file_name().ok_or_else(|| {
            ManagedSidecarError::new(ManagedSidecarErrorKind::DataRootUnavailable)
        })?;
        missing_parts.push(name.to_os_string());
        ancestor = ancestor.parent().ok_or_else(|| {
            ManagedSidecarError::new(ManagedSidecarErrorKind::DataRootUnavailable)
        })?;
    }
    if !ancestor.is_dir() {
        return Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::DataRootUnavailable,
        ));
    }

    let mut normalized = ancestor.canonicalize().map_err(|error| {
        ManagedSidecarError::io(ManagedSidecarErrorKind::DataRootUnavailable, error)
    })?;
    for part in missing_parts.into_iter().rev() {
        normalized.push(part);
    }
    Ok(normalized)
}

fn validate_absolute_clean_path(path: &Path) -> Result<(), ManagedSidecarError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|component| component == Component::ParentDir)
    {
        return Err(ManagedSidecarError::new(
            ManagedSidecarErrorKind::InvalidPath,
        ));
    }
    Ok(())
}

fn overlaps(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

fn valid_environment_name(value: &str) -> bool {
    (3..=128).contains(&value.len())
        && value
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_uppercase() || byte == b'_')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

fn valid_bootstrap_protocol(value: &str) -> bool {
    (3..=128).contains(&value.len())
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-' | b'_')
        })
}

fn valid_bootstrap_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

fn valid_sha256(value: &str) -> bool {
    value.len() == SHA256_HEX_LENGTH
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_reason_code(value: &str) -> bool {
    if value.len() > 128 || !value.contains('.') {
        return false;
    }
    value.split('.').all(|segment| {
        segment
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase())
            && segment
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
    })
}

fn transient_health_error(kind: ManagedSidecarErrorKind) -> bool {
    matches!(
        kind,
        ManagedSidecarErrorKind::ProtocolTimedOut
            | ManagedSidecarErrorKind::ProtocolDisconnected
            | ManagedSidecarErrorKind::HealthCheckTimedOut
    )
}

fn valid_diagnostic_namespace(value: &str) -> bool {
    (3..=96).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.')
        && value.split('.').all(|segment| !segment.is_empty())
}

fn valid_option_name(value: &str) -> bool {
    (4..=64).contains(&value.len())
        && value.starts_with("--")
        && value[2..]
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && value[2..].split('-').all(|segment| !segment.is_empty())
}

fn diagnostic_for_error(kind: ManagedSidecarErrorKind) -> &'static str {
    match kind {
        ManagedSidecarErrorKind::AuthenticationFailed => "authentication_failed",
        ManagedSidecarErrorKind::ProtocolTimedOut
        | ManagedSidecarErrorKind::HealthCheckTimedOut => "protocol_timed_out",
        ManagedSidecarErrorKind::ProtocolDisconnected => "protocol_disconnected",
        ManagedSidecarErrorKind::ProtocolFrameTooLarge => "protocol_frame_too_large",
        ManagedSidecarErrorKind::BootstrapProtocolMismatch => "bootstrap_protocol_mismatch",
        ManagedSidecarErrorKind::BootstrapStateInvalid => "bootstrap_state_invalid",
        ManagedSidecarErrorKind::BootstrapControlProtocolInvalid => {
            "bootstrap_control_protocol_invalid"
        }
        ManagedSidecarErrorKind::ProcessContainmentFailed => "process_containment_failed",
        _ => "health_failed",
    }
}

fn diagnostic_for_beichen_revalidation(kind: ManagedSidecarErrorKind) -> &'static str {
    if kind == ManagedSidecarErrorKind::ProtocolFailed {
        "protocol_failed"
    } else {
        diagnostic_for_error(kind)
    }
}

fn beichen_ordinary_deadline() -> ManagedSidecarError {
    ManagedSidecarError {
        failure_code: Some("beichen.request_timed_out".to_owned()),
        failure_retryable: Some(false),
        ..ManagedSidecarError::new(ManagedSidecarErrorKind::RequestTimedOut)
    }
}

fn diagnostic_error_kind(kind: ManagedSidecarErrorKind) -> &'static str {
    match kind {
        ManagedSidecarErrorKind::InvalidProfile => "invalid_profile",
        ManagedSidecarErrorKind::InvalidPath => "invalid_path",
        ManagedSidecarErrorKind::InvalidStartupArgument => "invalid_startup_argument",
        ManagedSidecarErrorKind::InvalidHostRequestRoute => "invalid_host_request_route",
        ManagedSidecarErrorKind::HostRequestRouteAlreadyRegistered => {
            "host_request_route_already_registered"
        }
        ManagedSidecarErrorKind::HostRequestRouteLimitExceeded => {
            "host_request_route_limit_exceeded"
        }
        ManagedSidecarErrorKind::RuntimeUnavailable => "runtime_unavailable",
        ManagedSidecarErrorKind::DataRootUnavailable => "data_root_unavailable",
        ManagedSidecarErrorKind::RandomUnavailable => "random_unavailable",
        ManagedSidecarErrorKind::StartupFailed => "startup_failed",
        ManagedSidecarErrorKind::ProcessContainmentFailed => "process_containment_failed",
        ManagedSidecarErrorKind::NotRunning => "not_running",
        ManagedSidecarErrorKind::AuthenticationFailed => "authentication_failed",
        ManagedSidecarErrorKind::ProtocolFailed => "protocol_failed",
        ManagedSidecarErrorKind::ProtocolTimedOut => "protocol_timed_out",
        ManagedSidecarErrorKind::ProtocolDisconnected => "protocol_disconnected",
        ManagedSidecarErrorKind::ProtocolFrameTooLarge => "protocol_frame_too_large",
        ManagedSidecarErrorKind::HealthCheckFailed => "health_check_failed",
        ManagedSidecarErrorKind::HealthCheckTimedOut => "health_check_timed_out",
        ManagedSidecarErrorKind::BootstrapProtocolMismatch => "bootstrap_protocol_mismatch",
        ManagedSidecarErrorKind::BootstrapStateInvalid => "bootstrap_state_invalid",
        ManagedSidecarErrorKind::BootstrapControlUnavailable => "bootstrap_control_unavailable",
        ManagedSidecarErrorKind::BootstrapControlInvalidState => "bootstrap_control_invalid_state",
        ManagedSidecarErrorKind::BootstrapControlRejected => "bootstrap_control_rejected",
        ManagedSidecarErrorKind::BootstrapControlProtocolInvalid => {
            "bootstrap_control_protocol_invalid"
        }
        ManagedSidecarErrorKind::ReservedOperation => "reserved_operation",
        ManagedSidecarErrorKind::RuntimeNotReady => "runtime_not_ready",
        ManagedSidecarErrorKind::RequestCancelled => "request_cancelled",
        ManagedSidecarErrorKind::RequestFailed => "request_failed",
        ManagedSidecarErrorKind::RequestTimedOut => "request_timed_out",
        ManagedSidecarErrorKind::ShutdownFailed => "shutdown_failed",
        ManagedSidecarErrorKind::ShutdownTimedOut => "shutdown_timed_out",
        ManagedSidecarErrorKind::ProcessIdMismatch => "process_id_mismatch",
    }
}

fn diagnostic_operation_class(operation: &str) -> &'static str {
    if operation == MANAGED_SIDECAR_REPAIR_CHANNEL_CONTROL_OPERATION {
        "repair_control"
    } else if operation.starts_with("beichen.") {
        "beichen_task"
    } else if operation.starts_with("component.") {
        "component_task"
    } else if operation.starts_with("resource.") {
        "resource_task"
    } else if operation.starts_with("llm.task.") {
        "llm_task"
    } else if operation.starts_with("llm.run.") {
        "llm_run"
    } else if operation.starts_with("llm.") {
        "llm_control"
    } else {
        "other"
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManagedSidecarErrorKind {
    InvalidProfile,
    InvalidPath,
    InvalidStartupArgument,
    InvalidHostRequestRoute,
    HostRequestRouteAlreadyRegistered,
    HostRequestRouteLimitExceeded,
    RuntimeUnavailable,
    DataRootUnavailable,
    RandomUnavailable,
    StartupFailed,
    ProcessContainmentFailed,
    NotRunning,
    AuthenticationFailed,
    ProtocolFailed,
    ProtocolTimedOut,
    ProtocolDisconnected,
    ProtocolFrameTooLarge,
    HealthCheckFailed,
    HealthCheckTimedOut,
    BootstrapProtocolMismatch,
    BootstrapStateInvalid,
    BootstrapControlUnavailable,
    BootstrapControlInvalidState,
    BootstrapControlRejected,
    BootstrapControlProtocolInvalid,
    ReservedOperation,
    RuntimeNotReady,
    RequestCancelled,
    RequestFailed,
    RequestTimedOut,
    ShutdownFailed,
    ShutdownTimedOut,
    ProcessIdMismatch,
}

#[derive(Debug)]
pub struct ManagedSidecarError {
    kind: ManagedSidecarErrorKind,
    io_kind: Option<std::io::ErrorKind>,
    failure_code: Option<String>,
    failure_retryable: Option<bool>,
    failure_retry_after_ms: Option<u64>,
    process_diagnostic: Option<Box<ManagedSidecarProcessDiagnostic>>,
}

impl ManagedSidecarError {
    const fn new(kind: ManagedSidecarErrorKind) -> Self {
        Self {
            kind,
            io_kind: None,
            failure_code: None,
            failure_retryable: None,
            failure_retry_after_ms: None,
            process_diagnostic: None,
        }
    }

    #[must_use]
    pub const fn invalid_startup_argument() -> Self {
        Self::new(ManagedSidecarErrorKind::InvalidStartupArgument)
    }

    fn io(kind: ManagedSidecarErrorKind, error: impl Into<std::io::Error>) -> Self {
        Self {
            kind,
            io_kind: Some(error.into().kind()),
            failure_code: None,
            failure_retryable: None,
            failure_retry_after_ms: None,
            process_diagnostic: None,
        }
    }

    fn request_failure(failure: &SidecarFailure) -> Self {
        Self {
            kind: if failure.code == "sidecar.request_cancelled" {
                ManagedSidecarErrorKind::RequestCancelled
            } else {
                ManagedSidecarErrorKind::RequestFailed
            },
            io_kind: None,
            failure_code: Some(failure.code.clone()),
            failure_retryable: Some(failure.retryable),
            failure_retry_after_ms: failure.retry_after_ms,
            process_diagnostic: None,
        }
    }

    fn bootstrap_control_failure(failure: &SidecarFailure) -> Self {
        Self {
            kind: ManagedSidecarErrorKind::BootstrapControlRejected,
            io_kind: None,
            failure_code: Some(failure.code.clone()),
            failure_retryable: Some(failure.retryable),
            failure_retry_after_ms: failure.retry_after_ms,
            process_diagnostic: None,
        }
    }

    #[must_use]
    pub const fn kind(&self) -> ManagedSidecarErrorKind {
        self.kind
    }

    #[must_use]
    pub const fn io_kind(&self) -> Option<std::io::ErrorKind> {
        self.io_kind
    }

    #[must_use]
    pub fn failure_code(&self) -> Option<&str> {
        self.failure_code.as_deref()
    }

    #[must_use]
    pub const fn failure_retryable(&self) -> Option<bool> {
        self.failure_retryable
    }

    #[must_use]
    pub const fn failure_retry_after_ms(&self) -> Option<u64> {
        self.failure_retry_after_ms
    }

    #[must_use]
    pub fn process_diagnostic(&self) -> Option<&ManagedSidecarProcessDiagnostic> {
        self.process_diagnostic.as_deref()
    }
}

impl fmt::Display for ManagedSidecarError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Managed sidecar error: {:?}", self.kind)
    }
}

impl std::error::Error for ManagedSidecarError {}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use yichen_contracts::{
        BEICHEN_FRONTEND_EMBED_OPERATION, BeichenFrontendEmbedInfo, SidecarResult,
    };

    const TEST_PROCESS_ID: &str = "beichen.sidecar";
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn bootstrap_diagnostic_preserves_safe_frame_location() {
        let mut stderr = BoundedStderr::default();
        stderr.append(
            &serde_json::to_vec(&json!({
                "error": "workbench.bootstrap_failed",
                "diagnostic": {
                    "stage": "runtime_start",
                    "exception_type": "ProductionConfigError",
                    "frame_owner": "core.yichen_llm_workbench.v2.production_config",
                    "frame_function": "validate_workbench_v2_production_settings",
                    "frame_line": 726
                }
            }))
            .expect("diagnostic JSON"),
        );
        let diagnostic = stderr.diagnostic(Some(1));
        assert_eq!(diagnostic.stage.as_deref(), Some("runtime_start"));
        assert_eq!(
            diagnostic.frame_owner.as_deref(),
            Some("core.yichen_llm_workbench.v2.production_config")
        );
        assert_eq!(
            diagnostic.frame_function.as_deref(),
            Some("validate_workbench_v2_production_settings")
        );
        assert_eq!(diagnostic.frame_line, Some(726));
    }

    #[test]
    fn bootstrap_diagnostic_rejects_paths_and_invalid_frame_bounds() {
        for line in [json!(-1), json!(0), json!(u64::MAX), json!("726")] {
            let mut stderr = BoundedStderr::default();
            stderr.append(
                &serde_json::to_vec(&json!({
                    "diagnostic": {
                        "frame_owner": "C:\\private\\configuration.py",
                        "frame_function": "x".repeat(129),
                        "frame_line": line
                    }
                }))
                .expect("diagnostic JSON"),
            );
            let diagnostic = stderr.diagnostic(Some(1));
            assert_eq!(diagnostic.frame_owner, None);
            assert_eq!(diagnostic.frame_function, None);
            assert_eq!(diagnostic.frame_line, None);
        }
    }

    #[test]
    fn bootstrap_diagnostic_projects_only_the_bounded_recovery_envelope() {
        let mut stderr = BoundedStderr::default();
        stderr.append(
            &serde_json::to_vec(&json!({
                "error": "workbench.bootstrap_failed",
                "diagnostic": {
                    "stage": "runtime_start",
                    "recovery_envelope": {
                        "schema": "workbench.recovery-envelope-check.v1",
                        "stage": "catalog-compare",
                        "reason": "registry-digest-mismatch",
                        "live_execution_count": 3,
                        "execution_ordinal": 1,
                        "open_prepared_step_count": 1,
                        "envelope_parse_valid": true,
                        "envelope_type_valid": true,
                        "execution_id_matches": true,
                        "management_registry_sha256_matches": false,
                        "descriptor_count": 8,
                        "descriptor_match_count": 8,
                        "descriptor_missing_count": 0,
                        "descriptor_mismatch_count": 0,
                        "current_catalog_descriptor_count": 9,
                        "health_only_mismatch_count": 2,
                        "health_checked_at_only_mismatch_count": 1,
                        "descriptor_non_health_mismatch_count": 0,
                        "registry_hash_only_unattributed": false,
                        "failing_execution_alias": "0123456789abcdef",
                        "durable_registry_sha256_prefix": "1111111111111111",
                        "current_registry_sha256_prefix": "2222222222222222",
                        "raw_path": "C:\\private\\ledger"
                    }
                }
            }))
            .expect("diagnostic JSON"),
        );

        let diagnostic = stderr.diagnostic(Some(1));
        let recovery = recovery_envelope_from_stderr_tail(
            diagnostic.stderr_tail.as_deref().expect("stderr tail"),
        )
        .expect("recovery envelope");
        assert_eq!(recovery.stage, "catalog-compare");
        assert_eq!(recovery.reason, "registry-digest-mismatch");
        assert_eq!(recovery.live_execution_count, Some(3));
        assert_eq!(recovery.management_registry_sha256_matches, Some(false));
        assert_eq!(recovery.current_catalog_descriptor_count, Some(9));
        assert_eq!(recovery.health_only_mismatch_count, Some(2));
        assert_eq!(recovery.health_checked_at_only_mismatch_count, Some(1));
        assert_eq!(recovery.registry_hash_only_unattributed, Some(false));
        assert_eq!(
            recovery.durable_registry_sha256_prefix.as_deref(),
            Some("1111111111111111")
        );
        assert!(
            !recovery_envelope_diagnostic_json(&recovery)
                .to_string()
                .contains("private")
        );
    }

    #[test]
    fn process_failure_history_preserves_disconnect_before_restart_failure() {
        let root = TestRoot::new();
        let mut manager = startup_retry_test_manager(&root, false);
        let events = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&events);
        manager.set_diagnostic_observer(move |event| {
            observed.lock().expect("events").push(event);
        });

        let mut first = BoundedStderr::default();
        first.append(br#"{"error":"workbench.protocol_disconnected"}"#);
        manager.record_process_diagnostic(first.diagnostic(None));
        manager.schedule_failure(ExitCause::HealthFailed, None, "protocol_disconnected");

        manager.worker_generation = manager.worker_generation.saturating_add(1);
        let mut second = BoundedStderr::default();
        second.append(
            br#"{"error":"workbench.bootstrap_failed","diagnostic":{"stage":"runtime_start","exception_type":"KernelDormantError"}}"#,
        );
        manager.record_process_diagnostic(second.diagnostic(Some(1)));
        manager.schedule_failure(ExitCause::HealthFailed, None, "bootstrap_state_invalid");

        let history = manager.failure_history();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].worker_generation, 1);
        assert!(
            history[0]
                .diagnostic_code
                .ends_with("bootstrap_state_invalid")
        );
        assert_eq!(history[1].worker_generation, 0);
        assert!(
            history[1]
                .diagnostic_code
                .ends_with("protocol_disconnected")
        );
        assert_eq!(
            history[1]
                .process_diagnostic
                .as_ref()
                .and_then(|diagnostic| diagnostic.error_code.as_deref()),
            Some("workbench.protocol_disconnected")
        );
        let events = events.lock().expect("events");
        assert_eq!(
            events
                .iter()
                .filter(|event| event["phase"] == "process_failure")
                .count(),
            2
        );
        assert!(
            !events
                .iter()
                .any(|event| event.get("stderr_tail").is_some())
        );
    }

    #[test]
    fn r21_diagnostic_caller_alias_is_consumed_once_and_never_changes_payloads() {
        let root = TestRoot::new();
        let mut manager = startup_retry_test_manager(&root, false);
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        manager.set_diagnostic_observer(move |event| {
            captured
                .lock()
                .expect("diagnostic capture lock")
                .push(event)
        });
        manager.set_diagnostic_caller_sequence(42);
        manager
            .next_request_diagnostic_observer()
            .expect("first observer")(json!({"phase":"request_started"}));
        manager
            .next_request_diagnostic_observer()
            .expect("next observer")(json!({"phase":"request_started"}));
        let events = events.lock().expect("diagnostic events lock");
        assert_eq!(events[0]["caller_request_sequence"], 42);
        assert!(events[1]["caller_request_sequence"].is_null());
        assert_eq!(events[0].as_object().expect("diagnostic object").len(), 2);
    }

    #[test]
    fn steady_health_receives_original_reply_after_a_sleep_gap() {
        use std::cell::Cell;

        let timeout = Duration::from_secs(8);
        let awake_start = Duration::from_secs(10);
        let sample = Cell::new((Duration::ZERO, awake_start));
        let mut budget = HealthResponseBudget::new(timeout, Some(awake_start));
        let mut waits = Vec::new();
        let request_id = "health-original";
        let frame = receive_health_frame(
            true,
            || {
                let (elapsed, awake) = sample.get();
                budget.remaining(elapsed, Some(awake))
            },
            |remaining| {
                waits.push(remaining);
                if waits.len() == 1 {
                    sample.set((
                        Duration::from_secs(3600),
                        awake_start + Duration::from_secs(1),
                    ));
                    return Err(ManagedSidecarError::new(
                        ManagedSidecarErrorKind::ProtocolTimedOut,
                    ));
                }
                let reply = SidecarOutboundFrame::Result(SidecarResult {
                    protocol_version: SIDECAR_PROTOCOL_VERSION,
                    request_id: request_id.to_owned(),
                    sequence: 1,
                    payload: json!({"status": "ready"}),
                });
                assert!(frame_is_relevant_to_request(&reply, request_id));
                Ok(reply)
            },
        )
        .expect("correlated reply after the OS resumes");
        assert!(matches!(frame, SidecarOutboundFrame::Result(_)));
        assert_eq!(waits, [timeout, Duration::from_secs(7)]);
    }

    #[test]
    fn steady_health_awake_timeout_and_disconnect_keep_their_failure_semantics() {
        use std::cell::Cell;

        let timeout = Duration::from_millis(20);
        let awake_start = Duration::from_secs(60);
        for kind in [
            ManagedSidecarErrorKind::ProtocolTimedOut,
            ManagedSidecarErrorKind::ProtocolDisconnected,
        ] {
            let awake = Cell::new(awake_start);
            let mut budget = HealthResponseBudget::new(timeout, Some(awake_start));
            let mut calls = 0;
            let failed = receive_health_frame(
                true,
                || budget.remaining(Duration::from_secs(100), Some(awake.get())),
                |_| {
                    calls += 1;
                    if kind == ManagedSidecarErrorKind::ProtocolTimedOut {
                        awake.set(awake_start + timeout);
                    }
                    Err::<(), _>(ManagedSidecarError::new(kind))
                },
            )
            .expect_err("awake time exhausted or pipe closed");
            assert_eq!(failed.kind(), kind);
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn steady_health_missing_regressed_and_stalled_clock_samples_are_bounded() {
        let timeout = Duration::from_secs(8);
        let start = Duration::from_secs(20);
        for invalid in [None, Some(start)] {
            let mut budget = HealthResponseBudget::new(timeout, Some(start));
            assert_eq!(
                budget.remaining(Duration::from_secs(5), Some(start + Duration::from_secs(1))),
                Duration::from_secs(7),
            );
            assert_eq!(
                budget.remaining(Duration::from_secs(7), invalid),
                Duration::from_secs(1),
            );
            assert_eq!(
                budget.remaining(timeout, Some(start + Duration::from_secs(2))),
                Duration::ZERO,
            );
        }
        let mut calls = 0;
        let result = receive_health_frame(
            true,
            || timeout,
            |_| {
                calls += 1;
                Err::<(), _>(ManagedSidecarError::new(
                    ManagedSidecarErrorKind::ProtocolTimedOut,
                ))
            },
        );
        assert_eq!(
            result.expect_err("stalled clock").kind(),
            ManagedSidecarErrorKind::ProtocolTimedOut,
        );
        assert_eq!(calls, 2, "one paused wait may be retried, not an endless series");
    }

    #[test]
    #[cfg(windows)]
    fn r21_health_timeout_keeps_dispatch_and_wait_evidence() {
        let root = TestRoot::new();
        let mut manager = manager_with_stubborn_process(&root, &root.0.join("health-fixture.txt"));
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        manager.set_diagnostic_observer(move |event| {
            captured
                .lock()
                .expect("diagnostic capture lock")
                .push(event)
        });
        manager.set_diagnostic_caller_sequence(51);
        let observer = manager.next_request_diagnostic_observer();
        let result = request_health(
            manager.running.as_mut().expect("running health fixture"),
            "yichen-beichen-bootstrap.v1",
            None,
            ManagedSidecarBootstrapMode::LegacyRuntimeReady,
            1,
            ReplyBudget::Response(Duration::from_millis(20)),
            true,
            &manager.background_host_request_routes,
            false,
            false,
            observer.as_ref(),
            1,
            None,
        );
        assert!(result.is_err());
        let running = manager.running.as_mut().expect("running health fixture");
        running.child.wait().expect("reap health fixture");
        let events = events.lock().expect("diagnostic events lock");
        let phases: Vec<_> = events
            .iter()
            .map(|event| event["phase"].as_str().expect("diagnostic phase"))
            .collect();
        assert_eq!(
            phases,
            [
                "health_started",
                "health_dispatch_started",
                "health_response_wait_started",
                "health_finished"
            ]
        );
        assert_eq!(
            events.last().expect("terminal diagnostic")["outcome"],
            "failed"
        );
        assert!(!events.last().expect("terminal diagnostic")["error_kind"].is_null());
        assert!(
            events
                .iter()
                .all(|event| event["caller_request_sequence"] == 51)
        );
    }

    #[test]
    fn request_failure_preserves_the_validated_sidecar_reason() {
        let error = ManagedSidecarError::request_failure(&SidecarFailure {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            request_id: Some("request-1".to_owned()),
            sequence: Some(1),
            code: "llm.workbench.queue_full".to_owned(),
            retryable: true,
            retry_after_ms: Some(12_000),
        });

        assert_eq!(error.kind(), ManagedSidecarErrorKind::RequestFailed);
        assert_eq!(error.failure_code(), Some("llm.workbench.queue_full"));
        assert_eq!(error.failure_retryable(), Some(true));
        assert_eq!(error.failure_retry_after_ms(), Some(12_000));
    }

    fn result_frame(request_id: &str, sequence: u32) -> SidecarOutboundFrame {
        SidecarOutboundFrame::Result(SidecarResult {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            request_id: request_id.to_owned(),
            sequence,
            payload: json!({"request_id": request_id}),
        })
    }

    #[test]
    fn correlated_wait_retains_unrelated_frames_without_front_queue_spin() {
        let mut deferred = VecDeque::from([
            Ok(result_frame("background-a", 1)),
            Ok(result_frame("health-request", 2)),
            Ok(result_frame("background-b", 3)),
        ]);

        let selected = take_matching_deferred_frame(&mut deferred, &mut |frame| {
            matches!(frame, SidecarOutboundFrame::Result(result) if result.request_id == "health-request")
        })
        .expect("correlated health frame")
        .expect("valid frame");

        assert!(matches!(
            selected,
            SidecarOutboundFrame::Result(result) if result.request_id == "health-request"
        ));
        assert_eq!(deferred.len(), 2);
        assert!(matches!(
            deferred.pop_front(),
            Some(Ok(SidecarOutboundFrame::Result(result))) if result.request_id == "background-a"
        ));
        assert!(matches!(
            deferred.pop_front(),
            Some(Ok(SidecarOutboundFrame::Result(result))) if result.request_id == "background-b"
        ));
    }

    #[test]
    fn exit_observations_use_unix_wall_clock_milliseconds() {
        assert!(now_unix_ms() > 1_600_000_000_000);
    }

    fn background_host_request(parent_request_id: &str) -> SidecarHostRequest {
        SidecarHostRequest {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            parent_request_id: parent_request_id.to_owned(),
            gateway_request_id: "gateway-request-01".to_owned(),
            operation: "resource.stage1.boundary_scan".to_owned(),
            payload: json!({"candidate_id": "candidate-01"}),
        }
    }

    #[test]
    fn persistent_routes_dispatch_only_the_exact_background_parent_request() {
        let mut routes = BackgroundHostRequestRoutes::default();
        routes
            .register(
                "workbench-run-01".to_owned(),
                Arc::new(|request| {
                    assert_eq!(request.operation, "resource.stage1.boundary_scan");
                    Ok(json!({"accepted": true}))
                }),
            )
            .expect("register route");

        let accepted = routes
            .dispatch(&background_host_request("workbench-run-01"))
            .expect("matching route response");
        assert!(accepted.accepted);
        assert_eq!(
            accepted.frame,
            SidecarInboundFrame::HostResult(SidecarHostResult {
                protocol_version: SIDECAR_PROTOCOL_VERSION,
                gateway_request_id: "gateway-request-01".to_owned(),
                payload: json!({"accepted": true}),
            })
        );

        let rejected = routes
            .dispatch(&background_host_request("other-workbench-run"))
            .expect("unknown route rejection");
        assert!(!rejected.accepted);
        assert_eq!(
            rejected.frame,
            SidecarInboundFrame::HostFailure(SidecarHostFailure {
                protocol_version: SIDECAR_PROTOCOL_VERSION,
                gateway_request_id: "gateway-request-01".to_owned(),
                code: HOST_GATEWAY_UNAVAILABLE_CODE.to_owned(),
            })
        );
    }

    #[test]
    fn persistent_routes_fail_closed_for_invalid_handler_responses() {
        let mut routes = BackgroundHostRequestRoutes::default();
        routes
            .register(
                "workbench-run-01".to_owned(),
                Arc::new(|_| Ok(json!(["not-an-object"]))),
            )
            .expect("register route");

        let oversized_or_non_object = routes
            .dispatch(&background_host_request("workbench-run-01"))
            .expect("invalid response rejection");
        assert!(!oversized_or_non_object.accepted);
        assert_eq!(
            oversized_or_non_object.frame,
            SidecarInboundFrame::HostFailure(SidecarHostFailure {
                protocol_version: SIDECAR_PROTOCOL_VERSION,
                gateway_request_id: "gateway-request-01".to_owned(),
                code: HOST_RESPONSE_TOO_LARGE_CODE.to_owned(),
            })
        );

        let mut routes = BackgroundHostRequestRoutes::default();
        routes
            .register(
                "workbench-run-02".to_owned(),
                Arc::new(|_| Err("not a protocol failure code".to_owned())),
            )
            .expect("register route");
        let invalid_code = routes
            .dispatch(&background_host_request("workbench-run-02"))
            .expect("invalid failure code rejection");
        assert!(!invalid_code.accepted);
        assert_eq!(
            invalid_code.frame,
            SidecarInboundFrame::HostFailure(SidecarHostFailure {
                protocol_version: SIDECAR_PROTOCOL_VERSION,
                gateway_request_id: "gateway-request-01".to_owned(),
                code: HOST_GATEWAY_FAILED_CODE.to_owned(),
            })
        );
    }

    #[test]
    fn persistent_routes_contain_handler_panics_and_remain_usable() {
        let attempts = Arc::new(AtomicU64::new(0));
        let handler_attempts = Arc::clone(&attempts);
        let mut routes = BackgroundHostRequestRoutes::default();
        routes
            .register(
                "workbench-run-01".to_owned(),
                Arc::new(move |_| {
                    if handler_attempts.fetch_add(1, Ordering::Relaxed) == 0 {
                        panic!("simulated host handler panic");
                    }
                    Ok(json!({"accepted": true}))
                }),
            )
            .expect("register route");

        let first = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            routes
                .dispatch(&background_host_request("workbench-run-01"))
                .expect("contained handler panic response")
        }))
        .expect("handler panic must not escape the host gateway");
        assert!(!first.accepted);
        assert_eq!(
            first.frame,
            SidecarInboundFrame::HostFailure(SidecarHostFailure {
                protocol_version: SIDECAR_PROTOCOL_VERSION,
                gateway_request_id: "gateway-request-01".to_owned(),
                code: HOST_GATEWAY_PANICKED_CODE.to_owned(),
            })
        );

        let second = routes
            .dispatch(&background_host_request("workbench-run-01"))
            .expect("route remains usable after panic");
        assert!(second.accepted);
    }

    #[test]
    fn persistent_routes_run_handlers_outside_the_calling_thread() {
        let caller_thread = thread::current().id();
        let mut routes = BackgroundHostRequestRoutes::default();
        routes
            .register(
                "workbench-run-01".to_owned(),
                Arc::new(move |_| {
                    assert_ne!(thread::current().id(), caller_thread);
                    Ok(json!({"accepted": true}))
                }),
            )
            .expect("register route");

        assert!(
            routes
                .dispatch(&background_host_request("workbench-run-01"))
                .expect("off-thread handler response")
                .accepted
        );
    }

    #[test]
    fn synchronous_host_failure_preserves_a_dynamic_stable_cause_code() {
        let request = background_host_request("workbench-run-01");
        let code = "resource.stage1_host.storage_rejected.invalidrecord.a.fact_write";

        assert_eq!(
            synchronous_host_response_frame(&request, Err(code.to_owned())),
            SidecarInboundFrame::HostFailure(SidecarHostFailure {
                protocol_version: SIDECAR_PROTOCOL_VERSION,
                gateway_request_id: "gateway-request-01".to_owned(),
                code: code.to_owned(),
            })
        );
    }

    #[test]
    fn persistent_route_registration_rejects_ambiguous_keys_and_is_releasable() {
        let mut routes = BackgroundHostRequestRoutes::default();
        let handler: BackgroundHostRequestHandler = Arc::new(|_| Ok(json!({})));
        assert_eq!(
            routes
                .register("contains whitespace".to_owned(), Arc::clone(&handler))
                .expect_err("invalid parent request ID")
                .kind(),
            ManagedSidecarErrorKind::InvalidHostRequestRoute
        );
        routes
            .register("workbench-run-01".to_owned(), Arc::clone(&handler))
            .expect("first route");
        assert_eq!(
            routes
                .register("workbench-run-01".to_owned(), Arc::clone(&handler))
                .expect_err("duplicate route")
                .kind(),
            ManagedSidecarErrorKind::HostRequestRouteAlreadyRegistered
        );
        assert!(routes.unregister("workbench-run-01"));
        assert!(!routes.unregister("workbench-run-01"));
        routes
            .register("workbench-run-01".to_owned(), handler)
            .expect("route can be re-registered after release");
    }

    #[test]
    fn persistent_routes_can_be_cleared_when_the_sidecar_lifecycle_ends() {
        let mut routes = BackgroundHostRequestRoutes::default();
        routes
            .register("workbench-run-01".to_owned(), Arc::new(|_| Ok(json!({}))))
            .expect("register route");

        routes.clear();

        assert!(
            !routes
                .dispatch(&background_host_request("workbench-run-01"))
                .expect("cleared route rejection")
                .accepted
        );
    }

    fn beichen_profile() -> ManagedSidecarProfile {
        ManagedSidecarProfile::new(
            TEST_PROCESS_ID,
            "YICHEN_SIDECAR_SESSION_TOKEN",
            "beichen-sidecar-bootstrap.v1",
            "beichen",
        )
        .expect("Beichen test profile")
    }

    #[test]
    fn legacy_authentication_override_does_not_extend_health_or_other_profiles() {
        let default_profile = beichen_profile();
        let profile = default_profile
            .clone()
            .with_legacy_authentication_timeout(Duration::from_secs(60))
            .expect("legacy authentication budget");
        let previous_attempt = Instant::now() - Duration::from_secs(90);
        assert_eq!(
            authentication_stage_timeout(&profile, previous_attempt),
            Duration::from_secs(60)
        );
        assert_eq!(
            startup_stage_timeout(&profile, previous_attempt),
            Duration::from_secs(8)
        );
        assert_eq!(profile.health_timeout(), Duration::from_secs(8));
        assert_eq!(
            profile.shutdown_timeout(),
            default_profile.shutdown_timeout()
        );
        assert_eq!(profile.bootstrap_mode(), default_profile.bootstrap_mode());
        assert_eq!(
            profile.bootstrap_protocol(),
            default_profile.bootstrap_protocol()
        );
        assert_eq!(
            authentication_stage_timeout(&default_profile, previous_attempt),
            Duration::from_secs(8)
        );
        assert_eq!(
            startup_stage_timeout(&default_profile, previous_attempt),
            Duration::from_secs(8)
        );
        assert_eq!(default_profile.health_timeout(), Duration::from_secs(8));
    }

    #[test]
    fn legacy_authentication_override_rejects_zero_and_supervised_mode() {
        let policy = ManagedSidecarSupervisionPolicy::new(
            Duration::from_secs(60),
            Duration::from_secs(8),
            Duration::from_secs(8),
            Duration::from_secs(2),
            3,
            Duration::from_secs(30),
            Duration::from_secs(8),
            Duration::from_secs(8),
        )
        .expect("supervised policy");
        assert!(
            beichen_profile()
                .with_legacy_authentication_timeout(Duration::ZERO)
                .is_err()
        );
        assert!(
            beichen_profile()
                .with_legacy_authentication_timeout(Duration::from_secs(60))
                .expect("legacy override")
                .with_supervised_bootstrap("beichen-supervised-bootstrap.v1", policy)
                .is_err()
        );
        let supervised = beichen_profile()
            .with_supervised_bootstrap("beichen-supervised-bootstrap.v1", policy)
            .expect("supervised profile");
        assert!(
            beichen_profile()
                .with_legacy_startup_retry_limit(0)
                .is_err()
        );
        assert!(
            beichen_profile()
                .with_legacy_startup_retry_limit(3)
                .expect("legacy retry limit")
                .with_supervised_bootstrap("beichen-supervised-bootstrap.v1", policy)
                .is_err()
        );
        assert!(
            supervised
                .clone()
                .with_legacy_startup_retry_limit(3)
                .is_err()
        );
        assert!(
            supervised
                .clone()
                .with_legacy_authentication_timeout(Duration::from_secs(60))
                .is_err()
        );
        let expired_start = Instant::now() - Duration::from_secs(90);
        assert_eq!(
            authentication_stage_timeout(&supervised, expired_start),
            Duration::from_millis(1)
        );
        assert_eq!(
            startup_stage_timeout(&supervised, expired_start),
            Duration::from_millis(1)
        );
        assert_eq!(supervised.health_timeout(), Duration::from_secs(8));
    }

    fn beichen_config(
        executable: impl Into<PathBuf>,
        resource_root: impl Into<PathBuf>,
        data_root: impl Into<PathBuf>,
    ) -> Result<ManagedSidecarConfig, ManagedSidecarError> {
        ManagedSidecarConfig::new(beichen_profile(), executable, resource_root, data_root)
    }

    fn startup_retry_test_manager(root: &TestRoot, limited: bool) -> ManagedSidecarManager {
        let runtime = root.0.join("runtime");
        let resources = runtime.join("_internal");
        fs::create_dir_all(&resources).expect("test resources");
        let executable = runtime.join("fixture.exe");
        fs::write(&executable, b"not an executable").expect("test executable path");
        let profile = if limited {
            beichen_profile()
                .with_legacy_startup_retry_limit(3)
                .expect("startup retry limit")
        } else {
            beichen_profile()
        };
        let config = ManagedSidecarConfig::new(profile, executable, resources, root.0.join("data"))
            .expect("test config");
        ManagedSidecarManager::new(config).expect("test manager")
    }

    fn staged_health(status: &str) -> ManagedSidecarHealthSnapshot {
        let mut payload = serde_json::json!({"protocol": "fixture.v1", "status": status});
        if status == "failed" {
            payload["diagnostic_code"] = serde_json::json!("llm.workbench.bootstrap_failed");
        }
        parse_health_snapshot(
            payload,
            "fixture.v1",
            None,
            ManagedSidecarBootstrapMode::AuthenticatedRuntimeLoading,
            1,
        )
        .expect("staged health")
    }

    #[test]
    fn staged_startup_is_opt_in_and_does_not_extend_authentication_or_health() {
        let profile = beichen_profile()
            .with_staged_runtime_startup(REQUEST_TIMEOUT)
            .expect("staged profile");
        let started = Instant::now();
        assert!(authentication_stage_timeout(&profile, started) <= STARTUP_TIMEOUT);
        assert_eq!(profile.health_timeout(), HEALTH_TIMEOUT);
        assert_eq!(profile.shutdown_timeout(), SHUTDOWN_TIMEOUT);
        assert!(
            profile
                .clone()
                .with_legacy_authentication_timeout(REQUEST_TIMEOUT)
                .is_err()
        );
        assert!(
            beichen_profile()
                .with_staged_runtime_startup(Duration::ZERO)
                .is_err()
        );
        for mode in [
            ManagedSidecarBootstrapMode::LegacyRuntimeReady,
            ManagedSidecarBootstrapMode::SupervisedCoreReady,
        ] {
            assert!(
                parse_health_snapshot(
                    serde_json::json!({"protocol": "fixture.v1", "status": "starting"}),
                    "fixture.v1",
                    None,
                    mode,
                    1,
                )
                .is_err()
            );
        }
        assert_eq!(
            staged_health("starting").runtime_state.as_deref(),
            Some("loading")
        );
        let root = TestRoot::new();
        let manager = startup_retry_test_manager(&root, false);
        assert!(
            manager
                .config
                .clone()
                .with_startup_option("--staged-stdio", "true")
                .is_err()
        );
    }

    #[test]
    fn staged_startup_transitions_are_monotonic_and_failed_is_terminal() {
        let root = TestRoot::new();
        let mut manager = startup_retry_test_manager(&root, true);
        manager.config.profile = manager
            .config
            .profile
            .clone()
            .with_staged_runtime_startup(REQUEST_TIMEOUT)
            .expect("staged profile");
        manager.supervision.readiness = ManagedSidecarReadiness::Starting;
        manager.supervision.initialization_started_at = Some(Instant::now());
        manager
            .apply_health_snapshot(staged_health("starting"))
            .expect("loading");
        manager
            .apply_health_snapshot(staged_health("ready"))
            .expect("ready");
        assert!(
            manager
                .apply_health_snapshot(staged_health("starting"))
                .is_err()
        );
        assert_eq!(
            manager.supervision.readiness,
            ManagedSidecarReadiness::RuntimeReady
        );
        manager
            .apply_health_snapshot(staged_health("failed"))
            .expect("failure");
        assert!(
            manager
                .apply_health_snapshot(staged_health("ready"))
                .is_err()
        );
        assert_eq!(
            manager.supervision.readiness,
            ManagedSidecarReadiness::Failed
        );
    }

    #[test]
    fn staged_startup_repeated_health_never_renews_initialization_deadline() {
        let root = TestRoot::new();
        let mut manager = startup_retry_test_manager(&root, true);
        manager.config.profile = manager
            .config
            .profile
            .clone()
            .with_staged_runtime_startup(REQUEST_TIMEOUT)
            .expect("staged profile");
        manager.supervision.readiness = ManagedSidecarReadiness::Starting;
        let started = Instant::now() - Duration::from_secs(120);
        manager.supervision.initialization_started_at = Some(started);
        for _ in 0..3 {
            manager
                .apply_health_snapshot(staged_health("starting"))
                .expect("loading");
            assert_eq!(manager.supervision.initialization_started_at, Some(started));
        }
        manager.supervision.initialization_started_at = Some(Instant::now() - REQUEST_TIMEOUT);
        assert!(manager.initialization_expired());
        assert!(
            manager
                .apply_health_snapshot(staged_health("starting"))
                .is_err()
        );
        assert!(
            manager
                .apply_health_snapshot(staged_health("ready"))
                .is_err()
        );
        assert_eq!(
            manager.supervision.readiness,
            ManagedSidecarReadiness::Loading
        );
    }

    #[test]
    fn staged_startup_failures_keep_the_retry_cap_across_slow_initializations() {
        let root = TestRoot::new();
        let mut manager = startup_retry_test_manager(&root, true);
        manager.config.profile = manager
            .config
            .profile
            .clone()
            .with_staged_runtime_startup(REQUEST_TIMEOUT)
            .expect("staged profile");
        for failure in 1..=4 {
            manager.snapshot.phase = ProcessPhase::Starting;
            manager.clock_origin = Instant::now() - Duration::from_secs(failure * 181);
            manager.record_start_failure(ExitCause::HealthFailed, "initialization_timed_out");
            assert_eq!(manager.consecutive_startup_failures, failure as u32);
        }
        assert_eq!(manager.snapshot.phase, ProcessPhase::RestartExhausted);
        manager.clear_restart_budget();
        manager.snapshot.phase = ProcessPhase::Running;
        manager.schedule_failure(ExitCause::HealthFailed, None, "health_failed");
        assert_eq!(manager.consecutive_startup_failures, 0);
    }

    #[test]
    fn startup_retry_limit_survives_the_sliding_window_and_resets_explicitly() {
        let root = TestRoot::new();
        let mut manager = startup_retry_test_manager(&root, true);
        for failure in 1..=4 {
            manager.clock_origin = Instant::now() - Duration::from_secs(failure * 61);
            manager.record_start_failure(ExitCause::HealthFailed, "protocol_timed_out");
            assert_eq!(manager.consecutive_startup_failures, failure as u32);
            assert_eq!(manager.snapshot.restart_attempts_in_window, 1);
            assert_eq!(
                manager.snapshot.phase,
                if failure <= 3 {
                    ProcessPhase::RestartBackoff
                } else {
                    ProcessPhase::RestartExhausted
                }
            );
            assert!(manager.snapshot.validate().is_ok());
        }
        assert!(manager.snapshot.next_restart_at_ms.is_none());
        assert_eq!(
            manager.maintain().expect("exhausted maintenance"),
            ManagedSidecarMaintenanceOutcome::RestartExhausted
        );
        manager.clear_restart_budget();
        manager.record_start_failure(ExitCause::SpawnFailed, "fixture_start_failed");
        assert_eq!(manager.consecutive_startup_failures, 1);
        assert_eq!(manager.snapshot.phase, ProcessPhase::RestartBackoff);
    }

    #[test]
    fn startup_retry_limit_is_opt_in_and_does_not_count_runtime_failures() {
        let root = TestRoot::new();
        let mut manager = startup_retry_test_manager(&root, false);
        for failure in 1..=5 {
            manager.clock_origin = Instant::now() - Duration::from_secs(failure * 61);
            manager.record_start_failure(ExitCause::SpawnFailed, "fixture_start_failed");
            assert_eq!(manager.consecutive_startup_failures, 0);
            assert_eq!(manager.snapshot.phase, ProcessPhase::RestartBackoff);
        }
        manager.config.profile = manager
            .config
            .profile
            .clone()
            .with_legacy_startup_retry_limit(3)
            .expect("startup retry limit");
        manager.schedule_failure(ExitCause::HealthFailed, None, "health_failed");
        assert_eq!(manager.consecutive_startup_failures, 0);
    }

    #[cfg(windows)]
    #[test]
    fn a_failed_automatic_start_is_not_counted_twice_after_window_expiry() {
        let root = TestRoot::new();
        let mut manager = startup_retry_test_manager(&root, true);
        // Test spawn failure without asking Windows to load an invalid image.
        fs::remove_file(manager.config.executable()).expect("remove spawn-failure fixture");
        assert!(manager.start().is_err());
        assert_eq!(manager.consecutive_startup_failures, 1);
        manager.clock_origin = Instant::now() - Duration::from_secs(61);
        assert_eq!(
            manager.maintain().expect("automatic failed start"),
            ManagedSidecarMaintenanceOutcome::RestartScheduled
        );
        assert_eq!(manager.consecutive_startup_failures, 2);
        assert_eq!(manager.snapshot.restart_attempts_in_window, 1);
    }

    pub(super) struct TestRoot(pub(super) PathBuf);

    impl TestRoot {
        pub(super) fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-beichen-sidecar-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create test root");
            Self(path.canonicalize().expect("canonical test root"))
        }
    }

    #[test]
    fn workbench_cold_startup_budget_is_exact_and_never_renews() {
        let workbench = ManagedSidecarProfile::new(
            "llm.workbench.sidecar",
            "YICHEN_WORKBENCH_FIXTURE_TOKEN",
            "fixture.v1",
            "llm.workbench",
        )
        .unwrap();
        assert_eq!(workbench.workbench_cold_startup_timeout(), None);
        let staged = |initialization_timeout| {
            workbench.clone().with_staged_runtime_startup(initialization_timeout).unwrap()
        };
        let initialization_timeout = Duration::from_secs(180);
        let production = staged(initialization_timeout);
        assert_eq!(production.runtime_initialization_timeout, Some(initialization_timeout));
        assert_eq!(production.health_timeout(), Duration::from_secs(8));
        assert_eq!(REQUEST_TIMEOUT, Duration::from_secs(180));
        let short = Duration::from_secs(3);
        assert_eq!(staged(short).workbench_cold_startup_timeout(), Some(short));
        let cold = production.workbench_cold_startup_timeout().unwrap();
        assert_eq!(cold, Duration::from_secs(20));
        let start = Instant::now();
        let budget = ReplyBudget::ColdStartup(start + cold);
        assert_eq!(budget.remaining(start + Duration::from_secs(9)), Duration::from_secs(11));
        assert_eq!(budget.remaining(start + cold), Duration::ZERO);
        assert_eq!(budget.remaining(start + Duration::from_secs(21)), Duration::ZERO);
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove test root");
        }
    }

    #[test]
    fn configuration_requires_sibling_internal_resources_and_separate_data() {
        let root = TestRoot::new();
        let runtime = root.0.join("runtime");
        let resources = runtime.join("_internal");
        fs::create_dir_all(&resources).expect("resources");
        let executable = runtime.join("beichen-sidecar.exe");
        fs::write(&executable, b"fixture").expect("executable fixture");
        let data = root.0.join("data");

        let config = beichen_config(&executable, &resources, &data).expect("valid config");
        assert_eq!(
            config.resource_root(),
            resources.canonicalize().expect("canonical resources")
        );
        assert_eq!(
            config.data_root(),
            data.canonicalize().expect("canonical data")
        );

        assert!(beichen_config(&executable, &resources, runtime.join("data")).is_err());
    }

    #[test]
    fn deferred_data_root_normalization_does_not_create_or_probe_the_target() {
        let root = TestRoot::new();
        let target = root.0.join("not-created").join("profile");

        let normalized = normalize_deferred_directory(&target).expect("deferred data root");

        assert_eq!(normalized, target);
        assert!(!target.exists());
    }

    #[cfg(windows)]
    fn bootstrap_health_fixture(
        root: &TestRoot,
        worker_mode: &str,
        profile: ManagedSidecarProfile,
        scenario: &str,
    ) -> ManagedSidecarManager {
        let runtime = root.0.join("runtime");
        let resources = runtime.join("_internal");
        fs::create_dir_all(&resources).unwrap();
        let executable = runtime.join("fixture.exe");
        fs::write(&executable, b"fixture").unwrap();
        let config = ManagedSidecarConfig::new(profile, executable, resources, root.0.join("data"))
            .unwrap()
            .with_startup_option("--worker-mode", worker_mode)
            .unwrap();
        let mut manager = ManagedSidecarManager::new(config).unwrap();
        let script = r#"
            $phase = 'awaiting_data'; $gen = 7; $data = $null;
            while ($null -ne ($line = [Console]::In.ReadLine())) {
              $request = ConvertFrom-Json -InputObject $line
              if ($request.type -eq 'shutdown') { break }
              if ($request.type -ne 'request') { continue }
              $kind = $request.operation
              if ($kind -eq 'system.bootstrap_control') {
                $op = $request.payload.command
                [IO.File]::AppendAllText($env:YICHEN_TEST_BOOTSTRAP_TRACE, "$op`n")
                if ($op -eq 'begin_load') {
                  $data = $request.payload.data_generation
                  $phase = 'awaiting_grant'; $ack = 'loading'
                } elseif ($op -eq 'grant_effects') {
                  $phase = 'ready'; $ack = 'activating'
                } else { throw "unexpected control" }
                $payload = @{contract='managed-sidecar.bootstrap-control.v1'; accepted=$true;
                  command=$op; worker_generation=$gen; runtime_state=$ack}
              } elseif ($kind -eq 'system.health') {
                [IO.File]::AppendAllText($env:YICHEN_TEST_BOOTSTRAP_TRACE, "health`n")
                if ($env:YICHEN_TEST_BOOTSTRAP_SCENARIO -eq 'no_reply') { continue }
                if ($env:YICHEN_TEST_BOOTSTRAP_SCENARIO -eq 'delayed') {
                  Start-Sleep -Milliseconds 700
                }
                if ($env:YICHEN_TEST_BOOTSTRAP_SCENARIO -eq 'wrong_generation') {
                  $gen = 8
                }
                $isReady = $phase -eq 'ready'
                $status = if ($isReady) { 'ready' } else { 'core_ready' }
                $gate = if ($isReady) { 'open' } else { 'closed' }
                $seq = if ($isReady) { 4 } else { 2 }
                $payload = @{status=$status; protocol='beichen-sidecar-bootstrap.v2';
                  bootstrap_contract='beichen.supervised.v1'; worker_mode='normal';
                  runtime_state=$phase; data_generation=$data; stage="bootstrap.$phase";
                  progress_sequence=$seq; incident_id=$null; diagnostic_code=$null;
                  effects_gate_state=$gate; effects_gate_enforced=$true; worker_generation=$gen}
              } else { throw "unexpected request" }
              $reply = @{type='result'; protocol_version=$request.protocol_version; request_id=$request.request_id;
                sequence=1; payload=$payload} | ConvertTo-Json -Depth 4 -Compress
              [Console]::Out.WriteLine($reply)
            }
        "#;
        let mut child = hidden_command(Path::new("pwsh.exe"))
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", script])
            .env("YICHEN_TEST_BOOTSTRAP_TRACE", root.0.join("controls.log"))
            .env("YICHEN_TEST_BOOTSTRAP_SCENARIO", scenario)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let (stderr, stderr_reader) = spawn_stderr_reader(child.stderr.take().unwrap());
        manager.snapshot.operating_system_pid = Some(child.id());
        manager.snapshot.desired = DesiredProcessState::Running;
        manager.snapshot.phase = ProcessPhase::Starting;
        manager.snapshot.health = ProcessHealth::Pending;
        manager.worker_generation = 7;
        manager.supervision.readiness = ManagedSidecarReadiness::CoreReady;
        manager.running = Some(RunningSidecar {
            _job: None,
            child,
            input: SidecarInput::Direct(input),
            output: spawn_protocol_reader(output, None, None),
            deferred_output: VecDeque::new(),
            library_requests: HashSet::new(),
            retired_library_requests: HashSet::new(),
            beichen_background: BeichenBackgroundSlot::Disabled,
            beichen_ordinary_recovery: BeichenOrdinaryRecovery::default(),
            stderr,
            stderr_reader: Some(stderr_reader),
            last_health_check: Instant::now(),
            termination_requested: false,
        });
        manager
    }

    #[cfg(windows)]
    pub(super) fn supervised_probe_test_profile(process_id: &str) -> ManagedSidecarProfile {
        let policy = ManagedSidecarSupervisionPolicy::new(
            Duration::from_secs(60), HEALTH_TIMEOUT, SHUTDOWN_TIMEOUT, HEALTH_INTERVAL,
            3, Duration::from_secs(180), Duration::from_secs(30), Duration::from_secs(30),
        ).unwrap();
        ManagedSidecarProfile::new(
            process_id, "YICHEN_SIDECAR_SESSION_TOKEN", "beichen-sidecar-bootstrap.v2", "beichen",
        ).unwrap().with_supervised_bootstrap("beichen.supervised.v1", policy).unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn beichen_bootstrap_probe_observes_both_acked_phases_before_the_steady_heartbeat() {
        let root = TestRoot::new();
        let mut manager = bootstrap_health_fixture(&root, "normal", supervised_probe_test_profile(TEST_PROCESS_ID), "");
        assert_eq!(manager.take_health_poll(Instant::now()), None, "no fast poll before ACK");
        manager.begin_supervised_load("generation-01", "a".repeat(64)).unwrap();
        // The timer advances independently of the local framed fixture. Before
        // the old five-second heartbeat, each ACK now has a real health reply.
        for (phase, expected, outcome) in [
            (ManagedSidecarReadiness::Loading, ManagedSidecarReadiness::AwaitingEffectsGrant, ManagedSidecarHealth::CoreHealthy),
            (ManagedSidecarReadiness::Activating, ManagedSidecarReadiness::RuntimeReady, ManagedSidecarHealth::Healthy),
        ] {
            assert_eq!(manager.readiness(), phase);
            let due = manager.supervision.bootstrap_health_polls.as_ref().unwrap().next_at;
            manager.running.as_mut().unwrap().last_health_check = due - BOOTSTRAP_HEALTH_SPACING;
            assert_eq!(manager.take_health_poll(due - Duration::from_millis(1)), None);
            assert_eq!(manager.take_health_poll(due), Some(HealthPoll::BootstrapProgress));
            let first_budget = manager.supervision.bootstrap_health_polls.as_ref().unwrap().remaining;
            assert_eq!(manager.take_health_poll(due), None);
            assert_eq!(manager.supervision.bootstrap_health_polls.as_ref().unwrap().remaining, first_budget);
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                match manager.health_for(HealthPoll::BootstrapProgress) {
                    Ok(health) => { assert_eq!(health, outcome); break; }
                    Err(error) => assert!(transient_health_error(error.kind()) && Instant::now() < deadline),
                }
            }
            assert_eq!(manager.readiness(), expected);
            assert!(manager.supervision.pending_bootstrap_health.is_none());
            assert_eq!(manager.take_health_poll(due + BOOTSTRAP_HEALTH_SPACING), None);
            if expected == ManagedSidecarReadiness::AwaitingEffectsGrant {
                assert!(manager.begin_supervised_load("generation-01", "a".repeat(64)).is_err());
                manager.grant_supervised_effects("b".repeat(64)).unwrap();
            } else {
                assert!(manager.grant_supervised_effects("b".repeat(64)).is_err());
                assert_eq!(manager.take_health_poll(due + Duration::from_secs(4)), Some(HealthPoll::Heartbeat));
            }
        }
        assert_eq!(fs::read_to_string(root.0.join("controls.log")).unwrap(), "begin_load\nhealth\ngrant_effects\nhealth\n");
    }

    #[cfg(windows)]
    #[test]
    fn beichen_bootstrap_probe_merges_pending_health_into_original_timeout_without_missed_heartbeat() {
        let root = TestRoot::new();
        let mut manager = bootstrap_health_fixture(&root, "normal", supervised_probe_test_profile(TEST_PROCESS_ID), "delayed");
        manager.begin_supervised_load("generation-01", "a".repeat(64)).unwrap();
        let due = manager.supervision.bootstrap_health_polls.as_ref().unwrap().next_at;
        manager.running.as_mut().unwrap().last_health_check = due - BOOTSTRAP_HEALTH_SPACING;
        assert_eq!(manager.take_health_poll(due), Some(HealthPoll::BootstrapProgress));
        let error = manager.health_for(HealthPoll::BootstrapProgress).unwrap_err();
        assert!(transient_health_error(error.kind()));
        let saved_id = manager.supervision.pending_bootstrap_health.clone().unwrap();
        assert_eq!(manager.supervision.consecutive_health_failures, 0);
        assert_eq!(manager.readiness(), ManagedSidecarReadiness::Loading);
        assert_eq!(manager.take_health_poll(due + Duration::from_millis(250)), Some(HealthPoll::BootstrapProgress));
        assert_eq!(manager.supervision.pending_bootstrap_health.as_deref(), Some(saved_id.as_str()));
        let regular = due + Duration::from_secs(4);
        assert_eq!(manager.take_health_poll(regular), Some(HealthPoll::Heartbeat));
        assert_eq!(manager.health_for(HealthPoll::Heartbeat).unwrap(), ManagedSidecarHealth::CoreHealthy);
        assert!(manager.supervision.pending_bootstrap_health.is_none());
        assert_eq!(manager.supervision.consecutive_health_failures, 0);
        assert_eq!(manager.readiness(), ManagedSidecarReadiness::AwaitingEffectsGrant);
        assert_eq!(fs::read_to_string(root.0.join("controls.log")).unwrap(), "begin_load\nhealth\n");
        assert_eq!(manager.take_health_poll(regular + HEALTH_INTERVAL - Duration::from_millis(1)), None);
    }

    #[cfg(windows)]
    #[test]
    fn beichen_bootstrap_probe_full_deadline_counts_only_one_regular_failure_and_retires_the_reply() {
        let root = TestRoot::new();
        let mut manager = bootstrap_health_fixture(
            &root, "normal", supervised_probe_test_profile(TEST_PROCESS_ID), "no_reply",
        );
        manager.begin_supervised_load("generation-01", "a".repeat(64)).unwrap();
        let due = manager.supervision.bootstrap_health_polls.as_ref().unwrap().next_at;
        manager.running.as_mut().unwrap().last_health_check = due - BOOTSTRAP_HEALTH_SPACING;
        assert_eq!(manager.take_health_poll(due), Some(HealthPoll::BootstrapProgress));
        assert!(transient_health_error(manager.health_for(HealthPoll::BootstrapProgress).unwrap_err().kind()));
        let old = manager.supervision.pending_bootstrap_health.clone().unwrap();
        assert_eq!(manager.supervision.consecutive_health_failures, 0);

        // Exercise the existing regular deadline without a wall-clock 8-second wait.
        manager.config.profile.supervision_policy.as_mut().unwrap().health_timeout = Duration::from_millis(250);
        manager.running.as_mut().unwrap().last_health_check = Instant::now() - HEALTH_INTERVAL;
        assert_eq!(manager.maintain().unwrap(), ManagedSidecarMaintenanceOutcome::NoAction);
        assert_eq!(manager.supervision.consecutive_health_failures, 1);
        assert_eq!(manager.readiness(), ManagedSidecarReadiness::Loading);
        assert!(manager.supervision.pending_bootstrap_health.is_none());
        assert!(manager.supervision.bootstrap_health_polls.is_none());
        assert!(manager.running.as_ref().unwrap().retired_library_requests.contains(&old));
        assert_eq!(fs::read_to_string(root.0.join("controls.log")).unwrap(), "begin_load\nhealth\n");
    }

    #[cfg(windows)]
    #[test]
    fn beichen_bootstrap_probe_rejects_wrong_generations_and_is_off_for_repair_and_workbench() {
        let root = TestRoot::new();
        let mut manager = bootstrap_health_fixture(&root, "normal", supervised_probe_test_profile(TEST_PROCESS_ID), "wrong_generation");
        manager.begin_supervised_load("generation-01", "a".repeat(64)).unwrap();
        manager.supervision.bootstrap_health_polls.as_mut().unwrap().next_at = Instant::now();
        let deadline = Instant::now() + Duration::from_secs(3);
        while manager.running.is_some() {
            manager.maintain().unwrap();
            assert!(Instant::now() < deadline);
        }
        assert_eq!(manager.readiness(), ManagedSidecarReadiness::Failed);
        assert!(manager.last_health_snapshot().is_none());
        assert!(!manager.shared_services_ready());
        assert!(manager.grant_supervised_effects("b".repeat(64)).is_err());
        assert_eq!(fs::read_to_string(root.0.join("controls.log")).unwrap(), "begin_load\nhealth\n");

        let workbench = ManagedSidecarProfile::new(
            "llm.workbench.sidecar",
            "YICHEN_WORKBENCH_SIDECAR_SESSION_TOKEN",
            "llm-workbench-sidecar-bootstrap.v1",
            "llm.workbench",
        ).unwrap().with_staged_runtime_startup(REQUEST_TIMEOUT).unwrap();
        for (mode, profile) in [
            ("repair", supervised_probe_test_profile(TEST_PROCESS_ID)),
            ("normal", workbench),
            ("normal", supervised_probe_test_profile("fixture.sidecar")),
        ] {
            let root = TestRoot::new();
            let mut manager = bootstrap_health_fixture(&root, mode, profile, "");
            manager.mark_loading_state(ManagedSidecarReadiness::Loading);
            assert!(manager.supervision.bootstrap_health_polls.is_none());
            let start = Instant::now();
            manager.running.as_mut().unwrap().last_health_check = start;
            assert_eq!(manager.take_health_poll(start + BOOTSTRAP_HEALTH_SPACING), None);
            assert_eq!(manager.take_health_poll(start + HEALTH_INTERVAL), Some(HealthPoll::Heartbeat));
        }
    }

    #[test]
    fn supervised_health_accepts_the_activation_gate_transition_window() {
        let activating = parse_health_snapshot(
            json!({
                "status": "core_ready",
                "protocol": "beichen-sidecar-bootstrap.v2",
                "bootstrap_contract": "beichen.supervised.v1",
                "worker_mode": "normal",
                "runtime_state": "activating",
                "data_generation": "generation-01",
                "stage": "bootstrap.effects_activate",
                "progress_sequence": 3,
                "incident_id": null,
                "diagnostic_code": null,
                "effects_gate_state": "closed",
                "effects_gate_enforced": true,
                "worker_generation": 7
            }),
            "beichen-sidecar-bootstrap.v2",
            Some("beichen.supervised.v1"),
            ManagedSidecarBootstrapMode::SupervisedCoreReady,
            7,
        )
        .expect("activation may be observable before the effects gate opens");
        assert_eq!(
            readiness_from_health(
                &activating,
                ManagedSidecarBootstrapMode::SupervisedCoreReady
            )
            .expect("activation readiness"),
            ManagedSidecarReadiness::Activating
        );

        let runtime_ready_with_closed_gate = parse_health_snapshot(
            json!({
                "status": "ready",
                "protocol": "beichen-sidecar-bootstrap.v2",
                "bootstrap_contract": "beichen.supervised.v1",
                "worker_mode": "normal",
                "runtime_state": "ready",
                "data_generation": "generation-01",
                "stage": "bootstrap.ready",
                "progress_sequence": 4,
                "incident_id": null,
                "diagnostic_code": null,
                "effects_gate_state": "closed",
                "effects_gate_enforced": true,
                "worker_generation": 7
            }),
            "beichen-sidecar-bootstrap.v2",
            Some("beichen.supervised.v1"),
            ManagedSidecarBootstrapMode::SupervisedCoreReady,
            7,
        );
        assert!(runtime_ready_with_closed_gate.is_err());
    }

    #[test]
    fn supervised_shared_services_require_normal_generation_and_open_effects_gate() {
        let evidence = json!({
            "status":"core_ready", "protocol":"beichen-sidecar-bootstrap.v2",
            "bootstrap_contract":"beichen.supervised.v1", "worker_mode":"normal",
            "runtime_state":"activating", "data_generation":"generation-01",
            "stage":"bootstrap.normal.shared_services_ready", "progress_sequence":3,
            "incident_id":null, "diagnostic_code":null, "effects_gate_state":"open",
            "effects_gate_enforced":true, "worker_generation":7, "shared_services_ready":true,
        });
        let decode = |payload| parse_health_snapshot(payload, "beichen-sidecar-bootstrap.v2",
            Some("beichen.supervised.v1"), ManagedSidecarBootstrapMode::SupervisedCoreReady, 7);
        assert!(decode(evidence.clone()).unwrap().shared_services_ready);
        for (key, value) in [
            ("worker_mode", json!("repair")), ("worker_generation", json!(8)),
            ("shared_services_ready", json!(1)), ("effects_gate_state", json!("closed")),
            ("runtime_state", json!("awaiting_grant")), ("effects_gate_enforced", json!(false)),
        ] {
            let mut malformed = evidence.clone();
            malformed[key] = value;
            assert_eq!(decode(malformed).unwrap_err().kind(), ManagedSidecarErrorKind::BootstrapStateInvalid);
        }
        let mut old = evidence;
        old.as_object_mut().unwrap().remove("shared_services_ready");
        assert!(!decode(old).unwrap().shared_services_ready);
    }

    #[test]
    fn in_flight_bootstrap_controls_allow_only_their_monotonic_forward_states() {
        let begin = BootstrapControlInFlight::BeginLoad {
            data_generation: "generation-01".to_owned(),
        };
        assert!(valid_readiness_transition(
            ManagedSidecarReadiness::CoreReady,
            ManagedSidecarReadiness::AwaitingEffectsGrant,
            Some(&begin),
        ));
        let grant = BootstrapControlInFlight::GrantEffects;
        assert!(valid_readiness_transition(
            ManagedSidecarReadiness::AwaitingEffectsGrant,
            ManagedSidecarReadiness::RuntimeReady,
            Some(&grant),
        ));
        assert!(!valid_readiness_transition(
            ManagedSidecarReadiness::CoreReady,
            ManagedSidecarReadiness::RuntimeReady,
            None,
        ));
    }

    #[test]
    fn native_conversation_reload_intent_is_explicit_and_owner_scoped() {
        let receipt = "a".repeat(64);
        let owner = "1".repeat(64);
        let maintenance = bootstrap_begin_load_payload(2, "generation-2", &receipt, None, None);
        assert!(maintenance.get("native_owner_person_id").is_none());
        let ordinary = bootstrap_begin_load_payload(2, "generation-2", &receipt, Some(&owner), None);
        assert_eq!(ordinary["native_owner_person_id"], owner);
        assert!(ordinary.get("native_conversation_reset_owner_id").is_none());
        let reload = bootstrap_begin_load_payload(2, "generation-2", &receipt, Some(&owner), Some(&owner));
        assert_eq!(reload["native_conversation_reset_owner_id"], owner);
        let mut without_reset = reload;
        without_reset
            .as_object_mut()
            .expect("bootstrap payload")
            .remove("native_conversation_reset_owner_id");
        assert_eq!(
            without_reset, ordinary,
            "authenticated startup binds the owner without opting into reset"
        );
    }

    #[test]
    fn generic_requests_cannot_reach_any_system_namespace_operation() {
        let root = TestRoot::new();
        let runtime = root.0.join("runtime");
        let resources = runtime.join("_internal");
        fs::create_dir_all(&resources).expect("resources");
        let executable = runtime.join("beichen-sidecar.exe");
        fs::write(&executable, b"fixture").expect("executable fixture");
        let config =
            beichen_config(executable, resources, root.0.join("data")).expect("managed config");
        let mut manager = ManagedSidecarManager::new(config).expect("manager");
        let cancelled = AtomicBool::new(false);

        let error = manager
            .execute_request(
                "reserved-request-01".to_owned(),
                "system.private_operation".to_owned(),
                TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                    .expect("trace"),
                json!({}),
                &cancelled,
                |_| {},
            )
            .expect_err("system namespace must remain supervisor-private");

        assert_eq!(error.kind(), ManagedSidecarErrorKind::ReservedOperation);
    }

    #[test]
    fn migration_library_operations_are_exact_and_trusted_only() {
        let root = TestRoot::new();
        let runtime = root.0.join("runtime");
        let resources = runtime.join("_internal");
        fs::create_dir_all(&resources).expect("resources");
        let executable = runtime.join("beichen-sidecar.exe");
        fs::write(&executable, b"fixture").expect("executable fixture");
        let config =
            beichen_config(executable, resources, root.0.join("data")).expect("managed config");
        let mut manager = ManagedSidecarManager::new(config).expect("manager");
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace");
        for operation in [
            "beichen.xingshi.migration.library_capture",
            "beichen.xingshi.migration.library_capture.status",
            "beichen.xingshi.migration.target",
        ] {
            let budget =
                migration_library_output_budget(operation).expect("fixed private operation");
            assert_eq!(
                budget,
                if operation == "beichen.xingshi.migration.target" {
                    SIDECAR_MAX_RESULT_BYTES as u32 - 4_096
                } else {
                    65_536
                }
            );
            let error = manager
                .execute_request(
                    "private-operation-check".to_owned(),
                    operation.to_owned(),
                    trace.clone(),
                    json!({}),
                    &AtomicBool::new(false),
                    |_| {},
                )
                .expect_err("ordinary execute cannot dispatch a native private operation");
            assert_eq!(error.kind(), ManagedSidecarErrorKind::ReservedOperation);
            let error = manager
                .submit_library_request(operation, trace.clone(), json!({}))
                .err()
                .expect("the trusted entry still requires a running ready worker");
            assert_eq!(error.kind(), ManagedSidecarErrorKind::RuntimeNotReady);
        }
        for operation in [
            "beichen.xingshi.migration.target.extra",
            "beichen.xingshi.migration.library_capture.extra",
            "beichen.xingshi.migration.status",
        ] {
            assert!(migration_library_output_budget(operation).is_none());
            let error = manager
                .submit_library_request(operation, trace.clone(), json!({}))
                .err()
                .expect("the trusted entry is a fixed list, not a namespace grant");
            assert_eq!(error.kind(), ManagedSidecarErrorKind::ReservedOperation);
        }
    }

    #[cfg(windows)]
    #[test]
    fn conversation_session_timeout_retires_only_the_correlated_request() {
        let root = TestRoot::new();
        let marker = root.0.join("session-timeout-marker.json");
        let mut manager = manager_with_correlated_request_fixture(
            &root, &marker, &[], "conversation.session_close",
        );
        manager.supervision.readiness = ManagedSidecarReadiness::RuntimeReady;
        let pid = manager.snapshot.operating_system_pid.expect("fixture pid");
        let trace = TraceContext::root("1234567890abcdef1234567890abcdef", "1234567890abcdef")
            .expect("trace");
        let err = manager.execute_request(
            "generic-close".to_owned(), "conversation.session_close".to_owned(),
            trace.clone(), json!({}), &AtomicBool::new(false), |_| {},
        ).expect_err("ordinary route cannot issue a metadata mutation");
        assert_eq!(err.kind(), ManagedSidecarErrorKind::ReservedOperation);
        let execute = |manager: &mut ManagedSidecarManager, id: &str, operation: &str| {
            manager.execute_request(id.to_owned(), operation.to_owned(), trace.clone(), json!({}),
                &AtomicBool::new(false), |_| {})
        };
        assert_eq!(execute(&mut manager, "admitted-run", "conversation.submit").expect("submit")["status"], "pending");
        let request = manager.submit_conversation_session_request(
            "conversation.session_close", trace.clone(), json!({}),
        ).expect("session close is submitted separately");
        assert_eq!(manager.poll_library_request(&request).expect("poll"), None);
        manager.retire_library_request(request);

        let poll = execute(&mut manager, "poll-original-run", "conversation.poll").expect("original run remains live");
        assert_eq!(poll["status"], "pending");
        assert_eq!(manager.snapshot.operating_system_pid, Some(pid));
        let running = manager.running.as_ref().expect("same running process");
        assert!(running.library_requests.is_empty() && running.retired_library_requests.is_empty());
        manager.stop(StopReason::UserRequest).expect("fixture cleanup");
    }

    #[test]
    fn conversation_session_citations_stays_private() {
        let root = TestRoot::new();
        let runtime = root.0.join("runtime");
        let resources = runtime.join("_internal");
        fs::create_dir_all(&resources).expect("resources");
        let executable = runtime.join("beichen-sidecar.exe");
        fs::write(&executable, b"fixture").expect("executable fixture");
        let config = beichen_config(executable, resources, root.0.join("data")).expect("managed config");
        let mut manager = ManagedSidecarManager::new(config).expect("manager");
        let trace = TraceContext::root("1234567890abcdef1234567890abcdef", "1234567890abcdef")
            .expect("trace");
        let operation = "conversation.session_citations";
        let generic = manager.execute_request("generic-citations".to_owned(), operation.to_owned(),
            trace.clone(), json!({}), &AtomicBool::new(false), |_| {})
            .expect_err("ordinary execute cannot access private conversation evidence");
        assert_eq!(generic.kind(), ManagedSidecarErrorKind::ReservedOperation);
        let native = manager.submit_conversation_session_request(operation, trace.clone(), json!({}))
            .err().expect("the private route requires a ready worker");
        assert_eq!(native.kind(), ManagedSidecarErrorKind::RuntimeNotReady);
        for operation in ["conversation.session_citations.extra", "beichen.browser.public_read"] {
            let failure = manager.submit_conversation_session_request(operation, trace.clone(), json!({}))
                .err().expect("exact private session operation only");
            assert_eq!(failure.kind(), ManagedSidecarErrorKind::ReservedOperation);
        }
    }

    #[cfg(windows)]
    #[test]
    fn conversation_schedule_poll_keeps_exact_callback_and_cancel_isolated() {
        use std::sync::atomic::AtomicUsize;
        let root = TestRoot::new();
        let mut manager = manager_with_correlated_request_fixture(
            &root, &root.0.join("callback.json"), &[], CONVERSATION_NATIVE_INVOKE,
        );
        manager.supervision.readiness = ManagedSidecarReadiness::RuntimeReady;
        let trace = TraceContext::root("1234567890abcdef1234567890abcdef", "1234567890abcdef").unwrap();
        let query = |manager: &mut ManagedSidecarManager| manager.submit_conversation_schedule_poll(
            trace.clone(), "person", "principal", "workspace", "session",
        );
        assert_eq!(query(&mut manager).err().unwrap().kind(), ManagedSidecarErrorKind::ReservedOperation);
        manager.config.profile.process_id = ManagedProcessId::new("llm.workbench.sidecar").unwrap();
        let pid = manager.snapshot.operating_system_pid.expect("same real worker");
        for operation in [CONVERSATION_SCHEDULE_POLL, CONVERSATION_SCHEDULE_AUTHORIZE, CONVERSATION_SCHEDULE_EFFECT_CURRENT] {
            for (outer, payload) in [(operation, json!({})), (CONVERSATION_NATIVE_INVOKE, json!({"operation": operation}))] {
                let error = manager.execute_request("forged".to_owned(), outer.to_owned(), trace.clone(),
                    payload, &AtomicBool::new(false), |_| {}).expect_err("generic path refused");
                assert_eq!(error.kind(), ManagedSidecarErrorKind::ReservedOperation);
            }
        }
        let pending = query(&mut manager).expect("private request was written");
        let parent = manager.library_request_parent(&pending).expect("live private correlation").to_owned();
        assert_eq!(query(&mut manager).err().unwrap().kind(), ManagedSidecarErrorKind::RequestFailed);
        let callbacks = Arc::new(AtomicUsize::new(0));
        manager.register_background_host_request_handler(parent.clone(), {
            let parent = parent.clone();
            let callbacks = Arc::clone(&callbacks);
            move |request| {
                assert_eq!(request.parent_request_id, parent);
                assert_eq!(request.operation, CONVERSATION_SCHEDULE_AUTHORIZE);
                assert_eq!(request.payload, json!({}));
                callbacks.fetch_add(1, Ordering::Relaxed);
                Ok(json!({"current": true}))
            }
        }).unwrap();
        assert_eq!(manager.poll_library_request(&pending).unwrap(), None);
        manager.cancel_conversation_schedule_poll(&pending).expect("write exact handler cancel");
        assert_eq!(query(&mut manager).err().unwrap().kind(), ManagedSidecarErrorKind::RequestFailed);
        let read = manager.execute_request("unrelated-turn".into(), "conversation.poll".into(),
            trace, json!({}), &AtomicBool::new(false), |_| {}).expect("unrelated request still works");
        assert_eq!(read, json!({"status": "pending"}));
        assert_eq!(manager.poll_library_request(&pending).unwrap(), Some(json!({"status": "pending"})));
        assert!(manager.library_request_parent(&pending).is_err());
        assert_eq!(callbacks.load(Ordering::Relaxed), 1);
        let running = manager.running.as_ref().unwrap();
        assert!(!running.library_requests.contains(&parent));
        assert!(running.deferred_output.iter().all(|frame| {
            !matches!(frame, Ok(SidecarOutboundFrame::CancelAccepted(ack)) if ack.request_id == parent)
        }));
        assert_eq!(manager.snapshot.operating_system_pid, Some(pid));
        manager.stop(StopReason::UserRequest).expect("fixture cleanup");
    }

    #[test]
    fn beichen_control_is_reserved_on_generic_transport() {
        for operation in [BEICHEN_CONVERSATION_CONTROL, BEICHEN_CONVERSATION_CONTROL_CURRENT] {
            assert!(conversation_schedule_reserved_operation(operation, &json!({})));
            assert!(conversation_schedule_reserved_operation(CONVERSATION_NATIVE_INVOKE,
                &json!({"operation": operation})));
        }
        assert!(!conversation_schedule_reserved_operation(CONVERSATION_NATIVE_INVOKE,
            &json!({"operation":"conversation.framework.schedule.list"})));
        SidecarOutboundFrame::HostRequest(yichen_contracts::SidecarHostRequest {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            parent_request_id: "beichen-control-fixture".into(),
            gateway_request_id: "control-gateway-fixture".into(),
            operation: BEICHEN_CONVERSATION_CONTROL_CURRENT.into(),
            payload: json!({}),
        }).validate().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn beichen_control_late_reply_never_retires_the_workbench() {
        let root = TestRoot::new();
        let mut manager = manager_with_correlated_request_fixture(
            &root, &root.0.join("callback.json"), &[], BEICHEN_CONVERSATION_CONTROL,
        );
        manager.supervision.readiness = ManagedSidecarReadiness::RuntimeReady;
        manager.config.profile.process_id = ManagedProcessId::new("llm.workbench.sidecar").unwrap();
        let pid = manager.snapshot.operating_system_pid.unwrap();
        let trace = TraceContext::root("1234567890abcdef1234567890abcdef", "1234567890abcdef").unwrap();
        let pending = manager.submit_beichen_conversation_control(trace.clone(), json!({})).unwrap();
        assert!(manager.submit_beichen_conversation_control(trace.clone(), json!({})).is_err());
        manager.cancel_beichen_conversation_control(&pending).unwrap();
        let read = manager.execute_request("unrelated-turn".into(), "conversation.poll".into(),
            trace, json!({}), &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(read, json!({"status":"pending"}));
        assert_eq!(manager.poll_library_request(&pending).unwrap(), Some(json!({"status":"pending"})));
        assert!(manager.library_request_parent(&pending).is_err());
        assert_eq!(manager.snapshot.operating_system_pid, Some(pid));
        manager.stop(StopReason::UserRequest).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn beichen_control_headless_is_an_exact_correlated_owner_request() {
        let root = TestRoot::new();
        let operation = "llm.observation.task.transcript";
        let payload = json!({"schema_version":"2.0", "operation":operation,
            "execution_ref":format!("task:{}", "a".repeat(64)), "limit":1});
        let mut manager = manager_with_correlated_request_fixture(&root, &root.0.join("callback.json"), &[], operation);
        let pid = manager.snapshot.operating_system_pid.unwrap();
        let trace = TraceContext::root("1234567890abcdef1234567890abcdef", "1234567890abcdef").unwrap();
        assert!(manager.submit_beichen_workbench_task_control(operation, trace.clone(), payload.clone()).is_err());
        manager.supervision.readiness = ManagedSidecarReadiness::RuntimeReady;
        manager.config.profile.process_id = ManagedProcessId::new("llm.workbench.sidecar").unwrap();
        for invalid in ["llm.task.submit", "beichen.llm_workbench.task.submit", "llm.task.terminal-report.ack", "llm.control.task.fuse"] {
            assert!(manager.submit_beichen_workbench_task_control(invalid, trace.clone(), json!({"operation":invalid})).is_err());
        }
        assert!(manager.submit_beichen_workbench_task_control(operation, trace.clone(), json!({"operation":"llm.control.task.cancel"})).is_err());
        let pending = manager.submit_beichen_workbench_task_control(operation, trace.clone(), payload).unwrap();
        assert!(manager.submit_beichen_conversation_control(trace.clone(), json!({})).is_err());
        manager.cancel_beichen_conversation_control(&pending).unwrap();
        assert_eq!(manager.execute_request("unrelated-turn".into(), "conversation.poll".into(), trace,
            json!({}), &AtomicBool::new(false), |_| {}).unwrap(), json!({"status":"pending"}));
        assert_eq!(manager.poll_library_request(&pending).unwrap(), Some(json!({"status":"pending"})));

        let trace = TraceContext::root("1234567890abcdef1234567890abcdef", "1234567890abcdef").unwrap();
        let scoped = "beichen.llm_workbench.task.cancel";
        let args = json!({"caller_scope":{"person_id":"person","workspace_id":"workspace","instance_id":"beichen-primary"},
            "task":{"schema_version":"2.0","operation":"llm.task.cancel","execution_ref":format!("task:{}", "a".repeat(64)),
                "caller_idempotency_key":"beichen-cancel-original", "reason":"Exact request"}});
        for invalid in [
            json!({"operation":scoped}),
            json!({"caller_scope":args["caller_scope"], "task":{"operation":"llm.task.submit"}}),
            json!({"caller_scope":args["caller_scope"], "task":args["task"], "tool_loan":{}}),
        ] {
            assert!(manager.submit_beichen_workbench_task_control(scoped, trace.clone(), invalid).is_err());
        }
        let pending = manager.submit_beichen_workbench_task_control(scoped, trace.clone(), args).unwrap();
        assert!(manager.submit_beichen_conversation_control(trace.clone(), json!({})).is_err());
        assert_eq!(manager.execute_request("unrelated-next-turn".into(), "conversation.poll".into(), trace,
            json!({}), &AtomicBool::new(false), |_| {}).unwrap(), json!({"status":"pending"}));
        assert_eq!(manager.poll_library_request(&pending).unwrap(), Some(json!({"status":"pending"})));
        assert_eq!(manager.snapshot.operating_system_pid, Some(pid));
        manager.stop(StopReason::UserRequest).unwrap();
    }

    #[test]
    fn profiles_and_startup_options_reject_ambiguous_process_configuration() {
        assert!(
            ManagedSidecarProfile::new(
                "llm.workbench.sidecar",
                "not-an-environment-name",
                "yichen-llm-workbench-bootstrap.v1",
                "llm.workbench",
            )
            .is_err()
        );

        let root = TestRoot::new();
        let runtime = root.0.join("runtime");
        let resources = runtime.join("_internal");
        fs::create_dir_all(&resources).expect("resources");
        let executable = runtime.join("beichen-sidecar.exe");
        fs::write(&executable, b"fixture").expect("executable fixture");
        let config =
            beichen_config(executable, resources, root.0.join("data")).expect("managed config");

        assert!(
            config
                .clone()
                .with_startup_option("--data-root", "override")
                .is_err()
        );
        assert!(
            config
                .with_startup_option("--ocr-runtime-root", "ocr-runtime")
                .is_ok()
        );
    }

    #[test]
    fn initial_snapshot_is_stopped_and_uses_stable_process_id() {
        let root = TestRoot::new();
        let runtime = root.0.join("runtime");
        let resources = runtime.join("_internal");
        fs::create_dir_all(&resources).expect("resources");
        let executable = runtime.join("beichen-sidecar.exe");
        fs::write(&executable, b"fixture").expect("executable fixture");
        let config = beichen_config(executable, resources, root.0.join("data")).expect("config");
        let manager = ManagedSidecarManager::new(config).expect("manager");

        assert_eq!(manager.snapshot().process_id.as_str(), TEST_PROCESS_ID);
        assert_eq!(manager.snapshot().phase, ProcessPhase::Stopped);
        assert!(
            manager.snapshot().validate().is_ok(),
            "invalid snapshot: {:?}",
            manager.snapshot()
        );
    }

    #[cfg(windows)]
    #[test]
    fn stop_deadline_includes_a_shutdown_write_behind_a_blocked_writer() {
        let root = TestRoot::new();
        let marker = root.0.join("blocked-writer-survivor.txt");
        let mut manager = manager_with_stubborn_process(&root, &marker);
        manager.runtime_lifetime.advance(1);
        let witness = manager.worker_generation_witness();
        let mut running = manager.running.take().unwrap();
        let SidecarInput::Direct(stdin) = running.input else {
            panic!("expected the fixture's real stdin");
        };
        let job = KillOnCloseJob::assign(&running.child).unwrap();
        let input = PriorityInput::start(stdin, job).map_err(|(error, _)| error).unwrap();
        let blocked = SidecarInboundFrame::Request(SidecarRequest {
            protocol_version: SIDECAR_PROTOCOL_VERSION,
            request_id: "blocked-write".into(),
            operation: "fixture.blocked".into(),
            trace: TraceContext::root("1".repeat(32), "2".repeat(16)).unwrap(),
            payload: json!({"body": "x".repeat(1024 * 1024)}),
            max_output_bytes: 4096,
        });
        assert_eq!(
            input.write_normal_before(&blocked, Instant::now() + Duration::from_millis(100))
                .unwrap_err().kind(),
            ManagedSidecarErrorKind::ProtocolTimedOut,
        );
        running.input = SidecarInput::Priority(input);
        manager.running = Some(running);

        let started = Instant::now();
        let result = manager.stop_with_timeout(StopReason::UserRequest, Duration::from_millis(200));
        assert!(started.elapsed() < Duration::from_millis(500), "write waited for child exit");
        assert_eq!(result.unwrap(), ManagedSidecarStopOutcome::Forced);
        assert!(witness.ended_proof().is_some());
        assert!(!marker.exists(), "the non-reading child survived the stop");
    }

    #[cfg(windows)]
    #[test]
    fn stop_reaps_an_already_exited_child_without_writing_or_waiting_for_capture() {
        let root = TestRoot::new();
        let marker = root.0.join("already-exited-survivor.txt");
        let mut manager = manager_with_stubborn_process(&root, &marker);
        manager.runtime_lifetime.advance(1);
        let witness = manager.worker_generation_witness();
        let running = manager.running.as_mut().unwrap();
        running.child.kill().unwrap();
        running.child.wait().unwrap();
        let real_reader = running.stderr_reader.take().unwrap();
        let (release, hold) = mpsc::channel::<()>();
        running.stderr_reader = Some(thread::spawn(move || {
            let _ = hold.recv_timeout(Duration::from_secs(2));
            real_reader.join().unwrap();
        }));

        let started = Instant::now();
        let result = manager.stop_with_timeout(StopReason::UserRequest, Duration::from_millis(100));
        let _ = release.send(());
        assert!(started.elapsed() < Duration::from_millis(350), "stop waited on an unfinished pipe reader");
        assert!(matches!(result, Err(ref error) if error.kind() == ManagedSidecarErrorKind::ShutdownFailed));
        assert!(witness.ended_proof().is_some());
        assert_eq!(manager.stop(StopReason::UserRequest).unwrap(), ManagedSidecarStopOutcome::AlreadyStopped);
    }

    #[cfg(windows)]
    #[test]
    fn stop_with_a_partial_stdout_frame_only_reaps_its_own_child() {
        let root = TestRoot::new();
        let marker = root.0.join("partial-frame-ready.txt");
        let other_marker = root.0.join("independent-worker.txt");
        let escaped = marker.to_string_lossy().replace('\'', "''");
        let script = format!(
            "[Console]::Out.Write('{{'); [Console]::Out.Flush(); [IO.File]::WriteAllText('{escaped}','ready'); Start-Sleep -Seconds 3"
        );
        let mut manager = manager_with_stop_script(&root, &script);
        let ready_deadline = Instant::now() + Duration::from_secs(2);
        while !marker.exists() && Instant::now() < ready_deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(marker.exists(), "fixture did not send its partial frame");
        let mut other = manager_with_stubborn_process(&root, &other_marker);

        let started = Instant::now();
        assert_eq!(
            manager.stop_with_timeout(StopReason::UserRequest, Duration::from_millis(200)).unwrap(),
            ManagedSidecarStopOutcome::Forced,
        );
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(manager.running.is_none());
        assert!(other.running.as_mut().unwrap().child.try_wait().unwrap().is_none());
        let _ = other.stop(StopReason::ApplicationShutdown);
    }

    #[cfg(windows)]
    #[test]
    fn stop_timeout_forces_and_reaps_the_owned_process() {
        let root = TestRoot::new();
        let marker = root.0.join("stop-timeout-survivor.txt");
        let mut manager = manager_with_stubborn_process(&root, &marker);

        assert_eq!(
            manager
                .stop_with_timeout(StopReason::UserRequest, Duration::from_millis(30))
                .expect("forced stop still satisfies the stop request"),
            ManagedSidecarStopOutcome::Forced
        );
        assert!(manager.running.is_none());
        assert_eq!(manager.snapshot.phase, ProcessPhase::Stopped);
        assert_eq!(
            manager
                .snapshot
                .last_exit
                .as_ref()
                .map(|observation| observation.cause),
            Some(ExitCause::Terminated)
        );
        thread::sleep(Duration::from_millis(900));
        assert!(!marker.exists(), "the timed-out child survived forced stop");
    }

    #[cfg(windows)]
    #[test]
    fn exhausted_stop_budget_retains_the_child_until_a_later_confirmed_reap() {
        let root = TestRoot::new();
        let marker = root.0.join("bounded-stop-survivor.txt");
        let mut manager = manager_with_stubborn_process(&root, &marker);
        let pid = manager.snapshot.operating_system_pid;
        let worker_generation = manager.worker_generation;
        manager.runtime_lifetime.advance(1);
        let witness = manager.worker_generation_witness();

        let error = manager
            .stop_with_timeout(StopReason::UserRequest, Duration::ZERO)
            .expect_err("a zero stop budget cannot claim a confirmed reap");

        assert_eq!(error.kind(), ManagedSidecarErrorKind::ShutdownTimedOut);
        assert!(
            manager.running.is_some(),
            "the live Child handle was dropped"
        );
        assert_eq!(manager.snapshot.operating_system_pid, pid);
        assert_eq!(manager.snapshot.desired, DesiredProcessState::Stopped);
        assert_eq!(manager.snapshot.phase, ProcessPhase::Stopping);
        assert_eq!(manager.worker_generation, worker_generation);
        assert!(manager.snapshot.validate().is_ok());
        assert!(witness.interruption_proof().is_none());
        assert!(witness.ended_proof().is_none());

        for _ in 0..100 {
            manager.maintain().expect("bounded reap maintenance");
            if manager.running.is_none() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            manager.running.is_none(),
            "the killed child was never reaped"
        );
        assert_eq!(manager.snapshot.phase, ProcessPhase::Stopped);
        assert_eq!(manager.snapshot.desired, DesiredProcessState::Stopped);
        assert_eq!(manager.worker_generation, worker_generation);
        assert_eq!(
            manager.maintain().expect("stopped maintenance is inert"),
            ManagedSidecarMaintenanceOutcome::NoAction
        );
        thread::sleep(Duration::from_millis(900));
        assert!(
            !marker.exists(),
            "the retained child survived its later reap"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_pending_termination_blocks_start_and_automatic_restart() {
        let root = TestRoot::new();
        let marker = root.0.join("pending-termination-survivor.txt");
        let mut manager = manager_with_stubborn_process(&root, &marker);
        let pid = manager.snapshot.operating_system_pid;
        let worker_generation = manager.worker_generation;
        manager
            .running
            .as_mut()
            .expect("running fixture")
            .termination_requested = true;

        assert_eq!(
            manager
                .start()
                .expect_err("start must wait for the old child")
                .kind(),
            ManagedSidecarErrorKind::ShutdownTimedOut
        );
        assert_eq!(
            manager.maintain().expect("pending termination maintenance"),
            ManagedSidecarMaintenanceOutcome::NoAction
        );
        assert_eq!(
            manager
                .drain_background_host_requests()
                .expect("terminated workers do not dispatch durable callbacks"),
            ManagedSidecarBackgroundHostRequestDrain::default()
        );
        assert_eq!(manager.snapshot.operating_system_pid, pid);
        assert_eq!(manager.worker_generation, worker_generation);
        assert!(manager.running.is_some());

        manager
            .running
            .as_mut()
            .expect("running fixture")
            .termination_requested = false;
        assert_eq!(
            manager
                .stop_with_timeout(StopReason::UserRequest, Duration::from_millis(30))
                .expect("fixture cleanup"),
            ManagedSidecarStopOutcome::Forced
        );
        thread::sleep(Duration::from_millis(900));
        assert!(!marker.exists(), "fixture cleanup must reap the process");
    }

    #[cfg(windows)]
    #[test]
    fn task_observation_timeout_preserves_worker_and_discards_late_reply() {
        let root = TestRoot::new();
        let marker = root.0.join("observation-survivor.txt");
        let mut manager = manager_with_stubborn_process(&root, &marker);
        let pid = manager.snapshot.operating_system_pid;
        let trace = || {
            TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("trace")
        };
        let started = Instant::now();
        let error = manager
            .observe_task_list("observe-old".to_owned(), trace(), Duration::from_millis(30))
            .expect_err("soft timeout");
        assert_eq!(error.kind(), ManagedSidecarErrorKind::ProtocolTimedOut);
        assert!(started.elapsed() < Duration::from_millis(200));
        assert_eq!(manager.snapshot.operating_system_pid, pid);
        assert_eq!(manager.snapshot.phase, ProcessPhase::Running);
        assert!(manager.failure_history.is_empty());
        assert!(
            !manager
                .running
                .as_ref()
                .expect("worker retained")
                .termination_requested
        );

        let old_pending = manager.pending_task_observation.clone();
        manager
            .observe_task_list(
                "not-dispatched".to_owned(),
                trace(),
                Duration::from_millis(30),
            )
            .expect_err("pending observation remains bounded");
        assert_eq!(manager.pending_task_observation, old_pending);

        manager
            .running
            .as_mut()
            .expect("worker retained")
            .deferred_output
            .extend([
                Ok(result_frame("business-request", 1)),
                Ok(SidecarOutboundFrame::Event(SidecarStreamEvent {
                    protocol_version: SIDECAR_PROTOCOL_VERSION,
                    request_id: "observe-old".to_owned(),
                    sequence: 1,
                    event: SidecarStreamEventKind::Status,
                    payload: json!({"status": "working"}),
                })),
                Ok(result_frame("observe-old", 1)),
                Ok(result_frame("observe-new", 1)),
            ]);
        assert_eq!(
            manager
                .observe_task_list("observe-new".to_owned(), trace(), Duration::from_millis(30))
                .expect("fresh observation"),
            json!({"request_id": "observe-new"})
        );
        assert!(manager.pending_task_observation.is_none());
        let running = manager.running.as_ref().expect("worker retained");
        assert_eq!(running.deferred_output.len(), 1);
        assert!(
            matches!(running.deferred_output.front(), Some(Ok(SidecarOutboundFrame::Result(result))) if result.request_id == "business-request")
        );
        assert_eq!(manager.snapshot.operating_system_pid, pid);
        manager
            .stop_with_timeout(StopReason::UserRequest, Duration::from_millis(30))
            .expect("fixture cleanup");
    }

    #[test]
    fn task_observation_never_starts_a_stopped_worker() {
        let root = TestRoot::new();
        let mut manager = startup_retry_test_manager(&root, false);
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace");
        assert_eq!(
            manager
                .observe_task_list("observation".to_owned(), trace, Duration::from_millis(30))
                .expect_err("not running")
                .kind(),
            ManagedSidecarErrorKind::RuntimeNotReady
        );
        assert!(manager.running.is_none());
        assert!(manager.pending_startup_child.is_none());
        assert_eq!(manager.snapshot.phase, ProcessPhase::Stopped);
    }

    #[test]
    fn beichen_frontend_observation_accepts_only_the_exact_empty_beichen_read() {
        let root = TestRoot::new();
        let mut manager = startup_retry_test_manager(&root, false);
        let observe = |manager: &mut ManagedSidecarManager, operation: &str, payload| {
            manager
                .observe_readonly_request(
                    "frontend-observation".to_owned(),
                    operation.to_owned(),
                    TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                        .expect("trace"),
                    payload,
                    Duration::from_millis(30),
                    || false,
                )
                .expect_err("stopped fixture does not exchange frames")
                .kind()
        };
        assert_eq!(
            observe(&mut manager, BEICHEN_FRONTEND_EMBED_OPERATION, json!({})),
            ManagedSidecarErrorKind::RuntimeNotReady
        );
        for payload in [json!({"force": true}), json!([]), json!(null)] {
            assert_eq!(
                observe(&mut manager, BEICHEN_FRONTEND_EMBED_OPERATION, payload),
                ManagedSidecarErrorKind::ReservedOperation
            );
        }
        assert_eq!(
            observe(&mut manager, "frontend.embed_info.write", json!({})),
            ManagedSidecarErrorKind::ReservedOperation
        );
        manager.config.profile.process_id = ManagedProcessId::new("fixture.other").unwrap();
        assert_eq!(
            observe(&mut manager, BEICHEN_FRONTEND_EMBED_OPERATION, json!({})),
            ManagedSidecarErrorKind::ReservedOperation
        );
        assert!(manager.pending_frontend_observation.is_none());
        assert!(manager.pending_task_observation.is_none());
        assert!(manager.running.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn beichen_frontend_observation_preserves_unrelated_late_history_reply() {
        const HISTORY: &str = "conversation.history_messages";
        let root = TestRoot::new();
        let mut manager = manager_with_stubborn_process(&root, &root.0.join("survivor.txt"));
        let pid = manager.snapshot.operating_system_pid;
        let observe = |manager: &mut ManagedSidecarManager, id: &str, operation: &str| {
            manager.observe_readonly_request(
                id.to_owned(),
                operation.to_owned(),
                TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                    .expect("trace"),
                json!({}),
                Duration::from_millis(30),
                || false,
            )
        };
        assert_eq!(
            observe(&mut manager, "history-old", HISTORY).unwrap_err().kind(),
            ManagedSidecarErrorKind::ProtocolTimedOut
        );
        assert_eq!(
            observe(&mut manager, "history-old", BEICHEN_FRONTEND_EMBED_OPERATION)
                .unwrap_err()
                .kind(),
            ManagedSidecarErrorKind::RequestFailed
        );
        assert_eq!(
            observe(&mut manager, "frontend-old", BEICHEN_FRONTEND_EMBED_OPERATION)
                .unwrap_err()
                .kind(),
            ManagedSidecarErrorKind::ProtocolTimedOut
        );
        assert_eq!(
            observe(&mut manager, "frontend-old", HISTORY).unwrap_err().kind(),
            ManagedSidecarErrorKind::RequestFailed
        );
        manager.running.as_mut().unwrap().deferred_output.extend([
            Ok(result_frame("history-old", 1)),
            Ok(result_frame("frontend-old", 1)),
            Ok(result_frame("frontend-new", 1)),
        ]);
        assert_eq!(
            observe(&mut manager, "frontend-new", BEICHEN_FRONTEND_EMBED_OPERATION).unwrap(),
            json!({"request_id": "frontend-new"})
        );
        assert!(manager.pending_frontend_observation.is_none());
        assert_eq!(
            manager.pending_task_observation.as_ref().map(|(_, id)| id.as_str()),
            Some("history-old")
        );
        let running = manager.running.as_ref().expect("worker retained");
        assert_eq!(running.deferred_output.len(), 1);
        assert!(matches!(running.deferred_output.front(), Some(Ok(SidecarOutboundFrame::Result(result))) if result.request_id == "history-old"));
        assert_eq!(manager.snapshot.operating_system_pid, pid);
        assert!(!running.termination_requested);
        manager
            .stop_with_timeout(StopReason::UserRequest, Duration::from_millis(30))
            .expect("fixture cleanup");
    }

    #[test]
    fn readonly_observation_rejects_mutations_without_starting_a_worker() {
        let root = TestRoot::new();
        let mut manager = startup_retry_test_manager(&root, false);
        let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
            .expect("trace");
        for (operation, payload, expected) in [
            (
                "llm.control.apply",
                json!({}),
                ManagedSidecarErrorKind::ReservedOperation,
            ),
            (
                "system.shutdown",
                json!({}),
                ManagedSidecarErrorKind::ReservedOperation,
            ),
            (
                "system.health.extra",
                json!({}),
                ManagedSidecarErrorKind::ReservedOperation,
            ),
            (
                "system.health",
                json!({"refresh": true}),
                ManagedSidecarErrorKind::ReservedOperation,
            ),
            (
                "system.health",
                json!(null),
                ManagedSidecarErrorKind::ReservedOperation,
            ),
            (
                "system.health",
                json!([]),
                ManagedSidecarErrorKind::ReservedOperation,
            ),
            (
                "system.health",
                json!(false),
                ManagedSidecarErrorKind::ReservedOperation,
            ),
            (
                "system.health",
                json!({}),
                ManagedSidecarErrorKind::RuntimeNotReady,
            ),
        ] {
            assert_eq!(
                manager
                    .observe_readonly_request(
                        "observation".to_owned(),
                        operation.to_owned(),
                        trace.clone(),
                        payload,
                        Duration::from_millis(30),
                        || false,
                    )
                    .expect_err("only an empty health read reaches the readiness gate")
                    .kind(),
                expected,
                "{operation}",
            );
        }
        assert!(manager.running.is_none());
        assert!(manager.pending_startup_child.is_none());
        assert!(manager.pending_task_observation.is_none());
        assert_eq!(manager.snapshot.phase, ProcessPhase::Stopped);
    }

    #[test]
    fn local_standard_task_observer_accepts_only_three_passive_operations_and_never_starts_a_worker()
     {
        let root = TestRoot::new();
        let mut manager = startup_retry_test_manager(&root, false);
        for (operation, expected) in [
            (
                "local.standard_task.list",
                ManagedSidecarErrorKind::RuntimeNotReady,
            ),
            (
                "local.standard_task.get",
                ManagedSidecarErrorKind::RuntimeNotReady,
            ),
            (
                "local.standard_task.report",
                ManagedSidecarErrorKind::RuntimeNotReady,
            ),
            (
                "local.standard_task.control",
                ManagedSidecarErrorKind::ReservedOperation,
            ),
            (
                "llm.task.submit",
                ManagedSidecarErrorKind::ReservedOperation,
            ),
            (
                "llm.task.terminal-report.ack",
                ManagedSidecarErrorKind::ReservedOperation,
            ),
        ] {
            let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("trace");
            assert_eq!(
                manager
                    .observe_readonly_request(
                        "local-observer".to_owned(),
                        operation.to_owned(),
                        trace,
                        json!({}),
                        Duration::from_millis(30),
                        || false
                    )
                    .expect_err("no execution via observer")
                    .kind(),
                expected
            );
        }
        assert!(manager.running.is_none());
        assert!(manager.pending_startup_child.is_none());
        assert!(manager.pending_task_observation.is_none());
        assert_eq!(manager.snapshot.phase, ProcessPhase::Stopped);
    }

    #[test]
    fn remote_component_task_observer_accepts_only_four_passive_operations_and_never_starts_a_worker()
     {
        let root = TestRoot::new();
        let mut manager = startup_retry_test_manager(&root, false);
        for (operation, expected) in [
            (
                "remote-component.llm_workbench.task.get",
                ManagedSidecarErrorKind::RuntimeNotReady,
            ),
            (
                "remote-component.llm_workbench.task.list",
                ManagedSidecarErrorKind::RuntimeNotReady,
            ),
            (
                "remote-component.llm_workbench.task.admission-status",
                ManagedSidecarErrorKind::RuntimeNotReady,
            ),
            (
                "remote-component.llm_workbench.terminal-report.pull",
                ManagedSidecarErrorKind::RuntimeNotReady,
            ),
            (
                "remote-component.llm_workbench.task.submit",
                ManagedSidecarErrorKind::ReservedOperation,
            ),
            (
                "remote-component.llm_workbench.task.cancel",
                ManagedSidecarErrorKind::ReservedOperation,
            ),
            (
                "remote-component.llm_workbench.terminal-report.ack",
                ManagedSidecarErrorKind::ReservedOperation,
            ),
        ] {
            let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("trace");
            assert_eq!(
                manager
                    .observe_readonly_request(
                        "remote-observer".to_owned(),
                        operation.to_owned(),
                        trace,
                        json!({}),
                        Duration::from_millis(30),
                        || false
                    )
                    .expect_err("no execution via observer")
                    .kind(),
                expected,
            );
        }
        assert!(manager.running.is_none());
        assert!(manager.pending_startup_child.is_none());
        assert!(manager.pending_task_observation.is_none());
        assert_eq!(manager.snapshot.phase, ProcessPhase::Stopped);
    }

    #[test]
    fn history_observation_is_allowed_but_never_starts_a_worker() {
        let root = TestRoot::new();
        let mut manager = startup_retry_test_manager(&root, false);
        for operation in [
            "conversation.history_list",
            "conversation.history_messages",
            "framework.profile.read",
            "framework.history.messages",
            "framework.content_history",
            "framework.content_media_snapshot",
            "framework.runs.observe",
        ] {
            let trace = TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("trace");
            assert_eq!(
                manager
                    .observe_readonly_request(
                        "history".to_owned(),
                        operation.to_owned(),
                        trace,
                        json!({}),
                        Duration::from_millis(30),
                        || false,
                    )
                    .expect_err("stopped")
                    .kind(),
                ManagedSidecarErrorKind::RuntimeNotReady
            );
        }
        assert!(manager.running.is_none());
        assert!(manager.pending_task_observation.is_none());
    }

    #[cfg(windows)]
    #[test]
    fn readonly_observation_yields_to_business_and_shares_the_late_reply_slot() {
        let root = TestRoot::new();
        let marker = root.0.join("priority-observation-survivor.txt");
        let mut manager = manager_with_stubborn_process(&root, &marker);
        let pid = manager.snapshot.operating_system_pid;
        let initial_snapshot = manager.snapshot.clone();
        let initial_supervision = manager.supervision_snapshot();
        let initial_health = manager.last_health_snapshot.clone();
        let trace = || {
            TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                .expect("trace")
        };
        let business_started = Arc::new(AtomicBool::new(false));
        let business = Arc::clone(&business_started);
        let waiter = thread::spawn(move || {
            thread::sleep(Duration::from_millis(20));
            business.store(true, Ordering::Release);
        });
        let started = Instant::now();
        assert_eq!(
            manager
                .observe_readonly_request(
                    "roles-old".to_owned(),
                    "system.health".to_owned(),
                    trace(),
                    json!({}),
                    Duration::from_secs(5),
                    || business_started.load(Ordering::Acquire),
                )
                .expect_err("observer yields, not a sidecar cancellation")
                .kind(),
            ManagedSidecarErrorKind::RequestCancelled,
        );
        waiter.join().expect("business arrival");
        assert!(started.elapsed() < Duration::from_millis(200));
        assert_eq!(manager.snapshot.operating_system_pid, pid);
        assert_eq!(manager.snapshot.phase, ProcessPhase::Running);
        assert!(manager.failure_history.is_empty());
        assert!(
            !manager
                .running
                .as_ref()
                .expect("worker retained")
                .termination_requested
        );
        let pending = manager.pending_task_observation.clone();
        assert_eq!(
            pending.as_ref().map(|(_, id)| id.as_str()),
            Some("roles-old")
        );
        let health_payload = json!({
            "protocol": "yichen.llm-workbench-sidecar.v2", "status": "ready",
            "chat": {"status": "unconfigured", "diagnostic_code": "llm.workbench.chat_unconfigured"},
            "ocr": {"status": "healthy", "active_tasks": 0},
        });
        manager
            .observe_readonly_request(
                "control-not-dispatched".to_owned(),
                "local.standard_task.get".to_owned(),
                trace(),
                json!({}),
                Duration::from_millis(30),
                || false,
            )
            .expect_err("different observers share the same outstanding slot");
        assert_eq!(manager.pending_task_observation, pending);
        manager
            .running
            .as_mut()
            .expect("worker retained")
            .deferred_output
            .extend([
                Ok(result_frame("business-request", 1)),
                Ok(result_frame("roles-old", 1)),
                Ok(SidecarOutboundFrame::Result(SidecarResult {
                    protocol_version: SIDECAR_PROTOCOL_VERSION,
                    request_id: "control-current".to_owned(),
                    sequence: 1,
                    payload: health_payload.clone(),
                })),
            ]);
        assert_eq!(
            manager
                .observe_readonly_request(
                    "control-current".to_owned(),
                    "system.health".to_owned(),
                    trace(),
                    json!({}),
                    Duration::from_millis(30),
                    || false,
                )
                .expect("fresh health payload is not a supervision update"),
            health_payload,
        );
        assert_eq!(manager.snapshot, initial_snapshot);
        assert_eq!(manager.supervision_snapshot(), initial_supervision);
        assert_eq!(manager.last_health_snapshot, initial_health);
        assert!(manager.failure_history.is_empty());
        assert!(manager.pending_task_observation.is_none());
        assert_eq!(
            manager
                .running
                .as_ref()
                .expect("worker retained")
                .deferred_output
                .len(),
            1
        );
        let bounded_started = Instant::now();
        assert_eq!(
            manager
                .observe_readonly_request(
                    "bounded-control".to_owned(),
                    "system.health".to_owned(),
                    trace(),
                    json!({}),
                    Duration::from_secs(5),
                    || false,
                )
                .expect_err("a caller cannot extend the observer lock budget")
                .kind(),
            ManagedSidecarErrorKind::ProtocolTimedOut,
        );
        assert!(bounded_started.elapsed() < Duration::from_millis(350));
        assert_eq!(manager.snapshot.operating_system_pid, pid);
        manager
            .stop_with_timeout(StopReason::UserRequest, Duration::from_millis(30))
            .expect("fixture cleanup");
    }

    #[cfg(windows)]
    #[test]
    fn beichen_background_deadline_preserves_worker_and_never_replays_unresolved_request() {
        let root = TestRoot::new();
        let marker = root.0.join("beichen-background-frames.jsonl");
        let mut manager = beichen_background_fixture(&root, &marker);
        let snapshot = manager.snapshot().clone();
        let trace = || TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef").unwrap();
        let cancelled = AtomicBool::new(false);
        let events = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let observed = Arc::clone(&events);
        manager.set_diagnostic_observer(move |event| observed.lock().unwrap().push(event));

        let timed_out = manager
            .execute_beichen_background_request_with_timeout(
                "caller-id".to_owned(),
                "framework.responses.claim".to_owned(),
                trace(),
                json!({"hold": true}),
                Duration::from_millis(125),
                &cancelled,
                |_| panic!("worker must not report an event before release"),
            )
            .expect_err("held request must reach the client deadline");
        assert_eq!(timed_out.kind(), ManagedSidecarErrorKind::RequestTimedOut);
        assert_eq!(manager.snapshot(), &snapshot);
        assert_eq!(manager.readiness(), ManagedSidecarReadiness::RuntimeReady);
        assert!(manager.failure_history().is_empty());

        // An ordinary request can finish while the held mutation is unresolved.
        let ordinary = |manager: &mut ManagedSidecarManager, operation: &str| {
            manager.execute_request_with_timeout(
                operation.to_owned(), operation.to_owned(), trace(), json!({}),
                Duration::from_secs(5), &cancelled, |_| panic!("wrong event owner"),
            ).unwrap()
        };
        assert_eq!(ordinary(&mut manager, "test.probe")["operation"], "test.probe");

        // The probe emits a terminal for the wrong background ID first.
        let busy = manager
            .execute_beichen_background_request_with_timeout(
                "next-caller-id".to_owned(),
                "framework.responses.settle".to_owned(),
                trace(),
                json!({}),
                Duration::from_millis(125),
                &cancelled,
                |_| {},
            )
            .expect_err("only the exact terminal may release the background slot");
        assert_eq!(busy.kind(), ManagedSidecarErrorKind::RequestFailed);
        assert_eq!(busy.failure_code(), Some(BEICHEN_BACKGROUND_REQUEST_BUSY));
        assert_eq!(busy.failure_retryable(), Some(true));

        assert_eq!(ordinary(&mut manager, "test.release")["operation"], "test.release");
        let fresh = manager.execute_beichen_background_request_with_timeout(
            "caller-id".to_owned(), "framework.responses.claim".to_owned(), trace(),
            json!({}), Duration::from_secs(5), &cancelled, |_| panic!("late event reached new request"),
        ).expect("exact late terminal made space for a fresh request");
        assert_eq!(fresh["operation"], "framework.responses.claim");
        assert_eq!(manager.snapshot(), &snapshot);
        assert!(manager.running.as_ref().unwrap().deferred_output.is_empty());

        let frames = fs::read_to_string(marker).unwrap().lines().map(|line|
            serde_json::from_str::<SidecarInboundFrame>(line).unwrap()
        ).collect::<Vec<_>>();
        assert_eq!(frames.len(), 4, "busy attempt must not write anything");
        assert!(matches!((&frames[0], &frames[3]), (
            SidecarInboundFrame::Request(first), SidecarInboundFrame::Request(second),
        ) if first.request_id.starts_with(BEICHEN_BACKGROUND_REQUEST_PREFIX)
            && second.request_id.starts_with(BEICHEN_BACKGROUND_REQUEST_PREFIX)
            && first.request_id != second.request_id));

        // Even if this operation uses the ordinary API, the original caller
        // deadline is not evidence of a failed normal worker.
        assert_eq!(manager.execute_request_with_timeout(
            "ordinary-held".to_owned(), "framework.responses.claim".to_owned(), trace(),
            json!({"hold": true}), Duration::from_millis(125), &cancelled, |_| {},
        ).expect_err("ordinary client deadline").kind(), ManagedSidecarErrorKind::RequestTimedOut);
        assert_eq!(manager.snapshot(), &snapshot);
        assert!(manager.failure_history().is_empty());

        let evidence = events.lock().unwrap();
        for (phase, policy) in [
            ("background_response_deadline", "beichen_background"),
            ("ordinary_response_deadline", "ordinary"),
        ] {
            let row = evidence.iter().find(|row| row["phase"] == phase).expect("deadline evidence");
            assert_eq!(row["request_policy"], policy);
            assert_eq!(row["operation"], "framework.responses.claim");
            assert_eq!(row["request_timeout_ms"], 125);
        }
    }

    #[cfg(windows)]
    #[test]
    fn beichen_background_wait_services_async_notice_route_without_running_unrelated_sync_route() {
        let root = TestRoot::new();
        let mut manager = beichen_background_fixture(&root, &root.0.join("beichen-notice-frames.jsonl"));
        let sync_called = Arc::new(AtomicBool::new(false));
        let called = Arc::clone(&sync_called);
        manager.register_background_host_request_handler("fixture-sync", move |_| {
            called.store(true, Ordering::Release);
            Ok(json!({}))
        }).unwrap();
        manager.register_conversation_host_request_handler("fixture-async".to_owned(), |request| {
            assert_eq!(request.operation, "fixture.authorize");
            Ok(json!({"bound": true}))
        }).unwrap();
        let reply = manager.execute_beichen_background_request_with_timeout(
            "caller-notice-id".to_owned(),
            "beichen.xingshi.notice".to_owned(),
            TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef").unwrap(),
            json!({}),
            Duration::from_secs(5),
            &AtomicBool::new(false),
            |_| {},
        ).expect("notice's existing async host callback completes inside the wait");
        assert_eq!(reply, json!({"bound": true}));
        assert!(!sync_called.load(Ordering::Acquire));
        assert_eq!(manager.drain_background_host_requests().unwrap().dispatched, 1);
        assert!(sync_called.load(Ordering::Acquire));
        manager.stop(StopReason::UserRequest).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn beichen_background_dispatch_is_reserved_to_exact_operations_and_normal_profile() {
        let root = TestRoot::new();
        let mut manager = startup_retry_test_manager(&root, false);
        let trace = || TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef").unwrap();
        let attempt = |manager: &mut ManagedSidecarManager, operation: &str| {
            manager.execute_beichen_background_request_with_timeout(
                "caller-id".to_owned(), operation.to_owned(), trace(), json!({}),
                Duration::from_secs(1), &AtomicBool::new(false), |_| {},
            ).unwrap_err().kind()
        };
        let operation = "framework.responses.claim";
        assert_eq!(attempt(&mut manager, operation), ManagedSidecarErrorKind::ReservedOperation);
        manager.config.profile = supervised_probe_test_profile(TEST_PROCESS_ID);
        assert_eq!(attempt(&mut manager, operation), ManagedSidecarErrorKind::RuntimeNotReady);
        for excluded in [
            "framework.responses.claim.extra",
            "framework.message.submit",
            "beichen.connector_ingress_host.install",
            "llm.role_status",
            "llm.workbench.task.submit",
            "system.health",
        ] {
            assert_eq!(attempt(&mut manager, excluded), ManagedSidecarErrorKind::ReservedOperation, "{excluded}");
        }
        let private_id = format!("{BEICHEN_BACKGROUND_REQUEST_PREFIX}caller-forgery");
        assert_eq!(manager.execute_request(
            private_id.clone(), operation.to_owned(), trace(), json!({}), &AtomicBool::new(false), |_| {},
        ).unwrap_err().kind(), ManagedSidecarErrorKind::ReservedOperation);
        assert_eq!(manager.observe_readonly_request(
            private_id.clone(), "system.health".to_owned(), trace(), json!({}), Duration::from_millis(100), || false,
        ).unwrap_err().kind(), ManagedSidecarErrorKind::ReservedOperation);
        assert_eq!(manager.register_background_host_request_handler(
            private_id, |_| Ok(json!({})),
        ).unwrap_err().kind(), ManagedSidecarErrorKind::ReservedOperation);

        manager.config.startup_options.push(("--worker-mode".to_owned(), OsString::from("repair")));
        assert_eq!(attempt(&mut manager, operation), ManagedSidecarErrorKind::ReservedOperation);
        manager.config.startup_options.clear();
        manager.config.profile = ManagedSidecarProfile::new(
            "llm.workbench.sidecar", "YICHEN_MANAGED_SIDECAR_FIXTURE_TOKEN", "fixture.v1", "workbench",
        ).unwrap().with_staged_runtime_startup(Duration::from_secs(1)).unwrap();
        assert_eq!(attempt(&mut manager, operation), ManagedSidecarErrorKind::ReservedOperation);
    }

    #[cfg(windows)]
    fn beichen_background_fixture(root: &TestRoot, marker: &Path) -> ManagedSidecarManager {
        let mut manager = startup_retry_test_manager(root, false);
        manager.config.profile = supervised_probe_test_profile(TEST_PROCESS_ID);
        let script = r#"
          function WriteFrame($frame) { [Console]::Out.WriteLine(($frame | ConvertTo-Json -Compress -Depth 6)) }
          function Reply($request, $result) {
            WriteFrame @{type='result';protocol_version=$request.protocol_version;
              request_id=$request.request_id;sequence=1;payload=$result}
          }
          $held = $null
          while ($null -ne ($line = [Console]::In.ReadLine())) {
            [IO.File]::AppendAllText($env:BEICHEN_FIXTURE_LOG, $line + [Environment]::NewLine)
            $frame = $line | ConvertFrom-Json
            if ($frame.type -eq 'shutdown') { break }
            if ($frame.type -eq 'host_result' -and $frame.gateway_request_id -eq 'fixture-async-1') {
              Reply $notice $frame.payload
            }
            if ($frame.type -ne 'request') { continue }
            if ($frame.payload.hold) { $held = $frame; continue }
            if ($frame.operation -eq 'test.probe') {
              WriteFrame @{type='result';protocol_version=$frame.protocol_version;
                request_id='private-beichen-background-wrong';sequence=1;payload=@{ignored=$true}}
            }
            if ($frame.operation -eq 'test.release') {
              WriteFrame @{type='event';protocol_version=$held.protocol_version;
                request_id=$held.request_id;sequence=1;event='status';payload=@{ignored=$true}}
              Reply $held @{ignored=$true}
              WriteFrame @{type='cancel_accepted';protocol_version=$held.protocol_version;
                request_id=$held.request_id;accepted=$false}
              Reply $held @{ignored=$true}
              $held = $null
            }
            if ($frame.operation -eq 'beichen.xingshi.notice') {
              $notice = $frame
              foreach ($route in @('fixture-sync','fixture-async')) {
                WriteFrame @{type='host_request';protocol_version=$frame.protocol_version;
                  parent_request_id=$route;gateway_request_id="$route-1";operation='fixture.authorize';payload=@{}}
              }
              continue
            }
            Reply $frame @{operation=$frame.operation}
          }
        "#;
        let mut child = hidden_command(Path::new("pwsh.exe"))
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", script])
            .env("BEICHEN_FIXTURE_LOG", marker)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn().expect("background request fixture");
        let pid = child.id();
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let (stderr, stderr_reader) = spawn_stderr_reader(child.stderr.take().unwrap());
        manager.running = Some(RunningSidecar {
            _job: None,
            child,
            input: SidecarInput::Direct(input),
            output: spawn_protocol_reader(output, None, None),
            deferred_output: VecDeque::new(),
            library_requests: HashSet::new(),
            retired_library_requests: HashSet::new(),
            beichen_background: BeichenBackgroundSlot::Idle,
            beichen_ordinary_recovery: BeichenOrdinaryRecovery::default(),
            stderr,
            stderr_reader: Some(stderr_reader),
            last_health_check: Instant::now(),
            termination_requested: false,
        });
        manager.worker_generation = 1;
        manager.supervision.readiness = ManagedSidecarReadiness::RuntimeReady;
        manager.snapshot.desired = DesiredProcessState::Running;
        manager.snapshot.phase = ProcessPhase::Running;
        manager.snapshot.health = ProcessHealth::Healthy;
        manager.snapshot.operating_system_pid = Some(pid);
        manager
    }

    #[cfg(windows)]
    #[test]
    fn explicit_request_timeout_bounds_an_unresponsive_exchange() {
        let root = TestRoot::new();
        let marker = root.0.join("request-timeout-survivor.txt");
        let mut manager = manager_with_stubborn_process(&root, &marker);
        let cancelled = AtomicBool::new(false);
        let started_at = Instant::now();

        let error = manager
            .execute_request_with_timeout(
                "bounded-request-01".to_owned(),
                "test.never_responds".to_owned(),
                TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                    .expect("trace"),
                json!({}),
                Duration::from_millis(150),
                &cancelled,
                |_| {},
            )
            .expect_err("the unresponsive exchange must time out");
        let elapsed = started_at.elapsed();

        assert_eq!(error.kind(), ManagedSidecarErrorKind::RequestTimedOut);
        assert!(
            elapsed < Duration::from_millis(500),
            "the explicit request timeout fell back to the default timeout: {elapsed:?}"
        );
        assert!(
            manager.running.is_none(),
            "a timed-out exchange must not retain the unresponsive process"
        );
        thread::sleep(Duration::from_millis(900));
        assert!(
            !marker.exists(),
            "the request-timeout child survived forced termination"
        );
    }

    #[cfg(windows)]
    #[test]
    fn request_timeout_without_confirmed_reap_does_not_publish_an_ended_proof() {
        let root = TestRoot::new();
        let marker = root.0.join("unconfirmed-timeout-survivor.txt");
        let mut manager = manager_with_stubborn_process(&root, &marker);
        let mut policy = supervised_probe_test_profile(TEST_PROCESS_ID)
            .supervision_policy()
            .expect("test supervision policy");
        // Force the real terminate path to return before it observes the exit.
        policy.shutdown_timeout = Duration::ZERO;
        manager.config.profile.supervision_policy = Some(policy);
        manager.worker_generation = 1;
        manager.runtime_lifetime.advance(manager.worker_generation);
        let witness = manager.worker_generation_witness();
        let pid = manager.snapshot.operating_system_pid;

        let mut exchange = || {
            manager.execute_request_with_timeout(
                "unconfirmed-request".to_owned(),
                "test.never_responds".to_owned(),
                TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                    .expect("trace"),
                json!({}),
                Duration::from_millis(150),
                &AtomicBool::new(false),
                |_| {},
            )
        };
        for request in ["timed-out termination", "request while termination is pending"] {
            assert_eq!(
                exchange().expect_err(request).kind(),
                ManagedSidecarErrorKind::ShutdownTimedOut
            );
            assert!(witness.ended_proof().is_none());
        }
        assert!(manager.running.as_ref().unwrap().termination_requested);
        assert_eq!(manager.snapshot.operating_system_pid, pid);
        assert_eq!(manager.snapshot.phase, ProcessPhase::Running);
        assert_eq!(manager.worker_generation(), witness.worker_generation());
        assert_eq!(manager.snapshot.restart_attempts_in_window, 0);
        assert!(manager.last_process_diagnostic().is_none());

        let deadline = Instant::now() + Duration::from_secs(2);
        while manager.running.is_some() {
            assert!(Instant::now() < deadline, "worker was not reaped");
            manager.maintain().expect("observe pending termination");
            if manager.running.is_some() {
                thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(witness.ended_proof().expect("later confirmed exit").matches(&witness));
        assert_eq!(manager.snapshot.phase, ProcessPhase::RestartBackoff);
    }

    #[cfg(windows)]
    #[test]
    fn subminimum_request_budget_does_not_touch_a_healthy_running_process() {
        let root = TestRoot::new();
        let marker = root.0.join("subminimum-budget-survivor.txt");
        let mut manager = manager_with_stubborn_process(&root, &marker);
        let operating_system_pid = manager.snapshot.operating_system_pid;
        let cancelled = AtomicBool::new(false);

        let error = manager
            .execute_request_with_timeout(
                "too-late-to-dispatch".to_owned(),
                "test.must_not_be_sent".to_owned(),
                TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                    .expect("trace"),
                json!({}),
                Duration::from_millis(10),
                &cancelled,
                |_| {},
            )
            .expect_err("a subminimum request budget must fail in the host");

        assert_eq!(error.kind(), ManagedSidecarErrorKind::RequestTimedOut);
        assert!(manager.running.is_some());
        assert_eq!(manager.snapshot.phase, ProcessPhase::Running);
        assert_eq!(manager.snapshot.operating_system_pid, operating_system_pid);
        // Cleanup must not impose a shutdown timing contract on the request-budget test.
        let running = manager.running.as_mut().expect("running fixture");
        running.child.kill().expect("terminate fixture");
        running.child.wait().expect("reap fixture");
        thread::sleep(Duration::from_millis(900));
        assert!(!marker.exists(), "fixture cleanup must reap the process");
    }

    #[cfg(windows)]
    #[test]
    fn dropping_a_stopping_manager_still_reaps_the_owned_process() {
        let root = TestRoot::new();
        let marker = root.0.join("drop-survivor.txt");
        let mut manager = manager_with_stubborn_process(&root, &marker);
        manager.snapshot.desired = DesiredProcessState::Stopped;
        manager.snapshot.phase = ProcessPhase::Stopping;

        drop(manager);

        thread::sleep(Duration::from_millis(900));
        assert!(!marker.exists(), "dropping the manager orphaned its child");
    }

    #[cfg(windows)]
    #[test]
    fn nonblocking_background_drain_dispatches_a_durable_host_request() {
        let root = TestRoot::new();
        let response_marker = root.0.join("background-host-response.json");
        let mut manager = manager_with_background_host_request(&root, &response_marker);
        manager
            .register_background_host_request_handler("workbench-run-01", |request| {
                assert_eq!(request.operation, "resource.stage1.boundary_scan");
                Ok(json!({"accepted": true}))
            })
            .expect("register durable route");

        let mut outcome = ManagedSidecarBackgroundHostRequestDrain::default();
        for _ in 0..200 {
            outcome = manager
                .drain_background_host_requests()
                .expect("nonblocking drain");
            if outcome.dispatched == 1 {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(outcome.dispatched, 1);
        assert_eq!(outcome.rejected, 0);
        assert!(matches!(
            manager
                .running
                .as_ref()
                .and_then(|running| running.deferred_output.front()),
            Some(Ok(SidecarOutboundFrame::Event(event)))
                if event.request_id == "background-status-01"
        ));

        for _ in 0..200 {
            if response_marker.is_file() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let response: SidecarInboundFrame = serde_json::from_slice(
            &fs::read(&response_marker).expect("durable request received a response"),
        )
        .expect("valid host response frame");
        assert_eq!(
            response,
            SidecarInboundFrame::HostResult(SidecarHostResult {
                protocol_version: SIDECAR_PROTOCOL_VERSION,
                gateway_request_id: "gateway-request-01".to_owned(),
                payload: json!({"accepted": true}),
            })
        );
        assert_eq!(
            manager
                .stop(StopReason::UserRequest)
                .expect("fixture cleanup"),
            ManagedSidecarStopOutcome::Stopped
        );
    }

    #[cfg(windows)]
    fn manager_with_stubborn_process(root: &TestRoot, marker: &Path) -> ManagedSidecarManager {
        let escaped_marker = marker.to_string_lossy().replace('\'', "''");
        let script = format!(
            "Start-Sleep -Milliseconds 700; [IO.File]::WriteAllText('{escaped_marker}','alive')"
        );
        manager_with_stop_script(root, &script)
    }

    #[cfg(windows)]
    fn manager_with_stop_script(root: &TestRoot, script: &str) -> ManagedSidecarManager {
        let runtime = root.0.join("runtime");
        let resources = runtime.join("_internal");
        fs::create_dir_all(&resources).expect("resources");
        let executable = runtime.join("beichen-sidecar.exe");
        fs::write(&executable, b"fixture").expect("executable fixture");
        let config = beichen_config(executable, resources, root.0.join("data")).expect("config");
        let mut manager = ManagedSidecarManager::new(config).expect("manager");

        let mut command = hidden_command(Path::new("pwsh.exe"));
        let mut child = command
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                script,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("stubborn child");
        let input = child.stdin.take().expect("child stdin");
        let output = child.stdout.take().expect("child stdout");
        let stderr = child.stderr.take().expect("child stderr");
        let (stderr, stderr_reader) = spawn_stderr_reader(stderr);
        let pid = child.id();
        manager.running = Some(RunningSidecar {
            _job: None,
            child,
            input: SidecarInput::Direct(input),
            output: spawn_protocol_reader(output, None, None),
            deferred_output: VecDeque::new(),
            library_requests: HashSet::new(),
            retired_library_requests: HashSet::new(),
            beichen_background: BeichenBackgroundSlot::Disabled,
            beichen_ordinary_recovery: BeichenOrdinaryRecovery::default(),
            stderr,
            stderr_reader: Some(stderr_reader),
            last_health_check: Instant::now(),
            termination_requested: false,
        });
        manager.snapshot.desired = DesiredProcessState::Running;
        manager.snapshot.phase = ProcessPhase::Running;
        manager.snapshot.health = ProcessHealth::Healthy;
        manager.snapshot.operating_system_pid = Some(pid);
        manager
    }

    #[cfg(windows)]
    #[test]
    fn conversation_slow_host_allows_submit_and_poll_on_the_same_pipe() {
        let root = TestRoot::new();
        let marker = root.0.join("async-host-response.json");
        let mut manager = manager_with_background_host_request(&root, &marker);
        let release = Arc::new(AtomicBool::new(false));
        let started = Arc::new(AtomicBool::new(false));
        let worker_release = Arc::clone(&release);
        let worker_started = Arc::clone(&started);
        manager
            .register_conversation_host_request_handler("workbench-run-01".to_owned(), move |_| {
                worker_started.store(true, Ordering::Release);
                let deadline = Instant::now() + Duration::from_secs(10);
                while !worker_release.load(Ordering::Acquire) && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(5));
                }
                Ok(json!({"accepted": true}))
            })
            .expect("register slow conversation handler");
        let trace = TraceContext::root("1234567890abcdef1234567890abcdef", "1234567890abcdef")
            .expect("conversation request trace");
        for (id, operation) in [
            ("new-input", "conversation.submit"),
            ("poll-input", "conversation.poll"),
        ] {
            let value = manager
                .execute_request(
                    id.to_owned(),
                    operation.to_owned(),
                    trace.clone(),
                    json!({}),
                    &AtomicBool::new(false),
                    |_| {},
                )
                .expect("conversation request while host is pending");
            assert_eq!(value["status"], "pending");
            assert!(started.load(Ordering::Acquire));
            assert!(!marker.exists(), "the slow host must still be pending");
        }
        release.store(true, Ordering::Release);
        for _ in 0..200 {
            manager
                .drain_background_host_requests()
                .expect("drain completed background host request");
            if marker.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let response: SidecarInboundFrame =
            serde_json::from_slice(&fs::read(&marker).expect("host response marker"))
                .expect("valid host response frame");
        assert!(matches!(response, SidecarInboundFrame::HostResult(_)));
        manager.stop(StopReason::UserRequest).expect("stop fixture");
    }

    #[cfg(windows)]
    #[test]
    fn background_host_wakeup_delivers_both_handoffs_without_foreground_or_maintenance() {
        let root = TestRoot::new();
        let marker = root.0.join("catalog-response.json");
        let route = "llm-workbench-conversation-browser";
        let mut request = background_host_request(route);
        request.operation = "llm.workbench.tool_packages.call".into();
        request.payload = json!({"kind":"sequence_visibility","conversation_scope":{
            "owner_person_id":"owner","subject_id":"subject","workspace_id":"workspace","identity_epoch":"epoch",
            "project_id":"a".repeat(32),"conversation_id":"b".repeat(32),"owner_epoch":0}});
        let (wakeup, ready) = mpsc::sync_channel(1);
        let mut manager = manager_with_correlated_request_fixture_and_wakeup(
            &root, &marker, std::slice::from_ref(&request), "", Some(wakeup),
        );
        let (release, wait) = mpsc::sync_channel(1);
        let wait = Mutex::new(wait);
        let expected = request.clone();
        manager.register_conversation_host_request_handler(route.into(), move |received| {
            assert_eq!(&expected, received);
            wait.lock().unwrap().recv_timeout(Duration::from_secs(5)).expect("release original read");
            Ok(json!({"state":"current","availability_revision":7}))
        }).unwrap();

        // Exclude launching the fixture shell. Once its actual callback arrives,
        // only the two kicks may service the original 900ms caller deadline.
        ready.recv_timeout(Duration::from_secs(10)).expect("ordinary host request enqueued");
        let first = Instant::now();
        let budget = Duration::from_millis(900);
        manager.drain_background_host_requests().unwrap();
        assert!(ready.try_recv().is_err(), "an unfinished handler must not announce a reply");
        release.send(()).unwrap();
        ready.recv_timeout(budget.saturating_sub(first.elapsed())).expect("asynchronous frame enqueued");
        manager.drain_background_host_requests().unwrap();
        assert!(first.elapsed() < budget);

        manager.stop(StopReason::UserRequest).expect("stop after flushing the original reply");
        let response: SidecarInboundFrame = serde_json::from_slice(&fs::read(marker).unwrap()).unwrap();
        assert_eq!(response, SidecarInboundFrame::HostResult(SidecarHostResult {
            protocol_version: SIDECAR_PROTOCOL_VERSION, gateway_request_id: request.gateway_request_id,
            payload: json!({"state":"current","availability_revision":7}),
        }));
    }

    #[test]
    fn conversation_host_completion_cannot_cross_worker_generation_clear() {
        let mut routes = BackgroundHostRequestRoutes::default();
        let (release, wait) = mpsc::channel();
        let wait = Mutex::new(wait);
        routes
            .register(
                "old-run".to_owned(),
                Arc::new(move |_| {
                    wait.lock()
                        .expect("host release receiver lock")
                        .recv_timeout(Duration::from_secs(2))
                        .expect("host completion released");
                    Ok(json!({"accepted": true}))
                }),
            )
            .expect("register old generation route");
        routes.asynchronous.insert("old-run".to_owned());
        assert!(
            routes
                .dispatch(&background_host_request("old-run"))
                .is_none()
        );
        routes.clear();
        release.send(()).expect("release old generation handler");
        assert!(routes.completed().is_empty());
        assert!(
            !routes
                .dispatch(&background_host_request("old-run"))
                .expect("old generation route rejection")
                .accepted
        );
    }

    #[cfg(windows)]
    #[test]
    fn private_task_tool_two_parents_finish_out_of_order_without_owning_the_pipe() {
        let root = TestRoot::new();
        let marker = root.0.join("private-parent-responses.jsonl");
        let mut first = background_host_request("private-parent-a");
        first.gateway_request_id = "private-gateway-a".to_owned();
        first.operation = "llm.workbench.private_tools.call".to_owned();
        let mut second = first.clone();
        second.parent_request_id = "private-parent-b".to_owned();
        second.gateway_request_id = "private-gateway-b".to_owned();
        let mut manager = manager_with_background_host_requests(&root, &marker, &[first, second]);
        let (finish_a, wait_a) = mpsc::channel();
        let (finish_b, wait_b) = mpsc::channel();
        let (started, starts) = mpsc::channel();
        for (parent, wait) in [("private-parent-a", wait_a), ("private-parent-b", wait_b)] {
            let wait = Mutex::new(wait);
            let started = started.clone();
            manager
                .register_private_task_tool_host_request_handler(
                    parent.to_owned(),
                    move |request| {
                        started
                            .send(request.parent_request_id.clone())
                            .expect("notify started");
                        let cancelled = wait
                            .lock()
                            .expect("release receiver")
                            .recv_timeout(Duration::from_secs(10))
                            .map_err(|_| "fixture release timed out".to_owned())?;
                        Ok(json!({"parent": request.parent_request_id, "cancelled": cancelled}))
                    },
                )
                .expect("register private task route");
        }
        let trace = TraceContext::root("1234567890abcdef1234567890abcdef", "1234567890abcdef")
            .expect("private request trace");
        let polled = manager
            .execute_request(
                "private-poll".to_owned(),
                "task.get".to_owned(),
                trace.clone(),
                json!({}),
                &AtomicBool::new(false),
                |_| {},
            )
            .expect("poll while both parents wait");
        assert_eq!(polled["status"], "pending");
        let mut parents = [
            starts
                .recv_timeout(Duration::from_secs(2))
                .expect("first parent started"),
            starts
                .recv_timeout(Duration::from_secs(2))
                .expect("second parent started"),
        ];
        parents.sort();
        assert_eq!(parents, ["private-parent-a", "private-parent-b"]);
        finish_b.send(false).expect("finish second parent first");
        for _ in 0..200 {
            manager
                .drain_background_host_requests()
                .expect("drain second parent");
            if fs::read_to_string(&marker).is_ok_and(|text| text.lines().count() == 1) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let first_response: SidecarInboundFrame =
            serde_json::from_str(&fs::read_to_string(&marker).expect("second parent response"))
                .expect("valid frame");
        assert!(
            matches!(first_response, SidecarInboundFrame::HostResult(result)
            if result.gateway_request_id == "private-gateway-b" && result.payload["cancelled"] == false)
        );
        // The manager still processes ordinary requests while A alone is pending.
        manager
            .execute_request(
                "private-control-a".to_owned(),
                "task.cancel".to_owned(),
                trace,
                json!({"execution_ref": "parent-a"}),
                &AtomicBool::new(false),
                |_| {},
            )
            .expect("control can reach the pipe while a tool waits");
        finish_a
            .send(true)
            .expect("finish only first parent as cancelled");
        for _ in 0..200 {
            manager
                .drain_background_host_requests()
                .expect("drain first parent");
            if fs::read_to_string(&marker).is_ok_and(|text| text.lines().count() == 2) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let frames: Vec<SidecarInboundFrame> = fs::read_to_string(&marker)
            .expect("both responses")
            .lines()
            .map(|line| serde_json::from_str(line).expect("valid response frame"))
            .collect();
        assert_eq!(frames.len(), 2);
        assert!(matches!(&frames[1], SidecarInboundFrame::HostResult(result)
            if result.gateway_request_id == "private-gateway-a" && result.payload["cancelled"] == true));
        manager
            .stop(StopReason::UserRequest)
            .expect("stop private fixture");
    }

    #[test]
    fn private_task_tool_pending_limit_and_old_generation_keep_original_bounds() {
        let mut routes = BackgroundHostRequestRoutes::default();
        let (release, wait) = mpsc::channel();
        let wait = Arc::new(Mutex::new(wait));
        routes
            .register(
                "private-bounded".to_owned(),
                Arc::new(move |_| {
                    wait.lock()
                        .expect("bounded receiver")
                        .recv_timeout(Duration::from_secs(10))
                        .map_err(|_| "fixture release timed out".to_owned())?;
                    Ok(json!({"old": true}))
                }),
            )
            .expect("bounded route");
        routes.asynchronous.insert("private-bounded".to_owned());
        for index in 0..16 {
            let mut request = background_host_request("private-bounded");
            request.gateway_request_id = format!("bounded-{index}");
            assert!(routes.dispatch(&request).is_none());
        }
        let mut rejected = background_host_request("private-bounded");
        rejected.gateway_request_id = "bounded-17".to_owned();
        assert!(
            matches!(routes.dispatch(&rejected).expect("17th callback rejected").frame,
            SidecarInboundFrame::HostFailure(failure) if failure.gateway_request_id == "bounded-17"
                && failure.code == HOST_GATEWAY_FAILED_CODE)
        );
        routes.clear();
        routes
            .register(
                "private-bounded".to_owned(),
                Arc::new(|_| Ok(json!({"new": true}))),
            )
            .expect("same parent in new process generation");
        for _ in 0..16 {
            release.send(()).expect("let old callbacks finish");
        }
        assert!(routes.completed().is_empty());
        let fresh = routes
            .dispatch(&background_host_request("private-bounded"))
            .expect("ordinary fresh route remains synchronous");
        assert!(
            matches!(fresh.frame, SidecarInboundFrame::HostResult(result) if result.payload == json!({"new": true}))
        );
        assert!(routes.pending.lock().expect("pending routes").is_empty());
    }

    #[cfg(windows)]
    fn manager_with_background_host_request(
        root: &TestRoot,
        response_marker: &Path,
    ) -> ManagedSidecarManager {
        manager_with_background_host_requests(
            root,
            response_marker,
            &[background_host_request("workbench-run-01")],
        )
    }

    #[cfg(windows)]
    fn manager_with_background_host_requests(
        root: &TestRoot,
        response_marker: &Path,
        requests: &[SidecarHostRequest],
    ) -> ManagedSidecarManager {
        manager_with_correlated_request_fixture(root, response_marker, requests, "")
    }

    #[cfg(windows)]
    fn manager_with_correlated_request_fixture(
        root: &TestRoot,
        response_marker: &Path,
        requests: &[SidecarHostRequest],
        slow_operation: &str,
    ) -> ManagedSidecarManager {
        manager_with_correlated_request_fixture_and_wakeup(root, response_marker, requests, slow_operation, None)
    }

    #[cfg(windows)]
    fn manager_with_correlated_request_fixture_and_wakeup(
        root: &TestRoot,
        response_marker: &Path,
        requests: &[SidecarHostRequest],
        slow_operation: &str,
        wakeup: Option<mpsc::SyncSender<()>>,
    ) -> ManagedSidecarManager {
        let runtime = root.0.join("runtime");
        let resources = runtime.join("_internal");
        fs::create_dir_all(&resources).expect("resources");
        let executable = runtime.join("beichen-sidecar.exe");
        fs::write(&executable, b"fixture").expect("executable fixture");
        let config = beichen_config(executable, resources, root.0.join("data")).expect("config");
        let mut manager = ManagedSidecarManager::new(config).expect("manager");

        if let Some(wakeup) = wakeup {
            manager.set_background_host_request_wakeup(wakeup);
        }
        let status_event =
            serde_json::to_string(&SidecarOutboundFrame::Event(SidecarStreamEvent {
                protocol_version: SIDECAR_PROTOCOL_VERSION,
                request_id: "background-status-01".to_owned(),
                sequence: 1,
                event: SidecarStreamEventKind::Status,
                payload: json!({"status": "working"}),
            }))
            .expect("serialize background event");
        let escaped_status_event = status_event.replace('\'', "''");
        let request_lines = requests
            .iter()
            .map(|request| {
                let encoded =
                    serde_json::to_string(&SidecarOutboundFrame::HostRequest(request.clone()))
                        .expect("serialize host request")
                        .replace('\'', "''");
                format!("[Console]::Out.WriteLine('{encoded}');")
            })
            .collect::<String>();
        let escaped_marker = response_marker.to_string_lossy().replace('\'', "''");
        let script = format!(
            "$event = '{escaped_status_event}'; [Console]::Out.WriteLine($event); {request_lines} while ($null -ne ($line = [Console]::In.ReadLine())) {{ $frame = $line | ConvertFrom-Json; if ($frame.type -eq 'request') {{ if ($frame.payload.operation -eq '{CONVERSATION_SCHEDULE_POLL}') {{ $callback = @{{type='host_request';protocol_version={SIDECAR_PROTOCOL_VERSION};parent_request_id=$frame.request_id;gateway_request_id='schedule-gateway';operation='{CONVERSATION_SCHEDULE_AUTHORIZE}';payload=@{{}}}} | ConvertTo-Json -Compress; [Console]::Out.WriteLine($callback) }}; if ($frame.operation -eq '{slow_operation}') {{ Start-Sleep -Milliseconds 250 }}; $reply = @{{type='result';protocol_version={SIDECAR_PROTOCOL_VERSION};request_id=$frame.request_id;sequence=1;payload=@{{status='pending'}}}} | ConvertTo-Json -Compress; [Console]::Out.WriteLine($reply) }} elseif ($frame.type -eq 'cancel') {{ $ack = @{{type='cancel_accepted';protocol_version={SIDECAR_PROTOCOL_VERSION};request_id=$frame.request_id;accepted=$false}} | ConvertTo-Json -Compress; [Console]::Out.WriteLine($ack) }} elseif ($frame.type -eq 'host_result' -or $frame.type -eq 'host_failure') {{ [IO.File]::AppendAllText('{escaped_marker}', $line + [Environment]::NewLine) }} elseif ($frame.type -eq 'shutdown') {{ break }} }}"
        );
        let mut command = hidden_command(Path::new("pwsh.exe"));
        let mut child = command
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &script,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("background host request child");
        let input = child.stdin.take().expect("child stdin");
        let output = child.stdout.take().expect("child stdout");
        let stderr = child.stderr.take().expect("child stderr");
        let (stderr, stderr_reader) = spawn_stderr_reader(stderr);
        let pid = child.id();
        manager.running = Some(RunningSidecar {
            _job: None,
            child,
            input: SidecarInput::Direct(input),
            output: spawn_protocol_reader(output, None, manager.background_host_request_routes.wakeup.clone()),
            deferred_output: VecDeque::new(),
            library_requests: HashSet::new(),
            retired_library_requests: HashSet::new(),
            beichen_background: BeichenBackgroundSlot::Disabled,
            beichen_ordinary_recovery: BeichenOrdinaryRecovery::default(),
            stderr,
            stderr_reader: Some(stderr_reader),
            last_health_check: Instant::now(),
            termination_requested: false,
        });
        manager.snapshot.desired = DesiredProcessState::Running;
        manager.snapshot.phase = ProcessPhase::Running;
        manager.snapshot.health = ProcessHealth::Healthy;
        manager.snapshot.operating_system_pid = Some(pid);
        manager
    }

    fn packaged_beichen_runtime() -> PathBuf {
        if let Some(path) = std::env::var_os("YICHEN_TEST_PACKAGED_BEICHEN_ROOT") {
            let path = PathBuf::from(path);
            assert!(path.is_absolute(), "select the exact packaged program directory");
            return path.canonicalize().expect("selected packaged Beichen runtime");
        }
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../build/runtime/beichen-sidecar")
    }

    #[test]
    #[ignore = "requires npm run sidecar:build"]
    fn packaged_sidecar_starts_stays_isolated_and_stops() {
        let runtime = packaged_beichen_runtime();
        let root = TestRoot::new();
        let config = beichen_config(
            runtime.join("beichen-sidecar.exe"),
            runtime.join("_internal"),
            root.0.join("data"),
        )
        .expect("packaged config");
        let mut manager = ManagedSidecarManager::new(config).expect("manager");

        assert_eq!(
            manager.start().expect("start"),
            ManagedSidecarStartOutcome::Started
        );
        assert_eq!(
            manager.health().expect("health"),
            ManagedSidecarHealth::Healthy
        );
        assert_eq!(manager.snapshot().phase, ProcessPhase::Running);
        assert_eq!(
            manager.stop(StopReason::UserRequest).expect("stop"),
            ManagedSidecarStopOutcome::Stopped
        );
        assert_eq!(manager.snapshot().phase, ProcessPhase::Stopped);
    }

    #[test]
    #[ignore = "requires npm run sidecar:build"]
    fn packaged_sidecar_crashes_are_isolated_and_restart_budget_is_finite() {
        let runtime = packaged_beichen_runtime();
        let root = TestRoot::new();
        let config = beichen_config(
            runtime.join("beichen-sidecar.exe"),
            runtime.join("_internal"),
            root.0.join("data"),
        )
        .expect("packaged config");
        let mut manager = ManagedSidecarManager::new(config).expect("manager");
        manager.start().expect("initial start");

        for backoff in [250_u64, 500, 1_000] {
            let child = &mut manager.running.as_mut().expect("running sidecar").child;
            child.kill().expect("terminate test child");
            child.wait().expect("collect test child");
            assert_eq!(
                manager.maintain().expect("schedule restart"),
                ManagedSidecarMaintenanceOutcome::RestartScheduled
            );
            thread::sleep(Duration::from_millis(backoff + 100));
            assert_eq!(
                manager.maintain().expect("restart"),
                ManagedSidecarMaintenanceOutcome::Restarted
            );
            assert_eq!(manager.snapshot().phase, ProcessPhase::Running);
        }

        let child = &mut manager.running.as_mut().expect("running sidecar").child;
        child.kill().expect("terminate fourth test child");
        child.wait().expect("collect fourth test child");
        assert_eq!(
            manager.maintain().expect("exhaust restart budget"),
            ManagedSidecarMaintenanceOutcome::RestartExhausted
        );
        assert_eq!(manager.snapshot().phase, ProcessPhase::RestartExhausted);
        assert!(
            manager.snapshot().validate().is_ok(),
            "invalid snapshot: {:?}",
            manager.snapshot()
        );
    }

    #[test]
    #[ignore = "requires npm run sidecar:build"]
    fn packaged_sidecar_conversation_fails_closed_without_a_chat_model() {
        let runtime = packaged_beichen_runtime();
        let root = TestRoot::new();
        let config = beichen_config(
            runtime.join("beichen-sidecar.exe"),
            runtime.join("_internal"),
            root.0.join("data"),
        )
        .expect("packaged config");
        let mut manager = ManagedSidecarManager::new(config).expect("manager");
        manager.start().expect("initial start");
        let cancelled = AtomicBool::new(false);
        let mut events = Vec::new();

        let error = manager
            .execute_request(
                "conversation-test-01".to_owned(),
                "conversation.send".to_owned(),
                TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                    .expect("trace"),
                json!({
                    "text": "hello",
                    "session_id": "session-01",
                    "actor_id": "person-01",
                    "activity_context": {
                        "projection": {
                            "surface": {
                                "surface_id": "desktop:personal",
                                "title": "Personal desktop"
                            }
                        },
                        "authorized_objects": []
                    }
                }),
                &cancelled,
                |event| events.push(event),
            )
            .expect_err("speech-only package has no implicit chat route");

        assert_eq!(error.kind(), ManagedSidecarErrorKind::RequestFailed);
        assert!(events.is_empty());
        assert_eq!(manager.snapshot().phase, ProcessPhase::Running);
        manager.stop(StopReason::UserRequest).expect("normal stop");
    }

    #[test]
    #[ignore = "requires npm run sidecar:build"]
    fn packaged_sidecar_exposes_a_valid_launch_scoped_frontend_url() {
        let runtime = packaged_beichen_runtime();
        let root = TestRoot::new();
        let config = beichen_config(
            runtime.join("beichen-sidecar.exe"),
            runtime.join("_internal"),
            root.0.join("data"),
        )
        .expect("packaged config");
        let mut manager = ManagedSidecarManager::new(config).expect("manager");
        manager.start().expect("initial start");
        let cancelled = AtomicBool::new(false);
        let value = manager
            .execute_request(
                "frontend-test-01".to_owned(),
                BEICHEN_FRONTEND_EMBED_OPERATION.to_owned(),
                TraceContext::root("0123456789abcdef0123456789abcdef", "0123456789abcdef")
                    .expect("trace"),
                json!({}),
                &cancelled,
                |_| {},
            )
            .expect("frontend result");
        let info: BeichenFrontendEmbedInfo =
            serde_json::from_value(value).expect("frontend contract");
        info.validate().expect("valid loopback embed URL");
        manager.stop(StopReason::UserRequest).expect("normal stop");
    }
}
