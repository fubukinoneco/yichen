use super::*;
use yichen_contracts::{TransferReceivedStreamClaims, TransferReceiverCommitAcceptance, TransferReceiverIntent, TransferReceiverReceiptClaims,
    TransferResumeState, VerifiedTransferChunk, LocalFileEffectState};
use yichen_interconnect::binary_data::BinaryRangeRequest;
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError, CoreLimits,
    SourceSnapshot, TransferSession, TransferSink, TransferSource};

pub(super) fn run(driver: &mut Driver, entry: &Arc<ClientEntry>, initial: Response,
    held: Option<LocalFileTransferSink>) -> Result<TurnOutcome, RunError> {
    let domain = crate::local_file_runtime::captured_owner_domain(&driver.app, &driver.selected.scope).map_err(file_error)?;
    let preparation = domain.manager.lookup_download_preparation(&domain.actor, &entry.operation_id).map_err(file_error)?;
    let receiver = receiver(driver, &preparation)?;
    if let Response::Task { task, .. } = &initial
        && matches!(task.state, UnifiedTransferState::Failed | UnifiedTransferState::Cancelled | UnifiedTransferState::Revoked) {
        return Ok(TurnOutcome::Terminal);
    }
    if let Response::Task { task, acceptance: Some(acceptance), receipt } = initial.clone() {
        if !matches!(task.state, UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain | UnifiedTransferState::Completed) {
            return Err("remote.response_binding_invalid".into());
        }
        drop(held);
        return finish_accepted(driver, entry, &domain, &preparation, &receiver, acceptance, receipt);
    }
    if preparation.commit_reservation.as_ref().is_some_and(|reservation| reservation.state != LocalFileEffectState::Prepared) {
        // A dispatched or unknown local effect is query-only. Prepared still
        // has to finish the original Host acceptance, possibly after a crash
        // before that first send; it never authorizes a new local effect.
        drop(held);
        return Ok(TurnOutcome::Again);
    }
    let (mut binding, mut ticket) = driver.ticket(initial)?;
    validate_binding(driver, &preparation, &receiver, &binding.descriptor, &binding.context)?;
    entry.bind_descriptor(driver, &binding.descriptor)?;
    let mut guard = driver.guard(&binding);
    let mut sink = match held {
        Some(mut sink) => {
            sink.bind_download_descriptor(&binding.descriptor, &binding.context, guard.clone()).map_err(file_error)?;
            sink
        }
        None => domain.manager.resume_download_receiver(&domain.actor, &preparation.staging_id,
            &binding.descriptor, &binding.context, guard.clone()).map_err(file_error)?,
    };
    let descriptor_source = DescriptorSource(binding.descriptor.clone());
    let mut chunks = Vec::new();
    let mut after = None;
    loop {
        let page = sink.verified_staging_chunks(&binding.descriptor, &preparation.staging_id, after, 256).map_err(file_error)?;
        if chunks.len() + page.chunks.len() > CoreLimits::default().max_chunks as usize { return Err("transfer.limited".into()); }
        chunks.extend(page.chunks);
        after = page.next_after_offset;
        if after.is_none() { break; }
    }
    let mut session = TransferSession::restore(TransferResumeState { descriptor: binding.descriptor.clone(),
        actor: binding.context.actor.clone(), staging_id: preparation.staging_id.clone(), state: UnifiedTransferState::Admitted,
        verified_chunks: chunks, verified_sha256: None, expires_at_unix_ms: binding.expires_at_unix_ms },
        binding.descriptor.clone(), binding.context.clone(), ipc::unix_time_ms()?, CoreLimits::default(),
        guard.as_ref(), &descriptor_source, &mut sink).map_err(RunError::core)?;
    if preparation.commit_reservation.is_some() && session.next_missing_offset().is_some() {
        return Err("transfer.integrity".into());
    }
    let scheduler = driver.app.state::<super::super::transfer_host_runtime::DesktopTransferHostState>().scheduler();
    let scheduled = driver.scheduled(&binding)?;
    let cancelled = AtomicBool::new(false);
    let channel = if session.next_missing_offset().is_some() { Some(driver.binary()?) } else { None };
    while let Some(offset) = session.next_missing_offset() {
        if driver.stopped() {
            drop(sink);
            driver.terminal_pause(&binding.descriptor.identity)?;
            return Ok(TurnOutcome::Stopped);
        }
        driver.range_admission()?;
        if ticket.expires_at_unix_ms.saturating_sub(ipc::unix_time_ms()?) <= 15_000 {
            let refreshed = driver.action(&Action::RenewTicket { identity: binding.descriptor.identity.clone() })?;
            let (current, renewed) = driver.ticket(refreshed)?;
            if current.descriptor != binding.descriptor || current.context.actor != binding.context.actor {
                return Err("remote.response_binding_invalid".into());
            }
            if current.context != binding.context {
                // Rebind only after the old writer really leaves this worker.
                // A later original-stage reopen may explicitly return Conflict
                // while a native tail still holds the capability.
                drop(sink);
                return Ok(TurnOutcome::Again);
            }
            binding = current;
            ticket = renewed;
            guard = driver.guard(&binding);
            session.extend_technical_lease(binding.expires_at_unix_ms, ipc::unix_time_ms()?, guard.as_ref()).map_err(RunError::core)?;
        }
        guard.authorize(&binding.context, &binding.descriptor, AuthorizationPoint::ReadSource).map_err(RunError::core)?;
        let length = binding.descriptor.chunk_length(offset).map_err(|_| RunError::from("transfer.invalid_request"))?;
        let _quantum = scheduler.acquire(scheduled.clone(), Instant::now() + Duration::from_secs(15), &cancelled).map_err(RunError::core)?;
        let range = BinaryRangeRequest { transfer_id: binding.descriptor.identity.transfer_id.clone(),
            object: binding.descriptor.source.clone(), direction: TransferDirection::Download, offset, length };
        let (io, binary) = channel.as_ref().ok_or("transfer.invalid_state")?;
        let chunk = io.block_on(binary.download(ticket.bearer.expose(), &range)).map_err(RunError::binary)?;
        session.receive_chunk(&binding.descriptor.source.version, offset, &chunk.bytes, &chunk.sha256,
            ipc::unix_time_ms()?, guard.as_ref(), &mut sink).map_err(RunError::core)?;
        sink.record_verified_download_chunk(&binding.descriptor, &preparation.staging_id,
            &VerifiedTransferChunk { offset, length, sha256: chunk.sha256 }).map_err(file_error)?;
        let event = yichen_interconnect::binary_data::BinaryRangeTransportEvent::observe_now().ok_or("transfer.storage_unavailable")?;
        let mut execution = entry.execution.lock().map_err(|_| "transfer.storage_unavailable")?;
        execution.connection = yichen_local_files::NativeReceiverConnectionState::Recovering;
        execution.last_transport_success = event.sequence();
    }
    let sha256 = session.verify_received(ipc::unix_time_ms()?, guard.as_ref(), &descriptor_source, &mut sink).map_err(RunError::core)?;
    if preparation.commit_reservation.as_ref().is_some_and(|reservation| reservation.sha256 != sha256) {
        return Err("transfer.integrity".into());
    }
    if driver.stopped() {
        drop(sink);
        driver.terminal_pause(&binding.descriptor.identity)?;
        return Ok(TurnOutcome::Stopped);
    }
    let proof = driver.app.state::<DesktopIdentityState>().with_current_interconnect_material(&driver.selected.scope, |_, device, _| {
        yichen_interconnect::sign_transfer_received_stream(device, TransferReceivedStreamClaims { protocol_version: 1,
            descriptor: binding.descriptor.clone(), context: binding.context.clone(), ticket_id: ticket.ticket_id,
            receiver: receiver.clone(), sha256: sha256.clone() }).map_err(super::super::appearance_binary_client::map_binary_error)
    })?;
    // This original durable intent closes the acceptance -> local-effect crash
    // interval. It is not evidence that the Host accepted or that bytes committed.
    if sink.reserve_download_commit(&binding.descriptor, &sha256, &binding.context).map_err(file_error)? != LocalFileEffectState::Prepared {
        return Err("transfer.effect_uncertain".into());
    }
    driver.check()?;
    let Response::ReceiverCommitAccepted { acceptance, .. } = driver.action(&Action::PrepareReceiverCommit { proof })?
        else { return Err("remote.response_binding_invalid".into()); };
    validate_acceptance(driver, &preparation, &receiver, &acceptance)?;
    if let Some(continuation) = &driver.continuation { continuation.record_acceptance(&acceptance)?; }
    let receipt = session.commit(ipc::unix_time_ms()?, guard.as_ref(), &descriptor_source, &mut sink).map_err(RunError::core)?;
    return_receipt(driver, acceptance, receipt)?;
    Ok(TurnOutcome::Terminal)
}

