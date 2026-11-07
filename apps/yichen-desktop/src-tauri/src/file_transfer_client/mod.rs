//! Native composition of the one canonical task, picker and file owner. The
//! RAM registry owns only running threads/original requests, never progress.
use super::*;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicUsize;
use yichen_contracts::{AuthenticatedTransferContext, TransferActor, TransferCommitReceipt, TransferDirection,
    TransferEnqueueRequest, TransferManagementRequest as Action, TransferManagementResponse as Response,
    TransferObjectRef, TransferResourceRequest, TransferTaskBinding, TransferTaskTicket,
    UnifiedTransferDescriptor, UnifiedTransferIdentity, UnifiedTransferState,
    WorkspaceTransferDownloadDestinationChoice as DestinationChoice, WorkspaceTransferDownloadRequest,
    WorkspaceTransferTaskView, WorkspaceTransferUploadRequest};
use yichen_local_files::{DownloadPreparationSource, DownloadPreparationState, DownloadReceiverPreparation,
    FileError, FileTransferLimits, LocalFileTransferSink, LocalFileTransferSource, NativeFileTransferRequestBinding,
    NativeFileUploadFinishIntent};
use yichen_transfer::core::{CoreLimits, TransferSource};
use yichen_transfer::{select_new_transfer_chunk_bytes, validate_descriptor_limits};
use super::workspace_transfer_commands::SelectedServer;

mod driver;
mod upload;
mod download;
mod recovery;
mod native_owner;
use driver::{Driver, RunError, file_error};

const CLIENT_WORKER_LIMIT: usize = 8;
const ASSOCIATION_LIMIT: usize = 128;

