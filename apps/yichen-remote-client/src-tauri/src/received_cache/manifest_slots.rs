//! A bounded byte codec only. Native fixed-parent/entity proof and all IO
//! remain with the original receiver owner, not with these advisory bytes.
use sha2::{Digest, Sha256};

use super::{CacheError, storage::MAX_MANIFEST_BYTES};

const MAGIC: &[u8; 16] = b"YCACHE-SLOT-V1\0\0";
const HEADER_BYTES: usize = 64;
pub(crate) const MAX_SLOT_BYTES: usize = HEADER_BYTES + MAX_MANIFEST_BYTES;

#[derive(Clone, Copy)]
pub(crate) struct DecodedManifestSlot<'a> {
    pub sequence: u64,
    pub payload: &'a [u8],
}

pub(crate) struct ManifestSlotPlan<'a> {
    pub latest: Option<DecodedManifestSlot<'a>>,
    pub replacement_slot: usize,
    pub next_sequence: u64,
}

/// None/zero-length is not proof of an empty cache. Native IO may return an
/// empty latest only for a proven newly initialized parent; an existing parent
/// with both slots absent/empty must not silently discard unknown operations.
pub(crate) fn plan_manifest_slots<'a>(
    first: Option<&'a [u8]>,
    second: Option<&'a [u8]>,
) -> Result<ManifestSlotPlan<'a>, CacheError> {
    let first = decode_slot(first)?;
    let second = decode_slot(second)?;
    let (latest, replacement_slot) = match (first, second) {
        (None, None) => (None, 0),
        (Some(first), None) if first.sequence == 1 => (Some(first), 1),
        (Some(first), Some(second)) => {
            if first.sequence % 2 != 1 || second.sequence % 2 != 0 {
                return Err(CacheError::InvalidManifest);
            }
            if first.sequence.checked_add(1) == Some(second.sequence) {
                (Some(second), 0)
            } else if second.sequence.checked_add(1) == Some(first.sequence) {
                (Some(first), 1)
            } else {
                return Err(CacheError::InvalidManifest);
            }
        }
        _ => return Err(CacheError::InvalidManifest),
    };
    let next_sequence = match latest {
        Some(latest) => latest.sequence.checked_add(1).ok_or(CacheError::Limited)?,
        None => 1,
    };
    Ok(ManifestSlotPlan {
        latest,
        replacement_slot,
        next_sequence,
    })
}

pub(crate) fn encode_manifest_slot(sequence: u64, payload: &[u8]) -> Result<Vec<u8>, CacheError> {
    if sequence == 0 || payload.is_empty() || payload.len() > MAX_MANIFEST_BYTES {
        return Err(CacheError::InvalidManifest);
    }
    let mut output = vec![0u8; MAX_SLOT_BYTES];
    output[..16].copy_from_slice(MAGIC);
    output[16..24].copy_from_slice(&sequence.to_le_bytes());
    output[24..28].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    output[HEADER_BYTES..HEADER_BYTES + payload.len()].copy_from_slice(payload);
    let checksum = checksum(&output[..32], payload);
    output[32..HEADER_BYTES].copy_from_slice(&checksum);
    Ok(output)
}

fn decode_slot(bytes: Option<&[u8]>) -> Result<Option<DecodedManifestSlot<'_>>, CacheError> {
    let Some(bytes) = bytes.filter(|bytes| !bytes.is_empty()) else {
        return Ok(None);
    };
    if bytes.len() != MAX_SLOT_BYTES || &bytes[..16] != MAGIC || bytes[28..32] != [0; 4] {
        return Err(CacheError::InvalidManifest);
    }
    let sequence = u64::from_le_bytes(
        bytes[16..24]
            .try_into()
            .map_err(|_| CacheError::InvalidManifest)?,
    );
    let length = u32::from_le_bytes(
        bytes[24..28]
            .try_into()
            .map_err(|_| CacheError::InvalidManifest)?,
    ) as usize;
    if sequence == 0 || length == 0 || length > MAX_MANIFEST_BYTES {
        return Err(CacheError::InvalidManifest);
    }
    let payload = &bytes[HEADER_BYTES..HEADER_BYTES + length];
    if bytes[HEADER_BYTES + length..].iter().any(|byte| *byte != 0)
        || bytes[32..HEADER_BYTES] != checksum(&bytes[..32], payload)
    {
        return Err(CacheError::InvalidManifest);
    }
    Ok(Some(DecodedManifestSlot { sequence, payload }))
}

