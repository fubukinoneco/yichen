use super::*;
use yichen_interconnect::binary_data::BinaryRangeRequest;
use yichen_transfer::{client::UploadCursor, core::{CoreError, CoreLimits, TransferSource}};

pub(super) fn run(driver: &mut Driver, entry: &Arc<ClientEntry>, initial: Response,
    mut source: LocalFileTransferSource) -> Result<TurnOutcome, RunError> {
    let domain = crate::local_file_runtime::captured_owner_domain(&driver.app, &driver.selected.scope).map_err(file_error)?;
    if let Some(intent) = domain.manager.lookup_native_upload_finish(&domain.actor, &entry.operation_id).map_err(file_error)? {
        drop(source);
        return recover_finish(driver, &intent);
    }
    if let Response::Task { task, receipt, .. } = &initial {
        if task.state == UnifiedTransferState::Completed {
            let receipt = receipt.as_ref().ok_or("transfer.effect_uncertain")?;
            if receipt.size_bytes != source.describe().map_err(RunError::core)?.total_bytes {
                return Err("remote.response_binding_invalid".into());
            }
            return Ok(TurnOutcome::Terminal);
        }
        if matches!(task.state, UnifiedTransferState::Verifying | UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain) {
            // An accepted Finish belongs to the Host worker. Never resend it to
            // make the UI look finished, and do not retain a source cap to query.
            drop(source);
            return observe_finish(driver, &task.identity);
        }
        if matches!(task.state, UnifiedTransferState::Failed | UnifiedTransferState::Cancelled | UnifiedTransferState::Revoked) {
            return Ok(TurnOutcome::Terminal);
        }
    }
    let (mut binding, mut ticket) = driver.ticket(initial)?;
    let descriptor = binding.descriptor.clone();
    if descriptor.direction != TransferDirection::Upload || descriptor.source != source.describe().map_err(RunError::core)?.object
        || descriptor.total_bytes != source.describe().map_err(RunError::core)?.total_bytes {
        return Err("remote.response_binding_invalid".into());
    }
    entry.bind_descriptor(driver, &descriptor)?;
    let Response::Task { task, .. } = driver.query(&descriptor.identity)? else { return Err("remote.response_binding_invalid".into()); };
    let cursor_error = std::cell::Cell::new(None);
    let mut cursor = UploadCursor::from_verified_pages(&descriptor, task.revision, CoreLimits::default(), |after| {
        let response = driver.action(&Action::VerifiedRanges { identity: descriptor.identity.clone(),
            expected_revision: task.revision, after_offset: after, limit: 256 });
        match response {
            Ok(Response::VerifiedRanges { page }) => Ok(page),
            Ok(_) => Err(CoreError::ReceiptMismatch),
            Err(code) => { cursor_error.set(Some(code)); Err(CoreError::SourceUnavailable) }
        }
    }).map_err(|error| cursor_error.get().map(RunError::from).unwrap_or_else(|| RunError::core(error)))?;
    let scheduler = driver.app.state::<super::super::transfer_host_runtime::DesktopTransferHostState>().scheduler();
    let scheduled = driver.scheduled(&binding)?;
    let cancelled = AtomicBool::new(false);
    let (io, binary) = driver.binary()?;
    loop {
        if driver.stopped() {
            drop(source);
            driver.terminal_pause(&descriptor.identity)?;
            return Ok(TurnOutcome::Stopped);
        }
        driver.range_admission()?;
        let quantum = scheduler.acquire(scheduled.clone(), Instant::now() + Duration::from_secs(15), &cancelled)
            .map_err(RunError::core)?;
        let Some(chunk) = cursor.read_next(&mut source).map_err(RunError::core)? else { break; };
        if !chunk.already_verified {
            if ticket.expires_at_unix_ms.saturating_sub(ipc::unix_time_ms()?) <= 15_000 {
                let refreshed = driver.action(&Action::RenewTicket { identity: descriptor.identity.clone() })?;
                let (current, renewed) = driver.ticket(refreshed)?;
                if current.descriptor != descriptor || current.context.actor != binding.context.actor {
                    return Err("remote.response_binding_invalid".into());
                }
                binding = current;
                ticket = renewed;
            }
            driver.range_admission()?;
            let length = u32::try_from(chunk.bytes.len()).map_err(|_| RunError::from("transfer.invalid_request"))?;
            let range = BinaryRangeRequest { transfer_id: descriptor.identity.transfer_id.clone(), object: descriptor.sink.clone(),
                direction: TransferDirection::Upload, offset: chunk.offset, length };
            let digest = io.block_on(binary.upload(ticket.bearer.expose(), &range, &chunk.bytes, &chunk.sha256)).map_err(RunError::binary)?;
            if digest != chunk.sha256 { return Err("transfer.integrity".into()); }
        }
        drop(quantum);
    }
    let expected_sha256 = cursor.completed_sha256().map_err(RunError::core)?;
    driver.check()?;
    let Response::Task { task, .. } = driver.query(&descriptor.identity)? else { return Err("remote.response_binding_invalid".into()); };
    if driver.stopped() {
        drop(source);
        driver.terminal_pause(&descriptor.identity)?;
        return Ok(TurnOutcome::Stopped);
    }
    if !matches!(task.state, UnifiedTransferState::Admitted | UnifiedTransferState::Transferring) {
        return Err("transfer.invalid_state".into());
    }
    let intent = NativeFileUploadFinishIntent {
        descriptor: descriptor.clone(), expected_revision: task.revision, sha256: expected_sha256,
    };
    let domain = crate::local_file_runtime::captured_owner_domain(&driver.app, &driver.selected.scope).map_err(file_error)?;
    domain.manager.reserve_native_upload_finish(&domain.actor, &entry.operation_id, &intent).map_err(file_error)?;
    driver.check()?;
    #[cfg(test)]
    if driver.app.state::<DesktopInterconnectState>().file_transfers.fixture_before_finish(&entry.operation_id) {
        driver.check()?;
        drop(source);
        return Ok(TurnOutcome::Again);
    }
    // The immutable intent precedes sending. It is not an acceptance receipt;
    // recovery queries the original task before continuing its Finish handler.
    driver.action(&Action::FinishUpload { identity: descriptor.identity.clone(), expected_revision: task.revision })?;
    drop(source);
    Ok(TurnOutcome::Again)
}

