//! Native consumers of the original canonical upload cursor and channel.
//! The intent belongs to its original held source, not another task queue.
use std::{net::SocketAddr, sync::{Arc, atomic::AtomicBool}, time::{Duration, Instant}};

use yichen_contracts::*;
use yichen_interconnect::{PinnedServerCertificate, binary_data::{BinaryDataError, BinaryRangeRequest},
    client::{ClientError, unix_time_ms}};
use yichen_transfer::{client::UploadCursor, core::{CoreError, TransferSource},
    scheduler::{ScheduledTransfer, TrafficClass}};

use crate::{RemoteClient, state::{NativeWork, Scope}, transfers::VerifiedTransferResponse};
use super::{byte_channel::ByteChannel, platform::{BulkPermit, NativeFiles, NativeError}, source::HeldSource};
use super::workspace_port::source_checkpoint::{NativeUploadCheckpoint, UploadEvent, UploadExecutionLease};

#[derive(Clone, Copy)]
enum UploadPurpose { WorkspaceFile, ComponentAsset, UserDataAtomicReplace }

pub(crate) struct NativeUploadIntent {
    request: TransferEnqueueRequest,
    purpose: UploadPurpose,
    descriptor: Option<UnifiedTransferDescriptor>,
    finish_sha256: Option<String>,
    userdata_prepared_fingerprint: Option<String>,
    dispatched: bool,
    checkpoint: Option<NativeUploadCheckpoint>,
}

