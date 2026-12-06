//! Original-record recovery handed to the existing native maintenance owner.
//! This is a bounded locator, not a runnable ledger, queue or new authority.
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use yichen_contracts::{TransferActor, UnifiedTransferDescriptor, UnifiedTransferIdentity, canonical_transfer_identity};
use yichen_interconnect::client::ClientError;
use yichen_transfer::core::CoreError;

use crate::{FeedbackStage, RemoteClient, state::{ConnectionStatus, NativeWork}};
use super::{client_picker::choice_scope, download_driver::{DownloadDriver, core_error},
    maintenance::State, platform::{BulkPermit, NativeFiles}, preparation::{ReceiverRequest, resume_original},
    recovery::{Preparation, Recovery}, receiver_expectation::PublishedSourceExpectation};

#[derive(Clone, Debug)]
pub(crate) struct OriginalReceiverResume {
    prepared: Preparation,
    descriptor: Option<UnifiedTransferDescriptor>,
    identity: UnifiedTransferIdentity,
    query_only: bool,
}

impl OriginalReceiverResume {
    #[cfg(any(test, feature = "owned-consumer-fixture"))]
    pub(super) fn operation_id(&self) -> &str { &self.prepared.operation_id }

    /// A missing descriptor after EnqueueIntent is ACK loss, never permission
    /// to send a new Enqueue. The existing canonical identity helper is shared
    /// with the Host; the later real ticket must still supply the descriptor.
    pub(super) fn from_original(facts: &Recovery, state: &State) -> Result<Option<Self>, CoreError> {
        if state.paused || facts.retired || facts.retirement_dispatched || facts.confirmed
            || facts.userdata_missing.is_some() || facts.enqueue_request.is_none() { return Ok(None); }
        let prepared = facts.preparation.as_ref().ok_or(CoreError::InvalidState)?;
        if state.record_id != prepared.record_id { return Err(CoreError::Conflict); }
        let identity = match &facts.descriptor {
            Some(descriptor) => descriptor.identity.clone(),
            None => canonical_transfer_identity(&prepared.source_id, &prepared.actor, &prepared.operation_id)
                .map_err(|_| CoreError::InvalidContract)?,
        };
        Ok(Some(Self { prepared: prepared.clone(), descriptor: facts.descriptor.clone(), identity,
            query_only: query_only(facts) }))
    }
}

fn query_only(facts: &Recovery) -> bool {
    facts.commit_sha256.is_some() || facts.acceptance.is_some() || facts.dispatched || facts.receipt.is_some()
}

fn original_request(prepared: &Preparation) -> ReceiverRequest<'_> {
    // Replay the original selector contract, not the later Bound resolution.
    // Userdata's observed byte count/digest cannot replace its original None
    // expectation; File keeps the original metadata's exact known byte count.
    let (source, total_bytes, expected_sha256) = match &prepared.published_source {
        Some(PublishedSourceExpectation::File { total_bytes, .. }) => (None, Some(*total_bytes), None),
        Some(PublishedSourceExpectation::UserData { .. }) => (None, None, None),
        None => (prepared.source.as_ref(), prepared.total_bytes, prepared.expected_sha256.as_deref()),
    };
    ReceiverRequest { source_id: &prepared.source_id, actor: &prepared.actor, storage_owner: &prepared.receiver.storage_owner,
        operation_id: &prepared.operation_id, source, published_source: prepared.published_source.as_ref(),
        total_bytes, expected_sha256 }
}

pub(super) fn session_fingerprint(session_id: &str) -> String {
    format!("{:x}", Sha256::digest(session_id.as_bytes()))
}

/// Only controls whether another body pass may start. This never changes a
/// commit/receipt/unknown-effect fact or permits dispatch of a prior effect.
pub(super) fn automatic_body_suppressed(state: &State, session_id: &str, explicit_resume: bool) -> bool {
    !explicit_resume && state.auto_resume_failed_session_sha256.as_deref() == Some(session_fingerprint(session_id).as_str())
}

#[derive(Debug)]
pub(crate) struct ReceiverResumeReport {
    pub outcome: Result<(), ClientError>,
    pub resources_draining: bool,
}

impl RemoteClient {
    /// The caller already owns the original admission/bulk permits and one
    /// joinable maintenance handle. A busy turn is skipped, not placed in a
    /// second queue. Authentication and byte work never run in the page timer.
    pub(crate) fn resume_original_receiver(&self, native: &NativeFiles, candidate: OriginalReceiverResume,
        work: NativeWork, bulk: BulkPermit) -> Result<ReceiverResumeReport, ClientError> {
        let started = Instant::now();
        let result = self.resume_original_receiver_held(native, candidate, work, bulk);
        self.core.diagnostics.record(FeedbackStage::Transfer,
            result.as_ref().and_then(|report| report.outcome.as_ref()).map(|_| ()).map_err(|error| error.code()),
            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64);
        result
    }

    fn resume_original_receiver_held(&self, native: &NativeFiles, candidate: OriginalReceiverResume,
        work: NativeWork, bulk: BulkPermit) -> Result<ReceiverResumeReport, ClientError> {
        let scope = self.scope(&candidate.prepared.source_id)?;
        {
            let inner = self.core.inner.try_lock().map_err(|_| "remote.control_busy")?;
            Self::check_locked(&inner, &scope)?;
            let source = inner.sources.get(&scope.workspace_id).ok_or("remote.request_context_changed")?;
            if source.status != ConnectionStatus::Connected { return Err("transfer.source_unavailable".into()); }
            let TransferActor::ServerMember { member_id, device_id } = &candidate.prepared.actor
                else { return Err("remote.request_context_changed".into()); };
            if source.record.member_card.as_ref().is_none_or(|card| card.claims.member_id != *member_id)
                || candidate.prepared.receiver.storage_owner != scope.material.identity.identity().person_id().as_str()
                || device_id != scope.material.device.license().device_id().as_str() {
                return Err("remote.request_context_changed".into());
            }
        }
        let session = self.authenticated_session_until(&scope, None, Some(Instant::now() + Duration::from_secs(15)))?;
        self.check_transfer_session(&scope, &session)?;
        let current = choice_scope(&scope, &session)?;
        if current.actor != candidate.prepared.actor || current.storage_owner != candidate.prepared.receiver.storage_owner {
            return Err("remote.request_context_changed".into());
        }
        let original = &candidate.prepared;
        let prepared = resume_original(native, original_request(original)).map_err(core_error)?;
        if prepared.preparation() != original || prepared.facts().descriptor != candidate.descriptor
            || prepared.requires_explicit_resume() { return Err("transfer.conflict".into()); }
        if prepared.facts().retirement_dispatched || prepared.facts().retired {
            return Err("transfer.expired".into());
        }
        // Recovered commit/dispatch/receipt facts can only narrow this turn.
        // A newer session removes body-attempt suppression, not query-only.
        let query_only = candidate.query_only || query_only(prepared.facts());
        let suppressed = prepared.automatic_body_suppressed(&session_fingerprint(&session.session_id));
        let result = DownloadDriver::new(self.clone(), scope, session, work, bulk)
            .with_original_recovery(candidate.identity, query_only || suppressed, suppressed)
            .run(prepared, None, false, native);
        Ok(ReceiverResumeReport { outcome: result.outcome.map(|_| ()), resources_draining: result.resources_draining })
    }
}

#[cfg(test)]
#[path = "receiver_resume_tests.rs"]
mod tests;
