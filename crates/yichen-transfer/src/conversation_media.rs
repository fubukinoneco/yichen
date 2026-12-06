//! Immutable conversation-owned bytes. This is a staging/blob domain, not a
//! transfer journal or an authorization source. Callers fence every operation
//! with the current native conversation authority and the canonical task.
use std::fs::{self, File, OpenOptions};
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use image::{AnimationDecoder, ImageDecoder, ImageFormat};
use serde::{Deserialize, Serialize};
use yichen_contracts::{
    ConversationFileRefV1, ConversationMediaRefV1, ConversationMediaTransferBindingV1,
    ConversationTransferBlobRef, TransferActor,
    UnifiedTransferDescriptor,
};

use crate::core::CoreError;
use crate::integrity::sha256;

#[path="conversation_media_cache.rs"]
mod cache;

const MAX_MANIFEST_BYTES: u64 = 16_384;
const MAX_FRAME_PIXELS: u64 = 64 * 1024 * 1024;
const MAX_ANIMATION_FRAMES: u32 = 1_024;
const MAX_DECODED_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UploadManifest {
    version: u16,
    scope_id: String,
    actor_id: String,
    transfer_actor: TransferActor,
    binding: ConversationMediaTransferBindingV1,
    descriptor: UnifiedTransferDescriptor,
    staging_id: String,
}

/// Native-only handle; replay facts are checked against the persisted manifest.
#[derive(Clone)]
pub struct ConversationMediaUploadStage {
    namespace: String,
    key: String,
    manifest: UploadManifest,
}

#[derive(Clone)]
pub struct ConversationMediaSnapshotStore {
    root: PathBuf,
    receiver_cache_retention_ms: u64,
}

/// A checked native blob reference, never constructed from public wire data.
#[derive(Clone)]
pub struct VerifiedConversationMediaSnapshot {
    store: ConversationMediaSnapshotStore,
    scope_id: String,
    media: ConversationMediaRefV1,
    receiver_cache_pin:Option<Arc<cache::ReceiverCachePin>>,
}
impl VerifiedConversationMediaSnapshot {
    pub(crate) fn namespace(&self) -> &str {
        &self.scope_id
    }
    pub fn media_ref(&self) -> &ConversationMediaRefV1 {
        &self.media
    }
    pub fn read(&self, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        self.store
            .read_snapshot(&self.scope_id, &self.media, offset, length)
    }
}

/// A checked opaque file snapshot. It has no image decoding or preview grant.
#[derive(Clone)]
pub struct VerifiedConversationFileSnapshot {
    store: ConversationMediaSnapshotStore,
    scope_id: String,
    file: ConversationFileRefV1,
    receiver_cache_pin:Option<Arc<cache::ReceiverCachePin>>,
}
impl VerifiedConversationFileSnapshot {
    pub fn file_ref(&self) -> &ConversationFileRefV1 {
        &self.file
    }
    pub fn read(&self, offset: u64, length: u32) -> Result<Vec<u8>, CoreError> {
        self.store.read_file_snapshot(&self.scope_id, &self.file, offset, length)
    }
}

impl ConversationMediaSnapshotStore {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, CoreError> {
        Self::new_with_receiver_cache_retention(root, super::conversation::DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS)
    }

    /// Configures disposable completed receiver bytes, never task/ticket expiry.
    /// Existing cache markers keep their previously recorded deadline.
    pub fn new_with_receiver_cache_retention(root: impl Into<PathBuf>, receiver_cache_retention_ms: u64) -> Result<Self, CoreError> {
        let root = root.into();
        if !root.is_absolute() || receiver_cache_retention_ms == 0 {
            return Err(CoreError::InvalidContract);
        }
        ensure_directory(&root)?;
        let root = root.canonicalize().map_err(storage)?;
        Ok(Self { root, receiver_cache_retention_ms })
    }

    pub fn prepare_upload(
        &self,
        scope_id: &str,
        actor_id: &str,
        binding: &ConversationMediaTransferBindingV1,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        actor: &TransferActor,
    ) -> Result<ConversationMediaUploadStage, CoreError> {
        let stage = self.bind_upload(scope_id, actor_id, binding, descriptor, staging_id, actor)?;
        let directory = self.stage_directory(&stage);
        ensure_directory(&directory)?;
        self.check_owned_directory(&directory)?;
        write_identical(&directory.join("manifest.json"), &encoded(&stage.manifest)?)?;
        self.check_stage(&stage)?;
        Ok(stage)
    }

