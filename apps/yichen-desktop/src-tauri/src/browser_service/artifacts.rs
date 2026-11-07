use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{collections::BTreeMap, collections::BTreeSet};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    BROWSER_SERVICE_SCHEMA_VERSION, BrowserServiceArtifactKind, BrowserServiceArtifactProvenance,
    BrowserServiceArtifactReceipt, BrowserServiceArtifactRef, BrowserServiceContentDigest,
    BrowserServiceOperationCorrelationRef,
};

const MAX_ARTIFACT_BYTES: usize = 32 * 1_024 * 1_024;
const MAX_ARTIFACT_STORE_BLOB_BYTES: u64 = 256 * 1_024 * 1_024;
const MAX_ARTIFACT_STORE_RECEIPTS: usize = 1_024;
pub(crate) const MAX_ARTIFACT_ACK_RECEIPTS: usize = 128;
const MAX_STORED_RECEIPT_BYTES: u64 = 16 * 1_024;
static NEXT_TEMP_FILE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BrowserArtifactError {
    FinancialPolicyDenied,
    InvalidContent,
    StorageUnavailable,
    CorruptArtifact,
    ScopeMismatch,
    QuotaExceeded,
}

#[derive(Debug, Clone)]
pub(crate) struct BrowserArtifactCommit {
    pub kind: BrowserServiceArtifactKind,
    pub media_type: &'static str,
    pub provenance: BrowserServiceArtifactProvenance,
    pub content: Vec<u8>,
}

/// A checked artifact payload that is safe to hand to a process-local caller.
///
/// This deliberately carries no filesystem path and is not serializable. The
/// caller must already possess the exact immutable receipt; the store never
/// resolves arbitrary references supplied by a model.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BrowserArtifactMaterialized {
    pub(crate) receipt: BrowserServiceArtifactReceipt,
    pub(crate) media_type: String,
    pub(crate) bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredArtifactReceipt {
    schema_version: u16,
    media_type: String,
    receipt: BrowserServiceArtifactReceipt,
    descriptor_digest: String,
}

impl StoredArtifactReceipt {
    fn new(
        media_type: &str,
        receipt: BrowserServiceArtifactReceipt,
    ) -> Result<Self, BrowserArtifactError> {
        let digest = descriptor_digest(media_type, &receipt)?;
        Ok(Self {
            schema_version: BROWSER_SERVICE_SCHEMA_VERSION,
            media_type: media_type.to_owned(),
            receipt,
            descriptor_digest: digest,
        })
    }

    fn validate(&self) -> Result<(), BrowserArtifactError> {
        if self.schema_version != BROWSER_SERVICE_SCHEMA_VERSION
            || !valid_media_type_for_kind(self.receipt.kind, &self.media_type)
            || self.receipt.validate().is_err()
            || validate_artifact_reference(&self.receipt).is_err()
            || self.descriptor_digest != descriptor_digest(&self.media_type, &self.receipt)?
        {
            return Err(BrowserArtifactError::CorruptArtifact);
        }
        Ok(())
    }
}

/// Person-scoped, content-addressed BrowserService evidence storage.
///
/// The root is derived by the authenticated desktop host. Public receipts never
/// expose it, and a replay must present the exact immutable receipt.
pub(crate) struct BrowserArtifactStore {
    root: PathBuf,
    limits: BrowserArtifactStoreLimits,
    gate: Mutex<()>,
}

#[derive(Debug, Clone, Copy)]
struct BrowserArtifactStoreLimits {
    blob_bytes: u64,
    receipts: usize,
}

const BROWSER_ARTIFACT_STORE_LIMITS: BrowserArtifactStoreLimits = BrowserArtifactStoreLimits {
    blob_bytes: MAX_ARTIFACT_STORE_BLOB_BYTES,
    receipts: MAX_ARTIFACT_STORE_RECEIPTS,
};

struct StoredReceiptRecord {
    stored: StoredArtifactReceipt,
    descriptor: Vec<u8>,
}

struct StoreInventory {
    blob_lengths: BTreeMap<String, u64>,
    receipts: BTreeMap<String, StoredReceiptRecord>,
    blob_ref_counts: BTreeMap<String, usize>,
    blob_bytes: u64,
}

impl BrowserArtifactStore {
    pub(crate) fn new(root: PathBuf) -> Result<Self, BrowserArtifactError> {
        Self::new_with_limits_inner(root, BROWSER_ARTIFACT_STORE_LIMITS)
    }

