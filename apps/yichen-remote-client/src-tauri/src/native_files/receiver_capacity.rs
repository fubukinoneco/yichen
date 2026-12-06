//! Technical admission arithmetic and original bulk-slot RAM bookkeeping.
//! These are remaining-byte reservations, not file/member quotas or allocation.
use std::collections::BTreeMap;

use yichen_contracts::{UnifiedTransferDescriptor, VerifiedTransferChunk, validate_transfer_sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReceiverCapacityError { InvalidRecord, InsufficientSpace, ObservationChanged, ObservationUnavailable }

impl ReceiverCapacityError {
    pub(crate) const fn code(self) -> &'static str {
        match self {
            Self::InvalidRecord => "transfer.integrity",
            Self::InsufficientSpace => "transfer.storage_insufficient",
            Self::ObservationChanged | Self::ObservationUnavailable => "transfer.storage_unavailable",
        }
    }
}

/// Logical length and received/sent counters cannot prove allocated verified
/// ranges. Count only the original exact durable range receipts.
pub(crate) fn remaining_verified_bytes(descriptor: &UnifiedTransferDescriptor,
    chunks: &BTreeMap<u64, VerifiedTransferChunk>) -> Result<u64, ReceiverCapacityError> {
    descriptor.validate().map_err(|_| ReceiverCapacityError::InvalidRecord)?;
    let mut verified = 0u64;
    let mut previous_end = 0u64;
    for (offset, chunk) in chunks {
        if *offset != chunk.offset || *offset < previous_end
            || descriptor.chunk_length(*offset).ok() != Some(chunk.length)
            || validate_transfer_sha256(&chunk.sha256).is_err() { return Err(ReceiverCapacityError::InvalidRecord); }
        previous_end = offset.checked_add(u64::from(chunk.length)).ok_or(ReceiverCapacityError::InvalidRecord)?;
        verified = verified.checked_add(u64::from(chunk.length)).ok_or(ReceiverCapacityError::InvalidRecord)?;
    }
    descriptor.total_bytes.checked_sub(verified).ok_or(ReceiverCapacityError::InvalidRecord)
}

/// The caller supplies a held-volume available-to-caller observation and only
/// other active reservations for that exact volume. The original op-table
/// generation must still match the one captured before native observation.
/// OS writes remain fallible: neither this arithmetic nor a free-space query
/// can prevent another program from consuming the disk immediately afterward.
pub(crate) fn admit_remaining_bytes(available_to_caller: u64, observed_generation: u64,
    current_generation: u64, remaining: u64, same_volume_active: impl IntoIterator<Item = u64>)
    -> Result<(), ReceiverCapacityError> {
    if observed_generation != current_generation { return Err(ReceiverCapacityError::ObservationChanged); }
    let reserved = same_volume_active.into_iter().try_fold(0u64, |total, bytes|
        total.checked_add(bytes).ok_or(ReceiverCapacityError::InsufficientSpace))?;
    if remaining > available_to_caller.saturating_sub(reserved) { return Err(ReceiverCapacityError::InsufficientSpace); }
    Ok(())
}

/// Native-observed namespaces, not globally unique physical-pool identities.
/// Private directory names never take part in this best-effort budget key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReceiverVolumeKey {
    WindowsLocal { volume_namespace_utf16: Vec<u16>, serial: u64 },
    WindowsNetwork { share_source_utf16: Vec<u16>, serial: u64 },
    UnixDevice(u64),
}

pub(crate) struct ReceiverBulkSlot(u64);

#[derive(Clone)]
struct ReceiverReservation { volume: ReceiverVolumeKey, remaining: u64 }

pub(crate) struct ReceiverCapacityObservation {
    slot: u64,
    generation: u64,
    topology_epoch: u64,
    other: Vec<ReceiverReservation>,
}

/// The original two physical bulk slots, not a second task table. A captured
/// reservation is a conservative upper bound while native IO runs unlocked.
#[derive(Default)]
pub(crate) struct ReceiverBulkSlots {
    next_slot: u64,
    generation: u64,
    topology_epoch: u64,
    slots: BTreeMap<u64, Option<ReceiverReservation>>,
}

