//! Native orchestration over the one canonical control/core/binary protocol.
//! Durable local facts are passive evidence under the original Host operation.
use std::{net::SocketAddr, sync::{Arc, atomic::AtomicBool}, time::{Duration, Instant}};

use yichen_contracts::{ComponentUserDataPreparation, RemoteAuthenticatedSession, TransferActor, TransferCommitReceipt, TransferDirection,
    TransferEnqueueRequest, TransferManagementRequest as Action, TransferManagementResponse as Response,
    TransferReceivedStreamClaims, TransferReceiverCommitAcceptance, TransferReceiverReceiptClaims,
    TransferReceiverIntent, TransferResumeState, TransferTaskBinding, TransferTaskStatus, TransferTaskTicket,
    UnifiedTransferDescriptor, UnifiedTransferIdentity, UnifiedTransferState, canonical_transfer_identity};
use yichen_interconnect::{PinnedServerCertificate, binary_data::{BinaryDataError, BinaryRangeRequest, BinaryRangeTransportEvent},
    client::{ClientError, unix_time_ms}, sign_transfer_received_stream, sign_transfer_receiver_receipt};
use yichen_transfer::{core::{AuthorizationGuard, AuthorizationPoint, CommitRequest, CoreError,
    TransferSession, TransferSink}, scheduler::{ScheduledTransfer, TrafficClass}};

use crate::{RemoteClient, state::{NativeWork, Scope}, transfers::VerifiedTransferResponse};
use super::{byte_channel::ByteChannel, guard::{DescriptorSource, ReceiverGuard}, platform::{BulkPermit, NativeFiles},
    preparation::PreparedReceiver, recovery::DestinationPurpose, sink::HeldReceiver,
    receiver_capacity::remaining_verified_bytes, receiver_resume::session_fingerprint,
    receiver_retirement::{observe_original_returns, ReceiverReturnObservation}};

pub(super) enum DownloadCompletion {
    UserFile { record_id: String, receipt: TransferCommitReceipt, task: TransferTaskStatus },
    PrivateCache { record_id: String, receipt: TransferCommitReceipt, entity_fingerprint: String },
    PrivateMedia { descriptor: UnifiedTransferDescriptor, record_id: String, receipt: TransferCommitReceipt,
        entity_fingerprint: String, reader: Option<super::media_port::NativeMediaReader> },
    UserDataMissing,
    PrivateUserData { descriptor: UnifiedTransferDescriptor, receiver: TransferReceiverIntent,
        host_prepared_fingerprint: String, record_id: String, receipt: TransferCommitReceipt, entity_fingerprint: String,
        reader: Option<super::completed::NativeUserDataReader> },
}

#[must_use]
pub(super) struct DownloadResult {
    pub outcome: Result<DownloadCompletion, ClientError>,
    /// Host completion and native resource drain are distinct facts.
    pub resources_draining: bool,
}

pub(super) struct DownloadDriver {
    client: RemoteClient,
    scope: Scope,
    session: RemoteAuthenticatedSession,
    work: Option<NativeWork>,
    bulk: Option<BulkPermit>,
    channel: Option<ByteChannel>,
    peer: Option<SocketAddr>,
    pinned: Option<PinnedServerCertificate>,
    original_query: Option<UnifiedTransferIdentity>,
    recovery_query_only: bool,
    body_suppressed: bool,
    body_attempted: bool,
    interrupted: Option<BinaryRangeTransportEvent>,
    observed_paused: bool,
}

impl DownloadDriver {
    /// Both permits are admitted by the existing native client before any
    /// background dispatch. Scope/session come from native authentication.
    pub(super) fn new(client: RemoteClient, scope: Scope, session: RemoteAuthenticatedSession,
        work: NativeWork, bulk: BulkPermit) -> Self {
        Self { client, scope, session, work: Some(work), bulk: Some(bulk), channel: None, peer: None, pinned: None,
            original_query: None, recovery_query_only: false, body_suppressed: false, body_attempted: false,
            interrupted: None, observed_paused: false }
    }

