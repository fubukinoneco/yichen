use super::*;

/// Native-only durable intent facts. Prepared proves neither dispatch nor acceptance.
pub struct DownloadCommitReservation {
    pub state: LocalFileEffectState,
    pub sha256: String,
}

pub(crate) fn persistent_download_commit_reservation(intent: &StoredIntent,
    stage: &serde_json::Value, descriptor: &serde_json::Value, host: &LocalFileHostBinding)
    -> Result<bool, FileError> {
    let binding: StagingBinding = serde_json::from_value(stage.clone()).map_err(|_| FileError::StorageIntegrity)?;
    let Some(receiver) = &binding.download_receiver else { return Ok(false); };
    let descriptor: UnifiedTransferDescriptor = serde_json::from_value(descriptor.clone())
        .map_err(|_| FileError::StorageIntegrity)?;
    let source = binding.preparation_source.as_ref().ok_or(FileError::StorageIntegrity)?;
    source.check_object(&descriptor).map_err(|_| FileError::StorageIntegrity)?;
    let device_id = match &receiver.actor {
        TransferActor::ServerMember { device_id, .. } => device_id,
        TransferActor::LocalCaller { caller_id, device_id } if caller_id == &host.owner_person_id
            && receiver.source_id == host.personal_workspace_id => device_id,
        _ => return Err(FileError::StorageIntegrity),
    };
    let owner = TrustedFileActor::LocalOwner { owner_id: host.owner_person_id.clone(),
        personal_workspace_id: host.personal_workspace_id.clone(), device_id: device_id.clone() };
    if binding.owner_binding != owner.task_owner() || binding.sink_object != descriptor.sink
        || binding.total_bytes != descriptor.total_bytes || descriptor.identity.idempotency_key != binding.operation_id
        || receiver.source_id != source.source_id || receiver.actor != source.actor {
        return Err(FileError::StorageIntegrity);
    }
    reservation(intent, &binding, &descriptor, &host.owner_person_id, &receiver.actor)?;
    Ok(true)
}

pub(super) fn reservation(intent: &StoredIntent, binding: &StagingBinding,
    descriptor: &UnifiedTransferDescriptor, storage_owner: &str, actor: &TransferActor)
    -> Result<DownloadCommitReservation, FileError> {
    let sha256 = intent.payload.get("sha256").and_then(serde_json::Value::as_str)
        .ok_or(FileError::StorageIntegrity)?.to_owned();
    validate_transfer_sha256(&sha256).map_err(|_| FileError::StorageIntegrity)?;
    let expected = serde_json::json!({"binding":binding,"descriptor":descriptor,"sha256":sha256,
        "storage_owner":storage_owner,"transfer_actor":actor});
    if intent.operation_id != binding.operation_id || intent.actor_binding != binding.owner_binding
        || intent.payload != expected || intent.request_digest != hex(&Sha256::digest(
            serde_json::to_vec(&expected).map_err(|_| FileError::StorageIntegrity)?)) {
        return Err(FileError::Conflict);
    }
    Ok(DownloadCommitReservation { state: intent.state, sha256 })
}

impl LocalFileTransferSink {
    pub(super) fn commit_intent(&self, descriptor: &UnifiedTransferDescriptor, sha256: &str,
        context: &AuthenticatedTransferContext) -> Result<StoredIntent, FileError> {
        validate_transfer_sha256(sha256).map_err(|_| FileError::InvalidRequest)?;
        let payload = serde_json::json!({"binding":self.binding,"descriptor":descriptor,"sha256":sha256,
            "storage_owner":self.manager.host.owner_person_id,"transfer_actor":context.actor});
        Ok(StoredIntent { actor_binding: self.actor.task_owner(), operation_id: self.binding.operation_id.clone(),
            request_digest: hex(&Sha256::digest(serde_json::to_vec(&payload).map_err(|_| FileError::InvalidRequest)?)),
            payload, state: LocalFileEffectState::Prepared, receipt: None, accepted_sequence: None })
    }

    /// Reserve the original complete commit intent before asking the host to
    /// accept it. This is not host acceptance, a file effect, or a FIFO turn.
    /// The same stage transaction excludes retirement; an uncertain ACK must
    /// be queried using this same intent, never cleared because time elapsed.
    pub fn reserve_download_commit(&self, descriptor: &UnifiedTransferDescriptor, sha256: &str,
        context: &AuthenticatedTransferContext) -> Result<LocalFileEffectState, FileError> {
        if !self.receiving_download || !self.actor.is_local_owner() { return Err(FileError::Denied); }
        self.check(descriptor, &self.staging_id)?;
        self.check_context(context)?;
        self.check_source(descriptor, AuthorizationPoint::Commit)?;
        let original = self.commit_intent(descriptor, sha256, context)?;
        let stored = self.manager.store.prepare(&original)?;
        match stored.state {
            LocalFileEffectState::Prepared if stored.receipt.is_none() => Ok(stored.state),
            LocalFileEffectState::Applied => Ok(stored.state),
            LocalFileEffectState::Rejected | LocalFileEffectState::Restored => Err(FileError::Conflict),
            _ => Err(FileError::EffectUncertain),
        }
    }
}
