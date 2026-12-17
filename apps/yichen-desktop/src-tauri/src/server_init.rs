use std::fs::{File, OpenOptions};
use std::path::Path;
#[cfg(not(windows))]
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;

use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ErrorCategory, ErrorEnvelope, ErrorSeverity,
    Retryability, SERVER_INITIALIZATION_SCHEMA_VERSION, ServerInitializationReadiness,
    ServerInitializationReadinessReason, ServerInitializationReadinessRequest,
    ServerInitializationStartRequest, ServerInitializationStartResult,
    ServerInitializationStartStatus, TraceContext,
};

use crate::auth::DesktopIdentityState;
use crate::interconnect_network::DesktopInterconnectNetworkState;
use crate::ipc;
use crate::mode::DesktopModeState;
use crate::network_addresses;
use crate::postgres::DesktopPostgresState;
use crate::server_runtime_material::{DesktopServerRootCondition, DesktopServerRuntimeMaterial};
use yichen_runtime::{DataDirectory, DataRootLayout};
use yichen_server::{PostgresMembershipStore, SERVER_LICENSE_FILE, ServerInitializationRequest};

pub const SERVER_INITIALIZATION_READINESS_COMMAND: &str = "server.initialization_readiness";
pub const SERVER_INITIALIZATION_START_COMMAND: &str = "server.initialization_start";
const INITIALIZATION_LOCK_FILE: &str = ".server-initialization.lock";
const INITIALIZATION_LOCK_TIMEOUT: Duration = Duration::from_secs(1);
const INITIALIZATION_LOCK_POLL_INTERVAL: Duration = Duration::from_millis(25);

#[cfg(windows)]
const DELETE_ACCESS: u32 = 0x0001_0000;
#[cfg(windows)]
const GENERIC_READ: u32 = 0x8000_0000;
#[cfg(windows)]
const GENERIC_WRITE: u32 = 0x4000_0000;
#[cfg(windows)]
const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;

pub struct DesktopServerInitializationState {
    data_root: DataRootLayout,
    operation: Mutex<()>,
    process_lock_timeout: Duration,
}

impl DesktopServerInitializationState {
    #[must_use]
    pub fn new(data_root: DataRootLayout) -> Self {
        Self {
            data_root,
            operation: Mutex::new(()),
            process_lock_timeout: INITIALIZATION_LOCK_TIMEOUT,
        }
    }

    fn server_root_available(&self) -> bool {
        self.data_root.directory(DataDirectory::Servers).is_dir()
    }

    pub(crate) fn server_workspace_initialized(&self) -> bool {
        let Ok(now_unix_ms) = ipc::unix_time_ms() else {
            return false;
        };
        DesktopServerRuntimeMaterial::inspect_root_read_only(
            &self
                .data_root
                .directory(DataDirectory::Servers)
                .join("primary"),
            now_unix_ms.max(1),
        )
        .is_ok_and(|inspection| inspection.condition == DesktopServerRootCondition::Ready)
    }

    fn acquire_initialization_lease(&self) -> Result<ServerInitializationLease<'_>, &'static str> {
        let started = Instant::now();
        let operation = loop {
            match self.operation.try_lock() {
                Ok(operation) => break operation,
                Err(TryLockError::Poisoned(_)) => {
                    return Err("server.initialization_state_unavailable");
                }
                Err(TryLockError::WouldBlock) if started.elapsed() < self.process_lock_timeout => {
                    thread::sleep(INITIALIZATION_LOCK_POLL_INTERVAL);
                }
                Err(TryLockError::WouldBlock) => return Err("server.initialization_busy"),
            }
        };
        let process_lock = acquire_initialization_process_lock(
            &self.data_root.directory(DataDirectory::Servers),
            self.process_lock_timeout,
        )?;
        Ok(ServerInitializationLease {
            _operation: operation,
            _process_lock: process_lock,
        })
    }
}

#[derive(Debug)]
struct ServerInitializationProcessLock {
    _file: File,
    #[cfg(not(windows))]
    path: PathBuf,
}

#[cfg(not(windows))]
impl Drop for ServerInitializationProcessLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

struct ServerInitializationLease<'a> {
    _operation: MutexGuard<'a, ()>,
    _process_lock: ServerInitializationProcessLock,
}

