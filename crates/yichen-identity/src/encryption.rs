use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};

use crate::random::fill_random;
use crate::secret::SecretKey;
use crate::{CryptoError, CryptoErrorKind, SecretBytes};

pub const AEAD_NONCE_BYTES: usize = 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AeadNonce([u8; AEAD_NONCE_BYTES]);

impl AeadNonce {
    pub(crate) fn generate() -> Result<Self, CryptoError> {
        let mut bytes = [0_u8; AEAD_NONCE_BYTES];
        fill_random(&mut bytes)?;
        Ok(Self(bytes))
    }

    #[must_use]
    pub const fn from_bytes(bytes: [u8; AEAD_NONCE_BYTES]) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; AEAD_NONCE_BYTES] {
        &self.0
    }
}

pub struct Ciphertext(Vec<u8>);

impl Ciphertext {
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, CryptoError> {
        if bytes.len() < 16 {
            return Err(CryptoError::new(CryptoErrorKind::InvalidInput));
        }
        Ok(Self(bytes))
    }

    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
}

pub(crate) fn encrypt_secret(
    key: &SecretKey,
    nonce: &AeadNonce,
    associated_data: &[u8],
    plaintext: &SecretBytes,
) -> Result<Ciphertext, CryptoError> {
    if associated_data.is_empty() {
        return Err(CryptoError::new(CryptoErrorKind::InvalidInput));
    }
    let cipher = XChaCha20Poly1305::new(Key::from_slice(key.expose()));
    cipher
        .encrypt(
            XNonce::from_slice(nonce.as_bytes()),
            Payload {
                msg: plaintext.expose(),
                aad: associated_data,
            },
        )
        .map(Ciphertext)
        .map_err(|_| CryptoError::new(CryptoErrorKind::EncryptionFailed))
}

pub(crate) fn decrypt_secret(
    key: &SecretKey,
    nonce: &AeadNonce,
    associated_data: &[u8],
    ciphertext: &Ciphertext,
) -> Result<SecretBytes, CryptoError> {
    if associated_data.is_empty() {
        return Err(CryptoError::new(CryptoErrorKind::InvalidInput));
    }
    let cipher = XChaCha20Poly1305::new(Key::from_slice(key.expose()));
    cipher
        .decrypt(
            XNonce::from_slice(nonce.as_bytes()),
            Payload {
                msg: ciphertext.as_bytes(),
                aad: associated_data,
            },
        )
        .map(SecretBytes::from_bytes)
        .map_err(|_| CryptoError::new(CryptoErrorKind::AuthenticationFailed))?
}