    pub(super) fn with_original_recovery(mut self, identity: UnifiedTransferIdentity,
        query_only: bool, body_suppressed: bool) -> Self {
        self.original_query = Some(identity);
        self.recovery_query_only = query_only;
        self.body_suppressed = body_suppressed;
        self
    }

    pub(super) fn run(mut self, prepared: PreparedReceiver, new_request: Option<TransferEnqueueRequest>,
        explicit_resume: bool, native: &NativeFiles) -> DownloadResult {
        let original = prepared.preparation().clone();
        let outcome = self.execute(prepared, new_request, explicit_resume);
        // execute has returned its original writer on error. Record all typed
        // control/pause observations in one original lease/state write, never
        // from labels. Body suppression was written with that writer held.
        if outcome.is_err() {
            let mut observations = Vec::new();
            if let Some(event) = self.interrupted { observations.push(ReceiverReturnObservation::Interrupted(event)); }
            if self.observed_paused { observations.push(ReceiverReturnObservation::Paused); }
            let _ = observe_original_returns(native, &original, observations);
        }
        // Keep ownership in self while close polls: an unwind during close
        // must take the same nonblocking handoff path as an execute unwind.
        let resources_draining = self.channel.as_mut().is_some_and(|channel|
            !channel.close_until(Instant::now() + Duration::from_secs(5)));
        if resources_draining {
            self.retain_unfinished();
        } else {
            self.channel.take();
        }
        DownloadResult { outcome, resources_draining }
    }

    fn retain_unfinished(&mut self) {
        if let Some((channel, work, bulk)) = take_unfinished(&mut self.channel, &mut self.work, &mut self.bulk) {
            self.client.core.native_file_owner.retain_binary_tail(channel, work, bulk);
        }
    }

    fn action(&mut self, action: &Action) -> Result<Response, ClientError> {
        let interrupted = &mut self.interrupted;
        let VerifiedTransferResponse { response, control_peer, pinned } = self.client.send_transfer_until_observed(
            &self.scope, &self.session, action, Instant::now() + Duration::from_secs(15),
            &mut |event| { interrupted.get_or_insert(event); })?;
        self.peer = Some(control_peer);
        self.pinned = Some(pinned);
        Ok(response)
    }