    fn new_with_limits_inner(
        root: PathBuf,
        limits: BrowserArtifactStoreLimits,
    ) -> Result<Self, BrowserArtifactError> {
        ensure_plain_directory(&root)?;
        ensure_plain_directory(&root.join("blobs"))?;
        ensure_plain_directory(&root.join("receipts"))?;
        ensure_plain_directory(&root.join("pending"))?;
        cleanup_temporary_files(&root.join("blobs"))?;
        cleanup_temporary_files(&root.join("receipts"))?;
        cleanup_capture_pending(&root.join("pending"))?;
        let store = Self {
            root,
            limits,
            gate: Mutex::new(()),
        };
        store.scan_inventory()?;
        Ok(store)
    }

    #[cfg(test)]
    fn new_with_limits(
        root: PathBuf,
        blob_bytes: u64,
        receipts: usize,
    ) -> Result<Self, BrowserArtifactError> {
        Self::new_with_limits_inner(
            root,
            BrowserArtifactStoreLimits {
                blob_bytes,
                receipts,
            },
        )
    }

    pub(crate) fn capture_pending_directory(&self) -> PathBuf {
        self.root.join("pending")
    }

    pub(crate) fn commit(
        &self,
        input: BrowserArtifactCommit,
    ) -> Result<BrowserServiceArtifactReceipt, BrowserArtifactError> {
        if input.content.is_empty()
            || input.content.len() > MAX_ARTIFACT_BYTES
            || !valid_media_type_for_kind(input.kind, input.media_type)
            || input.provenance.validate().is_err()
            || (input.kind == BrowserServiceArtifactKind::Capture && !is_png(&input.content))
        {
            return Err(BrowserArtifactError::InvalidContent);
        }

        crate::browser_financial_policy::require_nonfinancial_url(
            input.provenance.final_url.as_str(),
        )
        .map_err(|_| BrowserArtifactError::FinancialPolicyDenied)?;
        let content_digest = hex_digest(&input.content);
        let content_digest_ref = BrowserServiceContentDigest::new(content_digest.clone())
            .map_err(|_| BrowserArtifactError::InvalidContent)?;
        let reference_digest =
            artifact_reference_digest(input.kind, &content_digest, &input.provenance)?;
        let artifact_ref =
            BrowserServiceArtifactRef::new(format!("browser-artifact-{reference_digest}"))
                .map_err(|_| BrowserArtifactError::InvalidContent)?;
        let receipt = BrowserServiceArtifactReceipt {
            artifact_ref,
            kind: input.kind,
            content_digest: content_digest_ref,
            byte_length: input.content.len() as u64,
            provenance: input.provenance,
        };
        receipt
            .validate()
            .map_err(|_| BrowserArtifactError::InvalidContent)?;
        let stored = StoredArtifactReceipt::new(input.media_type, receipt.clone())?;
        let descriptor =
            serde_json::to_vec(&stored).map_err(|_| BrowserArtifactError::StorageUnavailable)?;

        let _guard = self
            .gate
            .lock()
            .map_err(|_| BrowserArtifactError::StorageUnavailable)?;
        let inventory = self.scan_inventory()?;
        if let Some(existing) = inventory.receipts.get(receipt.artifact_ref.as_str()) {
            if existing.stored != stored
                || read_plain_file(&self.blob_path(&content_digest))? != input.content
            {
                return Err(BrowserArtifactError::CorruptArtifact);
            }
            return Ok(receipt);
        }
        let additional_blob_bytes = if inventory.blob_lengths.contains_key(&content_digest) {
            0
        } else {
            input.content.len() as u64
        };
        let resulting_blob_bytes = inventory
            .blob_bytes
            .checked_add(additional_blob_bytes)
            .ok_or(BrowserArtifactError::QuotaExceeded)?;
        let resulting_receipts = inventory
            .receipts
            .len()
            .checked_add(1)
            .ok_or(BrowserArtifactError::QuotaExceeded)?;
        if resulting_blob_bytes > self.limits.blob_bytes
            || resulting_receipts > self.limits.receipts
        {
            return Err(BrowserArtifactError::QuotaExceeded);
        }

        write_once(&self.blob_path(&content_digest), &input.content)?;
        write_once(
            &self.receipt_path(receipt.artifact_ref.as_str()),
            &descriptor,
        )?;
        self.materialize_unlocked(&receipt)?;
        Ok(receipt)
    }

    /// Materializes an artifact only when both the stored descriptor and its
    /// content match the exact immutable receipt supplied by the trusted host.
    /// The returned media type is descriptor-owned, never inferred from an
    /// untrusted artifact reference or filesystem suffix.
    pub(crate) fn materialize(
        &self,
        expected: &BrowserServiceArtifactReceipt,
    ) -> Result<BrowserArtifactMaterialized, BrowserArtifactError> {
        let _guard = self
            .gate
            .lock()
            .map_err(|_| BrowserArtifactError::StorageUnavailable)?;
        self.materialize_unlocked(expected)
    }