impl NativeUploadIntent {
    pub(crate) fn new(request: TransferEnqueueRequest) -> Result<Self, ClientError> {
        request.validate().map_err(|_| "transfer.invalid_request")?;
        let purpose = match &request.resource {
            TransferResourceRequest::FileUpload { overwrite: None, .. } => UploadPurpose::WorkspaceFile,
            TransferResourceRequest::ComponentAssetUpload { .. } => UploadPurpose::ComponentAsset,
            TransferResourceRequest::ComponentUserDataAtomicReplaceUpload { .. } => UploadPurpose::UserDataAtomicReplace,
            _ => return Err("transfer.invalid_request".into()),
        };
        Ok(Self { request, purpose, descriptor: None, finish_sha256: None, userdata_prepared_fingerprint: None,
            dispatched: false, checkpoint: None })
    }
    pub(super) fn from_checkpoint(checkpoint: NativeUploadCheckpoint) -> Result<Self, ClientError> {
        let facts = checkpoint.facts();
        let mut intent = Self::new(facts.preparation.as_ref().ok_or("transfer.effect_uncertain")?.request.clone())?;
        intent.descriptor = facts.descriptor.clone();
        intent.finish_sha256 = facts.finish_sha256.clone();
        intent.dispatched = facts.dispatched;
        intent.checkpoint = Some(checkpoint);
        Ok(intent)
    }
    fn append(&mut self, event: UploadEvent) -> Result<(), ClientError> {
        if let Some(checkpoint) = &mut self.checkpoint { checkpoint.append(event)?; }
        Ok(())
    }
    fn dispatch(&mut self) -> Result<(), ClientError> {
        self.append(UploadEvent::EnqueueDispatched)?;
        self.dispatched = true;
        Ok(())
    }
    fn bind(&mut self, binding: &TransferTaskBinding) -> Result<(), ClientError> {
        if let Some(checkpoint) = &self.checkpoint {
            let owner = &checkpoint.facts().preparation.as_ref().ok_or("transfer.effect_uncertain")?.owner;
            if binding.context.source_id != owner.source_id || binding.context.actor != owner.actor {
                return Err("remote.request_context_changed".into());
            }
        }
        if let Some(original) = &self.descriptor {
            if original != &binding.descriptor { return Err("remote.response_binding_invalid".into()); }
        } else {
            self.append(UploadEvent::Bound { descriptor: binding.descriptor.clone(), actor: binding.context.actor.clone() })?;
            self.descriptor = Some(binding.descriptor.clone());
        }
        Ok(())
    }
    fn observe_task(&mut self, task: &TransferTaskStatus) -> Result<(), ClientError> {
        let Some(checkpoint) = &self.checkpoint else { return Ok(()); };
        let descriptor = self.descriptor.as_ref().ok_or("transfer.effect_uncertain")?;
        if task.identity != descriptor.identity || task.direction != TransferDirection::Upload
            || task.total_bytes != descriptor.total_bytes || task.accepted_sequence == 0 {
            return Err("remote.response_binding_invalid".into());
        }
        if let Some(sequence) = checkpoint.facts().accepted_sequence {
            if sequence != task.accepted_sequence { return Err("remote.response_binding_invalid".into()); }
        } else { self.append(UploadEvent::Accepted { sequence: task.accepted_sequence })?; }
        Ok(())
    }
    fn record_range(&mut self, chunk: VerifiedTransferChunk) -> Result<(), ClientError> {
        if let Some(checkpoint) = &self.checkpoint
            && let Some(original) = checkpoint.facts().verified.get(&chunk.offset) {
            return if original == &chunk { Ok(()) } else { Err("transfer.integrity".into()) };
        }
        self.append(UploadEvent::Verified { chunk })
    }
    pub(super) fn is_recovery(&self) -> bool { self.checkpoint.is_some() && self.dispatched }
    pub(super) fn check_checkpoint_owner(&self, owner: &super::workspace_port::source_checkpoint::UploadOwner)
        -> Result<(), ClientError> {
        if self.checkpoint.as_ref().and_then(|checkpoint| checkpoint.facts().preparation.as_ref())
            .is_none_or(|prepared| &prepared.owner != owner) { return Err("remote.request_context_changed".into()); }
        Ok(())
    }
    pub(super) fn checkpoint_facts(&self) -> Option<&super::workspace_port::source_checkpoint::UploadFacts> {
        self.checkpoint.as_ref().map(NativeUploadCheckpoint::facts)
    }
    pub(super) fn begin_original_execution(&self) -> Result<UploadExecutionLease, ClientError> {
        self.checkpoint.as_ref().ok_or("transfer.effect_uncertain")?.begin_execution()
    }
    pub(crate) fn request(&self) -> &TransferEnqueueRequest { &self.request }
    pub(crate) fn originally_dispatched(&self) -> bool { self.dispatched }
    pub(crate) fn identity(&self) -> Option<&UnifiedTransferIdentity> {
        self.descriptor.as_ref().map(|descriptor| &descriptor.identity).or_else(||
            self.checkpoint.as_ref()?.facts().preparation.as_ref().map(|prepared| &prepared.identity))
    }
    pub(crate) fn completed_expectation(&self) -> Option<(&UnifiedTransferDescriptor, &str)> {
        Some((self.descriptor.as_ref()?, self.finish_sha256.as_deref()?))
    }
    fn source(&self) -> (&TransferObjectRef, u64) {
        match &self.request.resource {
            TransferResourceRequest::FileUpload { source, total_bytes, .. }
            | TransferResourceRequest::ComponentAssetUpload { source, total_bytes, .. }
            | TransferResourceRequest::ComponentUserDataAtomicReplaceUpload { source, total_bytes, .. } => (source, *total_bytes),
            _ => unreachable!("validated finite native upload purpose"),
        }
    }
    fn sink_domain(&self) -> &'static str {
        match self.purpose {
            UploadPurpose::WorkspaceFile => "system.local_file_manager",
            UploadPurpose::ComponentAsset => "component.file_asset",
            UploadPurpose::UserDataAtomicReplace => COMPONENT_USER_DATA_TRANSFER_DOMAIN,
        }
    }

    fn declared_sha256(&self) -> Option<&str> {
        match &self.request.resource {
            TransferResourceRequest::ComponentUserDataAtomicReplaceUpload { sha256, .. } => Some(sha256),
            _ => None,
        }
    }

    fn preparation_response(&self, response: TransferManagementResponse)
        -> Result<(TransferManagementResponse, Option<String>), ClientError> {
        if matches!(self.purpose, UploadPurpose::UserDataAtomicReplace) && self.descriptor.is_none() {
            let TransferManagementResponse::ComponentUserDataPrepared { preparation } = response
                else { return Err("remote.response_binding_invalid".into()); };
            preparation.validate_for(&self.request).map_err(|_| "remote.response_binding_invalid")?;
            let ComponentUserDataPreparation::Ready { binding, ticket, prepared_fingerprint, .. } = preparation
                else { return Err("remote.response_binding_invalid".into()); };
            if self.userdata_prepared_fingerprint.as_ref().is_some_and(|original| original != &prepared_fingerprint) {
                return Err("transfer.effect_uncertain".into());
            }
            Ok((TransferManagementResponse::Ticket { binding, ticket }, Some(prepared_fingerprint)))
        } else {
            if matches!(response, TransferManagementResponse::ComponentUserDataPrepared { .. })
                || matches!(self.purpose, UploadPurpose::UserDataAtomicReplace) && self.userdata_prepared_fingerprint.is_none() {
                return Err("remote.response_binding_invalid".into());
            }
            Ok((response, self.userdata_prepared_fingerprint.clone()))
        }
    }
}

pub(crate) trait NativeUploadFence: Send + Sync {
    fn check_captured_source(&self) -> Result<(), ClientError>;
    fn check_before_enqueue(&self) -> Result<(), ClientError>;
}

pub(crate) struct NativeUploadCompletion {
    pub descriptor: UnifiedTransferDescriptor,
    pub receipt: TransferCommitReceipt,
    pub userdata_prepared_fingerprint: Option<String>,
}