    fn execute(&mut self, mut prepared: PreparedReceiver, new_request: Option<TransferEnqueueRequest>,
        explicit_resume: bool) -> Result<DownloadCompletion, ClientError> {
        self.client.check_transfer_session(&self.scope, &self.session)?;
        if prepared.requires_explicit_resume() && !explicit_resume { return Err("transfer.paused".into()); }
        let fresh_enqueue = prepared.facts().enqueue_request.is_none() && new_request.is_some();
        if let Some(request) = new_request { prepared.enqueue_intent(request).map_err(core_error)?; }
        let original_request = prepared.facts().enqueue_request.clone().ok_or("transfer.invalid_state")?;
        let userdata = matches!(prepared.preparation().purpose, DestinationPurpose::PrivateUserDataResult { .. });
        let mut initial = if let Some(identity) = self.original_query.clone() {
            self.action(&Action::Query { identity })?
        } else if let Some(descriptor) = &prepared.facts().descriptor {
            self.action(&Action::Query { identity: descriptor.identity.clone() })?
        } else if fresh_enqueue {
            self.action(&Action::Enqueue { request: original_request.clone() })?
        } else {
            let original = prepared.preparation();
            let identity = canonical_transfer_identity(&original.source_id, &original.actor, &original.operation_id)
                .map_err(|_| "transfer.invalid_request")?;
            self.action(&Action::Query { identity })?
        };
        let mut userdata_fingerprint = prepared.facts().userdata_prepared_fingerprint.clone();
        if let Response::ComponentUserDataPrepared { preparation } = initial {
            let request = prepared.facts().enqueue_request.as_ref().ok_or("transfer.invalid_state")?;
            preparation.validate_for(request).map_err(|_| "remote.response_binding_invalid")?;
            if !matches!(prepared.preparation().purpose, DestinationPurpose::PrivateUserDataResult { .. }) {
                return Err("remote.response_binding_invalid".into());
            }
            match preparation {
                ComponentUserDataPreparation::Missing { request_fingerprint, .. } => {
                    if !fresh_enqueue { return Err("remote.response_binding_invalid".into()); }
                    prepared.observe_userdata_missing(&request_fingerprint, ||
                        self.client.check_transfer_session(&self.scope, &self.session).map_err(|_| CoreError::Revoked))
                        .map_err(core_error)?;
                    return Ok(DownloadCompletion::UserDataMissing);
                }
                ComponentUserDataPreparation::Ready { binding, ticket, prepared_fingerprint, .. } => {
                    if prepared.facts().userdata_missing.is_some()
                        || userdata_fingerprint.as_ref().is_some_and(|fp| fp != &prepared_fingerprint) {
                        return Err("transfer.effect_uncertain".into());
                    }
                    userdata_fingerprint = Some(prepared_fingerprint);
                    initial = Response::Ticket { binding, ticket };
                }
            }
        }
        if let Response::Task { task, acceptance: Some(acceptance), receipt } = &initial {
            if !matches!(task.state, UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain | UnifiedTransferState::Completed) {
                return Err("remote.response_binding_invalid".into());
            }
            return self.finish_accepted(prepared, acceptance.clone(), receipt.clone(), initial, explicit_resume);
        }
        if prepared.facts().dispatched || prepared.facts().acceptance.is_some() {
            // No disappearance of a remote fact can authorize a second effect.
            return Err("transfer.effect_uncertain".into());
        }
        if let Response::Task { task, .. } = &initial
            && task.state == UnifiedTransferState::Paused && !explicit_resume {
            self.observed_paused = true;
            return Err("transfer.paused".into());
        }
        // Query-only never issues another Prepare/Enqueue or a new effect.
        // A new session/manual retry only unlocks body-attempt suppression.
        if prepared.facts().commit_sha256.is_some() || prepared.facts().receipt.is_some() {
            return Err("transfer.effect_uncertain".into());
        }
        if self.body_suppressed { return Err("transfer.source_unavailable".into()); }
        if self.recovery_query_only { return Err("transfer.effect_uncertain".into()); }
        let (mut binding, mut ticket, recovered_fingerprint) = self.ticket(initial, explicit_resume, &original_request, userdata)?;
        if let Some(fingerprint) = recovered_fingerprint {
            if userdata_fingerprint.as_ref().is_some_and(|expected| expected != &fingerprint) {
                return Err("transfer.effect_uncertain".into());
            }
            userdata_fingerprint = Some(fingerprint);
        }
        let guard = Arc::new(ReceiverGuard::new(self.client.clone(), self.scope.clone(), self.session.clone(),
            binding.descriptor.clone(), binding.context.clone()).map_err(core_error)?);
        let mut sink = prepared.bind_with_fingerprint(binding.descriptor.clone(), binding.context.clone(),
            userdata_fingerprint, guard.clone()).map_err(core_error)?;
        sink.observe_connection(true, unix_time_ms()?, explicit_resume).map_err(core_error)?;
        let source = DescriptorSource(binding.descriptor.clone());
        let original = sink.record.facts().preparation.as_ref().ok_or("transfer.invalid_state")?.clone();
        let remaining = remaining_verified_bytes(&binding.descriptor, &sink.record.facts().chunks)
            .map_err(|error| ClientError::Local(error.code()))?;
        #[cfg(windows)]
        sink.reserve_receive_capacity(&binding.descriptor, self.bulk.as_ref().ok_or("transfer.invalid_state")?, remaining)?;
        self.body_attempted = true;
        let result = (|| -> Result<Response, ClientError> {
            // True current control/ticket/source qualification precedes a byte
            // connection. Connect before a necessary cold readback; handshake
            // failure must not reread a large already-received body.
            if remaining > 0 {
                self.channel = Some(ByteChannel::connect(self.peer.ok_or("remote.response_binding_invalid")?,
                    self.pinned.as_ref().ok_or("remote.response_binding_invalid")?, Instant::now() + Duration::from_secs(5))
                    .map_err(binary_error)?);
            }
            let mut transfer = TransferSession::restore(TransferResumeState {
                descriptor: binding.descriptor.clone(), actor: binding.context.actor.clone(),
                staging_id: original.receiver.preparation_id.clone(), state: UnifiedTransferState::Admitted,
                verified_chunks: sink.record.facts().chunks.values().cloned().collect(), verified_sha256: None,
                expires_at_unix_ms: binding.expires_at_unix_ms }, binding.descriptor.clone(), binding.context.clone(),
                unix_time_ms()?, Default::default(), guard.as_ref(), &source, &mut sink).map_err(|error| {
                    let facts = sink.record.facts();
                    if error == CoreError::Integrity && facts.commit_sha256.is_none() && facts.acceptance.is_none()
                        && !facts.dispatched && facts.receipt.is_none() {
                        ClientError::Local("transfer.receiver_data_corrupt")
                    } else { core_error(error) }
                })?;
            if sink.record.facts().commit_sha256.is_some() && transfer.next_missing_offset().is_some() {
                return Err("transfer.integrity".into());
            }
            let scheduler = self.client.core.native_file_owner.scheduler().map_err(core_error)?;
            let scheduled = scheduled(&binding)?;
            let cancelled = AtomicBool::new(false);
            while let Some(offset) = transfer.next_missing_offset() {
                guard.authorize(&binding.context, &binding.descriptor, AuthorizationPoint::ReadSource).map_err(core_error)?;
                if ticket.expires_at_unix_ms.saturating_sub(unix_time_ms()?) <= 15_000 {
                    let renewed = self.action(&Action::RenewTicket { identity: binding.descriptor.identity.clone() })?;
                    let (current, next_ticket, fingerprint) = self.ticket(renewed, false, &original_request, userdata)?;
                    if fingerprint.as_ref().is_some_and(|fp| sink.record.facts().userdata_prepared_fingerprint.as_ref() != Some(fp)) {
                        return Err("remote.response_binding_invalid".into());
                    }
                    if current.descriptor != binding.descriptor || current.context != binding.context {
                        // Release this exact writer and return to original-op
                        // recovery. Never mutate the accepted chunk/context here.
                        return Err("remote.request_context_changed".into());
                    }
                    binding = current;
                    ticket = next_ticket;
                    transfer.extend_technical_lease(binding.expires_at_unix_ms, unix_time_ms()?, guard.as_ref()).map_err(core_error)?;
                }
                let deadline = Instant::now() + Duration::from_secs(15);
                let _quantum = scheduler.acquire(scheduled.clone(), deadline, &cancelled).map_err(core_error)?;
                guard.authorize(&binding.context, &binding.descriptor, AuthorizationPoint::ReadSource).map_err(core_error)?;
                let length = binding.descriptor.chunk_length(offset).map_err(|_| "transfer.invalid_request")?;
                let range = BinaryRangeRequest { transfer_id: binding.descriptor.identity.transfer_id.clone(),
                    object: binding.descriptor.source.clone(), direction: TransferDirection::Download, offset, length };
                let chunk = match self.channel.as_ref().ok_or("transfer.invalid_state")?.download(ticket.bearer.expose(), &range, deadline) {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        // A binary fault releases this transfer turn, but is not
                        // evidence that the authenticated workspace disconnected.
                        // Only the original control observer may start that clock.
                        return Err(binary_error(error));
                    }
                };
                transfer.receive_chunk(&binding.descriptor.source.version, offset, &chunk.bytes, &chunk.sha256,
                    unix_time_ms()?, guard.as_ref(), &mut sink).map_err(core_error)?;
                #[cfg(windows)]
                self.bulk.as_ref().ok_or("transfer.invalid_state")?.received_verified(length)
                    .map_err(|error| ClientError::Local(error.code()))?;
                sink.observe_connection(true, unix_time_ms()?, false).map_err(core_error)?;
            }
            #[cfg(all(windows, feature = "owned-consumer-fixture"))]
            self.client.core.native_file_owner.receiver_before_commit(&original.operation_id)?;
            let sha256 = sink.verify_received_and_reserve(&mut transfer, unix_time_ms()?, &source).map_err(core_error)?;
            self.client.check_transfer_session(&self.scope, &self.session)?;
            let proof = sign_transfer_received_stream(&self.scope.material.device, TransferReceivedStreamClaims {
                protocol_version: 1, descriptor: binding.descriptor.clone(), context: binding.context.clone(),
                ticket_id: ticket.ticket_id, receiver: original.receiver, sha256 }).map_err(binary_error)?;
            let Response::ReceiverCommitAccepted { acceptance, .. } = self.action(&Action::PrepareReceiverCommit { proof })?
                else { return Err("transfer.effect_uncertain".into()); };
            sink.record_acceptance(acceptance.clone()).map_err(core_error)?;
            let receipt = transfer.commit(unix_time_ms()?, guard.as_ref(), &source, &mut sink).map_err(core_error)?;
            self.return_receipt(&mut sink, acceptance, receipt)
        })();
        let confirmed = self.finish_body_attempt(&mut sink, result, explicit_resume)?;
        completion(sink, &confirmed)
    }

    fn finish_body_attempt(&self, sink: &mut HeldReceiver, result: Result<Response, ClientError>,
        explicit_resume: bool) -> Result<Response, ClientError> {
        if result.is_err() && self.body_attempted && self.original_query.is_some() && !explicit_resume {
            sink.observe_automatic_resume_failure(session_fingerprint(&self.session.session_id)).map_err(core_error)?;
        }
        result
    }

    fn ticket(&mut self, response: Response, explicit_resume: bool, original_request: &TransferEnqueueRequest,
        userdata: bool) -> Result<(TransferTaskBinding, TransferTaskTicket, Option<String>), ClientError> {
        match response {
            Response::Enqueued { binding, ticket, .. } | Response::Ticket { binding, ticket } => Ok((binding, ticket, None)),
            Response::ComponentUserDataPrepared { preparation } => {
                if !userdata { return Err("remote.response_binding_invalid".into()); }
                preparation.validate_for(original_request).map_err(|_| "remote.response_binding_invalid")?;
                match preparation {
                    ComponentUserDataPreparation::Ready { binding, ticket, prepared_fingerprint, .. } =>
                        Ok((binding, ticket, Some(prepared_fingerprint))),
                    ComponentUserDataPreparation::Missing { .. } => Err("remote.response_binding_invalid".into()),
                }
            }
            Response::Task { task, acceptance: None, receipt: None } => {
                let action = match task.state {
                    UnifiedTransferState::Disconnected => Action::Resume { identity: task.identity, expected_revision: task.revision },
                    UnifiedTransferState::Paused if explicit_resume => Action::Resume { identity: task.identity, expected_revision: task.revision },
                    UnifiedTransferState::Paused => { self.observed_paused = true; return Err("transfer.paused".into()); },
                    UnifiedTransferState::Admitted | UnifiedTransferState::Transferring => Action::RenewTicket { identity: task.identity },
                    UnifiedTransferState::Revoked => return Err("transfer.revoked".into()),
                    _ => return Err("transfer.invalid_state".into()),
                };
                let response = self.action(&action)?;
                // Renew/Resume's original authenticated Ready supplies the
                // userdata fingerprint; the client never guesses it from Ticket.
                match response {
                    Response::Ticket { .. } | Response::ComponentUserDataPrepared { .. } =>
                        self.ticket(response, false, original_request, userdata),
                    _ => Err("remote.response_binding_invalid".into()),
                }
            }
            _ => Err("remote.response_binding_invalid".into()),
        }
    }

    fn finish_accepted(&mut self, prepared: PreparedReceiver, acceptance: TransferReceiverCommitAcceptance,
        host_receipt: Option<TransferCommitReceipt>, initial: Response, explicit_resume: bool) -> Result<DownloadCompletion, ClientError> {
        let descriptor = acceptance.claims.descriptor.clone();
        let context = acceptance.claims.context.clone();
        let guard = Arc::new(ReceiverGuard::new(self.client.clone(), self.scope.clone(), self.session.clone(),
            descriptor.clone(), context.clone()).map_err(core_error)?);
        let mut sink = prepared.bind(descriptor.clone(), context.clone(), guard.clone()).map_err(core_error)?;
        sink.record_acceptance(acceptance.clone()).map_err(core_error)?;
        if sink.record.facts().receipt.is_none() {
            if self.body_suppressed { return Err("transfer.source_unavailable".into()); }
            self.body_attempted = true;
        }
        let result = (|| -> Result<Response, ClientError> {
            let receipt = match sink.lookup_receipt(&descriptor, &context).map_err(core_error)? {
                Some(receipt) => receipt,
                None if !sink.record.facts().dispatched => sink.commit(CommitRequest { descriptor: &descriptor,
                    staging_id: &acceptance.claims.receiver.preparation_id, sha256: &acceptance.claims.sha256 },
                    &context, guard.as_ref()).map_err(core_error)?,
                None => return Err("transfer.effect_uncertain".into()),
            };
            let confirmed = if let Some(expected) = host_receipt {
                if receipt != expected { return Err("transfer.integrity".into()); }
                sink.record_host_confirmation(&initial).map_err(core_error)?;
                initial
            } else { self.return_receipt(&mut sink, acceptance, receipt)? };
            Ok(confirmed)
        })();
        let confirmed = self.finish_body_attempt(&mut sink, result, explicit_resume)?;
        completion(sink, &confirmed)
    }

    fn return_receipt(&mut self, sink: &mut HeldReceiver, acceptance: TransferReceiverCommitAcceptance,
        receipt: TransferCommitReceipt) -> Result<Response, ClientError> {
        self.client.check_transfer_session(&self.scope, &self.session)?;
        let proof = sign_transfer_receiver_receipt(&self.scope.material.device, TransferReceiverReceiptClaims {
            protocol_version: 1, acceptance, receipt }).map_err(binary_error)?;
        let response = self.action(&Action::ReceiverReceipt { proof })?;
        sink.record_host_confirmation(&response).map_err(core_error)?;
        Ok(response)
    }
}

