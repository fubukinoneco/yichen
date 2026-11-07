//! Rust-only adapter to the original native cache-purpose receiver and bound
//! manifest IO. No paths, alternate byte channel, or filesystem bypass.
use std::sync::Arc;

use yichen_interconnect::client::ClientError;

use crate::native_files::{AppearanceReceive, CompletedCacheRequest, NativeCacheFiles, NativeFileConfig};

use super::{
    BodyExpectation, CacheError, CacheReadAuthority, CacheReceiveIntent, CacheReceiveOrigin,
    CompletedBodyRef, NativeAppearanceAuthority, NativeAppearanceRead, ReceivedBodyStorage,
    authority::{AppearanceActivity, client_error},
    storage::{MAX_MANIFEST_BYTES, MAX_READ_BYTES},
};

pub(crate) struct NativeCacheBodyPort {
    files: NativeCacheFiles,
    activity: AppearanceActivity,
    storage_owner: String,
}

pub(crate) struct NativeCacheReceiveOutcome {
    pub body: CompletedBodyRef,
    // This is an actual driver fact, not permission, completion of drain, or
    // an instruction to replace/cancel the accepted original task.
    pub resources_draining: bool,
}

pub(crate) struct NativeReceivedBodyStorage {
    body: NativeCacheBodyPort,
}

impl NativeReceivedBodyStorage {
    /// The Core owner must use controlled_reopen when replacing an existing
    /// cache instance. A new port cannot revive an old failed writer/snapshot.
    pub(crate) fn from_authority(
        authority: &NativeAppearanceAuthority,
        trusted_config: NativeFileConfig,
    ) -> Result<Arc<Self>, CacheError> {
        Ok(Arc::new(Self {
            body: NativeCacheBodyPort::from_authority(authority, trusted_config)?,
        }))
    }

    pub(crate) fn receive(
        &self,
        authority: &NativeAppearanceAuthority,
        read: &NativeAppearanceRead,
        intent: &CacheReceiveIntent,
        origin: CacheReceiveOrigin,
    ) -> Result<NativeCacheReceiveOutcome, CacheError> {
        self.body.receive(authority, read, intent, origin)
    }
}

impl ReceivedBodyStorage for NativeReceivedBodyStorage {
    fn owner_id(&self) -> &str {
        self.body.storage_owner()
    }

    fn load_manifest(&self) -> Result<Option<Vec<u8>>, CacheError> {
        let bytes = self
            .body
            .files
            .load_cache_manifest()
            .map_err(manifest_error)?;
        if let Some(bytes) = &bytes {
            manifest_limit(bytes.len())?;
        }
        Ok(bytes)
    }

    fn replace_manifest(&self, bytes: &[u8]) -> Result<(), CacheError> {
        manifest_limit(bytes.len())?;
        // Original native CAS/ACK/readback owns durable completion. Errors do
        // not create another port, reload a sequence, or replay old bytes.
        self.body
            .files
            .replace_cache_manifest(bytes)
            .map_err(manifest_error)
    }

    fn inspect(
        &self,
        body: &CompletedBodyRef,
        expected: &BodyExpectation,
    ) -> Result<(), CacheError> {
        self.body.inspect(body, expected)
    }

    fn read_range(
        &self,
        body: &CompletedBodyRef,
        expected: &BodyExpectation,
        offset: u64,
        max_bytes: u32,
    ) -> Result<Vec<u8>, CacheError> {
        self.body.read_range(body, expected, offset, max_bytes)
    }

    fn remove_owned(
        &self,
        body: &CompletedBodyRef,
        expected: &BodyExpectation,
    ) -> Result<(), CacheError> {
        self.body.remove_owned(body, expected)
    }
}

fn manifest_limit(bytes: usize) -> Result<(), CacheError> {
    if bytes == 0 {
        return Err(CacheError::InvalidManifest);
    }
    if bytes > MAX_MANIFEST_BYTES {
        return Err(CacheError::Limited);
    }
    Ok(())
}

fn manifest_error(error: ClientError) -> CacheError {
    match client_error(error) {
        CacheError::InvalidRead => CacheError::InvalidManifest,
        error => error,
    }
}

impl NativeCacheBodyPort {
    pub(crate) fn from_authority(
        authority: &NativeAppearanceAuthority,
        trusted_config: NativeFileConfig,
    ) -> Result<Self, CacheError> {
        let (files, activity) = authority.native_body_files(trusted_config)?;
        let storage_owner = files.storage_owner().to_owned();
        if storage_owner != authority.storage_owner() {
            return Err(CacheError::OwnerChanged);
        }
        Ok(Self {
            files,
            activity,
            storage_owner,
        })
    }

    pub(crate) fn storage_owner(&self) -> &str {
        &self.storage_owner
    }