    fn materialize_unlocked(
        &self,
        expected: &BrowserServiceArtifactReceipt,
    ) -> Result<BrowserArtifactMaterialized, BrowserArtifactError> {
        expected
            .validate()
            .map_err(|_| BrowserArtifactError::ScopeMismatch)?;
        crate::browser_financial_policy::require_nonfinancial_url(
            expected.provenance.final_url.as_str(),
        )
        .map_err(|_| BrowserArtifactError::FinancialPolicyDenied)?;
        validate_artifact_reference(expected)?;
        let descriptor = read_plain_file(&self.receipt_path(expected.artifact_ref.as_str()))?;
        let stored: StoredArtifactReceipt = serde_json::from_slice(&descriptor)
            .map_err(|_| BrowserArtifactError::CorruptArtifact)?;
        stored.validate()?;
        if &stored.receipt != expected {
            return Err(BrowserArtifactError::ScopeMismatch);
        }
        let bytes = read_plain_file(&self.blob_path(expected.content_digest.as_str()))?;
        if bytes.len() as u64 != expected.byte_length
            || hex_digest(&bytes) != expected.content_digest.as_str()
            || (expected.kind == BrowserServiceArtifactKind::Capture && !is_png(&bytes))
        {
            return Err(BrowserArtifactError::CorruptArtifact);
        }
        Ok(BrowserArtifactMaterialized {
            receipt: stored.receipt,
            media_type: stored.media_type,
            bytes,
        })
    }

    /// Deletes exact receipts only after a trusted process-local caller has
    /// durably taken ownership of their bytes. Shared content remains until
    /// the last receipt referencing that content is acknowledged.
    pub(crate) fn acknowledge(
        &self,
        operation: &BrowserServiceOperationCorrelationRef,
        receipts: &[BrowserServiceArtifactReceipt],
    ) -> Result<(), BrowserArtifactError> {
        if receipts.len() > MAX_ARTIFACT_ACK_RECEIPTS {
            return Err(BrowserArtifactError::InvalidContent);
        }
        let _guard = self
            .gate
            .lock()
            .map_err(|_| BrowserArtifactError::StorageUnavailable)?;
        let inventory = self.scan_inventory()?;
        let mut acknowledged_refs = BTreeSet::new();
        let mut acknowledged_digests: BTreeMap<String, usize> = BTreeMap::new();

        for expected in receipts {
            expected
                .validate()
                .map_err(|_| BrowserArtifactError::ScopeMismatch)?;
            validate_artifact_reference(expected)?;
            if expected.provenance.operation != *operation
                || !acknowledged_refs.insert(expected.artifact_ref.as_str().to_owned())
            {
                return Err(BrowserArtifactError::ScopeMismatch);
            }
            let record = inventory
                .receipts
                .get(expected.artifact_ref.as_str())
                .ok_or(BrowserArtifactError::ScopeMismatch)?;
            if record.stored.receipt != *expected {
                return Err(BrowserArtifactError::ScopeMismatch);
            }
            *acknowledged_digests
                .entry(expected.content_digest.as_str().to_owned())
                .or_default() += 1;
        }

        for expected in receipts {
            let record = inventory
                .receipts
                .get(expected.artifact_ref.as_str())
                .ok_or(BrowserArtifactError::ScopeMismatch)?;
            remove_plain_file_matching(
                &self.receipt_path(expected.artifact_ref.as_str()),
                &record.descriptor,
            )?;
        }
        for (digest, acknowledged_count) in acknowledged_digests {
            let total_count = inventory.blob_ref_counts.get(&digest).copied().unwrap_or(0);
            if total_count == acknowledged_count {
                let path = self.blob_path(&digest);
                let bytes = read_plain_file(&path)?;
                if hex_digest(&bytes) != digest {
                    return Err(BrowserArtifactError::CorruptArtifact);
                }
                remove_plain_file_matching(&path, &bytes)?;
            }
        }
        Ok(())
    }

    pub(crate) fn read(
        &self,
        expected: &BrowserServiceArtifactReceipt,
    ) -> Result<Vec<u8>, BrowserArtifactError> {
        Ok(self.materialize(expected)?.bytes)
    }

    fn blob_path(&self, content_digest: &str) -> PathBuf {
        self.root.join("blobs").join(content_digest)
    }

    fn receipt_path(&self, artifact_ref: &str) -> PathBuf {
        self.root
            .join("receipts")
            .join(format!("{artifact_ref}.json"))
    }

