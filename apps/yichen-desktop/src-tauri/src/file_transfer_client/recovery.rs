use super::*;
use yichen_local_files::{NativeReceiverConnectionState, PostgresLocalFileStore, ReceiverRetirementBinding,
    ReceiverRetirementEvidence, TrustedFileActor, UnfinishedReceiverRetirementAuthority};

// Discovery reads only the original owner/op associations. Its registered
// worker and all byte workers remain owned by the existing actual-join reaper.
pub(super) struct Scan { due: Instant, after: Option<String>, owner_after: u64, running: bool }
impl Default for Scan {
    fn default() -> Self { Self { due: Instant::now(), after: None, owner_after: 0, running: false } }
}
struct ScanLease(Arc<ClientRegistry>);
impl Drop for ScanLease {
    fn drop(&mut self) {
        let mut scan = self.0.scan.lock().unwrap_or_else(|p| p.into_inner());
        scan.running = false;
        scan.due = Instant::now() + Duration::from_secs(30);
    }
}

pub(super) fn schedule(app: &AppHandle) {
    let runtime = app.state::<DesktopInterconnectState>();
    if runtime.keepalive_stopped.load(Ordering::Acquire) { return; }
    let registry = runtime.file_transfers.0.clone();
    let entries: Vec<_> = match registry.entries.try_lock() {
        Ok(entries) => entries.values().cloned().collect(),
        Err(_) => return,
    };
    for entry in entries {
        let due = entry.execution.try_lock().is_ok_and(|execution|
            execution.enabled && execution.due <= Instant::now());
        if !due || entry.running.load(Ordering::Acquire) { continue; }
        let Ok(activity) = runtime.register_owned_source_work() else { return; };
        let Ok(lease) = runtime.file_transfers.acquire(&entry) else { continue; };
        let continuation = activity.continuation_witness();
        let outcome = lease.outcome.clone();
        let canonical_tail = Arc::new(native_owner::WorkerTail::default());
        let activity = activity.hold_tail((lease, canonical_tail.clone()));
        let app = app.clone();
        let _ = runtime.spawn_owned_source_worker(activity, move || {
            let result = resume_original(&app, &entry, continuation, &canonical_tail);
            if let Err(error) = &result { crate::interconnect_debug::record("file_transfer.recovery", Some(error.code), 0, None, None); }
            *outcome.lock().unwrap_or_else(|p| p.into_inner()) = Some(result);
        });
    }
    let mut scan = match registry.scan.try_lock() { Ok(scan) => scan, Err(_) => return };
    if scan.running || scan.due > Instant::now() { return; }
    let Ok(activity) = runtime.register_owned_source_work() else { return; };
    scan.running = true;
    let after = scan.after.clone();
    let owner_after = scan.owner_after;
    drop(scan);
    let activity = activity.hold_tail(ScanLease(registry.clone()));
    let app = app.clone();
    let _ = runtime.spawn_owned_source_worker(activity, move || {
        if let Err(code) = discover(&app, &registry, after.as_deref(), owner_after) {
            crate::interconnect_debug::record("file_transfer.discovery", Some(code), 0, None, None);
        }
    });
}