#[must_use]
pub(crate) struct NativeUploadResult<T> {
    pub outcome: Result<T, ClientError>,
    pub resources_draining: bool,
}

pub(crate) struct NativeUploadDriver {
    client: RemoteClient,
    scope: Scope,
    session: RemoteAuthenticatedSession,
    work: Option<NativeWork>,
    bulk: Option<BulkPermit>,
    channel: Option<ByteChannel>,
    peer: Option<SocketAddr>,
    pinned: Option<PinnedServerCertificate>,
    fence: Option<Arc<dyn NativeUploadFence>>,
    original_dispatched: bool,
    original_execution: Option<UploadExecutionLease>,
}

enum UploadSource<'a> {
    Captured(&'a mut dyn TransferSource),
    Original { held: &'a mut Option<HeldSource>, native: &'a NativeFiles },
}
impl UploadSource<'_> {
    fn source(&mut self, intent: &NativeUploadIntent) -> Result<&mut dyn TransferSource, ClientError> {
        match self {
            Self::Captured(source) => Ok(&mut **source),
            Self::Original { held, native } => {
                if held.is_none() {
                    let proof = &intent.checkpoint_facts().and_then(|facts| facts.preparation.as_ref())
                        .ok_or("transfer.effect_uncertain")?.source;
                    **held = Some(HeldSource::reopen_original(native, proof).map_err(|error| ClientError::from(match error {
                        NativeError::Conflict | NativeError::VersionConflict => "transfer.conflict",
                        NativeError::LimitExceeded => "transfer.limited",
                        _ => "transfer.source_unavailable",
                    }))?);
                }
                Ok(held.as_mut().ok_or("transfer.source_unavailable")?)
            }
        }
    }
}