    /// Pure immutable binding for receipt recovery; does not reopen staging.
    pub fn bind_upload(
        &self,
        scope_id: &str,
        actor_id: &str,
        binding: &ConversationMediaTransferBindingV1,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        actor: &TransferActor,
    ) -> Result<ConversationMediaUploadStage, CoreError> {
        if !binding.is_upload() {
            return Err(CoreError::InvalidContract);
        }
        self.bind_stage(scope_id, actor_id, binding, descriptor, staging_id, actor)
    }

    pub fn prepare_receiver(
        &self,
        scope_id: &str,
        actor_id: &str,
        binding: &ConversationMediaTransferBindingV1,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        actor: &TransferActor,
    ) -> Result<ConversationMediaUploadStage, CoreError> {
        if binding.is_upload() {
            return Err(CoreError::InvalidContract);
        }
        let stage = self.bind_stage(scope_id, actor_id, binding, descriptor, staging_id, actor)?;
        let directory = self.stage_directory(&stage);
        let fresh_stage=!directory.exists();
        ensure_directory(&directory)?;
        self.check_owned_directory(&directory)?;
        write_identical(&directory.join("manifest.json"), &encoded(&stage.manifest)?)?;
        self.check_stage(&stage)?;
        if fresh_stage {self.prepare_receiver_cache_candidate(&stage)?;}
        Ok(stage)
    }

    fn bind_stage(
        &self,
        scope_id: &str,
        actor_id: &str,
        binding: &ConversationMediaTransferBindingV1,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        actor: &TransferActor,
    ) -> Result<ConversationMediaUploadStage, CoreError> {
        validate_native_key(scope_id)?;
        validate_native_key(actor_id)?;
        validate_native_key(staging_id)?;
        binding
            .validate_task(descriptor, actor)
            .map_err(|_| CoreError::InvalidContract)?;
        let manifest = UploadManifest {
            version: 1,
            scope_id: scope_id.into(),
            actor_id: actor_id.into(),
            transfer_actor: actor.clone(),
            binding: binding.clone(),
            descriptor: descriptor.clone(),
            staging_id: staging_id.into(),
        };
        let namespace = sha256(scope_id.as_bytes());
        let key = stage_key(&descriptor.identity, staging_id)?;
        let stage = ConversationMediaUploadStage {
            namespace,
            key,
            manifest,
        };
        Ok(stage)
    }

