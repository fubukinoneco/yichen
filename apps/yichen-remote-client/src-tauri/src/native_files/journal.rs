use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

const MAGIC: &[u8; 8] = b"YCRFIL01";
const HEADER: usize = 84;
pub(super) const MAX_PAYLOAD: usize = 64 * 1024;
pub(super) const MAX_RECORD_BYTES: u64 = 32 * 1024 * 1024;
const MAX_FRAMES: u64 = 65_536 + 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecordError {
    Unavailable,
    Quarantined,
    Limited,
    Invalid,
}

/// Production implementations use worker-held private files. Returning an
/// error from append_sync does not establish that its write had no effect.
pub(super) trait RecordStorage {
    fn length(&self) -> Result<u64, RecordError>;
    fn read_exact(&mut self, offset: u64, length: u32) -> Result<Vec<u8>, RecordError>;
    fn append_sync(&mut self, offset: u64, bytes: &[u8]) -> Result<(), RecordError>;
}

pub(super) struct Journal<S> {
    storage: S,
    offset: u64,
    sequence: u64,
    previous: [u8; 32],
    poisoned: bool,
}

impl<S: RecordStorage> Journal<S> {
    pub(super) fn create(storage: S) -> Result<Self, RecordError> {
        if storage.length()? != 0 { return Err(RecordError::Quarantined); }
        Ok(Self { storage, offset: 0, sequence: 0, previous: [0; 32], poisoned: false })
    }

    /// Replay is one bounded linear pass. A torn tail is not truncated or
    /// interpreted as a safe prefix, because it can contain an effect intent.
    pub(super) fn recover<E: DeserializeOwned>(mut storage: S,
        mut consume: impl FnMut(E) -> Result<(), RecordError>) -> Result<Self, RecordError> {
        let length = storage.length()?;
        if length == 0 || length > MAX_RECORD_BYTES { return Err(RecordError::Quarantined); }
        let mut offset = 0;
        let mut sequence = 0;
        let mut previous = [0; 32];
        while offset < length {
            if length - offset < HEADER as u64 || sequence >= MAX_FRAMES {
                return Err(RecordError::Quarantined);
            }
            let header = storage.read_exact(offset, HEADER as u32)?;
            if header.len() != HEADER || &header[..8] != MAGIC
                || header[20..52] != previous {
                return Err(RecordError::Quarantined);
            }
            let current = u64::from_le_bytes(header[8..16].try_into().map_err(|_| RecordError::Quarantined)?);
            let count = u32::from_le_bytes(header[16..20].try_into().map_err(|_| RecordError::Quarantined)?) as usize;
            if current != sequence + 1 || count == 0 || count > MAX_PAYLOAD
                || length - offset - (HEADER as u64) < count as u64 {
                return Err(RecordError::Quarantined);
            }
            let payload = storage.read_exact(offset + HEADER as u64, count as u32)?;
            if payload.len() != count { return Err(RecordError::Quarantined); }
            let digest = checksum(&header[..52], &payload);
            if header[52..84] != digest { return Err(RecordError::Quarantined); }
            let event = serde_json::from_slice(&payload).map_err(|_| RecordError::Quarantined)?;
            consume(event).map_err(|_| RecordError::Quarantined)?;
            previous = digest;
            sequence = current;
            offset += (HEADER + count) as u64;
        }
        if storage.length()? != length { return Err(RecordError::Quarantined); }
        Ok(Self { storage, offset, sequence, previous, poisoned: false })
    }

    /// Callers validate the transition before writing, and publish their new
    /// in-memory facts only after this returns. No retry after an unknown write.
    pub(super) fn append<E: Serialize>(&mut self, event: &E) -> Result<(), RecordError> {
        if self.poisoned { return Err(RecordError::Quarantined); }
        let payload = serde_json::to_vec(event).map_err(|_| RecordError::Invalid)?;
        if payload.is_empty() || payload.len() > MAX_PAYLOAD || self.sequence >= MAX_FRAMES {
            return Err(RecordError::Limited);
        }
        let end = self.offset.checked_add((HEADER + payload.len()) as u64)
            .filter(|end| *end <= MAX_RECORD_BYTES).ok_or(RecordError::Limited)?;
        if self.storage.length()? != self.offset {
            self.poisoned = true;
            return Err(RecordError::Quarantined);
        }
        let mut frame = Vec::with_capacity(HEADER + payload.len());
        frame.extend_from_slice(MAGIC);
        frame.extend_from_slice(&(self.sequence + 1).to_le_bytes());
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(&self.previous);
        let digest = checksum(&frame, &payload);
        frame.extend_from_slice(&digest);
        frame.extend_from_slice(&payload);
        // Poison before crossing the effect boundary, including IO panic paths.
        self.poisoned = true;
        self.storage.append_sync(self.offset, &frame)?;
        if self.storage.length()? != end { return Err(RecordError::Quarantined); }
        self.offset = end;
        self.sequence += 1;
        self.previous = digest;
        self.poisoned = false;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn into_storage(self) -> S { self.storage }
}

fn checksum(header: &[u8], payload: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(header);
    hash.update(payload);
    hash.finalize().into()
}
