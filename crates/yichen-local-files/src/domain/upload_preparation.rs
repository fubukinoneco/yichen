use super::*;
use crate::DownloadPreparationState;

/// Immutable, trusted Host intake facts, before the sink object exists.
/// This is not canonical admission or a client-supplied source authorization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UploadPreparationSource {
    pub identity: UnifiedTransferIdentity,
    pub actor: TransferActor,
    pub source: TransferObjectRef,
    pub total_bytes: u64,
    pub chunk_bytes: u32,
    pub expected_sha256: Option<String>,
    pub request_sha256: String,
}
impl UploadPreparationSource {
    pub(super) fn validate(&self) -> Result<(), FileError> {
        self.identity.validate().map_err(|_| FileError::InvalidRequest)?;
        self.actor.validate().map_err(|_| FileError::InvalidRequest)?;
        self.source.validate().map_err(|_| FileError::InvalidRequest)?;
        validate_transfer_sha256(&self.request_sha256).map_err(|_| FileError::InvalidRequest)?;
        if let Some(digest) = &self.expected_sha256 {
            validate_transfer_sha256(digest).map_err(|_| FileError::InvalidRequest)?;
        }
        if self.source.domain != "system.local_file_manager"
            || self.chunk_bytes == 0 || self.chunk_bytes > TRANSFER_CHUNK_BYTES {
            return Err(FileError::InvalidRequest);
        }
        Ok(())
    }

    pub(super) fn check_actor(&self, manager: &LocalFileManager, actor: &TrustedFileActor)
        -> Result<(), FileError> {
        self.validate()?;
        manager.check_actor(actor)?;
        let matches = match (actor, &self.actor) {
            (TrustedFileActor::LocalOwner { owner_id, device_id, .. },
                TransferActor::LocalCaller { caller_id, device_id: device }) =>
                owner_id == caller_id && device_id == device
                    && self.identity.source_id == manager.host.personal_workspace_id,
            (TrustedFileActor::ServerMember { workspace_id, member_id, device_id, .. },
                TransferActor::ServerMember { member_id: member, device_id: device }) =>
                workspace_id == &self.identity.source_id && member_id == member && device_id == device,
            _ => false,
        };
        if matches { Ok(()) } else { Err(FileError::Denied) }
    }