impl Drop for DownloadDriver {
    fn drop(&mut self) {
        // No IO, block_on, joining or replacement thread during unwinding.
        // The existing owner retains the original runtime and both permits.
        self.retain_unfinished();
    }
}

fn take_unfinished<C, W, B>(channel: &mut Option<C>, work: &mut Option<W>, bulk: &mut Option<B>)
    -> Option<(C, W, B)> {
    channel.take().map(|channel| (channel, work.take().expect("live channel owns original native work"),
        bulk.take().expect("live channel owns original bulk admission")))
}

fn completion(sink: HeldReceiver, confirmed: &Response) -> Result<DownloadCompletion, ClientError> {
    let facts = sink.record.facts();
    let prepared = facts.preparation.as_ref().ok_or("transfer.invalid_state")?;
    if !facts.confirmed { return Err("transfer.effect_uncertain".into()); }
    if matches!(prepared.purpose, DestinationPurpose::PrivateUserDataResult { .. }) {
        facts.confirm_response(confirmed).map_err(|_| ClientError::from("transfer.effect_uncertain"))?;
        let descriptor = facts.descriptor.clone().ok_or("transfer.effect_uncertain")?;
        let receiver = prepared.receiver.clone();
        let host_prepared_fingerprint = facts.userdata_prepared_fingerprint.clone().ok_or("transfer.effect_uncertain")?;
        let record_id = prepared.record_id.clone();
        let receipt = facts.receipt.clone().ok_or("transfer.effect_uncertain")?;
        let entity_fingerprint = prepared.selection.staging.fingerprint().map_err(|_| "transfer.effect_uncertain")?;
        let reader = sink.into_live_userdata_reader().map_err(core_error)?;
        Ok(DownloadCompletion::PrivateUserData { descriptor, receiver, host_prepared_fingerprint, record_id, receipt,
            entity_fingerprint, reader })
    } else if matches!(prepared.purpose, DestinationPurpose::PrivateMediaResult { .. }) {
        facts.confirm_response(confirmed).map_err(|_| ClientError::from("transfer.effect_uncertain"))?;
        let descriptor = facts.descriptor.clone().ok_or("transfer.effect_uncertain")?;
        let record_id = prepared.record_id.clone();
        let receipt = facts.receipt.clone().ok_or("transfer.effect_uncertain")?;
        let entity_fingerprint = prepared.selection.staging.fingerprint().map_err(|_| "transfer.effect_uncertain")?;
        let reader = sink.into_live_media_reader().map_err(core_error)?;
        Ok(DownloadCompletion::PrivateMedia { descriptor, record_id, receipt, entity_fingerprint, reader })
    } else if matches!(prepared.purpose, DestinationPurpose::PrivateAppearanceCache { .. }) {
        let (record_id, receipt, entity_fingerprint) = sink.into_confirmed_cache_locator().map_err(core_error)?;
        Ok(DownloadCompletion::PrivateCache { record_id, receipt, entity_fingerprint })
    } else {
        facts.confirm_response(confirmed).map_err(|_| ClientError::from("transfer.effect_uncertain"))?;
        let Response::Task { task, .. } = confirmed else { return Err("transfer.effect_uncertain".into()); };
        Ok(DownloadCompletion::UserFile { record_id: prepared.record_id.clone(),
            receipt: facts.receipt.clone().ok_or("transfer.effect_uncertain")?, task: task.clone() })
    }
}

