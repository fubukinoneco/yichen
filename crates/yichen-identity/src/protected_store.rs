use std::error::Error;
use std::fmt;

use crate::{CryptoError, CryptoErrorKind, SecretBytes};

#[derive(Clone, PartialEq, Eq)]
pub struct ProtectedSecretRef(String);

impl ProtectedSecretRef {
    pub fn new(value: impl Into<String>) -> Result<Self, CryptoError> {
        let value = value.into();
        if value.len() < 3
            || value.len() > 128
            || !value.is_ascii()
            || !value.contains('.')
            || value.starts_with('.')
            || value.ends_with('.')
            || value.split('.').any(str::is_empty)
            || value
                .bytes()
                .any(|byte| !(byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.'))
        {
            return Err(CryptoError::new(CryptoErrorKind::InvalidInput));
        }
        Ok(Self(value))
    }

    pub(crate) fn for_device_id(device_id: &str) -> Self {
        Self(format!("device.{device_id}"))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub trait ProtectedSecretStore: Send + Sync {
    fn store_new(
        &self,
        reference: &ProtectedSecretRef,
        secret: &SecretBytes,
    ) -> Result<(), ProtectedSecretStoreError>;

    fn load(
        &self,
        reference: &ProtectedSecretRef,
    ) -> Result<SecretBytes, ProtectedSecretStoreError>;

    fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtectedSecretStoreErrorKind {
    NotFound,
    AlreadyExists,
    Unavailable,
    ResourceExhausted,
    InvalidSecret,
}

pub struct ProtectedSecretStoreError {
    kind: ProtectedSecretStoreErrorKind,
}

impl ProtectedSecretStoreError {
    #[must_use]
    pub const fn new(kind: ProtectedSecretStoreErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> ProtectedSecretStoreErrorKind {
        self.kind
    }
}

impl fmt::Debug for ProtectedSecretStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProtectedSecretStoreError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ProtectedSecretStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "protected secret store failed: {:?}", self.kind)
    }
}

impl Error for ProtectedSecretStoreError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_references_use_stable_namespaces() {
        assert!(ProtectedSecretRef::new("device.0123456789abcdef").is_ok());
        assert!(ProtectedSecretRef::new("server.workspace01.runtime").is_ok());
        assert!(ProtectedSecretRef::new("device").is_err());
        assert!(ProtectedSecretRef::new("device..secret").is_err());
        assert!(ProtectedSecretRef::new("Device.secret").is_err());
    }
}
