use super::*;
use super::super::shutdown_owner::SourceWorkContinuation;
use yichen_interconnect::{PinnedServerCertificate, binary_data::{BinaryDataClient, BinaryDataError, BinaryDataLimits}};
use yichen_interconnect::binary_data::BinaryRangeTransportEvent;
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CoreError};
use yichen_transfer::scheduler::{ScheduledTransfer, TrafficClass};

pub(super) struct Driver {
    pub app: AppHandle,
    pub selected: SelectedServer,
    pub continuation: Option<SourceWorkContinuation>,
    endpoint: Option<SocketAddr>,
    pinned: Option<PinnedServerCertificate>,
    control_interruption: Option<BinaryRangeTransportEvent>,
}
impl Driver {
    pub fn new(app: &AppHandle, selected: SelectedServer) -> Self {
        Self { app: app.clone(), selected, continuation: None, endpoint: None, pinned: None, control_interruption: None }
    }
    pub fn check(&self) -> Result<(), &'static str> {
        self.app.state::<DesktopIdentityState>().check_interconnect_scope(&self.selected.scope)?;
        self.selected.check_workspace(&self.app.state::<crate::workspace_directory::DesktopWorkspaceState>())?;
        if WorkspaceConnectionStore::load(&self.selected.scope.profile)?.iter()
            .find(|known| known.workspace_id == self.selected.known.workspace_id) != Some(&self.selected.known) {
            return Err("remote.request_context_changed");
        }
        Ok(())
    }
    pub fn stopped(&self) -> bool {
        self.app.state::<DesktopInterconnectState>().keepalive_stopped.load(Ordering::Acquire)
    }
    pub fn range_admission(&self) -> Result<(), &'static str> {
        self.check()?;
        if self.stopped() { return Err("interconnect.runtime_stopped"); }
        Ok(())
    }
    pub fn action(&mut self, action: &Action) -> Result<Response, &'static str> {
        self.control_interruption = None;
        self.check()?;
        let runtime = self.app.state::<DesktopInterconnectState>();
        let identity = self.app.state::<DesktopIdentityState>();
        let control = super::super::transfer_client_runtime::manage_registered(&identity, &runtime,
            &self.selected.known, &self.selected.scope, action, self.continuation.as_ref())?;
        let super::super::transfer_client_runtime::NativeTransferControl { endpoint, pinned, response, projection_update, transport_interruption } = control;
        self.control_interruption = transport_interruption;
        self.endpoint = Some(endpoint);
        self.pinned = Some(pinned);
        super::super::workspace_transfer_commands::apply_control_result(&self.app, &mut self.selected, response, projection_update,
            !matches!(action, Action::Query { .. } | Action::VerifiedRanges { .. } | Action::Queue { .. }))
    }
    pub fn transport_result(&self, mut result: Result<TurnOutcome, RunError>) -> Result<TurnOutcome, RunError> {
        if let Err(error) = &mut result && let Some(event) = self.control_interruption
            && !self.stopped() && self.check().is_ok() {
            error.network_loss = true;
            error.interruption = Some(event);
        }
        result
    }
    pub fn query(&mut self, identity: &UnifiedTransferIdentity) -> Result<Response, &'static str> {
        self.action(&Action::Query { identity: identity.clone() })
    }
    pub fn ticket(&mut self, response: Response) -> Result<(TransferTaskBinding, TransferTaskTicket), &'static str> {
        match response {
            Response::Enqueued { binding, ticket, .. } | Response::Ticket { binding, ticket } => Ok((binding, ticket)),
            Response::Task { task, acceptance: None, receipt: None } => {
                self.range_admission()?;
                let action = match task.state {
                    UnifiedTransferState::Disconnected => Action::Resume { identity: task.identity, expected_revision: task.revision },
                    UnifiedTransferState::Admitted | UnifiedTransferState::Transferring => Action::RenewTicket { identity: task.identity },
                    UnifiedTransferState::Paused => return Err("transfer.paused"),
                    UnifiedTransferState::Revoked => return Err("transfer.revoked"),
                    _ => return Err("transfer.invalid_state"),
                };
                let response = self.action(&action)?;
                match response {
                    Response::Ticket { binding, ticket } => Ok((binding, ticket)),
                    _ => Err("remote.response_binding_invalid"),
                }
            }
            _ => Err("remote.response_binding_invalid"),
        }
    }
    pub fn binary(&self) -> Result<(tokio::runtime::Runtime, BinaryDataClient), RunError> {
        self.range_admission()?;
        let io = tokio::runtime::Builder::new_multi_thread().worker_threads(1).max_blocking_threads(2).enable_all().build()
            .map_err(|_| RunError::from("transfer.storage_unavailable"))?;
        let binary = io.block_on(BinaryDataClient::connect(self.endpoint.ok_or("remote.response_binding_invalid")?,
            self.pinned.as_ref().ok_or("remote.response_binding_invalid")?, BinaryDataLimits::default()))
            .map_err(RunError::binary)?;
        Ok((io, binary))
    }
    pub fn scheduled(&self, binding: &TransferTaskBinding) -> Result<ScheduledTransfer, &'static str> {
        let TransferActor::ServerMember { member_id, device_id } = &binding.context.actor
            else { return Err("remote.response_binding_invalid"); };
        if device_id != &self.selected.scope.native.device_id
            || Some(member_id) != self.selected.known.member_card.as_ref().map(|card| &card.claims.member_id) {
            return Err("remote.response_binding_invalid");
        }
        Ok(ScheduledTransfer { transfer_id: super::super::transfer_host_runtime::operation_digest(&binding.descriptor.identity)
            .map_err(super::super::transfer_host_runtime::control_error)?, source_id: binding.context.source_id.clone(),
            principal_id: member_id.clone(), class: TrafficClass::Bulk, quantum_bytes: binding.descriptor.chunk_bytes })
    }
    pub fn guard(&self, binding: &TransferTaskBinding) -> Arc<ReceiverGuard> {
        self.guard_for(&binding.descriptor, &binding.context)
    }
    pub fn guard_for(&self, descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext) -> Arc<ReceiverGuard> {
        Arc::new(ReceiverGuard { app: self.app.clone(), scope: self.selected.scope.clone(), known: self.selected.known.clone(),
            descriptor: descriptor.clone(), context: context.clone(), workspace_scope: self.selected.workspace_scope.clone(),
            task_source_scope: self.selected.task_source_scope.clone() })
    }
    pub fn terminal_pause(&mut self, identity: &UnifiedTransferIdentity) -> Result<(), &'static str> {
        let Response::Task { task, acceptance, .. } = self.query(identity)? else { return Err("remote.response_binding_invalid"); };
        if acceptance.is_none() && matches!(task.state, UnifiedTransferState::Admitted | UnifiedTransferState::Transferring | UnifiedTransferState::Disconnected) {
            self.action(&Action::Pause { identity: identity.clone(), expected_revision: task.revision })?;
        }
        Ok(())
    }
}