impl NativeUploadDriver {
    pub(crate) fn new(client: RemoteClient, scope: Scope, session: RemoteAuthenticatedSession,
        work: NativeWork, bulk: BulkPermit) -> Self {
        let mut driver = Self::new_control(client, scope, session, work);
        driver.bulk = Some(bulk);
        driver
    }
    pub(super) fn new_control(client: RemoteClient, scope: Scope, session: RemoteAuthenticatedSession,
        work: NativeWork) -> Self {
        Self { client, scope, session, work: Some(work), bulk: None, channel: None, peer: None,
            pinned: None, fence: None, original_dispatched: false, original_execution: None }
    }
    pub(crate) fn with_origin_fence(mut self, fence: Arc<dyn NativeUploadFence>) -> Self {
        self.fence = Some(fence); self
    }
    pub(super) fn with_original_execution(mut self, execution: UploadExecutionLease) -> Self {
        self.original_execution = Some(execution); self
    }
    pub(crate) fn run<T>(self, intent: &mut NativeUploadIntent, source: &mut dyn TransferSource,
        explicit_resume: bool, finalize: impl FnOnce(&NativeUploadCompletion) -> Result<T, ClientError>)
        -> NativeUploadResult<T> {
        self.run_source(intent, UploadSource::Captured(source), explicit_resume, finalize)
    }
    pub(super) fn run_original<T>(self, intent: &mut NativeUploadIntent, held: &mut Option<HeldSource>, native: &NativeFiles,
        explicit_resume: bool, finalize: impl FnOnce(&NativeUploadCompletion) -> Result<T, ClientError>) -> NativeUploadResult<T> {
        self.run_source(intent, UploadSource::Original { held, native }, explicit_resume, finalize)
    }
    fn run_source<T>(mut self, intent: &mut NativeUploadIntent, source: UploadSource<'_>,
        explicit_resume: bool, finalize: impl FnOnce(&NativeUploadCompletion) -> Result<T, ClientError>) -> NativeUploadResult<T> {
        self.original_dispatched = intent.dispatched;
        if intent.is_recovery() || intent.finish_sha256.is_some() { self.bulk.take(); }
        let outcome = self.execute(intent, source, explicit_resume).map_err(|error| {
            #[cfg(feature = "owned-consumer-fixture")]
            crate::transfers::consumer_diagnostics::upload_failure("upload_execute", error.code());
            error
        }).and_then(|completion| {
            self.current().map_err(|error| {
                #[cfg(feature = "owned-consumer-fixture")]
                crate::transfers::consumer_diagnostics::upload_failure("upload_post_fence", error.code());
                error
            })?;
            finalize(&completion).map_err(|error| {
                #[cfg(feature = "owned-consumer-fixture")]
                crate::transfers::consumer_diagnostics::upload_failure("userdata_finalize", error.code());
                error
            })
        });
        let resources_draining = self.channel.as_mut().is_some_and(|channel|
            !channel.close_until(Instant::now() + Duration::from_secs(5)));
        if resources_draining { self.retain_tail(); } else { self.channel.take(); }
        NativeUploadResult { outcome, resources_draining }
    }
    fn current(&self) -> Result<(), ClientError> {
        if let Some(fence) = &self.fence {
            if !self.original_dispatched { fence.check_before_enqueue()?; }
            fence.check_captured_source()?;
        }
        self.client.check_transfer_session(&self.scope, &self.session).map_err(Into::into)
    }
    fn action(&mut self, action: &TransferManagementRequest) -> Result<TransferManagementResponse, ClientError> {
        self.current()?;
        let VerifiedTransferResponse { response, control_peer, pinned } = self.client.send_transfer_until(
            &self.scope, &self.session, action, Instant::now() + Duration::from_secs(15))?;
        #[cfg(feature = "owned-consumer-fixture")]
        crate::transfers::consumer_diagnostics::upload_action(action, &response);
        self.peer = Some(control_peer); self.pinned = Some(pinned);
        self.current()?;
        Ok(response)
    }
    fn execute(&mut self, intent: &mut NativeUploadIntent, mut source: UploadSource<'_>,
        explicit_resume: bool) -> Result<NativeUploadCompletion, ClientError> {
        self.current()?;
        let expected = if intent.finish_sha256.is_none() && !intent.is_recovery() {
            let expected = source.source(intent)?.describe().map_err(core_error)?;
            let (original_source, original_size) = intent.source();
            if &expected.object != original_source || expected.total_bytes != original_size {
                return Err("transfer.conflict".into());
            }
            Some(expected)
        } else { None };
        let response = if let Some(descriptor) = &intent.descriptor {
            self.action(&TransferManagementRequest::Query { identity: descriptor.identity.clone() })?
        } else if intent.is_recovery() {
            // The existing protocol identity was durably captured before the
            // first send. Unknown never replays Enqueue or invents another ID.
            let action = intent.checkpoint.as_ref().ok_or("transfer.effect_uncertain")?.facts().original_action()?;
            self.action(&action)
                .map_err(|_| ClientError::from("transfer.effect_uncertain"))?
        } else {
            self.current()?;
            intent.dispatch()?;
            self.original_dispatched = true;
            self.action(&TransferManagementRequest::Enqueue { request: intent.request.clone() })?
        };
        let (mut response, userdata_prepared_fingerprint) = intent.preparation_response(response)?;
        if intent.is_recovery() && let TransferManagementResponse::Task { task, .. } = &response {
            if intent.identity() != Some(&task.identity) || task.direction != TransferDirection::Upload
                || task.total_bytes != intent.source().1 { return Err("remote.response_binding_invalid".into()); }
            if intent.descriptor.is_some() { intent.observe_task(task)?; }
        }
        if intent.finish_sha256.is_some() {
            let unknown_finish = intent.checkpoint_facts().is_some_and(|facts| facts.finish_dispatched);
            if let TransferManagementResponse::Task { task, receipt: None, acceptance: None } = &response
                && original_resume_allowed(task.state, explicit_resume, unknown_finish) {
                let descriptor = intent.descriptor.as_ref().ok_or("transfer.effect_uncertain")?;
                if task.identity != descriptor.identity { return Err("remote.response_binding_invalid".into()); }
                let renewed = self.action(&TransferManagementRequest::Resume { identity: task.identity.clone(), expected_revision: task.revision })?;
                let TransferManagementResponse::Ticket { binding, .. } = renewed else { return Err("remote.response_binding_invalid".into()); };
                if binding.descriptor != *descriptor { return Err("remote.response_binding_invalid".into()); }
                response = self.action(&TransferManagementRequest::Query { identity: descriptor.identity.clone() })?;
            }
            return self.finish_original(intent, response);
        }
        if let TransferManagementResponse::Task { task, .. } = &response {
            match task.state {
                UnifiedTransferState::Paused if !explicit_resume => return Err("transfer.paused".into()),
                UnifiedTransferState::EffectUncertain => return Err("transfer.effect_uncertain".into()),
                UnifiedTransferState::Cancelled | UnifiedTransferState::Failed => return Err("transfer.invalid_state".into()),
                UnifiedTransferState::Revoked => return Err("transfer.revoked".into()),
                _ => {},
            }
        }
        // Cold recovery confirms the original Host task before reopening a
        // native locator. Native entity proof still precedes Resume/body IO.
        let expected = match expected {
            Some(expected) => expected,
            None => source.source(intent)?.describe().map_err(core_error)?,
        };
        let (original_source, original_size) = intent.source();
        if &expected.object != original_source || expected.total_bytes != original_size { return Err("transfer.conflict".into()); }
        let (mut binding, mut ticket) = self.ticket(response, explicit_resume)?;
        let descriptor = binding.descriptor.clone();
        if descriptor.direction != TransferDirection::Upload || descriptor.source != expected.object
            || descriptor.total_bytes != expected.total_bytes || descriptor.identity.idempotency_key != intent.request.operation_id
            || binding.context.source_id != self.scope.workspace_id || descriptor.sink.domain != intent.sink_domain()
            || intent.declared_sha256().is_some_and(|sha| descriptor.expected_sha256.as_deref() != Some(sha))
            || intent.descriptor.as_ref().is_some_and(|original| original != &descriptor) {
            return Err("remote.response_binding_invalid".into());
        }
        intent.bind(&binding)?;
        intent.userdata_prepared_fingerprint = userdata_prepared_fingerprint;
        let TransferManagementResponse::Task { task, acceptance: None, .. } = self.action(&TransferManagementRequest::Query {
            identity: descriptor.identity.clone() })? else { return Err("remote.response_binding_invalid".into()); };
        intent.observe_task(&task)?;
        let mut cursor_error = None;
        let mut cursor = UploadCursor::from_verified_pages(&descriptor, task.revision, Default::default(), |after_offset| {
            match self.action(&TransferManagementRequest::VerifiedRanges { identity: descriptor.identity.clone(),
                expected_revision: task.revision, after_offset, limit: 256 }) {
                Ok(TransferManagementResponse::VerifiedRanges { page }) => {
                    for chunk in &page.chunks {
                        if let Err(error) = intent.record_range(chunk.clone()) {
                            cursor_error = Some(error); return Err(CoreError::StorageUnavailable);
                        }
                    }
                    Ok(page)
                }
                Ok(_) => Err(CoreError::ReceiptMismatch),
                Err(error) => { cursor_error = Some(error); Err(CoreError::SourceUnavailable) },
            }
        }).map_err(|error| cursor_error.unwrap_or_else(|| core_error(error)))?;
        let scheduler = self.client.core.native_file_owner.scheduler().map_err(core_error)?;
        let TransferActor::ServerMember { member_id, .. } = &binding.context.actor else { return Err("transfer.denied".into()); };
        use sha2::Digest;
        let encoded = serde_json::to_vec(&descriptor.identity).map_err(|_| "transfer.invalid_request")?;
        let scheduled = ScheduledTransfer { transfer_id: format!("{:x}", sha2::Sha256::digest(encoded)),
            source_id: binding.context.source_id.clone(), principal_id: member_id.clone(), class: TrafficClass::Bulk,
            quantum_bytes: descriptor.chunk_bytes };
        let cancelled = AtomicBool::new(false);
        if self.bulk.is_none() { self.bulk = Some(self.client.core.native_file_owner.begin_bulk()?); }
        self.channel = Some(ByteChannel::connect(self.peer.ok_or("remote.response_binding_invalid")?,
            self.pinned.as_ref().ok_or("remote.response_binding_invalid")?, Instant::now() + Duration::from_secs(5))
            .map_err(binary_error)?);
        loop {
            self.current()?;
            let deadline = Instant::now() + Duration::from_secs(15);
            let _quantum = scheduler.acquire(scheduled.clone(), deadline, &cancelled).map_err(core_error)?;
            let Some(chunk) = cursor.read_next(source.source(intent)?).map_err(core_error)? else { break; };
            self.current()?;
            if chunk.already_verified { continue; }
            if ticket.expires_at_unix_ms.saturating_sub(unix_time_ms()?) <= 15_000 {
                let renewed = self.action(&TransferManagementRequest::RenewTicket { identity: descriptor.identity.clone() })?;
                let (current, next) = self.ticket(renewed, false)?;
                if current.descriptor != descriptor || current.context != binding.context {
                    return Err("remote.request_context_changed".into());
                }
                binding = current; ticket = next;
            }
            let range = BinaryRangeRequest { transfer_id: descriptor.identity.transfer_id.clone(), object: descriptor.sink.clone(),
                direction: TransferDirection::Upload, offset: chunk.offset,
                length: u32::try_from(chunk.bytes.len()).map_err(|_| "transfer.invalid_request")? };
            let actual = self.channel.as_ref().ok_or("transfer.invalid_state")?.upload(ticket.bearer.expose(), &range,
                &chunk.bytes, &chunk.sha256, deadline).map_err(binary_error)?;
            if actual != chunk.sha256 { return Err("transfer.integrity".into()); }
            intent.record_range(VerifiedTransferChunk { offset: chunk.offset, length: range.length, sha256: chunk.sha256 })?;
            #[cfg(feature = "owned-consumer-fixture")]
            if let Some(checkpoint) = &intent.checkpoint {
                self.client.core.native_file_picker.workspace_uploads.after_verified(&intent.request.operation_id,
                    checkpoint.facts().verified.len())?;
            }
        }
        let digest = cursor.completed_sha256().map_err(core_error)?;
        if intent.declared_sha256().is_some_and(|sha| sha != digest) { return Err("transfer.integrity".into()); }
        intent.append(UploadEvent::ContentDigest { sha256: digest.clone() })?;
        intent.finish_sha256 = Some(digest);
        let response = self.action(&TransferManagementRequest::Query { identity: descriptor.identity.clone() })?;
        self.finish_original(intent, response)
    }
    fn ticket(&mut self, response: TransferManagementResponse, explicit_resume: bool)
        -> Result<(TransferTaskBinding, TransferTaskTicket), ClientError> {
        match response {
            TransferManagementResponse::Enqueued { binding, ticket, .. } | TransferManagementResponse::Ticket { binding, ticket } => Ok((binding, ticket)),
            TransferManagementResponse::Task { task, acceptance: None, receipt: None } => {
                let action = match task.state {
                    state if original_resume_allowed(state, explicit_resume, false) =>
                        TransferManagementRequest::Resume { identity: task.identity, expected_revision: task.revision },
                    UnifiedTransferState::Admitted | UnifiedTransferState::Transferring => TransferManagementRequest::RenewTicket { identity: task.identity },
                    UnifiedTransferState::Paused => return Err("transfer.paused".into()),
                    UnifiedTransferState::Revoked => return Err("transfer.revoked".into()),
                    _ => return Err("transfer.invalid_state".into()),
                };
                match self.action(&action)? {
                    TransferManagementResponse::Ticket { binding, ticket } => Ok((binding, ticket)),
                    _ => Err("remote.response_binding_invalid".into()),
                }
            }
            _ => Err("remote.response_binding_invalid".into()),
        }
    }
    fn finish_original(&mut self, intent: &mut NativeUploadIntent, mut response: TransferManagementResponse)
        -> Result<NativeUploadCompletion, ClientError> {
        let descriptor = intent.descriptor.clone().ok_or("transfer.effect_uncertain")?;
        let digest = intent.finish_sha256.clone().ok_or("transfer.effect_uncertain")?;
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut finish_sent = intent.checkpoint.as_ref().is_some_and(|checkpoint| checkpoint.facts().finish_dispatched);
        let mut wait = Duration::from_millis(250);
        loop {
            let TransferManagementResponse::Task { task, receipt, acceptance: None } = response
                else { return Err("remote.response_binding_invalid".into()); };
            intent.observe_task(&task)?;
            if task.identity != descriptor.identity || task.direction != TransferDirection::Upload || task.total_bytes != descriptor.total_bytes {
                return Err("remote.response_binding_invalid".into());
            }
            if task.state == UnifiedTransferState::Completed {
                let receipt = receipt.ok_or("transfer.effect_uncertain")?;
                receipt.validate().map_err(|_| "transfer.integrity")?;
                let actor = TransferActor::ServerMember { member_id: self.session.member_id.clone().ok_or("transfer.denied")?,
                    device_id: self.session.device_id.clone() };
                if receipt.identity != descriptor.identity || receipt.actor != actor || receipt.object != descriptor.sink
                    || receipt.sha256 != digest || receipt.size_bytes != descriptor.total_bytes {
                    return Err("transfer.integrity".into());
                }
                if let Some(checkpoint) = &intent.checkpoint && let Some(original) = &checkpoint.facts().receipt {
                    if original != &receipt { return Err("transfer.integrity".into()); }
                } else { intent.append(UploadEvent::Receipt { receipt: receipt.clone() })?; }
                return Ok(NativeUploadCompletion { descriptor: descriptor.clone(), receipt,
                    userdata_prepared_fingerprint: intent.userdata_prepared_fingerprint.clone() });
            }
            match task.state {
                UnifiedTransferState::Failed | UnifiedTransferState::Cancelled => return Err("transfer.invalid_state".into()),
                UnifiedTransferState::Revoked => return Err("transfer.revoked".into()),
                UnifiedTransferState::Paused => return Err("transfer.paused".into()),
                UnifiedTransferState::Admitted | UnifiedTransferState::Transferring | UnifiedTransferState::Verifying if !finish_sent => {
                    if task.verified_bytes != descriptor.total_bytes { return Err("transfer.conflict".into()); }
                    intent.append(UploadEvent::FinishDispatched)?;
                    finish_sent = true;
                    let _ = self.action(&TransferManagementRequest::FinishUpload { identity: descriptor.identity.clone(), expected_revision: task.revision })?;
                }
                UnifiedTransferState::Disconnected => return Err("remote.transport_interrupted".into()),
                UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain | UnifiedTransferState::Verifying
                    | UnifiedTransferState::Admitted | UnifiedTransferState::Transferring => {},
                _ => return Err("transfer.invalid_state".into()),
            }
            if Instant::now() >= deadline { return Err("transfer.effect_uncertain".into()); }
            self.current()?;
            std::thread::sleep(wait);
            wait = (wait * 2).min(Duration::from_secs(2));
            response = self.action(&TransferManagementRequest::Query { identity: descriptor.identity.clone() })?;
        }
    }
    fn retain_tail(&mut self) {
        if let Some(channel) = self.channel.take() {
            self.client.core.native_file_owner.retain_upload_binary_tail(channel,
                self.work.take().expect("live channel owns admitted work"), self.bulk.take().expect("live channel owns bulk permit"),
                self.original_execution.take());
        }
    }
}
impl Drop for NativeUploadDriver { fn drop(&mut self) { self.retain_tail(); } }

