use super::*;
use crate::native_transfer_request::NativeTransferRecord;
use crate::DownloadPreparationState;

/// Local owner proof association only. No credential, session secret, progress,
/// scheduling or task authority is stored here or exposed to the renderer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeFileTransferRequestBinding {
    pub remote_source_id: String,
    pub server_id: String,
    pub tls_certificate_sha256: String,
    pub actor: TransferActor,
    pub request: TransferEnqueueRequest,
    pub descriptor: Option<UnifiedTransferDescriptor>,
}

/// Original outbound Finish request only, not a Host acceptance or file receipt.
/// Recovery must query the current canonical task before invoking its handler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeFileUploadFinishIntent {
    pub descriptor: UnifiedTransferDescriptor,
    pub expected_revision: u64,
    pub sha256: String,
}
impl NativeFileUploadFinishIntent {
    fn validate(&self, binding: &NativeFileTransferRequestBinding) -> Result<(), FileError> {
        TransferManagementRequest::FinishUpload { identity: self.descriptor.identity.clone(),
            expected_revision: self.expected_revision }.validate().map_err(|_| FileError::InvalidRequest)?;
        if self.sha256.len() != 64 || !self.sha256.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
            return Err(FileError::InvalidRequest);
        }
        binding.check_descriptor(&self.descriptor)?;
        if self.descriptor.direction != TransferDirection::Upload || binding.descriptor.as_ref() != Some(&self.descriptor)
            || self.descriptor.expected_sha256.as_ref().is_some_and(|expected| expected != &self.sha256) {
            return Err(FileError::Conflict);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn approved_lifecycle_outbound_binding_is_exact_and_not_a_new_authority() {
        let owner = TrustedFileActor::LocalOwner { owner_id: "o".into(), personal_workspace_id: "p".into(), device_id: "1".repeat(32) };
        let source = TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "selected".into(), version: "v1".into(), binding_generation: 1 };
        let mut binding = NativeFileTransferRequestBinding { remote_source_id: "source".into(), server_id: "server".into(),
            tls_certificate_sha256: "a".repeat(64), actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "1".repeat(32) },
            request: TransferEnqueueRequest { operation_id: "op".into(), resource: TransferResourceRequest::FileUpload {
                parent_ref: "a".repeat(64), name: "upload.bin".into(), overwrite: None, source: source.clone(), total_bytes: 8 }, chunk_bytes: 4 }, descriptor: None };
        assert!(matches!(binding.validate(&owner, "op"), Ok(NativeTransferRecord::Source)));
        let digest = binding.request_sha256().unwrap();
        let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1,
            source_id: "source".into(), transfer_id: "task".into(), idempotency_key: "op".into() },
            direction: TransferDirection::Upload, source, sink: TransferObjectRef { domain: "system.local_file_manager".into(),
                object_id: "stage".into(), version: "parent".into(), binding_generation: 1 }, total_bytes: 8,
            chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
        binding.check_descriptor(&descriptor).unwrap();
        binding.descriptor = Some(descriptor.clone());
        assert_eq!(binding.request_sha256().unwrap(), digest);
        assert!(binding.immutable().descriptor.is_none());
        let mut changed = descriptor; changed.total_bytes = 9;
        assert_eq!(binding.check_descriptor(&changed), Err(FileError::Conflict));
        binding.actor = TransferActor::ServerMember { member_id: "member".into(), device_id: "2".repeat(32) };
        assert!(matches!(binding.validate(&owner, "op"), Err(FileError::Denied)));
        binding.actor = TransferActor::LocalCaller { caller_id: "o".into(), device_id: "1".repeat(32) };
        assert!(matches!(binding.validate(&owner, "op"), Err(FileError::Denied)));
    }
    #[test]
    fn native_upload_finish_intent_requires_original_descriptor_revision_and_digest() {
        let descriptor = UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1,
            source_id: "source".into(), transfer_id: "task".into(), idempotency_key: "op".into() },
            direction: TransferDirection::Upload, source: TransferObjectRef { domain: "system.local_file_manager".into(),
                object_id: "selected".into(), version: "v1".into(), binding_generation: 1 },
            sink: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "stage".into(),
                version: "parent".into(), binding_generation: 1 }, total_bytes: 8, chunk_bytes: 4,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
        let mut binding = NativeFileTransferRequestBinding { remote_source_id: "source".into(), server_id: "server".into(),
            tls_certificate_sha256: "a".repeat(64), actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "1".repeat(32) },
            request: TransferEnqueueRequest { operation_id: "op".into(), resource: TransferResourceRequest::FileUpload {
                parent_ref: "a".repeat(64), name: "upload.bin".into(), overwrite: None,
                source: descriptor.source.clone(), total_bytes: 8 }, chunk_bytes: 4 }, descriptor: Some(descriptor.clone()) };
        let mut intent = NativeFileUploadFinishIntent { descriptor, expected_revision: 1, sha256: "b".repeat(64) };
        intent.validate(&binding).unwrap();
        assert_eq!(serde_json::from_value::<NativeFileUploadFinishIntent>(serde_json::to_value(&intent).unwrap()).unwrap(), intent);
        intent.expected_revision = 0;
        assert_eq!(intent.validate(&binding), Err(FileError::InvalidRequest));
        intent.expected_revision = 1; intent.sha256 = "B".repeat(64);
        assert_eq!(intent.validate(&binding), Err(FileError::InvalidRequest));
        intent.sha256 = "b".repeat(64); intent.descriptor.sink.object_id = "different-stage".into();
        assert_eq!(intent.validate(&binding), Err(FileError::Conflict));
        intent.descriptor = binding.descriptor.clone().unwrap();
        binding.descriptor = None;
        assert_eq!(intent.validate(&binding), Err(FileError::Conflict));
        binding.descriptor = Some(intent.descriptor.clone());
        binding.descriptor.as_mut().unwrap().expected_sha256 = Some("c".repeat(64));
        intent.descriptor = binding.descriptor.clone().unwrap();
        assert_eq!(intent.validate(&binding), Err(FileError::Conflict));
    }
}
impl NativeFileTransferRequestBinding {
    pub fn request_sha256(&self) -> Result<String, FileError> {
        Ok(hex(&Sha256::digest(serde_json::to_vec(&self.request).map_err(|_| FileError::InvalidRequest)?)))
    }
    fn immutable(&self) -> Self { let mut copy = self.clone(); copy.descriptor = None; copy }
    fn validate(&self, owner: &TrustedFileActor, operation: &str) -> Result<NativeTransferRecord, FileError> {
        validate_operation(&self.remote_source_id)?; validate_operation(&self.server_id)?;
        self.actor.validate().map_err(|_| FileError::InvalidRequest)?;
        self.request.validate().map_err(|_| FileError::InvalidRequest)?;
        if self.request.operation_id != operation || self.tls_certificate_sha256.len() != 64
            || !self.tls_certificate_sha256.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) {
            return Err(FileError::InvalidRequest);
        }
        // This durable association is exclusively the outbound Server client.
        // Personal receivers use their original local preparation, not fake TLS.
        if !matches!(self.actor, TransferActor::ServerMember { .. }) { return Err(FileError::Denied); }
        DownloadReceiverBinding { source_id: self.remote_source_id.clone(), actor: self.actor.clone() }.check_device(owner)?;
        match self.request.resource {
            TransferResourceRequest::FileUpload { .. } => Ok(NativeTransferRecord::Source),
            TransferResourceRequest::FileDownload { .. } => Ok(NativeTransferRecord::Receiver),
            _ => Err(FileError::Denied),
        }
    }
    fn check_descriptor(&self, descriptor: &UnifiedTransferDescriptor) -> Result<(), FileError> {
        descriptor.validate().map_err(|_| FileError::InvalidRequest)?;
        if descriptor.identity.source_id != self.remote_source_id || descriptor.identity.idempotency_key != self.request.operation_id
            || descriptor.chunk_bytes != self.request.chunk_bytes { return Err(FileError::Conflict); }
        match &self.request.resource {
            TransferResourceRequest::FileUpload { source, total_bytes, .. } if descriptor.direction == TransferDirection::Upload
                && descriptor.source == *source && descriptor.total_bytes == *total_bytes => Ok(()),
            TransferResourceRequest::FileDownload { entry_ref, expected_revision, receiver } if descriptor.direction == TransferDirection::Download
                && descriptor.source.object_id == *entry_ref && descriptor.source.version == *expected_revision
                && descriptor.source.domain == "system.local_file_manager" && descriptor.sink == receiver.destination => Ok(()),
            _ => Err(FileError::Conflict),
        }
    }
}

