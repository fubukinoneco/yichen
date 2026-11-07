//! Synchronous, platform-neutral mechanics. Adapters supply trusted current
//! authorization, bounded staging, durable journals and idempotent publication.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    AuthenticatedTransferContext, ContractValidationError, ErrorCategory, ErrorEnvelope,
    ErrorSeverity, Retryability, TransferCommitReceipt, TransferObjectRef, TransferResumeState,
    UnifiedTransferDescriptor, UnifiedTransferState, VerifiedTransferChunk,
    validate_transfer_sha256,
};

use crate::integrity::{hex, sha256};

/// Continuous observed network loss, not task age or a manual pause.
pub const DISCONNECTION_RETENTION_MS: u64 = 12 * 60 * 60 * 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreError {
    InvalidContract,
    InvalidState,
    UnsupportedVersion,
    LimitExceeded,
    AuthorizationDenied,
    Revoked,
    Conflict,
    Integrity,
    Expired,
    SourceUnavailable,
    StorageUnavailable,
    EffectUncertain,
    ReceiptMismatch,
}

impl CoreError {
    /// Only stable codes leave the core. Never include adapter paths, URLs or secrets.
    pub fn envelope(self, trace_id: &str) -> Result<ErrorEnvelope, ContractValidationError> {
        let (code, category) = match self {
            Self::InvalidContract => ("transfer.contract_invalid", ErrorCategory::Validation),
            Self::InvalidState => ("transfer.state_invalid", ErrorCategory::Conflict),
            Self::UnsupportedVersion => ("transfer.version_unsupported", ErrorCategory::Validation),
            Self::LimitExceeded => ("transfer.limit_exceeded", ErrorCategory::RateLimited),
            Self::AuthorizationDenied => (
                "transfer.authorization_denied",
                ErrorCategory::Authorization,
            ),
            Self::Revoked => ("transfer.revoked", ErrorCategory::Authorization),
            Self::Conflict => ("transfer.conflict", ErrorCategory::Conflict),
            Self::Integrity => ("transfer.integrity_failed", ErrorCategory::Integrity),
            Self::Expired => ("transfer.expired", ErrorCategory::Authentication),
            Self::SourceUnavailable => (
                "transfer.source_unavailable",
                ErrorCategory::DependencyUnavailable,
            ),
            Self::StorageUnavailable => (
                "transfer.storage_unavailable",
                ErrorCategory::DependencyUnavailable,
            ),
            Self::EffectUncertain => ("transfer.effect_uncertain", ErrorCategory::Conflict),
            Self::ReceiptMismatch => ("transfer.receipt_mismatch", ErrorCategory::Integrity),
        };
        let retryability = if self.retryable() {
            Retryability::Automatic
        } else {
            Retryability::Never
        };
        ErrorEnvelope::new(
            code,
            category,
            format!("error.{code}"),
            retryability,
            ErrorSeverity::Error,
            trace_id,
        )
    }
    #[must_use]
    pub const fn retryable(self) -> bool {
        matches!(self, Self::SourceUnavailable | Self::StorageUnavailable)
    }
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "transfer.{self:?}")
    }
}
impl std::error::Error for CoreError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorizationPoint {
    Enqueue,
    Admit,
    ReadSource,
    WriteStaging,
    Resume,
    Verify,
    Commit,
    RecoverReceipt,
}

/// Must resolve the session/source/actor against trusted current authority.
/// Serialized context fields and an old enqueue grant are not authorization.
pub trait AuthorizationGuard {
    fn authorize(
        &self,
        context: &AuthenticatedTransferContext,
        descriptor: &UnifiedTransferDescriptor,
        point: AuthorizationPoint,
    ) -> Result<(), CoreError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSnapshot {
    pub object: TransferObjectRef,
    pub total_bytes: u64,
}

pub trait TransferSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError>;
    /// Return exactly the requested range, fenced to this immutable source version.
    fn read_chunk(
        &mut self,
        object: &TransferObjectRef,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError>;
}

pub struct CommitRequest<'a> {
    pub descriptor: &'a UnifiedTransferDescriptor,
    pub staging_id: &'a str,
    pub sha256: &'a str,
}

