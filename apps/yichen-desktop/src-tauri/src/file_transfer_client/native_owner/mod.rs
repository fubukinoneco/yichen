//! Personal native producers compose the original file owner and canonical
//! journal. They use no Server identity, wire ticket or second task queue.
use super::*;
use super::Configuration as ClientConfiguration;
use crate::local_file_runtime::{CapturedLocalFileDomain, captured_owner_domain};
use crate::postgres::DesktopPostgresState;
use super::super::shutdown_owner::{RegisteredSourceWork, SourceWorkContinuation};
use yichen_contracts::{TransferChecksumAlgorithm, WorkspaceTransferTaskRequest};
use yichen_local_files::UploadPreparationSource;
use yichen_transfer::{CanonicalTransferTask, CanonicalTransferWorkerLease, PersistedTransferSession,
    PostgresTransferStore, SharedTransferScheduler, TaskVisibility};
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError,
    SourceSnapshot, TransferSink};

mod submission;
mod execution;
mod guard;
mod cancellation;
#[cfg(test)]
mod tests;

const TASK_LIFETIME_MS: u64 = 24 * 60 * 60 * 1_000;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Configuration {
    identity: UnifiedTransferIdentity,
    request_sha256: String,
}

#[derive(Default)]
pub(super) struct WorkerTail(Mutex<Option<Arc<Mutex<CanonicalTransferWorkerLease>>>>);

pub(super) struct Owner {
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
    domain: CapturedLocalFileDomain,
    context: AuthenticatedTransferContext,
    journal: Arc<PostgresTransferStore>,
    scheduler: SharedTransferScheduler,
}

struct Io {
    session: PersistedTransferSession,
    source: SharedSource,
    sink: LocalFileTransferSink,
}

#[derive(Clone)]
struct SharedSource(Arc<Mutex<LocalFileTransferSource>>);
impl SharedSource {
    fn new(source: LocalFileTransferSource) -> Self { Self(Arc::new(Mutex::new(source))) }
    fn qualify(&self, object: &TransferObjectRef) -> Result<(), CoreError> {
        self.0.lock().map_err(|_| CoreError::SourceUnavailable)?
            .qualify_native_owner_read(object).map_err(native_file_error)
    }
}
impl TransferSource for SharedSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        self.0.lock().map_err(|_| CoreError::SourceUnavailable)?.describe()
    }
    fn read_chunk(&mut self, object: &TransferObjectRef, offset: u64, length: u32)
        -> Result<Vec<u8>, CoreError> {
        self.0.lock().map_err(|_| CoreError::SourceUnavailable)?.read_chunk(object, offset, length)
    }
}

impl Owner {
    pub(super) fn capture(app: &AppHandle, source_id: &str) -> Result<Option<Arc<Self>>, &'static str> {
        let Some(scope) = super::super::workspace_transfer_commands::capture_personal_source(app, source_id)? else {
            return Ok(None);
        };
        Self::for_scope(app, scope).map(Some)
    }

    fn for_scope(app: &AppHandle, scope: AuthenticatedInterconnectScope) -> Result<Arc<Self>, &'static str> {
        let context = super::super::transfer_host_runtime::native_file_owner_context(&scope).map_err(control_error)?;
        let domain = captured_owner_domain(app, &scope).map_err(file_error)?;
        let journal = app.state::<DesktopPostgresState>()
            .transfers_for_workspace(scope.profile.workspace_database_key())?;
        let scheduler = app.state::<super::super::DesktopTransferHostState>().scheduler();
        let owner = Arc::new(Self { app: app.clone(), scope, domain, context, journal, scheduler });
        owner.check_current().map_err(control_error)?;
        Ok(owner)
    }

    fn check_current(&self) -> Result<(), CoreError> {
        self.app.state::<DesktopIdentityState>().check_interconnect_scope(&self.scope).map_err(|_| CoreError::Revoked)?;
        self.domain.validate_current_scope().map_err(native_file_error)?;
        if !matches!(&self.domain.actor, yichen_local_files::TrustedFileActor::LocalOwner {
            owner_id, personal_workspace_id, device_id } if owner_id == &self.scope.native.owner_person_id
                && personal_workspace_id == &self.context.source_id && device_id == &self.scope.native.device_id)
            || super::super::transfer_host_runtime::native_file_owner_context(&self.scope)? != self.context {
            return Err(CoreError::AuthorizationDenied);
        }
        let current = self.app.state::<DesktopPostgresState>()
            .transfers_for_workspace(self.scope.profile.workspace_database_key()).map_err(|_| CoreError::StorageUnavailable)?;
        if !Arc::ptr_eq(&current, &self.journal) { return Err(CoreError::Revoked); }
        Ok(())
    }

    fn worker_lease(&self, identity: &UnifiedTransferIdentity) -> Result<CanonicalTransferWorkerLease, CoreError> {
        self.check_current()?;
        let (client, unused) = self.app.state::<DesktopPostgresState>()
            .connect_local_file_owner_clients_for_scope(&self.scope).map_err(|_| CoreError::StorageUnavailable)?;
        drop(unused);
        let lease = CanonicalTransferWorkerLease::try_acquire(client, identity)?.ok_or(CoreError::Conflict)?;
        self.check_current()?;
        Ok(lease)
    }

    fn task(&self, configuration: &Configuration) -> Result<CanonicalTransferTask, CoreError> {
        self.check_current()?;
        let task = self.journal.canonical_task(&configuration.identity)?.ok_or(CoreError::Conflict)?;
        qualify_task(&self.context, configuration, &task)?;
        self.check_current()?;
        Ok(task)
    }

    fn view(&self, identity: &UnifiedTransferIdentity) -> Result<WorkspaceTransferTaskView, &'static str> {
        self.check_current().map_err(control_error)?;
        let source = super::super::CapturedNativeTransferSource::capture(&self.app, &self.scope, &self.context.source_id)?
            .ok_or("transfer.source_unavailable")?;
        source.query(&WorkspaceTransferTaskRequest { workspace_id: self.context.source_id.clone(), identity: identity.clone() })
    }
}