    pub fn record_receiver_chunk(
        &self,
        stage: &ConversationMediaUploadStage,
        chunk: &yichen_contracts::VerifiedTransferChunk,
    ) -> Result<(), CoreError> {
        self.check_stage(stage)?;
        if stage.manifest.descriptor.chunk_length(chunk.offset).ok() != Some(chunk.length)
            || chunk.sha256.len() != 64
            || !chunk
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(CoreError::InvalidContract);
        }
        write_identical(
            &self
                .stage_directory(stage)
                .join(format!("verified-{}.json", chunk.offset)),
            &encoded(chunk)?,
        )
    }
    pub fn receiver_chunks(
        &self,
        stage: &ConversationMediaUploadStage,
    ) -> Result<Vec<yichen_contracts::VerifiedTransferChunk>, CoreError> {
        self.check_stage(stage)?;
        let mut chunks = Vec::new();
        let mut offset = 0;
        while offset < stage.manifest.descriptor.total_bytes {
            let path = self
                .stage_directory(stage)
                .join(format!("verified-{offset}.json"));
            match fs::symlink_metadata(&path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(storage(error)),
                Ok(_) => {
                    let chunk: yichen_contracts::VerifiedTransferChunk = read_manifest(&path)?;
                    if chunk.offset != offset
                        || stage.manifest.descriptor.chunk_length(offset).ok() != Some(chunk.length)
                    {
                        return Err(CoreError::Conflict);
                    }
                    chunks.push(chunk);
                }
            }
            offset += u64::from(
                stage
                    .manifest
                    .descriptor
                    .chunk_length(offset)
                    .map_err(|_| CoreError::InvalidContract)?,
            );
        }
        Ok(chunks)
    }

    pub fn write_chunk(
        &self,
        stage: &ConversationMediaUploadStage,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), CoreError> {
        self.check_stage(stage)?;
        let length = stage
            .manifest
            .descriptor
            .chunk_length(offset)
            .map_err(|_| CoreError::InvalidContract)?;
        if bytes.len() != length as usize {
            return Err(CoreError::InvalidContract);
        }
        write_identical(&self.chunk_path(stage, offset), bytes)
    }

    pub fn read_chunk(
        &self,
        stage: &ConversationMediaUploadStage,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.check_stage(stage)?;
        if stage.manifest.descriptor.chunk_length(offset).ok() != Some(length) {
            return Err(CoreError::InvalidContract);
        }
        read_exact_file(&self.chunk_path(stage, offset), u64::from(length))
    }

    /// Called only after the original core has verified every immutable chunk
    /// and its complete SHA256. Only an image runs its bounded decoder, once.
    pub fn commit_upload(
        &self,
        stage: &ConversationMediaUploadStage,
        verified_sha256: &str,
    ) -> Result<(), CoreError> {
        self.check_stage(stage)?;
        let blob = stage.manifest.binding.blob_ref();
        if verified_sha256 != blob.sha256() {
            return Err(CoreError::Integrity);
        }
        let target = self.object_directory(&stage.namespace, blob);
        if target.exists() {
            return self.check_committed(stage);
        }
        let mut bytes = Vec::with_capacity(blob.byte_length() as usize);
        let descriptor = &stage.manifest.descriptor;
        let mut offset = 0;
        while offset < descriptor.total_bytes {
            let length = descriptor
                .chunk_length(offset)
                .map_err(|_| CoreError::InvalidContract)?;
            bytes.extend_from_slice(&self.read_chunk(stage, offset, length)?);
            offset += u64::from(length);
        }
        if let ConversationTransferBlobRef::Image(media) = blob {
            validate_conversation_media_image(media, &bytes)?;
        }
        let parent = target.parent().ok_or(CoreError::StorageUnavailable)?;
        ensure_directory(parent)?;
        self.check_owned_directory(parent)?;
        let pending = parent.join(format!(".{}-{}.pending", blob.id(), stage.key));
        ensure_directory(&pending)?;
        write_identical(&pending.join("content"), &bytes)?;
        write_identical(&pending.join("manifest.json"), &encoded(&stage.manifest)?)?;
        match fs::rename(&pending, &target) {
            Ok(()) => Ok(()),
            Err(_) if target.exists() => self.check_committed(stage),
            Err(error) => Err(storage(error)),
        }
    }

    pub fn check_committed(&self, stage: &ConversationMediaUploadStage) -> Result<(), CoreError> {
        let blob = stage.manifest.binding.blob_ref();
        let target = self.object_directory(&stage.namespace, blob);
        self.check_owned_directory(&target)?;
        let manifest: UploadManifest = read_manifest(&target.join("manifest.json"))?;
        if manifest.binding.blob_ref() != blob {
            return Err(CoreError::Conflict);
        }
        check_regular(&target.join("content"), Some(blob.byte_length()))
    }

    pub fn is_committed(&self, stage: &ConversationMediaUploadStage) -> Result<bool, CoreError> {
        let target = self.object_directory(&stage.namespace, stage.manifest.binding.blob_ref());
        match fs::symlink_metadata(&target) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(storage(error)),
            Ok(_) => {
                self.check_committed(stage)?;
                Ok(true)
            }
        }
    }

    pub fn verify_snapshot(
        &self,
        scope_id: &str,
        media: &ConversationMediaRefV1,
    ) -> Result<(), CoreError> {
        self.snapshot_path(scope_id, media).map(|_| ())
    }

    pub fn verified_snapshot(
        &self,
        scope_id: &str,
        media: &ConversationMediaRefV1,
    ) -> Result<VerifiedConversationMediaSnapshot, CoreError> {
        self.verify_snapshot(scope_id, media)?;
        Ok(VerifiedConversationMediaSnapshot {
            store: self.clone(),
            scope_id: scope_id.into(),
            media: media.clone(),
            receiver_cache_pin:None,
        })
    }

    /// This local path is private to native preview/source adapters. It is not
    /// serialized and does not grant a right to read a conversation message.
    pub fn snapshot_path(
        &self,
        scope_id: &str,
        media: &ConversationMediaRefV1,
    ) -> Result<PathBuf, CoreError> {
        self.blob_snapshot_path(scope_id, ConversationTransferBlobRef::Image(media))
    }

    pub fn verify_file_snapshot(
        &self,
        scope_id: &str,
        file: &ConversationFileRefV1,
    ) -> Result<(), CoreError> {
        self.file_snapshot_path(scope_id, file).map(|_| ())
    }

    pub fn verified_file_snapshot(
        &self,
        scope_id: &str,
        file: &ConversationFileRefV1,
    ) -> Result<VerifiedConversationFileSnapshot, CoreError> {
        self.verify_file_snapshot(scope_id, file)?;
        Ok(VerifiedConversationFileSnapshot {
            store: self.clone(),
            scope_id: scope_id.into(),
            file: file.clone(),
            receiver_cache_pin:None,
        })
    }

    pub fn file_snapshot_path(
        &self,
        scope_id: &str,
        file: &ConversationFileRefV1,
    ) -> Result<PathBuf, CoreError> {
        self.blob_snapshot_path(scope_id, ConversationTransferBlobRef::File(file))
    }

    /// Checks an authorized file source without hashing its content or changing storage.
    pub fn file_snapshot_available(
        &self,
        scope_id: &str,
        file: &ConversationFileRefV1,
    ) -> Result<bool, CoreError> {
        validate_native_key(scope_id)?;
        file.validate().map_err(|_| CoreError::InvalidContract)?;
        let blob = ConversationTransferBlobRef::File(file);
        let target = self.object_directory(&sha256(scope_id.as_bytes()), blob);
        // Shared parent failures are storage failures, not expiry of this file.
        self.check_owned_directory(target.parent().ok_or(CoreError::StorageUnavailable)?)?;
        let metadata = |path: &Path| -> Result<Option<fs::Metadata>, CoreError> {
            match fs::symlink_metadata(path) {
                Ok(value) => Ok(Some(value)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(storage(error)),
            }
        };
        let Some(directory) = metadata(&target)? else {
            return Ok(false);
        };
        if !directory.is_dir() || is_link(&directory) {
            return Err(CoreError::AuthorizationDenied);
        }
        let manifest_path = target.join("manifest.json");
        let Some(manifest_metadata) = metadata(&manifest_path)? else {
            return Ok(false);
        };
        if !manifest_metadata.is_file() || is_link(&manifest_metadata) {
            return Err(CoreError::Integrity);
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1);
        }
        let manifest_file = match options.open(&manifest_path) {
            Ok(value) => value,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(storage(error)),
        };
        if manifest_file.metadata().map_err(storage)?.len() > MAX_MANIFEST_BYTES {
            return Err(CoreError::LimitExceeded);
        }
        let manifest: UploadManifest =
            serde_json::from_reader(manifest_file).map_err(|_| CoreError::Integrity)?;
        if manifest.version != 1
            || manifest.scope_id != scope_id
            || manifest.binding.blob_ref() != blob
        {
            return Err(CoreError::Conflict);
        }
        let Some(content) = metadata(&target.join("content"))? else {
            return Ok(false);
        };
        if !content.is_file() || is_link(&content) || content.len() != file.byte_length {
            return Err(CoreError::Integrity);
        }
        Ok(true)
    }

    pub fn verify_blob_snapshot(
        &self,
        scope_id: &str,
        blob: ConversationTransferBlobRef<'_>,
    ) -> Result<(), CoreError> {
        self.blob_snapshot_path(scope_id, blob).map(|_| ())
    }

    fn blob_snapshot_path(
        &self,
        scope_id: &str,
        blob: ConversationTransferBlobRef<'_>,
    ) -> Result<PathBuf, CoreError> {
        validate_native_key(scope_id)?;
        blob.validate().map_err(|_| CoreError::InvalidContract)?;
        let namespace = sha256(scope_id.as_bytes());
        let target = self.object_directory(&namespace, blob);
        self.check_owned_directory(&target)?;
        let manifest: UploadManifest = read_manifest(&target.join("manifest.json"))?;
        if manifest.version != 1
            || manifest.scope_id != scope_id
            || manifest.binding.blob_ref() != blob
        {
            return Err(CoreError::Conflict);
        }
        let path = target.join("content");
        check_regular(&path, Some(blob.byte_length()))?;
        Ok(path)
    }

    pub fn read_snapshot(
        &self,
        scope_id: &str,
        media: &ConversationMediaRefV1,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.read_blob_snapshot(scope_id, ConversationTransferBlobRef::Image(media), offset, length)
    }

    pub fn read_file_snapshot(
        &self,
        scope_id: &str,
        file: &ConversationFileRefV1,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.read_blob_snapshot(scope_id, ConversationTransferBlobRef::File(file), offset, length)
    }

    pub fn read_blob_snapshot(
        &self,
        scope_id: &str,
        blob: ConversationTransferBlobRef<'_>,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        if length == 0
            || length > 1_048_576
            || offset
                .checked_add(u64::from(length))
                .is_none_or(|end| end > blob.byte_length())
        {
            return Err(CoreError::InvalidContract);
        }
        let path = self.blob_snapshot_path(scope_id, blob)?;
        let mut file = open_read(&path)?;
        file.seek(SeekFrom::Start(offset)).map_err(storage)?;
        let mut bytes = vec![0; length as usize];
        file.read_exact(&mut bytes).map_err(storage)?;
        Ok(bytes)
    }

    /// Native maintenance calls this only while holding the original worker
    /// lease and actual range-idle fence. Committed objects are never retired.
    pub fn retire_task_staging(
        &self,
        task: &crate::CanonicalTransferTask,
    ) -> Result<(), CoreError> {
        let Some(crate::CanonicalTransferPurpose::ConversationMedia(binding)) = &task.purpose
        else {
            return Err(CoreError::InvalidContract);
        };
        binding
            .validate_task(&task.descriptor, &task.actor)
            .map_err(|_| CoreError::InvalidContract)?;
        if !task.conversation_media_staging_retirement_eligible() {
            return Err(CoreError::InvalidState);
        }
        let completed = task.progress.state == yichen_contracts::UnifiedTransferState::Completed;
        let directory = self
            .root
            .join("staging")
            .join(stage_key(&task.descriptor.identity, &task.staging_id)?);
        match fs::symlink_metadata(&directory) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(storage(error)),
            Ok(_) => {}
        }
        self.check_owned_directory(&directory)?;
        let manifest: UploadManifest = read_manifest(&directory.join("manifest.json"))?;
        if manifest.descriptor != task.descriptor
            || manifest.binding != *binding
            || manifest.staging_id != task.staging_id
            || manifest.transfer_actor != task.actor
        {
            return Err(CoreError::Conflict);
        }
        if let Some(receipt) = &task.receipt {
            let owner = if binding.is_upload() {
                manifest.scope_id.as_str()
            } else {
                receipt.storage_owner.as_str()
            };
            validate_retirement_receipt(&manifest, receipt, owner)?;
        }
        if completed && task.descriptor.direction == yichen_contracts::TransferDirection::Upload {
            self.verify_blob_snapshot(&manifest.scope_id, binding.blob_ref())?;
        }
        self.remove_stage_directory(&directory)
    }

    /// The original receiver invokes this after its exact signed receipt has
    /// been acknowledged Completed by the source and every range has returned.
    pub fn retire_receiver_staging(
        &self,
        stage: &ConversationMediaUploadStage,
        receipt: &yichen_contracts::TransferCommitReceipt,
        expected_native_storage_owner: &str,
    ) -> Result<(), CoreError> {
        if stage.manifest.binding.is_upload() {
            return Err(CoreError::InvalidContract);
        }
        self.check_stage(stage)?;
        validate_retirement_receipt(&stage.manifest, receipt, expected_native_storage_owner)?;
        self.verify_blob_snapshot(&stage.manifest.scope_id, stage.manifest.binding.blob_ref())?;
        self.remove_stage_directory(&self.stage_directory(stage))
    }

    fn remove_stage_directory(&self, directory: &Path) -> Result<(), CoreError> {
        self.check_owned_directory(directory)?;
        let mut files=Vec::new();
        for child in fs::read_dir(directory).map_err(storage)? {
            let child = child.map_err(storage)?.path();
            check_regular(&child, None)?;
            files.push(child);
        }
        for file in files {remove_terminal_file(&file)?;}
        fs::remove_dir(directory).map_err(storage)
    }

    fn check_stage(&self, stage: &ConversationMediaUploadStage) -> Result<(), CoreError> {
        let directory = self.stage_directory(stage);
        self.check_owned_directory(&directory)?;
        let actual: UploadManifest = read_manifest(&directory.join("manifest.json"))?;
        if actual != stage.manifest {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }

    fn stage_directory(&self, stage: &ConversationMediaUploadStage) -> PathBuf {
        self.root.join("staging").join(&stage.key)
    }

    fn chunk_path(&self, stage: &ConversationMediaUploadStage, offset: u64) -> PathBuf {
        self.stage_directory(stage).join(format!("chunk-{offset}"))
    }

    fn object_directory(&self, namespace: &str, blob: ConversationTransferBlobRef<'_>) -> PathBuf {
        let objects = self.root.join(namespace).join("objects");
        match blob {
            ConversationTransferBlobRef::Image(media) => objects.join(&media.media_id),
            ConversationTransferBlobRef::File(file) => objects.join("files").join(&file.file_id),
        }
    }

    fn check_owned_directory(&self, path: &Path) -> Result<(), CoreError> {
        let relative = path
            .strip_prefix(&self.root)
            .map_err(|_| CoreError::AuthorizationDenied)?;
        let mut current = self.root.clone();
        check_directory(&current)?;
        for part in relative.components() {
            current.push(part);
            check_directory(&current)?;
        }
        Ok(())
    }
}