/// No physical path enters the core. Staging IDs are owned opaque references.
/// Writes must be atomic per chunk, bounded, isolated by descriptor and actor,
/// and durable before a host persists the corresponding checkpoint.
pub trait TransferSink {
    /// Trusted domain binding, not a caller-supplied descriptor/JSON owner.
    /// Module namespaces and storage principals are deliberately independent.
    fn expected_storage_owner(
        &self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<String, CoreError>;
    fn write_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        offset: u64,
        bytes: &[u8],
    ) -> Result<(), CoreError>;
    fn read_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError>;
    /// Read only a persisted checkpoint range during restore. Domain adapters
    /// may recheck Resume instead of normal Verify; old sinks remain conservative.
    fn read_resume_chunk(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        staging_id: &str,
        offset: u64,
        length: u32,
    ) -> Result<Vec<u8>, CoreError> {
        self.read_chunk(descriptor, staging_id, offset, length)
    }
    /// Qualify checkpoint disclosure without reading or changing staging bytes.
    /// This is current Resume authority, not ordinary byte or Verify authority.
    fn qualify_resume(
        &self,
        _descriptor: &UnifiedTransferDescriptor,
        _staging_id: &str,
        _context: &AuthenticatedTransferContext,
    ) -> Result<(), CoreError> {
        Err(CoreError::SourceUnavailable)
    }
    /// Current live-write qualification without body IO or a state transition.
    /// Ticket issuance must not substitute scope or staging ownership for this.
    fn qualify_current_write(
        &self,
        _descriptor: &UnifiedTransferDescriptor,
        _staging_id: &str,
        _context: &AuthenticatedTransferContext,
    ) -> Result<(), CoreError> {
        Err(CoreError::SourceUnavailable)
    }
    /// The domain owner must reauthorize inside its effect lock, check target
    /// version/generation, verify stored content, and publish idempotently.
    /// Persist the receipt with the effect. A lost ACK returns EffectUncertain.
    fn commit(
        &mut self,
        request: CommitRequest<'_>,
        context: &AuthenticatedTransferContext,
        guard: &dyn AuthorizationGuard,
    ) -> Result<TransferCommitReceipt, CoreError>;
    /// A missing receipt is not permission to replay an uncertain effect.
    fn lookup_receipt(
        &mut self,
        descriptor: &UnifiedTransferDescriptor,
        context: &AuthenticatedTransferContext,
    ) -> Result<Option<TransferCommitReceipt>, CoreError>;
}

#[derive(Debug, Clone, Copy)]
pub struct CoreLimits {
    pub max_object_bytes: u64,
    pub max_chunks: u32,
    pub max_chunk_bytes: u32,
}

impl Default for CoreLimits {
    fn default() -> Self {
        Self {
            max_object_bytes: 64 * 1024 * 1024 * 1024,
            max_chunks: 65_536,
            max_chunk_bytes: 1_048_576,
        }
    }
}