impl ReceiverBulkSlots {
    pub(crate) fn admit(&mut self, original_limit: usize) -> Result<ReceiverBulkSlot, &'static str> {
        if self.slots.len() >= original_limit { return Err("remote.control_busy"); }
        let slot = self.next_slot.checked_add(1).ok_or("client.state_unavailable")?;
        let generation = self.generation.checked_add(1).ok_or("client.state_unavailable")?;
        let topology_epoch = self.topology_epoch.checked_add(1).ok_or("client.state_unavailable")?;
        self.slots.insert(slot, None);
        self.next_slot = slot;
        self.generation = generation;
        self.topology_epoch = topology_epoch;
        Ok(ReceiverBulkSlot(slot))
    }

    pub(crate) fn active_slots(&self) -> usize { self.slots.len() }

    pub(crate) fn observation(&self, slot: &ReceiverBulkSlot) -> Result<ReceiverCapacityObservation, ReceiverCapacityError> {
        if !self.slots.contains_key(&slot.0) || self.generation == u64::MAX {
            return Err(ReceiverCapacityError::ObservationChanged);
        }
        Ok(ReceiverCapacityObservation { slot: slot.0, generation: self.generation,
            topology_epoch: self.topology_epoch,
            other: self.slots.iter().filter(|(id, _)| **id != slot.0)
                .filter_map(|(_, reservation)| reservation.clone()).collect() })
    }

    /// Native IO supplies this observation before the caller takes its short
    /// original slot lock. An error/refusal never installs a reservation.
    pub(crate) fn reserve_observed(&mut self, slot: &ReceiverBulkSlot, observation: ReceiverCapacityObservation,
        volume: ReceiverVolumeKey, observed: Result<u64, ReceiverCapacityError>, remaining: u64)
        -> Result<(), ReceiverCapacityError> {
        let available = observed?;
        if observation.slot != slot.0 || !self.slots.contains_key(&slot.0)
            || observation.topology_epoch != self.topology_epoch {
            return Err(ReceiverCapacityError::ObservationChanged);
        }
        let next = self.generation.checked_add(1).ok_or(ReceiverCapacityError::ObservationChanged)?;
        let topology_epoch = self.topology_epoch.checked_add(1).ok_or(ReceiverCapacityError::ObservationChanged)?;
        let other = observation.other.iter().filter(|reservation| reservation.volume == volume)
            .map(|reservation| reservation.remaining);
        // If another writer finishes after the space query, its old remaining
        // already covers that write. Using its lower current value would not.
        let decision = admit_remaining_bytes(available, observation.topology_epoch,
            self.topology_epoch, remaining, other);
        if decision == Err(ReceiverCapacityError::InsufficientSpace)
            && observation.generation != self.generation {
            // Progress/release can make the captured upper bound stale-high.
            // Refuse this turn, without claiming definite disk exhaustion.
            return Err(ReceiverCapacityError::ObservationChanged);
        }
        decision?;
        self.slots.insert(slot.0, (remaining > 0).then_some(ReceiverReservation { volume, remaining }));
        self.generation = next;
        self.topology_epoch = topology_epoch;
        Ok(())
    }

    /// Called only after the original durable Verified transition succeeds.
    pub(crate) fn verified(&mut self, slot: &ReceiverBulkSlot, length: u32) -> Result<(), ReceiverCapacityError> {
        let next = self.generation.checked_add(1).ok_or(ReceiverCapacityError::ObservationChanged)?;
        let reservation = self.slots.get_mut(&slot.0).ok_or(ReceiverCapacityError::ObservationChanged)?
            .as_mut().ok_or(ReceiverCapacityError::InvalidRecord)?;
        let remaining = reservation.remaining.checked_sub(u64::from(length)).ok_or(ReceiverCapacityError::InvalidRecord)?;
        reservation.remaining = remaining;
        self.generation = next;
        Ok(())
    }

    /// The original BulkPermit Drop owns this, including a retained actual
    /// channel tail. Finish/cancel labels alone do not release physical slots.
    pub(crate) fn release(&mut self, slot: &ReceiverBulkSlot) {
        if self.slots.remove(&slot.0).is_some() { self.generation = self.generation.saturating_add(1); }
    }

    #[cfg(test)]
    pub(super) fn reserved(&self, slot: &ReceiverBulkSlot) -> Option<u64> {
        self.slots.get(&slot.0).and_then(|reservation| reservation.as_ref()).map(|reservation| reservation.remaining)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use yichen_contracts::{TransferChecksumAlgorithm, TransferDirection, TransferObjectRef, UnifiedTransferIdentity};

    fn descriptor(total_bytes: u64) -> UnifiedTransferDescriptor {
        UnifiedTransferDescriptor { identity: UnifiedTransferIdentity { protocol_version: 1,
            source_id: "source".into(), transfer_id: "task".into(), idempotency_key: "original-operation".into() },
            direction: TransferDirection::Download,
            source: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "source-object".into(), version: "v1".into(), binding_generation: 1 },
            sink: TransferObjectRef { domain: "system.local_file_manager".into(), object_id: "sink-object".into(), version: "v1".into(), binding_generation: 1 },
            total_bytes, chunk_bytes: 4, checksum_algorithm: TransferChecksumAlgorithm::Sha256, expected_sha256: None }
    }

    #[test]
    fn remaining_uses_only_exact_verified_original_ranges_and_keeps_holes_reserved() {
        let descriptor = descriptor(11);
        let mut chunks = BTreeMap::new();
        chunks.insert(8, VerifiedTransferChunk { offset: 8, length: 3, sha256: "a".repeat(64) });
        assert_eq!(remaining_verified_bytes(&descriptor, &chunks), Ok(8));
        chunks.insert(0, VerifiedTransferChunk { offset: 0, length: 4, sha256: "b".repeat(64) });
        assert_eq!(remaining_verified_bytes(&descriptor, &chunks), Ok(4));
        chunks.insert(4, VerifiedTransferChunk { offset: 4, length: 4, sha256: "c".repeat(64) });
        assert_eq!(remaining_verified_bytes(&descriptor, &chunks), Ok(0));
        chunks.get_mut(&8).unwrap().length = 4;
        assert_eq!(remaining_verified_bytes(&descriptor, &chunks), Err(ReceiverCapacityError::InvalidRecord));
        assert_eq!(remaining_verified_bytes(&self::descriptor(0), &BTreeMap::new()), Ok(0));
    }

    #[test]
    fn active_remaining_admission_refuses_without_mutation_and_allows_a_healthy_later_operation() {
        assert_eq!(admit_remaining_bytes(100, 3, 3, 41, [20, 40]), Err(ReceiverCapacityError::InsufficientSpace));
        assert_eq!(admit_remaining_bytes(100, 3, 3, 40, [20, 40]), Ok(()));
        assert_eq!(admit_remaining_bytes(100, 3, 3, 1, [u64::MAX, 1]), Err(ReceiverCapacityError::InsufficientSpace));
        assert_eq!(admit_remaining_bytes(100, 3, 4, 1, []), Err(ReceiverCapacityError::ObservationChanged));
        // A rejected large receiver does not become an active reservation.
        assert_eq!(admit_remaining_bytes(100, 3, 3, 10, [20, 40]), Ok(()));
        assert_eq!(ReceiverCapacityError::InsufficientSpace.code(), "transfer.storage_insufficient");
    }

    fn share(server: &str) -> ReceiverVolumeKey {
        ReceiverVolumeKey::WindowsNetwork { share_source_utf16: format!(r"\\{server}\share").encode_utf16().collect(), serial: 7 }
    }

    fn reserve(slots: &mut ReceiverBulkSlots, slot: &ReceiverBulkSlot, volume: ReceiverVolumeKey,
        available: u64, remaining: u64) -> Result<(), ReceiverCapacityError> {
        let observation = slots.observation(slot)?;
        slots.reserve_observed(slot, observation, volume, Ok(available), remaining)
    }

    #[test]
    fn same_original_share_different_private_roots_budget_each_slot_once() {
        let mut slots = ReceiverBulkSlots::default();
        let first = slots.admit(2).unwrap();
        reserve(&mut slots, &first, share("server"), 100, 60).unwrap();
        let second = slots.admit(2).unwrap();
        assert_eq!(reserve(&mut slots, &second, share("server"), 100, 41), Err(ReceiverCapacityError::InsufficientSpace));
        assert_eq!(slots.reserved(&second), None);
        reserve(&mut slots, &second, share("server"), 100, 40).unwrap();
        // Updating the same slot never deducts its own prior value twice.
        reserve(&mut slots, &second, share("server"), 100, 40).unwrap();
        slots.verified(&first, 20).unwrap();
        assert_eq!(slots.reserved(&first), Some(40));
        reserve(&mut slots, &second, share("server"), 100, 60).unwrap();
        assert_eq!(slots.admit(2).err(), Some("remote.control_busy"));
        assert_eq!(slots.active_slots(), 2);
    }

    #[test]
    fn different_server_same_serial_is_not_one_disk_and_unknown_aliases_do_not_ban_network() {
        let mut slots = ReceiverBulkSlots::default();
        let first = slots.admit(2).unwrap();
        reserve(&mut slots, &first, share("server-a"), 100, 90).unwrap();
        let second = slots.admit(2).unwrap();
        reserve(&mut slots, &second, share("server-b"), 20, 20).unwrap();
        slots.release(&second);
        let alias = slots.admit(2).unwrap();
        reserve(&mut slots, &alias, share("server-a-alias"), 20, 20).unwrap();
        // An alias may share a backing pool; the original OS write remains
        // authoritative. This best-effort key makes no topology claim.
        assert_eq!(slots.active_slots(), 2);
    }

    #[test]
    fn failed_observation_is_typed_without_installing_a_reservation_and_slot_can_return() {
        let mut slots = ReceiverBulkSlots::default();
        let failed = slots.admit(2).unwrap();
        let observation = slots.observation(&failed).unwrap();
        let error = slots.reserve_observed(&failed, observation, share("server"),
            Err(ReceiverCapacityError::ObservationUnavailable), 1).unwrap_err();
        assert_eq!(error.code(), "transfer.storage_unavailable");
        assert_eq!(slots.reserved(&failed), None);
        slots.release(&failed);
        let healthy = slots.admit(2).unwrap();
        reserve(&mut slots, &healthy, share("server"), 10, 10).unwrap();
        assert_eq!(slots.active_slots(), 1);
    }

    #[test]
    fn changed_original_generation_refuses_one_turn_and_never_reuses_a_released_token() {
        let mut slots = ReceiverBulkSlots::default();
        let first = slots.admit(2).unwrap();
        let old = slots.observation(&first).unwrap();
        let second = slots.admit(2).unwrap();
        assert_eq!(slots.reserve_observed(&first, old, share("server"), Ok(10), 10),
            Err(ReceiverCapacityError::ObservationChanged));
        assert_eq!(slots.reserved(&first), None);
        slots.release(&first);
        let later = slots.admit(2).unwrap();
        assert!(slots.observation(&first).is_err());
        reserve(&mut slots, &later, share("server"), 10, 10).unwrap();
        slots.release(&second);
        assert_eq!(slots.active_slots(), 1);
    }

    #[test]
    fn continuous_verified_progress_does_not_starve_the_other_original_slot() {
        let mut slots = ReceiverBulkSlots::default();
        let first = slots.admit(2).unwrap();
        reserve(&mut slots, &first, share("server"), 200, 80).unwrap();
        let second = slots.admit(2).unwrap();
        let observation = slots.observation(&second).unwrap();
        for _ in 0..5 { slots.verified(&first, 4).unwrap(); }
        slots.reserve_observed(&second, observation, share("server"), Ok(180), 100).unwrap();
        assert_eq!(slots.reserved(&first), Some(60));
        assert_eq!(slots.reserved(&second), Some(100));
    }

    #[test]
    fn release_only_keeps_the_safe_upper_bound_and_classifies_a_stale_high_refusal() {
        let mut slots = ReceiverBulkSlots::default();
        let first = slots.admit(2).unwrap();
        reserve(&mut slots, &first, share("server"), 100, 60).unwrap();
        let second = slots.admit(2).unwrap();
        let succeeds = slots.observation(&second).unwrap();
        let defers = slots.observation(&second).unwrap();
        slots.release(&first);
        assert_eq!(slots.reserve_observed(&second, defers, share("server"), Ok(100), 41),
            Err(ReceiverCapacityError::ObservationChanged));
        assert_eq!(slots.reserved(&second), None);
        slots.reserve_observed(&second, succeeds, share("server"), Ok(100), 40).unwrap();
        assert_eq!(slots.reserved(&second), Some(40));
    }

    #[test]
    fn progress_refusal_is_unavailable_but_an_unchanged_insufficient_budget_is_precise() {
        let mut slots = ReceiverBulkSlots::default();
        let first = slots.admit(2).unwrap();
        reserve(&mut slots, &first, share("server"), 100, 60).unwrap();
        let second = slots.admit(2).unwrap();
        assert_eq!(reserve(&mut slots, &second, share("server"), 100, 41),
            Err(ReceiverCapacityError::InsufficientSpace));
        let observation = slots.observation(&second).unwrap();
        slots.verified(&first, 20).unwrap();
        assert_eq!(slots.reserve_observed(&second, observation, share("server"), Ok(80), 21),
            Err(ReceiverCapacityError::ObservationChanged));
        assert_eq!(slots.reserved(&second), None);
        reserve(&mut slots, &second, share("server"), 80, 40).unwrap();
    }

    #[test]
    fn new_reservation_and_slot_reuse_never_fit_an_old_observation() {
        let mut slots = ReceiverBulkSlots::default();
        let first = slots.admit(2).unwrap();
        let second = slots.admit(2).unwrap();
        let before_reservation = slots.observation(&second).unwrap();
        reserve(&mut slots, &first, share("server"), 100, 10).unwrap();
        assert_eq!(slots.reserve_observed(&second, before_reservation, share("server"), Ok(100), 1),
            Err(ReceiverCapacityError::ObservationChanged));
        let before_reuse = slots.observation(&second).unwrap();
        slots.release(&first);
        let replacement = slots.admit(2).unwrap();
        assert_eq!(slots.reserve_observed(&second, before_reuse, share("server"), Ok(100), 1),
            Err(ReceiverCapacityError::ObservationChanged));
        slots.release(&replacement);
    }

    #[test]
    fn slot_release_removes_bytes_and_verified_updates_cannot_underflow() {
        let mut slots = ReceiverBulkSlots::default();
        let first = slots.admit(2).unwrap();
        reserve(&mut slots, &first, ReceiverVolumeKey::UnixDevice(1), 20, 20).unwrap();
        assert_eq!(slots.verified(&first, 21), Err(ReceiverCapacityError::InvalidRecord));
        assert_eq!(slots.reserved(&first), Some(20));
        let second = slots.admit(2).unwrap();
        assert_eq!(reserve(&mut slots, &second, ReceiverVolumeKey::UnixDevice(1), 20, 1),
            Err(ReceiverCapacityError::InsufficientSpace));
        // Model the original joined permit Drop, not an early cancel label.
        slots.release(&first);
        reserve(&mut slots, &second, ReceiverVolumeKey::UnixDevice(1), 20, 20).unwrap();
        slots.verified(&second, 20).unwrap();
        assert_eq!(slots.reserved(&second), Some(0));
        slots.release(&second);
        assert_eq!(slots.active_slots(), 0);
    }
}