    fn scan_inventory(&self) -> Result<StoreInventory, BrowserArtifactError> {
        let mut blob_lengths = BTreeMap::new();
        for entry in read_plain_directory(&self.root.join("blobs"))? {
            let name = plain_file_name(&entry)?;
            if !valid_content_digest(&name) {
                return Err(BrowserArtifactError::CorruptArtifact);
            }
            let bytes = read_plain_file(&entry)?;
            if bytes.is_empty() || bytes.len() > MAX_ARTIFACT_BYTES || hex_digest(&bytes) != name {
                return Err(BrowserArtifactError::CorruptArtifact);
            }
            if blob_lengths.insert(name, bytes.len() as u64).is_some() {
                return Err(BrowserArtifactError::CorruptArtifact);
            }
        }

        let mut receipts = BTreeMap::new();
        let mut blob_ref_counts = BTreeMap::new();
        for entry in read_plain_directory(&self.root.join("receipts"))? {
            let name = plain_file_name(&entry)?;
            let artifact_ref = name
                .strip_suffix(".json")
                .ok_or(BrowserArtifactError::CorruptArtifact)?;
            let metadata = fs::symlink_metadata(&entry)
                .map_err(|_| BrowserArtifactError::StorageUnavailable)?;
            if metadata.len() == 0 || metadata.len() > MAX_STORED_RECEIPT_BYTES {
                return Err(BrowserArtifactError::CorruptArtifact);
            }
            let descriptor = read_plain_file(&entry)?;
            let stored: StoredArtifactReceipt = serde_json::from_slice(&descriptor)
                .map_err(|_| BrowserArtifactError::CorruptArtifact)?;
            stored.validate()?;
            if stored.receipt.artifact_ref.as_str() != artifact_ref
                || stored.receipt.byte_length == 0
                || stored.receipt.byte_length > MAX_ARTIFACT_BYTES as u64
            {
                return Err(BrowserArtifactError::CorruptArtifact);
            }
            let digest = stored.receipt.content_digest.as_str();
            let Some(blob_length) = blob_lengths.get(digest) else {
                return Err(BrowserArtifactError::CorruptArtifact);
            };
            if *blob_length != stored.receipt.byte_length {
                return Err(BrowserArtifactError::CorruptArtifact);
            }
            if stored.receipt.kind == BrowserServiceArtifactKind::Capture
                && !is_png(&read_plain_file(&self.blob_path(digest))?)
            {
                return Err(BrowserArtifactError::CorruptArtifact);
            }
            *blob_ref_counts.entry(digest.to_owned()).or_default() += 1;
            if receipts
                .insert(
                    artifact_ref.to_owned(),
                    StoredReceiptRecord { stored, descriptor },
                )
                .is_some()
            {
                return Err(BrowserArtifactError::CorruptArtifact);
            }
        }

        // Only after every blob and receipt has passed strict validation is it
        // safe to treat an unreferenced content-addressed blob as an
        // interrupted commit/ack remnant rather than retained evidence.
        let orphan_digests: Vec<_> = blob_lengths
            .keys()
            .filter(|digest| !blob_ref_counts.contains_key(*digest))
            .cloned()
            .collect();
        for digest in orphan_digests {
            let path = self.blob_path(&digest);
            let bytes = read_plain_file(&path)?;
            if bytes.len() as u64 != blob_lengths[&digest] || hex_digest(&bytes) != digest {
                return Err(BrowserArtifactError::CorruptArtifact);
            }
            remove_plain_file_matching(&path, &bytes)?;
            blob_lengths.remove(&digest);
        }
        let blob_bytes = blob_lengths.values().try_fold(0_u64, |total, length| {
            total
                .checked_add(*length)
                .ok_or(BrowserArtifactError::CorruptArtifact)
        })?;
        Ok(StoreInventory {
            blob_lengths,
            receipts,
            blob_ref_counts,
            blob_bytes,
        })
    }
}

fn ensure_plain_directory(path: &Path) -> Result<(), BrowserArtifactError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_dir() => Ok(()),
        Ok(_) => Err(BrowserArtifactError::CorruptArtifact),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(|_| BrowserArtifactError::StorageUnavailable)?;
            let metadata =
                fs::symlink_metadata(path).map_err(|_| BrowserArtifactError::StorageUnavailable)?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                Err(BrowserArtifactError::CorruptArtifact)
            } else {
                Ok(())
            }
        }
        Err(_) => Err(BrowserArtifactError::StorageUnavailable),
    }
}

fn descriptor_digest(
    media_type: &str,
    receipt: &BrowserServiceArtifactReceipt,
) -> Result<String, BrowserArtifactError> {
    serde_json::to_vec(&(BROWSER_SERVICE_SCHEMA_VERSION, media_type, receipt))
        .map(|bytes| hex_digest(&bytes))
        .map_err(|_| BrowserArtifactError::StorageUnavailable)
}