impl CoreLimits {
    pub(crate) fn validate(self, descriptor: &UnifiedTransferDescriptor) -> Result<(), CoreError> {
        descriptor
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        if self.max_chunks == 0
            || self.max_chunk_bytes == 0
            || descriptor.total_bytes > self.max_object_bytes
            || descriptor.chunk_bytes > self.max_chunk_bytes
            || descriptor
                .total_bytes
                .div_ceil(u64::from(descriptor.chunk_bytes))
                > u64::from(self.max_chunks)
        {
            return Err(CoreError::LimitExceeded);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkAcceptance {
    Stored,
    Duplicate,
}

/// Constant-size journal state. Chunk evidence is persisted incrementally by
/// the host; taking a full checkpoint is reserved for bounded restoration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferSessionProgress {
    pub state: UnifiedTransferState,
    pub verified_bytes: u64,
    pub verified_chunk_count: u32,
    pub verified_sha256: Option<String>,
}

impl TransferSessionProgress {
    pub fn validate(&self, descriptor: &UnifiedTransferDescriptor) -> Result<(), CoreError> {
        descriptor
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        if self.verified_bytes > descriptor.total_bytes
            || u64::from(self.verified_chunk_count)
                > descriptor
                    .total_bytes
                    .div_ceil(u64::from(descriptor.chunk_bytes))
            || (self.verified_bytes == 0) != (self.verified_chunk_count == 0)
        {
            return Err(CoreError::InvalidContract);
        }
        if let Some(digest) = &self.verified_sha256 {
            validate_transfer_sha256(digest).map_err(|_| CoreError::InvalidContract)?;
            if self.verified_bytes != descriptor.total_bytes {
                return Err(CoreError::InvalidContract);
            }
        }
        if matches!(
            self.state,
            UnifiedTransferState::Committing
                | UnifiedTransferState::Completed
                | UnifiedTransferState::EffectUncertain
        ) && self.verified_sha256.is_none()
        {
            return Err(CoreError::InvalidContract);
        }
        Ok(())
    }
}

pub struct TransferSession {
    descriptor: UnifiedTransferDescriptor,
    context: AuthenticatedTransferContext,
    staging_id: String,
    expires_at_unix_ms: u64,
    state: UnifiedTransferState,
    chunks: BTreeMap<u64, VerifiedTransferChunk>,
    verified_bytes: u64,
    first_missing_offset: u64,
    sequential: Option<Sha256>,
    sequential_bytes: u64,
    verified_sha256: Option<String>,
    receipt: Option<TransferCommitReceipt>,
}

impl TransferSession {
    pub fn enqueue(
        descriptor: UnifiedTransferDescriptor,
        context: AuthenticatedTransferContext,
        staging_id: String,
        expires_at_unix_ms: u64,
        now_unix_ms: u64,
        limits: CoreLimits,
        guard: &dyn AuthorizationGuard,
    ) -> Result<Self, CoreError> {
        limits.validate(&descriptor)?;
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        if context.source_id != descriptor.identity.source_id {
            return Err(CoreError::Conflict);
        }
        let checkpoint = TransferResumeState {
            descriptor: descriptor.clone(),
            actor: context.actor.clone(),
            staging_id: staging_id.clone(),
            state: UnifiedTransferState::Queued,
            verified_chunks: Vec::new(),
            verified_sha256: None,
            expires_at_unix_ms,
        };
        checkpoint
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        if now_unix_ms >= expires_at_unix_ms {
            return Err(CoreError::Expired);
        }
        guard.authorize(&context, &descriptor, AuthorizationPoint::Enqueue)?;
        Ok(Self {
            descriptor,
            context,
            staging_id,
            expires_at_unix_ms,
            state: UnifiedTransferState::Queued,
            chunks: BTreeMap::new(),
            verified_bytes: 0,
            first_missing_offset: 0,
            sequential: Some(Sha256::new()),
            sequential_bytes: 0,
            verified_sha256: None,
            receipt: None,
        })
    }

    /// Rehydrate data only after current trust, same actor/device, object fences
    /// and each persisted range have been checked. A refreshed session is allowed.
    pub fn restore(
        checkpoint: TransferResumeState,
        descriptor: UnifiedTransferDescriptor,
        context: AuthenticatedTransferContext,
        now_unix_ms: u64,
        limits: CoreLimits,
        guard: &dyn AuthorizationGuard,
        source: &dyn TransferSource,
        sink: &mut dyn TransferSink,
    ) -> Result<Self, CoreError> {
        limits.validate(&descriptor)?;
        checkpoint
            .validate()
            .map_err(|_| CoreError::InvalidContract)?;
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        if checkpoint.descriptor != descriptor
            || checkpoint.actor != context.actor
            || context.source_id != descriptor.identity.source_id
        {
            return Err(CoreError::Conflict);
        }
        if now_unix_ms >= checkpoint.expires_at_unix_ms {
            return Err(CoreError::Expired);
        }
        if matches!(
            checkpoint.state,
            UnifiedTransferState::Completed
                | UnifiedTransferState::Failed
                | UnifiedTransferState::Cancelled
                | UnifiedTransferState::Revoked
        ) {
            return Err(CoreError::InvalidState);
        }
        guard.authorize(&context, &descriptor, AuthorizationPoint::Resume)?;
        let uncertain = matches!(
            checkpoint.state,
            UnifiedTransferState::Committing | UnifiedTransferState::EffectUncertain
        );
        let verified_bytes = checkpoint
            .verified_chunks
            .iter()
            .map(|chunk| u64::from(chunk.length))
            .sum();
        let mut session = Self {
            descriptor,
            context,
            staging_id: checkpoint.staging_id,
            expires_at_unix_ms: checkpoint.expires_at_unix_ms,
            state: if uncertain {
                UnifiedTransferState::EffectUncertain
            } else if checkpoint.state == UnifiedTransferState::Transferring {
                UnifiedTransferState::Transferring
            } else {
                UnifiedTransferState::Admitted
            },
            chunks: checkpoint
                .verified_chunks
                .into_iter()
                .map(|chunk| (chunk.offset, chunk))
                .collect(),
            verified_bytes,
            first_missing_offset: 0,
            sequential: None,
            sequential_bytes: 0,
            verified_sha256: checkpoint.verified_sha256,
            receipt: None,
        };
        session.advance_missing_offset();
        if !uncertain {
            session.check_source(source)?;
            for chunk in session.chunks.values() {
                guard.authorize(
                    &session.context,
                    &session.descriptor,
                    AuthorizationPoint::Resume,
                )?;
                let bytes = sink.read_resume_chunk(
                    &session.descriptor,
                    &session.staging_id,
                    chunk.offset,
                    chunk.length,
                )?;
                if bytes.len() != chunk.length as usize || sha256(&bytes) != chunk.sha256 {
                    return Err(CoreError::Integrity);
                }
                guard.authorize(
                    &session.context,
                    &session.descriptor,
                    AuthorizationPoint::Resume,
                )?;
            }
            session.verified_sha256 = None;
        }
        Ok(session)
    }

    #[must_use]
    pub fn state(&self) -> UnifiedTransferState {
        self.state
    }
    #[must_use]
    pub fn descriptor(&self) -> &UnifiedTransferDescriptor {
        &self.descriptor
    }
    #[must_use]
    pub fn completed_bytes(&self) -> u64 {
        self.verified_bytes
    }
    #[must_use]
    pub fn receipt(&self) -> Option<&TransferCommitReceipt> {
        self.receipt.as_ref()
    }
    #[must_use]
    pub fn checkpoint(&self) -> TransferResumeState {
        TransferResumeState {
            descriptor: self.descriptor.clone(),
            actor: self.context.actor.clone(),
            staging_id: self.staging_id.clone(),
            state: self.state,
            verified_chunks: self.chunks.values().cloned().collect(),
            verified_sha256: self.verified_sha256.clone(),
            expires_at_unix_ms: self.expires_at_unix_ms,
        }
    }

    pub fn extend_technical_lease(&mut self, expiry: u64, now: u64,
        guard: &dyn AuthorizationGuard) -> Result<(), CoreError> {
        if !matches!(self.state, UnifiedTransferState::Queued | UnifiedTransferState::Admitted
            | UnifiedTransferState::Transferring | UnifiedTransferState::Paused | UnifiedTransferState::Disconnected) {
            return Err(CoreError::InvalidState);
        }
        if expiry <= now || expiry < self.expires_at_unix_ms { return Err(CoreError::InvalidContract); }
        // This deliberately does not treat an old technical lease as current
        // authority. The real domain must independently approve fresh Resume.
        guard.authorize(&self.context, &self.descriptor, AuthorizationPoint::Resume)?;
        self.expires_at_unix_ms = expiry;
        Ok(())
    }

    #[must_use]
    pub fn progress(&self) -> TransferSessionProgress {
        TransferSessionProgress {
            state: self.state,
            verified_bytes: self.verified_bytes,
            verified_chunk_count: self.chunks.len() as u32,
            verified_sha256: self.verified_sha256.clone(),
        }
    }

    #[must_use]
    pub fn verified_chunk(&self, offset: u64) -> Option<&VerifiedTransferChunk> {
        self.chunks.get(&offset)
    }

    #[must_use]
    pub fn next_missing_offset(&self) -> Option<u64> {
        (self.first_missing_offset < self.descriptor.total_bytes)
            .then_some(self.first_missing_offset)
    }

    pub fn admit(
        &mut self,
        now_unix_ms: u64,
        guard: &dyn AuthorizationGuard,
    ) -> Result<(), CoreError> {
        if self.state != UnifiedTransferState::Queued {
            return Err(CoreError::InvalidState);
        }
        self.authorize(now_unix_ms, guard, AuthorizationPoint::Admit)?;
        self.state = UnifiedTransferState::Admitted;
        Ok(())
    }

    pub fn pause(&mut self, disconnected: bool) -> Result<(), CoreError> {
        if !matches!(
            self.state,
            UnifiedTransferState::Queued
                | UnifiedTransferState::Admitted
                | UnifiedTransferState::Transferring
        ) {
            return Err(CoreError::InvalidState);
        }
        self.state = if disconnected {
            UnifiedTransferState::Disconnected
        } else {
            UnifiedTransferState::Paused
        };
        Ok(())
    }

    pub fn cancel(&mut self) -> Result<(), CoreError> {
        if matches!(
            self.state,
            UnifiedTransferState::Committing
                | UnifiedTransferState::Completed
                | UnifiedTransferState::EffectUncertain
        ) {
            return Err(CoreError::InvalidState);
        }
        self.state = UnifiedTransferState::Cancelled;
        Ok(())
    }

    pub fn receive_chunk(
        &mut self,
        source_version: &str,
        offset: u64,
        bytes: &[u8],
        expected_sha256: &str,
        now_unix_ms: u64,
        guard: &dyn AuthorizationGuard,
        sink: &mut dyn TransferSink,
    ) -> Result<ChunkAcceptance, CoreError> {
        self.ensure_transferring()?;
        self.authorize(now_unix_ms, guard, AuthorizationPoint::WriteStaging)?;
        if source_version != self.descriptor.source.version {
            return Err(CoreError::Conflict);
        }
        let length = self
            .descriptor
            .chunk_length(offset)
            .map_err(|_| CoreError::InvalidContract)?;
        if bytes.len() != length as usize {
            return Err(CoreError::Integrity);
        }
        validate_transfer_sha256(expected_sha256).map_err(|_| CoreError::InvalidContract)?;
        let digest = sha256(bytes);
        if digest != expected_sha256 {
            return Err(CoreError::Integrity);
        }
        if let Some(previous) = self.chunks.get(&offset) {
            return if previous.sha256 == digest {
                Ok(ChunkAcceptance::Duplicate)
            } else {
                Err(CoreError::Conflict)
            };
        }
        sink.write_chunk(&self.descriptor, &self.staging_id, offset, bytes)?;
        if offset == self.sequential_bytes {
            if let Some(hash) = &mut self.sequential {
                hash.update(bytes);
            }
            self.sequential_bytes += u64::from(length);
        } else {
            self.sequential = None;
        }
        self.chunks.insert(
            offset,
            VerifiedTransferChunk {
                offset,
                length,
                sha256: digest,
            },
        );
        self.verified_bytes += u64::from(length);
        self.advance_missing_offset();
        self.state = UnifiedTransferState::Transferring;
        Ok(ChunkAcceptance::Stored)
    }

    /// Read one missing block and yield to the scheduler at the block boundary.
    pub fn transfer_next(
        &mut self,
        now_unix_ms: u64,
        guard: &dyn AuthorizationGuard,
        source: &mut dyn TransferSource,
        sink: &mut dyn TransferSink,
    ) -> Result<bool, CoreError> {
        self.ensure_transferring()?;
        self.authorize(now_unix_ms, guard, AuthorizationPoint::ReadSource)?;
        self.check_source(source)?;
        let Some(offset) = self.next_missing_offset() else {
            return Ok(false);
        };
        let length = self
            .descriptor
            .chunk_length(offset)
            .map_err(|_| CoreError::InvalidContract)?;
        let bytes = source.read_chunk(&self.descriptor.source, offset, length)?;
        self.check_source(source)?;
        let version = self.descriptor.source.version.clone();
        self.receive_chunk(
            &version,
            offset,
            &bytes,
            &sha256(&bytes),
            now_unix_ms,
            guard,
            sink,
        )?;
        Ok(true)
    }

    /// The digest must come from an authenticated end-of-stream or immutable
    /// source descriptor, never from an untrusted UI progress report.
    pub fn verify(
        &mut self,
        source_sha256: &str,
        now_unix_ms: u64,
        guard: &dyn AuthorizationGuard,
        source: &dyn TransferSource,
        sink: &mut dyn TransferSink,
    ) -> Result<String, CoreError> {
        validate_transfer_sha256(source_sha256).map_err(|_| CoreError::InvalidContract)?;
        self.verify_inner(Some(source_sha256), now_unix_ms, guard, source, sink)
    }

    /// Authenticated sender chunk digests are already part of the stored block
    /// evidence. Without a sender whole-file digest, verify every stored block
    /// in one ordered readback and report the receiver's whole-file digest only.
    pub fn verify_received(
        &mut self,
        now_unix_ms: u64,
        guard: &dyn AuthorizationGuard,
        source: &dyn TransferSource,
        sink: &mut dyn TransferSink,
    ) -> Result<String, CoreError> {
        self.sequential = None;
        self.verify_inner(None, now_unix_ms, guard, source, sink)
    }

    fn verify_inner(
        &mut self,
        source_sha256: Option<&str>,
        now_unix_ms: u64,
        guard: &dyn AuthorizationGuard,
        source: &dyn TransferSource,
        sink: &mut dyn TransferSink,
    ) -> Result<String, CoreError> {
        self.ensure_transferring()?;
        self.authorize(now_unix_ms, guard, AuthorizationPoint::Verify)?;
        self.check_source(source)?;
        if self.completed_bytes() != self.descriptor.total_bytes {
            return Err(CoreError::Integrity);
        }
        self.state = UnifiedTransferState::Verifying;
        let digest = match self.compute_whole_digest(now_unix_ms, guard, sink) {
            Ok(digest) => digest,
            Err(error) => {
                self.state = if error == CoreError::Revoked {
                    UnifiedTransferState::Revoked
                } else {
                    UnifiedTransferState::Failed
                };
                return Err(error);
            }
        };
        if source_sha256.is_some_and(|source_hash| digest != source_hash)
            || self
                .descriptor
                .expected_sha256
                .as_ref()
                .is_some_and(|expected| expected != &digest)
        {
            self.state = UnifiedTransferState::Failed;
            return Err(CoreError::Integrity);
        }
        self.verified_sha256 = Some(digest.clone());
        Ok(digest)
    }

    pub fn commit(
        &mut self,
        now_unix_ms: u64,
        guard: &dyn AuthorizationGuard,
        source: &dyn TransferSource,
        sink: &mut dyn TransferSink,
    ) -> Result<TransferCommitReceipt, CoreError> {
        if self.state != UnifiedTransferState::Verifying || self.verified_sha256.is_none() {
            return Err(CoreError::InvalidState);
        }
        self.authorize(now_unix_ms, guard, AuthorizationPoint::Commit)?;
        self.check_source(source)?;
        let storage_owner = sink.expected_storage_owner(&self.descriptor, &self.context)?;
        self.state = UnifiedTransferState::Committing;
        let result = sink.commit(
            CommitRequest {
                descriptor: &self.descriptor,
                staging_id: &self.staging_id,
                sha256: self
                    .verified_sha256
                    .as_deref()
                    .ok_or(CoreError::InvalidState)?,
            },
            &self.context,
            guard,
        );
        match result {
            Ok(receipt) => self.accept_receipt(receipt, &storage_owner),
            Err(error) => {
                self.state = match error {
                    CoreError::EffectUncertain => UnifiedTransferState::EffectUncertain,
                    CoreError::Revoked | CoreError::AuthorizationDenied => {
                        UnifiedTransferState::Revoked
                    }
                    _ => UnifiedTransferState::Failed,
                };
                Err(error)
            }
        }
    }

    /// Recovery queries the same idempotency key; it never reruns commit.
    pub fn recover_receipt(
        &mut self,
        now_unix_ms: u64,
        guard: &dyn AuthorizationGuard,
        sink: &mut dyn TransferSink,
    ) -> Result<Option<TransferCommitReceipt>, CoreError> {
        if self.state != UnifiedTransferState::EffectUncertain {
            return Err(CoreError::InvalidState);
        }
        self.authorize(now_unix_ms, guard, AuthorizationPoint::RecoverReceipt)?;
        let storage_owner = sink.expected_storage_owner(&self.descriptor, &self.context)?;
        match sink.lookup_receipt(&self.descriptor, &self.context)? {
            Some(receipt) => self.accept_receipt(receipt, &storage_owner).map(Some),
            None => Ok(None),
        }
    }

    fn accept_receipt(
        &mut self,
        receipt: TransferCommitReceipt,
        storage_owner: &str,
    ) -> Result<TransferCommitReceipt, CoreError> {
        if receipt.validate().is_err()
            || receipt.identity != self.descriptor.identity
            || receipt.actor != self.context.actor
            || receipt.storage_owner != storage_owner
            || receipt.object.domain != self.descriptor.sink.domain
            || receipt.object.object_id != self.descriptor.sink.object_id
            || receipt.object.binding_generation != self.descriptor.sink.binding_generation
            || receipt.size_bytes != self.descriptor.total_bytes
            || Some(&receipt.sha256) != self.verified_sha256.as_ref()
        {
            self.state = UnifiedTransferState::EffectUncertain;
            return Err(CoreError::ReceiptMismatch);
        }
        self.state = UnifiedTransferState::Completed;
        self.receipt = Some(receipt.clone());
        Ok(receipt)
    }

    fn compute_whole_digest(
        &mut self,
        now_unix_ms: u64,
        guard: &dyn AuthorizationGuard,
        sink: &mut dyn TransferSink,
    ) -> Result<String, CoreError> {
        if let Some(hash) = self.sequential.take() {
            return Ok(hex(&hash.finalize()));
        }
        let mut hash = Sha256::new();
        let mut offset = 0;
        for chunk in self.chunks.values() {
            if chunk.offset != offset {
                return Err(CoreError::Integrity);
            }
            guard.authorize(&self.context, &self.descriptor, AuthorizationPoint::Verify)?;
            if now_unix_ms >= self.expires_at_unix_ms {
                return Err(CoreError::Expired);
            }
            let bytes = sink.read_chunk(
                &self.descriptor,
                &self.staging_id,
                chunk.offset,
                chunk.length,
            )?;
            if bytes.len() != chunk.length as usize || sha256(&bytes) != chunk.sha256 {
                return Err(CoreError::Integrity);
            }
            hash.update(&bytes);
            offset += u64::from(chunk.length);
        }
        if offset != self.descriptor.total_bytes {
            return Err(CoreError::Integrity);
        }
        Ok(hex(&hash.finalize()))
    }

    fn ensure_transferring(&self) -> Result<(), CoreError> {
        if !matches!(
            self.state,
            UnifiedTransferState::Admitted | UnifiedTransferState::Transferring
        ) {
            return Err(CoreError::InvalidState);
        }
        Ok(())
    }
    fn advance_missing_offset(&mut self) {
        while let Some(chunk) = self.chunks.get(&self.first_missing_offset) {
            self.first_missing_offset += u64::from(chunk.length);
        }
    }
    fn authorize(
        &mut self,
        now: u64,
        guard: &dyn AuthorizationGuard,
        point: AuthorizationPoint,
    ) -> Result<(), CoreError> {
        if now >= self.expires_at_unix_ms {
            return Err(CoreError::Expired);
        }
        if let Err(error) = guard.authorize(&self.context, &self.descriptor, point) {
            if matches!(error, CoreError::Revoked | CoreError::AuthorizationDenied) {
                self.state = UnifiedTransferState::Revoked;
            }
            return Err(error);
        }
        Ok(())
    }
    fn check_source(&self, source: &dyn TransferSource) -> Result<(), CoreError> {
        let snapshot = source.describe()?;
        if snapshot.object != self.descriptor.source
            || snapshot.total_bytes != self.descriptor.total_bytes
        {
            return Err(CoreError::Conflict);
        }
        Ok(())
    }
}