fn discover(app: &AppHandle, registry: &Arc<ClientRegistry>, after: Option<&str>, owner_after: u64) -> Result<(), &'static str> {
    let scope = app.state::<DesktopIdentityState>().authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let owner = TrustedFileActor::LocalOwner { owner_id: scope.native.owner_person_id.clone(),
        personal_workspace_id: scope.native.personal_workspace_id.clone(), device_id: scope.native.device_id.clone() };
    let (intent, effect) = app.state::<crate::postgres::DesktopPostgresState>()
        .connect_local_file_owner_clients_for_scope(&scope)?;
    let store = PostgresLocalFileStore::new(intent, effect);
    let operations = store.native_transfer_operation_ids_for_owner(&owner, after, 8).map_err(file_error)?;
    app.state::<DesktopIdentityState>().check_interconnect_scope(&scope)?;
    // A cold empty metadata page must not construct a manager or launch a child.
    if !operations.is_empty() {
        let domain = crate::local_file_runtime::captured_owner_domain(app, &scope).map_err(file_error)?;
        for operation in &operations {
            let binding = match domain.manager.lookup_native_transfer_request(&domain.actor, operation) {
                Ok(binding) => binding,
                Err(error) => {
                    crate::interconnect_debug::record("file_transfer.discovery", Some(file_error(error)), 0, None, None);
                    continue;
                }
            };
            // Owner-qualified durable metadata is enough to schedule a local
            // retirement check. It does not authorize any remote request.
            let entry = match app.state::<DesktopInterconnectState>().file_transfers.reserve_original(&scope,
                &binding.remote_source_id, operation, None) {
                Ok(entry) => entry,
                Err(code) => {
                    crate::interconnect_debug::record("file_transfer.discovery", Some(code), 0, None, None);
                    continue;
                }
            };
            let mut configuration = entry.configuration.lock().map_err(|_| "transfer.storage_unavailable")?;
            if configuration.is_none() { *configuration = Some(Configuration::Server(binding)); }
            drop(configuration);
            let mut execution = entry.execution.lock().map_err(|_| "transfer.storage_unavailable")?;
            if !execution.terminal && execution.connection != NativeReceiverConnectionState::ManuallyPaused {
                execution.enabled = true;
            }
        }
    }
    let next_owner = native_owner::discover(app, &scope, owner_after)?;
    let mut scan = registry.scan.lock().map_err(|_| "transfer.storage_unavailable")?;
    scan.after = (operations.len() == 8).then(|| operations.last().expect("nonempty limited page").clone());
    scan.owner_after = next_owner;
    Ok(())
}

fn check_binding(selected: &SelectedServer, binding: &NativeFileTransferRequestBinding) -> Result<(), &'static str> {
    let WorkspaceInvitation::Server { server_license } = decode_invitation_code(&selected.known.invitation_code)
        .map_err(|_| "workspace.invitation_invalid")? else { return Err("workspace.invitation_target_mismatch"); };
    let member = selected.known.member_card.as_ref().ok_or("server.account_login_required")?;
    if binding.remote_source_id != selected.known.workspace_id || binding.server_id != server_license.claims.server_id
        || binding.tls_certificate_sha256 != server_license.claims.tls_certificate_sha256
        || binding.actor != (TransferActor::ServerMember { member_id: member.claims.member_id.clone(),
            device_id: selected.scope.native.device_id.clone() }) { return Err("remote.request_context_changed"); }
    Ok(())
}

