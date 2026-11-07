//! Two fixed-size passive state slots prevent connectivity and manual-pause
//! observations from consuming the immutable effect journal's reserved budget.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::journal::RecordError;

pub(super) const SLOT_BYTES: usize = 4096;
pub(super) const STATE_BYTES: u64 = (SLOT_BYTES * 2) as u64;
const HEADER: usize = 52;
const MAGIC: &[u8; 8] = b"YCRSTA01";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct State {
    pub record_id: String,
    pub paused: bool,
    pub disconnected_since: Option<u64>,
    #[serde(default)]
    pub auto_resume_failed_session_sha256: Option<String>,
}

impl State {
    pub(super) fn retirement_due(&self, now: u64) -> bool {
        !self.paused && self.disconnected_since.is_some_and(|since|
            since > 0 && now >= since && now - since >= 12 * 60 * 60 * 1000)
    }
}

pub(super) trait SlotStorage {
    fn length(&self) -> Result<u64, RecordError>;
    fn read(&mut self, offset: u64, length: u32) -> Result<Vec<u8>, RecordError>;
    fn write_sync(&mut self, offset: u64, bytes: &[u8]) -> Result<(), RecordError>;
}

pub(super) struct StateFile<S> {
    storage: S,
    state: State,
    sequence: u64,
    poisoned: bool,
}

/// Unknown maintenance facts do not invalidate the immutable byte/commit
/// record. They withhold automatic resume and cleanup until explicit recovery.
pub(super) enum MaintenanceRecovery<S> {
    Known(StateFile<S>),
    ExplicitResumeRequired,
}

impl<S: SlotStorage> StateFile<S> {
    pub(super) fn load_or_pause(storage: S, record_id: &str) -> Result<MaintenanceRecovery<S>, RecordError> {
        match Self::recover(storage, record_id) {
            Ok(state) => Ok(MaintenanceRecovery::Known(state)),
            Err(RecordError::Quarantined | RecordError::Unavailable) => Ok(MaintenanceRecovery::ExplicitResumeRequired),
            Err(error) => Err(error),
        }
    }
    pub(super) fn create(mut storage: S, state: State) -> Result<Self, RecordError> {
        validate(&state)?;
        if storage.length()? != 0 { return Err(RecordError::Quarantined); }
        let mut initial = vec![0; STATE_BYTES as usize];
        initial[..SLOT_BYTES].copy_from_slice(&encode(&state, 1)?);
        storage.write_sync(0, &initial)?;
        if storage.length()? != STATE_BYTES { return Err(RecordError::Quarantined); }
        Ok(Self { storage, state, sequence: 1, poisoned: false })
    }

    pub(super) fn recover(mut storage: S, record_id: &str) -> Result<Self, RecordError> {
        if storage.length()? != STATE_BYTES { return Err(RecordError::Quarantined); }
        let bytes = storage.read(0, STATE_BYTES as u32)?;
        if bytes.len() != STATE_BYTES as usize { return Err(RecordError::Quarantined); }
        let mut states = Vec::with_capacity(2);
        for slot in bytes.chunks_exact(SLOT_BYTES) {
            if slot.iter().all(|value| *value == 0) { continue; }
            // An invalid newer slot might have cancelled an old expiry clock.
            // Never fall back to the previous slot for destructive cleanup.
            states.push(decode(slot, record_id)?);
        }
        states.sort_by_key(|(sequence, _)| *sequence);
        if states.len() == 2 && states[0].0.checked_add(1) != Some(states[1].0) {
            return Err(RecordError::Quarantined);
        }
        let (sequence, state) = states.pop().ok_or(RecordError::Quarantined)?;
        if states.is_empty() && sequence != 1 { return Err(RecordError::Quarantined); }
        Ok(Self { storage, state, sequence, poisoned: false })
    }

    pub(super) fn state(&self) -> &State { &self.state }

    pub(super) fn store(&mut self, state: State) -> Result<(), RecordError> {
        if self.poisoned { return Err(RecordError::Quarantined); }
        validate(&state)?;
        if state.record_id != self.state.record_id { return Err(RecordError::Invalid); }
        if state == self.state { return Ok(()); }
        let sequence = self.sequence.checked_add(1).ok_or(RecordError::Limited)?;
        let bytes = encode(&state, sequence)?;
        self.poisoned = true;
        self.storage.write_sync(((sequence - 1) % 2) * SLOT_BYTES as u64, &bytes)?;
        if self.storage.length()? != STATE_BYTES { return Err(RecordError::Quarantined); }
        self.sequence = sequence;
        self.state = state;
        self.poisoned = false;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn into_storage(self) -> S { self.storage }
}

fn validate(state: &State) -> Result<(), RecordError> {
    if state.record_id.len() != 64 || !state.record_id.bytes().all(|byte|
        byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)) || state.disconnected_since == Some(0) {
        return Err(RecordError::Invalid);
    }
    if state.auto_resume_failed_session_sha256.as_ref().is_some_and(|sha|
        sha.len() != 64 || !sha.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))) {
        return Err(RecordError::Invalid);
    }
    Ok(())
}

fn encode(state: &State, sequence: u64) -> Result<Vec<u8>, RecordError> {
    let payload = serde_json::to_vec(state).map_err(|_| RecordError::Invalid)?;
    if sequence == 0 || payload.len() > SLOT_BYTES - HEADER { return Err(RecordError::Limited); }
    let mut slot = vec![0; SLOT_BYTES];
    slot[..8].copy_from_slice(MAGIC);
    slot[8..16].copy_from_slice(&sequence.to_le_bytes());
    slot[16..20].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    slot[HEADER..HEADER + payload.len()].copy_from_slice(&payload);
    let mut hash = Sha256::new(); hash.update(&slot[..20]); hash.update(&slot[HEADER..]);
    slot[20..52].copy_from_slice(&hash.finalize());
    Ok(slot)
}

fn decode(slot: &[u8], record_id: &str) -> Result<(u64, State), RecordError> {
    if &slot[..8] != MAGIC { return Err(RecordError::Quarantined); }
    let sequence = u64::from_le_bytes(slot[8..16].try_into().map_err(|_| RecordError::Quarantined)?);
    let count = u32::from_le_bytes(slot[16..20].try_into().map_err(|_| RecordError::Quarantined)?) as usize;
    if sequence == 0 || count == 0 || count > SLOT_BYTES - HEADER { return Err(RecordError::Quarantined); }
    let mut hash = Sha256::new(); hash.update(&slot[..20]); hash.update(&slot[HEADER..]);
    if slot[20..52] != hash.finalize()[..] { return Err(RecordError::Quarantined); }
    let state: State = serde_json::from_slice(&slot[HEADER..HEADER + count]).map_err(|_| RecordError::Quarantined)?;
    validate(&state).map_err(|_| RecordError::Quarantined)?;
    if state.record_id != record_id { return Err(RecordError::Quarantined); }
    Ok((sequence, state))
}
