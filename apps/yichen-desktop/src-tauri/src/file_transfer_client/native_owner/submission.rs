use super::*;

pub(in super::super) fn start_upload(owner: Arc<Owner>, request: &WorkspaceTransferUploadRequest)
    -> Result<WorkspaceTransferTaskView, &'static str> {
    let (configuration, entry) = reserve(&owner, &request.operation_id, request)?;
    if let Some(view) = original(&owner, &configuration, &entry, TransferDirection::Upload)? { return Ok(view); }
    let runtime = owner.app.state::<DesktopInterconnectState>();
    let work = runtime.register_owned_source_work()?;
    let client_lease = runtime.file_transfers.acquire(&entry)?;
    let lease = Arc::new(Mutex::new(owner.worker_lease(&configuration.identity).map_err(control_error)?));
    if let Some(view) = original(&owner, &configuration, &entry, TransferDirection::Upload)? { return Ok(view); }
    let continuation = work.continuation(&owner.scope, &configuration.identity)?;
    owner.journal.check_canonical_intake(&configuration.identity, &owner.context.actor,
        &configuration.request_sha256).map_err(control_error)?;
    let preparation = match owner.domain.manager.lookup_upload_preparation(&owner.domain.actor, &request.operation_id) {
        Ok(preparation) => Some(preparation),
        Err(FileError::NotFound) => None,
        Err(error) => return Err(file_error(error)),
    };
    let source = match owner.domain.manager.lookup_selected_file_source_preparation(&owner.domain.actor, &request.operation_id) {
        Ok(_) => owner.domain.manager.reopen_selected_file_source(&owner.domain.actor, &request.operation_id,
            FileTransferLimits::default(), ipc::unix_time_ms()?).map_err(file_error)?,
        Err(FileError::NotFound) if preparation.is_none() => {
            let path = owner.app.state::<crate::file_picker::DesktopFilePickerState>().resolve_native_transfer_selection(
                &owner.scope.native.owner_person_id, &owner.scope.epoch, &request.picker_item_ref,
                yichen_contracts::FileReferenceKind::File, ipc::unix_time_ms()?)?;
            owner.domain.manager.prepare_selected_file_source(&owner.domain.actor, &request.operation_id,
                &path, FileTransferLimits::default(), ipc::unix_time_ms()?).map_err(file_error)?
        }
        Err(error) => return Err(file_error(error)),
    };
    let snapshot = source.describe().map_err(control_error)?;
    source.qualify_native_owner_read(&snapshot.object).map_err(file_error)?;
    let chunk_bytes = preparation.as_ref().map(|preparation| preparation.source.chunk_bytes)
        .map(Ok).unwrap_or_else(|| select_new_transfer_chunk_bytes(snapshot.total_bytes, CoreLimits::default()))
        .map_err(control_error)?;
    let source_binding = UploadPreparationSource { identity: configuration.identity.clone(), actor: owner.context.actor.clone(),
        source: snapshot.object, total_bytes: snapshot.total_bytes, chunk_bytes,
        expected_sha256: None, request_sha256: configuration.request_sha256.clone() };
    if let Some(preparation) = &preparation {
        if preparation.source != source_binding || preparation.name != request.name { return Err("transfer.conflict"); }
    } else {
        owner.domain.manager.qualify_upload_preparation(&owner.domain.actor, &request.parent_ref, &request.name,
            None, source_binding.total_bytes, FileTransferLimits::default(), ipc::unix_time_ms()?).map_err(file_error)?;
    }
    owner.check_current().map_err(control_error)?;
    owner.journal.claim_canonical_intake(&configuration.identity, &owner.context.actor,
        &configuration.request_sha256).map_err(control_error)?;
    let mut sink = match &preparation {
        Some(preparation) if preparation.state == DownloadPreparationState::Bound => {
            let descriptor = preparation.descriptor.as_ref().ok_or("transfer.conflict")?;
            owner.domain.manager.resume_transfer_sink(&owner.domain.actor, &preparation.staging_id, descriptor).map_err(file_error)?
        }
        Some(preparation) if download_preparation_reopens(preparation.state)? =>
            owner.domain.manager.reopen_upload_preparation(&owner.domain.actor, &request.operation_id, &source_binding).map_err(file_error)?,
        Some(_) => return Err("transfer.conflict"),
        None => owner.domain.manager.prepare_upload_receiver(&owner.domain.actor, &request.parent_ref, &request.name,
            None, &request.operation_id, &source_binding, FileTransferLimits::default(), ipc::unix_time_ms()?).map_err(file_error)?,
    };
    let descriptor = UnifiedTransferDescriptor { identity: configuration.identity.clone(), direction: TransferDirection::Upload,
        source: source_binding.source, sink: sink.sink_object().clone(), total_bytes: source_binding.total_bytes,
        chunk_bytes, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
    qualify_descriptor(&owner.context, &descriptor).map_err(control_error)?;
    if preparation.as_ref().and_then(|preparation| preparation.descriptor.as_ref()).is_some_and(|old| old != &descriptor) {
        return Err("transfer.conflict");
    }
    let source = SharedSource::new(source);
    let guard = guard::Guard::new(owner.clone(), configuration.clone(), descriptor.clone(), lease.clone(),
        continuation, Some(source.clone()), true);
    guard.authorize(&owner.context, &descriptor, AuthorizationPoint::Enqueue).map_err(control_error)?;
    if preparation.as_ref().is_none_or(|preparation| preparation.state != DownloadPreparationState::Bound) {
        sink.bind_descriptor(&descriptor).map_err(file_error)?;
    }
    let session = enqueue(&owner, &configuration, descriptor.clone(), sink.staging_id().into(), &request.name, guard.as_ref())?;
    // Enqueue qualification binds a preparation but cannot authorize body IO.
    // WriteStaging requires the original accepted canonical row and lease.
    sink.qualify_current_write(&descriptor, sink.staging_id(), &owner.context).map_err(file_error)?;
    launch(owner.clone(), &entry, configuration.clone(), work, client_lease, lease, guard, Io { session, source, sink })?;
    owner.view(&configuration.identity)
}

