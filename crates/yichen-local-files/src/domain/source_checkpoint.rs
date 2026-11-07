use super::*;
use crate::native_source_preparation::{SourcePreparationKind, StoredNativeSourcePreparation};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PublishedSourceProof {
    version: u8,
    host: LocalFileHostBinding,
    actor_binding: String,
    root: RootBinding,
    entry: BoundEntry,
    descriptor: UnifiedTransferDescriptor,
    request_sha256: String,
}

/// An already-qualified task's immutable source facts. It contains no native
/// capability and deliberately has no public serialization or field constructor.
/// It is not authority to bypass current A1, source/device or entity checks.
#[derive(Clone)]
pub struct LocalFileTransferSourceCheckpoint {
    proof: PublishedSourceProof,
}
impl LocalFileTransferSourceCheckpoint {
    pub fn descriptor(&self) -> &UnifiedTransferDescriptor {
        &self.proof.descriptor
    }
    pub fn request_sha256(&self) -> &str {
        &self.proof.request_sha256
    }
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn digest(proof: &PublishedSourceProof) -> Result<String, FileError> {
    Ok(hex(&Sha256::digest(
        serde_json::to_vec(proof).map_err(|_| FileError::StorageIntegrity)?,
    )))
}
fn decode(record: &StoredNativeSourcePreparation) -> Result<PublishedSourceProof, FileError> {
    let proof: PublishedSourceProof =
        serde_json::from_value(record.proof.clone()).map_err(|_| FileError::StorageIntegrity)?;
    let descriptor = &proof.descriptor;
    proof
        .host
        .validate()
        .map_err(|_| FileError::StorageIntegrity)?;
    descriptor
        .validate()
        .map_err(|_| FileError::StorageIntegrity)?;
    validate_root_continuity(&proof.root)?;
    if record.kind != SourcePreparationKind::PublishedBoundSource
        || proof.version != 1
        || !valid_digest(&proof.actor_binding)
        || !valid_digest(&proof.request_sha256)
        || descriptor.direction != TransferDirection::Download
        || descriptor.source.domain != "system.local_file_manager"
        || descriptor.source.binding_generation != proof.root.security_generation
        || descriptor.source.version != object_revision(proof.entry.snapshot)
        || descriptor.total_bytes != proof.entry.snapshot.length
        || proof.entry.snapshot.directory
        || proof.entry.snapshot.creation_time <= 0
        || proof.entry.root_id != proof.root.root_id
        || proof.entry.generation != proof.root.security_generation
        || proof.entry.path.last().is_none_or(|part| {
            part.identity != proof.entry.snapshot.identity
                || part.creation_time != Some(proof.entry.snapshot.creation_time)
        })
        || digest(&proof)? != record.selection_digest
    {
        return Err(FileError::StorageIntegrity);
    }
    Ok(proof)
}

pub(super) fn check_personal_receiver_source(record: &StoredNativeSourcePreparation,
    owner: &TrustedFileActor, operation: &str, source: &DownloadPreparationSource,
    descriptor: &UnifiedTransferDescriptor) -> Result<(), FileError> {
    let proof = decode(record)?;
    let TrustedFileActor::LocalOwner { owner_id, personal_workspace_id, .. } = owner else {
        return Err(FileError::Denied);
    };
    source.check_owner(owner)?;
    source.check_object(descriptor)?;
    if proof.actor_binding != owner.task_owner() || proof.host.owner_person_id != *owner_id
        || proof.host.personal_workspace_id != *personal_workspace_id
        || proof.descriptor != *descriptor || descriptor.identity.idempotency_key != operation {
        return Err(FileError::Conflict);
    }
    Ok(())
}

impl LocalFileManager {
    fn check_published_checkpoint_actor(
        &self,
        actor: &TrustedFileActor,
        context: &AuthenticatedTransferContext,
        proof: &PublishedSourceProof,
    ) -> Result<(), FileError> {
        context.validate().map_err(|_| FileError::InvalidRequest)?;
        self.check_transfer_context(actor, context)?;
        if actor.task_owner() != proof.actor_binding
            || context.source_id != proof.descriptor.identity.source_id
            || !self.host.same_storage_owner(&proof.host)
        {
            return Err(FileError::Denied);
        }
        Ok(())
    }

