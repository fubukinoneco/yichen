use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::atomic_file::{AtomicFileErrorKind, stage_new_file, validate_new_target};
use crate::encoding::{decode as decode_base64, decode_array as decode_base64_array, encode, hex};
use crate::{
    IdentityCrypto, PersonId, PersonIdentity, ProtectedSecretRef, ProtectedSecretStore,
    ProtectedSecretStoreErrorKind, PublicSigningKey, SignatureBytes, SignatureDomain,
    SigningKeyHandle, UnlockedFormalIdentity,
};

const LICENSE_VERSION: u16 = 1;
const REGISTRATION_VERSION: u16 = 1;
const DEVICE_SIGNATURE_DOMAIN: &str = "identity.device";
const MAX_REGISTRATION_BYTES: u64 = 65_536;
const MAX_DEVICE_NAME_CHARS: usize = 128;
const HARDWARE_FINGERPRINT_HEX_LENGTH: usize = 64;
const MAX_EXTENSIONS: usize = 32;
const MAX_EXTENSION_VALUE_BYTES: usize = 256;

pub struct DeviceRegistrationService<'a> {
    crypto: IdentityCrypto,
    secret_store: &'a dyn ProtectedSecretStore,
}

impl<'a> DeviceRegistrationService<'a> {
    #[must_use]
    pub const fn new(secret_store: &'a dyn ProtectedSecretStore) -> Self {
        Self {
            crypto: IdentityCrypto::new(),
            secret_store,
        }
    }

    pub fn register_current_device(
        &self,
        registration_path: &Path,
        root_identity: &UnlockedFormalIdentity,
        device_name: &str,
        device_type: DeviceType,
        created_at_unix_ms: u64,
    ) -> Result<RegisteredDevice, DeviceRegistrationError> {
        self.register_current_device_with_hardware(
            registration_path,
            root_identity,
            device_name,
            device_type,
            None,
            created_at_unix_ms,
        )
    }

    pub fn register_current_device_with_hardware(
        &self,
        registration_path: &Path,
        root_identity: &UnlockedFormalIdentity,
        device_name: &str,
        device_type: DeviceType,
        hardware_fingerprint: Option<&str>,
        created_at_unix_ms: u64,
    ) -> Result<RegisteredDevice, DeviceRegistrationError> {
        validate_new_target(registration_path, "ydevice").map_err(map_atomic_file_error)?;
        validate_device_name(device_name)?;
        validate_hardware_fingerprint(hardware_fingerprint)?;
        if created_at_unix_ms == 0 {
            return Err(DeviceRegistrationError::new(
                DeviceRegistrationErrorKind::InvalidMetadata,
            ));
        }
        let device_id = DeviceId::from_random(&self.crypto)?;
        let signing_key = self.crypto.generate_signing_key().map_err(|_| {
            DeviceRegistrationError::new(DeviceRegistrationErrorKind::CryptoUnavailable)
        })?;
        let claims = DeviceLicenseClaims {
            license_version: LICENSE_VERSION,
            device_id,
            person_id: root_identity.identity().person_id().clone(),
            device_public_key: signing_key.public_key(),
            device_name: device_name.to_owned(),
            device_type,
            hardware_fingerprint: hardware_fingerprint.map(str::to_owned),
            created_at_unix_ms,
            extensions: BTreeMap::new(),
        };
        let claims_bytes = claims.canonical_bytes()?;
        let domain = device_signature_domain()?;
        let root_signature = root_identity.sign_root(&domain, &claims_bytes);
        let license = DeviceLicense {
            claims,
            root_signature,
        };
        license.verify(root_identity.identity())?;

        let secret_reference = ProtectedSecretRef::for_device_id(license.device_id().as_str());
        let registration = DeviceRegistrationWire {
            registration_version: REGISTRATION_VERSION,
            secret_reference: secret_reference.as_str().to_owned(),
            license: encode(&license.to_bytes()?),
        };
        let registration_bytes = serde_json::to_vec(&registration).map_err(|_| {
            DeviceRegistrationError::new(DeviceRegistrationErrorKind::RegistrationMalformed)
        })?;
        let mut staged_registration = stage_new_file(
            registration_path,
            "ydevice",
            MAX_REGISTRATION_BYTES,
            &registration_bytes,
            &self.crypto,
        )
        .map_err(map_atomic_file_error)?;
        let secret = signing_key.export_secret();
        if let Err(error) = self.secret_store.store_new(&secret_reference, &secret) {
            if staged_registration.abort().is_err() {
                return Err(DeviceRegistrationError::new(
                    DeviceRegistrationErrorKind::RollbackFailed,
                ));
            }
            return Err(map_secret_store_error(error));
        }
        if let Err(error) = staged_registration.try_commit().map_err(map_atomic_file_error) {
            if let Err(cleanup_error) = self.secret_store.delete(&secret_reference)
                && cleanup_error.kind() != ProtectedSecretStoreErrorKind::NotFound
            {
                staged_registration.preserve_for_retirement();
                return Err(DeviceRegistrationError::new(
                    DeviceRegistrationErrorKind::RollbackFailed,
                ));
            }
            if staged_registration.abort().is_err() {
                return Err(DeviceRegistrationError::new(
                    DeviceRegistrationErrorKind::RollbackFailed,
                ));
            }
            return Err(error);
        }

        match self.load_registered_device(registration_path, root_identity.identity()) {
            Ok(registered) => Ok(registered),
            Err(error) => {
                if rollback_new_registration(
                    registration_path,
                    self.secret_store,
                    &secret_reference,
                )
                .is_err()
                {
                    return Err(DeviceRegistrationError::new(
                        DeviceRegistrationErrorKind::RollbackFailed,
                    ));
                }
                Err(error)
            }
        }
    }