pub(in super::super) fn start_download(owner: Arc<Owner>, request: &WorkspaceTransferDownloadRequest)
    -> Result<WorkspaceTransferTaskView, &'static str> {
    let (configuration, entry) = reserve(&owner, &request.operation_id, request)?;
    if let Some(view) = original(&owner, &configuration, &entry, TransferDirection::Download)? { return Ok(view); }
    let runtime = owner.app.state::<DesktopInterconnectState>();
    let work = runtime.register_owned_source_work()?;
    let client_lease = runtime.file_transfers.acquire(&entry)?;
    let lease = Arc::new(Mutex::new(owner.worker_lease(&configuration.identity).map_err(control_error)?));
    if let Some(view) = original(&owner, &configuration, &entry, TransferDirection::Download)? { return Ok(view); }
    let continuation = work.continuation(&owner.scope, &configuration.identity)?;
    owner.journal.check_canonical_intake(&configuration.identity, &owner.context.actor,
        &configuration.request_sha256).map_err(control_error)?;
    let preparation = match owner.domain.manager.lookup_download_preparation(&owner.domain.actor, &request.operation_id) {
        Ok(preparation) => Some(preparation),
        Err(FileError::NotFound) => None,
        Err(error) => return Err(file_error(error)),
    };
    let checkpoint = match owner.domain.manager.lookup_published_source_preparation(&owner.domain.actor, &owner.context,
        &configuration.identity, &configuration.request_sha256) {
        Ok(checkpoint) => Some(checkpoint),
        Err(FileError::NotFound) => None,
        Err(error) => return Err(file_error(error)),
    };
    let source = if let Some(checkpoint) = &checkpoint {
        owner.domain.manager.reopen_published_file_source(&owner.domain.actor, &owner.context, checkpoint,
            FileTransferLimits::default(), ipc::unix_time_ms()?).map_err(file_error)?
    } else {
        owner.domain.manager.transfer_source(&owner.domain.actor, &request.entry_ref, &request.expected_revision,
            FileTransferLimits::default(), ipc::unix_time_ms()?).map_err(file_error)?
    };
    let snapshot = source.describe().map_err(control_error)?;
    source.qualify_native_owner_read(&snapshot.object).map_err(file_error)?;
    if snapshot.total_bytes != request.expected_total_bytes || snapshot.object.object_id != request.entry_ref
        || snapshot.object.version != request.expected_revision { return Err("transfer.conflict"); }
    let chunk_bytes = checkpoint.as_ref().map(|checkpoint| checkpoint.descriptor().chunk_bytes)
        .map(Ok).unwrap_or_else(|| select_new_transfer_chunk_bytes(snapshot.total_bytes, CoreLimits::default()))
        .map_err(control_error)?;
    let source_binding = DownloadPreparationSource { source_id: owner.context.source_id.clone(), actor: owner.context.actor.clone(),
        entry_ref: request.entry_ref.clone(), expected_revision: request.expected_revision.clone(), total_bytes: snapshot.total_bytes };
    if preparation.as_ref().is_some_and(|preparation| preparation.source != source_binding) { return Err("transfer.conflict"); }
    owner.journal.claim_canonical_intake(&configuration.identity, &owner.context.actor,
        &configuration.request_sha256).map_err(control_error)?;
    let source = SharedSource::new(source);
    let (mut sink, descriptor, guard) = if let Some(preparation) = &preparation
        && preparation.state == DownloadPreparationState::Bound {
        let descriptor = preparation.descriptor.clone().ok_or("transfer.conflict")?;
        if checkpoint.as_ref().is_none_or(|checkpoint| checkpoint.descriptor() != &descriptor) { return Err("transfer.conflict"); }
        let guard = guard::Guard::new(owner.clone(), configuration.clone(), descriptor.clone(), lease.clone(),
            continuation, Some(source.clone()), true);
        let sink = owner.domain.manager.resume_download_receiver(&owner.domain.actor, &preparation.staging_id,
            &descriptor, &owner.context, guard.clone()).map_err(file_error)?;
        (sink, descriptor, guard)
    } else {
        let sink = if let Some(preparation) = &preparation {
            if !download_preparation_reopens(preparation.state)? { return Err("transfer.conflict"); }
            owner.domain.manager.reopen_download_preparation(&owner.domain.actor, &request.operation_id,
                &source_binding).map_err(file_error)?
        } else {
            let choice = request.destination_choice.unwrap_or(DestinationChoice::CreateNew);
            let path = owner.app.state::<crate::file_picker::DesktopFilePickerState>().resolve_native_transfer_selection(
                &owner.scope.native.owner_person_id, &owner.scope.epoch, &request.destination_item_ref,
                download_destination_kind(choice), ipc::unix_time_ms()?)?;
            validate_download_destination_name(choice, &path, &request.name)?;
            match choice {
                DestinationChoice::CreateNew => owner.domain.manager.prepare_selected_download_receiver_durable(
                    &owner.domain.actor, &path, &request.name, &request.operation_id, &source_binding,
                    FileTransferLimits::default(), ipc::unix_time_ms()?),
                DestinationChoice::OverwriteExisting => owner.domain.manager.prepare_selected_existing_download_receiver_durable(
                    &owner.domain.actor, &path, &request.operation_id, &source_binding,
                    FileTransferLimits::default(), ipc::unix_time_ms()?),
            }.map_err(file_error)?
        };
        let descriptor = UnifiedTransferDescriptor { identity: configuration.identity.clone(), direction: TransferDirection::Download,
            source: snapshot.object, sink: sink.sink_object().clone(), total_bytes: snapshot.total_bytes,
            chunk_bytes, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
        qualify_descriptor(&owner.context, &descriptor).map_err(control_error)?;
        if checkpoint.as_ref().is_some_and(|checkpoint| checkpoint.descriptor() != &descriptor) { return Err("transfer.conflict"); }
        source.0.lock().map_err(|_| "transfer.storage_unavailable")?.register_published_source_checkpoint(
            &owner.context, &descriptor, &configuration.request_sha256, ipc::unix_time_ms()?).map_err(file_error)?;
        let guard = guard::Guard::new(owner.clone(), configuration.clone(), descriptor.clone(), lease.clone(),
            continuation, Some(source.clone()), true);
        (sink, descriptor, guard)
    };
    guard.authorize(&owner.context, &descriptor, AuthorizationPoint::Enqueue).map_err(control_error)?;
    if preparation.as_ref().is_none_or(|preparation| preparation.state != DownloadPreparationState::Bound) {
        sink.bind_download_descriptor(&descriptor, &owner.context, guard.clone()).map_err(file_error)?;
    }
    let session = enqueue(&owner, &configuration, descriptor.clone(), sink.staging_id().into(), &request.name, guard.as_ref())?;
    sink.qualify_current_write(&descriptor, sink.staging_id(), &owner.context).map_err(file_error)?;
    launch(owner.clone(), &entry, configuration.clone(), work, client_lease, lease, guard, Io { session, source, sink })?;
    owner.view(&configuration.identity)
}