    pub(super) fn check_descriptor(&self, descriptor: &UnifiedTransferDescriptor)
        -> Result<(), FileError> {
        self.validate()?;
        descriptor.validate().map_err(|_| FileError::InvalidRequest)?;
        if descriptor.direction != TransferDirection::Upload
            || descriptor.identity != self.identity || descriptor.source != self.source
            || descriptor.total_bytes != self.total_bytes || descriptor.chunk_bytes != self.chunk_bytes
            || descriptor.expected_sha256 != self.expected_sha256 {
            return Err(FileError::Conflict);
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PreparationPlan {
    pub kind: String,
    pub source: UploadPreparationSource,
    pub root: RootBinding,
    pub parent: BoundEntry,
    pub target: Option<BoundEntry>,
    pub expected_target_sha256: Option<String>,
    pub name: String,
    pub stage_name: String,
    pub max_chunk_bytes: u32,
}

/// Original staging metadata only; Prepared never means canonical Accepted.
/// The private target/parent proof is deliberately not part of this public shape.
pub struct UploadReceiverPreparation {
    pub operation_id: String,
    pub staging_id: String,
    pub state: DownloadPreparationState,
    pub source: UploadPreparationSource,
    pub name: String,
    pub sink_object: Option<TransferObjectRef>,
    pub descriptor: Option<UnifiedTransferDescriptor>,
    pub updated_at_unix_ms: u64,
}

pub(super) fn decode(record: &crate::receiver_preparation::StoredDownloadPreparation)
    -> Result<(PreparationPlan, Option<StagingBinding>), FileError> {
    if record.plan.get("kind").and_then(serde_json::Value::as_str) != Some("upload") {
        return Err(FileError::Conflict);
    }
    let plan: PreparationPlan = serde_json::from_value(record.plan.clone())
        .map_err(|_| FileError::StorageIntegrity)?;
    let binding: Option<StagingBinding> = record.binding.clone().map(serde_json::from_value)
        .transpose().map_err(|_| FileError::StorageIntegrity)?;
    plan.source.validate().map_err(|_| FileError::StorageIntegrity)?;
    validate_new_name(&plan.name).map_err(|_| FileError::StorageIntegrity)?;
    if plan.kind != "upload" || record.root_id.as_deref() != Some(plan.root.root_id.as_str())
        || plan.stage_name != format!("stage-{}", record.staging_id)
        || plan.max_chunk_bytes == 0 || plan.source.chunk_bytes > plan.max_chunk_bytes {
        return Err(FileError::StorageIntegrity);
    }
    if let Some(binding) = &binding {
        let bound = binding.bound().map_err(|_| FileError::StorageIntegrity)?;
        if bound.root != plan.root || bound.parent != plan.parent || bound.target != plan.target
            || bound.expected_target_sha256 != plan.expected_target_sha256
            || binding.name != plan.name || binding.stage_name != plan.stage_name
            || binding.max_chunk_bytes != plan.max_chunk_bytes
            || binding.upload_preparation.as_ref() != Some(&plan.source)
            || binding.preparation_source.is_some() || binding.download_receiver.is_some()
            || binding.total_bytes != plan.source.total_bytes
            || binding.operation_id != plan.source.identity.idempotency_key
            || binding.sink_object.object_id != record.staging_id
            || binding.stage_creation_time.is_none_or(|birth| birth <= 0) {
            return Err(FileError::StorageIntegrity);
        }
    }
    if matches!(record.state, DownloadPreparationState::Prepared | DownloadPreparationState::Bound)
        && binding.is_none() {
        return Err(FileError::StorageIntegrity);
    }
    Ok((plan, binding))
}

impl LocalFileManager {
    /// Current file-domain qualification before canonical intake claim. No
    /// private slot, staging intent, CREATE, content hash or transfer is issued.
    pub fn qualify_upload_preparation(&self, actor: &TrustedFileActor, parent_ref: &str,
        name: &str, overwrite: Option<(&str, &str)>, total_bytes: u64,
        limits: FileTransferLimits, now: u64) -> Result<(), FileError> {
        self.resolve_upload_destination(actor, parent_ref, name, overwrite, total_bytes, limits, now)?;
        Ok(())
    }

    pub(super) fn resolve_upload_destination(&self, actor: &TrustedFileActor, parent_ref: &str,
        name: &str, overwrite: Option<(&str, &str)>, total_bytes: u64,
        limits: FileTransferLimits, now: u64) -> Result<UploadDestination, FileError> {
        validate_new_name(name)?;
        if total_bytes > limits.max_object_bytes || limits.max_chunk_bytes == 0
            || limits.max_chunk_bytes > TRANSFER_CHUNK_BYTES {
            return Err(FileError::LimitExceeded);
        }
        let parent = self.resolve(actor, parent_ref, now)?;
        if !parent.snapshot.directory { return Err(FileError::Denied); }
        let root = self.root(&parent.root_id)?;
        self.check_published(actor, &root)?;
        qualify_writable_root(&root)?;
        let name_wide: Vec<_> = name.encode_utf16().collect();
        let target = overwrite.map(|(reference, revision)| {
            let target = self.resolve(actor, reference, now)?;
            if target.snapshot.directory || target.root_id != parent.root_id
                || object_revision(target.snapshot) != revision || target.path.is_empty() {
                return Err(FileError::Conflict);
            }
            if target.snapshot.length > limits.max_object_bytes || target.snapshot.creation_time <= 0 {
                return Err(FileError::LimitExceeded);
            }
            if target.path[..target.path.len() - 1].iter().map(|c| c.identity)
                .ne(parent.path.iter().map(|c| c.identity))
                || target.path.last().is_none_or(|c| c.name != name_wide) {
                return Err(FileError::Conflict);
            }
            Ok(target)
        }).transpose()?;
        let action = if target.is_some() { ServerFileAction::ModifyExisting } else { ServerFileAction::CreateFile };
        let authorization_target = self.target(&root, target.as_ref().unwrap_or(&parent));
        self.authorization.authorize(actor, &authorization_target, action)?;
        let held_parent = self.open_directory(actor, &root, &parent)?;
        Self::assert_public_name(&self.private_exclusions()?, held_parent.snapshot()?.into(), &name_wide)?;
        let held_target = target.as_ref().map(|target| self.open_file(actor, &root, target, false)).transpose()?;
        self.check_actor(actor)?;
        self.authorization.authorize(actor, &authorization_target, action)?;
        Ok(UploadDestination { root, parent, target, _held_parent: held_parent, held_target })
    }

    pub fn prepare_upload_receiver(self: &Arc<Self>, actor: &TrustedFileActor, parent_ref: &str,
        name: &str, overwrite: Option<(&str, &str)>, operation_id: &str,
        source: &UploadPreparationSource, limits: FileTransferLimits, now: u64)
        -> Result<LocalFileTransferSink, FileError> {
        validate_operation(operation_id)?;
        validate_new_name(name)?;
        source.check_actor(self, actor)?;
        if source.identity.idempotency_key != operation_id || source.chunk_bytes > limits.max_chunk_bytes {
            return Err(FileError::Conflict);
        }
        match self.store.download_preparation(&actor.task_owner(), operation_id) {
            Ok(record) => {
                let (plan, _) = decode(&record)?;
                if plan.source != *source || plan.name != name || plan.target.is_some() != overwrite.is_some() {
                    return Err(FileError::Conflict);
                }
                // A retry never resolves a new target or issues another CREATE.
                return Err(if matches!(record.state, DownloadPreparationState::Preparing | DownloadPreparationState::Uncertain) {
                    FileError::EffectUncertain
                } else { FileError::Conflict });
            }
            Err(FileError::NotFound) => {}
            Err(error) => return Err(error),
        }
        self.prepare_sink(actor, parent_ref, name, overwrite, operation_id, source.total_bytes,
            limits, now, None, Some(source.clone()))
    }

    pub fn lookup_upload_preparation(&self, actor: &TrustedFileActor, operation_id: &str)
        -> Result<UploadReceiverPreparation, FileError> {
        self.check_actor(actor)?;
        validate_operation(operation_id)?;
        let record = self.store.download_preparation(&actor.task_owner(), operation_id)?;
        let (plan, binding) = decode(&record)?;
        plan.source.check_actor(self, actor)?;
        if plan.source.identity.idempotency_key != operation_id
            || binding.as_ref().is_some_and(|binding| binding.owner_binding != actor.task_owner()) {
            return Err(FileError::StorageIntegrity);
        }
        let root = self.root(&plan.root.root_id)?;
        if root.identity != plan.root.identity || root.security_generation != plan.root.security_generation {
            return Err(FileError::StaleReference);
        }
        self.check_published(actor, &root)?;
        self.check_directory_bindings(actor, &plan.parent)?;
        self.authorization.authorize(actor, &self.target(&root, plan.target.as_ref().unwrap_or(&plan.parent)),
            if plan.target.is_some() { ServerFileAction::ModifyExisting } else { ServerFileAction::CreateFile })?;
        let descriptor = record.descriptor.map(serde_json::from_value::<UnifiedTransferDescriptor>)
            .transpose().map_err(|_| FileError::StorageIntegrity)?;
        if (record.state == DownloadPreparationState::Bound && descriptor.is_none())
            || (record.state == DownloadPreparationState::Prepared && descriptor.is_some()) {
            return Err(FileError::StorageIntegrity);
        }
        if let Some(descriptor) = &descriptor {
            plan.source.check_descriptor(descriptor).map_err(|_| FileError::StorageIntegrity)?;
            if binding.as_ref().is_none_or(|binding| binding.sink_object != descriptor.sink) {
                return Err(FileError::StorageIntegrity);
            }
        }
        self.check_actor(actor)?;
        Ok(UploadReceiverPreparation { operation_id: operation_id.into(), staging_id: record.staging_id,
            state: record.state, source: plan.source, name: plan.name,
            sink_object: binding.map(|binding| binding.sink_object), descriptor,
            updated_at_unix_ms: record.updated_at })
    }

    /// Reopen the exact Prepared original stage, not another interpretation of
    /// a request or a recovered RAM ref. Bound tasks use resume_transfer_sink.
    pub fn reopen_upload_preparation(self: &Arc<Self>, actor: &TrustedFileActor, operation_id: &str,
        source: &UploadPreparationSource) -> Result<LocalFileTransferSink, FileError> {
        validate_operation(operation_id)?;
        source.check_actor(self, actor)?;
        let record = self.store.download_preparation(&actor.task_owner(), operation_id)?;
        if record.state != DownloadPreparationState::Prepared {
            return Err(if matches!(record.state, DownloadPreparationState::Preparing | DownloadPreparationState::Uncertain) {
                FileError::EffectUncertain
            } else { FileError::Conflict });
        }
        let (plan, binding) = decode(&record)?;
        if plan.source != *source || source.identity.idempotency_key != operation_id {
            return Err(FileError::Conflict);
        }
        let binding = binding.ok_or(FileError::StorageIntegrity)?;
        if binding.owner_binding != actor.task_owner() { return Err(FileError::Denied); }
        let bound = binding.bound()?;
        let root = self.root(&bound.root.root_id)?;
        qualify_writable_root(&root)?;
        if root.security_generation != bound.root.security_generation || root.identity != bound.root.identity {
            return Err(FileError::StaleReference);
        }
        self.check_published(actor, &root)?;
        self.open_directory(actor, &root, &bound.parent)?;
        self.authorization.authorize(actor, &self.target(&root, bound.target.as_ref().unwrap_or(&bound.parent)),
            if bound.target.is_some() { ServerFileAction::ModifyExisting } else { ServerFileAction::CreateFile })?;
        if let Some(target) = &bound.target { self.open_file(actor, &root, target, false)?; }
        let file = self.open_private(&root)?.open_staging(OsStr::new(&binding.stage_name))?;
        check_staging_entity(&binding, file.snapshot()?.into())?;
        if file.snapshot()?.length != 0 { return Err(FileError::EffectUncertain); }
        let current = self.store.download_preparation(&actor.task_owner(), operation_id)?;
        if current.state != DownloadPreparationState::Prepared || current.binding != record.binding {
            return Err(FileError::Conflict);
        }
        self.check_actor(actor)?;
        self.authorization.authorize(actor, &self.target(&root, bound.target.as_ref().unwrap_or(&bound.parent)),
            if bound.target.is_some() { ServerFileAction::ModifyExisting } else { ServerFileAction::CreateFile })?;
        Ok(LocalFileTransferSink { manager: self.clone(), actor: actor.clone(), staging_id: record.staging_id,
            binding, descriptor: None, download_source: None, receiving_download: false,
            published_entry: None, file, selected_destination: None })
    }
}

pub(super) struct UploadDestination {
    pub root: RootBinding,
    pub parent: BoundEntry,
    pub target: Option<BoundEntry>,
    pub _held_parent: NativeDirectory,
    pub held_target: Option<NativeFile>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_intake_freezes_source_request_and_identity_before_sink_exists() {
        let source = UploadPreparationSource {
            identity: UnifiedTransferIdentity { protocol_version: 1, source_id: "source".into(),
                transfer_id: "transfer".into(), idempotency_key: "operation".into() },
            actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() },
            source: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "source-object".into(),
                version: "source-version".into(), binding_generation: 1 },
            total_bytes: 7, chunk_bytes: 4, expected_sha256: None, request_sha256: "a".repeat(64),
        };
        source.validate().unwrap();
        let mut descriptor = UnifiedTransferDescriptor { identity: source.identity.clone(), direction: TransferDirection::Upload,
            source: source.source.clone(), sink: TransferObjectRef { domain: "system.local_file_manager".into(),
                object_id: "real-stage".into(), version: "real-parent".into(), binding_generation: 7 },
            total_bytes: 7, chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
        source.check_descriptor(&descriptor).unwrap();
        descriptor.sink.object_id = "another-actual-stage".into();
        source.check_descriptor(&descriptor).unwrap();
        descriptor.source.version = "changed-version".into();
        assert_eq!(source.check_descriptor(&descriptor), Err(FileError::Conflict));
        let mut changed = source.clone(); changed.request_sha256 = "b".repeat(64);
        assert_ne!(serde_json::to_value(source).unwrap(), serde_json::to_value(changed).unwrap());
    }
}