impl LocalFileManager {
    fn qualify_native_transfer_request(&self, owner: &TrustedFileActor, operation: &str,
        binding: &NativeFileTransferRequestBinding) -> Result<NativeTransferRecord, FileError> {
        self.check_actor(owner)?;
        if !owner.is_local_owner() { return Err(FileError::Denied); }
        let record = binding.validate(owner, operation)?;
        match &binding.request.resource {
            TransferResourceRequest::FileUpload { source, total_bytes, .. } => {
                let preparation = self.lookup_selected_file_source_preparation(owner, operation)?;
                if *source != preparation.object || *total_bytes != preparation.total_bytes { return Err(FileError::Conflict); }
            }
            TransferResourceRequest::FileDownload { entry_ref, expected_revision, receiver } => {
                let preparation = self.lookup_download_preparation(owner, operation)?;
                if preparation.source.source_id != binding.remote_source_id || preparation.source.actor != binding.actor
                    || preparation.source.entry_ref != *entry_ref || preparation.source.expected_revision != *expected_revision
                    || receiver.preparation_id != preparation.staging_id || receiver.storage_owner != self.host.owner_person_id
                    || preparation.sink_object.as_ref() != Some(&receiver.destination)
                    || !matches!(owner, TrustedFileActor::LocalOwner { device_id, .. } if *device_id == receiver.device_id) {
                    return Err(FileError::Conflict);
                }
                if let Some(descriptor) = &binding.descriptor {
                    preparation.source.check_object(descriptor)?;
                }
            }
            _ => return Err(FileError::Denied),
        }
        if let Some(descriptor) = &binding.descriptor { binding.check_descriptor(descriptor)?; }
        Ok(record)
    }
    /// Persist before the first outbound Enqueue; an absent descriptor never
    /// proves that no request was sent. Only the original request may be retried.
    pub fn bind_native_transfer_request(&self, owner: &TrustedFileActor, operation: &str,
        binding: &NativeFileTransferRequestBinding) -> Result<(), FileError> {
        if binding.descriptor.is_some() { return Err(FileError::InvalidRequest); }
        let record = self.qualify_native_transfer_request(owner, operation, binding)?;
        if matches!(record, NativeTransferRecord::Receiver) {
            let preparation = self.lookup_download_preparation(owner, operation)?;
            if !matches!(preparation.state, DownloadPreparationState::Prepared | DownloadPreparationState::Bound) {
                return Err(FileError::Conflict);
            }
        }
        self.store.bind_native_transfer_request(&owner.task_owner(), operation, record,
            &serde_json::to_value(binding).map_err(|_| FileError::InvalidRequest)?, None)
    }
    pub fn lookup_native_transfer_request(&self, owner: &TrustedFileActor, operation: &str)
        -> Result<NativeFileTransferRequestBinding, FileError> {
        self.check_actor(owner)?;
        if !owner.is_local_owner() { return Err(FileError::Denied); }
        validate_operation(operation)?;
        let mut found = None;
        for record in [NativeTransferRecord::Source, NativeTransferRecord::Receiver] {
            match self.store.native_transfer_request(&owner.task_owner(), operation, record) {
                Ok(Some((value, descriptor))) => {
                    if found.is_some() { return Err(FileError::StorageIntegrity); }
                    let mut binding: NativeFileTransferRequestBinding = serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)?;
                    if binding.descriptor.is_some() { return Err(FileError::StorageIntegrity); }
                    binding.descriptor = descriptor.map(serde_json::from_value).transpose().map_err(|_| FileError::StorageIntegrity)?;
                    self.qualify_native_transfer_request(owner, operation, &binding)?; found = Some(binding);
                }
                Err(FileError::NotFound) | Ok(None) => {}
                Err(error) => return Err(error),
            }
        }
        found.ok_or(FileError::NotFound)
    }
    /// The native adapter verifies the signed response/current remote source;
    /// this CAS also proves the original request and local preparation are fixed.
    pub fn bind_native_transfer_descriptor(&self, owner: &TrustedFileActor, operation: &str,
        descriptor: &UnifiedTransferDescriptor) -> Result<(), FileError> {
        let binding = self.lookup_native_transfer_request(owner, operation)?;
        binding.check_descriptor(descriptor)?;
        let mut qualified = binding.clone();
        qualified.descriptor = Some(descriptor.clone());
        self.qualify_native_transfer_request(owner, operation, &qualified)?;
        let record = self.qualify_native_transfer_request(owner, operation, &binding)?;
        self.store.bind_native_transfer_request(&owner.task_owner(), operation, record,
            &serde_json::to_value(binding.immutable()).map_err(|_| FileError::StorageIntegrity)?,
            Some(&serde_json::to_value(descriptor).map_err(|_| FileError::InvalidRequest)?))
    }
    /// Bounded original-operation associations, not task status or a new queue.
    pub fn native_transfer_operations(&self, owner: &TrustedFileActor, after: Option<&str>, limit: u16)
        -> Result<Vec<String>, FileError> {
        self.check_actor(owner)?;
        if !owner.is_local_owner() { return Err(FileError::Denied); }
        if limit == 0 || limit > 256 { return Err(FileError::LimitExceeded); }
        if let Some(after) = after { validate_operation(after)?; }
        self.store.native_transfer_operation_ids_for_owner(owner, after, limit)
    }
    /// Confirm this immutable request before the first Finish send. An uncertain
    /// ACK must be looked up; this record never asserts that the Host accepted it.
    pub fn reserve_native_upload_finish(&self, owner: &TrustedFileActor, operation: &str,
        intent: &NativeFileUploadFinishIntent) -> Result<(), FileError> {
        let binding = self.lookup_native_transfer_request(owner, operation)?;
        if !matches!(self.qualify_native_transfer_request(owner, operation, &binding)?, NativeTransferRecord::Source) {
            return Err(FileError::Denied);
        }
        intent.validate(&binding)?;
        self.store.reserve_native_upload_finish(&owner.task_owner(), operation,
            &serde_json::to_value(binding.immutable()).map_err(|_| FileError::StorageIntegrity)?,
            &serde_json::to_value(&intent.descriptor).map_err(|_| FileError::InvalidRequest)?,
            &serde_json::to_value(intent).map_err(|_| FileError::InvalidRequest)?)?;
        self.check_actor(owner)
    }
    pub fn lookup_native_upload_finish(&self, owner: &TrustedFileActor, operation: &str)
        -> Result<Option<NativeFileUploadFinishIntent>, FileError> {
        let binding = self.lookup_native_transfer_request(owner, operation)?;
        if !matches!(self.qualify_native_transfer_request(owner, operation, &binding)?, NativeTransferRecord::Source) {
            return Err(FileError::Denied);
        }
        let intent = self.store.native_upload_finish(&owner.task_owner(), operation)?
            .map(|value| serde_json::from_value::<NativeFileUploadFinishIntent>(value).map_err(|_| FileError::StorageIntegrity)).transpose()?;
        if let Some(intent) = &intent { intent.validate(&binding).map_err(|_| FileError::StorageIntegrity)?; }
        self.check_actor(owner)?;
        Ok(intent)
    }
}
