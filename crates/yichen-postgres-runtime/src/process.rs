use std::net::TcpListener;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use tokio_postgres::{Config, NoTls, config::SslMode, error::SqlState};
use yichen_contracts::{PostgresRuntimeStatusSummary, RuntimeServiceState, RuntimeSuggestedAction};
use yichen_postgres_win_spawn::Child;
use yichen_runtime::{
    DesiredProcessState, ExitCause, ExitObservation, ManagedProcessId, ManagedProcessSnapshot,
    ProcessHealth, ProcessPhase, ProcessSupervisorPort, RestartBudget, RestartDecision,
    RestartPolicy, StopReason,
};

use crate::cluster::{
    BootstrapCredential, ClusterState, PostgresClusterInitializer, PostgresRuntimeError,
    PostgresRuntimeErrorKind,
};
use crate::database::PostgresDatabaseCatalog;
use crate::process_command::{command_status_with_timeout, hidden_command, path_for_process};
use crate::resource::PostgresResourceSampler;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(100);
const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const SHUTDOWN_TIMEOUT_SECONDS: &str = "15";
const SHUTDOWN_COMMAND_TIMEOUT: Duration = Duration::from_secs(17);
const STABLE_BUDGET_RESET: Duration = Duration::from_secs(30);
const RESTART_POLICY: RestartPolicy = RestartPolicy {
    max_attempts: 3,
    window_ms: 60_000,
    initial_backoff_ms: 250,
    max_backoff_ms: 5_000,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostgresHealth {
    Healthy,
    Unavailable,
    AuthenticationFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostgresStartOutcome {
    Started { port: u16 },
    AlreadyRunning { port: u16 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostgresStopOutcome {
    Stopped,
    AlreadyStopped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PostgresMaintenanceOutcome {
    NoAction,
    RestartScheduled,
    Restarted { port: u16 },
    RestartExhausted,
}

/// Process-local identity of one managed postmaster, not its reused port or data path.
#[derive(Clone, Debug)]
pub struct PostgresInstanceGeneration {
    id: u64,
    current: Arc<AtomicBool>,
}

impl PostgresInstanceGeneration {
    fn new() -> Self {
        static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
            current: Arc::new(AtomicBool::new(true)),
        }
    }

    #[must_use]
    pub fn id(&self) -> u64 {
        self.id
    }

    #[must_use]
    pub fn is_current(&self) -> bool {
        self.current.load(Ordering::Acquire)
    }

    fn retire(&self) {
        self.current.store(false, Ordering::Release);
    }
}

struct RunningPostgres {
    child: Option<Child>,
    port: u16,
    adopted_identity: Option<PostmasterIdentity>,
    generation: PostgresInstanceGeneration,
}

impl RunningPostgres {
    fn owned(child: Child, port: u16) -> Self {
        Self {
            child: Some(child),
            port,
            adopted_identity: None,
            generation: PostgresInstanceGeneration::new(),
        }
    }
}

impl Drop for RunningPostgres {
    fn drop(&mut self) {
        self.generation.retire();
    }
}

pub struct PostgresProcessManager {
    runtime_root: PathBuf,
    cluster_root: PathBuf,
    credential: BootstrapCredential,
    running: Option<RunningPostgres>,
    snapshot: ManagedProcessSnapshot,
    clock_origin: Instant,
    restart_budget: RestartBudget,
    healthy_since: Option<Instant>,
}

impl PostgresProcessManager {
    pub fn new(
        runtime_root: impl Into<PathBuf>,
        cluster_root: impl Into<PathBuf>,
        credential: BootstrapCredential,
    ) -> Result<Self, PostgresRuntimeError> {
        let runtime_root = runtime_root.into();
        let cluster_root = cluster_root.into();
        validate_clean_absolute_path(&runtime_root)?;
        validate_clean_absolute_path(&cluster_root)?;
        let process_id = ManagedProcessId::new("runtime.postgres")
            .map_err(|_| PostgresRuntimeError::new(PostgresRuntimeErrorKind::ProcessIdMismatch))?;
        Ok(Self {
            runtime_root,
            cluster_root,
            credential,
            running: None,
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
            healthy_since: None,
        })
    }

    pub fn start(&mut self) -> Result<PostgresStartOutcome, PostgresRuntimeError> {
        self.start_attempt(true)
    }

    fn start_attempt(
        &mut self,
        explicit_request: bool,
    ) -> Result<PostgresStartOutcome, PostgresRuntimeError> {
        if explicit_request
            && matches!(
                self.snapshot.phase,
                ProcessPhase::RestartBackoff | ProcessPhase::RestartExhausted
            )
        {
            self.clear_restart_budget();
        }
        if let Some(port) = self.running.as_ref().map(|running| running.port) {
            let health = self.health()?;
            if self.running.is_some() {
                return match health {
                    PostgresHealth::Healthy => {
                        self.snapshot.phase = ProcessPhase::Running;
                        self.snapshot.health = ProcessHealth::Healthy;
                        self.healthy_since.get_or_insert_with(Instant::now);
                        Ok(PostgresStartOutcome::AlreadyRunning { port })
                    }
                    PostgresHealth::Unavailable | PostgresHealth::AuthenticationFailed => Err(
                        PostgresRuntimeError::new(PostgresRuntimeErrorKind::HealthCheckFailed),
                    ),
                };
            }
            if !explicit_request {
                return Err(PostgresRuntimeError::new(
                    PostgresRuntimeErrorKind::StartupFailed,
                ));
            }
            self.clear_restart_budget();
        }

        // The manager may lose track of a live postmaster (for example after a
        // maintenance pass or a process restart inside the same data root).
        // Adopt it instead of spawning a second postmaster that would fail on
        // the locked data directory.
        if self.running.is_none() {
            if let Some(identity) = read_postmaster_identity(&self.cluster_root) {
                let port = identity.port;
                if matches!(
                    probe_health(port, &self.credential),
                    Ok(PostgresHealth::Healthy)
                ) && read_postmaster_identity(&self.cluster_root) == Some(identity)
                {
                    self.snapshot.desired = DesiredProcessState::Running;
                    self.snapshot.phase = ProcessPhase::Running;
                    self.snapshot.health = ProcessHealth::Healthy;
                    self.snapshot.operating_system_pid = Some(identity.pid);
                    self.running = Some(RunningPostgres {
                        child: None,
                        port,
                        adopted_identity: Some(identity),
                        generation: PostgresInstanceGeneration::new(),
                    });
                    self.healthy_since.get_or_insert_with(Instant::now);
                    return Ok(PostgresStartOutcome::AlreadyRunning { port });
                }
            }
        }

        let initializer = PostgresClusterInitializer::new(&self.runtime_root, &self.cluster_root)?;
        if initializer.inspect() != ClusterState::Ready {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::ExistingClusterInvalid,
            ));
        }
        let port = reserve_loopback_port()?;
        self.snapshot.desired = DesiredProcessState::Running;
        self.snapshot.phase = ProcessPhase::Starting;
        self.snapshot.health = ProcessHealth::Pending;
        self.snapshot.operating_system_pid = None;
        self.snapshot.next_restart_at_ms = None;
        self.snapshot.last_exit = None;

        let mut command = hidden_command(path_for_process(
            &self.runtime_root.join("bin/postgres.exe"),
        ));
        command
            .arg("-D")
            .arg(path_for_process(&self.cluster_root))
            .arg("-h")
            .arg("127.0.0.1")
            .arg("-p")
            .arg(port.to_string())
            .env_remove("PGDATA")
            .env_remove("PGHOST")
            .env_remove("PGPORT")
            .env_remove("PGUSER")
            .env_remove("PGPASSWORD")
            .env_remove("PGPASSFILE")
            .current_dir(path_for_process(&self.runtime_root.join("bin")))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = match yichen_postgres_win_spawn::spawn(&mut command) {
            Ok(child) => child,
            Err(error) => {
                self.record_start_failure(ExitCause::SpawnFailed, "postgres.spawn_failed");
                return Err(PostgresRuntimeError::io(
                    PostgresRuntimeErrorKind::StartupFailed,
                    error,
                ));
            }
        };
        self.snapshot.operating_system_pid = Some(child.id());
        self.running = Some(RunningPostgres::owned(child, port));

        self.wait_for_startup(port, Instant::now() + STARTUP_TIMEOUT, |manager, port| {
            probe_health(port, &manager.credential)
        })
    }

    fn wait_for_startup(
        &mut self,
        port: u16,
        deadline: Instant,
        mut health_probe: impl FnMut(&mut Self, u16) -> Result<PostgresHealth, PostgresRuntimeError>,
    ) -> Result<PostgresStartOutcome, PostgresRuntimeError> {
        loop {
            if self.process_exited()? {
                self.record_unexpected_exit();
                return Err(PostgresRuntimeError::new(
                    PostgresRuntimeErrorKind::StartupFailed,
                ));
            }
            let health = health_probe(self, port);
            // Do not apply any response (including success or authentication
            // failure) to a managed process that exited during the probe.
            if self.process_exited()? {
                self.record_unexpected_exit();
                return Err(PostgresRuntimeError::new(
                    PostgresRuntimeErrorKind::StartupFailed,
                ));
            }
            let health = match health {
                Ok(health) => health,
                // A bounded frontend probe can time out while the same server is
                // still starting. Only the overall startup deadline may stop it.
                Err(error) if error.kind() == PostgresRuntimeErrorKind::HealthCheckTimedOut => {
                    PostgresHealth::Unavailable
                }
                Err(error) => {
                    let process_id = self.snapshot.operating_system_pid;
                    match self.stop(StopReason::DependencyUnavailable) {
                        Ok(outcome) => eprintln!(
                            "postgres_startup_probe_cleanup pid={process_id:?} port={port} outcome={outcome:?}"
                        ),
                        Err(cleanup_error) => eprintln!(
                            "postgres_startup_probe_cleanup pid={process_id:?} port={port} error_kind={:?} io_kind={:?} exit_code={:?}",
                            cleanup_error.kind(),
                            cleanup_error.io_kind(),
                            cleanup_error.process_exit_code()
                        ),
                    }
                    self.record_start_failure(
                        ExitCause::HealthFailed,
                        "postgres.health_probe_failed",
                    );
                    return Err(error);
                }
            };
            match health {
                PostgresHealth::Healthy => {
                    self.snapshot.phase = ProcessPhase::Running;
                    self.snapshot.health = ProcessHealth::Healthy;
                    self.healthy_since = Some(Instant::now());
                    return Ok(PostgresStartOutcome::Started { port });
                }
                PostgresHealth::AuthenticationFailed => {
                    let _ = self.stop(StopReason::DependencyUnavailable);
                    self.record_blocked("postgres.authentication_failed");
                    return Err(PostgresRuntimeError::new(
                        PostgresRuntimeErrorKind::HealthCheckFailed,
                    ));
                }
                PostgresHealth::Unavailable if Instant::now() >= deadline => {
                    let _ = self.stop(StopReason::DependencyUnavailable);
                    self.record_start_failure(
                        ExitCause::HealthFailed,
                        "postgres.startup_timed_out",
                    );
                    return Err(PostgresRuntimeError::new(
                        PostgresRuntimeErrorKind::StartupTimedOut,
                    ));
                }
                PostgresHealth::Unavailable => thread::sleep(HEALTH_POLL_INTERVAL),
            }
        }
    }

    pub fn health(&mut self) -> Result<PostgresHealth, PostgresRuntimeError> {
        if self.running.is_none() {
            return Ok(PostgresHealth::Unavailable);
        }
        if self.process_exited()? {
            self.record_unexpected_exit();
            return Ok(PostgresHealth::Unavailable);
        }
        let Some(port) = self.running.as_ref().map(|running| running.port) else {
            return Ok(PostgresHealth::Unavailable);
        };
        let health = probe_health(port, &self.credential);
        if self.process_exited()? {
            self.record_unexpected_exit();
            return Ok(PostgresHealth::Unavailable);
        }
        let health = health?;
        self.snapshot.health = match health {
            PostgresHealth::Healthy => {
                self.healthy_since.get_or_insert_with(Instant::now);
                ProcessHealth::Healthy
            }
            PostgresHealth::Unavailable | PostgresHealth::AuthenticationFailed => {
                self.healthy_since = None;
                ProcessHealth::Unhealthy
            }
        };
        Ok(health)
    }

    pub fn maintain(&mut self) -> Result<PostgresMaintenanceOutcome, PostgresRuntimeError> {
        if self.running.is_some() {
            let health = match self.health() {
                Ok(health) => health,
                Err(error) if error.kind() == PostgresRuntimeErrorKind::HealthCheckTimedOut => {
                    // health() already checked for an owned process exit after the probe.
                    self.healthy_since = None;
                    self.snapshot.health = ProcessHealth::Unhealthy;
                    return Ok(PostgresMaintenanceOutcome::NoAction);
                }
                Err(error) => return Err(error),
            };
            match health {
                PostgresHealth::Healthy => {
                    if self
                        .healthy_since
                        .is_some_and(|since| since.elapsed() >= STABLE_BUDGET_RESET)
                    {
                        self.clear_restart_budget();
                    }
                    return Ok(PostgresMaintenanceOutcome::NoAction);
                }
                PostgresHealth::AuthenticationFailed => {
                    let _ = self.stop(StopReason::DependencyUnavailable);
                    self.record_blocked("postgres.authentication_failed");
                    return Ok(PostgresMaintenanceOutcome::RestartExhausted);
                }
                PostgresHealth::Unavailable => {
                    return Ok(if self.snapshot.phase == ProcessPhase::RestartBackoff {
                        PostgresMaintenanceOutcome::RestartScheduled
                    } else if self.snapshot.phase == ProcessPhase::RestartExhausted {
                        PostgresMaintenanceOutcome::RestartExhausted
                    } else {
                        PostgresMaintenanceOutcome::NoAction
                    });
                }
            }
        }

        match self.snapshot.phase {
            ProcessPhase::RestartBackoff => {
                let Some(next_restart_at_ms) = self.snapshot.next_restart_at_ms else {
                    self.record_blocked("postgres.restart_state_invalid");
                    return Ok(PostgresMaintenanceOutcome::RestartExhausted);
                };
                if self.now_ms() < next_restart_at_ms {
                    return Ok(PostgresMaintenanceOutcome::RestartScheduled);
                }
                let attempts_before = self.restart_budget.attempts_in_window();
                match self.start_attempt(false) {
                    Ok(
                        PostgresStartOutcome::Started { port }
                        | PostgresStartOutcome::AlreadyRunning { port },
                    ) => Ok(PostgresMaintenanceOutcome::Restarted { port }),
                    Err(_error) => {
                        if self.snapshot.phase != ProcessPhase::RestartExhausted
                            && self.restart_budget.attempts_in_window() == attempts_before
                        {
                            self.record_start_failure(
                                ExitCause::SpawnFailed,
                                "postgres.restart_failed",
                            );
                        }
                        if self.snapshot.phase == ProcessPhase::RestartExhausted {
                            Ok(PostgresMaintenanceOutcome::RestartExhausted)
                        } else {
                            Ok(PostgresMaintenanceOutcome::RestartScheduled)
                        }
                    }
                }
            }
            ProcessPhase::RestartExhausted => Ok(PostgresMaintenanceOutcome::RestartExhausted),
            _ => Ok(PostgresMaintenanceOutcome::NoAction),
        }
    }

    pub fn stop(
        &mut self,
        reason: StopReason,
    ) -> Result<PostgresStopOutcome, PostgresRuntimeError> {
        let clear_restart_budget = reason != StopReason::DependencyUnavailable;
        if self.running.is_none() {
            self.set_stopped();
            if clear_restart_budget {
                self.clear_restart_budget();
            }
            return Ok(PostgresStopOutcome::AlreadyStopped);
        }
        self.snapshot.desired = DesiredProcessState::Stopped;
        self.snapshot.phase = ProcessPhase::Stopping;
        self.snapshot.health = ProcessHealth::NotApplicable;
        self.snapshot.stop_reason = Some(reason);
        if let Some(running) = self.running.as_ref() {
            running.generation.retire();
        }

        let mut command =
            hidden_command(path_for_process(&self.runtime_root.join("bin/pg_ctl.exe")));
        command
            .arg("-D")
            .arg(path_for_process(&self.cluster_root))
            .arg("stop")
            .arg("-m")
            .arg("fast")
            .arg("-w")
            .arg("-t")
            .arg(SHUTDOWN_TIMEOUT_SECONDS)
            .current_dir(path_for_process(&self.runtime_root.join("bin")))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let status = match command_status_with_timeout(command, SHUTDOWN_COMMAND_TIMEOUT) {
            Ok(status) => status,
            Err(error) => {
                let error = PostgresRuntimeError::io(
                    PostgresRuntimeErrorKind::ShutdownFailed,
                    error.into_io_error(),
                );
                self.force_reap_owned_process(
                    "postgres.shutdown_command_failed",
                    clear_restart_budget,
                );
                return Err(error);
            }
        };
        if !status.success() {
            let error = PostgresRuntimeError::process(
                PostgresRuntimeErrorKind::ShutdownFailed,
                status.code(),
            );
            self.force_reap_owned_process("postgres.shutdown_command_failed", clear_restart_budget);
            return Err(error);
        }

        let Some(running) = self.running.as_mut() else {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::ShutdownFailed,
            ));
        };
        if let Some(child) = running.child.as_mut() {
            child.wait().map_err(|error| {
                PostgresRuntimeError::io(PostgresRuntimeErrorKind::ShutdownFailed, error)
            })?;
        }
        self.running = None;
        self.snapshot.last_exit = Some(ExitObservation {
            cause: ExitCause::Clean,
            exit_code: None,
            observed_at_ms: self.now_ms(),
            diagnostic_code: None,
        });
        self.set_stopped();
        if clear_restart_budget {
            self.clear_restart_budget();
        }
        Ok(PostgresStopOutcome::Stopped)
    }

    fn force_reap_owned_process(&mut self, diagnostic_code: &str, clear_restart_budget: bool) {
        let Some(mut running) = self.running.take() else {
            return;
        };
        running.generation.retire();
        if let Some(mut child) = running.child.take() {
            terminate_and_reap(&mut child);
        }
        self.snapshot.last_exit = Some(ExitObservation {
            cause: ExitCause::Terminated,
            exit_code: None,
            observed_at_ms: self.now_ms(),
            diagnostic_code: Some(diagnostic_code.to_owned()),
        });
        self.set_stopped();
        if clear_restart_budget {
            self.clear_restart_budget();
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> &ManagedProcessSnapshot {
        &self.snapshot
    }

    #[must_use]
    pub fn port(&self) -> Option<u16> {
        self.running.as_ref().map(|running| running.port)
    }

    #[must_use]
    pub fn instance_generation(&self) -> Option<PostgresInstanceGeneration> {
        self.running.as_ref().filter(|running| running.generation.is_current())
            .map(|running| running.generation.clone())
    }

    /// Observes only the child owned by this manager. It deliberately does not run the
    /// external health probes used by `start`; callers may use a successful database
    /// connection as the hot-path health signal and fall back to `start` on failure.
    pub fn owned_process_is_running(&mut self) -> Result<bool, PostgresRuntimeError> {
        if self.running.is_none() {
            return Ok(false);
        }
        if self.process_exited()? {
            self.record_unexpected_exit();
            return Ok(false);
        }
        Ok(true)
    }

    pub fn database_catalog(&self) -> Result<PostgresDatabaseCatalog<'_>, PostgresRuntimeError> {
        let Some(port) = self.port() else {
            return Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::DatabaseProcessNotRunning,
            ));
        };
        Ok(PostgresDatabaseCatalog::new(
            &self.runtime_root,
            port,
            &self.credential,
        ))
    }

    pub fn status_summary(
        &self,
        sampler: Option<&mut PostgresResourceSampler>,
    ) -> PostgresRuntimeStatusSummary {
        let diagnostic_code = self
            .snapshot
            .last_exit
            .as_ref()
            .and_then(|exit| exit.diagnostic_code.clone());
        let authentication_blocked =
            diagnostic_code.as_deref() == Some("postgres.authentication_failed");
        let (state, suggested_action) = match self.snapshot.phase {
            ProcessPhase::Stopped => (RuntimeServiceState::Stopped, RuntimeSuggestedAction::None),
            ProcessPhase::Starting => (RuntimeServiceState::Starting, RuntimeSuggestedAction::Wait),
            ProcessPhase::Running if self.snapshot.health == ProcessHealth::Healthy => {
                (RuntimeServiceState::Healthy, RuntimeSuggestedAction::None)
            }
            ProcessPhase::Running => (RuntimeServiceState::Degraded, RuntimeSuggestedAction::Retry),
            ProcessPhase::Stopping => (RuntimeServiceState::Stopping, RuntimeSuggestedAction::Wait),
            ProcessPhase::RestartBackoff => (
                RuntimeServiceState::RestartScheduled,
                RuntimeSuggestedAction::Wait,
            ),
            ProcessPhase::RestartExhausted if authentication_blocked => (
                RuntimeServiceState::Blocked,
                RuntimeSuggestedAction::RestartApplication,
            ),
            ProcessPhase::RestartExhausted => (
                RuntimeServiceState::RestartExhausted,
                RuntimeSuggestedAction::Retry,
            ),
        };
        let resources = match (self.snapshot.operating_system_pid, sampler) {
            (Some(process_id), Some(sampler)) => sampler.sample(process_id).ok(),
            _ => None,
        };
        PostgresRuntimeStatusSummary {
            state,
            loopback_port: self.port(),
            restart_attempts_in_window: self.snapshot.restart_attempts_in_window,
            restart_in_ms: self
                .snapshot
                .next_restart_at_ms
                .map(|next| next.saturating_sub(self.now_ms())),
            diagnostic_code,
            suggested_action,
            resources,
        }
    }

    fn process_exited(&mut self) -> Result<bool, PostgresRuntimeError> {
        let Some(running) = self.running.as_mut() else {
            return Ok(true);
        };
        match running.child.as_mut() {
            Some(child) => child
                .try_wait()
                .map(|status| status.is_some())
                .map_err(|error| {
                    PostgresRuntimeError::io(PostgresRuntimeErrorKind::HealthCheckFailed, error)
                }),
            None => Ok(read_postmaster_identity(&self.cluster_root) != running.adopted_identity),
        }
    }

    fn record_unexpected_exit(&mut self) {
        let exit_code = self
            .running
            .as_mut()
            .and_then(|running| running.child.as_mut())
            .and_then(|child| child.try_wait().ok().flatten())
            .and_then(|status| status.code());
        self.schedule_failure(
            if exit_code.is_some() {
                ExitCause::ExitCode
            } else {
                ExitCause::Lost
            },
            exit_code,
            "postgres.process_exited",
        );
    }

    fn record_start_failure(&mut self, cause: ExitCause, diagnostic_code: &str) {
        self.schedule_failure(cause, None, diagnostic_code);
    }

    fn schedule_failure(
        &mut self,
        cause: ExitCause,
        exit_code: Option<i32>,
        diagnostic_code: &str,
    ) {
        self.running = None;
        self.healthy_since = None;
        self.snapshot.desired = DesiredProcessState::Running;
        self.snapshot.health = ProcessHealth::NotApplicable;
        self.snapshot.operating_system_pid = None;
        self.snapshot.stop_reason = None;
        self.snapshot.last_exit = Some(ExitObservation {
            cause,
            exit_code,
            observed_at_ms: self.now_ms(),
            diagnostic_code: Some(diagnostic_code.to_owned()),
        });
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
    }

    fn record_blocked(&mut self, diagnostic_code: &str) {
        self.running = None;
        self.healthy_since = None;
        self.snapshot.desired = DesiredProcessState::Running;
        self.snapshot.phase = ProcessPhase::RestartExhausted;
        self.snapshot.health = ProcessHealth::NotApplicable;
        self.snapshot.operating_system_pid = None;
        self.snapshot.next_restart_at_ms = None;
        self.snapshot.stop_reason = None;
        self.snapshot.last_exit = Some(ExitObservation {
            cause: ExitCause::HealthFailed,
            exit_code: None,
            observed_at_ms: self.now_ms(),
            diagnostic_code: Some(diagnostic_code.to_owned()),
        });
    }

    fn clear_restart_budget(&mut self) {
        self.restart_budget.clear();
        self.snapshot.restart_attempts_in_window = 0;
        self.snapshot.next_restart_at_ms = None;
    }

    fn set_stopped(&mut self) {
        self.running = None;
        self.snapshot.desired = DesiredProcessState::Stopped;
        self.snapshot.phase = ProcessPhase::Stopped;
        self.snapshot.health = ProcessHealth::NotApplicable;
        self.snapshot.operating_system_pid = None;
        self.snapshot.stop_reason = None;
        self.snapshot.next_restart_at_ms = None;
        self.healthy_since = None;
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.clock_origin.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

impl ProcessSupervisorPort for PostgresProcessManager {
    type Error = PostgresRuntimeError;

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

impl PostgresProcessManager {
    fn require_process_id(
        &self,
        process_id: &ManagedProcessId,
    ) -> Result<(), PostgresRuntimeError> {
        if process_id == &self.snapshot.process_id {
            Ok(())
        } else {
            Err(PostgresRuntimeError::new(
                PostgresRuntimeErrorKind::ProcessIdMismatch,
            ))
        }
    }
}

impl Drop for PostgresProcessManager {
    fn drop(&mut self) {
        if self.running.is_some() {
            let _ = self.stop(StopReason::ApplicationShutdown);
        }
    }
}

fn reserve_loopback_port() -> Result<u16, PostgresRuntimeError> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|error| {
        PostgresRuntimeError::io(PostgresRuntimeErrorKind::PortUnavailable, error)
    })?;
    listener
        .local_addr()
        .map(|address| address.port())
        .map_err(|error| PostgresRuntimeError::io(PostgresRuntimeErrorKind::PortUnavailable, error))
}