pub(super) struct ReceiverGuard {
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
    known: KnownWorkspaceConnection,
    workspace_scope: crate::workspace_directory::RemoteWorkspaceScope,
    task_source_scope: Option<crate::workspace_directory::TaskSourceScope>,
    descriptor: UnifiedTransferDescriptor,
    context: AuthenticatedTransferContext,
}
impl AuthorizationGuard for ReceiverGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        _: AuthorizationPoint) -> Result<(), CoreError> {
        if descriptor != &self.descriptor || context != &self.context {
            return Err(CoreError::Conflict);
        }
        self.app.state::<DesktopIdentityState>().check_interconnect_scope(&self.scope).map_err(|_| CoreError::Revoked)?;
        let workspaces = self.app.state::<crate::workspace_directory::DesktopWorkspaceState>();
        match &self.task_source_scope {
            Some(scope) => workspaces.check_task_source_scope(scope),
            None => workspaces.check_remote_scope(&self.workspace_scope),
        }.map_err(|_| CoreError::Revoked)?;
        if WorkspaceConnectionStore::load(&self.scope.profile).map_err(|_| CoreError::StorageUnavailable)?
            .iter().find(|known| known.workspace_id == self.known.workspace_id) != Some(&self.known) {
            return Err(CoreError::Revoked);
        }
        Ok(())
    }
}

pub(super) struct RunError {
    pub code: &'static str,
    pub network_loss: bool,
    pub retryable_transport: bool,
    pub interruption: Option<BinaryRangeTransportEvent>,
}
impl From<&'static str> for RunError {
    fn from(code: &'static str) -> Self {
        Self { code, network_loss: false, retryable_transport: false, interruption: None }
    }
}
impl RunError {
    pub fn binary(error: BinaryDataError) -> Self {
        let network_loss = matches!(error, BinaryDataError::TransportInterrupted);
        let retryable_transport = network_loss || matches!(error, BinaryDataError::Timeout);
        Self { code: super::super::appearance_binary_client::map_binary_error(error), network_loss, retryable_transport,
            interruption: network_loss.then(BinaryRangeTransportEvent::observe_now).flatten() }
    }
    pub fn core(error: CoreError) -> Self { super::super::transfer_host_runtime::control_error(error).into() }
}
pub(super) fn file_error(error: FileError) -> &'static str {
    match error {
        FileError::InvalidRequest => "local_files.invalid_request", FileError::Denied => "local_files.denied",
        FileError::NotFound => "local_files.not_found", FileError::StaleReference => "local_files.stale_reference",
        FileError::BrowseLocationChanged => "local_files.browse_location_changed",
        FileError::Conflict => "local_files.conflict", FileError::Unavailable => "local_files.unavailable",
        FileError::SourceUnsupported => "local_files.source_unsupported", FileError::SourceUnavailable => "local_files.source_unavailable",
        FileError::StorageUnavailable => "local_files.storage_unavailable", FileError::StorageIntegrity => "local_files.storage_integrity",
        FileError::IntakeUncertain => "local_files.intake_uncertain", FileError::EffectUncertain => "local_files.effect_uncertain",
        FileError::LimitExceeded => "local_files.limit_exceeded",
    }
}