#[derive(Default)]
pub(super) struct FileTransferClients(Arc<ClientRegistry>);
#[derive(Default)]
struct ClientRegistry {
    entries: Mutex<BTreeMap<String, Arc<ClientEntry>>>,
    running: AtomicUsize,
    scan: Mutex<recovery::Scan>,
    #[cfg(test)]
    before_finish: Mutex<Option<Arc<super::transfer_host_runtime::FileConsumerTestGate>>>,
    #[cfg(test)]
    maintenance_clock: Mutex<Option<u64>>,
}
#[cfg(test)]
pub(super) struct FileConsumerMaintenanceClock(Arc<ClientRegistry>);
#[cfg(test)]
impl Drop for FileConsumerMaintenanceClock {
    fn drop(&mut self) { self.0.maintenance_clock.lock().unwrap().take(); }
}
struct ClientEntry {
    operation_id: String,
    input: Option<Value>,
    configuration: Mutex<Option<Configuration>>,
    execution: Mutex<Execution>,
    running: AtomicBool,
    cancelled: Arc<AtomicBool>,
}
#[derive(Clone)]
enum Configuration {
    Server(NativeFileTransferRequestBinding),
    Owner(native_owner::Configuration),
}
impl Configuration {
    fn server(&self) -> Result<&NativeFileTransferRequestBinding, &'static str> {
        match self { Self::Server(binding) => Ok(binding), Self::Owner(_) => Err("transfer.conflict") }
    }
    fn server_mut(&mut self) -> Result<&mut NativeFileTransferRequestBinding, &'static str> {
        match self { Self::Server(binding) => Ok(binding), Self::Owner(_) => Err("transfer.conflict") }
    }
}
struct Execution {
    enabled: bool,
    due: Instant,
    failures: u32,
    connection: yichen_local_files::NativeReceiverConnectionState,
    last_transport_success: u64,
    terminal: bool,
}
impl Default for Execution {
    fn default() -> Self { Self { enabled: true, due: Instant::now(), failures: 0,
        connection: yichen_local_files::NativeReceiverConnectionState::Recovering, last_transport_success: 0, terminal: false } }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum TurnOutcome { Again, AwaitingSource, Terminal, Stopped }

struct WorkerLease {
    registry: Arc<ClientRegistry>,
    entry: Arc<ClientEntry>,
    outcome: Arc<Mutex<Option<Result<TurnOutcome, RunError>>>>,
}
impl Drop for WorkerLease {
    fn drop(&mut self) {
        let outcome = self.outcome.lock().unwrap_or_else(|p| p.into_inner()).take();
        let mut execution = self.entry.execution.lock().unwrap_or_else(|p| p.into_inner());
        match outcome {
            Some(Ok(TurnOutcome::Again)) => { execution.enabled = true; execution.due = Instant::now() + Duration::from_secs(1); }
            Some(Ok(TurnOutcome::AwaitingSource)) => { execution.enabled = true; execution.due = Instant::now() + Duration::from_secs(30); }
            Some(Ok(TurnOutcome::Terminal)) => { execution.enabled = false; execution.terminal = true; }
            Some(Err(error)) if error.code == "transfer.paused" => {
                execution.enabled = false;
                execution.connection = yichen_local_files::NativeReceiverConnectionState::ManuallyPaused;
            }
            Some(Err(error)) if error.network_loss || error.retryable_transport || matches!(error.code, "transfer.effect_uncertain" | "remote.mutation_effect_uncertain"
                | "local_files.effect_uncertain" | "local_files.intake_uncertain" | "local_files.conflict"
                | "transfer.conflict" | "remote.control_busy" | "remote.response_receive_failed" | "remote.request_send_failed") => {
                execution.enabled = true;
                execution.failures = execution.failures.saturating_add(1);
                execution.due = Instant::now() + Duration::from_secs(1_u64 << execution.failures.min(6));
            }
            None => {
                execution.enabled = !execution.terminal
                    && execution.connection != yichen_local_files::NativeReceiverConnectionState::ManuallyPaused
                    && self.entry.configuration.lock().unwrap_or_else(|p| p.into_inner()).is_some();
                execution.due = Instant::now() + Duration::from_secs(2);
            }
            _ => execution.enabled = false,
        }
        if self.entry.cancelled.load(Ordering::Acquire) && !execution.terminal {
            execution.enabled = true;
            execution.due = Instant::now() + Duration::from_secs(1);
        }
        // A panic/failed spawn is not business success. The original durable
        // association stays available; only actual join drops this running lease.
        self.entry.running.store(false, Ordering::Release);
        self.registry.running.fetch_sub(1, Ordering::AcqRel);
    }
}
impl FileTransferClients {
    #[cfg(test)]
    pub(super) fn fixture_maintenance_clock(&self, now: u64) -> FileConsumerMaintenanceClock {
        assert!(self.0.maintenance_clock.lock().unwrap().replace(now).is_none());
        FileConsumerMaintenanceClock(self.0.clone())
    }
    #[cfg(test)]
    pub(super) fn fixture_execution(&self, operation: &str) -> Option<(bool, bool, bool)> {
        let entries = self.0.entries.lock().unwrap();
        let entry = entries.values().find(|entry| entry.operation_id == operation)?;
        let execution = entry.execution.lock().unwrap();
        Some((entry.running.load(Ordering::Acquire), execution.enabled, execution.terminal))
    }
    #[cfg(test)]
    pub(super) fn fixture_due_now(&self, operation: &str) {
        let entries = self.0.entries.lock().unwrap();
        if let Some(entry) = entries.values().find(|entry| entry.operation_id == operation) {
            entry.execution.lock().unwrap().due = Instant::now();
        }
    }
    #[cfg(test)]
    pub(super) fn set_before_finish_gate(&self, gate: Arc<super::transfer_host_runtime::FileConsumerTestGate>) {
        assert!(self.0.before_finish.lock().unwrap().replace(gate).is_none());
    }
    #[cfg(test)]
    fn fixture_before_finish(&self, operation: &str) -> bool {
        let gate = self.0.before_finish.lock().unwrap().clone();
        gate.is_some_and(|gate| gate.pause_once(operation, None))
    }
    fn key(scope: &AuthenticatedInterconnectScope, source_id: &str, operation: &str) -> String {
        let bytes = serde_json::to_vec(&(&scope.epoch, source_id,
            &scope.native.device_id, operation)).expect("string tuple serializes");
        hex(&Sha256::digest(bytes))
    }
    fn reserve(&self, selected: &SelectedServer, operation: &str, input: Option<Value>)
        -> Result<Arc<ClientEntry>, &'static str> {
        self.reserve_original(&selected.scope, &selected.known.workspace_id, operation, input)
    }
    fn reserve_original(&self, scope: &AuthenticatedInterconnectScope, source_id: &str, operation: &str, input: Option<Value>)
        -> Result<Arc<ClientEntry>, &'static str> {
        let key = Self::key(scope, source_id, operation);
        let mut entries = self.0.entries.lock().map_err(|_| "transfer.storage_unavailable")?;
        if let Some(entry) = entries.get(&key) {
            if input.is_some() && entry.input.is_some() && entry.input != input { return Err("transfer.conflict"); }
            return Ok(entry.clone());
        }
        if entries.len() >= ASSOCIATION_LIMIT {
            let retired = entries.iter().find_map(|(key, entry)| {
                (!entry.running.load(Ordering::Acquire) && entry.execution.try_lock().is_ok_and(|state| !state.enabled))
                    .then(|| key.clone())
            });
            if let Some(key) = retired { entries.remove(&key); }
        }
        if entries.len() >= ASSOCIATION_LIMIT { return Err("transfer.limited"); }
        let entry = Arc::new(ClientEntry { operation_id: operation.into(), input,
            configuration: Mutex::new(None), execution: Mutex::new(Execution::default()),
            running: AtomicBool::new(false), cancelled: Arc::new(AtomicBool::new(false)) });
        entries.insert(key, entry.clone());
        Ok(entry)
    }
    fn acquire(&self, entry: &Arc<ClientEntry>) -> Result<WorkerLease, &'static str> {
        if entry.running.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return Err("transfer.conflict");
        }
        if self.0.running.fetch_update(Ordering::AcqRel, Ordering::Acquire,
            |running| (running < CLIENT_WORKER_LIMIT).then_some(running + 1)).is_err() {
            entry.running.store(false, Ordering::Release);
            return Err("transfer.limited");
        }
        Ok(WorkerLease { registry: self.0.clone(), entry: entry.clone(), outcome: Arc::new(Mutex::new(None)) })
    }
}
impl ClientEntry {
    fn bind_descriptor(&self, driver: &mut Driver, descriptor: &UnifiedTransferDescriptor) -> Result<(), &'static str> {
        let domain = crate::local_file_runtime::captured_owner_domain(&driver.app, &driver.selected.scope).map_err(file_error)?;
        driver.check()?;
        domain.manager.bind_native_transfer_descriptor(&domain.actor, &self.operation_id, descriptor).map_err(file_error)?;
        driver.selected.retain_accepted_task(&driver.app, descriptor)?;
        driver.check()?;
        let mut configuration = self.configuration.lock().map_err(|_| "transfer.storage_unavailable")?;
        let current = configuration.as_mut().ok_or("transfer.conflict")?.server_mut()?;
        if current.descriptor.as_ref().is_some_and(|old| old != descriptor) { return Err("transfer.conflict"); }
        current.descriptor = Some(descriptor.clone());
        Ok(())
    }
}