fn stage_key(
    identity: &yichen_contracts::UnifiedTransferIdentity,
    staging_id: &str,
) -> Result<String, CoreError> {
    identity
        .validate()
        .map_err(|_| CoreError::InvalidContract)?;
    validate_native_key(staging_id)?;
    Ok(sha256(
        &serde_json::to_vec(&(identity, staging_id)).map_err(|_| CoreError::InvalidContract)?,
    ))
}

fn validate_retirement_receipt(
    manifest: &UploadManifest,
    receipt: &yichen_contracts::TransferCommitReceipt,
    storage_owner: &str,
) -> Result<(), CoreError> {
    receipt.validate().map_err(|_| CoreError::ReceiptMismatch)?;
    let blob = manifest.binding.blob_ref();
    if receipt.status != yichen_contracts::TransferCommitStatus::Committed
        || receipt.identity != manifest.descriptor.identity
        || receipt.actor != manifest.transfer_actor
        || receipt.object != manifest.descriptor.sink
        || receipt.storage_owner != storage_owner
        || receipt.size_bytes != blob.byte_length()
        || receipt.sha256 != blob.sha256()
    {
        return Err(CoreError::ReceiptMismatch);
    }
    Ok(())
}

/// Single complete integrity and bounded format check for a direct native copy.
pub fn validate_conversation_media_bytes(
    media: &ConversationMediaRefV1,
    bytes: &[u8],
) -> Result<(), CoreError> {
    if bytes.len() as u64 != media.byte_length || sha256(bytes) != media.sha256 {
        return Err(CoreError::Integrity);
    }
    validate_conversation_media_image(media,bytes)
}

