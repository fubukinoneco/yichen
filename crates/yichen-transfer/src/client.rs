//! Receiver facts, never aggregate progress, determine which network ranges can
//! be skipped. These cursors are ephemeral; the original journal remains owner.
use std::collections::BTreeMap;

use sha2::{Digest, Sha256};
use yichen_contracts::{
    TransferDirection, TransferVerifiedRangesPage, UnifiedTransferDescriptor,
    VerifiedTransferChunk,
};

use crate::core::{CoreError, CoreLimits, TransferSource};
use crate::integrity::{hex, sha256};

pub struct UploadChunk {
    pub offset: u64,
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub already_verified: bool,
}

/// A frozen revision's exact receiver checkpoints. A changed revision requires
/// a fresh query/page sequence; no prefix is inferred from byte counters.
pub struct UploadCursor {
    descriptor: UnifiedTransferDescriptor,
    verified: BTreeMap<u64, VerifiedTransferChunk>,
    offset: u64,
    digest: Sha256,
}

impl UploadCursor {
    pub fn from_verified_pages(
        descriptor: &UnifiedTransferDescriptor,
        revision: u64,
        limits: CoreLimits,
        mut page: impl FnMut(Option<u64>) -> Result<TransferVerifiedRangesPage, CoreError>,
    ) -> Result<Self, CoreError> {
        limits.validate(descriptor)?;
        if descriptor.direction != TransferDirection::Upload || revision == 0 {
            return Err(CoreError::InvalidContract);
        }
        let mut verified = BTreeMap::new();
        let mut after = None;
        loop {
            let current = page(after)?;
            current.validate().map_err(|_| CoreError::InvalidContract)?;
            if current.identity != descriptor.identity || current.revision != revision {
                return Err(CoreError::Conflict);
            }
            for chunk in current.chunks {
                if after.is_some_and(|offset| chunk.offset <= offset)
                    || descriptor.chunk_length(chunk.offset).ok() != Some(chunk.length)
                    || verified.len() >= limits.max_chunks as usize
                    || verified.insert(chunk.offset, chunk).is_some()
                {
                    return Err(CoreError::InvalidContract);
                }
            }
            match current.next_after_offset {
                Some(next) if Some(next) != after && verified.last_key_value().map(|(offset, _)| *offset) == Some(next) => after = Some(next),
                Some(_) => return Err(CoreError::InvalidContract),
                None => break,
            }
        }
        Ok(Self { descriptor: descriptor.clone(), verified, offset: 0, digest: Sha256::new() })
    }

    /// Even a skipped range is checked against the held immutable local source.
    /// The bytes are not a new receiver proof and are never sent for known ranges.
    pub fn read_next(&mut self, source: &mut dyn TransferSource) -> Result<Option<UploadChunk>, CoreError> {
        let snapshot = source.describe()?;
        if snapshot.object != self.descriptor.source || snapshot.total_bytes != self.descriptor.total_bytes {
            return Err(CoreError::Conflict);
        }
        if self.offset == self.descriptor.total_bytes { return Ok(None); }
        let length = self.descriptor.chunk_length(self.offset).map_err(|_| CoreError::InvalidContract)?;
        let bytes = source.read_chunk(&self.descriptor.source, self.offset, length)?;
        if bytes.len() != length as usize { return Err(CoreError::Integrity); }
        let digest = sha256(&bytes);
        let already_verified = match self.verified.get(&self.offset) {
            Some(chunk) if chunk.length == length && chunk.sha256 == digest => true,
            Some(_) => return Err(CoreError::Integrity),
            None => false,
        };
        let current = source.describe()?;
        if current != snapshot { return Err(CoreError::Conflict); }
        self.digest.update(&bytes);
        let offset = self.offset;
        self.offset += u64::from(length);
        Ok(Some(UploadChunk { offset, bytes, sha256: digest, already_verified }))
    }

    pub fn completed_sha256(self) -> Result<String, CoreError> {
        if self.offset != self.descriptor.total_bytes { return Err(CoreError::InvalidState); }
        let digest = hex(&self.digest.finalize());
        if self.descriptor.expected_sha256.as_ref().is_some_and(|expected| *expected != digest) {
            return Err(CoreError::Integrity);
        }
        Ok(digest)
    }
}