fn qualify_task(context: &AuthenticatedTransferContext, configuration: &Configuration,
    task: &CanonicalTransferTask) -> Result<(), CoreError> {
    qualify_descriptor(context, &task.descriptor)?;
    if task.descriptor.identity != configuration.identity || task.actor != context.actor
        || task.request_sha256 != configuration.request_sha256 || task.visibility != TaskVisibility::Private
        || task.purpose.is_some() || task.receiver_intent.is_some() || task.receiver_acceptance.is_some()
        || task.accepted_sequence == 0 || task.revision == 0 {
        return Err(CoreError::Conflict);
    }
    task.progress.validate(&task.descriptor)
}

fn qualify_descriptor(context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor)
    -> Result<(), CoreError> {
    context.validate().map_err(|_| CoreError::InvalidContract)?;
    validate_descriptor_limits(descriptor, CoreLimits::default())?;
    if !matches!(context.actor, TransferActor::LocalCaller { .. })
        || descriptor.identity.source_id != context.source_id
        || !matches!(descriptor.direction, TransferDirection::Upload | TransferDirection::Download)
        || descriptor.source.domain != "system.local_file_manager"
        || descriptor.sink.domain != "system.local_file_manager" {
        return Err(CoreError::AuthorizationDenied);
    }
    Ok(())
}

fn terminal(state: UnifiedTransferState) -> bool {
    matches!(state, UnifiedTransferState::Completed | UnifiedTransferState::Failed
        | UnifiedTransferState::Cancelled | UnifiedTransferState::Revoked)
}
fn control_error(error: CoreError) -> &'static str { super::super::transfer_host_runtime::control_error(error) }
fn native_file_error(error: FileError) -> CoreError { super::super::transfer_host_runtime::native_file_error(error) }

pub(super) use submission::{start_upload, start_download};
pub(super) use execution::resume;
pub(super) use cancellation::{cancel, can_cancel, retain_cancel_controls};

pub(super) fn discover(app: &AppHandle, scope: &AuthenticatedInterconnectScope, after: u64) -> Result<u64, &'static str> {
    let context = super::super::transfer_host_runtime::native_file_owner_context(scope).map_err(control_error)?;
    let journal = app.state::<DesktopPostgresState>().transfers_for_workspace(scope.profile.workspace_database_key())?;
    let rows = journal.local_caller_private_canonical_tasks(&context, after, 8).map_err(control_error)?;
    let next = if rows.len() == 8 { rows.last().expect("bounded nonempty page").accepted_sequence } else { 0 };
    let candidates: Vec<_> = rows.into_iter().filter(|task| (!terminal(task.progress.state)
        || task.progress.state == UnifiedTransferState::Cancelled)
        && task.progress.state != UnifiedTransferState::Paused
        && task.purpose.is_none() && task.receiver_intent.is_none()
        && qualify_descriptor(&context, &task.descriptor).is_ok()).collect();
    if candidates.is_empty() { return Ok(next); }
    let owner = Owner::for_scope(app, scope.clone())?;
    for task in candidates {
        let configuration = Configuration { identity: task.descriptor.identity.clone(), request_sha256: task.request_sha256.clone() };
        qualify_task(&context, &configuration, &task).map_err(control_error)?;
        let qualification = if task.progress.state == UnifiedTransferState::Cancelled {
            cancellation::cleanup_due(&owner, &task)
        } else { execution::qualify_discovery(&owner, &task).map(|_| true).map_err(native_file_error) };
        let due = match qualification {
            Ok(due) => due,
            Err(error) => {
            crate::interconnect_debug::record("file_transfer.native_discovery", Some(control_error(error)), 0, None, None);
            continue;
            }
        };
        if !due { continue; }
        let entry = app.state::<DesktopInterconnectState>().file_transfers.reserve_original(scope,
            &context.source_id, &configuration.identity.idempotency_key, None)?;
        submission::bind_entry(&entry, configuration)?;
        let mut execution = entry.execution.lock().map_err(|_| "transfer.storage_unavailable")?;
        if task.progress.state == UnifiedTransferState::Cancelled {
            entry.cancelled.store(true, Ordering::Release);
            execution.terminal = false;
            execution.enabled = true;
        } else if !execution.terminal { execution.enabled = true; }
    }
    owner.check_current().map_err(control_error)?;
    Ok(next)
}