    fn qualify_published_checkpoint(
        &self,
        actor: &TrustedFileActor,
        context: &AuthenticatedTransferContext,
        proof: &PublishedSourceProof,
    ) -> Result<RootBinding, FileError> {
        self.check_published_checkpoint_actor(actor, context, proof)?;
        let root = self.root(&proof.root.root_id)?;
        if root.security_generation != proof.root.security_generation
            || root.identity != proof.root.identity
        {
            return Err(FileError::StaleReference);
        }
        self.check_published(actor, &root)?;
        publications::check_root_publication(actor, &root, &proof.entry)?;
        self.check_directory_path_bindings(actor, &proof.entry)?;
        self.authorization.authorize(
            actor,
            &self.target(&root, &proof.entry),
            ServerFileAction::Download,
        )?;
        Ok(root)
    }

    /// Native-host lookup after the original canonical task/operation query.
    /// The descriptor/fingerprint are immutable; this does not accept a task.
    pub fn lookup_published_source_checkpoint(
        &self,
        actor: &TrustedFileActor,
        context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor,
        request_sha256: &str,
    ) -> Result<LocalFileTransferSourceCheckpoint, FileError> {
        descriptor
            .validate()
            .map_err(|_| FileError::InvalidRequest)?;
        let checkpoint = self.lookup_published_source_preparation(actor, context,
            &descriptor.identity, request_sha256)?;
        if checkpoint.proof.descriptor != *descriptor { return Err(FileError::Conflict); }
        Ok(checkpoint)
    }

    /// Original claim recovery before canonical creation supplies no sink
    /// descriptor. Read the already-frozen proof, never rederive it from a ref.
    pub fn lookup_published_source_preparation(&self, actor: &TrustedFileActor,
        context: &AuthenticatedTransferContext, identity: &UnifiedTransferIdentity,
        request_sha256: &str) -> Result<LocalFileTransferSourceCheckpoint, FileError> {
        let proof = self.read_published_source_proof(actor, context, identity, request_sha256)?;
        self.qualify_published_checkpoint(actor, context, &proof)?;
        Ok(LocalFileTransferSourceCheckpoint { proof })
    }

    /// Read immutable original-operation facts for the native recovery scan.
    /// No byte/effect authority is supplied: reopen still requalifies A1, root,
    /// provider and held entity, including a source changed since acceptance.
    pub fn lookup_published_source_checkpoint_facts(&self, actor: &TrustedFileActor,
        context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        request_sha256: &str) -> Result<LocalFileTransferSourceCheckpoint, FileError> {
        descriptor.validate().map_err(|_| FileError::InvalidRequest)?;
        let proof = self.read_published_source_proof(actor, context, &descriptor.identity, request_sha256)?;
        if proof.descriptor != *descriptor { return Err(FileError::Conflict); }
        Ok(LocalFileTransferSourceCheckpoint { proof })
    }

    fn read_published_source_proof(&self, actor: &TrustedFileActor,
        context: &AuthenticatedTransferContext, identity: &UnifiedTransferIdentity,
        request_sha256: &str) -> Result<PublishedSourceProof, FileError> {
        context.validate().map_err(|_| FileError::InvalidRequest)?;
        identity.validate().map_err(|_| FileError::InvalidRequest)?;
        self.check_transfer_context(actor, context)?;
        if !valid_digest(request_sha256) {
            return Err(FileError::InvalidRequest);
        }
        let record = self
            .store
            .native_source_preparation(&actor.task_owner(), &identity.idempotency_key)?
            .ok_or(FileError::NotFound)?;
        let proof = decode(&record)?;
        if proof.descriptor.identity != *identity || proof.request_sha256 != request_sha256 {
            return Err(FileError::Conflict);
        }
        self.check_published_checkpoint_actor(actor, context, &proof)?;
        Ok(proof)
    }

