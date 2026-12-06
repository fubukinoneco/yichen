use sha2::{Digest, Sha256};

use crate::{ContractValidationError, validation::validate_identifier};

const WIRE_KEY_DOMAIN: &[u8] = b"yichen.transfer.wire_key.v1\0";

/// Binds a transfer control envelope without changing its canonical operation.
/// This truncated key is not an authorization or a canonical receipt identity.
pub fn transfer_operation_wire_key(operation_id: &str) -> Result<String, ContractValidationError> {
    validate_identifier("operation_id", operation_id)?;
    if operation_id.len() == crate::IDEMPOTENCY_KEY_HEX_LENGTH
        && operation_id.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && operation_id.bytes().any(|byte| byte != b'0')
    {
        return Ok(operation_id.into());
    }
    let mut digest = Sha256::new();
    digest.update(WIRE_KEY_DOMAIN);
    digest.update(operation_id.as_bytes());
    Ok(digest.finalize()[..16].iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::IdempotencyContext;

    #[test]
    fn transfer_wire_keys_preserve_legal_32_hex_and_domain_separate_other_canonical_ids() {
        let existing = "0123456789abcdef0123456789abcdef";
        assert_eq!(transfer_operation_wire_key(existing).unwrap(), existing);
        assert_eq!(transfer_operation_wire_key(&"a".repeat(64)).unwrap(), "b49c334fe00a6f86c640aac8ea3c109e");
        for operation in ["native-op/device:1", &"0".repeat(32), "CANONICAL_OPERATION", "op\u{7f}"] {
            let key = transfer_operation_wire_key(operation).unwrap();
            assert_eq!(key, transfer_operation_wire_key(operation).unwrap());
            IdempotencyContext::new(key, "a".repeat(64), crate::TRANSFER_MANAGEMENT_OPERATION).unwrap();
        }
        for invalid in ["", "has whitespace", &"x".repeat(129)] {
            assert!(transfer_operation_wire_key(invalid).is_err());
        }
    }

    #[test]
    fn a_wire_key_alias_does_not_replace_the_full_canonical_operation() {
        let canonical = "a".repeat(64);
        let alias = transfer_operation_wire_key(&canonical).unwrap();
        assert_eq!(transfer_operation_wire_key(&alias).unwrap(), alias);
        assert_ne!(canonical, alias);
    }
}