    pub fn provision_current_device_with_hardware(
        &self,
        registration_path: &Path,
        root_identity: &UnlockedFormalIdentity,
        device_name: &str,
        device_type: DeviceType,
        hardware_fingerprint: Option<&str>,
        created_at_unix_ms: u64,
    ) -> Result<ProvisionedRegisteredDevice<'a>, DeviceRegistrationError> {
        let device = self.register_current_device_with_hardware(
            registration_path,
            root_identity,
            device_name,
            device_type,
            hardware_fingerprint,
            created_at_unix_ms,
        )?;
        Ok(ProvisionedRegisteredDevice::created(
            device,
            registration_path.to_path_buf(),
            self.secret_store,
        ))
    }

    pub fn load_provisioned_device(
        &self,
        registration_path: &Path,
        identity: &PersonIdentity,
    ) -> Result<ProvisionedRegisteredDevice<'a>, DeviceRegistrationError> {
        self.load_registered_device(registration_path, identity)
            .map(ProvisionedRegisteredDevice::reused)
    }

    pub fn load_registered_device(
        &self,
        registration_path: &Path,
        identity: &PersonIdentity,
    ) -> Result<RegisteredDevice, DeviceRegistrationError> {
        let bytes = read_registration(registration_path)?;
        let wire: DeviceRegistrationWire = serde_json::from_slice(&bytes).map_err(|_| {
            DeviceRegistrationError::new(DeviceRegistrationErrorKind::RegistrationMalformed)
        })?;
        let canonical = serde_json::to_vec(&wire).map_err(|_| {
            DeviceRegistrationError::new(DeviceRegistrationErrorKind::RegistrationMalformed)
        })?;
        if canonical != bytes || wire.registration_version != REGISTRATION_VERSION {
            return Err(DeviceRegistrationError::new(
                DeviceRegistrationErrorKind::RegistrationMalformed,
            ));
        }
        let license = DeviceLicense::from_bytes(&decode(&wire.license)?)?;
        license.verify(identity)?;
        let expected_reference = ProtectedSecretRef::for_device_id(license.device_id().as_str());
        let actual_reference = ProtectedSecretRef::new(wire.secret_reference).map_err(|_| {
            DeviceRegistrationError::new(DeviceRegistrationErrorKind::RegistrationMalformed)
        })?;
        if actual_reference != expected_reference {
            return Err(DeviceRegistrationError::new(
                DeviceRegistrationErrorKind::RegistrationMalformed,
            ));
        }
        let secret = self
            .secret_store
            .load(&actual_reference)
            .map_err(map_secret_store_error)?;
        let signing_key = SigningKeyHandle::from_secret_bytes(secret).map_err(|_| {
            DeviceRegistrationError::new(DeviceRegistrationErrorKind::SecretInvalid)
        })?;
        if signing_key.public_key() != *license.device_public_key() {
            return Err(DeviceRegistrationError::new(
                DeviceRegistrationErrorKind::SecretInvalid,
            ));
        }
        Ok(RegisteredDevice {
            license,
            signing_key,
        })
    }
}

fn rollback_new_registration(
    registration_path: &Path,
    secret_store: &dyn ProtectedSecretStore,
    secret_reference: &ProtectedSecretRef,
) -> Result<(), DeviceRegistrationError> {
    // Keep the public reference until this newly created secret is retired.
    if let Err(error) = secret_store.delete(secret_reference)
        && error.kind() != ProtectedSecretStoreErrorKind::NotFound
    {
        return Err(DeviceRegistrationError::new(
            DeviceRegistrationErrorKind::RollbackFailed,
        ));
    }
    match fs::remove_file(registration_path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {
            return Err(DeviceRegistrationError::new(
                DeviceRegistrationErrorKind::RollbackFailed,
            ));
        }
    }
    Ok(())
}

pub struct ProvisionedRegisteredDevice<'a> {
    device: Option<RegisteredDevice>,
    registration_path: Option<PathBuf>,
    secret_reference: Option<ProtectedSecretRef>,
    secret_store: Option<&'a dyn ProtectedSecretStore>,
}

impl<'a> ProvisionedRegisteredDevice<'a> {
    fn created(
        device: RegisteredDevice,
        registration_path: PathBuf,
        secret_store: &'a dyn ProtectedSecretStore,
    ) -> Self {
        let secret_reference =
            ProtectedSecretRef::for_device_id(device.license().device_id().as_str());
        Self {
            device: Some(device),
            registration_path: Some(registration_path),
            secret_reference: Some(secret_reference),
            secret_store: Some(secret_store),
        }
    }

    fn reused(device: RegisteredDevice) -> Self {
        Self {
            device: Some(device),
            registration_path: None,
            secret_reference: None,
            secret_store: None,
        }
    }

    #[must_use]
    pub fn device(&self) -> &RegisteredDevice {
        self.device.as_ref().expect("provisioned device is active")
    }

    #[must_use]
    pub const fn was_created(&self) -> bool {
        self.registration_path.is_some()
    }

    pub fn rollback(mut self) -> Result<(), DeviceRegistrationError> {
        self.rollback_inner()
    }

    #[must_use]
    pub fn commit(mut self) -> RegisteredDevice {
        self.registration_path = None;
        self.secret_reference = None;
        self.secret_store = None;
        self.device.take().expect("provisioned device is active")
    }

    fn rollback_inner(&mut self) -> Result<(), DeviceRegistrationError> {
        let Some(registration_path) = self.registration_path.as_ref() else {
            self.device.take();
            return Ok(());
        };
        let secret_store = self
            .secret_store
            .expect("created device has a secret store");
        let secret_reference = self
            .secret_reference
            .as_ref()
            .expect("created device has a secret reference");
        rollback_new_registration(registration_path, secret_store, secret_reference)?;
        self.registration_path = None;
        self.secret_reference = None;
        self.secret_store = None;
        self.device.take();
        Ok(())
    }
}