fn acquire_initialization_process_lock(
    directory: &Path,
    timeout: Duration,
) -> Result<ServerInitializationProcessLock, &'static str> {
    let started = Instant::now();
    loop {
        match try_acquire_initialization_process_lock(directory) {
            Ok(lock) => return Ok(lock),
            Err(_) if started.elapsed() < timeout => {
                thread::sleep(INITIALIZATION_LOCK_POLL_INTERVAL);
            }
            Err(_) => return Err("server.initialization_busy"),
        }
    }
}

#[cfg(windows)]
fn try_acquire_initialization_process_lock(
    directory: &Path,
) -> std::io::Result<ServerInitializationProcessLock> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE_ACCESS)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(directory.join(INITIALIZATION_LOCK_FILE))
        .map(|file| ServerInitializationProcessLock { _file: file })
}

#[cfg(not(windows))]
fn try_acquire_initialization_process_lock(
    directory: &Path,
) -> std::io::Result<ServerInitializationProcessLock> {
    let path = directory.join(INITIALIZATION_LOCK_FILE);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map(|file| ServerInitializationProcessLock { _file: file, path })
}

pub fn readiness(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    server: &DesktopServerInitializationState,
    request: CommandEnvelope<ServerInitializationReadinessRequest>,
) -> Result<CommandResponseEnvelope<ServerInitializationReadiness>, &'static str> {
    let trace = validate_request(&request, SERVER_INITIALIZATION_READINESS_COMMAND)?;
    let result = readiness_data(identity, mode, server)?;
    CommandResponseEnvelope::succeeded(trace, request.command_id, result)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

pub fn start(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    server: &DesktopServerInitializationState,
    postgres: &DesktopPostgresState,
    network: &DesktopInterconnectNetworkState,
    request: CommandEnvelope<ServerInitializationStartRequest>,
) -> Result<CommandResponseEnvelope<ServerInitializationStartResult>, &'static str> {
    let trace = validate_request(&request, SERVER_INITIALIZATION_START_COMMAND)?;
    request
        .payload
        .validate()
        .map_err(|_| "server.initialization_request_invalid")?;
    let _initialization = match server.acquire_initialization_lease() {
        Ok(lease) => lease,
        Err(code) => return failed_response(trace, request.command_id, code),
    };
    network.with_stable_listen_settings(|settings| {
        let server_port = settings.ports.circle_server_port;
        let current = readiness_data(identity, mode, server)?;
        if !current.can_initialize {
            return failed_response(trace, request.command_id, readiness_error_code(&current));
        }
        if !network_addresses::https_candidates_use_port(
            &request.payload.candidate_addresses,
            server_port,
        ) {
            return failed_response(
                trace,
                request.command_id,
                "interconnect.network.server_candidate_port_mismatch",
            );
        }
        let created_at_unix_ms = ipc::unix_time_ms()?.max(1);
        if request
            .payload
            .license_expires_at_unix_ms
            .is_some_and(|expires_at| expires_at <= created_at_unix_ms)
        {
            return failed_response(
                trace,
                request.command_id,
                "server.initialization_request_invalid",
            );
        }
        let initialization_request = ServerInitializationRequest {
            display_name: request.payload.display_name.clone(),
            candidate_addresses: network_addresses::scoped_https_candidates(
                settings.scope,
                server_port,
                &request.payload.candidate_addresses,
            ),
            // IPC time is advisory only. Durable identity and database timestamps
            // are anchored to the trusted desktop backend clock.
            created_at_unix_ms,
            license_expires_at_unix_ms: request.payload.license_expires_at_unix_ms,
        };
        let initialized = identity
            .with_authenticated_owner_initialization_material(|owner_identity, owner_device| {
                postgres.initialize_primary_server(
                    owner_identity,
                    owner_device,
                    &initialization_request,
                )
            })?
            .ok_or("identity.authentication_required")?;
        let initialized = match initialized {
            Ok(initialized) => initialized,
            Err(code) => {
                return failed_response(trace, request.command_id, code);
            }
        };
        // M2 may still be bootstrapping. Keep the durable server creation result;
        // the authenticated framework pump retries this association after readiness.
        if let Ok(Some(client)) = postgres
            .try_connect_primary_server_database_if_running_with_license(
                identity,
                &initialized.license,
            )
        {
            let _ = crate::framework_connector::bind_local_server_owner_channel(
                identity,
                postgres,
                &PostgresMembershipStore::new(client),
                &initialized.workspace.workspace_id,
                created_at_unix_ms,
            );
        }
        let completed_readiness = readiness_data(identity, mode, server)?;
        let result = ServerInitializationStartResult {
            schema_version: SERVER_INITIALIZATION_SCHEMA_VERSION,
            status: ServerInitializationStartStatus::Initialized,
            readiness: completed_readiness,
            server_id: Some(initialized.workspace.server_id),
            workspace_id: Some(initialized.workspace.workspace_id),
            license_file_name: Some(SERVER_LICENSE_FILE.to_owned()),
        };
        if result.validate().is_err() {
            return failed_response(
                trace,
                request.command_id,
                "server.initialization_result_invalid",
            );
        }
        CommandResponseEnvelope::succeeded(trace, request.command_id, result)
            .map_err(|_| "desktop.response_envelope_unavailable")
    })
}

