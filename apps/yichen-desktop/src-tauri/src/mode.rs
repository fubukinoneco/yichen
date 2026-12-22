use std::sync::{Mutex, TryLockError};

use yichen_contracts::{
    CommandEnvelope, CommandResponseEnvelope, ErrorCategory, ErrorEnvelope, ErrorSeverity,
    Retryability, RuntimeMode as ContractRuntimeMode,
    RuntimeModeCapabilities as ContractRuntimeModeCapabilities, RuntimeModeChangeOutcome,
    RuntimeModeChangeRequest, RuntimeModeChangeResult, RuntimeModeStatus, RuntimeModeStatusRequest,
    TraceContext,
};
use yichen_runtime::{
    DataDirectory, DataRootLayout, RuntimeMode as DomainRuntimeMode,
    RuntimeModeCapabilities as DomainRuntimeModeCapabilities, RuntimeModeChange,
    RuntimeModeController, RuntimeModeSnapshot,
};

use crate::ipc::random_hex;

pub const RUNTIME_MODE_STATUS_COMMAND: &str = "runtime.mode_status";
pub const RUNTIME_MODE_CHANGE_COMMAND: &str = "runtime.mode_change";

pub struct DesktopModeState {
    controller: Mutex<RuntimeModeController>,
}

impl DesktopModeState {
    pub fn new(data_root: &DataRootLayout) -> Result<Self, &'static str> {
        RuntimeModeController::open(&data_root.directory(DataDirectory::System))
            .map(|controller| Self {
                controller: Mutex::new(controller),
            })
            .map_err(|_| "runtime.mode_configuration_unavailable")
    }

    pub fn handle_status(
        &self,
        request: CommandEnvelope<RuntimeModeStatusRequest>,
        authenticated: bool,
    ) -> Result<CommandResponseEnvelope<RuntimeModeStatus>, &'static str> {
        let trace = validate_request(&request, RUNTIME_MODE_STATUS_COMMAND)?;
        if !authenticated {
            return failed_response(
                trace,
                request.command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
                None,
            );
        }
        let controller = self
            .controller
            .lock()
            .map_err(|_| "runtime.mode_state_unavailable")?;
        CommandResponseEnvelope::succeeded(
            trace,
            request.command_id,
            contract_status(controller.snapshot()),
        )
        .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn handle_change(
        &self,
        request: CommandEnvelope<RuntimeModeChangeRequest>,
        authenticated: bool,
    ) -> Result<CommandResponseEnvelope<RuntimeModeChangeResult>, &'static str> {
        let trace = validate_request(&request, RUNTIME_MODE_CHANGE_COMMAND)?;
        let command_id = request.command_id;
        if !authenticated {
            return failed_response(
                trace,
                command_id,
                "identity.authentication_required",
                ErrorCategory::Authentication,
                Retryability::AfterCondition,
                None,
            );
        }
        let mut controller = self
            .controller
            .lock()
            .map_err(|_| "runtime.mode_state_unavailable")?;
        let current = controller.snapshot();
        if request.payload.expected_revision != current.revision() {
            return failed_response(
                trace,
                command_id,
                "conflict.revision_mismatch",
                ErrorCategory::Conflict,
                Retryability::AfterCondition,
                Some(current.revision()),
            );
        }
        let mode = domain_mode(request.payload.mode);
        let changed = match controller.change_mode(mode) {
            Ok(changed) => changed,
            Err(_) => {
                return failed_response(
                    trace,
                    command_id,
                    "runtime.mode_configuration_unavailable",
                    ErrorCategory::DependencyUnavailable,
                    Retryability::Manual,
                    None,
                );
            }
        };
        let (outcome, snapshot) = match changed {
            RuntimeModeChange::Changed(snapshot) => (RuntimeModeChangeOutcome::Changed, snapshot),
            RuntimeModeChange::Unchanged(snapshot) => {
                (RuntimeModeChangeOutcome::Unchanged, snapshot)
            }
        };
        CommandResponseEnvelope::succeeded(
            trace,
            command_id,
            RuntimeModeChangeResult {
                outcome,
                status: contract_status(snapshot),
            },
        )
        .map_err(|_| "desktop.response_envelope_unavailable")
    }

    pub fn personal_browser_available(&self) -> Result<bool, &'static str> {
        let controller = self
            .controller
            .lock()
            .map_err(|_| "runtime.mode_state_unavailable")?;
        Ok(controller.snapshot().capabilities().personal_browser)
    }

    pub(crate) fn listener_hosting_revision(&self) -> Result<(u64, bool, bool), &'static str> {
        let controller = self.controller.lock().map_err(|_| "runtime.mode_state_unavailable")?;
        let snapshot = controller.snapshot();
        let policy = snapshot.capabilities();
        Ok((snapshot.revision(), policy.personal_device_service, policy.circle_service))
    }

    pub fn personal_beichen_available(&self) -> Result<bool, &'static str> {
        let controller = self
            .controller
            .lock()
            .map_err(|_| "runtime.mode_state_unavailable")?;
        Ok(controller.snapshot().capabilities().personal_beichen)
    }

    pub(crate) fn try_personal_beichen_available(&self) -> Result<bool, &'static str> {
        let controller = self.controller.try_lock().map_err(|error| match error {
            TryLockError::WouldBlock => "system_job_status.mode_busy",
            TryLockError::Poisoned(_) => "runtime.mode_state_unavailable",
        })?;
        Ok(controller.snapshot().capabilities().personal_beichen)
    }

    pub fn circle_service_available(&self) -> Result<bool, &'static str> {
        let controller = self
            .controller
            .lock()
            .map_err(|_| "runtime.mode_state_unavailable")?;
        Ok(controller.snapshot().capabilities().circle_service)
    }

    pub fn personal_device_service_available(&self) -> Result<bool, &'static str> {
        let controller = self
            .controller
            .lock()
            .map_err(|_| "runtime.mode_state_unavailable")?;
        Ok(controller.snapshot().capabilities().personal_device_service)
    }

    pub fn workspace_client_available(&self) -> Result<bool, &'static str> {
        let controller = self
            .controller
            .lock()
            .map_err(|_| "runtime.mode_state_unavailable")?;
        Ok(controller.snapshot().capabilities().workspace_client)
    }
}

