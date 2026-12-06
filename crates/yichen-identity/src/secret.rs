use zeroize::Zeroizing;

use crate::{CryptoError, CryptoErrorKind};

const MAX_SECRET_INPUT_BYTES: usize = 4096;

pub struct SecretInput(Zeroizing<Vec<u8>>);

impl SecretInput {
    pub fn from_utf8(value: String) -> Result<Self, CryptoError> {
        Self::from_bytes(value.into_bytes())
    }

    pub fn from_bytes(value: Vec<u8>) -> Result<Self, CryptoError> {
        let value = Zeroizing::new(value);
        if value.is_empty() || value.len() > MAX_SECRET_INPUT_BYTES {
            return Err(CryptoError::new(CryptoErrorKind::InvalidInput));
        }
        Ok(Self(value))
    }

    pub(crate) fn expose(&self) -> &[u8] {
        self.0.as_slice()
    }
}

pub struct SecretBytes(Zeroizing<Vec<u8>>);

impl SecretBytes {
    pub fn from_bytes(value: Vec<u8>) -> Result<Self, CryptoError> {
        let value = Zeroizing::new(value);
        if value.is_empty() {
            return Err(CryptoError::new(CryptoErrorKind::InvalidInput));
        }
        Ok(Self(value))
    }

    pub(crate) fn from_non_empty(value: Vec<u8>) -> Self {
        debug_assert!(!value.is_empty());
        Self(Zeroizing::new(value))
    }

    #[must_use]
    pub fn expose(&self) -> &[u8] {
        self.0.as_slice()
    }
}

pub(crate) struct SecretKey(Zeroizing<[u8; 32]>);

impl SecretKey {
    pub(crate) fn from_bytes(value: [u8; 32]) -> Self {
        Self(Zeroizing::new(value))
    }

    pub(crate) fn expose(&self) -> &[u8; 32] {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_constructors_reject_empty_and_oversized_inputs_after_wrapping_ownership() {
        assert!(SecretInput::from_bytes(Vec::new()).is_err());
        assert!(SecretInput::from_bytes(vec![7; MAX_SECRET_INPUT_BYTES + 1]).is_err());
        assert!(SecretBytes::from_bytes(Vec::new()).is_err());
        assert_eq!(
            SecretInput::from_bytes(vec![7; MAX_SECRET_INPUT_BYTES])
                .expect("maximum input")
                .expose()
                .len(),
            MAX_SECRET_INPUT_BYTES
        );
    }
}