fn readiness_data(
    identity: &DesktopIdentityState,
    mode: &DesktopModeState,
    server: &DesktopServerInitializationState,
) -> Result<ServerInitializationReadiness, &'static str> {
    let authenticated = identity.is_authenticated()?;
    let circle_service_available = if authenticated {
        mode.circle_service_available()?
    } else {
        false
    };
    let server_root_available = server.server_root_available();
    let root_condition = if server_root_available {
        DesktopServerRuntimeMaterial::inspect_root_read_only(
            &server
                .data_root
                .directory(DataDirectory::Servers)
                .join("primary"),
            ipc::unix_time_ms()?.max(1),
        )?
        .condition
    } else {
        DesktopServerRootCondition::Missing
    };
    let server_workspace_initialized = root_condition == DesktopServerRootCondition::Ready;
    let root_can_initialize = root_condition == DesktopServerRootCondition::Missing;
    let can_initialize =
        authenticated && circle_service_available && server_root_available && root_can_initialize;
    let reason = match (
        authenticated,
        circle_service_available,
        server_root_available,
        server_workspace_initialized,
    ) {
        (false, _, _, _) => Some(ServerInitializationReadinessReason::AuthenticationRequired),
        (true, false, _, _) => Some(ServerInitializationReadinessReason::CircleServiceUnavailable),
        (true, true, false, _) => Some(ServerInitializationReadinessReason::ServerRootUnavailable),
        (true, true, true, true) => Some(ServerInitializationReadinessReason::AlreadyInitialized),
        (true, true, true, false) => match root_condition {
            DesktopServerRootCondition::Missing => None,
            DesktopServerRootCondition::Incomplete => {
                Some(ServerInitializationReadinessReason::ServerRootIncomplete)
            }
            DesktopServerRootCondition::Invalid => {
                Some(ServerInitializationReadinessReason::ServerRootInvalid)
            }
            DesktopServerRootCondition::Ready => unreachable!(),
        },
    };
    let result = ServerInitializationReadiness {
        schema_version: SERVER_INITIALIZATION_SCHEMA_VERSION,
        authenticated,
        circle_service_available,
        server_root_available,
        server_workspace_initialized,
        can_initialize,
        reason,
    };
    result
        .validate()
        .map_err(|_| "server.initialization_readiness_invalid")?;
    Ok(result)
}

fn readiness_error_code(readiness: &ServerInitializationReadiness) -> &'static str {
    match readiness.reason {
        Some(ServerInitializationReadinessReason::AuthenticationRequired) => {
            "identity.authentication_required"
        }
        Some(ServerInitializationReadinessReason::CircleServiceUnavailable) => {
            "server.circle_service_unavailable"
        }
        Some(ServerInitializationReadinessReason::ServerRootUnavailable) => {
            "server.root_unavailable"
        }
        Some(ServerInitializationReadinessReason::ServerRootIncomplete) => {
            "server.initialization_root_incomplete"
        }
        Some(ServerInitializationReadinessReason::ServerRootInvalid) => {
            "server.initialization_root_invalid"
        }
        Some(ServerInitializationReadinessReason::AlreadyInitialized) => {
            "server.initialization_already_completed"
        }
        None => "server.initialization_not_ready",
    }
}