pub(super) fn start_upload(app: &AppHandle, request: &WorkspaceTransferUploadRequest) -> Result<WorkspaceTransferTaskView, &'static str> {
    request.validate().map_err(|_| "transfer.invalid_request")?;
    if let Some(owner) = native_owner::Owner::capture(app, &request.workspace_id)? {
        return native_owner::start_upload(owner, request);
    }
    let selected = super::workspace_transfer_commands::capture(app, &request.workspace_id)?;
    let runtime = app.state::<DesktopInterconnectState>();
    let mut activity = runtime.register_owned_source_work()?;
    let entry = runtime.file_transfers.reserve(&selected, &request.operation_id,
        Some(serde_json::to_value(request).map_err(|_| "transfer.invalid_request")?))?;
    let lease = runtime.file_transfers.acquire(&entry)?;
    let mut driver = Driver::new(app, selected);
    let path = app.state::<crate::file_picker::DesktopFilePickerState>().resolve_native_transfer_selection(
        &driver.selected.scope.native.owner_person_id, &driver.selected.scope.epoch, &request.picker_item_ref,
        yichen_contracts::FileReferenceKind::File, ipc::unix_time_ms()?)?;
    driver.range_admission()?;
    let domain = crate::local_file_runtime::captured_owner_domain(app, &driver.selected.scope).map_err(file_error)?;
    let source = domain.manager.prepare_selected_file_source(&domain.actor, &request.operation_id,
        &path, FileTransferLimits::default(), ipc::unix_time_ms()?).map_err(file_error)?;
    let snapshot = source.describe().map_err(super::transfer_host_runtime::control_error)?;
    let chunk_bytes = request_chunk_bytes(&entry, &domain, snapshot.total_bytes)?;
    let enqueue = TransferEnqueueRequest { operation_id: request.operation_id.clone(), chunk_bytes,
        resource: TransferResourceRequest::FileUpload { parent_ref: request.parent_ref.clone(), name: request.name.clone(),
            overwrite: None, source: snapshot.object, total_bytes: snapshot.total_bytes } };
    bind_request(&mut driver, &entry, enqueue)?;
    let response = match send_original(&mut driver, &entry) {
        Ok(response) => response,
        Err(code) => {
            *lease.outcome.lock().unwrap_or_else(|p| p.into_inner()) = Some(driver.transport_result(Err(code.into())));
            return Err(code);
        }
    };
    let view = response_view(&request.workspace_id, &response)?;
    if let Some(identity) = response_identity(&response) {
        driver.continuation = Some(activity.continuation(&driver.selected.scope, identity)?);
    }
    let outcome = lease.outcome.clone();
    activity = activity.hold_tail(lease);
    let operation_entry = entry.clone();
    runtime.spawn_owned_source_worker(activity, move || {
        let result = upload::run(&mut driver, &operation_entry, response, source);
        let result = driver.transport_result(result);
        if let Err(error) = &result { crate::interconnect_debug::record("file_transfer.upload", Some(error.code), 0, None, None); }
        *outcome.lock().unwrap_or_else(|p| p.into_inner()) = Some(result);
    })?;
    Ok(view)
}