fn artifact_reference_digest(
    kind: BrowserServiceArtifactKind,
    content_digest: &str,
    provenance: &BrowserServiceArtifactProvenance,
) -> Result<String, BrowserArtifactError> {
    serde_json::to_vec(&(kind, content_digest, provenance))
        .map(|bytes| hex_digest(&bytes))
        .map_err(|_| BrowserArtifactError::StorageUnavailable)
}

fn validate_artifact_reference(
    receipt: &BrowserServiceArtifactReceipt,
) -> Result<(), BrowserArtifactError> {
    let reference_digest = artifact_reference_digest(
        receipt.kind,
        receipt.content_digest.as_str(),
        &receipt.provenance,
    )?;
    let expected = BrowserServiceArtifactRef::new(format!("browser-artifact-{reference_digest}"))
        .map_err(|_| BrowserArtifactError::CorruptArtifact)?;
    if receipt.artifact_ref != expected {
        return Err(BrowserArtifactError::ScopeMismatch);
    }
    Ok(())
}

fn read_plain_file(path: &Path) -> Result<Vec<u8>, BrowserArtifactError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| BrowserArtifactError::StorageUnavailable)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(BrowserArtifactError::CorruptArtifact);
    }
    fs::read(path).map_err(|_| BrowserArtifactError::StorageUnavailable)
}

fn read_plain_directory(path: &Path) -> Result<Vec<PathBuf>, BrowserArtifactError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| BrowserArtifactError::StorageUnavailable)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(BrowserArtifactError::CorruptArtifact);
    }
    fs::read_dir(path)
        .map_err(|_| BrowserArtifactError::StorageUnavailable)?
        .map(|entry| {
            entry
                .map(|entry| entry.path())
                .map_err(|_| BrowserArtifactError::StorageUnavailable)
        })
        .collect()
}

fn plain_file_name(path: &Path) -> Result<String, BrowserArtifactError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| BrowserArtifactError::StorageUnavailable)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(BrowserArtifactError::CorruptArtifact);
    }
    path.file_name()
        .and_then(|value| value.to_str())
        .map(str::to_owned)
        .ok_or(BrowserArtifactError::CorruptArtifact)
}

fn remove_plain_file_matching(path: &Path, expected: &[u8]) -> Result<(), BrowserArtifactError> {
    if read_plain_file(path)? != expected {
        return Err(BrowserArtifactError::CorruptArtifact);
    }
    fs::remove_file(path).map_err(|_| BrowserArtifactError::StorageUnavailable)
}

fn valid_content_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn write_once(path: &Path, bytes: &[u8]) -> Result<(), BrowserArtifactError> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(BrowserArtifactError::CorruptArtifact);
        }
        let existing = fs::read(path).map_err(|_| BrowserArtifactError::StorageUnavailable)?;
        return if existing == bytes {
            Ok(())
        } else {
            Err(BrowserArtifactError::CorruptArtifact)
        };
    }
    let parent = path
        .parent()
        .ok_or(BrowserArtifactError::StorageUnavailable)?;
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or(BrowserArtifactError::StorageUnavailable)?;
    let nonce = NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed);
    let temporary = parent.join(format!(".tmp-{file_name}-{}-{nonce}", std::process::id()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|_| BrowserArtifactError::StorageUnavailable)?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| BrowserArtifactError::StorageUnavailable)?;
        match fs::rename(&temporary, path) {
            Ok(()) => Ok(()),
            Err(_) => {
                let existing =
                    fs::read(path).map_err(|_| BrowserArtifactError::StorageUnavailable)?;
                if existing == bytes {
                    Ok(())
                } else {
                    Err(BrowserArtifactError::CorruptArtifact)
                }
            }
        }
    })();
    let _ = fs::remove_file(&temporary);
    result
}

fn cleanup_temporary_files(directory: &Path) -> Result<(), BrowserArtifactError> {
    for entry in fs::read_dir(directory).map_err(|_| BrowserArtifactError::StorageUnavailable)? {
        let entry = entry.map_err(|_| BrowserArtifactError::StorageUnavailable)?;
        let file_name = entry.file_name();
        if file_name.to_string_lossy().starts_with(".tmp-") {
            let metadata = fs::symlink_metadata(entry.path())
                .map_err(|_| BrowserArtifactError::StorageUnavailable)?;
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(BrowserArtifactError::CorruptArtifact);
            }
            fs::remove_file(entry.path()).map_err(|_| BrowserArtifactError::StorageUnavailable)?;
        }
    }
    Ok(())
}