impl Drop for ProvisionedRegisteredDevice<'_> {
    fn drop(&mut self) {
        let _ = self.rollback_inner();
    }
}

pub struct RegisteredDevice {
    license: DeviceLicense,
    signing_key: SigningKeyHandle,
}

impl RegisteredDevice {
    #[must_use]
    pub const fn license(&self) -> &DeviceLicense {
        &self.license
    }

    #[must_use]
    pub fn sign_device(&self, domain: &SignatureDomain, message: &[u8]) -> SignatureBytes {
        self.signing_key.sign(domain, message)
    }
}

pub struct DeviceLicense {
    claims: DeviceLicenseClaims,
    root_signature: SignatureBytes,
}

impl DeviceLicense {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, DeviceRegistrationError> {
        if bytes.is_empty()
            || bytes.len() > usize::try_from(MAX_REGISTRATION_BYTES).unwrap_or(usize::MAX)
        {
            return Err(DeviceRegistrationError::new(
                DeviceRegistrationErrorKind::LicenseMalformed,
            ));
        }
        let wire: DeviceLicenseWire = serde_json::from_slice(bytes).map_err(|_| {
            DeviceRegistrationError::new(DeviceRegistrationErrorKind::LicenseMalformed)
        })?;
        if serde_json::to_vec(&wire).map_err(|_| {
            DeviceRegistrationError::new(DeviceRegistrationErrorKind::LicenseMalformed)
        })? != bytes
        {
            return Err(DeviceRegistrationError::new(
                DeviceRegistrationErrorKind::LicenseMalformed,
            ));
        }
        let claims = DeviceLicenseClaims::from_wire(wire.claims)?;
        let root_signature = SignatureBytes::from_bytes(decode_array(&wire.root_signature)?);
        Ok(Self {
            claims,
            root_signature,
        })
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, DeviceRegistrationError> {
        let wire = DeviceLicenseWire {
            claims: self.claims.to_wire(),
            root_signature: encode(self.root_signature.as_bytes()),
        };
        serde_json::to_vec(&wire).map_err(|_| {
            DeviceRegistrationError::new(DeviceRegistrationErrorKind::LicenseMalformed)
        })
    }

    pub fn verify(&self, identity: &PersonIdentity) -> Result<(), DeviceRegistrationError> {
        self.verify_public(identity.person_id(), identity.identity_public_key())
    }

    pub fn verify_public(
        &self,
        person_id: &PersonId,
        identity_public_key: &PublicSigningKey,
    ) -> Result<(), DeviceRegistrationError> {
        if self.claims.license_version != LICENSE_VERSION
            || &self.claims.person_id != person_id
            || &self.claims.device_public_key == identity_public_key
            || &PersonId::from_public_key(identity_public_key) != person_id
        {
            return Err(DeviceRegistrationError::new(
                DeviceRegistrationErrorKind::IdentityMismatch,
            ));
        }
        validate_device_name(&self.claims.device_name)?;
        validate_hardware_fingerprint(self.claims.hardware_fingerprint.as_deref())?;
        if self.claims.created_at_unix_ms == 0 {
            return Err(DeviceRegistrationError::new(
                DeviceRegistrationErrorKind::InvalidMetadata,
            ));
        }
        validate_extensions(&self.claims.extensions)?;
        identity_public_key
            .verify(
                &device_signature_domain()?,
                &self.claims.canonical_bytes()?,
                &self.root_signature,
            )
            .map_err(|_| {
                DeviceRegistrationError::new(DeviceRegistrationErrorKind::SignatureInvalid)
            })
    }

    #[must_use]
    pub const fn device_id(&self) -> &DeviceId {
        &self.claims.device_id
    }

    #[must_use]
    pub const fn person_id(&self) -> &PersonId {
        &self.claims.person_id
    }

    #[must_use]
    pub const fn device_public_key(&self) -> &PublicSigningKey {
        &self.claims.device_public_key
    }

    #[must_use]
    pub fn device_name(&self) -> &str {
        &self.claims.device_name
    }

    #[must_use]
    pub const fn device_type(&self) -> DeviceType {
        self.claims.device_type
    }

    #[must_use]
    pub fn hardware_fingerprint(&self) -> Option<&str> {
        self.claims.hardware_fingerprint.as_deref()
    }

    #[must_use]
    pub const fn created_at_unix_ms(&self) -> u64 {
        self.claims.created_at_unix_ms
    }

    #[must_use]
    pub const fn root_signature(&self) -> &SignatureBytes {
        &self.root_signature
    }

    #[must_use]
    pub fn extensions(&self) -> &BTreeMap<String, String> {
        &self.claims.extensions
    }
}

struct DeviceLicenseClaims {
    license_version: u16,
    device_id: DeviceId,
    person_id: PersonId,
    device_public_key: PublicSigningKey,
    device_name: String,
    device_type: DeviceType,
    hardware_fingerprint: Option<String>,
    created_at_unix_ms: u64,
    extensions: BTreeMap<String, String>,
}

impl DeviceLicenseClaims {
    fn canonical_bytes(&self) -> Result<Vec<u8>, DeviceRegistrationError> {
        serde_json::to_vec(&self.to_wire()).map_err(|_| {
            DeviceRegistrationError::new(DeviceRegistrationErrorKind::LicenseMalformed)
        })
    }

    fn to_wire(&self) -> DeviceLicenseClaimsWire {
        DeviceLicenseClaimsWire {
            license_version: self.license_version,
            device_id: self.device_id.as_str().to_owned(),
            person_id: self.person_id.as_str().to_owned(),
            device_public_key: encode(self.device_public_key.as_bytes()),
            device_name: self.device_name.clone(),
            device_type: self.device_type,
            hardware_fingerprint: self.hardware_fingerprint.clone(),
            created_at_unix_ms: self.created_at_unix_ms,
            extensions: self.extensions.clone(),
        }
    }