fn contract_status(snapshot: RuntimeModeSnapshot) -> RuntimeModeStatus {
    RuntimeModeStatus {
        mode: contract_mode(snapshot.mode()),
        revision: snapshot.revision(),
        capability_policy: contract_capabilities(snapshot.capabilities()),
    }
}

const fn contract_mode(mode: DomainRuntimeMode) -> ContractRuntimeMode {
    match mode {
        DomainRuntimeMode::Personal => ContractRuntimeMode::Personal,
        DomainRuntimeMode::Server => ContractRuntimeMode::Server,
        DomainRuntimeMode::Hybrid => ContractRuntimeMode::Hybrid,
    }
}

const fn domain_mode(mode: ContractRuntimeMode) -> DomainRuntimeMode {
    match mode {
        ContractRuntimeMode::Personal => DomainRuntimeMode::Personal,
        ContractRuntimeMode::Server => DomainRuntimeMode::Server,
        ContractRuntimeMode::Hybrid => DomainRuntimeMode::Hybrid,
    }
}

const fn contract_capabilities(
    capabilities: DomainRuntimeModeCapabilities,
) -> ContractRuntimeModeCapabilities {
    ContractRuntimeModeCapabilities {
        desktop_workspace: capabilities.desktop_workspace,
        personal_workspace: capabilities.personal_workspace,
        workspace_client: capabilities.workspace_client,
        personal_device_service: capabilities.personal_device_service,
        personal_browser: capabilities.personal_browser,
        personal_beichen: capabilities.personal_beichen,
        circle_service: capabilities.circle_service,
        member_registration: capabilities.member_registration,
        server_forum: capabilities.server_forum,
        service_gateway: capabilities.service_gateway,
    }
}

fn validate_request<T>(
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
        .child(random_hex(8)?)
        .map_err(|_| "desktop.trace_unavailable")
}

