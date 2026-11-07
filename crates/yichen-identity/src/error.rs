use std::error::Error;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CryptoErrorKind {
    RandomUnavailable,
    InvalidInput,
    InvalidParameters,
    EncryptionFailed,
    AuthenticationFailed,
    InvalidPublicKey,
    SignatureVerificationFailed,
}

pub struct CryptoError {
    kind: CryptoErrorKind,
}

impl CryptoError {
    pub(crate) const fn new(kind: CryptoErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> CryptoErrorKind {
        self.kind
    }
}

impl fmt::Debug for CryptoError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CryptoError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for CryptoError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "identity cryptography failed: {:?}", self.kind)
    }
}

impl Error for CryptoError {}
