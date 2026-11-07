//! LocalCopy preparation and finite effects owned by the original Move request.
use super::*;
use crate::native_backend::move_file_streams::{
    MoveFilePublicationReady, MoveFileSource, MoveFileStage,
};
use serde_json::Value;
use yichen_file_native::{
    MoveFileExtendedAttribute, MoveFileMetadata, MoveFileMetadataCheck, MoveFileStageMetadataProof,
    MoveFileStream,
};

mod authorization;
mod commit;
mod directory;
mod retirement;
mod storage;
mod transfer;
mod verification;
pub use authorization::LocalFileMoveAuthorization;
use verification::StageReadVerification;

pub enum LocalFileMoveAdmission {
    Prepared(LocalFileMovePreparation),
    Refused(LocalFileEffectReceipt),
}

fn unix_ms_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|value| value.as_millis().min(i64::MAX as u128) as u64)
        .unwrap_or(1)
        .max(1)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredMoveStream {
    name_utf16: Vec<u16>,
    offset: u64,
    length: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredMoveEa {
    flags: u8,
    name: Vec<u8>,
    value: Vec<u8>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredMoveMetadata {
    source: StoredSnapshot,
    last_access_time: i64,
    streams: Vec<StoredMoveStream>,
    extended_attributes: Vec<StoredMoveEa>,
    total_bytes: u64,
}
impl From<MoveFileMetadata> for StoredMoveMetadata {
    fn from(value: MoveFileMetadata) -> Self {
        Self {
            source: value.source.into(),
            last_access_time: value.last_access_time,
            streams: value
                .streams
                .into_iter()
                .map(|stream| StoredMoveStream {
                    name_utf16: stream.name_utf16,
                    offset: stream.offset,
                    length: stream.length,
                })
                .collect(),
            extended_attributes: value
                .extended_attributes
                .into_iter()
                .map(|ea| StoredMoveEa {
                    flags: ea.flags,
                    name: ea.name,
                    value: ea.value,
                })
                .collect(),
            total_bytes: value.total_bytes,
        }
    }
}
impl StoredMoveMetadata {
    fn native(&self) -> MoveFileMetadata {
        MoveFileMetadata {
            source: self.source.into(),
            last_access_time: self.last_access_time,
            streams: self
                .streams
                .iter()
                .map(|stream| MoveFileStream {
                    name_utf16: stream.name_utf16.clone(),
                    offset: stream.offset,
                    length: stream.length,
                })
                .collect(),
            extended_attributes: self
                .extended_attributes
                .iter()
                .map(|ea| MoveFileExtendedAttribute {
                    flags: ea.flags,
                    name: ea.name.clone(),
                    value: ea.value.clone(),
                })
                .collect(),
            total_bytes: self.total_bytes,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredMetadataProof {
    before: StoredSnapshot,
    after: StoredSnapshot,
    digest: [u8; 32],
}
impl From<MoveFileStageMetadataProof> for StoredMetadataProof {
    fn from(value: MoveFileStageMetadataProof) -> Self {
        Self {
            before: value.before.into(),
            after: value.after.into(),
            digest: value.source_metadata_digest,
        }
    }
}
impl StoredMetadataProof {
    fn native(self) -> MoveFileStageMetadataProof {
        MoveFileStageMetadataProof {
            before: self.before.into(),
            after: self.after.into(),
            source_metadata_digest: self.digest,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredMetadataCheck {
    Matched,
    Changed,
    Unavailable,
}
impl From<MoveFileMetadataCheck> for StoredMetadataCheck {
    fn from(value: MoveFileMetadataCheck) -> Self {
        match value {
            MoveFileMetadataCheck::Matched => Self::Matched,
            MoveFileMetadataCheck::Changed => Self::Changed,
            MoveFileMetadataCheck::Unavailable => Self::Unavailable,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KnownMoveDestination {
    actual: StoredSnapshot,
    metadata_check: StoredMetadataCheck,
    dacl_sha256: [u8; 32],
    parent_dacl_sha256: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KnownMoveSource {
    actual: StoredSnapshot,
    metadata_check: StoredMetadataCheck,
    recycle_id: String,
}

/// Public facts contain no private name, path or recycle capability. The owner
/// catalog obtains the exact original source evidence separately.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalFileMoveResult {
    pub effect: LocalFileEffectReceipt,
    pub destination_applied: bool,
    pub source_recycled: bool,
    pub source_restorable: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CrossVolumeMovePlan {
    version: u16,
    kind: String,
    actor_binding: String,
    operation_id: String,
    request_digest: String,
    source_root: RootBinding,
    source: BoundEntry,
    source_parent: BoundEntry,
    destination_root: RootBinding,
    parent: BoundEntry,
    name: String,
    metadata: StoredMoveMetadata,
    metadata_digest: [u8; 32],
    descriptor: UnifiedTransferDescriptor,
    staging_id: String,
    staging_operation: String,
    stage_name: String,
    recycle_id: String,
    metadata_operation: String,
    destination_operation: String,
    source_operation: String,
}
impl CrossVolumeMovePlan {
    fn validate(&self) -> Result<(), FileError> {
        validate_operation(&self.operation_id)?;
        validate_new_name(&self.name)?;
        self.descriptor
            .validate()
            .map_err(|_| FileError::StorageIntegrity)?;
        validate_transfer_sha256(&self.request_digest).map_err(|_| FileError::StorageIntegrity)?;
        if self.version != 1
            || self.kind != "cross_volume_file_move"
            || self.actor_binding.is_empty()
            || self.source.snapshot.directory
            || self.source.path.is_empty()
            || !self.parent.snapshot.directory
            || self.source.root_id != self.source_root.root_id
            || self.source.generation != self.source_root.security_generation
            || self.parent.root_id != self.destination_root.root_id
            || self.parent.generation != self.destination_root.security_generation
            || self.source_root.network
            || self.destination_root.network
            || self.source_root.security_generation == 0
            || self.destination_root.security_generation == 0
            || self.source_root.identity.volume() != self.source.snapshot.identity.volume()
            || self.destination_root.identity.volume() != self.parent.snapshot.identity.volume()
            || self.source.snapshot.identity.scheme() != self.parent.snapshot.identity.scheme()
            || self.source.snapshot.identity.volume() == self.parent.snapshot.identity.volume()
            || self.source_root.private_control.is_none()
            || self.destination_root.private_control.is_none()
            || self.metadata.source != self.source.snapshot
            || self.metadata.native().digest()? != self.metadata_digest
            || self.stage_name != format!("stage-{}", self.staging_id)
            || self.staging_id.is_empty()
            || self.descriptor.direction != TransferDirection::LocalCopy
            || self.descriptor.identity.idempotency_key != self.operation_id
            || self.descriptor.source != self.source_object()
            || self.descriptor.sink != self.sink_object()?
            || self.descriptor.total_bytes != self.metadata.total_bytes
        {
            return Err(FileError::StorageIntegrity);
        }
        check_download_chunk_budget(&self.descriptor)?;
        if self.source.path.last().is_none_or(|part| {
            part.identity != self.source.snapshot.identity
                || part.creation_time != Some(self.source.snapshot.creation_time)
        }) {
            return Err(FileError::StorageIntegrity);
        }
        let mut expected_parent = self.source.clone();
        expected_parent
            .path
            .pop()
            .ok_or(FileError::StorageIntegrity)?;
        expected_parent.snapshot = self.source_parent.snapshot;
        expected_parent.directory_bindings = self.source_parent.directory_bindings.clone();
        if expected_parent != self.source_parent || !self.source_parent.snapshot.directory {
            return Err(FileError::StorageIntegrity);
        }
        let operations = [
            self.operation_id.as_str(),
            self.staging_operation.as_str(),
            self.metadata_operation.as_str(),
            self.destination_operation.as_str(),
            self.source_operation.as_str(),
        ];
        for (index, operation) in operations.iter().enumerate() {
            validate_operation(operation)?;
            if operations[..index].contains(operation) {
                return Err(FileError::StorageIntegrity);
            }
        }
        for (tag, operation) in [
            ("receiver", &self.staging_operation),
            ("metadata", &self.metadata_operation),
            ("destination", &self.destination_operation),
            ("source", &self.source_operation),
        ] {
            if phase_operation(
                &self.actor_binding,
                &self.operation_id,
                &self.request_digest,
                tag,
            )? != *operation
            {
                return Err(FileError::StorageIntegrity);
            }
        }
        validate_new_name(&self.stage_name)?;
        validate_new_name(&self.recycle_id)?;
        Ok(())
    }
    fn source_object(&self) -> TransferObjectRef {
        TransferObjectRef {
            domain: "system.local_file_manager".into(),
            object_id: identity_anchor(self.source.snapshot.identity),
            version: hex(&self.metadata_digest),
            binding_generation: self.source.generation,
        }
    }
    fn sink_object(&self) -> Result<TransferObjectRef, FileError> {
        let version = hex(&Sha256::digest(
            serde_json::to_vec(&(&self.parent, &self.name, self.metadata_digest))
                .map_err(|_| FileError::StorageIntegrity)?,
        ));
        Ok(TransferObjectRef {
            domain: "system.local_file_manager".into(),
            object_id: self.staging_id.clone(),
            version,
            binding_generation: self.parent.generation,
        })
    }
    fn digest(&self) -> Result<String, FileError> {
        self.validate()?;
        Ok(hex(&Sha256::digest(
            serde_json::to_vec(self).map_err(|_| FileError::StorageIntegrity)?,
        )))
    }
    fn phase_operation(&self, ordinal: usize) -> Result<&str, FileError> {
        match ordinal {
            0 => Ok(&self.operation_id),
            1 => Ok(&self.metadata_operation),
            2 => Ok(&self.destination_operation),
            3 => Ok(&self.source_operation),
            _ => Err(FileError::StorageIntegrity),
        }
    }
}

pub(super) fn verify_recycle_owner(
    value: Value,
    actor: &str,
    operation: &str,
    payload: &Value,
    source: &BoundEntry,
    recycle_id: &str,
) -> Result<(), FileError> {
    if value["kind"] == "cross_volume_directory_move" {
        return directory::verify_recycle_owner(
            value, actor, operation, payload, source, recycle_id,
        );
    }
    let plan: CrossVolumeMovePlan =
        serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)?;
    plan.validate()?;
    if plan.actor_binding != actor
        || plan.source_operation != operation
        || plan.source != *source
        || plan.recycle_id != recycle_id
        || payload["action"] != serde_json::json!(ServerFileAction::MoveRename)
        || payload["move_operation"] != plan.operation_id
        || payload["move_manifest_digest"] != plan.digest()?
        || payload["move_phase"] != 3
        || payload["source"]
            != serde_json::to_value(source).map_err(|_| FileError::StorageIntegrity)?
    {
        return Err(FileError::StorageIntegrity);
    }
    Ok(())
}

fn phase_operation(
    actor: &str,
    operation: &str,
    request_digest: &str,
    tag: &str,
) -> Result<String, FileError> {
    let digest = hex(&Sha256::digest(
        serde_json::to_vec(&(
            "cross_volume_file_move.v1",
            actor,
            operation,
            request_digest,
            tag,
        ))
        .map_err(|_| FileError::StorageIntegrity)?,
    ));
    Ok(format!("move.{tag}.{digest}"))
}

/// Ports are for the original canonical LocalCopy executor only. Possession
/// never grants Download, Upload, CreateFile or a public byte ticket.
pub struct FileMoveTransferSource {
    manager: Arc<LocalFileManager>,
    actor: TrustedFileActor,
    plan: CrossVolumeMovePlan,
    source: Arc<Mutex<Option<MoveFileSource>>>,
}
pub struct FileMoveTransferSink {
    manager: Arc<LocalFileManager>,
    actor: TrustedFileActor,
    plan: CrossVolumeMovePlan,
    source: Arc<Mutex<Option<MoveFileSource>>>,
    stage: Option<MoveFileStage>,
    ready: Option<MoveFilePublicationReady>,
    verification: StageReadVerification,
}
pub enum LocalFileMoveTransferSource {
    File(FileMoveTransferSource),
    Directory(directory::DirectoryMoveSource),
}
pub enum LocalFileMoveTransferSink {
    File(FileMoveTransferSink),
    Directory(directory::DirectoryMoveSink),
}
pub struct LocalFileMovePreparation {
    pub effect: LocalFileEffectReceipt,
    pub descriptor: UnifiedTransferDescriptor,
    pub staging_id: String,
    pub source: LocalFileMoveTransferSource,
    pub sink: LocalFileMoveTransferSink,
}

pub struct LocalFileMovePreparationFacts {
    pub effect: LocalFileEffectReceipt,
    pub descriptor: UnifiedTransferDescriptor,
    pub staging_id: String,
}

impl LocalFileManager {
    /// Only errors before the canonical claim/native prepare boundary are
    /// request refusals. A claim/prepare ACK loss retains its original facts.
    pub fn prepare_cross_volume_move_receipted(
        self: &Arc<Self>,
        actor: &TrustedFileActor,
        request: &LocalFileMutationRequest,
        context: &AuthenticatedTransferContext,
        limits: FileTransferLimits,
        now: u64,
        claim: impl FnOnce(&UnifiedTransferDescriptor) -> Result<(), FileError>,
    ) -> Result<LocalFileMoveAdmission, FileError> {
        self.check_transfer_context(actor, context)?;
        let own_prepare = std::cell::Cell::new(false);
        let result = self.prepare_cross_volume_file_move(
            actor,
            request,
            context,
            limits,
            now,
            |descriptor| {
                own_prepare.set(true);
                claim(descriptor)
            },
        );
        match result {
            Ok(prepared) => Ok(LocalFileMoveAdmission::Prepared(prepared)),
            Err(error) if !own_prepare.get() => self
                .receipt_move_qualification_refusal(actor, request, error)
                .map(LocalFileMoveAdmission::Refused),
            Err(error) => {
                let digest = hex(&Sha256::digest(
                    serde_json::to_vec(request).map_err(|_| FileError::InvalidRequest)?,
                ));
                let mut original = self
                    .store
                    .load(&actor.task_owner(), &request.operation_id)?;
                // This method has not returned a preparation to the canonical
                // enqueue caller. Settle only already-known child receipts;
                // an unknown prepare remains unknown and is never replayed.
                if let Some(intent) = original.as_ref().filter(|value| {
                    value.request_digest == digest && value.state == LocalFileEffectState::Prepared
                }) {
                    let settled = if intent.payload.get("cross_volume_directory_move").is_some() {
                        let (_, plan) = self
                            .store
                            .tree_move_plan(&intent.actor_binding, &intent.operation_id)?;
                        self.store
                            .finish_tree_move(&plan, &self.host, context, Some(error))
                    } else if intent.payload.get("cross_volume_file_move").is_some() {
                        let (_, plan) = self
                            .store
                            .cross_volume_plan(&intent.actor_binding, &intent.operation_id)?;
                        self.store
                            .finish_cross_volume_move(&plan, &self.host, context, Some(error))
                    } else {
                        Err(FileError::EffectUncertain)
                    };
                    if settled.is_ok() {
                        original = self
                            .store
                            .load(&actor.task_owner(), &request.operation_id)?;
                    }
                }
                if let Some(original) = original.filter(|value| {
                    value.request_digest == digest
                        && matches!(
                            value.state,
                            LocalFileEffectState::Rejected | LocalFileEffectState::Partial
                        )
                }) {
                    if let Some(receipt) = original.receipt {
                        return Ok(LocalFileMoveAdmission::Refused(Self::receipt_view(
                            actor, receipt,
                        )));
                    }
                }
                Err(error)
            }
        }
    }
    /// Dispatch only; admission and both MoveRename checks remain in the
    /// original preparation. Replay uses the immutable original request.
    pub fn is_cross_volume_move_request(
        &self,
        actor: &TrustedFileActor,
        request: &LocalFileMutationRequest,
        now: u64,
    ) -> Result<bool, FileError> {
        self.check_actor(actor)?;
        let LocalFileMutation::MoveRename {
            source_ref,
            parent_ref,
            ..
        } = &request.mutation
        else {
            return Ok(false);
        };
        validate_operation(&request.operation_id)?;
        if let Some(original) = self
            .store
            .load(&actor.task_owner(), &request.operation_id)?
        {
            let digest = hex(&Sha256::digest(
                serde_json::to_vec(request).map_err(|_| FileError::InvalidRequest)?,
            ));
            if original.request_digest != digest {
                return Err(FileError::Conflict);
            }
            return Ok(original.payload.get("cross_volume_file_move").is_some()
                || original
                    .payload
                    .get("cross_volume_directory_move")
                    .is_some());
        }
        let source = self.resolve(actor, source_ref, now)?;
        let parent = self.resolve(actor, parent_ref, now)?;
        Ok(source.snapshot.identity.volume() != parent.snapshot.identity.volume())
    }

    fn check_cross_volume_move(
        &self,
        actor: &TrustedFileActor,
        plan: &CrossVolumeMovePlan,
    ) -> Result<
        Vec<(
            FileAuthorizationTarget,
            ServerFileAction,
            FileAuthorizationStamp,
        )>,
        FileError,
    > {
        plan.validate()?;
        self.check_actor(actor)?;
        if actor.task_owner() != plan.actor_binding {
            return Err(FileError::Denied);
        }
        let mut checks = Vec::with_capacity(2);
        for (old, entry) in [
            (&plan.source_root, &plan.source),
            (&plan.destination_root, &plan.parent),
        ] {
            let root = self.root(&old.root_id)?;
            if root.security_generation != old.security_generation
                || root.identity != old.identity
                || root.private_control != old.private_control
                || root.continuity != old.continuity
                || root.source_kind != old.source_kind
                || root.network != old.network
                || root.host_path_utf16 != old.host_path_utf16
                || root.trusted_source_utf16 != old.trusted_source_utf16
            {
                return Err(FileError::StaleReference);
            }
            self.check_published(actor, &root)?;
            self.check_directory_bindings(actor, entry)?;
            let target = self.target(&root, entry);
            let stamp =
                self.authorization
                    .authorize(actor, &target, ServerFileAction::MoveRename)?;
            checks.push((target, ServerFileAction::MoveRename, stamp));
        }
        Ok(checks)
    }

    /// Capture supported metadata before durable/canonical acceptance. No
    /// default or ADS bytes are read, and no destination is created here.
    pub fn prepare_cross_volume_file_move(
        self: &Arc<Self>,
        actor: &TrustedFileActor,
        request: &LocalFileMutationRequest,
        context: &AuthenticatedTransferContext,
        limits: FileTransferLimits,
        now: u64,
        claim_original_intake: impl FnOnce(&UnifiedTransferDescriptor) -> Result<(), FileError>,
    ) -> Result<LocalFileMovePreparation, FileError> {
        self.check_transfer_context(actor, context)?;
        validate_operation(&request.operation_id)?;
        if limits.max_chunk_bytes == 0 || limits.max_chunk_bytes > TRANSFER_CHUNK_BYTES {
            return Err(FileError::LimitExceeded);
        }
        let request_digest = hex(&Sha256::digest(
            serde_json::to_vec(request).map_err(|_| FileError::InvalidRequest)?,
        ));
        if let Some(original) = self
            .store
            .load(&actor.task_owner(), &request.operation_id)?
        {
            return Err(if original.request_digest != request_digest {
                FileError::Conflict
            } else {
                FileError::EffectUncertain
            });
        }
        let LocalFileMutation::MoveRename {
            source_ref,
            expected_revision,
            parent_ref,
            name,
        } = &request.mutation
        else {
            return Err(FileError::InvalidRequest);
        };
        validate_new_name(name)?;
        let source = self.resolve(actor, source_ref, now)?;
        let parent = self.resolve(actor, parent_ref, now)?;
        if source.snapshot.directory {
            return self.prepare_cross_volume_directory_move(
                actor,
                request,
                context,
                limits,
                now,
                claim_original_intake,
            );
        }
        if object_revision(source.snapshot) != *expected_revision {
            return Err(FileError::Conflict);
        }
        if source.snapshot.directory
            || source.path.is_empty()
            || !parent.snapshot.directory
            || source.snapshot.identity.volume() == parent.snapshot.identity.volume()
        {
            return Err(FileError::Unavailable);
        }
        let source_root = self.root(&source.root_id)?;
        let destination_root = self.root(&parent.root_id)?;
        if source_root.network
            || destination_root.network
            || source_root.private_control.is_none()
            || destination_root.private_control.is_none()
        {
            return Err(FileError::Unavailable);
        }
        self.check_published(actor, &source_root)?;
        self.check_published(actor, &destination_root)?;
        self.authorization.authorize(
            actor,
            &self.target(&source_root, &source),
            ServerFileAction::MoveRename,
        )?;
        self.authorization.authorize(
            actor,
            &self.target(&destination_root, &parent),
            ServerFileAction::MoveRename,
        )?;
        let original_name = source.path.last().ok_or(FileError::Denied)?;
        let mut source_parent = source.clone();
        source_parent.path.pop();
        source_parent.snapshot.directory = true;
        self.capture_directory_bindings(actor, &mut source_parent)?;
        let held_parent = self.open_directory(actor, &source_root, &source_parent)?;
        source_parent.snapshot = held_parent.snapshot()?.into();
        let exclusions = self.private_exclusions()?;
        Self::assert_public_name(&exclusions, source_parent.snapshot, &original_name.name)?;
        Self::assert_public_entity(&exclusions, &source.snapshot)?;
        let source_file = held_parent.open_move_file_source(
            &OsString::from_wide(&original_name.name),
            source.snapshot.into(),
            limits.max_object_bytes,
        )?;
        let metadata = source_file.metadata()?;
        let metadata_digest = metadata.digest()?;
        let destination = self.open_directory(actor, &destination_root, &parent)?;
        Self::assert_public_name(
            &exclusions,
            destination.snapshot()?.into(),
            &name.encode_utf16().collect::<Vec<_>>(),
        )?;
        match destination
            .metadata_batch(&[OsString::from(name)])?
            .pop()
            .ok_or(FileError::StorageIntegrity)?
        {
            Err(yichen_file_native::NativeError::NotFound) => {}
            Err(error) => return Err(error.into()),
            Ok(_) => return Err(FileError::Conflict),
        }
        // Both original private entities must already have genuine proofs;
        // creation of a folder here is not an implicit extra user operation.
        self.open_private(&source_root)?;
        self.open_private(&destination_root)?;
        // Qualification handles never wait in FIFO ahead of older writes. The
        // accepted turn reopens this original manifest, not a fresh selection.
        drop(source_file);
        drop(held_parent);
        drop(destination);
        let staging_id = token()?;
        let empty = TransferObjectRef {
            domain: "system.local_file_manager".into(),
            object_id: staging_id.clone(),
            version: "pending".into(),
            binding_generation: parent.generation,
        };
        let identity =
            canonical_transfer_identity(&context.source_id, &context.actor, &request.operation_id)
                .map_err(|_| FileError::InvalidRequest)?;
        let mut plan = CrossVolumeMovePlan {
            version: 1,
            kind: "cross_volume_file_move".into(),
            actor_binding: actor.task_owner(),
            operation_id: request.operation_id.clone(),
            request_digest: request_digest.clone(),
            source_root,
            source,
            source_parent,
            destination_root,
            parent,
            name: name.clone(),
            metadata: metadata.into(),
            metadata_digest,
            descriptor: UnifiedTransferDescriptor {
                identity,
                direction: TransferDirection::LocalCopy,
                source: empty.clone(),
                sink: empty,
                total_bytes: 0,
                chunk_bytes: limits.max_chunk_bytes,
                checksum_algorithm: TransferChecksumAlgorithm::Sha256,
                expected_sha256: None,
            },
            stage_name: format!("stage-{staging_id}"),
            staging_id,
            recycle_id: token()?,
            staging_operation: phase_operation(
                &actor.task_owner(),
                &request.operation_id,
                &request_digest,
                "receiver",
            )?,
            metadata_operation: phase_operation(
                &actor.task_owner(),
                &request.operation_id,
                &request_digest,
                "metadata",
            )?,
            destination_operation: phase_operation(
                &actor.task_owner(),
                &request.operation_id,
                &request_digest,
                "destination",
            )?,
            source_operation: phase_operation(
                &actor.task_owner(),
                &request.operation_id,
                &request_digest,
                "source",
            )?,
        };
        plan.descriptor.source = plan.source_object();
        plan.descriptor.sink = plan.sink_object()?;
        plan.descriptor.total_bytes = plan.metadata.total_bytes;
        plan.validate()?;
        let checks = self.check_cross_volume_move(actor, &plan)?;
        // A canonical claim is not task acceptance. The trusted composition
        // confirms this same operation before any native receiver preparation.
        // Unsupported profiles have already failed without byte reads/effects.
        claim_original_intake(&plan.descriptor)?;
        let intent = self.store.prepare(&StoredIntent {
            actor_binding: plan.actor_binding.clone(),
            operation_id: plan.operation_id.clone(),
            request_digest,
            payload: serde_json::json!({"cross_volume_file_move":plan}),
            state: LocalFileEffectState::Prepared,
            receipt: None,
            accepted_sequence: None,
        })?;
        if intent.receipt.is_some()
            || intent.state != LocalFileEffectState::Prepared
            || intent.payload != serde_json::json!({"cross_volume_file_move":plan})
        {
            return Err(FileError::EffectUncertain);
        }
        self.store.reserve_cross_volume_move(&intent, &plan, now)?;
        let mut source = None;
        let mut stage = None;
        let effect = self.with_ordered_file_effect(actor, &intent, |admitted| {
            self.authorization.fenced_effect(actor, &checks, &mut || {
                self.store.with_effect_transaction(|tx| {
                    storage::lock_roots(tx, &plan)?;
                    let _effect = self.effect.lock().map_err(|_| FileError::Unavailable)?;
                    self.check_cross_volume_move(actor, &plan)?;
                    let held_parent =
                        self.open_directory(actor, &plan.source_root, &plan.source_parent)?;
                    let name = OsString::from_wide(
                        &plan
                            .source
                            .path
                            .last()
                            .ok_or(FileError::StorageIntegrity)?
                            .name,
                    );
                    let held_source = held_parent.reopen_move_file_source(
                        &name,
                        plan.metadata.native(),
                        plan.metadata.total_bytes,
                    )?;
                    let destination =
                        self.open_directory(actor, &plan.destination_root, &plan.parent)?;
                    Self::assert_public_name(
                        &self.private_exclusions()?,
                        destination.snapshot()?.into(),
                        &plan.name.encode_utf16().collect::<Vec<_>>(),
                    )?;
                    match destination
                        .metadata_batch(&[OsString::from(&plan.name)])?
                        .pop()
                        .ok_or(FileError::StorageIntegrity)?
                    {
                        Err(yichen_file_native::NativeError::NotFound) => {}
                        Err(error) => return Err(error.into()),
                        Ok(_) => return Err(FileError::Conflict),
                    }
                    let private = self.open_private(&plan.destination_root)?;
                    self.store.start_cross_volume_phase(
                        admitted,
                        &plan,
                        0,
                        &serde_json::json!({"stage_create":true}),
                    )?;
                    let file = match private.create_staging(&plan.stage_name) {
                        Ok(file) => file,
                        Err(error) => {
                            if let Some(refused) = native_refusal(error) {
                                self.store
                                    .refuse_cross_volume_phase(admitted, &plan, 0, refused)?;
                                return Err(refused);
                            }
                            return Err(FileError::EffectUncertain);
                        }
                    };
                    let original: StoredSnapshot = file
                        .snapshot()
                        .map_err(|_| FileError::EffectUncertain)?
                        .into();
                    let prepared = private
                        .prepare_move_file_stage(
                            OsStr::new(&plan.stage_name),
                            file,
                            original.into(),
                            plan.metadata.native(),
                            plan.metadata.total_bytes,
                        )
                        .map_err(|_| FileError::EffectUncertain)?;
                    let actual: StoredSnapshot = prepared
                        .snapshot()
                        .map_err(|_| FileError::EffectUncertain)?
                        .into();
                    let receipt = LocalFileEffectReceipt {
                        operation_id: plan.operation_id.clone(),
                        state: LocalFileEffectState::Prepared,
                        accepted_sequence: admitted.accepted_sequence,
                        failure: None,
                        entry: None,
                        recycle_id: None,
                    };
                    PostgresLocalFileStore::finish_cross_volume_preparation(
                        tx, admitted, &plan, original, actual, &receipt, now,
                    )?;
                    stage = Some(prepared);
                    source = Some(Arc::new(Mutex::new(Some(held_source))));
                    Ok(receipt)
                })
            })
        })?;
        let stage = stage.ok_or(FileError::EffectUncertain)?;
        let source = source.ok_or(FileError::EffectUncertain)?;
        let descriptor = plan.descriptor.clone();
        let staging_id = plan.staging_id.clone();
        Ok(LocalFileMovePreparation {
            effect,
            descriptor,
            staging_id,
            source: LocalFileMoveTransferSource::File(FileMoveTransferSource {
                manager: self.clone(),
                actor: actor.clone(),
                plan: plan.clone(),
                source: source.clone(),
            }),
            sink: LocalFileMoveTransferSink::File(FileMoveTransferSink {
                manager: self.clone(),
                actor: actor.clone(),
                plan,
                source,
                stage: Some(stage),
                ready: None,
                verification: StageReadVerification::default(),
            }),
        })
    }
}