pub(super) fn describe_conversation_media_bytes(media_id:&str,bytes:&[u8])->Result<ConversationMediaRefV1,CoreError> {
    if bytes.is_empty() || bytes.len() as u64>yichen_contracts::CONVERSATION_MEDIA_MAX_BYTES {return Err(CoreError::LimitExceeded);}
    let format=image::guess_format(bytes).map_err(decode)?;
    let mime=match format {ImageFormat::Png=>"image/png",ImageFormat::Jpeg=>"image/jpeg",ImageFormat::WebP=>"image/webp",ImageFormat::Gif=>"image/gif",_=>return Err(CoreError::UnsupportedVersion)};
    let (width,height)=image::ImageReader::with_format(Cursor::new(bytes),format).into_dimensions().map_err(decode)?;
    let mut media=ConversationMediaRefV1 {version:1,media_id:media_id.into(),sha256:sha256(bytes),byte_length:bytes.len() as u64,
        mime_type:mime.into(),width,height,animated:false};
    media.validate().map_err(|_|CoreError::LimitExceeded)?;
    media.animated=decode_conversation_media_image(&media,bytes)?;
    Ok(media)
}

fn validate_conversation_media_image(media:&ConversationMediaRefV1,bytes:&[u8])->Result<(),CoreError> {
    if decode_conversation_media_image(media,bytes)? != media.animated {return Err(CoreError::Integrity);}
    Ok(())
}

