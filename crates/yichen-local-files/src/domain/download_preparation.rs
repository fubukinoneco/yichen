use super::*;
use crate::DownloadPreparationState;

/// Passive selection evidence supplied by current native workspace composition.
/// This contains no source generation and is not a source authorization grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DownloadPreparationSource {
    pub source_id: String,
    pub actor: TransferActor,
    pub entry_ref: String,
    pub expected_revision: String,
    pub total_bytes: u64,
}
impl DownloadPreparationSource {
    pub(super) fn check_owner(&self, owner: &TrustedFileActor) -> Result<(), FileError> {
        validate_operation(&self.source_id)?;
        self.actor.validate().map_err(|_| FileError::InvalidRequest)?;
        if self.source_id.chars().any(char::is_control)
            || self.entry_ref.len() != 64 || !self.entry_ref.bytes().all(|b| b.is_ascii_hexdigit())
            || self.expected_revision.len() != 64
            || !self.expected_revision.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(FileError::InvalidRequest);
        }
        DownloadReceiverBinding { source_id: self.source_id.clone(), actor: self.actor.clone() }
            .check_device(owner)
    }
    pub(super) fn check_descriptor(&self, descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext) -> Result<(), FileError> {
        DownloadReceiverBinding { source_id: self.source_id.clone(), actor: self.actor.clone() }
            .check(descriptor, context)?;
        self.check_object(descriptor)
    }
    pub(super) fn check_object(&self, descriptor: &UnifiedTransferDescriptor) -> Result<(), FileError> {
        descriptor.validate().map_err(|_| FileError::InvalidRequest)?;
        if descriptor.direction != TransferDirection::Download
            || descriptor.identity.source_id != self.source_id
            || descriptor.source.domain != "system.local_file_manager"
            || descriptor.source.object_id != self.entry_ref
            || descriptor.source.version != self.expected_revision
            || descriptor.total_bytes != self.total_bytes {
            return Err(FileError::Conflict);
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct PreparationPlan {
    pub source: DownloadPreparationSource,
    #[serde(flatten, serialize_with = "serialize_destination")]
    pub destination: SinkDestination,
    pub name: String,
    pub stage_name: String,
    pub max_chunk_bytes: u32,
}
fn serialize_destination<S: serde::Serializer>(destination: &SinkDestination, serializer: S) -> Result<S::Ok, S::Error> {
    match destination {
        SinkDestination::BoundRoot(bound) => {
            #[derive(Serialize)]
            struct Bound<'a> {
                root: &'a RootBinding, parent: &'a BoundEntry,
                #[serde(skip_serializing_if = "Option::is_none")]
                target: &'a Option<BoundEntry>,
                #[serde(skip_serializing_if = "Option::is_none")]
                expected_target_sha256: &'a Option<String>,
            }
            Bound { root: &bound.root, parent: &bound.parent, target: &bound.target,
                expected_target_sha256: &bound.expected_target_sha256 }.serialize(serializer)
        }
        _ => destination.serialize(serializer),
    }
}

/// Trusted native metadata only. The descriptor/proofs must not be projected to
/// the renderer; a Prepared row is not an accepted canonical transfer task.
pub struct DownloadReceiverPreparation {
    pub operation_id: String,
    pub staging_id: String,
    pub state: DownloadPreparationState,
    pub source: DownloadPreparationSource,
    pub name: String,
    pub sink_object: Option<TransferObjectRef>,
    pub descriptor: Option<UnifiedTransferDescriptor>,
    pub updated_at_unix_ms: u64,
    /// Native-only original slot bookkeeping; never a transfer completion or a
    /// host path. Lets a caller distinguish a slot failure from stage creation.
    pub selected_slot: Option<selected_destination::SelectedSlotPreparation>,
    pub commit_reservation: Option<DownloadCommitReservation>,
}

pub(super) fn check_staging_entity(binding: &StagingBinding, actual: StoredSnapshot)
    -> Result<(), FileError> {
    if actual.directory || actual.identity != binding.stage_identity
        || binding.stage_creation_time.is_some_and(|birth| actual.creation_time != birth) {
        return Err(FileError::Conflict);
    }
    if (binding.preparation_source.is_some() || binding.upload_preparation.is_some())
        && binding.stage_creation_time.is_none_or(|birth| birth <= 0) {
        return Err(FileError::StorageIntegrity);
    }
    Ok(())
}

pub(super) fn decode(record: &crate::receiver_preparation::StoredDownloadPreparation)
    -> Result<(PreparationPlan, Option<StagingBinding>), FileError> {
    if record.plan.get("kind").is_some() { return Err(FileError::Conflict); }
    let plan: PreparationPlan = serde_json::from_value(record.plan.clone())
        .map_err(|_| FileError::StorageIntegrity)?;
    validate_new_name(&plan.name).map_err(|_| FileError::StorageIntegrity)?;
    selected_overwrite::validate_download_destination(&plan.destination, &plan.name)?;
    if plan.max_chunk_bytes == 0 || plan.max_chunk_bytes > TRANSFER_CHUNK_BYTES { return Err(FileError::StorageIntegrity); }
    let binding: Option<StagingBinding> = record.binding.clone().map(serde_json::from_value)
        .transpose().map_err(|_| FileError::StorageIntegrity)?;
    if record.root_id.as_deref() != plan.destination.root_id()
        || plan.stage_name != format!("stage-{}", record.staging_id) {
        return Err(FileError::StorageIntegrity);
    }
    if let Some(binding) = &binding {
        if binding.destination != plan.destination
            || binding.name != plan.name || binding.stage_name != plan.stage_name
            || binding.max_chunk_bytes != plan.max_chunk_bytes
            || binding.preparation_source.as_ref() != Some(&plan.source)
            || binding.upload_preparation.is_some()
            || binding.total_bytes != plan.source.total_bytes
            || binding.sink_object.object_id != record.staging_id
            || binding.sink_object.domain != "system.local_file_manager"
            || binding.stage_creation_time.is_none_or(|birth| birth <= 0) {
            return Err(FileError::StorageIntegrity);
        }
        if let Ok((target, _)) = selected_overwrite::overwrite_proof(&binding.destination) {
            if binding.sink_object.version != object_revision(target) {
                return Err(FileError::StorageIntegrity);
            }
        }
    }
    if matches!(record.state, DownloadPreparationState::Prepared | DownloadPreparationState::Bound)
        && binding.is_none() {
        return Err(FileError::StorageIntegrity);
    }
    Ok((plan, binding))
}

impl LocalFileManager {
    pub fn lookup_download_preparation(&self, owner: &TrustedFileActor, operation_id: &str)
        -> Result<DownloadReceiverPreparation, FileError> {
        self.check_actor(owner)?;
        if !owner.is_local_owner() { return Err(FileError::Denied); }
        validate_operation(operation_id)?;
        let record = self.store.download_preparation(&owner.task_owner(), operation_id)?;
        let (plan, binding) = decode(&record)?;
        plan.source.check_owner(owner)?;
        if binding.as_ref().is_some_and(|binding| binding.operation_id != operation_id
            || binding.owner_binding != owner.task_owner()) {
            return Err(FileError::StorageIntegrity);
        }
        let descriptor = record.descriptor.map(serde_json::from_value::<UnifiedTransferDescriptor>)
            .transpose().map_err(|_| FileError::StorageIntegrity)?;
        if (record.state == DownloadPreparationState::Bound && descriptor.is_none())
            || (record.state == DownloadPreparationState::Prepared && descriptor.is_some()) {
            return Err(FileError::StorageIntegrity);
        }
        if let Some(descriptor) = &descriptor {
            plan.source.check_object(descriptor).map_err(|_| FileError::StorageIntegrity)?;
            let binding = binding.as_ref().ok_or(FileError::StorageIntegrity)?;
            if descriptor.sink != binding.sink_object || descriptor.identity.idempotency_key != operation_id
                || binding.download_receiver.as_ref() != Some(&DownloadReceiverBinding {
                    source_id: plan.source.source_id.clone(), actor: plan.source.actor.clone() }) {
                return Err(FileError::StorageIntegrity);
            }
        }
        let selected_slot = plan.destination.selected().map(|selected|
            self.selected_slot_preparation(owner, selected)).transpose()?;
        let commit_reservation = self.store.load(&owner.task_owner(), operation_id)?.map(|intent| {
            receiver_commit::reservation(&intent, binding.as_ref().ok_or(FileError::StorageIntegrity)?,
                descriptor.as_ref().ok_or(FileError::StorageIntegrity)?, &self.host.owner_person_id, &plan.source.actor)
        }).transpose()?;
        self.check_actor(owner)?;
        Ok(DownloadReceiverPreparation { operation_id: operation_id.into(),
            staging_id: record.staging_id, state: record.state, source: plan.source,
            name: plan.name, sink_object: binding.map(|binding| binding.sink_object), descriptor,
            updated_at_unix_ms: record.updated_at, selected_slot, commit_reservation })
    }

    /// Reopen only a durably proved, still-unbound original stage. Reconnection
    /// provides current source selection identity, not an invented Host epoch.
    pub fn reopen_download_preparation(self: &Arc<Self>, owner: &TrustedFileActor,
        operation_id: &str, current_source: &DownloadPreparationSource)
        -> Result<LocalFileTransferSink, FileError> {
        self.check_actor(owner)?;
        current_source.check_owner(owner)?;
        validate_operation(operation_id)?;
        let record = self.store.download_preparation(&owner.task_owner(), operation_id)?;
        if record.state != DownloadPreparationState::Prepared {
            return Err(if matches!(record.state, DownloadPreparationState::Preparing | DownloadPreparationState::Uncertain) {
                FileError::EffectUncertain
            } else { FileError::Conflict });
        }
        let (plan, binding) = decode(&record)?;
        if plan.source != *current_source { return Err(FileError::Conflict); }
        let binding = binding.ok_or(FileError::StorageIntegrity)?;
        if binding.owner_binding != owner.task_owner() || binding.operation_id != operation_id {
            return Err(FileError::StorageIntegrity);
        }
        if binding.destination.selected().is_some() {
            return self.reopen_selected_receiver(owner, &record.staging_id, binding, None);
        }
        let bound = binding.bound()?;
        let root = self.root(&bound.root.root_id)?;
        qualify_writable_root(&root)?;
        if root.security_generation != bound.root.security_generation || root.identity != bound.root.identity {
            return Err(FileError::StaleReference);
        }
        self.check_published(owner, &root)?;
        self.open_directory(owner, &root, &bound.parent)?;
        let target = bound.target.as_ref().unwrap_or(&bound.parent);
        self.authorization.authorize(owner, &self.target(&root, target),
            if bound.target.is_some() { ServerFileAction::ModifyExisting } else { ServerFileAction::CreateFile })?;
        if bound.target.is_some() { self.open_file(owner, &root, target, false)?; }
        let file = self.open_private(&root)?.open_staging(OsStr::new(&binding.stage_name))?;
        let actual: StoredSnapshot = file.snapshot()?.into();
        check_staging_entity(&binding, actual)?;
        if actual.length != 0 { return Err(FileError::EffectUncertain); }
        self.check_actor(owner)?;
        let current = self.store.download_preparation(&owner.task_owner(), operation_id)?;
        if current.state != DownloadPreparationState::Prepared || current.binding != record.binding {
            return Err(FileError::Conflict);
        }
        Ok(LocalFileTransferSink { manager: self.clone(), actor: owner.clone(),
            staging_id: record.staging_id, binding, descriptor: None, download_source: None,
            receiving_download: true, published_entry: None, file, selected_destination: None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn passive_selection_matches_source_and_actor_but_never_invents_generation() {
        let owner = TrustedFileActor::LocalOwner { owner_id: "owner".into(),
            personal_workspace_id: "personal".into(), device_id: "device".into() };
        let source = DownloadPreparationSource { source_id: "source".into(),
            actor: TransferActor::ServerMember { member_id: "member".into(), device_id: "device".into() },
            entry_ref: "a".repeat(64), expected_revision: "b".repeat(64), total_bytes: 7 };
        source.check_owner(&owner).unwrap();
        let context = AuthenticatedTransferContext { source_id: "source".into(), actor: source.actor.clone(),
            session_binding: "session".into(), connection_epoch: 9 };
        let mut descriptor = UnifiedTransferDescriptor {
            identity: UnifiedTransferIdentity { protocol_version: 1, source_id: "source".into(),
                transfer_id: "transfer".into(), idempotency_key: "operation".into() },
            direction: TransferDirection::Download,
            source: TransferObjectRef { domain: "system.local_file_manager".into(),
                object_id: source.entry_ref.clone(), version: source.expected_revision.clone(), binding_generation: 23 },
            sink: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "stage".into(),
                version: "parent".into(), binding_generation: 1 }, total_bytes: 7, chunk_bytes: 4,
            checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None };
        source.check_descriptor(&descriptor, &context).unwrap();
        descriptor.source.binding_generation = 24;
        source.check_descriptor(&descriptor, &context).unwrap();
        descriptor.source.object_id = "c".repeat(64);
        assert_eq!(source.check_descriptor(&descriptor, &context), Err(FileError::Conflict));
        let mut other = source.clone();
        other.actor = TransferActor::LocalCaller { caller_id: "member".into(), device_id: "device".into() };
        assert_eq!(other.check_owner(&owner), Err(FileError::Denied));
    }
}