fn cleanup_capture_pending(directory: &Path) -> Result<(), BrowserArtifactError> {
    for entry in fs::read_dir(directory).map_err(|_| BrowserArtifactError::StorageUnavailable)? {
        let entry = entry.map_err(|_| BrowserArtifactError::StorageUnavailable)?;
        let file_type = entry
            .file_type()
            .map_err(|_| BrowserArtifactError::StorageUnavailable)?;
        if !file_type.is_file() || file_type.is_symlink() {
            return Err(BrowserArtifactError::CorruptArtifact);
        }
        fs::remove_file(entry.path()).map_err(|_| BrowserArtifactError::StorageUnavailable)?;
    }
    Ok(())
}

fn valid_media_type(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 160
        && value.is_ascii()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'+' | b'-' | b'.'))
}

fn valid_media_type_for_kind(kind: BrowserServiceArtifactKind, media_type: &str) -> bool {
    valid_media_type(media_type)
        && match kind {
            BrowserServiceArtifactKind::Observation | BrowserServiceArtifactKind::Extraction => {
                media_type == "application/json"
            }
            BrowserServiceArtifactKind::Capture => media_type == "image/png",
            BrowserServiceArtifactKind::DomSource => media_type == "text/html",
        }
}

fn hex_digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn is_png(bytes: &[u8]) -> bool {
    bytes.len() >= 45
        && bytes.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR")
        && bytes
            .get(16..20)
            .and_then(|value| value.try_into().ok())
            .map(u32::from_be_bytes)
            .is_some_and(|width| width > 0)
        && bytes
            .get(20..24)
            .and_then(|value| value.try_into().ok())
            .map(u32::from_be_bytes)
            .is_some_and(|height| height > 0)
        && bytes
            .windows(8)
            .any(|window| window == b"\x00\x00\x00\x00IEND")
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        BrowserServiceGeneration, BrowserServiceHttpUrl, BrowserServiceOperationCorrelationRef,
        BrowserServicePageId, BrowserServicePageRef,
    };

    fn provenance(operation: &str) -> BrowserServiceArtifactProvenance {
        BrowserServiceArtifactProvenance {
            operation: BrowserServiceOperationCorrelationRef::new(operation).expect("operation"),
            page: BrowserServicePageRef {
                page_ref: BrowserServicePageId::new("page-test").expect("page"),
                generation: BrowserServiceGeneration::new(1).expect("page generation"),
            },
            document_generation: BrowserServiceGeneration::new(2).expect("document generation"),
            final_url: BrowserServiceHttpUrl::new("https://example.com/").expect("URL"),
            document_digest: BrowserServiceContentDigest::new("a".repeat(64))
                .expect("document digest"),
            produced_at_unix_ms: 1,
        }
    }

    fn png() -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
        bytes.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1]);
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes.extend_from_slice(b"IDATcontent\x00\x00\x00\x00IEND");
        bytes
    }

    #[test]
    fn financial_artifact_provenance_is_denied_before_persist_and_egress() {
        let root = std::env::temp_dir().join(format!(
            "yichen-browser-financial-artifact-{}-{}",
            std::process::id(),
            NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        let store = BrowserArtifactStore::new(root.clone()).unwrap();
        let mut forbidden = provenance("financial-operation");
        forbidden.final_url = BrowserServiceHttpUrl::new("https://mall.example/checkout").unwrap();
        assert_eq!(
            store.commit(BrowserArtifactCommit {
                kind: BrowserServiceArtifactKind::Observation,
                media_type: "application/json",
                provenance: forbidden.clone(),
                content: b"{}".to_vec()
            }),
            Err(BrowserArtifactError::FinancialPolicyDenied)
        );
        let mut receipt = store
            .commit(BrowserArtifactCommit {
                kind: BrowserServiceArtifactKind::Observation,
                media_type: "application/json",
                provenance: provenance("allowed-operation"),
                content: b"{}".to_vec(),
            })
            .unwrap();
        receipt.provenance = forbidden;
        assert_eq!(
            store.materialize(&receipt),
            Err(BrowserArtifactError::FinancialPolicyDenied)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn committed_artifact_reopens_with_the_exact_receipt() {
        let root = std::env::temp_dir().join(format!(
            "yichen-browser-artifact-{}-{}",
            std::process::id(),
            NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let content = br#"{"visible_text":"hello"}"#.to_vec();
        let receipt = BrowserArtifactStore::new(root.clone())
            .expect("store")
            .commit(BrowserArtifactCommit {
                kind: BrowserServiceArtifactKind::Observation,
                media_type: "application/json",
                provenance: provenance("operation-one"),
                content: content.clone(),
            })
            .expect("commit");
        let reopened = BrowserArtifactStore::new(root.clone()).expect("reopen");
        assert_eq!(reopened.read(&receipt), Ok(content));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn materialize_returns_checked_media_type_and_bytes() {
        let root = std::env::temp_dir().join(format!(
            "yichen-browser-artifact-materialize-{}-{}",
            std::process::id(),
            NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let content = br#"{"records":[{"value":"hello"}]}"#.to_vec();
        let store = BrowserArtifactStore::new(root.clone()).expect("store");
        let receipt = store
            .commit(BrowserArtifactCommit {
                kind: BrowserServiceArtifactKind::Extraction,
                media_type: "application/json",
                provenance: provenance("extract-one"),
                content: content.clone(),
            })
            .expect("commit");

        let materialized = store.materialize(&receipt).expect("materialize");
        assert_eq!(materialized.receipt, receipt);
        assert_eq!(materialized.media_type, "application/json");
        assert_eq!(materialized.bytes, content);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn kind_and_media_mismatch_fail_closed() {
        let root = std::env::temp_dir().join(format!(
            "yichen-browser-artifact-media-{}-{}",
            std::process::id(),
            NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let store = BrowserArtifactStore::new(root.clone()).expect("store");
        assert_eq!(
            store.commit(BrowserArtifactCommit {
                kind: BrowserServiceArtifactKind::Observation,
                media_type: "text/html",
                provenance: provenance("observation-invalid-media"),
                content: b"<html></html>".to_vec(),
            }),
            Err(BrowserArtifactError::InvalidContent)
        );

        let receipt = store
            .commit(BrowserArtifactCommit {
                kind: BrowserServiceArtifactKind::Observation,
                media_type: "application/json",
                provenance: provenance("observation-valid"),
                content: br#"{"ok":true}"#.to_vec(),
            })
            .expect("commit");
        let descriptor_path = store.receipt_path(receipt.artifact_ref.as_str());
        let mut descriptor: StoredArtifactReceipt =
            serde_json::from_slice(&fs::read(&descriptor_path).expect("descriptor"))
                .expect("stored descriptor");
        descriptor.media_type = "text/html".to_owned();
        fs::write(
            descriptor_path,
            serde_json::to_vec(&descriptor).expect("descriptor bytes"),
        )
        .expect("tamper descriptor");
        assert_eq!(
            store.materialize(&receipt),
            Err(BrowserArtifactError::CorruptArtifact)
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn receipt_scope_and_blob_corruption_fail_closed() {
        let root = std::env::temp_dir().join(format!(
            "yichen-browser-artifact-corrupt-{}-{}",
            std::process::id(),
            NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let store = BrowserArtifactStore::new(root.clone()).expect("store");
        let receipt = store
            .commit(BrowserArtifactCommit {
                kind: BrowserServiceArtifactKind::Capture,
                media_type: "image/png",
                provenance: provenance("capture-one"),
                content: png(),
            })
            .expect("capture");
        let mut foreign = receipt.clone();
        foreign.provenance.operation =
            BrowserServiceOperationCorrelationRef::new("capture-two").expect("operation");
        assert_eq!(
            store.read(&foreign),
            Err(BrowserArtifactError::ScopeMismatch)
        );
        fs::write(store.blob_path(receipt.content_digest.as_str()), b"not png")
            .expect("corrupt blob");
        assert_eq!(
            store.read(&receipt),
            Err(BrowserArtifactError::CorruptArtifact)
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn hard_quota_counts_unique_blobs_and_allows_exact_idempotency() {
        let root = std::env::temp_dir().join(format!(
            "yichen-browser-artifact-quota-{}-{}",
            std::process::id(),
            NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let content = b"quota-one".to_vec();
        let store = BrowserArtifactStore::new_with_limits(root.clone(), content.len() as u64, 1)
            .expect("store");
        let first = store
            .commit(BrowserArtifactCommit {
                kind: BrowserServiceArtifactKind::Observation,
                media_type: "application/json",
                provenance: provenance("quota-operation-one"),
                content: content.clone(),
            })
            .expect("first commit");
        let repeated = store
            .commit(BrowserArtifactCommit {
                kind: BrowserServiceArtifactKind::Observation,
                media_type: "application/json",
                provenance: provenance("quota-operation-one"),
                content: content.clone(),
            })
            .expect("idempotent commit at quota");
        assert_eq!(repeated, first);
        assert_eq!(
            store.commit(BrowserArtifactCommit {
                kind: BrowserServiceArtifactKind::Observation,
                media_type: "application/json",
                provenance: provenance("quota-operation-two"),
                content: content.clone(),
            }),
            Err(BrowserArtifactError::QuotaExceeded),
            "a shared blob still requires a distinct receipt slot"
        );

        store
            .acknowledge(&first.provenance.operation, std::slice::from_ref(&first))
            .expect("ack first");
        assert_eq!(
            store.commit(BrowserArtifactCommit {
                kind: BrowserServiceArtifactKind::Observation,
                media_type: "application/json",
                provenance: provenance("quota-operation-three"),
                content: b"quota-too-large".to_vec(),
            }),
            Err(BrowserArtifactError::QuotaExceeded),
            "unique blob bytes are a hard quota"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn acknowledge_preserves_a_blob_until_its_last_exact_receipt() {
        let root = std::env::temp_dir().join(format!(
            "yichen-browser-artifact-shared-{}-{}",
            std::process::id(),
            NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let store = BrowserArtifactStore::new(root.clone()).expect("store");
        let content = b"shared-content".to_vec();
        let first = store
            .commit(BrowserArtifactCommit {
                kind: BrowserServiceArtifactKind::Observation,
                media_type: "application/json",
                provenance: provenance("shared-operation-one"),
                content: content.clone(),
            })
            .expect("first receipt");
        let second = store
            .commit(BrowserArtifactCommit {
                kind: BrowserServiceArtifactKind::Observation,
                media_type: "application/json",
                provenance: provenance("shared-operation-two"),
                content: content.clone(),
            })
            .expect("second receipt");
        assert_eq!(first.content_digest, second.content_digest);

        store
            .acknowledge(&first.provenance.operation, std::slice::from_ref(&first))
            .expect("ack first");
        assert_eq!(store.read(&second), Ok(content));
        assert!(!store.receipt_path(first.artifact_ref.as_str()).exists());
        assert!(store.blob_path(second.content_digest.as_str()).exists());

        store
            .acknowledge(&second.provenance.operation, std::slice::from_ref(&second))
            .expect("ack second");
        assert!(!store.receipt_path(second.artifact_ref.as_str()).exists());
        assert!(!store.blob_path(second.content_digest.as_str()).exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn acknowledge_rejects_foreign_operation_and_non_exact_receipt_without_deleting() {
        let root = std::env::temp_dir().join(format!(
            "yichen-browser-artifact-ack-scope-{}-{}",
            std::process::id(),
            NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let store = BrowserArtifactStore::new(root.clone()).expect("store");
        let content = b"retained-content".to_vec();
        let receipt = store
            .commit(BrowserArtifactCommit {
                kind: BrowserServiceArtifactKind::Observation,
                media_type: "application/json",
                provenance: provenance("ack-owner"),
                content: content.clone(),
            })
            .expect("receipt");
        let foreign = BrowserServiceOperationCorrelationRef::new("ack-foreign").expect("foreign");
        assert_eq!(
            store.acknowledge(&foreign, std::slice::from_ref(&receipt)),
            Err(BrowserArtifactError::ScopeMismatch)
        );
        let mut tampered = receipt.clone();
        tampered.byte_length += 1;
        assert_eq!(
            store.acknowledge(&receipt.provenance.operation, &[tampered]),
            Err(BrowserArtifactError::ScopeMismatch)
        );
        assert_eq!(store.read(&receipt), Ok(content));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn inventory_cleans_only_valid_orphans_from_interrupted_commit_and_ack() {
        let root = std::env::temp_dir().join(format!(
            "yichen-browser-artifact-orphans-{}-{}",
            std::process::id(),
            NEXT_TEMP_FILE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let committed = b"committed".to_vec();
        let store = BrowserArtifactStore::new_with_limits(
            root.clone(),
            committed.len() as u64,
            MAX_ARTIFACT_STORE_RECEIPTS,
        )
        .expect("store");

        let interrupted_blob = b"blob-first".to_vec();
        let interrupted_digest = hex_digest(&interrupted_blob);
        fs::write(store.blob_path(&interrupted_digest), &interrupted_blob)
            .expect("simulate blob-first interrupted commit");
        let receipt = store
            .commit(BrowserArtifactCommit {
                kind: BrowserServiceArtifactKind::Observation,
                media_type: "application/json",
                provenance: provenance("orphan-operation"),
                content: committed,
            })
            .expect("orphan must be reclaimed before quota accounting");
        assert!(!store.blob_path(&interrupted_digest).exists());

        fs::remove_file(store.receipt_path(receipt.artifact_ref.as_str()))
            .expect("simulate receipt-first interrupted ack");
        assert_eq!(
            store.acknowledge(
                &receipt.provenance.operation,
                std::slice::from_ref(&receipt),
            ),
            Err(BrowserArtifactError::ScopeMismatch),
            "a missing exact receipt must never be reported as acknowledged"
        );
        assert!(!store.blob_path(receipt.content_digest.as_str()).exists());

        let unknown = store.root.join("blobs").join("unknown");
        fs::write(&unknown, b"not-content-addressed").expect("unknown blob entry");
        assert!(matches!(
            store.scan_inventory(),
            Err(BrowserArtifactError::CorruptArtifact)
        ));
        assert!(unknown.exists(), "unknown files must not be auto-deleted");
        let _ = fs::remove_dir_all(root);
    }
}
