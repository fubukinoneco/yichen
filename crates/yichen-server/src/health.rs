use std::error::Error;
use std::fmt;
use std::sync::Mutex;

use postgres::Client;
use yichen_contracts::{
    SERVER_HEALTH_MAX_RECOVERY_ATTEMPTS, SERVER_HEALTH_SCHEMA_VERSION, ServerHealthSnapshot,
    ServerHealthWarningCounts, ServerOperationalHealthState, ServerRecoveryTarget,
    ServerSubsystemHealthState,
};
use yichen_postgres_runtime::MigrationSet;

use crate::monitor::{ServerMonitorWarning, ServerMonitorWarningKind};
use crate::store::server_migration_set;

const SERVER_MIGRATION_MODULE: &str = "yichen.server";
const RECOVERY_FAILURE_THRESHOLD: u8 = 2;
const RECOVERY_ATTEMPT_TIMEOUT_MS: u64 = 12_000;
const RECOVERY_INITIAL_BACKOFF_MS: u64 = 500;
const RECOVERY_MAX_BACKOFF_MS: u64 = 5_000;
const HEALTHY_OBSERVATIONS_TO_RESET_BUDGET: u8 = 2;

const REQUIRED_SERVER_TABLES: &[&str] = &[
    "yichen_server.workspaces",
    "yichen_server.owners",
    "yichen_server.registration_entry_secrets",
    "yichen_server.registration_applications",
    "yichen_server.registration_security_events",
    "yichen_server.policy_state",
    "yichen_server.registration_policy",
    "yichen_server.registration_fields",
    "yichen_server.registration_application_answers",
    "yichen_server.server_roles",
    "yichen_server.user_groups",
    "yichen_server.members",
    "yichen_server.member_devices",
    "yichen_server.member_cards",
    "yichen_server.member_device_interactions",
    "yichen_server.member_group_memberships",
    "yichen_server.short_sessions",
    "yichen_server.session_capabilities",
    "yichen_server.visibility_rules",
    "yichen_server.published_services",
    "yichen_server.workspace_content_exports",
    "yichen_server.remote_capability_replays",
    "yichen_server.forum_settings",
    "yichen_server.forum_boards",
    "yichen_server.forum_tags",
    "yichen_server.forum_threads",
    "yichen_server.forum_thread_tags",
    "yichen_server.forum_posts",
    "yichen_server.forum_trash",
    "yichen_server.conversation_settings",
    "yichen_server.conversation_workspace_sequences",
    "yichen_server.conversation_threads",
    "yichen_server.conversation_messages",
    "yichen_server.conversation_read_cursors",
    "yichen_server.conversation_presence",
    "yichen_server.pixel_room_documents",
    "yichen_server.pixel_room_furniture_instances",
    "yichen_server.pixel_room_furniture_contents",
    "yichen_server.pixel_room_content_read_receipts",
    "yichen_server.pixel_room_member_presence",
    "yichen_server.pixel_room_system_presence",
    "yichen_server.pixel_room_workspace_sequences",
    "yichen_server.pixel_room_assets",
    "yichen_server.pixel_room_asset_uploads",
    "yichen_server.pixel_room_asset_upload_chunks",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerDatabaseSelfCheckState {
    Healthy,
    MigrationMismatch,
    CoreRecordInvalid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerDatabaseSelfCheckReport {
    pub state: ServerDatabaseSelfCheckState,
    pub migration_current_version: u32,
    pub migration_target_version: u32,
    pub policy_generation: Option<u64>,
    pub content_export_count: u64,
    pub diagnostic_code: Option<&'static str>,
}

impl ServerDatabaseSelfCheckReport {
    #[must_use]
    pub const fn subsystem_state(&self) -> ServerSubsystemHealthState {
        match self.state {
            ServerDatabaseSelfCheckState::Healthy => ServerSubsystemHealthState::Healthy,
            ServerDatabaseSelfCheckState::MigrationMismatch
            | ServerDatabaseSelfCheckState::CoreRecordInvalid => {
                ServerSubsystemHealthState::Invalid
            }
        }
    }
}

pub struct PostgresServerSelfCheckStore {
    client: Mutex<Client>,
}

impl PostgresServerSelfCheckStore {
    #[must_use]
    pub const fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn into_client(self) -> Result<Client, ServerHealthError> {
        self.client
            .into_inner()
            .map_err(|_| ServerHealthError::unavailable())
    }

    /// Performs a read-only consistency check. It never creates, deletes, or repairs records.
    pub fn run(
        &self,
        workspace_id: &str,
    ) -> Result<ServerDatabaseSelfCheckReport, ServerHealthError> {
        validate_workspace_id(workspace_id)?;
        let migration_set = server_migration_set().map_err(|_| ServerHealthError::invalid())?;
        let target_version = migration_target_version(&migration_set)?;

        let mut client = self
            .client
            .lock()
            .map_err(|_| ServerHealthError::unavailable())?;
        let mut transaction = client
            .transaction()
            .map_err(|_| ServerHealthError::database())?;
        transaction
            .batch_execute(
                "SET TRANSACTION READ ONLY; \
                 SET LOCAL statement_timeout = '3s'; \
                 SET LOCAL lock_timeout = '1s'; \
                 SET LOCAL idle_in_transaction_session_timeout = '5s';",
            )
            .map_err(|_| ServerHealthError::database())?;

        let registry_exists = transaction
            .query_one(
                "SELECT to_regclass('yichen_runtime.schema_migrations') IS NOT NULL",
                &[],
            )
            .map_err(|_| ServerHealthError::database())?
            .get::<_, bool>(0);
        if !registry_exists {
            return Ok(invalid_database_report(
                ServerDatabaseSelfCheckState::MigrationMismatch,
                0,
                target_version,
                "server.migration_registry_missing",
            ));
        }

        let applied = transaction
            .query(
                "SELECT version, checksum
                 FROM yichen_runtime.schema_migrations
                 WHERE module_name = $1
                 ORDER BY version",
                &[&SERVER_MIGRATION_MODULE],
            )
            .map_err(|_| ServerHealthError::database())?;
        let current_version = applied
            .last()
            .and_then(|row| u32::try_from(row.get::<_, i32>(0)).ok())
            .unwrap_or(0);
        let migration_matches = applied.len() == migration_set.migrations().len()
            && applied
                .iter()
                .zip(migration_set.migrations())
                .all(|(row, expected)| {
                    u32::try_from(row.get::<_, i32>(0)).ok() == Some(expected.version())
                        && row.get::<_, String>(1) == expected.checksum()
                });
        if !migration_matches {
            return Ok(invalid_database_report(
                ServerDatabaseSelfCheckState::MigrationMismatch,
                current_version,
                target_version,
                "server.migration_mismatch",
            ));
        }

        for table in REQUIRED_SERVER_TABLES {
            let exists = transaction
                .query_one("SELECT to_regclass($1) IS NOT NULL", &[table])
                .map_err(|_| ServerHealthError::database())?
                .get::<_, bool>(0);
            if !exists {
                return Ok(invalid_database_report(
                    ServerDatabaseSelfCheckState::CoreRecordInvalid,
                    current_version,
                    target_version,
                    "server.required_table_missing",
                ));
            }
        }

        let core = transaction
            .query_opt(
                "SELECT w.state,
                        EXISTS (
                            SELECT 1 FROM yichen_server.owners o
                            WHERE o.workspace_id = w.workspace_id
                              AND char_length(o.person_id) = 64
                              AND char_length(o.device_id) = 32
                        ) AS owner_valid,
                        p.policy_generation,
                        r.revision,
                        (
                            SELECT count(*) FROM yichen_server.server_roles role
                            WHERE role.workspace_id = w.workspace_id
                              AND role.system_role
                              AND role.role_id IN (
                                  'core_administrator', 'administrator', 'member'
                              )
                        ) AS system_role_count,
                        EXISTS (
                            SELECT 1 FROM yichen_server.forum_settings forum
                            WHERE forum.workspace_id = w.workspace_id
                        ) AS forum_settings_present
                 FROM yichen_server.workspaces w
                 LEFT JOIN yichen_server.policy_state p
                   ON p.workspace_id = w.workspace_id
                 LEFT JOIN yichen_server.registration_policy r
                   ON r.workspace_id = w.workspace_id
                 WHERE w.workspace_id = $1",
                &[&workspace_id],
            )
            .map_err(|_| ServerHealthError::database())?;
        let Some(core) = core else {
            return Ok(invalid_database_report(
                ServerDatabaseSelfCheckState::CoreRecordInvalid,
                current_version,
                target_version,
                "server.workspace_record_missing",
            ));
        };
        let state = core.get::<_, String>(0);
        let owner_valid = core.get::<_, bool>(1);
        let policy_generation = core
            .get::<_, Option<i64>>(2)
            .and_then(|value| u64::try_from(value).ok())
            .filter(|value| *value > 0);
        let registration_revision = core
            .get::<_, Option<i64>>(3)
            .and_then(|value| u64::try_from(value).ok())
            .filter(|value| *value > 0);
        let system_role_count = core.get::<_, i64>(4);
        let forum_settings_present = core.get::<_, bool>(5);
        if state != "active"
            || !owner_valid
            || policy_generation.is_none()
            || registration_revision.is_none()
            || system_role_count < 3
            || !forum_settings_present
        {
            return Ok(ServerDatabaseSelfCheckReport {
                state: ServerDatabaseSelfCheckState::CoreRecordInvalid,
                migration_current_version: current_version,
                migration_target_version: target_version,
                policy_generation,
                content_export_count: 0,
                diagnostic_code: Some("server.core_record_invalid"),
            });
        }

        let content_export_count = transaction
            .query_one(
                "SELECT count(*) FROM yichen_server.workspace_content_exports
                 WHERE workspace_id = $1",
                &[&workspace_id],
            )
            .map_err(|_| ServerHealthError::database())?
            .get::<_, i64>(0);
        let content_export_count =
            u64::try_from(content_export_count).map_err(|_| ServerHealthError::corrupt())?;
        transaction
            .commit()
            .map_err(|_| ServerHealthError::database())?;
        Ok(ServerDatabaseSelfCheckReport {
            state: ServerDatabaseSelfCheckState::Healthy,
            migration_current_version: current_version,
            migration_target_version: target_version,
            policy_generation,
            content_export_count,
            diagnostic_code: None,
        })
    }
}

pub fn server_health_migration_target_version() -> Result<u32, ServerHealthError> {
    let migration_set = server_migration_set().map_err(|_| ServerHealthError::invalid())?;
    migration_target_version(&migration_set)
}

fn migration_target_version(migration_set: &MigrationSet) -> Result<u32, ServerHealthError> {
    let target = migration_set
        .migrations()
        .last()
        .map_or(0, yichen_postgres_runtime::MigrationDefinition::version);
    if target == 0 {
        Err(ServerHealthError::invalid())
    } else {
        Ok(target)
    }
}

fn invalid_database_report(
    state: ServerDatabaseSelfCheckState,
    current_version: u32,
    target_version: u32,
    diagnostic_code: &'static str,
) -> ServerDatabaseSelfCheckReport {
    ServerDatabaseSelfCheckReport {
        state,
        migration_current_version: current_version,
        migration_target_version: target_version,
        policy_generation: None,
        content_export_count: 0,
        diagnostic_code: Some(diagnostic_code),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerHealthObservation {
    pub database_state: ServerSubsystemHealthState,
    pub listener_state: ServerSubsystemHealthState,
    pub warning_counts: ServerHealthWarningCounts,
    pub migration_current_version: Option<u32>,
    pub migration_target_version: u32,
    pub policy_generation: Option<u64>,
    pub diagnostic_code: Option<String>,
}

impl ServerHealthObservation {
    #[must_use]
    pub fn from_database_report(
        report: &ServerDatabaseSelfCheckReport,
        listener_expected: bool,
        listener_healthy: bool,
    ) -> Self {
        Self {
            database_state: report.subsystem_state(),
            listener_state: listener_state(listener_expected, listener_healthy),
            warning_counts: ServerHealthWarningCounts::default(),
            migration_current_version: Some(report.migration_current_version),
            migration_target_version: report.migration_target_version,
            policy_generation: report.policy_generation,
            diagnostic_code: report.diagnostic_code.map(str::to_owned).or_else(|| {
                (listener_expected && !listener_healthy)
                    .then(|| "server.listener_unavailable".to_owned())
            }),
        }
    }

    #[must_use]
    pub fn database_unavailable(
        migration_target_version: u32,
        listener_expected: bool,
        listener_healthy: bool,
        diagnostic_code: &'static str,
    ) -> Self {
        Self {
            database_state: ServerSubsystemHealthState::Unavailable,
            listener_state: listener_state(listener_expected, listener_healthy),
            warning_counts: ServerHealthWarningCounts::default(),
            migration_current_version: None,
            migration_target_version,
            policy_generation: None,
            diagnostic_code: Some(diagnostic_code.to_owned()),
        }
    }

    #[must_use]
    pub fn database_invalid(
        migration_target_version: u32,
        migration_current_version: Option<u32>,
        listener_expected: bool,
        listener_healthy: bool,
        diagnostic_code: &'static str,
    ) -> Self {
        Self {
            database_state: ServerSubsystemHealthState::Invalid,
            listener_state: listener_state(listener_expected, listener_healthy),
            warning_counts: ServerHealthWarningCounts::default(),
            migration_current_version,
            migration_target_version,
            policy_generation: None,
            diagnostic_code: Some(diagnostic_code.to_owned()),
        }
    }

    fn validate(&self) -> Result<(), ServerHealthError> {
        let snapshot = ServerHealthSnapshot {
            schema_version: SERVER_HEALTH_SCHEMA_VERSION,
            state: ServerOperationalHealthState::Degraded,
            database_state: self.database_state,
            listener_state: self.listener_state,
            warning_counts: self.warning_counts,
            migration_current_version: self.migration_current_version,
            migration_target_version: self.migration_target_version,
            policy_generation: self.policy_generation,
            diagnostic_code: self.diagnostic_code.clone(),
            recovery_target: None,
            recovery_attempts: 0,
            next_retry_at_unix_ms: None,
            checked_at_unix_ms: 1,
            last_healthy_at_unix_ms: None,
        };
        snapshot
            .validate()
            .map_err(|_| ServerHealthError::invalid())
    }

    #[must_use]
    pub fn with_monitor_warnings(mut self, warnings: &[ServerMonitorWarning]) -> Self {
        self.warning_counts = server_monitor_warning_counts(warnings);
        if self.diagnostic_code.is_none() && self.warning_counts.total() != 0 {
            self.diagnostic_code = Some("server.monitor_records_isolated".to_owned());
        }
        self
    }
}

#[must_use]
pub fn server_monitor_warning_counts(
    warnings: &[ServerMonitorWarning],
) -> ServerHealthWarningCounts {
    let mut counts = ServerHealthWarningCounts::default();
    for warning in warnings {
        let target = match warning.kind {
            ServerMonitorWarningKind::PendingApplicationSkipped => &mut counts.pending_applications,
            ServerMonitorWarningKind::MemberSkipped => &mut counts.members,
            ServerMonitorWarningKind::MemberDeviceSkipped => &mut counts.member_devices,
            ServerMonitorWarningKind::OrphanMemberDeviceSkipped => {
                &mut counts.orphan_member_devices
            }
        };
        *target = target.saturating_add(warning.skipped_records);
    }
    counts
}

const fn listener_state(
    listener_expected: bool,
    listener_healthy: bool,
) -> ServerSubsystemHealthState {
    if !listener_expected {
        ServerSubsystemHealthState::NotExpected
    } else if listener_healthy {
        ServerSubsystemHealthState::Healthy
    } else {
        ServerSubsystemHealthState::Unavailable
    }
}

/// A bounded infrastructure recovery lease. The caller may only open a fresh database
/// connection for `DatabaseConnection`, or stop/start the existing listener for `Listener`.
/// It must never rebuild schemas or delete business records in response to this value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerRecoveryAttempt {
    pub attempt_id: u64,
    pub target: ServerRecoveryTarget,
    pub deadline_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerHealthEvaluation {
    pub snapshot: ServerHealthSnapshot,
    pub recovery: Option<ServerRecoveryAttempt>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ActiveRecovery {
    attempt: ServerRecoveryAttempt,
}

struct ServerRecoveryController {
    latest_observation: Option<ServerHealthObservation>,
    snapshot: Option<ServerHealthSnapshot>,
    active: Option<ActiveRecovery>,
    next_attempt_id: u64,
    consecutive_recoverable_failures: u8,
    consecutive_healthy_observations: u8,
    recovery_attempts: u8,
    next_retry_at_unix_ms: Option<u64>,
    last_healthy_at_unix_ms: Option<u64>,
    listener_refresh_required: bool,
}

impl Default for ServerRecoveryController {
    fn default() -> Self {
        Self {
            latest_observation: None,
            snapshot: None,
            active: None,
            next_attempt_id: 1,
            consecutive_recoverable_failures: 0,
            consecutive_healthy_observations: 0,
            recovery_attempts: 0,
            next_retry_at_unix_ms: None,
            last_healthy_at_unix_ms: None,
            listener_refresh_required: false,
        }
    }
}

#[derive(Default)]
pub struct ServerHealthCoordinator {
    inner: Mutex<ServerRecoveryController>,
}

impl ServerHealthCoordinator {
    /// Records one read-only observation and atomically leases at most one recovery action.
    /// Repeated/concurrent callers receive the current snapshot without a duplicate lease.
    pub fn observe_and_plan(
        &self,
        observation: ServerHealthObservation,
        now_unix_ms: u64,
    ) -> Result<ServerHealthEvaluation, ServerHealthError> {
        if now_unix_ms == 0 {
            return Err(ServerHealthError::invalid());
        }
        observation.validate()?;
        let mut controller = self
            .inner
            .lock()
            .map_err(|_| ServerHealthError::unavailable())?;
        Ok(controller.observe_and_plan(observation, now_unix_ms))
    }

    pub fn complete_recovery(
        &self,
        attempt_id: u64,
        now_unix_ms: u64,
        result: Result<(), &'static str>,
    ) -> Result<ServerHealthSnapshot, ServerHealthError> {
        if attempt_id == 0 || now_unix_ms == 0 {
            return Err(ServerHealthError::invalid());
        }
        if let Err(code) = result
            && !valid_diagnostic_code(code)
        {
            return Err(ServerHealthError::invalid());
        }
        let mut controller = self
            .inner
            .lock()
            .map_err(|_| ServerHealthError::unavailable())?;
        controller.complete_recovery(attempt_id, now_unix_ms, result)
    }

    pub fn snapshot(&self) -> Result<Option<ServerHealthSnapshot>, ServerHealthError> {
        self.inner
            .lock()
            .map(|controller| controller.snapshot.clone())
            .map_err(|_| ServerHealthError::unavailable())
    }

    /// Explicit operator retry. Automatic checks never clear an exhausted budget.
    pub fn reset_recovery_budget(&self) -> Result<(), ServerHealthError> {
        let mut controller = self
            .inner
            .lock()
            .map_err(|_| ServerHealthError::unavailable())?;
        if controller.active.is_some() {
            return Err(ServerHealthError::state_conflict());
        }
        controller.recovery_attempts = 0;
        controller.consecutive_recoverable_failures = 0;
        controller.consecutive_healthy_observations = 0;
        controller.next_retry_at_unix_ms = None;
        Ok(())
    }
}

impl ServerRecoveryController {
    fn observe_and_plan(
        &mut self,
        observation: ServerHealthObservation,
        now_unix_ms: u64,
    ) -> ServerHealthEvaluation {
        if self
            .active
            .is_some_and(|active| now_unix_ms >= active.attempt.deadline_unix_ms)
        {
            self.active = None;
            self.schedule_after_failed_recovery(now_unix_ms);
        }
        self.latest_observation = Some(observation.clone());

        if let Some(active) = self.active {
            let snapshot = self.build_snapshot(
                &observation,
                ServerOperationalHealthState::Recovering,
                Some(active.attempt.target),
                Some("server.recovery_in_progress"),
                now_unix_ms,
            );
            self.snapshot = Some(snapshot.clone());
            return ServerHealthEvaluation {
                snapshot,
                recovery: None,
            };
        }

        if observation.database_state == ServerSubsystemHealthState::Invalid {
            self.consecutive_recoverable_failures = 0;
            self.consecutive_healthy_observations = 0;
            self.next_retry_at_unix_ms = None;
            let snapshot = self.build_snapshot(
                &observation,
                ServerOperationalHealthState::Failed,
                None,
                observation.diagnostic_code.as_deref(),
                now_unix_ms,
            );
            self.snapshot = Some(snapshot.clone());
            return ServerHealthEvaluation {
                snapshot,
                recovery: None,
            };
        }

        if self.listener_refresh_required
            && observation.database_state == ServerSubsystemHealthState::Healthy
        {
            if observation.listener_state == ServerSubsystemHealthState::NotExpected {
                self.listener_refresh_required = false;
            } else {
                let mut effective = observation.clone();
                effective.listener_state = ServerSubsystemHealthState::Unavailable;
                effective.diagnostic_code = Some("server.listener_refresh_required".to_owned());
                self.latest_observation = Some(effective.clone());
                if self.recovery_attempts >= SERVER_HEALTH_MAX_RECOVERY_ATTEMPTS {
                    let snapshot = self.build_snapshot(
                        &effective,
                        ServerOperationalHealthState::Failed,
                        None,
                        Some("server.recovery_exhausted"),
                        now_unix_ms,
                    );
                    self.snapshot = Some(snapshot.clone());
                    return ServerHealthEvaluation {
                        snapshot,
                        recovery: None,
                    };
                }
                if self
                    .next_retry_at_unix_ms
                    .is_none_or(|retry_at| now_unix_ms >= retry_at)
                {
                    return self.begin_recovery(
                        effective,
                        ServerRecoveryTarget::Listener,
                        now_unix_ms,
                    );
                }
                let snapshot = self.build_snapshot(
                    &effective,
                    ServerOperationalHealthState::Degraded,
                    None,
                    Some("server.listener_refresh_required"),
                    now_unix_ms,
                );
                self.snapshot = Some(snapshot.clone());
                return ServerHealthEvaluation {
                    snapshot,
                    recovery: None,
                };
            }
        }

        if observation_is_healthy(&observation) {
            self.consecutive_recoverable_failures = 0;
            self.consecutive_healthy_observations =
                self.consecutive_healthy_observations.saturating_add(1);
            self.next_retry_at_unix_ms = None;
            self.last_healthy_at_unix_ms = Some(now_unix_ms);
            if self.consecutive_healthy_observations >= HEALTHY_OBSERVATIONS_TO_RESET_BUDGET {
                self.recovery_attempts = 0;
            }
            let snapshot = self.build_snapshot(
                &observation,
                ServerOperationalHealthState::Healthy,
                None,
                None,
                now_unix_ms,
            );
            self.snapshot = Some(snapshot.clone());
            return ServerHealthEvaluation {
                snapshot,
                recovery: None,
            };
        }

        if observation.database_state == ServerSubsystemHealthState::Healthy
            && matches!(
                observation.listener_state,
                ServerSubsystemHealthState::Healthy | ServerSubsystemHealthState::NotExpected
            )
            && observation.warning_counts.total() != 0
        {
            self.consecutive_recoverable_failures = 0;
            self.consecutive_healthy_observations = 0;
            self.next_retry_at_unix_ms = None;
            let snapshot = self.build_snapshot(
                &observation,
                ServerOperationalHealthState::Degraded,
                None,
                Some("server.monitor_records_isolated"),
                now_unix_ms,
            );
            self.snapshot = Some(snapshot.clone());
            return ServerHealthEvaluation {
                snapshot,
                recovery: None,
            };
        }

        self.consecutive_healthy_observations = 0;
        self.consecutive_recoverable_failures =
            self.consecutive_recoverable_failures.saturating_add(1);
        if self.recovery_attempts >= SERVER_HEALTH_MAX_RECOVERY_ATTEMPTS {
            let snapshot = self.build_snapshot(
                &observation,
                ServerOperationalHealthState::Failed,
                None,
                Some("server.recovery_exhausted"),
                now_unix_ms,
            );
            self.snapshot = Some(snapshot.clone());
            return ServerHealthEvaluation {
                snapshot,
                recovery: None,
            };
        }

        let retry_ready = self
            .next_retry_at_unix_ms
            .is_none_or(|retry_at| now_unix_ms >= retry_at);
        if self.consecutive_recoverable_failures >= RECOVERY_FAILURE_THRESHOLD && retry_ready {
            let target = if observation.database_state == ServerSubsystemHealthState::Unavailable {
                ServerRecoveryTarget::DatabaseConnection
            } else {
                ServerRecoveryTarget::Listener
            };
            return self.begin_recovery(observation, target, now_unix_ms);
        }

        let snapshot = self.build_snapshot(
            &observation,
            ServerOperationalHealthState::Degraded,
            None,
            observation.diagnostic_code.as_deref(),
            now_unix_ms,
        );
        self.snapshot = Some(snapshot.clone());
        ServerHealthEvaluation {
            snapshot,
            recovery: None,
        }
    }

    fn complete_recovery(
        &mut self,
        attempt_id: u64,
        now_unix_ms: u64,
        result: Result<(), &'static str>,
    ) -> Result<ServerHealthSnapshot, ServerHealthError> {
        let Some(active) = self.active else {
            return Err(ServerHealthError::state_conflict());
        };
        if active.attempt.attempt_id != attempt_id {
            return Err(ServerHealthError::state_conflict());
        }
        self.active = None;
        let observation = self
            .latest_observation
            .clone()
            .ok_or_else(ServerHealthError::state_conflict)?;
        let diagnostic = match result {
            Ok(()) => {
                self.consecutive_recoverable_failures = 0;
                self.next_retry_at_unix_ms = None;
                match active.attempt.target {
                    ServerRecoveryTarget::DatabaseConnection => {
                        self.listener_refresh_required = true;
                    }
                    ServerRecoveryTarget::Listener => {
                        self.listener_refresh_required = false;
                    }
                }
                "server.recovery_verification_required"
            }
            Err(code) => {
                self.schedule_after_failed_recovery(now_unix_ms);
                code
            }
        };
        let state =
            if result.is_err() && self.recovery_attempts >= SERVER_HEALTH_MAX_RECOVERY_ATTEMPTS {
                ServerOperationalHealthState::Failed
            } else {
                ServerOperationalHealthState::Degraded
            };
        let snapshot = self.build_snapshot(
            &observation,
            state,
            None,
            Some(if state == ServerOperationalHealthState::Failed {
                "server.recovery_exhausted"
            } else {
                diagnostic
            }),
            now_unix_ms,
        );
        self.snapshot = Some(snapshot.clone());
        Ok(snapshot)
    }

    fn begin_recovery(
        &mut self,
        observation: ServerHealthObservation,
        target: ServerRecoveryTarget,
        now_unix_ms: u64,
    ) -> ServerHealthEvaluation {
        let attempt = ServerRecoveryAttempt {
            attempt_id: self.next_attempt_id,
            target,
            deadline_unix_ms: now_unix_ms.saturating_add(RECOVERY_ATTEMPT_TIMEOUT_MS),
        };
        self.next_attempt_id = self.next_attempt_id.saturating_add(1).max(1);
        self.recovery_attempts = self.recovery_attempts.saturating_add(1);
        self.next_retry_at_unix_ms = None;
        self.active = Some(ActiveRecovery { attempt });
        self.latest_observation = Some(observation.clone());
        let snapshot = self.build_snapshot(
            &observation,
            ServerOperationalHealthState::Recovering,
            Some(target),
            Some("server.recovery_in_progress"),
            now_unix_ms,
        );
        self.snapshot = Some(snapshot.clone());
        ServerHealthEvaluation {
            snapshot,
            recovery: Some(attempt),
        }
    }

    fn schedule_after_failed_recovery(&mut self, now_unix_ms: u64) {
        if self.recovery_attempts >= SERVER_HEALTH_MAX_RECOVERY_ATTEMPTS {
            self.next_retry_at_unix_ms = None;
            return;
        }
        let shift = u32::from(self.recovery_attempts.saturating_sub(1)).min(8);
        let delay = RECOVERY_INITIAL_BACKOFF_MS
            .saturating_mul(1_u64 << shift)
            .min(RECOVERY_MAX_BACKOFF_MS);
        self.next_retry_at_unix_ms = Some(now_unix_ms.saturating_add(delay));
    }

    fn build_snapshot(
        &self,
        observation: &ServerHealthObservation,
        state: ServerOperationalHealthState,
        recovery_target: Option<ServerRecoveryTarget>,
        diagnostic_code: Option<&str>,
        now_unix_ms: u64,
    ) -> ServerHealthSnapshot {
        let snapshot = ServerHealthSnapshot {
            schema_version: SERVER_HEALTH_SCHEMA_VERSION,
            state,
            database_state: observation.database_state,
            listener_state: observation.listener_state,
            warning_counts: observation.warning_counts,
            migration_current_version: observation.migration_current_version,
            migration_target_version: observation.migration_target_version,
            policy_generation: observation.policy_generation,
            diagnostic_code: diagnostic_code.map(str::to_owned),
            recovery_target,
            recovery_attempts: self.recovery_attempts,
            next_retry_at_unix_ms: self.next_retry_at_unix_ms,
            checked_at_unix_ms: now_unix_ms,
            last_healthy_at_unix_ms: self.last_healthy_at_unix_ms,
        };
        debug_assert!(snapshot.validate().is_ok());
        snapshot
    }
}

fn observation_is_healthy(observation: &ServerHealthObservation) -> bool {
    observation.database_state == ServerSubsystemHealthState::Healthy
        && matches!(
            observation.listener_state,
            ServerSubsystemHealthState::Healthy | ServerSubsystemHealthState::NotExpected
        )
        && observation.warning_counts.total() == 0
}

fn validate_workspace_id(value: &str) -> Result<(), ServerHealthError> {
    if value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(ServerHealthError::invalid())
    }
}

fn valid_diagnostic_code(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_')
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerHealthErrorKind {
    InvalidInput,
    Unavailable,
    DatabaseFailure,
    CorruptRecord,
    StateConflict,
}

#[derive(Debug)]
pub struct ServerHealthError {
    kind: ServerHealthErrorKind,
}

impl ServerHealthError {
    const fn new(kind: ServerHealthErrorKind) -> Self {
        Self { kind }
    }

    const fn invalid() -> Self {
        Self::new(ServerHealthErrorKind::InvalidInput)
    }

    const fn unavailable() -> Self {
        Self::new(ServerHealthErrorKind::Unavailable)
    }

    const fn database() -> Self {
        Self::new(ServerHealthErrorKind::DatabaseFailure)
    }

    const fn corrupt() -> Self {
        Self::new(ServerHealthErrorKind::CorruptRecord)
    }

    const fn state_conflict() -> Self {
        Self::new(ServerHealthErrorKind::StateConflict)
    }

    #[must_use]
    pub const fn kind(&self) -> ServerHealthErrorKind {
        self.kind
    }
}

impl fmt::Display for ServerHealthError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "YiChen server health error: {:?}", self.kind)
    }
}

impl Error for ServerHealthError {}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};
    use std::thread;

    use super::*;

    fn healthy() -> ServerHealthObservation {
        ServerHealthObservation {
            database_state: ServerSubsystemHealthState::Healthy,
            listener_state: ServerSubsystemHealthState::Healthy,
            warning_counts: ServerHealthWarningCounts::default(),
            migration_current_version: Some(9),
            migration_target_version: 9,
            policy_generation: Some(1),
            diagnostic_code: None,
        }
    }

    fn database_unavailable() -> ServerHealthObservation {
        ServerHealthObservation::database_unavailable(9, true, false, "server.database_unavailable")
    }

    #[test]
    fn recovery_requires_two_failures_and_one_active_attempt() {
        let coordinator = ServerHealthCoordinator::default();
        let first = coordinator
            .observe_and_plan(database_unavailable(), 1_000)
            .expect("first observation");
        assert_eq!(first.snapshot.state, ServerOperationalHealthState::Degraded);
        assert!(first.recovery.is_none());

        let second = coordinator
            .observe_and_plan(database_unavailable(), 1_100)
            .expect("second observation");
        assert_eq!(
            second.snapshot.state,
            ServerOperationalHealthState::Recovering
        );
        assert_eq!(
            second.recovery.expect("recovery").target,
            ServerRecoveryTarget::DatabaseConnection
        );
        let duplicate = coordinator
            .observe_and_plan(database_unavailable(), 1_101)
            .expect("duplicate observation");
        assert!(duplicate.recovery.is_none());
    }

    #[test]
    fn concurrent_observers_can_only_acquire_one_recovery() {
        let coordinator = Arc::new(ServerHealthCoordinator::default());
        coordinator
            .observe_and_plan(database_unavailable(), 1_000)
            .expect("seed failure");
        let barrier = Arc::new(Barrier::new(8));
        let handles = (0..8)
            .map(|index| {
                let coordinator = Arc::clone(&coordinator);
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    coordinator
                        .observe_and_plan(database_unavailable(), 1_100 + index)
                        .expect("observation")
                        .recovery
                        .is_some()
                })
            })
            .collect::<Vec<_>>();
        assert_eq!(
            handles
                .into_iter()
                .map(|handle| handle.join().expect("thread"))
                .filter(|acquired| *acquired)
                .count(),
            1
        );
    }

    #[test]
    fn abandoned_recovery_lease_times_out_into_backoff() {
        let coordinator = ServerHealthCoordinator::default();
        coordinator
            .observe_and_plan(database_unavailable(), 1_000)
            .expect("seed failure");
        let recovery = coordinator
            .observe_and_plan(database_unavailable(), 1_100)
            .expect("recovery")
            .recovery
            .expect("recovery");
        let timed_out = coordinator
            .observe_and_plan(database_unavailable(), recovery.deadline_unix_ms)
            .expect("timed out recovery");
        assert_eq!(
            timed_out.snapshot.state,
            ServerOperationalHealthState::Degraded
        );
        assert!(timed_out.recovery.is_none());
        assert!(
            timed_out
                .snapshot
                .next_retry_at_unix_ms
                .is_some_and(|retry| retry > recovery.deadline_unix_ms)
        );
    }

    #[test]
    fn failed_recovery_uses_backoff_and_exhausts_after_three_attempts() {
        let coordinator = ServerHealthCoordinator::default();
        coordinator
            .observe_and_plan(database_unavailable(), 1_000)
            .expect("first failure");
        let first = coordinator
            .observe_and_plan(database_unavailable(), 1_100)
            .expect("first recovery")
            .recovery
            .expect("first recovery");
        let snapshot = coordinator
            .complete_recovery(
                first.attempt_id,
                1_200,
                Err("server.database_reconnect_failed"),
            )
            .expect("first completion");
        assert_eq!(snapshot.next_retry_at_unix_ms, Some(1_700));
        assert!(
            coordinator
                .observe_and_plan(database_unavailable(), 1_699)
                .expect("backoff")
                .recovery
                .is_none()
        );

        let second = coordinator
            .observe_and_plan(database_unavailable(), 1_700)
            .expect("second recovery")
            .recovery
            .expect("second recovery");
        coordinator
            .complete_recovery(
                second.attempt_id,
                1_800,
                Err("server.database_reconnect_failed"),
            )
            .expect("second completion");
        let third = coordinator
            .observe_and_plan(database_unavailable(), 2_800)
            .expect("third recovery")
            .recovery
            .expect("third recovery");
        let exhausted = coordinator
            .complete_recovery(
                third.attempt_id,
                2_900,
                Err("server.database_reconnect_failed"),
            )
            .expect("third completion");
        assert_eq!(exhausted.state, ServerOperationalHealthState::Failed);
        assert_eq!(exhausted.recovery_attempts, 3);
        assert_eq!(exhausted.next_retry_at_unix_ms, None);
    }

    #[test]
    fn invalid_database_never_triggers_automatic_recovery() {
        let coordinator = ServerHealthCoordinator::default();
        let mut invalid = healthy();
        invalid.database_state = ServerSubsystemHealthState::Invalid;
        invalid.diagnostic_code = Some("server.core_record_invalid".to_owned());
        for now in 1_000..1_004 {
            let result = coordinator
                .observe_and_plan(invalid.clone(), now)
                .expect("invalid observation");
            assert_eq!(result.snapshot.state, ServerOperationalHealthState::Failed);
            assert!(result.recovery.is_none());
        }
    }

    #[test]
    fn database_recovery_refreshes_listener_before_becoming_healthy() {
        let coordinator = ServerHealthCoordinator::default();
        coordinator
            .observe_and_plan(database_unavailable(), 1_000)
            .expect("first failure");
        let recovery = coordinator
            .observe_and_plan(database_unavailable(), 1_100)
            .expect("recovery")
            .recovery
            .expect("recovery");
        let verifying = coordinator
            .complete_recovery(recovery.attempt_id, 1_200, Ok(()))
            .expect("completion");
        assert_eq!(verifying.state, ServerOperationalHealthState::Degraded);
        let listener_refresh = coordinator
            .observe_and_plan(healthy(), 1_300)
            .expect("database verification");
        let listener_attempt = listener_refresh.recovery.expect("listener refresh");
        assert_eq!(listener_attempt.target, ServerRecoveryTarget::Listener);
        let duplicate = coordinator
            .observe_and_plan(healthy(), 1_301)
            .expect("duplicate listener observation");
        assert!(duplicate.recovery.is_none());
        coordinator
            .complete_recovery(listener_attempt.attempt_id, 1_400, Ok(()))
            .expect("listener completion");
        let checked = coordinator
            .observe_and_plan(healthy(), 1_500)
            .expect("fresh health");
        assert_eq!(
            checked.snapshot.state,
            ServerOperationalHealthState::Healthy
        );
    }

    #[test]
    fn isolated_monitor_records_degrade_without_triggering_recovery() {
        let coordinator = ServerHealthCoordinator::default();
        let mut observation = healthy();
        observation.warning_counts.members = 2;
        for now in 1_000..1_004 {
            let result = coordinator
                .observe_and_plan(observation.clone(), now)
                .expect("warning observation");
            assert_eq!(
                result.snapshot.state,
                ServerOperationalHealthState::Degraded
            );
            assert_eq!(result.snapshot.warning_counts.members, 2);
            assert!(result.recovery.is_none());
        }
    }
}
