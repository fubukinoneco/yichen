//! One canonical aggregate copy and a whole-source retirement. Tree inventory
//! belongs only to this explicit Move, never ordinary browse or a cache.
use super::*;
use serde_json::{json, Value};
use std::collections::VecDeque;
use yichen_file_native::MoveDirectoryMetadata;

mod cache;
mod commit;
mod manifest;
mod preparation;
mod scope;
mod settlement;
mod storage;
mod transfer;
pub(super) use cache::cache_entries;
#[cfg(test)]
mod tests;
pub(super) use transfer::{
    authorize, is_operation, known_failure, preparation, qualify_resume, receipt, result, resume,
    settle, validate_task,
};

pub(super) fn destination_root(plan: &DirectoryMovePlan) -> &RootBinding {
    &plan.destination_root
}

pub(super) fn check_bound_identity(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    plan: &DirectoryMovePlan,
    descriptor: &UnifiedTransferDescriptor,
    context: &AuthenticatedTransferContext,
) -> Result<(), FileError> {
    manager.check_tree_identity(actor, plan, descriptor, context)
}
pub(super) fn authorize_bound(
    manager: &LocalFileManager,
    actor: &TrustedFileActor,
    plan: &DirectoryMovePlan,
    descriptor: &UnifiedTransferDescriptor,
    context: &AuthenticatedTransferContext,
    task: Option<&yichen_transfer::CanonicalTransferTask>,
    point: AuthorizationPoint,
) -> Result<(), FileError> {
    manager.check_tree_identity(actor, plan, descriptor, context)?;
    if let Some(task) = task {
        authorization::check_task(
            actor,
            context,
            task,
            &plan.descriptor,
            &plan.request_digest,
            &plan.staging_id,
        )?;
    } else if point != AuthorizationPoint::Enqueue {
        return Err(FileError::StorageIntegrity);
    }
    if point != AuthorizationPoint::RecoverReceipt {
        manager.check_tree_current(actor, plan, true)?;
    }
    Ok(())
}

pub(super) fn verify_prepared(
    store: &PostgresLocalFileStore,
    intent: &StoredIntent,
) -> Result<(), FileError> {
    let (_, plan) = store.tree_move_plan(&intent.actor_binding, &intent.operation_id)?;
    let receipt = intent.receipt.as_ref().ok_or(FileError::EffectUncertain)?;
    if intent.state != LocalFileEffectState::Prepared
        || receipt.state != intent.state
        || receipt.operation_id != intent.operation_id
        || receipt.accepted_sequence != intent.accepted_sequence
        || receipt.failure.is_some()
        || receipt.entry.is_some()
        || receipt.recycle_id.is_some()
        || Some(store.tree_prepared_link(&plan)?) != intent.accepted_sequence
    {
        return Err(FileError::StorageIntegrity);
    }
    Ok(())
}
pub(super) fn verify_recycle_owner(
    value: Value,
    actor: &str,
    operation: &str,
    payload: &Value,
    source: &BoundEntry,
    recycle_id: &str,
) -> Result<(), FileError> {
    let plan: DirectoryMovePlan =
        serde_json::from_value(value).map_err(|_| FileError::StorageIntegrity)?;
    plan.validate()?;
    let ordinal = plan.role("source", 0)?;
    if plan.actor_binding != actor
        || plan.phases[ordinal].operation != operation
        || plan.recycle_id != recycle_id
        || source.root_id != plan.source.root_id
        || source.generation != plan.source.generation
        || source.path != plan.source.path
        || source.snapshot.identity != plan.source.snapshot.identity
        || source.snapshot.creation_time != plan.source.snapshot.creation_time
        || !source.snapshot.directory
        || payload["action"] != json!(ServerFileAction::MoveRename)
        || payload["move_operation"] != plan.operation_id
        || payload["move_manifest_digest"] != plan.digest()?
        || payload["move_phase"] != ordinal
        || payload["source"] != json!(source)
    {
        return Err(FileError::StorageIntegrity);
    }
    Ok(())
}

