//! Retire only exact unpublished cache from a stopped original LocalCopy.
//! The original staging lifecycle, manifest items and finite FIFO are reused;
//! the public source/recycle/destination never enter this cleanup plan.
use super::*;
use crate::storage::{db, operation_namespace_lock};
use serde_json::json;
use yichen_file_native::{NativePurgeEntry, NativePurgeRemoval};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CacheEntry {
    pub name: String,
    pub root: StoredSnapshot,
    pub relative: Vec<CachePart>,
    pub operation: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CachePart {
    pub name: Vec<u16>,
    pub snapshot: StoredSnapshot,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CacheRetirement {
    version: u8,
    kind: String,
    actor: String,
    operation: String,
    original_operation: String,
    staging: String,
    staging_operation: String,
    manifest_digest: String,
    root: RootBinding,
    descriptor: UnifiedTransferDescriptor,
    context: AuthenticatedTransferContext,
    entries: Vec<CacheEntry>,
}
impl CacheRetirement {
    fn payload(&self) -> Value {
        json!({"receiver_retirement":self})
    }
    fn digest(&self) -> Result<String, FileError> {
        Ok(hex(&Sha256::digest(
            serde_json::to_vec(&self.payload()).map_err(|_| FileError::StorageIntegrity)?,
        )))
    }
    fn intent(&self) -> Result<StoredIntent, FileError> {
        Ok(StoredIntent {
            actor_binding: self.actor.clone(),
            operation_id: self.operation.clone(),
            request_digest: self.digest()?,
            payload: self.payload(),
            state: LocalFileEffectState::Prepared,
            receipt: None,
            accepted_sequence: None,
        })
    }
    fn child(&self, index: usize) -> Result<StoredIntent, FileError> {
        let payload = json!({"move_cache_retirement":self.operation,"manifest_digest":self.digest()?,"entry":index});
        Ok(StoredIntent {
            actor_binding: self.actor.clone(),
            operation_id: self.entries[index].operation.clone(),
            request_digest: hex(&Sha256::digest(
                serde_json::to_vec(&payload).map_err(|_| FileError::StorageIntegrity)?,
            )),
            payload,
            state: LocalFileEffectState::Prepared,
            receipt: None,
            accepted_sequence: None,
        })
    }
    fn validate(&self) -> Result<(), FileError> {
        validate_operation(&self.original_operation)?;
        validate_operation(&self.operation)?;
        validate_transfer_sha256(&self.manifest_digest).map_err(|_| FileError::StorageIntegrity)?;
        self.context
            .validate()
            .map_err(|_| FileError::StorageIntegrity)?;
        self.descriptor
            .validate()
            .map_err(|_| FileError::StorageIntegrity)?;
        if self.version != 1
            || self.kind != "cross_volume_move_staging_retirement"
            || self.actor.is_empty()
            || self.entries.is_empty()
            || self.root.network
            || self.root.private_control.is_none()
            || self.descriptor.identity.idempotency_key != self.original_operation
            || self.descriptor.direction != TransferDirection::LocalCopy
            || self.context.source_id != self.descriptor.identity.source_id
        {
            return Err(FileError::StorageIntegrity);
        }
        for (index, entry) in self.entries.iter().enumerate() {
            validate_new_name(&entry.name)?;
            let stage = format!("stage-{}", self.staging);
            let original_name = entry.name == stage
                || entry
                    .name
                    .strip_prefix(&format!("{stage}-f-"))
                    .and_then(|ordinal| ordinal.parse::<usize>().ok())
                    .is_some_and(|ordinal| ordinal < 2048);
            if !original_name
                || entry.root.creation_time <= 0
                || entry.root.identity.volume() != self.root.identity.volume()
                || entry.relative.len() > 64
                || entry.operation
                    != phase_operation(
                        &self.actor,
                        &self.original_operation,
                        &self.manifest_digest,
                        &format!("cache.{index}"),
                    )?
            {
                return Err(FileError::StorageIntegrity);
            }
            for part in &entry.relative {
                validate_new_name(
                    &String::from_utf16(&part.name).map_err(|_| FileError::StorageIntegrity)?,
                )?;
                if part.snapshot.creation_time <= 0
                    || part.snapshot.identity.volume() != self.root.identity.volume()
                {
                    return Err(FileError::StorageIntegrity);
                }
            }
        }
        Ok(())
    }
}

pub(super) fn owned_file(
    manager: &LocalFileManager,
    root: &RootBinding,
    name: &str,
    known: StoredSnapshot,
    max: u64,
) -> Result<CacheEntry, FileError> {
    let held = manager.open_private(root)?.open_owned_staging(
        OsStr::new(name),
        known.identity.into(),
        known.creation_time,
        max,
    )?;
    let actual: StoredSnapshot = held.snapshot()?.into();
    Ok(CacheEntry {
        name: name.into(),
        root: actual,
        relative: Vec::new(),
        operation: String::new(),
    })
}

mod dispatch;
mod journal;
mod submission;