fn resume_original(app: &AppHandle, entry: &Arc<ClientEntry>, continuation: super::super::shutdown_owner::SourceWorkContinuation,
    canonical_tail: &native_owner::WorkerTail)
    -> Result<TurnOutcome, RunError> {
    let configuration = entry.configuration.lock().map_err(|_| "transfer.storage_unavailable")?
        .clone().ok_or("transfer.conflict")?;
    let configuration = match configuration {
        Configuration::Server(binding) => binding,
        Configuration::Owner(configuration) => return native_owner::resume(app, &configuration, continuation, canonical_tail, &entry.cancelled),
    };
    let scope = app.state::<DesktopIdentityState>().authenticated_interconnect_scope()?
        .ok_or("identity.authentication_required")?;
    let domain = crate::local_file_runtime::captured_owner_domain(app, &scope).map_err(file_error)?;
    let binding = domain.manager.lookup_native_transfer_request(&domain.actor, &entry.operation_id).map_err(file_error)?;
    let maintenance_now = maintenance_now(app)?;
    if binding.request != configuration.request || binding.actor != configuration.actor
        || binding.remote_source_id != configuration.remote_source_id
        || binding.server_id != configuration.server_id
        || binding.tls_certificate_sha256 != configuration.tls_certificate_sha256
        || configuration.descriptor.as_ref().is_some_and(|old| binding.descriptor.as_ref() != Some(old)) {
        return Err("transfer.conflict".into());
    }
    // Physical cleanup needs only this owner's original stage/effect and its
    // continuous clock, not an online Host or another member device's liveness.
    let mut continuous_loss = false;
    if matches!(binding.request.resource, TransferResourceRequest::FileDownload { .. }) {
        let preparation = domain.manager.lookup_download_preparation(&domain.actor, &entry.operation_id).map_err(file_error)?;
        let lifecycle = domain.manager.lookup_receiver_retirement(&domain.actor, &entry.operation_id,
            &preparation.staging_id).map_err(file_error)?;
        continuous_loss = !lifecycle.manually_paused && lifecycle.first_disconnected_at_unix_ms.is_some();
        {
            let mut execution = entry.execution.lock().map_err(|_| "transfer.storage_unavailable")?;
            if lifecycle.manually_paused { execution.connection = NativeReceiverConnectionState::ManuallyPaused; }
            else if lifecycle.first_disconnected_at_unix_ms.is_some() { execution.connection = NativeReceiverConnectionState::Disconnected; }
        }
        if lifecycle.state == DownloadPreparationState::Retired || !lifecycle.manually_paused && lifecycle.first_disconnected_at_unix_ms
            .is_some_and(|first| maintenance_now.checked_sub(first)
                .is_some_and(|elapsed| elapsed >= yichen_transfer::core::DISCONNECTION_RETENTION_MS)) {
            let authority = NativeReceiverAuthority::new(app, &scope, entry.clone(), &preparation);
            domain.manager.retire_unfinished_receiver(&domain.actor, &entry.operation_id, &preparation.staging_id,
                &authority, maintenance_now).map_err(file_error)?;
            return Ok(TurnOutcome::Terminal);
        }
    }
    let selected = match super::super::workspace_transfer_commands::capture_existing_task(app, &binding) {
        Ok(selected) => selected,
        Err(_) if continuous_loss => return Ok(TurnOutcome::AwaitingSource),
        Err(code) => return Err(code.into()),
    };
    check_binding(&selected, &binding)?;
    let mut driver = Driver::new(app, selected);
    if let Some(descriptor) = &binding.descriptor {
        continuation.bind(&driver.selected.scope, &descriptor.identity)?;
    }
    driver.continuation = Some(continuation);
    *entry.configuration.lock().map_err(|_| "transfer.storage_unavailable")? =
        Some(Configuration::Server(binding.clone()));
    let result = (|| {
    let response = send_original(&mut driver, entry)?;
    if let Some(identity) = response_identity(&response) {
        driver.continuation.as_ref().expect("registered witness").bind(&driver.selected.scope, identity)?;
    }
    match binding.request.resource {
        TransferResourceRequest::FileUpload { .. } => {
            if let Some(intent) = domain.manager.lookup_native_upload_finish(&domain.actor, &entry.operation_id).map_err(file_error)? {
                return upload::recover_finish(&mut driver, &intent);
            }
            if let Response::Task { task, .. } = &response
                && matches!(task.state, UnifiedTransferState::Completed | UnifiedTransferState::Failed
                    | UnifiedTransferState::Cancelled | UnifiedTransferState::Revoked | UnifiedTransferState::Verifying
                    | UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain) {
                return upload::observe_finish(&mut driver, &task.identity);
            }
            let source = domain.manager.reopen_selected_file_source(&domain.actor, &entry.operation_id,
                FileTransferLimits::default(), ipc::unix_time_ms()?).map_err(file_error)?;
            upload::run(&mut driver, entry, response, source)
        }
        TransferResourceRequest::FileDownload { .. } => {
            let preparation = domain.manager.lookup_download_preparation(&domain.actor, &entry.operation_id).map_err(file_error)?;
            let held = if preparation.state == DownloadPreparationState::Prepared
                && preparation.commit_reservation.is_none() {
                Some(domain.manager.reopen_download_preparation(&domain.actor, &entry.operation_id,
                    &preparation.source).map_err(file_error)?)
            } else { None };
            download::run(&mut driver, entry, response, held)
        }
        _ => Err("transfer.invalid_request".into()),
    }
    })();
    let result = driver.transport_result(result);
    if matches!(binding.request.resource, TransferResourceRequest::FileDownload { .. }) {
        observe_after_turn(&driver, entry, &result);
    }
    result
}

