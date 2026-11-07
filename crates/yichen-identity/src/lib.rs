mod atomic_file;
mod device;
mod encoding;
mod encryption;
mod error;
mod governance_credential;
mod kdf;
mod local_registry;
mod migration;
mod package;
mod profile;
mod protected_store;
mod random;
mod sealed_container;
mod secret;
mod server_runtime;
mod signing;
mod temporary;

pub use device::{
    DeviceId, DeviceLicense, DeviceRegistrationError, DeviceRegistrationErrorKind,
    DeviceRegistrationService, DeviceType, ProvisionedRegisteredDevice, RegisteredDevice,
};
pub use encryption::{AeadNonce, Ciphertext};
pub use error::{CryptoError, CryptoErrorKind};
pub use governance_credential::{
    ExternalCoreAdminCredentialState, GovernanceCredentialError, GovernanceCredentialErrorKind,
    GovernanceCredentialHost, GovernanceCredentialStatus, GovernanceVoteDecision, ReauthPurpose,
    ReauthReceipt, ReauthReceiptRequest,
};
pub use kdf::{KdfParameters, KdfSalt, PasswordVerifier};
pub use local_registry::{
    LocalIdentityRecord, LocalIdentityRegistry, LocalIdentityRegistryError,
    LocalIdentityRegistryErrorKind, LocalIdentityRegistryService,
    PreparedLocalIdentityRegistration,
};
pub use migration::{
    IdentityMigrationDecryptor, IdentityMigrationEncryptor, MIGRATION_MAX_HEADER_BYTES,
    MIGRATION_PLAINTEXT_FRAME_BYTES, MigrationContainerCompletion, MigrationCryptoError,
    MigrationCryptoErrorKind, MigrationFinalFrameVerified, MigrationPlaintextChunk,
    MigrationResourceBudget,
};
pub use package::{
    BackupConfirmationState, FormalIdentityHeader, FormalIdentityPackageService, IdentityCreation,
    IdentityPackageError, IdentityPackageErrorKind, PersonId, PersonIdentity,
    ProvisionedFormalIdentityPackage, UnlockedFormalIdentity,
};
pub use profile::{
    IdentityLocalProfile, IdentityProfileError, IdentityProfileErrorKind, IdentityProfilePaths,
    IdentityProfileService, ProvisionedIdentityProfile,
};
pub use protected_store::{
    ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreError,
    ProtectedSecretStoreErrorKind,
};
pub use secret::{SecretBytes, SecretInput};
pub use server_runtime::{
    ActiveServerRuntimeCredential, ServerRuntimeCredentialDescriptor, ServerRuntimeCredentialError,
    ServerRuntimeCredentialErrorKind, ServerRuntimeCredentialService,
    ServerRuntimeCredentialStatus, ServerRuntimeMaterialKind, ServerRuntimeSealedMaterial,
    ServerWorkspaceDatabaseKey, ServerWorkspaceId,
};
pub use signing::{PublicSigningKey, SignatureBytes, SignatureDomain, SigningKeyHandle};
pub use temporary::{
    ActivationId, ActivationReplayStore, ActivationReplayStoreError,
    ActivationReplayStoreErrorKind, ActiveTemporaryIdentity, ImportedTemporaryIdentity,
    TemporaryIdentityError, TemporaryIdentityErrorKind, TemporaryIdentityHeader,
    TemporaryIdentityIssueRequest, TemporaryIdentityPackageService, TemporaryValidityState,
    TemporaryValidityWindow, TemporaryWorkspaceId,
};

use encryption::{decrypt_secret, encrypt_secret};
use kdf::{derive_password_verifier, derive_secret_key};
use random::fill_random;
use secret::SecretKey;

pub const KDF_ALGORITHM_ID: &str = "argon2id-v19";
pub const SIGNATURE_ALGORITHM_ID: &str = "ed25519";
pub const ENCRYPTION_ALGORITHM_ID: &str = "xchacha20-poly1305";

pub struct IdentityCrypto {
    _private: (),
}

impl IdentityCrypto {
    #[must_use]
    pub const fn new() -> Self {
        Self { _private: () }
    }

    pub fn random_identifier<const N: usize>(&self) -> Result<[u8; N], CryptoError> {
        if !(16..=64).contains(&N) {
            return Err(CryptoError::new(CryptoErrorKind::InvalidInput));
        }
        let mut output = [0_u8; N];
        fill_random(&mut output)?;
        Ok(output)
    }

    pub fn generate_kdf_salt(&self) -> Result<KdfSalt, CryptoError> {
        KdfSalt::generate()
    }

    pub fn generate_nonce(&self) -> Result<AeadNonce, CryptoError> {
        AeadNonce::generate()
    }

    pub fn derive_encryption_key(
        &self,
        passphrase: &SecretInput,
        salt: &KdfSalt,
        parameters: KdfParameters,
    ) -> Result<EncryptionKey, CryptoError> {
        derive_secret_key(passphrase, salt, parameters).map(EncryptionKey)
    }

    pub fn derive_password_verifier(
        &self,
        passphrase: &SecretInput,
        salt: &KdfSalt,
        parameters: KdfParameters,
    ) -> Result<PasswordVerifier, CryptoError> {
        derive_password_verifier(passphrase, salt, parameters)
    }

    pub fn encrypt(
        &self,
        key: &EncryptionKey,
        nonce: &AeadNonce,
        associated_data: &[u8],
        plaintext: &SecretBytes,
    ) -> Result<Ciphertext, CryptoError> {
        encrypt_secret(&key.0, nonce, associated_data, plaintext)
    }

