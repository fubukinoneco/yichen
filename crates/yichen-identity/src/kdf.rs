use argon2::{Algorithm, Argon2, Params, Version};

use crate::random::fill_random;
use crate::secret::{SecretInput, SecretKey};
use crate::{CryptoError, CryptoErrorKind};

pub const KDF_SALT_BYTES: usize = 16;
pub const PASSWORD_VERIFIER_BYTES: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KdfParameters {
    pub memory_kib: u32,
    pub iterations: u32,
    pub parallelism: u32,
}

impl KdfParameters {
    #[must_use]
    pub const fn v1_default() -> Self {
        Self {
            memory_kib: 65_536,
            iterations: 3,
            parallelism: 1,
        }
    }

    #[cfg(test)]
    pub(crate) const fn testing() -> Self {
        Self {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        }
    }

    pub fn validate(self) -> Result<(), CryptoError> {
        if !(19_456..=262_144).contains(&self.memory_kib)
            || !(1..=10).contains(&self.iterations)
            || !(1..=4).contains(&self.parallelism)
        {
            return Err(CryptoError::new(CryptoErrorKind::InvalidParameters));
        }
        Ok(())
    }
}

impl Default for KdfParameters {
    fn default() -> Self {
        Self::v1_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KdfSalt([u8; KDF_SALT_BYTES]);

impl KdfSalt {
    pub(crate) fn generate() -> Result<Self, CryptoError> {
        let mut bytes = [0_u8; KDF_SALT_BYTES];
        fill_random(&mut bytes)?;
        Ok(Self(bytes))
    }

    #[must_use]
    pub const fn from_bytes(bytes: [u8; KDF_SALT_BYTES]) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; KDF_SALT_BYTES] {
        &self.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PasswordVerifier([u8; PASSWORD_VERIFIER_BYTES]);

impl PasswordVerifier {
    #[must_use]
    pub const fn from_bytes(bytes: [u8; PASSWORD_VERIFIER_BYTES]) -> Self {
        Self(bytes)
    }

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; PASSWORD_VERIFIER_BYTES] {
        &self.0
    }
}

pub(crate) fn derive_secret_key(
    passphrase: &SecretInput,
    salt: &KdfSalt,
    parameters: KdfParameters,
) -> Result<SecretKey, CryptoError> {
    derive_key_material(passphrase, salt, parameters).map(SecretKey::from_bytes)
}

pub(crate) fn derive_password_verifier(
    passphrase: &SecretInput,
    salt: &KdfSalt,
    parameters: KdfParameters,
) -> Result<PasswordVerifier, CryptoError> {
    derive_key_material(passphrase, salt, parameters).map(PasswordVerifier::from_bytes)
}

fn derive_key_material(
    passphrase: &SecretInput,
    salt: &KdfSalt,
    parameters: KdfParameters,
) -> Result<[u8; PASSWORD_VERIFIER_BYTES], CryptoError> {
    parameters.validate()?;
    let params = Params::new(
        parameters.memory_kib,
        parameters.iterations,
        parameters.parallelism,
        Some(32),
    )
    .map_err(|_| CryptoError::new(CryptoErrorKind::InvalidParameters))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut output = [0_u8; PASSWORD_VERIFIER_BYTES];
    argon2
        .hash_password_into(passphrase.expose(), salt.as_bytes(), &mut output)
        .map_err(|_| CryptoError::new(CryptoErrorKind::InvalidParameters))?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_parameters_are_valid_and_weak_parameters_are_rejected() {
        assert!(KdfParameters::v1_default().validate().is_ok());
        assert_eq!(
            KdfParameters {
                memory_kib: 32,
                iterations: 1,
                parallelism: 1,
            }
            .validate()
            .expect_err("weak parameters must be rejected")
            .kind(),
            CryptoErrorKind::InvalidParameters
        );
    }
}