fn failed_response<T>(
    trace: TraceContext,
    command_id: String,
    code: &'static str,
    category: ErrorCategory,
    retryability: Retryability,
    current_revision: Option<u64>,
) -> Result<CommandResponseEnvelope<T>, &'static str> {
    let mut error = ErrorEnvelope::new(
        code,
        category,
        format!("error.{code}"),
        retryability,
        ErrorSeverity::Warning,
        trace.trace_id.clone(),
    )
    .map_err(|_| "desktop.error_envelope_unavailable")?;
    error.current_revision = current_revision;
    CommandResponseEnvelope::failed(trace, command_id, error)
        .map_err(|_| "desktop.response_envelope_unavailable")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use yichen_contracts::{CommandOutcome, RuntimeModeChangeRequest};

    use super::*;
    use crate::ipc::fresh_trace;

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-desktop-mode-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create test root");
            Self(path.canonicalize().expect("canonical test root"))
        }

        fn layout(&self) -> DataRootLayout {
            DataRootLayout::initialize(
                &std::env::current_exe().expect("current executable"),
                Some(&self.0.join("data")),
            )
            .expect("data root")
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove test root");
        }
    }

    #[test]
    fn status_observation_does_not_wait_for_mode_changes() {
        let root = TestRoot::new();
        let state = DesktopModeState::new(&root.layout()).expect("mode state");
        assert_eq!(state.try_personal_beichen_available(), Ok(true));
        let mut controller = state.controller.lock().expect("controller");
        assert_eq!(
            state.try_personal_beichen_available(),
            Err("system_job_status.mode_busy")
        );
        controller
            .change_mode(DomainRuntimeMode::Server)
            .expect("change mode");
        drop(controller);
        assert_eq!(
            state.try_personal_beichen_available(),
            state.personal_beichen_available()
        );
    }

    #[test]
    fn mode_commands_require_authentication_and_persist_revisioned_changes() {
        let root = TestRoot::new();
        let layout = root.layout();
        let state = DesktopModeState::new(&layout).expect("mode state");
        let locked = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "mode-status-locked",
            RUNTIME_MODE_STATUS_COMMAND,
            RuntimeModeStatusRequest {},
        )
        .expect("locked request");
        let locked = state.handle_status(locked, false).expect("locked response");
        let CommandOutcome::Failed { error } = locked.outcome else {
            panic!("locked request must fail");
        };
        assert_eq!(error.code, "identity.authentication_required");

        let status = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "mode-status-authenticated",
            RUNTIME_MODE_STATUS_COMMAND,
            RuntimeModeStatusRequest {},
        )
        .expect("status request");
        let status = state.handle_status(status, true).expect("status response");
        let CommandOutcome::Succeeded { data: status } = status.outcome else {
            panic!("authenticated status must succeed");
        };
        assert_eq!(status.mode, ContractRuntimeMode::Personal);
        assert_eq!(status.revision, 0);

        let change = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "mode-change-server",
            RUNTIME_MODE_CHANGE_COMMAND,
            RuntimeModeChangeRequest {
                mode: ContractRuntimeMode::Server,
                expected_revision: 0,
            },
        )
        .expect("change request");
        let changed = state.handle_change(change, true).expect("change response");
        let CommandOutcome::Succeeded { data: changed } = changed.outcome else {
            panic!("mode change must succeed");
        };
        assert_eq!(changed.outcome, RuntimeModeChangeOutcome::Changed);
        assert_eq!(changed.status.revision, 1);
        assert!(changed.status.capability_policy.personal_workspace);
        assert!(state.personal_beichen_available().expect("mode policy"));
        assert!(state.workspace_client_available().expect("mode policy"));
        assert!(changed.status.capability_policy.circle_service);

        let stale = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "mode-change-stale",
            RUNTIME_MODE_CHANGE_COMMAND,
            RuntimeModeChangeRequest {
                mode: ContractRuntimeMode::Hybrid,
                expected_revision: 0,
            },
        )
        .expect("stale request");
        let stale = state.handle_change(stale, true).expect("stale response");
        let CommandOutcome::Failed { error } = stale.outcome else {
            panic!("stale change must fail");
        };
        assert_eq!(error.code, "conflict.revision_mismatch");
        assert_eq!(error.current_revision, Some(1));

        let reopened = DesktopModeState::new(&layout).expect("reopen mode state");
        let status = CommandEnvelope::new(
            fresh_trace().expect("trace"),
            "mode-status-reopened",
            RUNTIME_MODE_STATUS_COMMAND,
            RuntimeModeStatusRequest {},
        )
        .expect("reopened request");
        let status = reopened
            .handle_status(status, true)
            .expect("reopened response");
        let CommandOutcome::Succeeded { data: status } = status.outcome else {
            panic!("reopened status must succeed");
        };
        assert_eq!(status.mode, ContractRuntimeMode::Server);
        assert_eq!(status.revision, 1);
    }
}