fn decode_conversation_media_image(
    media: &ConversationMediaRefV1,
    bytes: &[u8],
) -> Result<bool, CoreError> {
    media.validate().map_err(|_| CoreError::InvalidContract)?;
    if bytes.len() as u64 != media.byte_length {
        return Err(CoreError::Integrity);
    }
    let format = image::guess_format(bytes).map_err(|_| CoreError::Integrity)?;
    let expected = match media.mime_type.as_str() {
        "image/gif" => ImageFormat::Gif,
        "image/jpeg" => ImageFormat::Jpeg,
        "image/png" => ImageFormat::Png,
        "image/webp" => ImageFormat::WebP,
        _ => return Err(CoreError::UnsupportedVersion),
    };
    if format != expected {
        return Err(CoreError::Integrity);
    }
    let limits = || {
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(media.width);
        limits.max_image_height = Some(media.height);
        limits.max_alloc = Some(MAX_DECODED_BYTES);
        limits
    };
    let animated = match format {
        ImageFormat::Gif => {
            let mut decoder =
                image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).map_err(decode)?;
            check_dimensions(media, decoder.dimensions())?;
            decoder.set_limits(limits()).map_err(decode)?;
            decode_frames(decoder.into_frames())? > 1
        }
        ImageFormat::WebP => {
            let mut decoder =
                image::codecs::webp::WebPDecoder::new(Cursor::new(bytes)).map_err(decode)?;
            check_dimensions(media, decoder.dimensions())?;
            decoder.set_limits(limits()).map_err(decode)?;
            if decoder.has_animation() {
                decode_frames(decoder.into_frames())? > 1
            } else {
                image::DynamicImage::from_decoder(decoder).map_err(decode)?;
                false
            }
        }
        ImageFormat::Png => {
            let decoder = image::codecs::png::PngDecoder::with_limits(Cursor::new(bytes), limits())
                .map_err(decode)?;
            check_dimensions(media, decoder.dimensions())?;
            if decoder.is_apng().map_err(decode)? {
                decode_frames(decoder.apng().map_err(decode)?.into_frames())? > 1
            } else {
                image::DynamicImage::from_decoder(decoder).map_err(decode)?;
                false
            }
        }
        ImageFormat::Jpeg => {
            let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
            reader.limits(limits());
            let decoder = reader.into_decoder().map_err(decode)?;
            check_dimensions(media, decoder.dimensions())?;
            image::DynamicImage::from_decoder(decoder).map_err(decode)?;
            false
        }
        _ => return Err(CoreError::UnsupportedVersion),
    };
    Ok(animated)
}

