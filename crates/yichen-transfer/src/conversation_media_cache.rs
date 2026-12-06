//! Disposable receiver bytes only. Canonical tasks/receipts remain with their
//! original owner, and an unresolved stage is never eligible for retirement.
use super::*;
use crate::CONVERSATION_RECEIVE_CACHE_SCHEMA_VERSION as CACHE_VERSION;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, Weak};

const MAX_CACHE_SCAN: usize = 2048;
const MAX_CACHE_OBJECTS: usize = 128;
const MAX_CACHE_BYTES: u64 = 1024 * 1024 * 1024;
const CANDIDATE: &str = "receiver-cache-candidate-v1.json";
static PINS: OnceLock<Mutex<HashMap<PathBuf, Weak<ReceiverCachePin>>>> = OnceLock::new();
static INTENTS: Mutex<()> = Mutex::new(());

pub(super) struct ReceiverCachePin;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    version: u16,
    manifest: UploadManifest,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CacheMarker {
    version: u16,
    manifest: UploadManifest,
    receipt: yichen_contracts::TransferCommitReceipt,
    expires_at_unix_ms: u64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceiverIntent {
    version: u16,
    base_operation_id: String,
    current_operation_id: String,
    binding_sha256: String,
}

impl ConversationMediaSnapshotStore {
    pub(super) fn prepare_receiver_cache_candidate(
        &self,
        stage: &ConversationMediaUploadStage,
    ) -> Result<(), CoreError> {
        if stage.manifest.binding.is_upload() {
            return Err(CoreError::InvalidContract);
        }
        let target = self.object_directory(&stage.namespace, stage.manifest.binding.blob_ref());
        if target.exists() || self.has_pending_receiver_blob(stage, Some(&stage.key))? {
            return Ok(());
        }
        self.check_receiver_cache_budget()?;
        write_identical(
            &self.stage_directory(stage).join(CANDIDATE),
            &encoded(&Candidate {
                version: CACHE_VERSION,
                manifest: stage.manifest.clone(),
            })?,
        )
    }

    fn cache_pin(
        &self,
        stage: &ConversationMediaUploadStage,
        receipt: &yichen_contracts::TransferCommitReceipt,
        owner: &str,
        now: u64,
    ) -> Result<Option<Arc<ReceiverCachePin>>, CoreError> {
        if stage.manifest.binding.is_upload() || now == 0 {
            return Err(CoreError::InvalidContract);
        }
        validate_retirement_receipt(&stage.manifest, receipt, owner)?;
        self.check_committed(stage)?;
        let marker = self.cache_marker_path(stage)?;
        let candidate = self.stage_directory(stage).join(CANDIDATE);
        match fs::symlink_metadata(&candidate) {
            Ok(_) => {
                let saved: Candidate = read_manifest(&candidate)?;
                if saved.version != CACHE_VERSION || saved.manifest != stage.manifest {
                    return Err(CoreError::Conflict);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // Never adopt an old unmarked blob or pre-policy Unknown stage.
                if !marker.exists() {
                    return Ok(None);
                }
            }
            Err(error) => return Err(storage(error)),
        }
        let directory = marker.parent().ok_or(CoreError::StorageUnavailable)?;
        ensure_directory(directory)?;
        self.check_owned_directory(directory)?;
        match fs::symlink_metadata(&marker) {
            Ok(_) => {
                let saved: CacheMarker = read_manifest(&marker)?;
                if saved.version != CACHE_VERSION || saved.manifest != stage.manifest
                    || saved.receipt != *receipt || saved.expires_at_unix_ms == 0 {
                    return Err(CoreError::Conflict);
                }
                // A repeated completion/read neither renews TTL nor migrates an old deadline.
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let value = CacheMarker {
                    version: CACHE_VERSION,
                    manifest: stage.manifest.clone(),
                    receipt: receipt.clone(),
                    expires_at_unix_ms: now
                        .checked_add(self.receiver_cache_retention_ms)
                        .ok_or(CoreError::LimitExceeded)?,
                };
                atomic_cache_write(&marker, &encoded(&value)?)?;
            }
            Err(error) => return Err(storage(error)),
        }
        let target = self.object_directory(&stage.namespace, stage.manifest.binding.blob_ref());
        let mut pins = PINS
            .get_or_init(Mutex::default)
            .lock()
            .map_err(|_| CoreError::StorageUnavailable)?;
        pins.retain(|_, pin| pin.strong_count() > 0);
        if let Some(pin) = pins.get(&target).and_then(Weak::upgrade) {
            return Ok(Some(pin));
        }
        let pin = Arc::new(ReceiverCachePin);
        pins.insert(target, Arc::downgrade(&pin));
        Ok(Some(pin))
    }

    pub fn completed_receiver_media_snapshot(
        &self,
        stage: &ConversationMediaUploadStage,
        receipt: &yichen_contracts::TransferCommitReceipt,
        owner: &str,
        now: u64,
    ) -> Result<VerifiedConversationMediaSnapshot, CoreError> {
        let ConversationTransferBlobRef::Image(media) = stage.manifest.binding.blob_ref() else {
            return Err(CoreError::InvalidContract);
        };
        let pin = self.cache_pin(stage, receipt, owner, now)?;
        let mut snapshot = self.verified_snapshot(&stage.manifest.scope_id, media)?;
        snapshot.receiver_cache_pin = pin;
        Ok(snapshot)
    }
    pub fn completed_receiver_file_snapshot(
        &self,
        stage: &ConversationMediaUploadStage,
        receipt: &yichen_contracts::TransferCommitReceipt,
        owner: &str,
        now: u64,
    ) -> Result<VerifiedConversationFileSnapshot, CoreError> {
        let ConversationTransferBlobRef::File(file) = stage.manifest.binding.blob_ref() else {
            return Err(CoreError::InvalidContract);
        };
        let pin = self.cache_pin(stage, receipt, owner, now)?;
        let mut snapshot = self.verified_file_snapshot(&stage.manifest.scope_id, file)?;
        snapshot.receiver_cache_pin = pin;
        Ok(snapshot)
    }

    pub fn purge_completed_receiver_cache(&self, now: u64) -> Result<usize, CoreError> {
        if now == 0 {
            return Err(CoreError::InvalidContract);
        }
        let directory = self.root.join("receiver-cache-markers");
        match fs::symlink_metadata(&directory) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(storage(error)),
            Ok(_) => {}
        }
        self.check_owned_directory(&directory)?;
        let mut retired = 0;
        for (index, entry) in fs::read_dir(&directory).map_err(storage)?.enumerate() {
            if index >= MAX_CACHE_SCAN {
                return Err(CoreError::LimitExceeded);
            }
            let path = entry.map_err(storage)?.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                return Err(CoreError::Conflict);
            }
            let marker: CacheMarker = read_manifest(&path)?;
            if marker.version != CACHE_VERSION || marker.manifest.binding.is_upload() {
                return Err(CoreError::Conflict);
            }
            let stage = self.bind_stage(
                &marker.manifest.scope_id,
                &marker.manifest.actor_id,
                &marker.manifest.binding,
                &marker.manifest.descriptor,
                &marker.manifest.staging_id,
                &marker.manifest.transfer_actor,
            )?;
            if self.cache_marker_path(&stage)? != path {
                return Err(CoreError::Conflict);
            }
            validate_retirement_receipt(
                &marker.manifest,
                &marker.receipt,
                &marker.receipt.storage_owner,
            )?;
            if marker.expires_at_unix_ms > now || self.has_pending_receiver_blob(&stage, None)? {
                continue;
            }
            let target = self.object_directory(&stage.namespace, stage.manifest.binding.blob_ref());
            let pins = PINS
                .get_or_init(Mutex::default)
                .lock()
                .map_err(|_| CoreError::StorageUnavailable)?;
            if pins.get(&target).is_some_and(|pin| pin.strong_count() > 0) {
                continue;
            }
            match fs::symlink_metadata(&target) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(storage(error)),
                Ok(_) => {
                    self.check_owned_directory(&target)?;
                    let saved: UploadManifest = read_manifest(&target.join("manifest.json"))?;
                    if saved.scope_id != stage.manifest.scope_id
                        || saved.binding.blob_ref() != stage.manifest.binding.blob_ref()
                    {
                        return Err(CoreError::Conflict);
                    }
                    for child in fs::read_dir(&target).map_err(storage)? {
                        let child = child.map_err(storage)?.path();
                        if !matches!(
                            child.file_name().and_then(|name| name.to_str()),
                            Some("manifest.json" | "content")
                        ) {
                            return Err(CoreError::Conflict);
                        }
                        check_regular(&child, None)?;
                    }
                    let content = target.join("content");
                    match fs::symlink_metadata(&content) {
                        Ok(_) => remove_terminal_file(&content)?,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => return Err(storage(error)),
                    }
                    remove_terminal_file(&target.join("manifest.json"))?;
                    fs::remove_dir(&target).map_err(storage)?;
                }
            }
            remove_terminal_file(&path)?;
            retired += 1;
            drop(pins);
        }
        Ok(retired)
    }

    fn check_receiver_cache_budget(&self) -> Result<(), CoreError> {
        let mut objects = HashMap::<PathBuf, u64>::new();
        for (name, markers) in [("receiver-cache-markers", true), ("staging", false)] {
            let directory = self.root.join(name);
            match fs::symlink_metadata(&directory) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(storage(error)),
                Ok(_) => {}
            }
            self.check_owned_directory(&directory)?;
            for (index, entry) in fs::read_dir(directory).map_err(storage)?.enumerate() {
                if index >= MAX_CACHE_SCAN {
                    return Err(CoreError::LimitExceeded);
                }
                let path = entry.map_err(storage)?.path();
                let manifest = if markers {
                    let marker: CacheMarker = read_manifest(&path)?;
                    if marker.version != CACHE_VERSION {
                        return Err(CoreError::Conflict);
                    }
                    marker.manifest
                } else {
                    self.check_owned_directory(&path)?;
                    read_manifest::<UploadManifest>(&path.join("manifest.json"))?
                };
                if manifest.binding.is_upload() {
                    return Err(CoreError::InvalidContract);
                }
                let stage = self.bind_stage(
                    &manifest.scope_id,
                    &manifest.actor_id,
                    &manifest.binding,
                    &manifest.descriptor,
                    &manifest.staging_id,
                    &manifest.transfer_actor,
                )?;
                if stage.manifest != manifest {
                    return Err(CoreError::Conflict);
                }
                let object = self.object_directory(&stage.namespace, manifest.binding.blob_ref());
                let length = manifest.binding.blob_ref().byte_length();
                if objects
                    .insert(object, length)
                    .is_some_and(|old| old != length)
                {
                    return Err(CoreError::Conflict);
                }
            }
        }
        let bytes = objects
            .values()
            .try_fold(0u64, |sum, value| sum.checked_add(*value))
            .ok_or(CoreError::LimitExceeded)?;
        if objects.len() > MAX_CACHE_OBJECTS || bytes > MAX_CACHE_BYTES {
            return Err(CoreError::LimitExceeded);
        }
        Ok(())
    }

    fn has_pending_receiver_blob(
        &self,
        stage: &ConversationMediaUploadStage,
        except: Option<&str>,
    ) -> Result<bool, CoreError> {
        let directory = self.root.join("staging");
        if !directory.exists() {
            return Ok(false);
        }
        self.check_owned_directory(&directory)?;
        for (index, entry) in fs::read_dir(&directory).map_err(storage)?.enumerate() {
            if index >= MAX_CACHE_SCAN {
                return Err(CoreError::LimitExceeded);
            }
            let path = entry.map_err(storage)?.path();
            if except
                .is_some_and(|key| path.file_name().and_then(|name| name.to_str()) == Some(key))
            {
                continue;
            }
            self.check_owned_directory(&path)?;
            let saved: UploadManifest = read_manifest(&path.join("manifest.json"))?;
            if saved.scope_id == stage.manifest.scope_id
                && saved.binding.blob_ref() == stage.manifest.binding.blob_ref()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn cache_marker_path(
        &self,
        stage: &ConversationMediaUploadStage,
    ) -> Result<PathBuf, CoreError> {
        let key = sha256(&encoded(&(
            &stage.manifest.scope_id,
            stage.manifest.binding.blob_ref().id(),
            stage.manifest.binding.blob_ref().sha256(),
            stage.manifest.binding.file_ref().is_some(),
        ))?);
        Ok(self
            .root
            .join("receiver-cache-markers")
            .join(format!("{key}.json")))
    }

    pub fn receiver_blob_available(
        &self,
        scope: &str,
        binding: &ConversationMediaTransferBindingV1,
    ) -> Result<bool, CoreError> {
        binding.validate().map_err(|_| CoreError::InvalidContract)?;
        let target = self.object_directory(&sha256(scope.as_bytes()), binding.blob_ref());
        match fs::symlink_metadata(&target) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(storage(error)),
            Ok(_) => self
                .verify_blob_snapshot(scope, binding.blob_ref())
                .map(|_| true),
        }
    }

    pub fn receiver_operation_id(
        &self,
        base: &str,
        binding: &ConversationMediaTransferBindingV1,
    ) -> Result<String, CoreError> {
        let _lock = INTENTS.lock().map_err(|_| CoreError::StorageUnavailable)?;
        self.read_receiver_intent(base, binding)
    }
    fn read_receiver_intent(
        &self,
        base: &str,
        binding: &ConversationMediaTransferBindingV1,
    ) -> Result<String, CoreError> {
        if !hex_key(base) || binding.is_upload() {
            return Err(CoreError::InvalidContract);
        }
        let path = self
            .root
            .join("receiver-intents")
            .join(format!("{base}.json"));
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(base.into()),
            Err(error) => Err(storage(error)),
            Ok(_) => {
                self.check_owned_directory(path.parent().ok_or(CoreError::StorageUnavailable)?)?;
                let value: ReceiverIntent = read_manifest(&path)?;
                if value.version != CACHE_VERSION
                    || value.base_operation_id != base
                    || !hex_key(&value.current_operation_id)
                    || value.binding_sha256 != sha256(&encoded(binding)?)
                {
                    return Err(CoreError::Conflict);
                }
                Ok(value.current_operation_id)
            }
        }
    }

    /// Caller has just observed the original source's exact Completed receipt.
    /// No Unknown/Committing outcome may select a replacement download intent.
    pub fn advance_completed_receiver_intent(
        &self,
        base: &str,
        current: &str,
        binding: &ConversationMediaTransferBindingV1,
        descriptor: &UnifiedTransferDescriptor,
        actor: &TransferActor,
        receipt: &yichen_contracts::TransferCommitReceipt,
    ) -> Result<String, CoreError> {
        receipt.validate().map_err(|_| CoreError::ReceiptMismatch)?;
        binding
            .validate_task(descriptor, actor)
            .map_err(|_| CoreError::InvalidContract)?;
        if binding.is_upload()
            || receipt.identity != descriptor.identity
            || receipt.object != descriptor.sink
            || &receipt.actor != actor
            || receipt.status != yichen_contracts::TransferCommitStatus::Committed
            || receipt.sha256 != binding.blob_ref().sha256()
            || receipt.size_bytes != binding.blob_ref().byte_length()
        {
            return Err(CoreError::ReceiptMismatch);
        }
        let _lock = INTENTS.lock().map_err(|_| CoreError::StorageUnavailable)?;
        let selected = self.read_receiver_intent(base, binding)?;
        if selected != current {
            return Ok(selected);
        }
        let mut nonce = [0u8; 32];
        getrandom::fill(&mut nonce).map_err(|_| CoreError::StorageUnavailable)?;
        let next = sha256(&encoded(&("receiver-cache-read.v1", base, current, nonce))?);
        let directory = self.root.join("receiver-intents");
        ensure_directory(&directory)?;
        self.check_owned_directory(&directory)?;
        let value = ReceiverIntent {
            version: CACHE_VERSION,
            base_operation_id: base.into(),
            current_operation_id: next.clone(),
            binding_sha256: sha256(&encoded(binding)?),
        };
        atomic_cache_write(&directory.join(format!("{base}.json")), &encoded(&value)?)?;
        Ok(next)
    }
}

fn hex_key(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn atomic_cache_write(path: &Path, bytes: &[u8]) -> Result<(), CoreError> {
    if let Ok(_) = fs::symlink_metadata(path) {
        check_regular(path, None)?;
    }
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce).map_err(|_| CoreError::StorageUnavailable)?;
    let pending = path.with_extension(format!("{}.pending", sha256(&nonce)));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&pending)
        .map_err(storage)?;
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(storage)?;
    drop(file);
    fs::rename(&pending, path).map_err(storage)
}