pub(super) fn start_download(app: &AppHandle, request: &WorkspaceTransferDownloadRequest) -> Result<WorkspaceTransferTaskView, &'static str> {
    request.validate().map_err(|_| "transfer.invalid_request")?;
    if let Some(owner) = native_owner::Owner::capture(app, &request.workspace_id)? {
        return native_owner::start_download(owner, request);
    }
    let selected = super::workspace_transfer_commands::capture(app, &request.workspace_id)?;
    let runtime = app.state::<DesktopInterconnectState>();
    let mut activity = runtime.register_owned_source_work()?;
    let entry = runtime.file_transfers.reserve(&selected, &request.operation_id,
        Some(serde_json::to_value(request).map_err(|_| "transfer.invalid_request")?))?;
    let lease = runtime.file_transfers.acquire(&entry)?;
    let mut driver = Driver::new(app, selected);
    let destination_choice = request.destination_choice.unwrap_or(DestinationChoice::CreateNew);
    let path = app.state::<crate::file_picker::DesktopFilePickerState>().resolve_native_transfer_selection(
        &driver.selected.scope.native.owner_person_id, &driver.selected.scope.epoch, &request.destination_item_ref,
        download_destination_kind(destination_choice), ipc::unix_time_ms()?)?;
    validate_download_destination_name(destination_choice, &path, &request.name)?;
    driver.range_admission()?;
    let domain = crate::local_file_runtime::captured_owner_domain(app, &driver.selected.scope).map_err(file_error)?;
    let chunk_bytes = request_chunk_bytes(&entry, &domain, request.expected_total_bytes)?;
    let source = DownloadPreparationSource { source_id: request.workspace_id.clone(), actor: actual_actor(&driver)?,
        entry_ref: request.entry_ref.clone(), expected_revision: request.expected_revision.clone(), total_bytes: request.expected_total_bytes };
    let sink = match domain.manager.lookup_download_preparation(&domain.actor, &request.operation_id) {
        Ok(preparation) => {
            let reopen = download_preparation_reopens(preparation.state)?;
            match destination_choice {
                DestinationChoice::CreateNew => domain.manager.validate_selected_download_preparation(
                    &domain.actor, &request.operation_id, &path, &request.name, &source),
                DestinationChoice::OverwriteExisting => domain.manager.validate_selected_existing_download_preparation(
                    &domain.actor, &request.operation_id, &path, &source),
            }.map_err(file_error)?;
            if reopen {
                Some(domain.manager.reopen_download_preparation(&domain.actor, &request.operation_id, &source).map_err(file_error)?)
            } else {
                None
            }
        }
        Err(FileError::NotFound) => Some(match destination_choice {
            DestinationChoice::CreateNew => domain.manager.prepare_selected_download_receiver_durable(&domain.actor,
                &path, &request.name, &request.operation_id, &source, FileTransferLimits::default(), ipc::unix_time_ms()?),
            DestinationChoice::OverwriteExisting => domain.manager.prepare_selected_existing_download_receiver_durable(&domain.actor,
                &path, &request.operation_id, &source, FileTransferLimits::default(), ipc::unix_time_ms()?),
        }.map_err(file_error)?),
        Err(error) => return Err(file_error(error)),
    };
    let preparation = domain.manager.lookup_download_preparation(&domain.actor, &request.operation_id).map_err(file_error)?;
    let receiver = download::receiver(&driver, &preparation)?;
    let enqueue = TransferEnqueueRequest { operation_id: request.operation_id.clone(), chunk_bytes,
        resource: TransferResourceRequest::FileDownload { entry_ref: request.entry_ref.clone(),
            expected_revision: request.expected_revision.clone(), receiver } };
    bind_request(&mut driver, &entry, enqueue)?;
    let response = match send_original(&mut driver, &entry) {
        Ok(response) => response,
        Err(code) => {
            let result = driver.transport_result(Err(code.into()));
            recovery::observe_after_turn(&driver, &entry, &result);
            *lease.outcome.lock().unwrap_or_else(|p| p.into_inner()) = Some(result);
            return Err(code);
        }
    };
    let view = response_view(&request.workspace_id, &response)?;
    if let Some(identity) = response_identity(&response) { driver.continuation = Some(activity.continuation(&driver.selected.scope, identity)?); }
    let outcome = lease.outcome.clone();
    activity = activity.hold_tail(lease);
    let operation_entry = entry.clone();
    runtime.spawn_owned_source_worker(activity, move || {
        let result = download::run(&mut driver, &operation_entry, response, sink);
        let result = driver.transport_result(result);
        recovery::observe_after_turn(&driver, &operation_entry, &result);
        if let Err(error) = &result { crate::interconnect_debug::record("file_transfer.download", Some(error.code), 0, None, None); }
        *outcome.lock().unwrap_or_else(|p| p.into_inner()) = Some(result);
    })?;
    Ok(view)
}