    /// A new session may requalify the same original actor/device, never replace its
    /// object or rely on an old RAM reference. The route is strictly reopened.
    pub fn reopen_published_file_source(
        self: &Arc<Self>,
        actor: &TrustedFileActor,
        context: &AuthenticatedTransferContext,
        checkpoint: &LocalFileTransferSourceCheckpoint,
        limits: FileTransferLimits,
        _now: u64,
    ) -> Result<LocalFileTransferSource, FileError> {
        let stored = self.lookup_published_source_checkpoint(
            actor,
            context,
            &checkpoint.proof.descriptor,
            &checkpoint.proof.request_sha256,
        )?;
        if digest(&stored.proof)? != digest(&checkpoint.proof)? {
            return Err(FileError::Conflict);
        }
        let proof = stored.proof;
        if limits.max_chunk_bytes == 0
            || limits.max_chunk_bytes > TRANSFER_CHUNK_BYTES
            || proof.entry.snapshot.length > limits.max_object_bytes
        {
            return Err(FileError::LimitExceeded);
        }
        let root = self.qualify_published_checkpoint(actor, context, &proof)?;
        let file = self.open_file(actor, &root, &proof.entry, false)?;
        self.check_public_held_entity(actor, &root, &proof.entry, file.snapshot()?.into())?;
        self.qualify_published_checkpoint(actor, context, &proof)?;
        Ok(LocalFileTransferSource {
            manager: self.clone(),
            actor: actor.clone(),
            location: SourceLocation::BoundRoot {
                root: proof.root,
                entry: proof.entry,
            },
            file,
            object: proof.descriptor.source,
            max_chunk_bytes: limits.max_chunk_bytes,
            selection_operation: None,
            selection_ancestors: None,
        })
    }
}

impl LocalFileTransferSource {
    /// Persist this actual held, A1-qualified source before canonical Enqueue.
    /// File-proof persistence is not canonical acceptance or a file-effect turn.
    /// The returned checkpoint can survive cap Drop; late resumes still qualify.
    pub fn register_published_source_checkpoint(
        &self,
        context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor,
        request_sha256: &str,
        now: u64,
    ) -> Result<LocalFileTransferSourceCheckpoint, FileError> {
        let (bound_root, entry) = self.location.bound()?;
        context.validate().map_err(|_| FileError::InvalidRequest)?;
        self.manager.check_transfer_context(&self.actor, context)?;
        descriptor
            .validate()
            .map_err(|_| FileError::InvalidRequest)?;
        if !valid_digest(request_sha256) {
            return Err(FileError::InvalidRequest);
        }
        if descriptor.direction != TransferDirection::Download
            || descriptor.identity.source_id != context.source_id
            || descriptor.source != self.object
            || descriptor.total_bytes != entry.snapshot.length
            || descriptor.chunk_bytes > self.max_chunk_bytes
        {
            return Err(FileError::Conflict);
        }
        let proof = PublishedSourceProof {
            version: 1,
            host: self.manager.host.clone(),
            actor_binding: self.actor.task_owner(),
            root: bound_root.clone(),
            entry: entry.clone(),
            descriptor: descriptor.clone(),
            request_sha256: request_sha256.into(),
        };
        let root = self
            .manager
            .qualify_published_checkpoint(&self.actor, context, &proof)?;
        let target = self.manager.target(&root, entry);
        let stamp = self.manager.authorization.authorize(
            &self.actor,
            &target,
            ServerFileAction::Download,
        )?;
        self.manager.check_public_held_entity(
            &self.actor,
            &root,
            entry,
            self.file.snapshot()?.into(),
        )?;
        if StoredSnapshot::from(self.file.snapshot()?) != entry.snapshot {
            return Err(FileError::Conflict);
        }
        let value = serde_json::to_value(&proof).map_err(|_| FileError::StorageIntegrity)?;
        if serde_json::to_vec(&value)
            .map_err(|_| FileError::StorageIntegrity)?
            .len()
            > selected_source::SOURCE_PROOF_BYTES
        {
            return Err(FileError::LimitExceeded);
        }
        let record = self.manager.store.save_native_source_preparation(
            &proof.actor_binding,
            &descriptor.identity.idempotency_key,
            SourcePreparationKind::PublishedBoundSource,
            &digest(&proof)?,
            &value,
            now,
        )?;
        let saved = decode(&record)?;
        self.manager
            .qualify_published_checkpoint(&self.actor, context, &saved)?;
        self.manager.check_public_held_entity(
            &self.actor,
            &root,
            entry,
            self.file.snapshot()?.into(),
        )?;
        if StoredSnapshot::from(self.file.snapshot()?) != entry.snapshot
            || self.manager.authorization.authorize(
                &self.actor,
                &target,
                ServerFileAction::Download,
            )? != stamp
        {
            return Err(FileError::StaleReference);
        }
        Ok(LocalFileTransferSourceCheckpoint { proof: saved })
    }
}