    pub(crate) fn receive(
        &self,
        authority: &NativeAppearanceAuthority,
        read: &NativeAppearanceRead,
        intent: &CacheReceiveIntent,
        origin: CacheReceiveOrigin,
    ) -> Result<NativeCacheReceiveOutcome, CacheError> {
        read.validate()?;
        intent.validate(&read.key)?;
        if read.source() != &self.activity.source
            || read.member_id() != self.activity.member_id
            || !read.fence().same_activity(&self.activity.fence)
            || authority.storage_owner() != self.storage_owner
        {
            return Err(CacheError::ContextChanged);
        }
        // Actual original metadata authorization, not locator/current session
        // alone, must qualify the same object before any canonical enqueue.
        if authority.current_read(read)? != *read {
            return Err(CacheError::ContextChanged);
        }
        let expected = intent.expected();
        let actual = self
            .files
            .receive_appearance(
                AppearanceReceive {
                    operation_id: intent.operation_id(),
                    cache_object_id: intent.cache_object_id(),
                    source: &expected.source,
                    total_bytes: expected.total_bytes,
                    sha256: &expected.sha256,
                    target_member_id: read.target_member_id(),
                    publication_version: read.publication_version(),
                    asset_id: read.asset_id(),
                },
                origin.recover_original(),
                false,
            )
            .map_err(client_error)?;
        // Only the original HostConfirmed/actual-entity path produces this
        // locator. Subsequent inspect/read/retire still reopens its native proof.
        let body = CompletedBodyRef::from_native_receipt(
            actual.record_id,
            actual.receipt,
            actual.entity_fingerprint,
        )?;
        body.validate_for(&read.key, intent)?;
        Ok(NativeCacheReceiveOutcome {
            body,
            resources_draining: actual.resources_draining,
        })
    }

    pub(crate) fn inspect(
        &self,
        body: &CompletedBodyRef,
        expected: &BodyExpectation,
    ) -> Result<(), CacheError> {
        expected.validate()?;
        self.files
            .inspect(request(body, expected))
            .map_err(client_error)
    }

    pub(crate) fn read_range(
        &self,
        body: &CompletedBodyRef,
        expected: &BodyExpectation,
        offset: u64,
        max_bytes: u32,
    ) -> Result<Vec<u8>, CacheError> {
        expected.validate()?;
        if max_bytes == 0 || max_bytes > MAX_READ_BYTES || offset > expected.total_bytes {
            return Err(CacheError::InvalidRead);
        }
        self.files
            .read_range(request(body, expected), offset, max_bytes)
            .map_err(client_error)
    }

    pub(crate) fn remove_owned(
        &self,
        body: &CompletedBodyRef,
        expected: &BodyExpectation,
    ) -> Result<(), CacheError> {
        expected.validate()?;
        self.files
            .remove_owned(request(body, expected))
            .map_err(client_error)
    }
}

fn request<'a>(
    body: &'a CompletedBodyRef,
    expected: &'a BodyExpectation,
) -> CompletedCacheRequest<'a> {
    CompletedCacheRequest {
        record_id: body.record_id(),
        receipt: body.receipt(),
        entity_fingerprint: body.entity_fingerprint(),
        source: &expected.source,
        total_bytes: expected.total_bytes,
        sha256: &expected.sha256,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{
        TransferActor, TransferCommitReceipt, TransferCommitStatus, TransferObjectRef,
        UnifiedTransferIdentity,
    };

    #[test]
    fn native_manifest_adapter_bounds_original_payload_without_retry_or_extra_format() {
        assert_eq!(manifest_limit(0), Err(CacheError::InvalidManifest));
        assert_eq!(manifest_limit(MAX_MANIFEST_BYTES), Ok(()));
        assert_eq!(
            manifest_limit(MAX_MANIFEST_BYTES + 1),
            Err(CacheError::Limited)
        );
    }

    #[test]
    fn original_native_request_carries_whole_locator_receipt_and_expected_tuple_not_record_id_only()
    {
        let receipt = TransferCommitReceipt {
            identity: UnifiedTransferIdentity {
                protocol_version: 1,
                source_id: "1".repeat(32),
                transfer_id: "2".repeat(64),
                idempotency_key: "3".repeat(32),
            },
            status: TransferCommitStatus::Committed,
            object: TransferObjectRef {
                domain: "system.local_file_manager".into(),
                object_id: "4".repeat(64),
                version: "5".repeat(64),
                binding_generation: 1,
            },
            storage_owner: "6".repeat(64),
            actor: TransferActor::ServerMember {
                member_id: "7".repeat(32),
                device_id: "8".repeat(32),
            },
            size_bytes: 123,
            sha256: "9".repeat(64),
            receipt_id: "a".repeat(64),
        };
        let body =
            CompletedBodyRef::from_native_receipt("b".repeat(64), receipt.clone(), "c".repeat(64))
                .unwrap();
        let expected = BodyExpectation {
            source: TransferObjectRef {
                domain: "pixel.appearance".into(),
                object_id: "d".repeat(64),
                version: receipt.sha256.clone(),
                binding_generation: 1,
            },
            total_bytes: receipt.size_bytes,
            sha256: receipt.sha256.clone(),
        };
        let bound = request(&body, &expected);
        assert_eq!(bound.record_id, body.record_id());
        assert_eq!(bound.receipt, &receipt);
        assert_eq!(bound.entity_fingerprint, body.entity_fingerprint());
        assert_eq!(bound.source, &expected.source);
        assert_eq!(
            (bound.total_bytes, bound.sha256),
            (123, expected.sha256.as_str())
        );
        // This proves adapter field wiring only, not HostConfirmed/native IO.
    }
}