fn checksum(header: &[u8], payload: &[u8]) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(header);
    digest.update(payload);
    digest.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_latest_alternates_without_mutating_old_complete_bytes() {
        let old = encode_manifest_slot(1, b"pending-original-operation").unwrap();
        let first = plan_manifest_slots(Some(&old), None).unwrap();
        assert_eq!(first.latest.unwrap().payload, b"pending-original-operation");
        assert_eq!((first.replacement_slot, first.next_sequence), (1, 2));
        let next =
            encode_manifest_slot(first.next_sequence, b"completed-original-operation").unwrap();
        let plan = plan_manifest_slots(Some(&old), Some(&next)).unwrap();
        assert_eq!(
            plan.latest.unwrap().payload,
            b"completed-original-operation"
        );
        assert_eq!((plan.replacement_slot, plan.next_sequence), (0, 3));
        assert_eq!(
            plan_manifest_slots(Some(&old), None)
                .unwrap()
                .latest
                .unwrap()
                .payload,
            b"pending-original-operation"
        );
    }

    #[test]
    fn bad_nonzero_new_slot_is_unavailable_not_an_old_pending_snapshot() {
        let old = encode_manifest_slot(1, b"old-original-locator").unwrap();
        let mut next = encode_manifest_slot(2, b"new-unknown-original-locator").unwrap();
        for length in [1, HEADER_BYTES, 1_048_576, MAX_SLOT_BYTES - 1] {
            assert!(matches!(
                plan_manifest_slots(Some(&old), Some(&next[..length])),
                Err(CacheError::InvalidManifest)
            ));
        }
        next[HEADER_BYTES] ^= 1;
        assert!(matches!(
            plan_manifest_slots(Some(&old), Some(&next)),
            Err(CacheError::InvalidManifest)
        ));
    }

    #[test]
    fn sequence_gap_duplicate_reversed_slots_and_missing_committed_slot_are_rejected() {
        let first = encode_manifest_slot(1, b"one").unwrap();
        let duplicate = encode_manifest_slot(1, b"one").unwrap();
        let gap = encode_manifest_slot(4, b"four").unwrap();
        let second = encode_manifest_slot(2, b"two").unwrap();
        let third = encode_manifest_slot(3, b"three").unwrap();
        for (a, b) in [
            (Some(first.as_slice()), Some(duplicate.as_slice())),
            (Some(first.as_slice()), Some(gap.as_slice())),
            (Some(second.as_slice()), Some(first.as_slice())),
            (Some(third.as_slice()), None),
            (None, Some(second.as_slice())),
        ] {
            assert!(matches!(
                plan_manifest_slots(a, b),
                Err(CacheError::InvalidManifest)
            ));
        }
    }

    #[test]
    fn header_sequence_length_reserved_version_and_padding_are_integrity_checked() {
        let first = encode_manifest_slot(1, b"original-manifest").unwrap();
        for offset in [0, 16, 24, 28, 32, MAX_SLOT_BYTES - 1] {
            let mut changed = first.clone();
            changed[offset] ^= 1;
            assert!(matches!(
                plan_manifest_slots(Some(&changed), None),
                Err(CacheError::InvalidManifest)
            ));
        }
    }

    #[test]
    fn original_two_mib_payload_limit_excludes_the_fixed_header() {
        let payload = vec![7; MAX_MANIFEST_BYTES];
        let first = encode_manifest_slot(1, &payload).unwrap();
        assert_eq!(first.len(), MAX_SLOT_BYTES);
        assert_eq!(
            plan_manifest_slots(Some(&first), None)
                .unwrap()
                .latest
                .unwrap()
                .payload,
            payload
        );
        assert!(matches!(
            encode_manifest_slot(1, &vec![0; MAX_MANIFEST_BYTES + 1]),
            Err(CacheError::InvalidManifest)
        ));
        assert!(matches!(
            encode_manifest_slot(0, b"manifest"),
            Err(CacheError::InvalidManifest)
        ));
        assert!(matches!(
            encode_manifest_slot(1, b""),
            Err(CacheError::InvalidManifest)
        ));
    }
}