fn scheduled(binding: &TransferTaskBinding) -> Result<ScheduledTransfer, ClientError> {
    use sha2::Digest;
    let TransferActor::ServerMember { member_id, .. } = &binding.context.actor else { return Err("transfer.denied".into()); };
    let encoded = serde_json::to_vec(&binding.descriptor.identity).map_err(|_| "transfer.invalid_request")?;
    Ok(ScheduledTransfer { transfer_id: format!("{:x}", sha2::Sha256::digest(encoded)),
        source_id: binding.context.source_id.clone(), principal_id: member_id.clone(), class: TrafficClass::Bulk,
        quantum_bytes: binding.descriptor.chunk_bytes })
}

pub(super) fn core_error(error: CoreError) -> ClientError {
    let code = match error {
        CoreError::InvalidContract | CoreError::UnsupportedVersion => "transfer.invalid_request",
        CoreError::InvalidState => "transfer.invalid_state", CoreError::LimitExceeded => "transfer.limited",
        CoreError::AuthorizationDenied => "transfer.denied", CoreError::Revoked => "transfer.revoked",
        CoreError::Conflict => "transfer.conflict", CoreError::Integrity | CoreError::ReceiptMismatch => "transfer.integrity",
        CoreError::Expired => "transfer.expired", CoreError::SourceUnavailable => "transfer.source_unavailable",
        CoreError::StorageUnavailable => "transfer.storage_unavailable", CoreError::EffectUncertain => "transfer.effect_uncertain",
    };
    code.into()
}
fn binary_error(error: BinaryDataError) -> ClientError {
    let code = match error {
        BinaryDataError::InvalidRequest | BinaryDataError::Protocol => "transfer.invalid_request",
        BinaryDataError::Unauthorized => "transfer.denied", BinaryDataError::Revoked => "transfer.revoked",
        BinaryDataError::Conflict => "transfer.conflict", BinaryDataError::Integrity => "transfer.integrity",
        BinaryDataError::Limited => "transfer.limited", BinaryDataError::Timeout => "remote.timeout",
        BinaryDataError::TransportInterrupted => "remote.transport_interrupted",
        BinaryDataError::Tls | BinaryDataError::Unavailable => "transfer.source_unavailable",
    };
    code.into()
}