    fn from_wire(wire: DeviceLicenseClaimsWire) -> Result<Self, DeviceRegistrationError> {
        let claims = Self {
            license_version: wire.license_version,
            device_id: DeviceId::parse(wire.device_id)?,
            person_id: PersonId::parse(wire.person_id).map_err(|_| {
                DeviceRegistrationError::new(DeviceRegistrationErrorKind::LicenseMalformed)
            })?,
            device_public_key: PublicSigningKey::from_bytes(decode_array(&wire.device_public_key)?)
                .map_err(|_| {
                    DeviceRegistrationError::new(DeviceRegistrationErrorKind::LicenseMalformed)
                })?,
            device_name: wire.device_name,
            device_type: wire.device_type,
            hardware_fingerprint: wire.hardware_fingerprint,
            created_at_unix_ms: wire.created_at_unix_ms,
            extensions: wire.extensions,
        };
        if claims.license_version != LICENSE_VERSION || claims.created_at_unix_ms == 0 {
            return Err(DeviceRegistrationError::new(
                DeviceRegistrationErrorKind::LicenseMalformed,
            ));
        }
        validate_device_name(&claims.device_name)?;
        validate_hardware_fingerprint(claims.hardware_fingerprint.as_deref())?;
        validate_extensions(&claims.extensions)?;
        Ok(claims)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct DeviceId(String);

impl DeviceId {
    fn from_random(crypto: &IdentityCrypto) -> Result<Self, DeviceRegistrationError> {
        crypto
            .random_identifier::<16>()
            .map(|bytes| Self(hex(&bytes)))
            .map_err(|_| {
                DeviceRegistrationError::new(DeviceRegistrationErrorKind::CryptoUnavailable)
            })
    }

    pub fn parse(value: impl Into<String>) -> Result<Self, DeviceRegistrationError> {
        let value = value.into();
        if value.len() != 32
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(DeviceRegistrationError::new(
                DeviceRegistrationErrorKind::LicenseMalformed,
            ));
        }
        Ok(Self(value))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceType {
    Desktop,
    Laptop,
    Phone,
    Tablet,
    Server,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceRegistrationErrorKind {
    InvalidPath,
    AlreadyRegistered,
    IoFailure,
    InvalidMetadata,
    RegistrationMalformed,
    LicenseMalformed,
    IdentityMismatch,
    SignatureInvalid,
    SecretMissing,
    SecretInvalid,
    SecretStoreUnavailable,
    SecretStoreResourceExhausted,
    CryptoUnavailable,
    RollbackFailed,
}

pub struct DeviceRegistrationError {
    kind: DeviceRegistrationErrorKind,
}

impl DeviceRegistrationError {
    const fn new(kind: DeviceRegistrationErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> DeviceRegistrationErrorKind {
        self.kind
    }
}

impl fmt::Debug for DeviceRegistrationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DeviceRegistrationError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for DeviceRegistrationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "device registration failed: {:?}", self.kind)
    }
}

impl Error for DeviceRegistrationError {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceRegistrationWire {
    registration_version: u16,
    secret_reference: String,
    license: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceLicenseWire {
    claims: DeviceLicenseClaimsWire,
    root_signature: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceLicenseClaimsWire {
    license_version: u16,
    device_id: String,
    person_id: String,
    device_public_key: String,
    device_name: String,
    device_type: DeviceType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hardware_fingerprint: Option<String>,
    created_at_unix_ms: u64,
    extensions: BTreeMap<String, String>,
}

fn validate_registration_path(path: &Path) -> Result<(), DeviceRegistrationError> {
    if !path.is_absolute()
        || path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_none_or(|extension| !extension.eq_ignore_ascii_case("ydevice"))
        || path.parent().is_none_or(|parent| !parent.is_dir())
    {
        return Err(DeviceRegistrationError::new(
            DeviceRegistrationErrorKind::InvalidPath,
        ));
    }
    Ok(())
}

fn validate_device_name(name: &str) -> Result<(), DeviceRegistrationError> {
    if name.trim().is_empty()
        || name.chars().count() > MAX_DEVICE_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(DeviceRegistrationError::new(
            DeviceRegistrationErrorKind::InvalidMetadata,
        ));
    }
    Ok(())
}

fn validate_hardware_fingerprint(fingerprint: Option<&str>) -> Result<(), DeviceRegistrationError> {
    if fingerprint.is_some_and(|value| {
        value.len() != HARDWARE_FINGERPRINT_HEX_LENGTH
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }) {
        return Err(DeviceRegistrationError::new(
            DeviceRegistrationErrorKind::InvalidMetadata,
        ));
    }
    Ok(())
}

fn validate_extensions(
    extensions: &BTreeMap<String, String>,
) -> Result<(), DeviceRegistrationError> {
    if extensions.len() > MAX_EXTENSIONS
        || extensions.iter().any(|(key, value)| {
            key.len() < 3
                || key.len() > 96
                || !key.is_ascii()
                || !key.contains('.')
                || key.starts_with('.')
                || key.ends_with('.')
                || key.split('.').any(str::is_empty)
                || key.bytes().any(|byte| {
                    !(byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'.')
                })
                || value.len() > MAX_EXTENSION_VALUE_BYTES
        })
    {
        return Err(DeviceRegistrationError::new(
            DeviceRegistrationErrorKind::InvalidMetadata,
        ));
    }
    Ok(())
}

fn read_registration(path: &Path) -> Result<Vec<u8>, DeviceRegistrationError> {
    validate_registration_path(path)?;
    let metadata = fs::metadata(path)
        .map_err(|_| DeviceRegistrationError::new(DeviceRegistrationErrorKind::IoFailure))?;
    if !metadata.is_file() || metadata.len() > MAX_REGISTRATION_BYTES {
        return Err(DeviceRegistrationError::new(
            DeviceRegistrationErrorKind::RegistrationMalformed,
        ));
    }
    fs::read(path).map_err(|_| DeviceRegistrationError::new(DeviceRegistrationErrorKind::IoFailure))
}

fn map_secret_store_error(error: crate::ProtectedSecretStoreError) -> DeviceRegistrationError {
    let kind = match error.kind() {
        ProtectedSecretStoreErrorKind::NotFound => DeviceRegistrationErrorKind::SecretMissing,
        ProtectedSecretStoreErrorKind::AlreadyExists => {
            DeviceRegistrationErrorKind::AlreadyRegistered
        }
        ProtectedSecretStoreErrorKind::InvalidSecret => DeviceRegistrationErrorKind::SecretInvalid,
        ProtectedSecretStoreErrorKind::Unavailable => {
            DeviceRegistrationErrorKind::SecretStoreUnavailable
        }
        ProtectedSecretStoreErrorKind::ResourceExhausted => {
            DeviceRegistrationErrorKind::SecretStoreResourceExhausted
        }
    };
    DeviceRegistrationError::new(kind)
}

fn device_signature_domain() -> Result<SignatureDomain, DeviceRegistrationError> {
    SignatureDomain::new(DEVICE_SIGNATURE_DOMAIN)
        .map_err(|_| DeviceRegistrationError::new(DeviceRegistrationErrorKind::InvalidMetadata))
}

fn decode(value: &str) -> Result<Vec<u8>, DeviceRegistrationError> {
    decode_base64(value)
        .map_err(|_| DeviceRegistrationError::new(DeviceRegistrationErrorKind::LicenseMalformed))
}

fn decode_array<const N: usize>(value: &str) -> Result<[u8; N], DeviceRegistrationError> {
    decode_base64_array(value)
        .map_err(|_| DeviceRegistrationError::new(DeviceRegistrationErrorKind::LicenseMalformed))
}

fn map_atomic_file_error(error: AtomicFileErrorKind) -> DeviceRegistrationError {
    let kind = match error {
        AtomicFileErrorKind::InvalidPath => DeviceRegistrationErrorKind::InvalidPath,
        AtomicFileErrorKind::TargetExists => DeviceRegistrationErrorKind::AlreadyRegistered,
        AtomicFileErrorKind::TooLarge => DeviceRegistrationErrorKind::RegistrationMalformed,
        AtomicFileErrorKind::IoFailure => DeviceRegistrationErrorKind::IoFailure,
        AtomicFileErrorKind::RandomUnavailable => DeviceRegistrationErrorKind::CryptoUnavailable,
        AtomicFileErrorKind::RollbackFailed => DeviceRegistrationErrorKind::RollbackFailed,
    };
    DeviceRegistrationError::new(kind)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};
    use zeroize::Zeroize;

    use crate::{
        BackupConfirmationState, FormalIdentityPackageService, KdfParameters,
        ProtectedSecretStoreError, SecretBytes, SecretInput,
    };

    use super::*;

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-device-registration-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create test root");
            Self(path.canonicalize().expect("canonical test root"))
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove test root");
        }
    }

    #[derive(Default)]
    struct MemorySecretStore {
        values: Mutex<HashMap<String, Vec<u8>>>,
        load_failure: Mutex<Option<ProtectedSecretStoreErrorKind>>,
        delete_failure: Mutex<Option<ProtectedSecretStoreErrorKind>>,
        delete_attempts: Mutex<Vec<String>>,
    }

    struct FailingSecretStore;

    #[derive(Default)]
    struct CollidingSecretStore(MemorySecretStore);

    struct CommitConflictingSecretStore {
        inner: MemorySecretStore,
        registration_path: PathBuf,
    }

    struct CleanupFailingSecretStore {
        directory: PathBuf,
    }

    impl ProtectedSecretStore for FailingSecretStore {
        fn store_new(
            &self,
            _reference: &ProtectedSecretRef,
            _secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            Err(ProtectedSecretStoreError::new(
                ProtectedSecretStoreErrorKind::Unavailable,
            ))
        }

        fn load(
            &self,
            _reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            Err(ProtectedSecretStoreError::new(
                ProtectedSecretStoreErrorKind::NotFound,
            ))
        }

        fn delete(&self, _reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            Err(ProtectedSecretStoreError::new(
                ProtectedSecretStoreErrorKind::NotFound,
            ))
        }
    }

    impl ProtectedSecretStore for CleanupFailingSecretStore {
        fn store_new(
            &self,
            _reference: &ProtectedSecretRef,
            _secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            let temporary = fs::read_dir(&self.directory)
                .expect("read registration directory")
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .find(|path| {
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.ends_with(".tmp"))
                })
                .expect("staged registration");
            fs::remove_file(&temporary).expect("replace staged file");
            fs::create_dir(&temporary).expect("block staged cleanup");
            Err(ProtectedSecretStoreError::new(
                ProtectedSecretStoreErrorKind::Unavailable,
            ))
        }

        fn load(
            &self,
            _reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            Err(ProtectedSecretStoreError::new(
                ProtectedSecretStoreErrorKind::NotFound,
            ))
        }

        fn delete(&self, _reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            Err(ProtectedSecretStoreError::new(
                ProtectedSecretStoreErrorKind::NotFound,
            ))
        }
    }

