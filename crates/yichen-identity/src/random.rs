use crate::{CryptoError, CryptoErrorKind};

pub(crate) fn fill_random(output: &mut [u8]) -> Result<(), CryptoError> {
    getrandom::fill(output).map_err(|_| CryptoError::new(CryptoErrorKind::RandomUnavailable))
}