fn check_dimensions(
    media: &ConversationMediaRefV1,
    dimensions: (u32, u32),
) -> Result<(), CoreError> {
    if dimensions != (media.width, media.height)
        || u64::from(dimensions.0) * u64::from(dimensions.1) > MAX_FRAME_PIXELS
    {
        return Err(CoreError::Integrity);
    }
    Ok(())
}

fn decode_frames(frames: image::Frames<'_>) -> Result<u32, CoreError> {
    let mut count = 0_u32;
    let mut pixels = 0_u64;
    for frame in frames {
        let frame = frame.map_err(decode)?;
        count = count.checked_add(1).ok_or(CoreError::LimitExceeded)?;
        pixels = pixels
            .checked_add(u64::from(frame.buffer().width()) * u64::from(frame.buffer().height()))
            .ok_or(CoreError::LimitExceeded)?;
        if count > MAX_ANIMATION_FRAMES || pixels > MAX_FRAME_PIXELS {
            return Err(CoreError::LimitExceeded);
        }
    }
    if count == 0 {
        return Err(CoreError::Integrity);
    }
    Ok(count)
}

fn validate_native_key(value: &str) -> Result<(), CoreError> {
    if value.is_empty() || value.len() > 1_024 || value.chars().any(char::is_control) {
        return Err(CoreError::InvalidContract);
    }
    Ok(())
}