fn finish_accepted(driver: &mut Driver, _entry: &Arc<ClientEntry>, domain: &crate::local_file_runtime::CapturedLocalFileDomain,
    preparation: &DownloadReceiverPreparation, receiver: &TransferReceiverIntent,
    acceptance: TransferReceiverCommitAcceptance, host_receipt: Option<TransferCommitReceipt>) -> Result<TurnOutcome, RunError> {
    validate_acceptance(driver, preparation, receiver, &acceptance)?;
    if let Some(continuation) = &driver.continuation { continuation.record_acceptance(&acceptance)?; }
    let descriptor = &acceptance.claims.descriptor;
    let context = &acceptance.claims.context;
    // Durable acceptance binds only this effect/receipt, not a renewed byte lease.
    let guard = driver.guard_for(descriptor, context);
    let receipt = match domain.manager.lookup_download_receipt(&domain.actor, &preparation.staging_id,
        descriptor, context, guard.as_ref()).map_err(file_error)? {
        Some(receipt) => receipt,
        None => {
            let Some(reservation) = preparation.commit_reservation.as_ref() else { return Err("transfer.effect_uncertain".into()); };
            if reservation.sha256 != acceptance.claims.sha256 { return Err("remote.response_binding_invalid".into()); }
            if reservation.state != LocalFileEffectState::Prepared { return Ok(TurnOutcome::Again); }
            let mut sink = domain.manager.resume_download_receiver(&domain.actor, &preparation.staging_id,
                descriptor, context, guard.clone()).map_err(file_error)?;
            sink.commit(CommitRequest { descriptor, staging_id: &preparation.staging_id,
                sha256: &acceptance.claims.sha256 }, context, guard.as_ref()).map_err(RunError::core)?
        }
    };
    if let Some(expected) = host_receipt {
        if receipt != expected { return Err("transfer.integrity".into()); }
    } else { return_receipt(driver, acceptance, receipt)?; }
    Ok(TurnOutcome::Terminal)
}