fn download_destination_kind(choice: DestinationChoice) -> yichen_contracts::FileReferenceKind {
    match choice {
        DestinationChoice::CreateNew => yichen_contracts::FileReferenceKind::Directory,
        DestinationChoice::OverwriteExisting => yichen_contracts::FileReferenceKind::File,
    }
}
fn validate_download_destination_name(choice: DestinationChoice, path: &std::path::Path, name: &str)
    -> Result<(), &'static str> {
    if choice == DestinationChoice::OverwriteExisting && path.file_name().and_then(|name| name.to_str()) != Some(name) {
        return Err("transfer.conflict");
    }
    Ok(())
}
fn download_preparation_reopens(state: DownloadPreparationState) -> Result<bool, &'static str> {
    match state {
        DownloadPreparationState::Prepared => Ok(true),
        DownloadPreparationState::Bound => Ok(false),
        DownloadPreparationState::Retired => Err("transfer.expired"),
        DownloadPreparationState::Preparing | DownloadPreparationState::Uncertain => Err("local_files.intake_uncertain"),
    }
}

pub(super) fn schedule(app: &AppHandle) {
    recovery::schedule(app);
}

pub(super) fn cancel_personal(app: &AppHandle, request: &yichen_contracts::WorkspaceTransferCancelDownloadRequest)
    -> Result<WorkspaceTransferTaskView, &'static str> {
    request.validate().map_err(|_| "transfer.invalid_request")?;
    let owner = native_owner::Owner::capture(app, &request.workspace_id)?.ok_or("transfer.denied")?;
    native_owner::cancel(owner, request)
}

