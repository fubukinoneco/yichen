use ed25519_dalek::{Signer, Verifier};
use zeroize::Zeroizing;

use crate::random::fill_random;
use crate::{CryptoError, CryptoErrorKind, SecretBytes};

const SIGNING_PREFIX: &[u8] = b"yichen.signature.v1\0";
const MAX_DOMAIN_BYTES: usize = 96;

pub struct SigningKeyHandle {
    inner: ed25519_dalek::SigningKey,
}

impl SigningKeyHandle {
    pub(crate) fn generate() -> Result<Self, CryptoError> {
        let mut seed = Zeroizing::new([0_u8; 32]);
        fill_random(seed.as_mut())?;
        Ok(Self {
            inner: ed25519_dalek::SigningKey::from_bytes(&seed),
        })
    }

    pub fn from_secret_bytes(secret: SecretBytes) -> Result<Self, CryptoError> {
        let bytes = Zeroizing::new(
            secret
                .expose()
                .try_into()
                .map_err(|_| CryptoError::new(CryptoErrorKind::InvalidInput))?,
        );
        Ok(Self {
            inner: ed25519_dalek::SigningKey::from_bytes(&bytes),
        })
    }

    #[must_use]
    pub fn public_key(&self) -> PublicSigningKey {
        PublicSigningKey(self.inner.verifying_key().to_bytes())
    }

    #[must_use]
    pub fn export_secret(&self) -> SecretBytes {
        SecretBytes::from_non_empty(self.inner.to_bytes().to_vec())
    }

    #[must_use]
    pub fn sign(&self, domain: &SignatureDomain, message: &[u8]) -> SignatureBytes {
        let payload = signature_payload(domain, message);
        SignatureBytes(self.inner.sign(&payload).to_bytes())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PublicSigningKey([u8; 32]);

impl PublicSigningKey {
    pub fn from_bytes(bytes: [u8; 32]) -> Result<Self, CryptoError> {
        ed25519_dalek::VerifyingKey::from_bytes(&bytes)
            .map_err(|_| CryptoError::new(CryptoErrorKind::InvalidPublicKey))?;
        Ok(Self(bytes))
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn verify(
        &self,
        domain: &SignatureDomain,
        message: &[u8],
        signature: &SignatureBytes,
    ) -> Result<(), CryptoError> {
        let verifying_key = ed25519_dalek::VerifyingKey::from_bytes(&self.0)
            .map_err(|_| CryptoError::new(CryptoErrorKind::InvalidPublicKey))?;
        let signature = ed25519_dalek::Signature::from_bytes(&signature.0);
        verifying_key
            .verify(&signature_payload(domain, message), &signature)
            .map_err(|_| CryptoError::new(CryptoErrorKind::SignatureVerificationFailed))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SignatureBytes([u8; 64]);

impl SignatureBytes {
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 64]) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 64] {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignatureDomain(String);

impl SignatureDomain {
    pub fn new(value: impl Into<String>) -> Result<Self, CryptoError> {
        let value = value.into();
        if value.len() < 3
            || value.len() > MAX_DOMAIN_BYTES
            || !value.is_ascii()
            || value.starts_with('.')
            || value.ends_with('.')
            || !value.contains('.')
            || value.split('.').any(str::is_empty)
            || value
                .bytes()
                .any(|byte| !(byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.'))
        {
            return Err(CryptoError::new(CryptoErrorKind::InvalidInput));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn signature_payload(domain: &SignatureDomain, message: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(SIGNING_PREFIX.len() + domain.0.len() + 1 + message.len());
    payload.extend_from_slice(SIGNING_PREFIX);
    payload.extend_from_slice(domain.0.as_bytes());
    payload.push(0);
    payload.extend_from_slice(message);
    payload
}