    pub fn decrypt(
        &self,
        key: &EncryptionKey,
        nonce: &AeadNonce,
        associated_data: &[u8],
        ciphertext: &Ciphertext,
    ) -> Result<SecretBytes, CryptoError> {
        decrypt_secret(&key.0, nonce, associated_data, ciphertext)
    }

    pub fn generate_signing_key(&self) -> Result<SigningKeyHandle, CryptoError> {
        SigningKeyHandle::generate()
    }
}

impl Default for IdentityCrypto {
    fn default() -> Self {
        Self::new()
    }
}

pub struct EncryptionKey(SecretKey);

#[cfg(test)]
mod tests {
    use super::*;

    fn test_secret(value: &str) -> SecretInput {
        SecretInput::from_utf8(value.to_owned()).expect("valid test secret")
    }

    #[test]
    fn random_identifiers_are_not_reused() {
        let crypto = IdentityCrypto::new();
        let first = crypto.random_identifier::<32>().expect("random bytes");
        let second = crypto.random_identifier::<32>().expect("random bytes");

        assert_ne!(first, second);
        assert_ne!(first, [0_u8; 32]);
        assert_eq!(
            crypto
                .random_identifier::<0>()
                .expect_err("empty random identifier must fail")
                .kind(),
            CryptoErrorKind::InvalidInput
        );
    }

    #[test]
    fn production_kdf_parameters_derive_a_key() {
        let crypto = IdentityCrypto::new();
        let key = crypto
            .derive_encryption_key(
                &test_secret("production parameter check"),
                &KdfSalt::from_bytes([5_u8; 16]),
                KdfParameters::v1_default(),
            )
            .expect("production KDF parameters must work");
        let nonce = AeadNonce::from_bytes([6_u8; 24]);
        let plaintext = SecretBytes::from_bytes(b"verification".to_vec()).expect("payload");

        assert!(
            crypto
                .encrypt(&key, &nonce, b"production-kdf-check", &plaintext)
                .is_ok()
        );
    }

    #[test]
    fn password_verifiers_are_stable_for_the_same_salt_and_secret() {
        let crypto = IdentityCrypto::new();
        let passphrase = test_secret("server entry secret prehash");
        let salt = KdfSalt::from_bytes([8_u8; 16]);
        let first = crypto
            .derive_password_verifier(&passphrase, &salt, KdfParameters::testing())
            .expect("password verifier");
        let second = crypto
            .derive_password_verifier(&passphrase, &salt, KdfParameters::testing())
            .expect("password verifier");

        assert_eq!(first.as_bytes(), second.as_bytes());
        assert_ne!(*first.as_bytes(), [0_u8; 32]);
    }

    #[test]
    fn kdf_and_aead_round_trip_with_authenticated_header() {
        let crypto = IdentityCrypto::new();
        let passphrase = test_secret("correct horse battery staple");
        let salt = KdfSalt::from_bytes([7_u8; 16]);
        let parameters = KdfParameters::testing();
        let key = crypto
            .derive_encryption_key(&passphrase, &salt, parameters)
            .expect("derive key");
        let nonce = AeadNonce::from_bytes([9_u8; 24]);
        let plaintext =
            SecretBytes::from_bytes(b"root signing material".to_vec()).expect("plaintext");

        let ciphertext = crypto
            .encrypt(&key, &nonce, b"identity-package-header-v1", &plaintext)
            .expect("encrypt");
        assert_ne!(ciphertext.as_bytes(), plaintext.expose());
        let decrypted = crypto
            .decrypt(&key, &nonce, b"identity-package-header-v1", &ciphertext)
            .expect("decrypt");

        assert_eq!(decrypted.expose(), plaintext.expose());
    }

    #[test]
    fn changed_ciphertext_and_changed_header_have_same_failure_kind() {
        let crypto = IdentityCrypto::new();
        let key = crypto
            .derive_encryption_key(
                &test_secret("package password"),
                &KdfSalt::from_bytes([3_u8; 16]),
                KdfParameters::testing(),
            )
            .expect("derive key");
        let nonce = AeadNonce::from_bytes([4_u8; 24]);
        let plaintext = SecretBytes::from_bytes(b"private payload".to_vec()).expect("payload");
        let ciphertext = crypto
            .encrypt(&key, &nonce, b"header", &plaintext)
            .expect("encrypt");
        let mut changed = ciphertext.as_bytes().to_vec();
        changed[0] ^= 1;
        let changed = Ciphertext::from_bytes(changed).expect("ciphertext");

        let Err(changed_payload_error) = crypto.decrypt(&key, &nonce, b"header", &changed) else {
            panic!("tampered payload must fail");
        };
        let Err(changed_header_error) = crypto.decrypt(&key, &nonce, b"other-header", &ciphertext)
        else {
            panic!("tampered header must fail");
        };

        assert_eq!(
            changed_payload_error.kind(),
            CryptoErrorKind::AuthenticationFailed
        );
        assert_eq!(changed_payload_error.kind(), changed_header_error.kind());
    }

    #[test]
    fn signatures_are_domain_separated() {
        let crypto = IdentityCrypto::new();
        let signing_key = crypto.generate_signing_key().expect("signing key");
        let identity_domain = SignatureDomain::new("identity.device").expect("domain");
        let membership_domain = SignatureDomain::new("workspace.membership").expect("domain");
        let message = b"same serialized payload";
        let signature = signing_key.sign(&identity_domain, message);
        let public_key = signing_key.public_key();

        assert!(
            public_key
                .verify(&identity_domain, message, &signature)
                .is_ok()
        );
        assert_eq!(
            public_key
                .verify(&membership_domain, message, &signature)
                .expect_err("other domain must fail")
                .kind(),
            CryptoErrorKind::SignatureVerificationFailed
        );
    }
}