pub(super) fn personal_task_can_cancel(context: &AuthenticatedTransferContext, task: &yichen_transfer::CanonicalTransferTask) -> bool {
    native_owner::can_cancel(context, task)
}

pub(super) fn retain_personal_cancel_controls(app: &AppHandle, scope: &AuthenticatedInterconnectScope,
    context: &AuthenticatedTransferContext, rows: &[yichen_transfer::CanonicalTransferTask], views: &mut [WorkspaceTransferTaskView])
    -> Result<(), &'static str> {
    native_owner::retain_cancel_controls(app, scope, context, rows, views)
}

fn actual_actor(driver: &Driver) -> Result<TransferActor, &'static str> {
    let card = driver.selected.known.member_card.as_ref().ok_or("server.account_login_required")?;
    Ok(TransferActor::ServerMember { member_id: card.claims.member_id.clone(), device_id: driver.selected.scope.native.device_id.clone() })
}
fn request_chunk_bytes(entry: &ClientEntry, domain: &crate::local_file_runtime::CapturedLocalFileDomain,
    total_bytes: u64) -> Result<u32, &'static str> {
    let cached = entry.configuration.lock().map_err(|_| "transfer.storage_unavailable")?
        .as_ref().map(|configuration| configuration.server().cloned()).transpose()?;
    let original = match cached {
        Some(original) => Some(original),
        None => match domain.manager.lookup_native_transfer_request(&domain.actor, &entry.operation_id) {
            Ok(original) => Some(original),
            Err(FileError::NotFound) => None,
            Err(error) => return Err(file_error(error)),
        },
    };
    operation_chunk_bytes(total_bytes, original.as_ref())
}
fn operation_chunk_bytes(total_bytes: u64, original: Option<&NativeFileTransferRequestBinding>)
    -> Result<u32, &'static str> {
    if let Some(original) = original {
        original.request.validate().map_err(|_| "transfer.invalid_request")?;
        match &original.request.resource {
            TransferResourceRequest::FileUpload { total_bytes: expected, .. } if *expected != total_bytes => {
                return Err("transfer.conflict");
            }
            TransferResourceRequest::FileUpload { .. } | TransferResourceRequest::FileDownload { .. } => {}
            _ => return Err("transfer.denied"),
        }
        if let Some(descriptor) = &original.descriptor {
            validate_descriptor_limits(descriptor, CoreLimits::default()).map_err(super::transfer_host_runtime::control_error)?;
            if descriptor.total_bytes != total_bytes || descriptor.chunk_bytes != original.request.chunk_bytes {
                return Err("transfer.conflict");
            }
        }
        // The native association predates the first send. Its exact chunk is
        // part of the original request digest, including descriptor-less ACK loss.
        return Ok(original.request.chunk_bytes);
    }
    select_new_transfer_chunk_bytes(total_bytes, CoreLimits::default())
        .map_err(super::transfer_host_runtime::control_error)
}
fn bind_request(driver: &mut Driver, entry: &Arc<ClientEntry>, request: TransferEnqueueRequest) -> Result<(), &'static str> {
    let WorkspaceInvitation::Server { server_license } = decode_invitation_code(&driver.selected.known.invitation_code)
        .map_err(|_| "workspace.invitation_invalid")? else { return Err("workspace.invitation_target_mismatch"); };
    let binding = NativeFileTransferRequestBinding { remote_source_id: driver.selected.known.workspace_id.clone(),
        server_id: server_license.claims.server_id, tls_certificate_sha256: server_license.claims.tls_certificate_sha256,
        actor: actual_actor(driver)?, request, descriptor: None };
    driver.check()?;
    let domain = crate::local_file_runtime::captured_owner_domain(&driver.app, &driver.selected.scope).map_err(file_error)?;
    domain.manager.bind_native_transfer_request(&domain.actor, &entry.operation_id, &binding).map_err(file_error)?;
    let binding = domain.manager.lookup_native_transfer_request(&domain.actor, &entry.operation_id).map_err(file_error)?;
    driver.check()?;
    *entry.configuration.lock().map_err(|_| "transfer.storage_unavailable")? = Some(Configuration::Server(binding));
    Ok(())
}
fn send_original(driver: &mut Driver, entry: &Arc<ClientEntry>) -> Result<Response, &'static str> {
    let binding = entry.configuration.lock().map_err(|_| "transfer.storage_unavailable")?
        .as_ref().ok_or("transfer.conflict")?.server()?.clone();
    let action = binding.descriptor.as_ref().map(|descriptor| Action::Query { identity: descriptor.identity.clone() })
        .unwrap_or(Action::Enqueue { request: binding.request });
    let response = driver.action(&action)?;
    if let Response::Enqueued { binding, .. } | Response::Ticket { binding, .. } = &response {
        entry.bind_descriptor(driver, &binding.descriptor)?;
    }
    Ok(response)
}
fn response_identity(response: &Response) -> Option<&UnifiedTransferIdentity> {
    match response {
        Response::Enqueued { binding, .. } | Response::Ticket { binding, .. } => Some(&binding.descriptor.identity),
        Response::Task { task, .. } | Response::ReceiverCommitAccepted { task, .. } => Some(&task.identity),
        _ => None,
    }
}
fn response_view(workspace: &str, response: &Response) -> Result<WorkspaceTransferTaskView, &'static str> {
    let response = match response {
        Response::Enqueued { task, .. } => Response::Task { task: task.clone(), receipt: None, acceptance: None },
        Response::Task { .. } => response.clone(),
        _ => return Err("remote.response_binding_invalid"),
    };
    super::workspace_transfer_commands::public_task(workspace, response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{TransferChecksumAlgorithm, TransferObjectRef, TransferReceiverIntent};

    #[test]
    fn selected_existing_download_requires_a_file_choice_and_exact_native_basename() {
        let path = std::path::Path::new(r"I:\synthetic\existing.bin");
        assert_eq!(download_destination_kind(DestinationChoice::CreateNew), yichen_contracts::FileReferenceKind::Directory);
        assert_eq!(download_destination_kind(DestinationChoice::OverwriteExisting), yichen_contracts::FileReferenceKind::File);
        assert_eq!(validate_download_destination_name(DestinationChoice::OverwriteExisting, path, "existing.bin"), Ok(()));
        for name in ["Existing.bin", "remote-source.bin", "existing.bin:stream"] {
            assert_eq!(validate_download_destination_name(DestinationChoice::OverwriteExisting, path, name), Err("transfer.conflict"));
        }
        assert_eq!(validate_download_destination_name(DestinationChoice::OverwriteExisting, std::path::Path::new(r"I:\"), "existing.bin"),
            Err("transfer.conflict"));
        assert_eq!(validate_download_destination_name(DestinationChoice::CreateNew, path.parent().unwrap(), "remote-source.bin"), Ok(()));
    }

    #[test]
    fn selected_existing_download_bound_replay_is_query_only_and_only_prepared_reopens() {
        assert_eq!(download_preparation_reopens(DownloadPreparationState::Prepared), Ok(true));
        assert_eq!(download_preparation_reopens(DownloadPreparationState::Bound), Ok(false));
        assert_eq!(download_preparation_reopens(DownloadPreparationState::Retired), Err("transfer.expired"));
        for state in [DownloadPreparationState::Preparing, DownloadPreparationState::Uncertain] {
            assert_eq!(download_preparation_reopens(state), Err("local_files.intake_uncertain"));
        }
    }

    fn original_upload() -> NativeFileTransferRequestBinding {
        NativeFileTransferRequestBinding {
            remote_source_id: "source".into(), server_id: "server".into(), tls_certificate_sha256: "a".repeat(64),
            actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "1".repeat(32) },
            request: TransferEnqueueRequest {
                operation_id: "op".into(), chunk_bytes: 131_072,
                resource: TransferResourceRequest::FileUpload {
                    parent_ref: "b".repeat(64), name: "upload.bin".into(), overwrite: None, total_bytes: 7,
                    source: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "selected".into(),
                        version: "v1".into(), binding_generation: 1 },
                },
            },
            descriptor: None,
        }
    }

    #[test]
    fn new_operation_chunk_selection_never_rewrites_an_original_request_or_descriptor() {
        assert_eq!(operation_chunk_bytes(7, None), Ok(65_536));
        assert_eq!(operation_chunk_bytes(4 * 1024 * 1024 * 1024 + 1, None), Ok(131_072));
        assert_eq!(operation_chunk_bytes(64 * 1024 * 1024 * 1024 + 1, None), Err("transfer.limited"));

        let mut original = original_upload();
        let before = original.clone();
        let digest = original.request_sha256().unwrap();
        assert_eq!(operation_chunk_bytes(7, Some(&original)), Ok(131_072));
        assert_eq!(operation_chunk_bytes(8, Some(&original)), Err("transfer.conflict"));
        assert_eq!(original, before);
        assert_eq!(original.request_sha256().unwrap(), digest);

        let TransferResourceRequest::FileUpload { source, .. } = &original.request.resource else { unreachable!() };
        let descriptor = UnifiedTransferDescriptor {
            identity: UnifiedTransferIdentity { protocol_version: 1, source_id: "source".into(),
                transfer_id: "task".into(), idempotency_key: "op".into() },
            direction: yichen_contracts::TransferDirection::Upload, source: source.clone(),
            sink: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "stage".into(),
                version: "parent".into(), binding_generation: 1 },
            total_bytes: 7, chunk_bytes: original.request.chunk_bytes,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None,
        };
        original.descriptor = Some(descriptor.clone());
        assert_eq!(operation_chunk_bytes(7, Some(&original)), Ok(descriptor.chunk_bytes));
        assert_eq!(original.descriptor.as_ref(), Some(&descriptor));
        assert_eq!(original.request_sha256().unwrap(), digest);
        original.descriptor.as_mut().unwrap().chunk_bytes = 65_536;
        assert_eq!(operation_chunk_bytes(7, Some(&original)), Err("transfer.conflict"));

        original.descriptor = None;
        original.request.resource = TransferResourceRequest::FileDownload {
            entry_ref: "c".repeat(64), expected_revision: "revision".into(),
            receiver: TransferReceiverIntent { preparation_id: "preparation".into(), device_id: "1".repeat(32),
                storage_owner: "owner".into(), destination: descriptor.sink.clone() },
        };
        let download = original.clone();
        assert_eq!(operation_chunk_bytes(7, Some(&original)), Ok(131_072));
        assert_eq!(original, download);
        original.descriptor = Some(UnifiedTransferDescriptor {
            direction: yichen_contracts::TransferDirection::Download,
            source: TransferObjectRef { object_id: "c".repeat(64), version: "revision".into(), ..descriptor.source.clone() },
            ..descriptor
        });
        assert_eq!(operation_chunk_bytes(7, Some(&original)), Ok(131_072));
        assert_eq!(operation_chunk_bytes(8, Some(&original)), Err("transfer.conflict"));
    }
}
