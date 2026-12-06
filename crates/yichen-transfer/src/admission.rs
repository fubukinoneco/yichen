use yichen_contracts::{TRANSFER_CHUNK_BYTES, UnifiedTransferDescriptor};

use crate::core::{CoreError, CoreLimits};

/// New operations only. Existing canonical descriptors remain immutable.
/// The old 64 KiB default is retained where it fits the original chunk count.
pub fn select_new_transfer_chunk_bytes(total_bytes: u64, limits: CoreLimits) -> Result<u32, CoreError> {
    if total_bytes > limits.max_object_bytes || limits.max_chunks == 0 || limits.max_chunk_bytes == 0 {
        return Err(CoreError::LimitExceeded);
    }
    let maximum = limits.max_chunk_bytes.min(TRANSFER_CHUNK_BYTES);
    let required = total_bytes.div_ceil(u64::from(limits.max_chunks));
    if required > u64::from(maximum) {
        return Err(CoreError::LimitExceeded);
    }
    let minimum = u32::try_from(required)
        .map_err(|_| CoreError::LimitExceeded)?
        .max(65_536.min(maximum));
    Ok(minimum
        .checked_next_power_of_two()
        .filter(|chunk| *chunk <= maximum)
        .unwrap_or(maximum))
}

/// Always run before accepting a body, including restored original tasks.
pub fn validate_descriptor_limits(
    descriptor: &UnifiedTransferDescriptor,
    limits: CoreLimits,
) -> Result<(), CoreError> {
    limits.validate(descriptor)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_selection_preserves_small_default_and_preflights_full_original_capacity() {
        let gib = 1024 * 1024 * 1024u64;
        let select = |bytes| select_new_transfer_chunk_bytes(bytes, CoreLimits::default());
        assert_eq!(select(0), Ok(65_536));
        assert_eq!(select(4 * gib - 1), Ok(65_536));
        assert_eq!(select(4 * gib), Ok(65_536));
        assert_eq!(select(4 * gib + 1), Ok(131_072));
        assert_eq!(select(8 * gib), Ok(131_072));
        assert_eq!(select(8 * gib + 1), Ok(262_144));
        assert_eq!(select(16 * gib + 1), Ok(524_288));
        assert_eq!(select(32 * gib + 1), Ok(1_048_576));
        assert_eq!(select(64 * gib - 1), Ok(1_048_576));
        assert_eq!(select(64 * gib), Ok(1_048_576));
        assert_eq!(select(64 * gib + 1), Err(CoreError::LimitExceeded));
        assert_eq!(select(u64::MAX), Err(CoreError::LimitExceeded));
    }

    #[test]
    fn chunk_selection_honors_actual_limits_without_overflow_or_assumed_power_of_two_budget() {
        let select = |bytes, max_chunks, max_chunk_bytes| {
            select_new_transfer_chunk_bytes(bytes, CoreLimits {
                max_object_bytes: u64::MAX,
                max_chunks,
                max_chunk_bytes,
            })
        };
        assert_eq!(select(0, 0, 1), Err(CoreError::LimitExceeded));
        assert_eq!(select(0, 1, 0), Err(CoreError::LimitExceeded));
        assert_eq!(select(6, 2, 3), Ok(3));
        assert_eq!(select(7, 2, 3), Err(CoreError::LimitExceeded));
        assert_eq!(select(1, 1, 1), Ok(1));
        assert_eq!(select(u64::MAX, u32::MAX, u32::MAX), Err(CoreError::LimitExceeded));
        assert_eq!(select(u64::from(TRANSFER_CHUNK_BYTES), 1, u32::MAX), Ok(TRANSFER_CHUNK_BYTES));
        assert_eq!(select(u64::from(TRANSFER_CHUNK_BYTES) + 1, 1, u32::MAX), Err(CoreError::LimitExceeded));
    }
}