const TREE_LIMIT: usize = 2048;
const TREE_DEPTH: usize = 64;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectoryMetadata {
    source: StoredSnapshot,
    last_access_time: i64,
    extended_attributes: Vec<StoredMoveEa>,
}
impl From<MoveDirectoryMetadata> for DirectoryMetadata {
    fn from(value: MoveDirectoryMetadata) -> Self {
        Self {
            source: value.source.into(),
            last_access_time: value.last_access_time,
            extended_attributes: value
                .extended_attributes
                .into_iter()
                .map(|ea| StoredMoveEa {
                    flags: ea.flags,
                    name: ea.name,
                    value: ea.value,
                })
                .collect(),
        }
    }
}
impl DirectoryMetadata {
    fn native(&self) -> MoveDirectoryMetadata {
        MoveDirectoryMetadata {
            source: self.source.into(),
            last_access_time: self.last_access_time,
            extended_attributes: self
                .extended_attributes
                .iter()
                .map(|ea| MoveFileExtendedAttribute {
                    flags: ea.flags,
                    name: ea.name.clone(),
                    value: ea.value.clone(),
                })
                .collect(),
        }
    }
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TreeNode {
    relative: Vec<Vec<u16>>,
    directory: Option<DirectoryMetadata>,
    file: Option<StoredMoveMetadata>,
    offset: u64,
}
impl TreeNode {
    fn snapshot(&self) -> Result<StoredSnapshot, FileError> {
        match (&self.directory, &self.file) {
            (Some(dir), None) => Ok(dir.source),
            (None, Some(file)) => Ok(file.source),
            _ => Err(FileError::StorageIntegrity),
        }
    }
    fn length(&self) -> u64 {
        self.file.as_ref().map_or(0, |file| file.total_bytes)
    }
}
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TreePhase {
    role: String,
    node: usize,
    operation: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::domain) struct DirectoryMovePlan {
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
    nodes: Vec<TreeNode>,
    descriptor: UnifiedTransferDescriptor,
    staging_id: String,
    stage_name: String,
    recycle_id: String,
    phases: Vec<TreePhase>,
    #[serde(skip)]
    digest_cache: Arc<std::sync::OnceLock<String>>,
}
impl PartialEq for DirectoryMovePlan {
    fn eq(&self, other: &Self) -> bool {
        match (serde_json::to_value(self), serde_json::to_value(other)) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
    }
}
impl Eq for DirectoryMovePlan {}
pub struct DirectoryMoveSource {
    manager: Arc<LocalFileManager>,
    actor: TrustedFileActor,
    plan: DirectoryMovePlan,
    current: scope::TreeCurrent,
}
pub struct DirectoryMoveSink {
    manager: Arc<LocalFileManager>,
    actor: TrustedFileActor,
    plan: DirectoryMovePlan,
    current: scope::TreeCurrent,
    verification: StageReadVerification,
}

impl TransferSource for LocalFileMoveTransferSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        match self {
            Self::File(v) => v.describe(),
            Self::Directory(v) => v.describe(),
        }
    }
    fn read_chunk(
        &mut self,
        object: &TransferObjectRef,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        match self {
            Self::File(v) => v.read_chunk(object, offset, length),
            Self::Directory(v) => v.read_chunk(object, offset, length),
        }
    }
}
impl TransferSink for LocalFileMoveTransferSink {
    fn expected_storage_owner(
        &self,
        d: &UnifiedTransferDescriptor,
        c: &AuthenticatedTransferContext,
    ) -> Result<String, CoreError> {
        match self {
            Self::File(v) => v.expected_storage_owner(d, c),
            Self::Directory(v) => v.expected_storage_owner(d, c),
        }
    }
    fn qualify_current_write(
        &self,
        d: &UnifiedTransferDescriptor,
        id: &str,
        c: &AuthenticatedTransferContext,
    ) -> Result<(), CoreError> {
        match self {
            Self::File(v) => v.qualify_current_write(d, id, c),
            Self::Directory(v) => v.qualify_current_write(d, id, c),
        }
    }
    fn qualify_resume(
        &self,
        d: &UnifiedTransferDescriptor,
        id: &str,
        c: &AuthenticatedTransferContext,
    ) -> Result<(), CoreError> {
        match self {
            Self::File(v) => v.qualify_resume(d, id, c),
            Self::Directory(v) => v.qualify_resume(d, id, c),
        }
    }
    fn write_chunk(
        &mut self,
        d: &UnifiedTransferDescriptor,
        id: &str,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        match self {
            Self::File(v) => v.write_chunk(d, id, offset, bytes),
            Self::Directory(v) => v.write_chunk(d, id, offset, bytes),
        }
    }
    fn read_chunk(
        &mut self,
        d: &UnifiedTransferDescriptor,
        id: &str,
        offset: u64,
        len: u32,
    ) -> Result<Vec<u8>, CoreError> {
        match self {
            Self::File(v) => v.read_chunk(d, id, offset, len),
            Self::Directory(v) => v.read_chunk(d, id, offset, len),
        }
    }
    fn read_resume_chunk(
        &mut self,
        d: &UnifiedTransferDescriptor,
        id: &str,
        offset: u64,
        len: u32,
    ) -> Result<Vec<u8>, CoreError> {
        match self {
            Self::File(v) => v.read_resume_chunk(d, id, offset, len),
            Self::Directory(v) => v.read_resume_chunk(d, id, offset, len),
        }
    }
    fn commit(
        &mut self,
        r: CommitRequest<'_>,
        c: &AuthenticatedTransferContext,
        g: &dyn AuthorizationGuard,
    ) -> Result<TransferCommitReceipt, CoreError> {
        match self {
            Self::File(v) => v.commit(r, c, g),
            Self::Directory(v) => v.commit(r, c, g),
        }
    }
    fn lookup_receipt(
        &mut self,
        d: &UnifiedTransferDescriptor,
        c: &AuthenticatedTransferContext,
    ) -> Result<Option<TransferCommitReceipt>, CoreError> {
        match self {
            Self::File(v) => v.lookup_receipt(d, c),
            Self::Directory(v) => v.lookup_receipt(d, c),
        }
    }
}