fn reserve(owner: &Owner, operation: &str, request: &impl serde::Serialize)
    -> Result<(Configuration, Arc<ClientEntry>), &'static str> {
    owner.check_current().map_err(control_error)?;
    let identity = yichen_contracts::canonical_transfer_identity(&owner.context.source_id, &owner.context.actor, operation)
        .map_err(|_| "transfer.invalid_request")?;
    let input = serde_json::to_value(request).map_err(|_| "transfer.invalid_request")?;
    let request_sha256 = crate::interconnect_runtime::transfer_host_runtime::operation_digest(request).map_err(control_error)?;
    let entry = owner.app.state::<DesktopInterconnectState>().file_transfers.reserve_original(
        &owner.scope, &owner.context.source_id, operation, Some(input))?;
    Ok((Configuration { identity, request_sha256 }, entry))
}

fn original(owner: &Owner, configuration: &Configuration, entry: &Arc<ClientEntry>, direction: TransferDirection)
    -> Result<Option<WorkspaceTransferTaskView>, &'static str> {
    let Some(task) = owner.journal.canonical_task_by_operation(&configuration.identity).map_err(control_error)? else { return Ok(None); };
    let actual = Configuration { identity: task.descriptor.identity.clone(), request_sha256: configuration.request_sha256.clone() };
    qualify_task(&owner.context, &actual, &task).map_err(control_error)?;
    if task.descriptor.direction != direction { return Err("transfer.conflict"); }
    bind_entry(entry, actual)?;
    let mut execution = entry.execution.lock().map_err(|_| "transfer.storage_unavailable")?;
    if terminal(task.progress.state) { execution.terminal = true; execution.enabled = false; }
    else { execution.enabled = true; execution.due = Instant::now(); }
    drop(execution);
    owner.view(&task.descriptor.identity).map(Some)
}