fn return_receipt(driver: &mut Driver, acceptance: TransferReceiverCommitAcceptance, receipt: TransferCommitReceipt)
    -> Result<(), &'static str> {
    let proof = driver.app.state::<DesktopIdentityState>().with_current_interconnect_material(&driver.selected.scope, |_, device, _| {
        yichen_interconnect::sign_transfer_receiver_receipt(device, TransferReceiverReceiptClaims { protocol_version: 1,
            acceptance, receipt: receipt.clone() }).map_err(super::super::appearance_binary_client::map_binary_error)
    })?;
    let Response::Task { task, receipt: Some(actual), .. } = driver.action(&Action::ReceiverReceipt { proof })?
        else { return Err("transfer.effect_uncertain"); };
    if task.state != UnifiedTransferState::Completed || actual != receipt { return Err("transfer.effect_uncertain"); }
    Ok(())
}

pub(super) fn receiver(driver: &Driver, preparation: &DownloadReceiverPreparation) -> Result<TransferReceiverIntent, &'static str> {
    if preparation.operation_id.is_empty() || preparation.source.source_id != driver.selected.known.workspace_id {
        return Err("remote.response_binding_invalid");
    }
    Ok(TransferReceiverIntent { preparation_id: preparation.staging_id.clone(), device_id: driver.selected.scope.native.device_id.clone(),
        storage_owner: driver.selected.scope.native.owner_person_id.clone(), destination: preparation.sink_object.clone().ok_or("local_files.intake_uncertain")? })
}
fn validate_binding(driver: &Driver, preparation: &DownloadReceiverPreparation, receiver: &TransferReceiverIntent,
    descriptor: &UnifiedTransferDescriptor, context: &AuthenticatedTransferContext) -> Result<(), &'static str> {
    descriptor.validate().map_err(|_| "remote.response_invalid")?;
    context.validate().map_err(|_| "remote.response_invalid")?;
    if descriptor.direction != TransferDirection::Download || descriptor.identity.idempotency_key != preparation.operation_id
        || descriptor.identity.source_id != preparation.source.source_id || context.source_id != preparation.source.source_id
        || context.actor != preparation.source.actor || descriptor.source.domain != "system.local_file_manager"
        || descriptor.source.object_id != preparation.source.entry_ref || descriptor.source.version != preparation.source.expected_revision
        || descriptor.total_bytes != preparation.source.total_bytes || descriptor.sink != receiver.destination
        || preparation.descriptor.as_ref().is_some_and(|old| old != descriptor)
        || !matches!(&context.actor, TransferActor::ServerMember { member_id, device_id }
            if device_id == &driver.selected.scope.native.device_id
                && Some(member_id) == driver.selected.known.member_card.as_ref().map(|card| &card.claims.member_id)) {
        return Err("remote.response_binding_invalid");
    }
    Ok(())
}
fn validate_acceptance(driver: &Driver, preparation: &DownloadReceiverPreparation, receiver: &TransferReceiverIntent,
    acceptance: &TransferReceiverCommitAcceptance) -> Result<(), &'static str> {
    acceptance.validate().map_err(|_| "remote.response_invalid")?;
    validate_binding(driver, preparation, receiver, &acceptance.claims.descriptor, &acceptance.claims.context)?;
    if acceptance.claims.receiver != *receiver { return Err("remote.response_binding_invalid"); }
    Ok(())
}
struct DescriptorSource(UnifiedTransferDescriptor);
impl TransferSource for DescriptorSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        Ok(SourceSnapshot { object: self.0.source.clone(), total_bytes: self.0.total_bytes })
    }
    fn read_chunk(&mut self, _: &TransferObjectRef, _: u64, _: u32) -> Result<Vec<u8>, CoreError> {
        Err(CoreError::SourceUnavailable)
    }
}