#[cfg(test)]
mod tests {
    use super::take_unfinished;
    use std::sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}};

    struct Probe(Arc<AtomicUsize>);
    impl Drop for Probe {
        fn drop(&mut self) { self.0.fetch_add(1, Ordering::SeqCst); }
    }
    struct ExitOwner {
        channel: Option<Probe>, work: Option<Probe>, bulk: Option<Probe>,
        retained: Arc<Mutex<Vec<(Probe, Probe, Probe)>>>,
    }
    impl Drop for ExitOwner {
        fn drop(&mut self) {
            if let Some(tail) = take_unfinished(&mut self.channel, &mut self.work, &mut self.bulk) {
                self.retained.lock().unwrap().push(tail);
            }
        }
    }

    /// Ownership-only proof of the same handoff used by DownloadDriver::drop.
    /// Real TLS pump completion remains the original close_until loopback gate.
    #[test]
    fn unfinished_channel_unwind_handoff_keeps_both_original_permits_until_tail_release() {
        let drops = Arc::new(AtomicUsize::new(0));
        let retained = Arc::new(Mutex::new(Vec::new()));
        let result = std::panic::catch_unwind({
            let drops = drops.clone();
            let retained = retained.clone();
            move || {
                let _owner = ExitOwner { channel: Some(Probe(drops.clone())), work: Some(Probe(drops.clone())),
                    bulk: Some(Probe(drops)), retained };
                panic!("synthetic execute or close unwind");
            }
        });
        assert!(result.is_err());
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert_eq!(retained.lock().unwrap().len(), 1);
        retained.lock().unwrap().clear();
        assert_eq!(drops.load(Ordering::SeqCst), 3);
        // A normally joined/taken channel cannot be retained a second time.
        let mut channel: Option<Probe> = None;
        let mut work = Some(Probe(drops.clone()));
        let mut bulk = Some(Probe(drops.clone()));
        assert!(take_unfinished(&mut channel, &mut work, &mut bulk).is_none());
        assert!(work.is_some() && bulk.is_some());
        drop((work, bulk));
        assert_eq!(drops.load(Ordering::SeqCst), 5);
    }

    #[cfg(windows)]
    #[test]
    fn original_capacity_permit_survives_the_actual_driver_handoff_until_owned_tail_release() {
        use super::super::{owner::{BulkPermit, NativeOwner}, receiver_capacity::{ReceiverCapacityError, ReceiverVolumeKey}};
        struct CapacityExitOwner {
            channel: Option<Probe>, work: Option<Probe>, bulk: Option<BulkPermit>,
            retained: Arc<Mutex<Vec<(Probe, Probe, BulkPermit)>>>,
        }
        impl Drop for CapacityExitOwner {
            fn drop(&mut self) {
                if let Some(tail) = take_unfinished(&mut self.channel, &mut self.work, &mut self.bulk) {
                    self.retained.lock().unwrap().push(tail);
                }
            }
        }
        let owner = NativeOwner::default();
        let volume = ReceiverVolumeKey::WindowsLocal { volume_namespace_utf16: "i:".encode_utf16().collect(), serial: 7 };
        let bulk = owner.begin_bulk().unwrap();
        bulk.reserve_capacity(bulk.capacity_observation().unwrap(), volume.clone(), 100, 70).unwrap();
        let second = owner.begin_bulk().unwrap();
        let drops = Arc::new(AtomicUsize::new(0));
        let retained = Arc::new(Mutex::new(Vec::new()));
        let result = std::panic::catch_unwind({
            let retained = retained.clone(); let drops = drops.clone();
            move || {
                let _driver = CapacityExitOwner { channel: Some(Probe(drops.clone())),
                    work: Some(Probe(drops)), bulk: Some(bulk), retained };
                panic!("synthetic close unwind with the original capacity permit");
            }
        });
        assert!(result.is_err());
        assert!(matches!(owner.begin_bulk(), Err("remote.control_busy")));
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(second);
        let later = owner.begin_bulk().unwrap();
        assert_eq!(later.reserve_capacity(later.capacity_observation().unwrap(), volume.clone(), 100, 31),
            Err(ReceiverCapacityError::InsufficientSpace));
        // This is the original handoff with a real BulkPermit, not a claim
        // that a modeled channel was an actual TLS pump or native OS join.
        retained.lock().unwrap().clear();
        assert_eq!(drops.load(Ordering::SeqCst), 2);
        later.reserve_capacity(later.capacity_observation().unwrap(), volume, 100, 100).unwrap();
    }
}