fn maintenance_now(app: &AppHandle) -> Result<u64, &'static str> {
    #[cfg(test)]
    if let Some(now) = *app.state::<DesktopInterconnectState>().file_transfers.0.maintenance_clock.lock()
        .map_err(|_| "transfer.storage_unavailable")? { return Ok(now); }
    let _ = app;
    ipc::unix_time_ms()
}

struct NativeReceiverAuthority {
    app: AppHandle,
    scope: AuthenticatedInterconnectScope,
    entry: Arc<ClientEntry>,
    source: DownloadPreparationSource,
    descriptor: Option<UnifiedTransferDescriptor>,
    staging: String,
}
impl NativeReceiverAuthority {
    fn new(app: &AppHandle, scope: &AuthenticatedInterconnectScope, entry: Arc<ClientEntry>, preparation: &DownloadReceiverPreparation) -> Self {
        Self { app: app.clone(), scope: scope.clone(), entry,
            source: preparation.source.clone(), descriptor: preparation.descriptor.clone(), staging: preparation.staging_id.clone() }
    }
}
impl UnfinishedReceiverRetirementAuthority for NativeReceiverAuthority {
    fn with_current_receiver(&self, expected: &ReceiverRetirementBinding,
        decision: &mut dyn FnMut(&ReceiverRetirementEvidence) -> Result<(), FileError>) -> Result<(), FileError> {
        self.app.state::<DesktopIdentityState>().check_interconnect_scope(&self.scope).map_err(|_| FileError::Denied)?;
        if expected.original_operation_id != self.entry.operation_id || expected.staging_id != self.staging
            || expected.upload_source.is_some() || expected.download_source.as_ref() != Some(&self.source)
            || expected.descriptor != self.descriptor { return Err(FileError::Conflict); }
        let execution = self.entry.execution.lock().map_err(|_| FileError::Unavailable)?;
        // The entry's one actual-join lease serializes resume and retirement.
        // Any remaining native tail must still pass exclusive exact-stage IO.
        decision(&ReceiverRetirementEvidence::NativeDownload { source: self.source.clone(), connection: execution.connection })
    }
}

pub(super) fn observe_after_turn(driver: &Driver, entry: &Arc<ClientEntry>, result: &Result<TurnOutcome, RunError>) {
    let (connection, observed_at) = match result {
        Err(error) if error.network_loss => {
            let Some(event) = error.interruption else { return; };
            let Ok(mut execution) = entry.execution.lock() else { return; };
            if event.sequence() <= execution.last_transport_success { return; }
            let Ok(at) = event.observed_at().duration_since(std::time::UNIX_EPOCH) else { return; };
            let Ok(at) = u64::try_from(at.as_millis()) else { return; };
            execution.connection = NativeReceiverConnectionState::Disconnected;
            (NativeReceiverConnectionState::Disconnected, at)
        }
        Err(error) if error.code == "transfer.paused" => {
            let Ok(at) = ipc::unix_time_ms() else { return; };
            (NativeReceiverConnectionState::ManuallyPaused, at)
        }
        _ => return,
    };
    if let Ok(mut execution) = entry.execution.lock() { execution.connection = connection; }
    let observed = (|| {
        driver.check()?;
        let domain = crate::local_file_runtime::captured_owner_domain(&driver.app, &driver.selected.scope).map_err(file_error)?;
        let preparation = domain.manager.lookup_download_preparation(&domain.actor, &entry.operation_id).map_err(file_error)?;
        let authority = NativeReceiverAuthority::new(&driver.app, &driver.selected.scope, entry.clone(), &preparation);
        domain.manager.observe_receiver_connection(&domain.actor, &entry.operation_id, &preparation.staging_id,
            &authority, observed_at).map_err(file_error)?;
        Ok::<_, &'static str>(())
    })();
    if let Err(code) = observed { crate::interconnect_debug::record("file_transfer.connection", Some(code), 0, None, None); }
}