fn failed_response(
    trace: TraceContext,
    command_id: String,
    code: &'static str,
) -> Result<CommandResponseEnvelope<ServerInitializationStartResult>, &'static str> {
    let category = match code {
        code if code.starts_with("postgres.") => ErrorCategory::DependencyUnavailable,
        code if code.starts_with("server.migration_") => ErrorCategory::Integrity,
        "identity.authentication_required" | "server.initialization_owner_invalid" => {
            ErrorCategory::Authentication
        }
        "server.initialization_target_exists"
        | "server.initialization_root_incomplete"
        | "server.initialization_root_invalid" => ErrorCategory::Conflict,
        "server.initialization_license_invalid" => ErrorCategory::Integrity,
        "server.initialization_runtime_credential_failed"
        | "server.initialization_database_failed"
        | "server.initialization_io_failed"
        | "server.initialization_state_unavailable" => ErrorCategory::DependencyUnavailable,
        "server.initialization_busy" => ErrorCategory::TemporarilyUnavailable,
        "server.initialization_crypto_failed" => ErrorCategory::Internal,
        _ => ErrorCategory::Validation,
    };
    let retryability = match category {
        ErrorCategory::Authentication => Retryability::AfterCondition,
        ErrorCategory::TemporarilyUnavailable => Retryability::Automatic,
        ErrorCategory::Conflict
        | ErrorCategory::DependencyUnavailable
        | ErrorCategory::Integrity
        | ErrorCategory::Internal => Retryability::Manual,
        _ => Retryability::Never,
    };
    let error = ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Warning,
        trace.trace_id.clone(),
    )
    .map_err(|_| "desktop.error_envelope_unavailable")?;
    CommandResponseEnvelope::failed(trace, command_id, error)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

fn validate_request<T>(
    request: &CommandEnvelope<T>,
    expected_command: &str,
) -> Result<yichen_contracts::TraceContext, &'static str> {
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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    use yichen_contracts::CommandOutcome;

    use super::*;

    #[test]
    fn candidate_port_mismatch_is_a_stable_validation_failure() {
        let response = failed_response(
            ipc::fresh_trace().expect("trace"),
            "command-network-port".into(),
            "interconnect.network.server_candidate_port_mismatch",
        )
        .expect("failure envelope");
        let CommandOutcome::Failed { error } = response.outcome else {
            panic!("expected failed response");
        };
        assert_eq!(
            error.code,
            "interconnect.network.server_candidate_port_mismatch"
        );
        assert_eq!(error.category, ErrorCategory::Validation);
        assert_eq!(error.retryability, Retryability::Never);
    }

    #[test]
    fn initialization_failures_preserve_actionable_categories() {
        let database = failed_response(
            ipc::fresh_trace().expect("trace"),
            "command-database".into(),
            "server.initialization_database_failed",
        )
        .expect("database failure envelope");
        let CommandOutcome::Failed { error } = database.outcome else {
            panic!("expected failed response");
        };
        assert_eq!(error.code, "server.initialization_database_failed");
        assert_eq!(error.category, ErrorCategory::DependencyUnavailable);
        assert_eq!(error.retryability, Retryability::Manual);

        let incomplete = failed_response(
            ipc::fresh_trace().expect("trace"),
            "command-incomplete".into(),
            "server.initialization_root_incomplete",
        )
        .expect("incomplete failure envelope");
        let CommandOutcome::Failed { error } = incomplete.outcome else {
            panic!("expected failed response");
        };
        assert_eq!(error.category, ErrorCategory::Conflict);
        assert_eq!(error.retryability, Retryability::Manual);
    }

    #[test]
    fn initialization_process_lease_excludes_an_independent_state_and_releases() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "yichen-server-initialization-lock-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&directory).expect("lock directory");
        let first = acquire_initialization_process_lock(&directory, Duration::from_millis(50))
            .expect("first process lease");
        assert_eq!(
            acquire_initialization_process_lock(&directory, Duration::from_millis(50))
                .expect_err("second process lease must be excluded"),
            "server.initialization_busy"
        );
        drop(first);
        drop(
            acquire_initialization_process_lock(&directory, Duration::from_millis(50))
                .expect("lease releases"),
        );
        fs::remove_dir_all(directory).expect("cleanup");
    }
}