    impl MemorySecretStore {
        fn replace(&self, reference: &ProtectedSecretRef, secret: Vec<u8>) {
            self.values
                .lock()
                .expect("secret store lock")
                .insert(reference.as_str().to_owned(), secret);
        }
    }

    impl ProtectedSecretStore for CollidingSecretStore {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            _secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            let existing = SecretBytes::from_bytes(vec![99; 32]).expect("synthetic existing secret");
            self.0.store_new(reference, &existing)?;
            Err(ProtectedSecretStoreError::new(
                ProtectedSecretStoreErrorKind::AlreadyExists,
            ))
        }

        fn load(
            &self,
            reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            self.0.load(reference)
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.0.delete(reference)
        }
    }

    impl ProtectedSecretStore for CommitConflictingSecretStore {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            self.inner.store_new(reference, secret)?;
            fs::write(&self.registration_path, b"concurrent-registration")
                .expect("inject commit conflict");
            Ok(())
        }

        fn load(
            &self,
            reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            self.inner.load(reference)
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.inner.delete(reference)
        }
    }

    impl ProtectedSecretStore for MemorySecretStore {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            let mut values = self.values.lock().map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
            })?;
            if values.contains_key(reference.as_str()) {
                return Err(ProtectedSecretStoreError::new(
                    ProtectedSecretStoreErrorKind::AlreadyExists,
                ));
            }
            values.insert(reference.as_str().to_owned(), secret.expose().to_vec());
            Ok(())
        }

        fn load(
            &self,
            reference: &ProtectedSecretRef,
        ) -> Result<SecretBytes, ProtectedSecretStoreError> {
            if let Some(kind) = *self.load_failure.lock().expect("load failure lock") {
                return Err(ProtectedSecretStoreError::new(kind));
            }
            let values = self.values.lock().map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
            })?;
            let secret = values.get(reference.as_str()).ok_or_else(|| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
            })?;
            SecretBytes::from_bytes(secret.clone()).map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
            })
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.delete_attempts
                .lock()
                .expect("delete attempts lock")
                .push(reference.as_str().to_owned());
            if let Some(kind) = *self.delete_failure.lock().expect("delete failure lock") {
                return Err(ProtectedSecretStoreError::new(kind));
            }
            self.values
                .lock()
                .map_err(|_| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
                })?
                .remove(reference.as_str())
                .map(|mut secret| secret.zeroize())
                .ok_or_else(|| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
                })
        }
    }

    fn root_identity(root: &TestRoot) -> UnlockedFormalIdentity {
        let package = root.0.join(format!(
            "identity-{}.yid",
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let password = SecretInput::from_utf8("device test password".to_owned()).expect("password");
        let service = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
            memory_kib: 19_456,
            iterations: 1,
            parallelism: 1,
        })
        .expect("package service");
        let mut creation = service
            .create_at_path(
                &package,
                "device-test",
                "Device Test Person",
                &password,
                1_750_000_100_000,
            )
            .expect("create root identity");
        assert_eq!(creation.backup_state(), BackupConfirmationState::Required);
        creation.confirm_backup();
        creation.into_unlocked().expect("confirmed root identity")
    }

    #[test]
    fn registers_and_loads_device_without_retaining_root_private_key() {
        let root = TestRoot::new();
        let root_identity = root_identity(&root);
        let public_identity = root_identity.identity().clone();
        let store = MemorySecretStore::default();
        let registration_path = root.0.join("current.ydevice");
        let service = DeviceRegistrationService::new(&store);
        let registered = service
            .register_current_device(
                &registration_path,
                &root_identity,
                "Home Desktop",
                DeviceType::Desktop,
                1_750_000_100_001,
            )
            .expect("register device");
        let device_id = registered.license().device_id().as_str().to_owned();
        drop(registered);
        drop(root_identity);

        let loaded = service
            .load_registered_device(&registration_path, &public_identity)
            .expect("load registered device");
        let domain = SignatureDomain::new("workspace.challenge").expect("domain");
        let signature = loaded.sign_device(&domain, b"one-time challenge");
        loaded
            .license()
            .device_public_key()
            .verify(&domain, b"one-time challenge", &signature)
            .expect("device signature");

        assert_eq!(loaded.license().device_id().as_str(), device_id);
        assert!(loaded.license().person_id() == public_identity.person_id());
        assert_eq!(loaded.license().device_name(), "Home Desktop");
    }

    #[test]
    fn provisioned_device_rollback_removes_new_but_preserves_reused_registration() {
        let root = TestRoot::new();
        let root_identity = root_identity(&root);
        let store = MemorySecretStore::default();
        let path = root.0.join("current.ydevice");
        let service = DeviceRegistrationService::new(&store);
        let provisioned = service
            .provision_current_device_with_hardware(
                &path,
                &root_identity,
                "Provisioned Desktop",
                DeviceType::Desktop,
                Some(&"1".repeat(64)),
                1_750_000_100_010,
            )
            .expect("provision device");
        let reference =
            ProtectedSecretRef::for_device_id(provisioned.device().license().device_id().as_str());
        assert!(path.is_file());
        store.load(&reference).expect("new secret");
        provisioned.rollback().expect("rollback new device");
        assert!(!path.exists());
        let Err(error) = store.load(&reference) else {
            panic!("rolled back secret must be absent");
        };
        assert_eq!(error.kind(), ProtectedSecretStoreErrorKind::NotFound);

        let deletes_before_commit = store.delete_attempts.lock().expect("delete attempts lock").len();
        let existing = service
            .provision_current_device_with_hardware(
                &path,
                &root_identity,
                "Existing Desktop",
                DeviceType::Desktop,
                None,
                1_750_000_100_011,
            )
            .expect("existing registration")
            .commit();
        let existing_reference =
            ProtectedSecretRef::for_device_id(existing.license().device_id().as_str());
        drop(existing);
        assert_eq!(store.delete_attempts.lock().expect("delete attempts lock").len(), deletes_before_commit);
        let reused = service
            .load_provisioned_device(&path, root_identity.identity())
            .expect("load reused device");
        assert!(!reused.was_created());
        let deletes_before_reuse = store.delete_attempts.lock().expect("delete attempts lock").len();
        reused.rollback().expect("rollback reused receipt");
        assert!(path.is_file());
        store.load(&existing_reference).expect("preserved secret");
        assert_eq!(store.delete_attempts.lock().expect("delete attempts lock").len(), deletes_before_reuse);
    }

    #[test]
    fn provisioned_device_rollback_preserves_registration_when_secret_retirement_fails() {
        let root = TestRoot::new();
        let identity = root_identity(&root);
        let store = MemorySecretStore::default();
        let path = root.0.join("current.ydevice");
        let service = DeviceRegistrationService::new(&store);
        let provisioned = service
            .provision_current_device_with_hardware(
                &path,
                &identity,
                "Rollback Desktop",
                DeviceType::Desktop,
                None,
                1_750_000_100_013,
            )
            .expect("provision new device");
        let reference = ProtectedSecretRef::for_device_id(
            provisioned.device().license().device_id().as_str(),
        );
        let registration = fs::read(&path).expect("original registration");
        *store.delete_failure.lock().expect("delete failure lock") =
            Some(ProtectedSecretStoreErrorKind::Unavailable);

        let error = provisioned.rollback().expect_err("secret retirement failed");
        assert_eq!(error.kind(), DeviceRegistrationErrorKind::RollbackFailed);
        assert_eq!(fs::read(&path).expect("retained registration"), registration);
        store.load(&reference).expect("unretired secret remains");
        assert!(store.delete_attempts.lock().expect("delete attempts lock")
            .iter().all(|attempt| attempt == reference.as_str()));

        *store.delete_failure.lock().expect("delete failure lock") = None;
        rollback_new_registration(&path, &store, &reference).expect("finish exact rollback");
        assert!(!path.exists());
        assert_eq!(store.load(&reference).err().expect("retired secret").kind(),
            ProtectedSecretStoreErrorKind::NotFound);
    }

    #[test]
    fn failed_registration_verification_preserves_its_reference_until_secret_retirement() {
        let root = TestRoot::new();
        let identity = root_identity(&root);
        let store = MemorySecretStore::default();
        *store.load_failure.lock().expect("load failure lock") =
            Some(ProtectedSecretStoreErrorKind::Unavailable);
        *store.delete_failure.lock().expect("delete failure lock") =
            Some(ProtectedSecretStoreErrorKind::Unavailable);
        let path = root.0.join("current.ydevice");

        let error = DeviceRegistrationService::new(&store)
            .register_current_device(&path, &identity, "Rollback Desktop", DeviceType::Desktop,
                1_750_000_100_014)
            .err().expect("verification and cleanup fail");
        assert_eq!(error.kind(), DeviceRegistrationErrorKind::RollbackFailed);
        let retained = fs::read(&path).expect("retained failed registration");
        let wire: DeviceRegistrationWire = serde_json::from_slice(&retained).expect("public reference");
        let reference = ProtectedSecretRef::new(wire.secret_reference).expect("original reference");
        assert_eq!(*store.delete_attempts.lock().expect("delete attempts lock"),
            vec![reference.as_str().to_owned()]);
        *store.load_failure.lock().expect("load failure lock") = None;
        store.load(&reference).expect("unretired secret");
        *store.delete_failure.lock().expect("delete failure lock") = None;
        rollback_new_registration(&path, &store, &reference).expect("retire original failed registration");
        assert!(!path.exists());
        assert_eq!(store.load(&reference).err().expect("retired secret").kind(),
            ProtectedSecretStoreErrorKind::NotFound);
    }

    #[test]
    fn device_secret_collision_never_retires_the_preexisting_value() {
        let root = TestRoot::new();
        let identity = root_identity(&root);
        let store = CollidingSecretStore::default();
        let path = root.0.join("current.ydevice");

        let error = DeviceRegistrationService::new(&store)
            .register_current_device(&path, &identity, "Collision Desktop", DeviceType::Desktop,
                1_750_000_100_015)
            .err().expect("secret collision");
        assert_eq!(error.kind(), DeviceRegistrationErrorKind::AlreadyRegistered);
        assert!(!path.exists());
        assert!(store.0.delete_attempts.lock().expect("delete attempts lock").is_empty());
        let values = store.0.values.lock().expect("secret store lock");
        assert_eq!(values.len(), 1);
        assert!(values.values().all(|value| value.as_slice() == [99; 32]));
    }

    #[test]
    fn registration_commit_conflict_preserves_only_unretired_owned_reference() {
        for failure in [None, Some(ProtectedSecretStoreErrorKind::Unavailable)] {
            let root = TestRoot::new();
            let identity = root_identity(&root);
            let path = root.0.join("current.ydevice");
            let store = CommitConflictingSecretStore {
                inner: MemorySecretStore::default(),
                registration_path: path.clone(),
            };
            *store.inner.delete_failure.lock().expect("delete failure lock") = failure;

            let error = DeviceRegistrationService::new(&store)
                .register_current_device(&path, &identity, "Commit Desktop", DeviceType::Desktop,
                    1_750_000_100_016)
                .err().expect("commit conflict");
            assert_eq!(fs::read(&path).expect("competing registration"),
                b"concurrent-registration");
            let staged: Vec<_> = fs::read_dir(&root.0).expect("fixture root")
                .map(|entry| entry.expect("fixture entry").path())
                .filter(|candidate| candidate.file_name().and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".tmp")))
                .collect();
            let deletes = store.inner.delete_attempts.lock().expect("delete attempts lock");
            assert_eq!(deletes.len(), 1);
            let reference = ProtectedSecretRef::new(deletes[0].clone()).expect("owned reference");
            drop(deletes);
            if failure.is_some() {
                assert_eq!(error.kind(), DeviceRegistrationErrorKind::RollbackFailed);
                assert_eq!(staged.len(), 1);
                let wire: DeviceRegistrationWire = serde_json::from_slice(
                    &fs::read(&staged[0]).expect("original staged registration"),
                ).expect("retained public reference");
                assert_eq!(wire.secret_reference, reference.as_str());
                store.load(&reference).expect("unretired owned secret");
                *store.inner.delete_failure.lock().expect("delete failure lock") = None;
                store.delete(&reference).expect("retire exact owned secret");
                fs::remove_file(&staged[0]).expect("discard only retired staged reference");
            } else {
                assert_eq!(error.kind(), DeviceRegistrationErrorKind::AlreadyRegistered);
                assert!(staged.is_empty());
            }
            assert_eq!(store.load(&reference).err().expect("owned secret retired").kind(),
                ProtectedSecretStoreErrorKind::NotFound);
            assert_eq!(fs::read(&path).expect("competing registration remains"),
                b"concurrent-registration");
        }
    }

    #[test]
    fn same_person_gets_distinct_device_ids_and_keys() {
        let root = TestRoot::new();
        let root_identity = root_identity(&root);
        let store = MemorySecretStore::default();
        let service = DeviceRegistrationService::new(&store);

        let first = service
            .register_current_device(
                &root.0.join("first.ydevice"),
                &root_identity,
                "First Device",
                DeviceType::Desktop,
                1_750_000_100_002,
            )
            .expect("first device");
        let second = service
            .register_current_device(
                &root.0.join("second.ydevice"),
                &root_identity,
                "Second Device",
                DeviceType::Laptop,
                1_750_000_100_003,
            )
            .expect("second device");

        assert!(first.license().device_id() != second.license().device_id());
        assert!(first.license().device_public_key() != second.license().device_public_key());
        assert!(first.license().person_id() == second.license().person_id());
    }

    #[test]
    fn replaced_device_secret_is_rejected() {
        let root = TestRoot::new();
        let root_identity = root_identity(&root);
        let store = MemorySecretStore::default();
        let path = root.0.join("current.ydevice");
        let service = DeviceRegistrationService::new(&store);
        let registered = service
            .register_current_device(
                &path,
                &root_identity,
                "Desktop",
                DeviceType::Desktop,
                1_750_000_100_004,
            )
            .expect("register device");
        let reference =
            ProtectedSecretRef::for_device_id(registered.license().device_id().as_str());
        store.replace(&reference, vec![9_u8; 32]);

        let Err(error) = service.load_registered_device(&path, root_identity.identity()) else {
            panic!("replaced device key must fail");
        };
        assert_eq!(error.kind(), DeviceRegistrationErrorKind::SecretInvalid);
    }

    #[test]
    fn changed_license_claim_is_rejected_by_root_signature() {
        let root = TestRoot::new();
        let root_identity = root_identity(&root);
        let store = MemorySecretStore::default();
        let path = root.0.join("current.ydevice");
        let service = DeviceRegistrationService::new(&store);
        service
            .register_current_device(
                &path,
                &root_identity,
                "Desktop",
                DeviceType::Desktop,
                1_750_000_100_005,
            )
            .expect("register device");

        let mut registration: DeviceRegistrationWire =
            serde_json::from_slice(&fs::read(&path).expect("read registration"))
                .expect("registration");
        let mut license: DeviceLicenseWire =
            serde_json::from_slice(&decode(&registration.license).expect("decode license"))
                .expect("license");
        license.claims.device_name = "Changed Device".to_owned();
        registration.license = encode(&serde_json::to_vec(&license).expect("serialize license"));
        fs::write(
            &path,
            serde_json::to_vec(&registration).expect("registration"),
        )
        .expect("write registration");

        let Err(error) = service.load_registered_device(&path, root_identity.identity()) else {
            panic!("changed license must fail");
        };
        assert_eq!(error.kind(), DeviceRegistrationErrorKind::SignatureInvalid);
    }

    #[test]
    fn secret_store_failure_rolls_back_staged_registration() {
        let root = TestRoot::new();
        let root_identity = root_identity(&root);
        let path = root.0.join("current.ydevice");
        let service = DeviceRegistrationService::new(&FailingSecretStore);

        let Err(error) = service.register_current_device(
            &path,
            &root_identity,
            "Desktop",
            DeviceType::Desktop,
            1_750_000_100_006,
        ) else {
            panic!("secret store failure must stop registration");
        };

        assert_eq!(
            error.kind(),
            DeviceRegistrationErrorKind::SecretStoreUnavailable
        );
        assert!(!path.exists());
        assert!(fs::read_dir(&root.0).expect("read test root").all(|entry| {
            !entry
                .expect("directory entry")
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
    }

    #[test]
    fn secret_store_failure_reports_staged_cleanup_failure() {
        let root = TestRoot::new();
        let root_identity = root_identity(&root);
        let path = root.0.join("current.ydevice");
        let store = CleanupFailingSecretStore {
            directory: root.0.clone(),
        };
        let service = DeviceRegistrationService::new(&store);

        let Err(error) = service.register_current_device(
            &path,
            &root_identity,
            "Desktop",
            DeviceType::Desktop,
            1_750_000_100_012,
        ) else {
            panic!("cleanup failure must stop registration");
        };
        assert_eq!(error.kind(), DeviceRegistrationErrorKind::RollbackFailed);
        let diagnostic = fs::read_dir(&root.0)
            .expect("read test root")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|candidate| {
                candidate.is_dir()
                    && candidate
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.ends_with(".tmp"))
            })
            .expect("diagnostic staged path remains");
        assert!(!path.exists());
        fs::remove_dir(diagnostic).expect("test cleanup");
    }
}