pub(super) fn recover_finish(driver: &mut Driver, intent: &NativeFileUploadFinishIntent) -> Result<TurnOutcome, RunError> {
    let response = driver.query(&intent.descriptor.identity)?;
    let Response::Task { task, receipt, acceptance } = &response else { return Err("remote.response_binding_invalid".into()); };
    if task.identity != intent.descriptor.identity || task.direction != TransferDirection::Upload
        || task.total_bytes != intent.descriptor.total_bytes || acceptance.is_some() {
        return Err("remote.response_binding_invalid".into());
    }
    if task.state == UnifiedTransferState::Completed {
        let receipt = receipt.as_ref().ok_or("transfer.effect_uncertain")?;
        if receipt.identity != intent.descriptor.identity || receipt.object != intent.descriptor.sink
            || receipt.actor != actual_actor(driver)?
            || receipt.sha256 != intent.sha256 || receipt.size_bytes != intent.descriptor.total_bytes {
            return Err("transfer.integrity".into());
        }
        return Ok(TurnOutcome::Terminal);
    }
    match task.state {
        UnifiedTransferState::Failed | UnifiedTransferState::Cancelled | UnifiedTransferState::Revoked => Ok(TurnOutcome::Terminal),
        UnifiedTransferState::Paused => Err("transfer.paused".into()),
        UnifiedTransferState::Disconnected => {
            driver.ticket(response)?;
            Ok(TurnOutcome::Again)
        }
        UnifiedTransferState::Admitted | UnifiedTransferState::Transferring | UnifiedTransferState::Verifying => {
            if task.verified_bytes != intent.descriptor.total_bytes { return Err("transfer.conflict".into()); }
            if driver.stopped() { return Ok(TurnOutcome::Stopped); }
            driver.range_admission()?;
            // The authority's current Query revision continues the same intent;
            // it never rewrites the originally persisted expected_revision.
            driver.action(&Action::FinishUpload { identity: task.identity.clone(), expected_revision: task.revision })?;
            Ok(TurnOutcome::Again)
        }
        UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain => {
            if driver.stopped() { Ok(TurnOutcome::Stopped) } else { Ok(TurnOutcome::Again) }
        }
        _ => Err("transfer.invalid_state".into()),
    }
}

pub(super) fn observe_finish(driver: &mut Driver, identity: &UnifiedTransferIdentity) -> Result<TurnOutcome, RunError> {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let Response::Task { task, receipt, .. } = driver.query(identity)? else { return Err("remote.response_binding_invalid".into()); };
        match task.state {
            UnifiedTransferState::Completed if receipt.is_some() => return Ok(TurnOutcome::Terminal),
            UnifiedTransferState::Failed | UnifiedTransferState::Cancelled | UnifiedTransferState::Revoked => return Ok(TurnOutcome::Terminal),
            _ => {}
        }
        if driver.stopped() { return Ok(TurnOutcome::Stopped); }
        if Instant::now() >= deadline { return Ok(TurnOutcome::Again); }
        std::thread::sleep(Duration::from_millis(250));
    }
}