fn encoded(value: &impl Serialize) -> Result<Vec<u8>, CoreError> {
    let bytes = serde_json::to_vec(value).map_err(|_| CoreError::InvalidContract)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(CoreError::LimitExceeded);
    }
    Ok(bytes)
}

fn read_manifest<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, CoreError> {
    check_regular(path, None)?;
    let file = open_read(path)?;
    if file.metadata().map_err(storage)?.len() > MAX_MANIFEST_BYTES {
        return Err(CoreError::LimitExceeded);
    }
    serde_json::from_reader(file).map_err(|_| CoreError::Integrity)
}

fn write_identical(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    match options.open(path) {
        Ok(mut file) => {
            file.write_all(bytes)
                .and_then(|()| file.sync_all())
                .map_err(storage)?;
            let mut permissions = file.metadata().map_err(storage)?.permissions();
            permissions.set_readonly(true);
            file.set_permissions(permissions).map_err(storage)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = read_exact_file(path, bytes.len() as u64)?;
            if existing == bytes {
                Ok(())
            } else {
                Err(CoreError::Conflict)
            }
        }
        Err(error) => Err(storage(error)),
    }
}

fn read_exact_file(path: &Path, length: u64) -> Result<Vec<u8>, CoreError> {
    check_regular(path, Some(length))?;
    let file = open_read(path)?;
    let mut bytes = Vec::with_capacity(length as usize);
    file.take(length.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(storage)?;
    if bytes.len() as u64 != length {
        return Err(CoreError::Integrity);
    }
    Ok(bytes)
}

fn open_read(path: &Path) -> Result<File, CoreError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    options.open(path).map_err(storage)
}

fn ensure_directory(path: &Path) -> Result<(), CoreError> {
    if let Some(parent) = path.parent()
        && !parent.exists()
    {
        ensure_directory(parent)?;
    }
    if !path.exists() {
        fs::create_dir(path)
            .or_else(|error| if path.is_dir() { Ok(()) } else { Err(error) })
            .map_err(storage)?;
    }
    check_directory(path)
}

fn check_directory(path: &Path) -> Result<(), CoreError> {
    let metadata = fs::symlink_metadata(path).map_err(storage)?;
    if !metadata.is_dir() || is_link(&metadata) {
        return Err(CoreError::AuthorizationDenied);
    }
    Ok(())
}

fn check_regular(path: &Path, length: Option<u64>) -> Result<(), CoreError> {
    let metadata = fs::symlink_metadata(path).map_err(storage)?;
    if !metadata.is_file()
        || is_link(&metadata)
        || length.is_some_and(|length| length != metadata.len())
    {
        return Err(CoreError::Integrity);
    }
    Ok(())
}

// Immutable transfer facts are read-only on Windows. Only a caller that has
// proved terminal ownership may remove one exact regular file, never a tree.
fn remove_terminal_file(path:&Path)->Result<(),CoreError> {
    check_regular(path,None)?;
    #[cfg(windows)]
    {
        let mut permissions=fs::symlink_metadata(path).map_err(storage)?.permissions();
        if permissions.readonly() {
            permissions.set_readonly(false);
            fs::set_permissions(path,permissions).map_err(storage)?;
        }
    }
    fs::remove_file(path).map_err(storage)
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_type().is_symlink() || metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn storage(_: std::io::Error) -> CoreError {
    CoreError::StorageUnavailable
}
fn decode(_: image::ImageError) -> CoreError {
    CoreError::Integrity
}

#[cfg(test)]
#[path = "conversation_media_tests.rs"]
mod tests;