pub(super) fn bind_entry(entry: &ClientEntry, configuration: Configuration) -> Result<(), &'static str> {
    let mut current = entry.configuration.lock().map_err(|_| "transfer.storage_unavailable")?;
    match current.as_ref() {
        None => *current = Some(ClientConfiguration::Owner(configuration)),
        Some(ClientConfiguration::Owner(old)) if old == &configuration => {}
        _ => return Err("transfer.conflict"),
    }
    Ok(())
}

fn enqueue(owner: &Owner, configuration: &Configuration, descriptor: UnifiedTransferDescriptor,
    staging: String, name: &str, guard: &dyn AuthorizationGuard) -> Result<PersistedTransferSession, &'static str> {
    let now = ipc::unix_time_ms()?;
    let expires = now.checked_add(TASK_LIFETIME_MS).ok_or("transfer.limited")?;
    PersistedTransferSession::enqueue(owner.journal.clone(), owner.scheduler.clone(), descriptor, owner.context.clone(),
        &configuration.request_sha256, None, staging, expires, now, CoreLimits::default(), guard, TaskVisibility::Private,
        Some(name)).map_err(control_error)
}

fn launch(owner: Arc<Owner>, entry: &Arc<ClientEntry>, configuration: Configuration,
    work: RegisteredSourceWork, client_lease: WorkerLease, lease: Arc<Mutex<CanonicalTransferWorkerLease>>,
    guard: Arc<guard::Guard>, io: Io) -> Result<(), &'static str> {
    // Confirm the real row before associating a runner; a Prepared file stage
    // and even an original intake claim are not advertised as accepted tasks.
    let _ = owner.task(&configuration).map_err(control_error)?;
    bind_entry(entry, configuration.clone())?;
    let outcome = client_lease.outcome.clone();
    let work = work.hold_tail((client_lease, lease.clone()));
    let runtime = owner.app.state::<DesktopInterconnectState>();
    let worker_owner = owner.clone();
    let cancelled = entry.cancelled.clone();
    // Spawn failure leaves a genuinely Queued task for the original scanner.
    // The returned admission remains true; no completed result is fabricated.
    let _ = runtime.spawn_owned_source_worker(work, move || {
        let result = execution::run(worker_owner, &configuration, lease, guard, &cancelled, io);
        if let Err(error) = &result { crate::interconnect_debug::record("file_transfer.native_owner", Some(error.code), 0, None, None); }
        *outcome.lock().unwrap_or_else(|p| p.into_inner()) = Some(result);
    });
    Ok(())
}