fn probe_health(
    port: u16,
    credential: &BootstrapCredential,
) -> Result<PostgresHealth, PostgresRuntimeError> {
    // Synchronous callers may already be inside a host runtime. Use a scoped
    // runtime so expiry drops the connection and no detached probe lingers.
    thread::scope(|scope| {
        thread::Builder::new()
            .name("yichen-postgres-health".to_owned())
            .spawn_scoped(scope, || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| {
                        PostgresRuntimeError::io(PostgresRuntimeErrorKind::HealthCheckFailed, error)
                    })?;
                runtime.block_on(async {
                    tokio::time::timeout(
                        HEALTH_PROBE_TIMEOUT,
                        probe_health_connection(port, credential),
                    )
                    .await
                    .map_err(|_| {
                        PostgresRuntimeError::new(PostgresRuntimeErrorKind::HealthCheckTimedOut)
                    })
                })
            })
            .map_err(|error| {
                PostgresRuntimeError::io(PostgresRuntimeErrorKind::HealthCheckFailed, error)
            })?
            .join()
            .map_err(|_| PostgresRuntimeError::new(PostgresRuntimeErrorKind::HealthCheckFailed))?
    })
}

async fn probe_health_connection(port: u16, credential: &BootstrapCredential) -> PostgresHealth {
    let mut config = Config::new();
    config
        .host("127.0.0.1")
        .port(port)
        .user(credential.username())
        .password(credential.expose_secret())
        .dbname("postgres")
        .ssl_mode(SslMode::Disable);
    let (client, connection) = match config.connect(NoTls).await {
        Ok(connection) => connection,
        Err(error) => {
            return match error.code() {
                Some(code)
                    if *code == SqlState::INVALID_PASSWORD
                        || *code == SqlState::INVALID_AUTHORIZATION_SPECIFICATION =>
                {
                    PostgresHealth::AuthenticationFailed
                }
                _ => PostgresHealth::Unavailable,
            };
        }
    };
    let connection = tokio::spawn(connection);
    let query = client.query_one("SELECT 1", &[]).await;
    connection.abort();
    match query {
        Ok(row) if matches!(row.try_get::<_, i32>(0), Ok(1)) => PostgresHealth::Healthy,
        _ => PostgresHealth::Unavailable,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PostmasterIdentity {
    pid: u32,
    start_time: u64,
    port: u16,
}

fn read_postmaster_identity(cluster_root: &Path) -> Option<PostmasterIdentity> {
    let path = cluster_root.join("postmaster.pid");
    let content = std::fs::read_to_string(path).ok()?;
    let mut lines = content.lines();
    let pid = lines.next()?.trim().parse::<u32>().ok()?;
    // postmaster.pid layout: pid, data directory, start time, port, socket dir...
    let start_time = lines.nth(1)?.trim().parse::<u64>().ok()?;
    let port = lines.next()?.trim().parse::<u16>().ok()?;
    Some(PostmasterIdentity { pid, start_time, port })
}

fn terminate_and_reap(child: &mut Child) {
    if child.try_wait().ok().flatten().is_none() {
        let _ = child.kill();
    }
    let _ = child.wait();
}

fn validate_clean_absolute_path(path: &Path) -> Result<(), PostgresRuntimeError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|component| component == Component::ParentDir)
    {
        return Err(PostgresRuntimeError::new(
            PostgresRuntimeErrorKind::ClusterPathInvalid,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_starts_in_valid_stopped_state() {
        let root = std::env::temp_dir();
        let credential = BootstrapCredential::from_secret("a".repeat(64)).expect("credential");
        let mut manager =
            PostgresProcessManager::new(&root, root.join("cluster"), credential).expect("manager");

        assert!(manager.snapshot().validate().is_ok());
        assert_eq!(manager.snapshot().phase, ProcessPhase::Stopped);
        assert_eq!(manager.port(), None);
        assert!(
            !manager
                .owned_process_is_running()
                .expect("stopped child observation")
        );
        assert!(manager.status_summary(None).validate().is_ok());
    }

    #[test]
    fn supervisor_port_rejects_other_process_ids() {
        let root = std::env::temp_dir();
        let credential = BootstrapCredential::from_secret("a".repeat(64)).expect("credential");
        let mut manager =
            PostgresProcessManager::new(&root, root.join("cluster"), credential).expect("manager");
        let other = ManagedProcessId::new("runtime.beichen").expect("other ID");

        let error = ProcessSupervisorPort::request_start(&mut manager, &other)
            .expect_err("wrong ID must fail");
        assert_eq!(error.kind(), PostgresRuntimeErrorKind::ProcessIdMismatch);
    }

    #[test]
    fn shutdown_failure_reaps_only_the_owned_postgres_child() {
        let root =
            std::env::temp_dir().join(format!("yichen-postgres-stop-reap-{}", std::process::id()));
        let credential = BootstrapCredential::from_secret("a".repeat(64)).expect("credential");
        let mut manager =
            PostgresProcessManager::new(&root, root.join("cluster"), credential).expect("manager");
        let child = long_running_test_child();
        manager.running = Some(RunningPostgres::owned(child, 1));

        let error = manager
            .stop(StopReason::ApplicationShutdown)
            .expect_err("missing pg_ctl must fail graceful shutdown");

        assert_eq!(error.kind(), PostgresRuntimeErrorKind::ShutdownFailed);
        assert!(manager.running.is_none());
        assert_eq!(manager.snapshot.phase, ProcessPhase::Stopped);
        assert_eq!(
            manager.snapshot.last_exit.as_ref().map(|exit| exit.cause),
            Some(ExitCause::Terminated)
        );
        assert!(manager.snapshot.validate().is_ok());
    }

    #[test]
    fn dependency_cleanup_preserves_restart_budget_when_shutdown_fails() {
        let root = std::env::temp_dir().join(format!(
            "yichen-postgres-stop-budget-{}",
            std::process::id()
        ));
        let credential = BootstrapCredential::from_secret("a".repeat(64)).expect("credential");
        let mut manager =
            PostgresProcessManager::new(&root, root.join("cluster"), credential).expect("manager");
        manager.record_start_failure(ExitCause::SpawnFailed, "postgres.test_failure");
        let attempts_before = manager.restart_budget.attempts_in_window();
        let child = long_running_test_child();
        manager.running = Some(RunningPostgres::owned(child, 1));

        let error = manager
            .stop(StopReason::DependencyUnavailable)
            .expect_err("missing pg_ctl must fail dependency cleanup");

        assert_eq!(error.kind(), PostgresRuntimeErrorKind::ShutdownFailed);
        assert_eq!(manager.restart_budget.attempts_in_window(), attempts_before);
        assert_eq!(
            usize::try_from(manager.snapshot.restart_attempts_in_window)
                .expect("snapshot restart count"),
            attempts_before
        );
    }

    #[test]
    fn terminate_and_reap_waits_for_the_owned_child() {
        let mut child = long_running_test_child();

        terminate_and_reap(&mut child);

        assert!(child.try_wait().expect("observe reaped child").is_some());
    }

    fn starting_test_manager(name: &str) -> PostgresProcessManager {
        starting_test_manager_with_child(name, long_running_test_child())
    }

    fn starting_test_manager_with_child(name: &str, child: Child) -> PostgresProcessManager {
        let root = std::env::temp_dir().join(format!(
            "yichen-postgres-start-{name}-{}",
            std::process::id()
        ));
        let credential = BootstrapCredential::from_secret("a".repeat(64)).expect("credential");
        let mut manager =
            PostgresProcessManager::new(&root, root.join("cluster"), credential).expect("manager");
        manager.snapshot.desired = DesiredProcessState::Running;
        manager.snapshot.phase = ProcessPhase::Starting;
        manager.snapshot.health = ProcessHealth::Pending;
        manager.snapshot.operating_system_pid = Some(child.id());
        manager.running = Some(RunningPostgres::owned(child, 1));
        manager
    }

    #[test]
    fn startup_probe_timeout_retries_the_same_owned_child() {
        let wait_fixture = OwnedWaitFixture::new();
        let mut manager =
            starting_test_manager_with_child("transient", wait_fixture.start_ready_child());
        let process_id = manager.snapshot.operating_system_pid;
        let mut probes = 0;
        let result =
            manager.wait_for_startup(1, Instant::now() + Duration::from_secs(5), |_, _| {
                probes += 1;
                if probes == 1 {
                    Err(PostgresRuntimeError::new(
                        PostgresRuntimeErrorKind::HealthCheckTimedOut,
                    ))
                } else {
                    Ok(PostgresHealth::Healthy)
                }
            });
        eprintln!(
            "postgres_startup_timeout_fixture helper=owned_rust_wait pid={process_id:?} probes={probes} outcome={result:?} snapshot={:?}",
            manager.snapshot()
        );
        assert_eq!(
            result.expect("later probe succeeds"),
            PostgresStartOutcome::Started { port: 1 }
        );
        assert_eq!(probes, 2);
        assert_eq!(manager.snapshot.operating_system_pid, process_id);
        assert_eq!(manager.snapshot.phase, ProcessPhase::Running);
        assert_eq!(manager.snapshot.restart_attempts_in_window, 0);
        assert!(
            manager
                .owned_process_is_running()
                .expect("same child is alive")
        );
        assert!(manager.snapshot.validate().is_ok());
        manager.force_reap_owned_process("postgres.test_cleanup", true);
    }

    static WAIT_CHILD_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    struct OwnedWaitFixture(std::path::PathBuf);

    impl OwnedWaitFixture {
        fn new() -> Self {
            let base = std::env::temp_dir()
                .canonicalize()
                .expect("canonical test TEMP");
            let root = base.join(format!(
                "yichen-startup-owned-wait-{}-{}",
                std::process::id(),
                WAIT_CHILD_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            std::fs::create_dir(&root).expect("create fresh owned wait fixture");
            let root = root.canonicalize().expect("canonical owned wait fixture");
            assert_eq!(root.parent(), Some(base.as_path()));
            Self(root)
        }

        fn start_ready_child(&self) -> Child {
            let mut command = hidden_command(std::env::current_exe().expect("exact unit harness"));
            command
                .args([
                    "--exact",
                    "process::tests::owned_startup_wait_child",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env("YICHEN_POSTGRES_UNIT_WAIT_ROOT", &self.0)
                .stdin(Stdio::null())
                .stdout(Stdio::from(
                    std::fs::File::create(self.0.join("helper.stdout")).expect("helper stdout"),
                ))
                .stderr(Stdio::from(
                    std::fs::File::create(self.0.join("helper.stderr")).expect("helper stderr"),
                ));
            let mut child = command.spawn().expect("spawn exact owned Rust wait child");
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let observed = child.try_wait();
                if !matches!(observed, Ok(None)) {
                    let terminated = child.kill();
                    let reaped = child.wait();
                    panic!(
                        "owned Rust wait helper exited before readiness: observed={observed:?}; terminate={terminated:?}; reap={reaped:?}; stderr={:?}",
                        std::fs::read_to_string(self.0.join("helper.stderr"))
                    );
                }
                if let Ok(ready) = std::fs::read_to_string(self.0.join("ready.pid")) {
                    if ready.trim().parse::<u32>().ok() == Some(child.id()) {
                        eprintln!(
                            "postgres_startup_timeout_fixture_ready root={} pid={} alive=true helper=owned_rust_wait",
                            self.0.display(),
                            child.id()
                        );
                        return Child::from_std(child);
                    }
                    let terminated = child.kill();
                    let reaped = child.wait();
                    panic!(
                        "owned Rust wait helper readiness PID changed: terminate={terminated:?}; reap={reaped:?}"
                    );
                }
                if Instant::now() >= deadline {
                    let terminated = child.kill();
                    let reaped = child.wait();
                    panic!(
                        "owned Rust wait helper readiness timed out: terminate={terminated:?}; reap={reaped:?}; stderr={:?}",
                        std::fs::read_to_string(self.0.join("helper.stderr"))
                    );
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
    }

    impl Drop for OwnedWaitFixture {
        fn drop(&mut self) {
            let result = std::fs::remove_dir_all(&self.0);
            eprintln!(
                "postgres_startup_timeout_fixture_cleanup root={} result={result:?}",
                self.0.display()
            );
            if !std::thread::panicking() {
                result.expect("remove only the exact owned wait fixture");
            }
        }
    }

    #[test]
    #[ignore = "exact owned wait child; launched only by its parent fixture"]
    fn owned_startup_wait_child() {
        let root = std::path::PathBuf::from(
            std::env::var_os("YICHEN_POSTGRES_UNIT_WAIT_ROOT").expect("owned wait fixture root"),
        )
        .canonicalize()
        .expect("canonical owned wait fixture root");
        let staging = root.join("ready.tmp");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)
            .expect("fresh owned wait readiness");
        use std::io::Write;
        writeln!(&mut file, "{}", std::process::id()).expect("write owned wait PID");
        drop(file);
        std::fs::rename(staging, root.join("ready.pid")).expect("publish complete owned wait PID");
        thread::sleep(Duration::from_secs(30));
    }

    #[test]
    fn startup_probe_timeout_exhausts_the_total_window_and_reaps_owned_child() {
        let mut manager = starting_test_manager("deadline");
        let error = manager
            .wait_for_startup(1, Instant::now(), |_, _| {
                Err(PostgresRuntimeError::new(
                    PostgresRuntimeErrorKind::HealthCheckTimedOut,
                ))
            })
            .expect_err("expired startup window must fail");
        assert_eq!(error.kind(), PostgresRuntimeErrorKind::StartupTimedOut);
        assert!(manager.running.is_none());
        assert_eq!(manager.snapshot.operating_system_pid, None);
        assert_eq!(manager.snapshot.phase, ProcessPhase::RestartBackoff);
        assert_eq!(manager.snapshot.restart_attempts_in_window, 1);
        assert!(manager.snapshot.validate().is_ok());
    }

    #[test]
    fn startup_probe_authentication_failure_remains_blocked_without_retry() {
        let mut manager = starting_test_manager("authentication");
        let mut probes = 0;
        let error = manager
            .wait_for_startup(1, Instant::now() + Duration::from_secs(5), |_, _| {
                probes += 1;
                Ok(PostgresHealth::AuthenticationFailed)
            })
            .expect_err("authentication failure must remain blocked");
        assert_eq!(error.kind(), PostgresRuntimeErrorKind::HealthCheckFailed);
        assert_eq!(probes, 1);
        assert!(manager.running.is_none());
        assert_eq!(manager.snapshot.phase, ProcessPhase::RestartExhausted);
        assert_eq!(manager.snapshot.restart_attempts_in_window, 0);
        assert!(manager.snapshot.validate().is_ok());
    }

    #[test]
    fn startup_probe_process_exit_after_readiness_enters_restart_budget() {
        let wait_fixture = OwnedWaitFixture::new();
        let child = wait_fixture.start_ready_child();
        let mut manager = starting_test_manager_with_child("exits-during-probe", child);
        let generation = manager.instance_generation().unwrap();
        let error = manager
            .wait_for_startup(1, Instant::now() + Duration::from_secs(5), |manager, _| {
                let child = manager.running.as_mut().unwrap().child.as_mut().unwrap();
                child.kill().expect("terminate exact owned fixture child");
                child.wait().expect("observe fixture exit before SQL returns");
                // On the old two-command probe a failed SQL command after readiness
                // was interpreted as authentication failure regardless of its cause.
                Ok(PostgresHealth::AuthenticationFailed)
            })
            .expect_err("exited child is not a healthy startup");
        assert_eq!(error.kind(), PostgresRuntimeErrorKind::StartupFailed);
        assert!(manager.running.is_none());
        assert!(!generation.is_current());
        assert_eq!(manager.snapshot.phase, ProcessPhase::RestartBackoff);
        assert_eq!(manager.snapshot.restart_attempts_in_window, 1);
        assert_eq!(
            manager.snapshot.last_exit.as_ref().unwrap().diagnostic_code.as_deref(),
            Some("postgres.process_exited")
        );
    }

    #[test]
    fn health_probe_bounds_the_postgres_handshake_not_only_tcp_connect() {
        // A reachable endpoint that does not answer the startup packet must
        // not be considered authenticated or allowed to hold the probe open.
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fixture");
        let port = listener.local_addr().unwrap().port();
        let credential = BootstrapCredential::from_secret("a".repeat(64)).expect("credential");
        let started = Instant::now();
        let error = probe_health(port, &credential).expect_err("handshake does not complete");
        assert_eq!(error.kind(), PostgresRuntimeErrorKind::HealthCheckTimedOut);
        assert!(started.elapsed() < HEALTH_PROBE_TIMEOUT + Duration::from_secs(3));
    }

    #[test]
    fn startup_probe_io_failure_remains_terminal_for_the_attempt() {
        let mut manager = starting_test_manager("io");
        let mut probes = 0;
        let error = manager
            .wait_for_startup(1, Instant::now() + Duration::from_secs(5), |_, _| {
                probes += 1;
                Err(PostgresRuntimeError::io(
                    PostgresRuntimeErrorKind::HealthCheckFailed,
                    std::io::Error::from(std::io::ErrorKind::PermissionDenied),
                ))
            })
            .expect_err("IO failure must not retry as a timeout");
        assert_eq!(error.kind(), PostgresRuntimeErrorKind::HealthCheckFailed);
        assert_eq!(error.io_kind(), Some(std::io::ErrorKind::PermissionDenied));
        assert_eq!(probes, 1);
        assert!(manager.running.is_none());
        assert_eq!(manager.snapshot.phase, ProcessPhase::RestartBackoff);
        assert_eq!(manager.snapshot.restart_attempts_in_window, 1);
        assert!(manager.snapshot.validate().is_ok());
    }

    fn long_running_test_child() -> Child {
        #[cfg(windows)]
        let mut command = {
            let mut command = hidden_command("ping.exe");
            command.args(["-n", "30", "127.0.0.1"]);
            command
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut command = hidden_command("sleep");
            command.arg("30");
            command
        };
        yichen_postgres_win_spawn::Child::from_std(
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn long-running test child"),
        )
    }
}
