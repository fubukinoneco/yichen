use serde::{Deserialize, Serialize};
use yichen_contracts::{TransferActor, TransferCommitReceipt, TransferObjectRef};

use super::{CacheError, CacheKey, NativeAppearanceRead, digest, is_lower_hex};

pub(crate) const MAX_MANIFEST_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_READ_BYTES: u32 = 1024 * 1024;

/// Only the exact call that first persisted an intent is fresh. Every later
/// attempt must reopen its original receiver, including after an unknown error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CacheReceiveOrigin {
    Fresh,
    RecoverOriginal,
}

impl CacheReceiveOrigin {
    pub(crate) const fn recover_original(self) -> bool {
        matches!(self, Self::RecoverOriginal)
    }
}

/// A locator, not filesystem authority. Native adapters must reopen the
/// original receiver record and qualify its actual entity on every operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CompletedBodyRef {
    record_id: String,
    receipt: TransferCommitReceipt,
    entity_fingerprint: String,
}

impl CompletedBodyRef {
    /// Only the original receiver's HostConfirmed/actual-receipt path may mint
    /// this reference. Deserializing it does not establish those facts.
    pub(crate) fn from_native_receipt(
        record_id: String,
        receipt: TransferCommitReceipt,
        entity_fingerprint: String,
    ) -> Result<Self, CacheError> {
        let reference = Self {
            record_id,
            receipt,
            entity_fingerprint,
        };
        reference.validate_shape()?;
        Ok(reference)
    }

    pub(crate) fn record_id(&self) -> &str {
        &self.record_id
    }
    pub(crate) fn receipt(&self) -> &TransferCommitReceipt {
        &self.receipt
    }
    pub(crate) fn entity_fingerprint(&self) -> &str {
        &self.entity_fingerprint
    }

    fn validate_shape(&self) -> Result<(), CacheError> {
        if !is_lower_hex(&self.record_id, 64) || !is_lower_hex(&self.entity_fingerprint, 64) {
            return Err(CacheError::InvalidManifest);
        }
        self.receipt
            .validate()
            .map_err(|_| CacheError::InvalidManifest)
    }

    pub(super) fn validate_for(
        &self,
        key: &CacheKey,
        intent: &CacheReceiveIntent,
    ) -> Result<(), CacheError> {
        self.validate_shape()?;
        if self.receipt.identity.source_id != key.source.workspace_id
            || self.receipt.identity.idempotency_key != intent.operation_id
            || self.receipt.object.domain != "system.local_file_manager"
            || self.receipt.size_bytes != intent.expected.total_bytes
            || self.receipt.sha256 != intent.expected.sha256
            || !matches!(&self.receipt.actor, TransferActor::ServerMember { member_id, .. }
                if member_id == &key.member_id)
        {
            return Err(CacheError::Integrity);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BodyExpectation {
    pub source: TransferObjectRef,
    pub total_bytes: u64,
    pub sha256: String,
}

impl BodyExpectation {
    pub(super) fn validate(&self) -> Result<(), CacheError> {
        self.source
            .validate()
            .map_err(|_| CacheError::InvalidManifest)?;
        if self.source.domain != "pixel.appearance"
            || self.source.binding_generation != 1
            || self.total_bytes == 0
            || self.total_bytes > super::APPEARANCE_ASSET_MAX_BYTES
            || !is_lower_hex(&self.sha256, 64)
            || self.source.version != self.sha256
        {
            return Err(CacheError::InvalidManifest);
        }
        Ok(())
    }
}

/// This persists only the original operation locator. It is not a transfer
/// journal/checkpoint, receiver grant, queue item, or replacement receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CacheReceiveIntent {
    operation_id: String,
    cache_object_id: String,
    expected: BodyExpectation,
}

impl CacheReceiveIntent {
    pub(crate) fn operation_id(&self) -> &str {
        &self.operation_id
    }
    pub(crate) fn cache_object_id(&self) -> &str {
        &self.cache_object_id
    }
    pub(crate) fn expected(&self) -> &BodyExpectation {
        &self.expected
    }

    pub(super) fn new(read: &NativeAppearanceRead) -> Result<Self, CacheError> {
        let operation_id = yichen_interconnect::client::random_hex::<16>()
            .map_err(|_| CacheError::StorageUnavailable)?;
        Ok(Self {
            cache_object_id: digest(&(
                "yichen.thin.received-cache.object.v1",
                &read.key,
                &operation_id,
            ))?,
            operation_id,
            expected: read.expected.clone(),
        })
    }

    pub(super) fn validate(&self, key: &CacheKey) -> Result<(), CacheError> {
        self.expected.validate()?;
        if !is_lower_hex(&self.operation_id, 32)
            || !is_lower_hex(&self.cache_object_id, 64)
            || self.cache_object_id
                != digest(&(
                    "yichen.thin.received-cache.object.v1",
                    key,
                    &self.operation_id,
                ))?
            || self.expected.sha256 != key.digest
        {
            return Err(CacheError::InvalidManifest);
        }
        Ok(())
    }
}

/// Bound once to the current OS/local-identity private cache owner. There is no
/// renderer path, picker, general directory enumeration, or credential port.
/// The real implementation belongs to the original native receiver owner.
pub(crate) trait ReceivedBodyStorage: Send + Sync {
    /// Stable private-owner identity, not the remote authorization principal.
    fn owner_id(&self) -> &str;
    /// Read only this owner's known manifest; cap IO at MAX_MANIFEST_BYTES.
    fn load_manifest(&self) -> Result<Option<Vec<u8>>, CacheError>;
    /// Publish a complete latest manifest or fail, retaining the previous
    /// complete bytes physically. A damaged nonzero newer slot must fail load,
    /// not silently roll back unknown original operations to an older manifest.
    /// Refuse another parent/entity, links, and manifests above the stated bound.
    fn replace_manifest(&self, bytes: &[u8]) -> Result<(), CacheError>;
    /// Require original HostConfirmed + exact actual receipt/entity + fixed
    /// cache-parent ownership; match the original descriptor's source/len/SHA.
    fn inspect(
        &self,
        body: &CompletedBodyRef,
        expected: &BodyExpectation,
    ) -> Result<(), CacheError>;
    /// Requalify the same held original entity; never read an unknown path.
    fn read_range(
        &self,
        body: &CompletedBodyRef,
        expected: &BodyExpectation,
        offset: u64,
        max_bytes: u32,
    ) -> Result<Vec<u8>, CacheError>;
    /// Remove only the cache-specific original entity under its fixed held
    /// parent. Compare the record's expected len/SHA, not a path-only match.
    /// Corrupt bytes may be discarded only after that ownership proof; the
    /// original transfer journal/acceptance/receipt must remain untouched.
    fn remove_owned(
        &self,
        body: &CompletedBodyRef,
        expected: &BodyExpectation,
    ) -> Result<(), CacheError>;
}