fn original_resume_allowed(state: UnifiedTransferState, explicit_resume: bool, finish_dispatched: bool) -> bool {
    !finish_dispatched && (state == UnifiedTransferState::Disconnected || explicit_resume && state == UnifiedTransferState::Paused)
}

fn core_error(error: CoreError) -> ClientError {
    match error {
        CoreError::Integrity | CoreError::ReceiptMismatch => "transfer.integrity",
        CoreError::Conflict => "transfer.conflict", CoreError::Revoked | CoreError::AuthorizationDenied => "transfer.revoked",
        CoreError::EffectUncertain => "transfer.effect_uncertain", CoreError::LimitExceeded => "transfer.limited",
        CoreError::InvalidContract | CoreError::UnsupportedVersion => "transfer.invalid_request",
        CoreError::InvalidState => "transfer.invalid_state", CoreError::Expired => "transfer.expired",
        CoreError::SourceUnavailable => "transfer.source_unavailable", CoreError::StorageUnavailable => "transfer.storage_unavailable",
    }.into()
}
fn binary_error(error: BinaryDataError) -> ClientError {
    match error {
        BinaryDataError::Integrity => "transfer.integrity", BinaryDataError::Conflict => "transfer.conflict",
        BinaryDataError::Revoked | BinaryDataError::Unauthorized => "transfer.revoked",
        BinaryDataError::Timeout => "remote.timeout", BinaryDataError::TransportInterrupted => "remote.transport_interrupted",
        BinaryDataError::Limited => "transfer.limited", BinaryDataError::InvalidRequest | BinaryDataError::Protocol => "transfer.invalid_request",
        BinaryDataError::Tls | BinaryDataError::Unavailable => "transfer.source_unavailable",
    }.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn automatic_original_upload_never_resumes_manual_pause_or_unknown_finish() {
        assert!(!original_resume_allowed(UnifiedTransferState::Paused, false, false));
        assert!(original_resume_allowed(UnifiedTransferState::Paused, true, false));
        assert!(original_resume_allowed(UnifiedTransferState::Disconnected, false, false));
        for explicit in [false, true] {
            assert!(!original_resume_allowed(UnifiedTransferState::Paused, explicit, true));
            assert!(!original_resume_allowed(UnifiedTransferState::Disconnected, explicit, true));
        }
    }
    #[test]
    fn native_intent_is_closed_and_keeps_the_original_resource_and_operation() {
        let source = TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "a".repeat(64),
            version: "b".repeat(64), binding_generation: 1 };
        let request = TransferEnqueueRequest { operation_id: "original-op".into(), chunk_bytes: 65_536,
            resource: TransferResourceRequest::FileUpload { parent_ref: "c".repeat(64), name: "file.bin".into(),
                overwrite: None, source: source.clone(), total_bytes: 4 } };
        let intent = NativeUploadIntent::new(request.clone()).unwrap();
        assert_eq!(intent.request(), &request);
        assert!(!intent.originally_dispatched());
        assert_eq!(intent.source(), (&source, 4));
        assert_eq!(intent.sink_domain(), "system.local_file_manager");
        let mut changed = request;
        let TransferResourceRequest::FileUpload { overwrite, .. } = &mut changed.resource else { unreachable!() };
        *overwrite = Some(TransferFileOverwrite { entry_ref: "d".repeat(64), expected_revision: "revision".into() });
        assert!(NativeUploadIntent::new(changed).is_err(), "this consumer never silently authorizes overwriting");
    }

    fn userdata_request() -> TransferEnqueueRequest {
        let sha256 = yichen_transfer::integrity::sha256(&[]);
        TransferEnqueueRequest { operation_id: "original-op".into(), chunk_bytes: 32_768,
            resource: TransferResourceRequest::ComponentUserDataAtomicReplaceUpload {
                component_id: "author.component".into(), instance_id: "instance".into(), client_session_id: "client-session".into(),
                relative_path: "empty.bin".into(), source: TransferObjectRef { domain: COMPONENT_USER_DATA_TRANSFER_DOMAIN.into(),
                    object_id: "owned-source".into(), version: sha256.clone(), binding_generation: 8 }, total_bytes: 0, sha256 } }
    }

    fn userdata_ready(request: &TransferEnqueueRequest) -> TransferManagementResponse {
        let TransferResourceRequest::ComponentUserDataAtomicReplaceUpload { source, total_bytes, sha256, .. } = &request.resource
            else { unreachable!() };
        let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1, source_id: "workspace".into(),
            transfer_id: "original-task".into(), idempotency_key: request.operation_id.clone() }, direction: TransferDirection::Upload,
            source: source.clone(), sink: TransferObjectRef { domain: COMPONENT_USER_DATA_TRANSFER_DOMAIN.into(), object_id: "native-stage".into(),
                version: "held-entity".into(), binding_generation: 9 }, total_bytes: *total_bytes, chunk_bytes: request.chunk_bytes,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: Some(sha256.clone()) };
        let task = TransferTaskStatus { identity: descriptor.identity.clone(), category: TransferTaskCategory::File,
            direction: descriptor.direction, state: UnifiedTransferState::Queued, total_bytes: *total_bytes,
            verified_bytes: 0, sent_bytes: 0, accepted_sequence: 1, revision: 1, display_name: None, owner: None, can_cancel: false, error: None };
        TransferManagementResponse::ComponentUserDataPrepared { preparation: ComponentUserDataPreparation::Ready {
            binding: TransferTaskBinding { descriptor, context: AuthenticatedTransferContext { source_id: "workspace".into(),
                actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() },
                session_binding: "authenticated-session".into(), connection_epoch: 2 }, expires_at_unix_ms: 100 },
            ticket: TransferTaskTicket { ticket_id: "ticket".into(), bearer: RemoteRegistrationSecret::new("b".repeat(64)).unwrap(),
                expires_at_unix_ms: 100 }, task, request_fingerprint: request.fingerprint().unwrap(), prepared_fingerprint: "c".repeat(64) } }
    }

    #[test]
    fn userdata_upload_requires_the_authenticated_ready_and_retains_its_original_host_fingerprint() {
        let request = userdata_request();
        let mut intent = NativeUploadIntent::new(request.clone()).unwrap();
        assert_eq!(intent.sink_domain(), COMPONENT_USER_DATA_TRANSFER_DOMAIN);
        assert_eq!(intent.source().1, 0, "empty native bodies remain real uploads");
        assert!(intent.userdata_prepared_fingerprint.is_none());
        let ready = userdata_ready(&request);
        let (ticket_reply, fingerprint) = intent.preparation_response(ready.clone()).unwrap();
        assert_eq!(fingerprint.as_deref(), Some("c".repeat(64).as_str()));
        assert!(intent.userdata_prepared_fingerprint.is_none(), "observation alone does not bind an unqualified descriptor");
        assert!(intent.preparation_response(ticket_reply.clone()).is_err(), "ordinary tickets cannot first-bind userdata");
        for change in 0..3 {
            let mut wrong = ready.clone();
            let TransferManagementResponse::ComponentUserDataPrepared { preparation: ComponentUserDataPreparation::Ready {
                request_fingerprint, prepared_fingerprint, binding, .. } } = &mut wrong else { unreachable!() };
            match change { 0 => *request_fingerprint = "e".repeat(64), 1 => *prepared_fingerprint = "invalid".into(),
                _ => binding.descriptor.expected_sha256 = Some("f".repeat(64)) }
            assert!(intent.preparation_response(wrong).is_err());
        }
        let missing = TransferManagementResponse::ComponentUserDataPrepared { preparation: ComponentUserDataPreparation::Missing {
            operation_id: request.operation_id.clone(), request_fingerprint: request.fingerprint().unwrap() } };
        assert!(intent.preparation_response(missing).is_err());
        let TransferManagementResponse::Ticket { binding, .. } = ticket_reply else { unreachable!() };
        intent.descriptor = Some(binding.descriptor.clone()); intent.userdata_prepared_fingerprint = fingerprint;
        let query = TransferManagementResponse::Task { task: TransferTaskStatus { identity: binding.descriptor.identity,
            category: TransferTaskCategory::File, direction: TransferDirection::Upload, state: UnifiedTransferState::Transferring,
            total_bytes: 0, verified_bytes: 0, sent_bytes: 0, accepted_sequence: 1, revision: 2, display_name: None, owner: None,
            can_cancel: false, error: None }, receipt: None, acceptance: None };
        let (_, retained) = intent.preparation_response(query).unwrap();
        assert_eq!(retained, intent.userdata_prepared_fingerprint);
        assert!(intent.preparation_response(ready).is_err(), "a later wrapper cannot replace the original preparation facts");
        assert_eq!(intent.request(), &request);
    }
}
