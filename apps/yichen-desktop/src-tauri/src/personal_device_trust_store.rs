use std::error::Error;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use base64ct::Encoding;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    PERSONAL_TRUST_MAX_BUNDLE_BYTES, PERSONAL_TRUST_MAX_DEVICE_LICENSES, PdiClientOnlySource,
    PersonalDeviceApplication, PersonalDeviceSource, PersonalTrustBundle,
};
use yichen_identity::{IdentityLocalProfile, PublicSigningKey};
use yichen_interconnect::{
    VerifiedPersonalTrustBundle, verify_personal_trust_bundle_with_local_rejections,
};

const STORE_SCHEMA_VERSION: u16 = 2;
const SLOT_A: &str = "personal-trust-a.json";
const SLOT_B: &str = "personal-trust-b.json";
const MAX_SLOT_BYTES: u64 = PERSONAL_TRUST_MAX_BUNDLE_BYTES as u64 + 256 * 1024;
const MAX_HANDSHAKE_SOURCES: usize = PERSONAL_TRUST_MAX_DEVICE_LICENSES * 4;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PersonalDeviceTrustState {
    generation: u64,
    bundle: PersonalTrustBundle,
    locally_rejected_device_ids: Vec<String>,
    applications: Vec<PersonalDeviceApplication>,
    client_only_sources: Vec<PdiClientOnlySource>,
    handshake_sequences: Vec<PersonalHandshakeSequence>,
    verified_bundle: Option<([u8; 32], VerifiedPersonalTrustBundle)>,
}

impl PersonalDeviceTrustState {
    pub(crate) fn new(
        bundle: PersonalTrustBundle,
        mut locally_rejected_device_ids: Vec<String>,
    ) -> Result<Self, PersonalDeviceTrustStoreError> {
        locally_rejected_device_ids.sort();
        if locally_rejected_device_ids
            .windows(2)
            .any(|pair| pair[0] == pair[1])
        {
            return Err(PersonalDeviceTrustStoreError::new(
                PersonalDeviceTrustStoreErrorKind::InvalidState,
            ));
        }
        Ok(Self {
            generation: 0,
            bundle,
            locally_rejected_device_ids,
            applications: Vec::new(),
            client_only_sources: Vec::new(),
            handshake_sequences: Vec::new(),
            verified_bundle: None,
        })
    }

    #[must_use]
    pub(crate) const fn generation(&self) -> u64 {
        self.generation
    }

    #[must_use]
    pub(crate) const fn bundle(&self) -> &PersonalTrustBundle {
        &self.bundle
    }

    #[must_use]
    pub(crate) fn locally_rejected_device_ids(&self) -> &[String] {
        &self.locally_rejected_device_ids
    }

    #[must_use]
    pub(crate) fn applications(&self) -> &[PersonalDeviceApplication] {
        &self.applications
    }

    pub(crate) fn client_only_sources(&self) -> &[PdiClientOnlySource] {
        &self.client_only_sources
    }

    pub(crate) fn replace_client_only_source(&mut self, source: PdiClientOnlySource) {
        self.client_only_sources.retain(|existing| {
            existing.client_credential.claims.device_id != source.client_credential.claims.device_id
        });
        self.client_only_sources.push(source);
        self.client_only_sources.sort_by(|left, right| {
            left.client_credential
                .claims
                .device_id
                .cmp(&right.client_credential.claims.device_id)
        });
    }

    pub(crate) fn record_authenticated_handshake(
        &mut self,
        device_id: &str,
        source_workspace_id: &str,
        handshake_id: &str,
    ) -> Result<u64, PersonalDeviceTrustStoreError> {
        let invalid =
            || PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::InvalidState);
        if let Some(existing) = self.handshake_sequences.iter_mut().find(|existing| {
            existing.device_id == device_id && existing.source_workspace_id == source_workspace_id
        }) {
            if existing.last_handshake_id == handshake_id {
                return Ok(existing.sequence);
            }
            existing.sequence = existing.sequence.checked_add(1).ok_or_else(invalid)?;
            existing.last_handshake_id = handshake_id.to_owned();
            return Ok(existing.sequence);
        }
        if self.handshake_sequences.len() >= MAX_HANDSHAKE_SOURCES {
            return Err(invalid());
        }
        self.handshake_sequences.push(PersonalHandshakeSequence {
            device_id: device_id.to_owned(),
            source_workspace_id: source_workspace_id.to_owned(),
            last_handshake_id: handshake_id.to_owned(),
            sequence: 1,
        });
        self.handshake_sequences.sort_by(|left, right| {
            (&left.device_id, &left.source_workspace_id)
                .cmp(&(&right.device_id, &right.source_workspace_id))
        });
        Ok(1)
    }

    pub(crate) fn authenticated_handshake_sequence(
        &self,
        device_id: &str,
        source_workspace_id: &str,
    ) -> Option<u64> {
        self.handshake_sequences
            .iter()
            .find(|entry| {
                entry.device_id == device_id && entry.source_workspace_id == source_workspace_id
            })
            .map(|entry| entry.sequence)
    }

    pub(crate) fn authenticated_handshake_sources(&self) -> impl Iterator<Item = (&str, &str)> {
        self.handshake_sequences.iter().map(|entry| {
            (entry.device_id.as_str(), entry.source_workspace_id.as_str())
        })
    }

    pub(crate) fn verified_bundle(
        &self,
        identity_public_key: &PublicSigningKey,
    ) -> Result<&VerifiedPersonalTrustBundle, PersonalDeviceTrustStoreError> {
        self.verified_bundle
            .as_ref()
            .filter(|(verified_for, _)| verified_for == identity_public_key.as_bytes())
            .map(|(_, verified)| verified)
            .ok_or_else(|| {
                PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::InvalidState)
            })
    }

    pub(crate) fn replace_bundle(&mut self, bundle: PersonalTrustBundle) {
        self.bundle = bundle;
        self.verified_bundle = None;
    }

    pub(crate) fn replace_local_rejections(&mut self, mut device_ids: Vec<String>) {
        device_ids.sort();
        device_ids.dedup();
        self.locally_rejected_device_ids = device_ids;
        self.verified_bundle = None;
    }

    pub(crate) fn replace_applications(
        &mut self,
        mut applications: Vec<PersonalDeviceApplication>,
    ) {
        applications.sort_by(|left, right| left.application_id.cmp(&right.application_id));
        self.applications = applications;
    }
}

pub(crate) struct PersonalDeviceTrustStore {
    directory: PathBuf,
    operation_lock: Mutex<()>,
}

impl PersonalDeviceTrustStore {
    pub(crate) fn for_profile(
        profile: &IdentityLocalProfile,
    ) -> Result<Self, PersonalDeviceTrustStoreError> {
        Self::from_identity_directory(profile.paths().identity_directory())
    }

    pub(crate) fn from_identity_directory(
        identity_directory: &Path,
    ) -> Result<Self, PersonalDeviceTrustStoreError> {
        if identity_directory.as_os_str().is_empty() {
            return Err(PersonalDeviceTrustStoreError::new(
                PersonalDeviceTrustStoreErrorKind::InvalidPath,
            ));
        }
        let directory = identity_directory
            .join("interconnect")
            .join("personal-trust");
        if !directory.starts_with(identity_directory) {
            return Err(PersonalDeviceTrustStoreError::new(
                PersonalDeviceTrustStoreErrorKind::InvalidPath,
            ));
        }
        Ok(Self {
            directory,
            operation_lock: Mutex::new(()),
        })
    }

    pub(crate) fn load(
        &self,
        identity_public_key: &PublicSigningKey,
    ) -> Result<Option<PersonalDeviceTrustState>, PersonalDeviceTrustStoreError> {
        let _guard = self.operation_lock.lock().map_err(|_| {
            PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::Busy)
        })?;
        self.load_locked(identity_public_key)
    }

    pub(crate) fn save(
        &self,
        identity_public_key: &PublicSigningKey,
        mut state: PersonalDeviceTrustState,
    ) -> Result<PersonalDeviceTrustState, PersonalDeviceTrustStoreError> {
        let _guard = self.operation_lock.lock().map_err(|_| {
            PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::Busy)
        })?;
        let verified = verify_state(&state, identity_public_key)?;
        state.verified_bundle = Some((*identity_public_key.as_bytes(), verified));

        let path_a = self.directory.join(SLOT_A);
        let path_b = self.directory.join(SLOT_B);
        let observed_a = read_slot(&path_a, identity_public_key)?;
        let observed_b = read_slot(&path_b, identity_public_key)?;
        let previous = select_authoritative_slot(&observed_a, &observed_b)?;
        if let Some(previous) = previous {
            if previous.person_id != state.bundle.person_id {
                return Err(PersonalDeviceTrustStoreError::new(
                    PersonalDeviceTrustStoreErrorKind::IdentityMismatch,
                ));
            }
            if previous.bundle.trust_root_device_id != state.bundle.trust_root_device_id
                && !is_valid_bootstrap_replacement(
                    &previous.to_state(),
                    &state,
                    identity_public_key,
                )
            {
                return Err(PersonalDeviceTrustStoreError::new(
                    PersonalDeviceTrustStoreErrorKind::TrustRootChanged,
                ));
            }
        }

        let generation = previous.map_or(0, |slot| slot.generation)
            .checked_add(1)
            .ok_or_else(|| {
                PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::InvalidState)
            })?;
        state.generation = generation;
        let slot = PersistedTrustSlot::new(&state)?;
        if previous.is_none() {
            persist_slot(&self.directory, &path_a, &slot)?;
            persist_slot(&self.directory, &path_b, &slot)?;
        } else {
            let target = select_write_target(&path_a, &path_b, &observed_a, &observed_b);
            persist_slot(&self.directory, target, &slot)?;
        }
        Ok(state)
    }

    fn load_locked(
        &self,
        identity_public_key: &PublicSigningKey,
    ) -> Result<Option<PersonalDeviceTrustState>, PersonalDeviceTrustStoreError> {
        let observed_a = read_slot(&self.directory.join(SLOT_A), identity_public_key)?;
        let observed_b = read_slot(&self.directory.join(SLOT_B), identity_public_key)?;
        Ok(select_authoritative_slot(&observed_a, &observed_b)?.map(PersistedTrustSlot::to_state))
    }

    #[cfg(test)]
    fn slot_path(&self, name: &str) -> PathBuf {
        self.directory.join(name)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedTrustSlot {
    schema_version: u16,
    person_id: String,
    generation: u64,
    bundle: PersonalTrustBundle,
    locally_rejected_device_ids: Vec<String>,
    #[serde(default)]
    applications: Vec<PersonalDeviceApplication>,
    #[serde(default)]
    client_only_sources: Vec<PdiClientOnlySource>,
    #[serde(default)]
    handshake_sequences: Vec<PersonalHandshakeSequence>,
    payload_sha256: String,
    #[serde(skip)]
    verified_bundle: Option<([u8; 32], VerifiedPersonalTrustBundle)>,
}

#[derive(Serialize)]
struct ChecksumPayload<'a> {
    schema_version: u16,
    person_id: &'a str,
    generation: u64,
    bundle: &'a PersonalTrustBundle,
    locally_rejected_device_ids: &'a [String],
    applications: &'a [PersonalDeviceApplication],
    #[serde(skip_serializing_if = "Option::is_none")]
    client_only_sources: Option<&'a [PdiClientOnlySource]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    handshake_sequences: Option<&'a [PersonalHandshakeSequence]>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersonalHandshakeSequence {
    device_id: String,
    source_workspace_id: String,
    last_handshake_id: String,
    sequence: u64,
}

impl PersistedTrustSlot {
    fn new(state: &PersonalDeviceTrustState) -> Result<Self, PersonalDeviceTrustStoreError> {
        let mut slot = Self {
            schema_version: STORE_SCHEMA_VERSION,
            person_id: state.bundle.person_id.clone(),
            generation: state.generation,
            bundle: state.bundle.clone(),
            locally_rejected_device_ids: state.locally_rejected_device_ids.clone(),
            applications: state.applications.clone(),
            client_only_sources: state.client_only_sources.clone(),
            handshake_sequences: state.handshake_sequences.clone(),
            payload_sha256: String::new(),
            verified_bundle: state.verified_bundle.clone(),
        };
        slot.payload_sha256 = slot.checksum()?;
        Ok(slot)
    }

    fn checksum(&self) -> Result<String, PersonalDeviceTrustStoreError> {
        let bytes = serde_json::to_vec(&ChecksumPayload {
            schema_version: self.schema_version,
            person_id: &self.person_id,
            generation: self.generation,
            bundle: &self.bundle,
            locally_rejected_device_ids: &self.locally_rejected_device_ids,
            applications: &self.applications,
            client_only_sources: (self.schema_version >= 2)
                .then_some(self.client_only_sources.as_slice()),
            handshake_sequences: (self.schema_version >= 2)
                .then_some(self.handshake_sequences.as_slice()),
        })
        .map_err(|_| {
            PersonalDeviceTrustStoreError::new(
                PersonalDeviceTrustStoreErrorKind::SerializationFailed,
            )
        })?;
        Ok(hex(&Sha256::digest(bytes)))
    }

    fn validate(
        &mut self,
        identity_public_key: &PublicSigningKey,
    ) -> Result<(), PersonalDeviceTrustStoreError> {
        if !(1..=STORE_SCHEMA_VERSION).contains(&self.schema_version)
            || (self.schema_version == 1
                && (!self.client_only_sources.is_empty() || !self.handshake_sequences.is_empty()))
            || self.generation == 0
            || self.person_id != self.bundle.person_id
            || self.payload_sha256.len() != 64
            || self.payload_sha256 != self.checksum()?
        {
            return Err(PersonalDeviceTrustStoreError::new(
                PersonalDeviceTrustStoreErrorKind::Corrupt,
            ));
        }
        let state = self.to_state();
        let verified = verify_state(&state, identity_public_key)?;
        self.verified_bundle = Some((*identity_public_key.as_bytes(), verified));
        Ok(())
    }

    fn to_state(&self) -> PersonalDeviceTrustState {
        PersonalDeviceTrustState {
            generation: self.generation,
            bundle: self.bundle.clone(),
            locally_rejected_device_ids: self.locally_rejected_device_ids.clone(),
            applications: self.applications.clone(),
            client_only_sources: self.client_only_sources.clone(),
            handshake_sequences: self.handshake_sequences.clone(),
            verified_bundle: self.verified_bundle.clone(),
        }
    }
}

fn verify_state(
    state: &PersonalDeviceTrustState,
    identity_public_key: &PublicSigningKey,
) -> Result<VerifiedPersonalTrustBundle, PersonalDeviceTrustStoreError> {
    if state
        .locally_rejected_device_ids
        .windows(2)
        .any(|pair| pair[0] >= pair[1])
    {
        return Err(PersonalDeviceTrustStoreError::new(
            PersonalDeviceTrustStoreErrorKind::InvalidState,
        ));
    }
    if state.applications.len() > PERSONAL_TRUST_MAX_DEVICE_LICENSES
        || state
            .applications
            .windows(2)
            .any(|pair| pair[0].application_id >= pair[1].application_id)
        || state.applications.iter().any(|application| {
            application.validate().is_err()
                || application.device_license.person_id != state.bundle.person_id
        })
    {
        return Err(PersonalDeviceTrustStoreError::new(
            PersonalDeviceTrustStoreErrorKind::InvalidState,
        ));
    }
    let verified = verify_personal_trust_bundle_with_local_rejections(
        &state.bundle,
        identity_public_key,
        &state.locally_rejected_device_ids,
    )
    .map_err(|_| {
        PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::InvalidState)
    })?;
    if state.handshake_sequences.len() > MAX_HANDSHAKE_SOURCES
        || state.handshake_sequences.windows(2).any(|pair| {
            (&pair[0].device_id, &pair[0].source_workspace_id)
                >= (&pair[1].device_id, &pair[1].source_workspace_id)
        })
        || state.handshake_sequences.iter().any(|sequence| {
            sequence.sequence == 0
                || !state
                    .bundle
                    .device_licenses
                    .iter()
                    .any(|record| record.device_id == sequence.device_id)
                || !bounded_identifier(&sequence.source_workspace_id)
                || !bounded_identifier(&sequence.last_handshake_id)
        })
    {
        return Err(PersonalDeviceTrustStoreError::new(
            PersonalDeviceTrustStoreErrorKind::InvalidState,
        ));
    }
    if state.client_only_sources.len() > PERSONAL_TRUST_MAX_DEVICE_LICENSES
        || state.client_only_sources.windows(2).any(|pair| {
            pair[0].client_credential.claims.device_id >= pair[1].client_credential.claims.device_id
        })
    {
        return Err(PersonalDeviceTrustStoreError::new(
            PersonalDeviceTrustStoreErrorKind::InvalidState,
        ));
    }
    for source in state
        .client_only_sources
        .iter()
        .chain(
            state
                .applications
                .iter()
                .filter_map(|application| match application.source() {
                    Ok(PersonalDeviceSource::ClientOnlySource(source)) => Some(source),
                    _ => None,
                }),
        )
    {
        source.validate().map_err(|_| {
            PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::InvalidState)
        })?;
        let claims = &source.client_credential.claims;
        let record = state
            .bundle
            .device_licenses
            .iter()
            .find(|record| record.device_id == claims.device_id)
            .or_else(|| {
                state
                    .applications
                    .iter()
                    .find(|application| application.device_license.device_id == claims.device_id)
                    .map(|application| &application.device_license)
            })
            .ok_or_else(|| {
                PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::InvalidState)
            })?;
        if record.person_id != state.bundle.person_id
            || record.device_public_key != claims.device_public_key
        {
            return Err(PersonalDeviceTrustStoreError::new(
                PersonalDeviceTrustStoreErrorKind::InvalidState,
            ));
        }
        let bytes = base64ct::Base64UrlUnpadded::decode_vec(&record.device_license_base64)
            .map_err(|_| {
                PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::InvalidState)
            })?;
        let license = yichen_identity::DeviceLicense::from_bytes(&bytes).map_err(|_| {
            PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::InvalidState)
        })?;
        let person_id = yichen_identity::PersonId::from_public_key(identity_public_key);
        license
            .verify_public(&person_id, identity_public_key)
            .map_err(|_| {
                PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::InvalidState)
            })?;
        yichen_interconnect::verify_pdi_client_credential_signature(
            &license,
            &source.client_credential,
        )
        .map_err(|_| {
            PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::InvalidState)
        })?;
    }
    Ok(verified)
}

fn bounded_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
}

fn is_valid_bootstrap_replacement(
    previous: &PersonalDeviceTrustState,
    next: &PersonalDeviceTrustState,
    identity_public_key: &PublicSigningKey,
) -> bool {
    let old_root = previous.bundle.trust_root_device_id.as_str();
    if previous.bundle.device_licenses.len() != 1
        || previous.bundle.device_licenses[0].device_id != old_root
        || !previous.bundle.proofs.is_empty()
        || !previous.bundle.revocations.is_empty()
        || previous
            .bundle
            .workspace_descriptors
            .iter()
            .any(|descriptor| descriptor.claims.owner_device_id != old_root)
        || previous.bundle.person_id != next.bundle.person_id
        || previous.locally_rejected_device_ids != next.locally_rejected_device_ids
    {
        return false;
    }
    let Ok(verified) = verify_personal_trust_bundle_with_local_rejections(
        &next.bundle,
        identity_public_key,
        &next.locally_rejected_device_ids,
    ) else {
        return false;
    };
    verified.is_device_trusted(old_root)
        && next
            .bundle
            .device_licenses
            .iter()
            .any(|record| record == &previous.bundle.device_licenses[0])
}

enum SlotObservation {
    Missing,
    Invalid,
    Valid(Box<PersistedTrustSlot>),
}

fn read_slot(
    path: &Path,
    identity_public_key: &PublicSigningKey,
) -> Result<SlotObservation, PersonalDeviceTrustStoreError> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SlotObservation::Missing);
        }
        Err(_) => {
            return Err(PersonalDeviceTrustStoreError::new(
                PersonalDeviceTrustStoreErrorKind::Unavailable,
            ));
        }
    };
    if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_SLOT_BYTES {
        return Ok(SlotObservation::Invalid);
    }
    let bytes = fs::read(path).map_err(|_| {
        PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::Unavailable)
    })?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_SLOT_BYTES {
        return Ok(SlotObservation::Invalid);
    }
    #[derive(Deserialize)]
    struct Schema {
        schema_version: u16,
    }
    if serde_json::from_slice::<Schema>(&bytes)
        .is_ok_and(|header| header.schema_version > STORE_SCHEMA_VERSION)
    {
        return Err(PersonalDeviceTrustStoreError::new(
            PersonalDeviceTrustStoreErrorKind::UnsupportedVersion,
        ));
    }
    let Ok(mut slot) = serde_json::from_slice::<PersistedTrustSlot>(&bytes) else {
        return Ok(SlotObservation::Invalid);
    };
    if slot.validate(identity_public_key).is_err() {
        return Ok(SlotObservation::Invalid);
    }
    Ok(SlotObservation::Valid(Box::new(slot)))
}

fn select_authoritative_slot<'a>(
    observed_a: &'a SlotObservation,
    observed_b: &'a SlotObservation,
) -> Result<Option<&'a PersistedTrustSlot>, PersonalDeviceTrustStoreError> {
    match (observed_a, observed_b) {
        (SlotObservation::Missing, SlotObservation::Missing) => Ok(None),
        (SlotObservation::Valid(a), SlotObservation::Valid(b))
            if a.generation != b.generation || a.payload_sha256 == b.payload_sha256 => {
            Ok(Some(if a.generation >= b.generation { a.as_ref() } else { b.as_ref() }))
        }
        // Legacy first activation wrote only A. A pristine root has no
        // revocable peer/source authority that a missing mate could restore.
        (SlotObservation::Valid(a), SlotObservation::Missing) if pristine_first_root(a) => {
            Ok(Some(a.as_ref()))
        }
        // Without the other snapshot we cannot prove that this one includes
        // the latest revocations. Never expose or promote its old approvals.
        _ => Err(PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::Corrupt)),
    }
}

fn pristine_first_root(slot: &PersistedTrustSlot) -> bool {
    let bundle = &slot.bundle;
    slot.generation == 1 && bundle.device_licenses.len() == 1
        && bundle.device_licenses[0].device_id == bundle.trust_root_device_id
        && bundle.proofs.is_empty() && bundle.revocations.is_empty()
        && slot.locally_rejected_device_ids.is_empty() && slot.applications.is_empty()
        && slot.client_only_sources.is_empty() && slot.handshake_sequences.is_empty()
}

fn select_write_target<'a>(
    path_a: &'a Path,
    path_b: &'a Path,
    observed_a: &SlotObservation,
    observed_b: &SlotObservation,
) -> &'a Path {
    match (observed_a, observed_b) {
        (SlotObservation::Valid(a), SlotObservation::Valid(b)) if a.generation < b.generation => {
            path_a
        }
        (SlotObservation::Valid(_), SlotObservation::Valid(_)) => path_b,
        (SlotObservation::Valid(_), _) => path_b,
        (_, SlotObservation::Valid(_)) => path_a,
        _ => path_a,
    }
}

fn persist_slot(
    directory: &Path,
    target: &Path,
    slot: &PersistedTrustSlot,
) -> Result<(), PersonalDeviceTrustStoreError> {
    let bytes = serde_json::to_vec(slot).map_err(|_| {
        PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::SerializationFailed)
    })?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_SLOT_BYTES {
        return Err(PersonalDeviceTrustStoreError::new(
            PersonalDeviceTrustStoreErrorKind::InvalidState,
        ));
    }
    fs::create_dir_all(directory).map_err(|_| {
        PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::Unavailable)
    })?;
    let temporary = directory.join(format!(
        ".personal-trust-{}-{}.tmp",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|_| {
            PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::Unavailable)
        })?;
    if file
        .write_all(&bytes)
        .and_then(|()| file.sync_all())
        .is_err()
    {
        let _ = fs::remove_file(&temporary);
        return Err(PersonalDeviceTrustStoreError::new(
            PersonalDeviceTrustStoreErrorKind::Unavailable,
        ));
    }
    drop(file);
    replace_slot(&temporary, target)?;
    if let Ok(directory_handle) = File::open(directory) {
        let _ = directory_handle.sync_all();
    }
    Ok(())
}

fn replace_slot(temporary: &Path, target: &Path) -> Result<(), PersonalDeviceTrustStoreError> {
    if !target.exists() {
        return fs::rename(temporary, target).map_err(|_| {
            let _ = fs::remove_file(temporary);
            PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::Unavailable)
        });
    }
    let backup = target.with_extension(format!(
        "json.{}.bak",
        TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::rename(target, &backup).map_err(|_| {
        let _ = fs::remove_file(temporary);
        PersonalDeviceTrustStoreError::new(PersonalDeviceTrustStoreErrorKind::Unavailable)
    })?;
    if fs::rename(temporary, target).is_err() {
        let _ = fs::rename(&backup, target);
        let _ = fs::remove_file(temporary);
        return Err(PersonalDeviceTrustStoreError::new(
            PersonalDeviceTrustStoreErrorKind::Unavailable,
        ));
    }
    let _ = fs::remove_file(backup);
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(char::from(DIGITS[usize::from(byte >> 4)]));
        output.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    output
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PersonalDeviceTrustStoreErrorKind {
    UnsupportedVersion,
    InvalidPath,
    Busy,
    Unavailable,
    Corrupt,
    InvalidState,
    IdentityMismatch,
    TrustRootChanged,
    SerializationFailed,
}

pub(crate) struct PersonalDeviceTrustStoreError {
    kind: PersonalDeviceTrustStoreErrorKind,
}

impl PersonalDeviceTrustStoreError {
    const fn new(kind: PersonalDeviceTrustStoreErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    #[cfg(test)]
    pub(crate) const fn kind(&self) -> PersonalDeviceTrustStoreErrorKind {
        self.kind
    }
}

impl fmt::Debug for PersonalDeviceTrustStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PersonalDeviceTrustStoreError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for PersonalDeviceTrustStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "personal trust store failed ({:?})", self.kind)
    }
}

impl Error for PersonalDeviceTrustStoreError {}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    use yichen_contracts::{PERSONAL_DEVICE_TRUST_SCHEMA_VERSION, PersonalTrustBundle};
    use yichen_identity::{
        DeviceRegistrationService, DeviceType, FormalIdentityPackageService, KdfParameters,
        ProtectedSecretRef, ProtectedSecretStore, ProtectedSecretStoreError,
        ProtectedSecretStoreErrorKind, RegisteredDevice, SecretBytes, SecretInput,
        UnlockedFormalIdentity,
    };
    use yichen_interconnect::{
        create_personal_device_trust_proof, create_personal_workspace_descriptor,
        personal_device_license_record,
    };

    use super::*;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

    #[derive(Default)]
    struct MemorySecretStore(Mutex<BTreeMap<String, Vec<u8>>>);

    impl ProtectedSecretStore for MemorySecretStore {
        fn store_new(
            &self,
            reference: &ProtectedSecretRef,
            secret: &SecretBytes,
        ) -> Result<(), ProtectedSecretStoreError> {
            let mut values = self.0.lock().map_err(|_| {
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
            let values = self.0.lock().map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
            })?;
            let value = values.get(reference.as_str()).ok_or_else(|| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
            })?;
            SecretBytes::from_bytes(value.clone()).map_err(|_| {
                ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::InvalidSecret)
            })
        }

        fn delete(&self, reference: &ProtectedSecretRef) -> Result<(), ProtectedSecretStoreError> {
            self.0
                .lock()
                .map_err(|_| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::Unavailable)
                })?
                .remove(reference.as_str())
                .map(|_| ())
                .ok_or_else(|| {
                    ProtectedSecretStoreError::new(ProtectedSecretStoreErrorKind::NotFound)
                })
        }
    }

    struct TestContext {
        root: PathBuf,
        identity: UnlockedFormalIdentity,
        desktop: RegisteredDevice,
        phone: RegisteredDevice,
    }

    impl TestContext {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "yichen-personal-trust-store-{}-{}",
                std::process::id(),
                TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&root).expect("root");
            let password = SecretInput::from_utf8("trust store test".to_owned()).expect("password");
            let package = FormalIdentityPackageService::with_kdf_parameters(KdfParameters {
                memory_kib: 19_456,
                iterations: 1,
                parallelism: 1,
            })
            .expect("package");
            let mut creation = package
                .create_at_path(
                    &root.join("identity.yid"),
                    "trust-store",
                    "Trust Store",
                    &password,
                    1_000,
                )
                .expect("identity");
            creation.confirm_backup();
            let identity = creation.into_unlocked().expect("unlocked");
            let secrets = MemorySecretStore::default();
            let devices = DeviceRegistrationService::new(&secrets);
            let desktop = devices
                .register_current_device(
                    &root.join("desktop.ydevice"),
                    &identity,
                    "Desktop",
                    DeviceType::Desktop,
                    1_001,
                )
                .expect("desktop");
            let phone = devices
                .register_current_device(
                    &root.join("phone.ydevice"),
                    &identity,
                    "Phone",
                    DeviceType::Phone,
                    1_002,
                )
                .expect("phone");
            Self {
                root,
                identity,
                desktop,
                phone,
            }
        }

        fn state(&self, revision: u64) -> PersonalDeviceTrustState {
            let proof = create_personal_device_trust_proof(
                &self.desktop,
                self.phone.license(),
                Vec::new(),
                2_000,
            )
            .expect("proof");
            let descriptor = create_personal_workspace_descriptor(
                &self.desktop,
                "personal.desktop",
                format!("Desktop {revision}"),
                b"test-certificate",
                "a".repeat(64),
                vec!["https://192.0.2.10:28450".to_owned()],
                revision,
                2_000 + revision,
            )
            .expect("descriptor");
            let mut licenses = vec![
                personal_device_license_record(self.desktop.license()).expect("desktop license"),
                personal_device_license_record(self.phone.license()).expect("phone license"),
            ];
            licenses.sort_by(|left, right| left.device_id.cmp(&right.device_id));
            PersonalDeviceTrustState::new(
                PersonalTrustBundle {
                    schema_version: PERSONAL_DEVICE_TRUST_SCHEMA_VERSION,
                    person_id: self.identity.identity().person_id().as_str().to_owned(),
                    trust_root_device_id: self.desktop.license().device_id().as_str().to_owned(),
                    device_licenses: licenses,
                    proofs: vec![proof],
                    revocations: Vec::new(),
                    workspace_descriptors: vec![descriptor],
                },
                Vec::new(),
            )
            .expect("state")
        }
    }

    impl Drop for TestContext {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn damaged_newest_slot_cannot_authorize_or_promote_the_older_generation() {
        for missing in [false, true] {
            let context = TestContext::new();
            let store = PersonalDeviceTrustStore::from_identity_directory(&context.root).unwrap();
            let key = context.identity.identity().identity_public_key();
            let first = store.save(key, context.state(1)).unwrap();
            assert_eq!(first.generation(), 1);
            assert_eq!(fs::read(store.slot_path(SLOT_A)).unwrap(), fs::read(store.slot_path(SLOT_B)).unwrap());
            let second = store.save(key, context.state(2)).unwrap();
            assert_eq!(second.generation(), 2);
            let loaded = store.load(key).unwrap().unwrap();
            assert_eq!(loaded.generation(), 2);
            assert_eq!(loaded.bundle().workspace_descriptors[0].claims.revision, 2);
            let older = fs::read(store.slot_path(SLOT_A)).unwrap();
            if missing {
                fs::rename(store.slot_path(SLOT_B), store.slot_path("isolated-fixture-missing-slot.json")).unwrap();
            } else {
                fs::write(store.slot_path(SLOT_B), b"{").unwrap();
            }

            assert_eq!(store.load(key).unwrap_err().kind(), PersonalDeviceTrustStoreErrorKind::Corrupt);
            assert_eq!(store.save(key, first).unwrap_err().kind(), PersonalDeviceTrustStoreErrorKind::Corrupt);
            assert_eq!(fs::read(store.slot_path(SLOT_A)).unwrap(), older);
        }
    }

    #[test]
    fn legacy_single_slot_is_only_an_initial_pristine_root() {
        let context = TestContext::new();
        let store = PersonalDeviceTrustStore::from_identity_directory(&context.root).unwrap();
        let key = context.identity.identity().identity_public_key();
        assert!(store.load(key).unwrap().is_none());
        let mut initial = context.state(1);
        initial.generation = 1;
        let root_id = initial.bundle.trust_root_device_id.clone();
        initial.bundle.device_licenses.retain(|license| license.device_id == root_id);
        initial.bundle.proofs.clear();
        fs::create_dir_all(&store.directory).unwrap();
        persist_slot(&store.directory, &store.slot_path(SLOT_A), &PersistedTrustSlot::new(&initial).unwrap()).unwrap();

        let loaded = store.load(key).unwrap().unwrap();
        assert_eq!(loaded.generation(), 1);
        let trusted = loaded.verified_bundle(key).unwrap();
        assert!(trusted.is_device_trusted(&root_id));
        assert!(!trusted.is_device_trusted(context.phone.license().device_id().as_str()));
        assert_eq!(store.save(key, loaded).unwrap().generation(), 2);
        assert_eq!(store.load(key).unwrap().unwrap().generation(), 2);
    }

    #[test]
    fn legacy_v1_checksum_reads_and_sequence_metadata_persists_without_reauthorizing() {
        let context = TestContext::new();
        let store = PersonalDeviceTrustStore::from_identity_directory(&context.root).unwrap();
        let key = context.identity.identity().identity_public_key();
        std::fs::create_dir_all(&store.directory).unwrap();
        for (name, generation) in [(SLOT_A, 1), (SLOT_B, 2)] {
            let mut legacy_state = context.state(generation);
            legacy_state.generation = generation;
            let mut legacy = PersistedTrustSlot::new(&legacy_state).unwrap();
            legacy.schema_version = 1;
            legacy.payload_sha256 = legacy.checksum().unwrap();
            let mut value = serde_json::to_value(&legacy).unwrap();
            value.as_object_mut().unwrap().remove("client_only_sources");
            value.as_object_mut().unwrap().remove("handshake_sequences");
            fs::write(store.slot_path(name), serde_json::to_vec(&value).unwrap()).unwrap();
        }
        let mut state = store.load(key).unwrap().unwrap();
        assert_eq!(state.generation(), 2);
        assert_eq!(state.authenticated_handshake_sources().count(),0,"legacy absence is not invented history");
        let device_id = state.bundle().trust_root_device_id.clone();
        assert_eq!(
            state
                .record_authenticated_handshake(&device_id, "native-source", "h1")
                .unwrap(),
            1
        );
        assert_eq!(
            state
                .record_authenticated_handshake(&device_id, "native-source", "h1")
                .unwrap(),
            1
        );
        let mut state = store.save(key, state).unwrap();
        assert_eq!(
            state
                .record_authenticated_handshake(&device_id, "native-source", "h2")
                .unwrap(),
            2
        );
        store.save(key, state).unwrap();
        let mut loaded = store.load(key).unwrap().unwrap();
        assert_eq!(
            loaded
                .record_authenticated_handshake(&device_id, "native-source", "h3")
                .unwrap(),
            3
        );
        loaded.handshake_sequences[0].sequence = u64::MAX;
        assert!(
            loaded
                .record_authenticated_handshake(&device_id, "native-source", "h4")
                .is_err()
        );
        loaded.record_authenticated_handshake(&device_id,"another-source","independent").unwrap();
        assert_eq!(loaded.authenticated_handshake_sources().collect::<Vec<_>>(),
            vec![(device_id.as_str(),"another-source"),(device_id.as_str(),"native-source")]);
    }

    #[test]
    fn future_store_schema_cannot_silently_fall_back_to_an_older_trust_slot() {
        let context = TestContext::new();
        let store = PersonalDeviceTrustStore::from_identity_directory(&context.root).unwrap();
        let key = context.identity.identity().identity_public_key();
        store.save(key, context.state(1)).unwrap();
        let mut future =
            serde_json::to_value(PersistedTrustSlot::new(&context.state(2)).unwrap()).unwrap();
        future["schema_version"] = 99.into();
        future["generation"] = 99.into();
        std::fs::write(
            store.slot_path(SLOT_B),
            serde_json::to_vec(&future).unwrap(),
        )
        .unwrap();
        assert_eq!(
            store.load(key).unwrap_err().kind(),
            PersonalDeviceTrustStoreErrorKind::UnsupportedVersion
        );
    }

    #[test]
    fn checksum_tampering_is_not_accepted_as_a_newer_state() {
        let context = TestContext::new();
        let store =
            PersonalDeviceTrustStore::from_identity_directory(&context.root).expect("trust store");
        let key = context.identity.identity().identity_public_key();
        store.save(key, context.state(1)).expect("first save");
        store.save(key, context.state(2)).expect("second save");
        let path = store.slot_path(SLOT_B);
        let mut slot: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).expect("slot")).expect("json");
        slot["generation"] = serde_json::Value::from(99_u64);
        fs::write(&path, serde_json::to_vec(&slot).expect("wire")).expect("tamper");

        assert_eq!(store.load(key).unwrap_err().kind(), PersonalDeviceTrustStoreErrorKind::Corrupt);
    }

    #[test]
    fn verified_state_is_bound_to_root_and_invalidated_by_revocation_inputs() {
        let context = TestContext::new();
        let store = PersonalDeviceTrustStore::from_identity_directory(&context.root).unwrap();
        let key = context.identity.identity().identity_public_key();
        let mut state = store.save(key, context.state(1)).unwrap();
        let phone_id = context.phone.license().device_id().as_str();
        assert!(
            state
                .verified_bundle(key)
                .unwrap()
                .is_device_trusted(phone_id)
        );
        let different_key = yichen_identity::IdentityCrypto::new()
            .generate_signing_key()
            .unwrap()
            .public_key();
        assert!(state.verified_bundle(&different_key).is_err());
        state.replace_local_rejections(vec![phone_id.to_owned()]);
        assert!(state.verified_bundle(key).is_err());
        let mut state = store.save(key, state).unwrap();
        assert!(
            !state
                .verified_bundle(key)
                .unwrap()
                .is_device_trusted(phone_id)
        );
        let same_bundle = state.bundle().clone();
        state.replace_bundle(same_bundle);
        assert!(state.verified_bundle(key).is_err());
        assert!(
            !store
                .load(key)
                .unwrap()
                .unwrap()
                .verified_bundle(key)
                .unwrap()
                .is_device_trusted(phone_id)
        );
    }

    #[test]
    fn a_persisted_trust_root_cannot_be_replaced_by_a_synced_bundle() {
        let context = TestContext::new();
        let store =
            PersonalDeviceTrustStore::from_identity_directory(&context.root).expect("trust store");
        let key = context.identity.identity().identity_public_key();
        store.save(key, context.state(1)).expect("first save");
        let mut changed = context.state(2);
        changed.bundle.trust_root_device_id =
            context.phone.license().device_id().as_str().to_owned();
        changed.bundle.proofs.clear();
        let reverse = create_personal_device_trust_proof(
            &context.phone,
            context.desktop.license(),
            Vec::new(),
            3_000,
        )
        .expect("reverse proof");
        changed.bundle.proofs.push(reverse);
        changed
            .bundle
            .proofs
            .sort_by(|left, right| left.claims.proof_id.cmp(&right.claims.proof_id));

        assert_eq!(
            store
                .save(key, changed)
                .expect_err("root replacement must fail")
                .kind(),
            PersonalDeviceTrustStoreErrorKind::TrustRootChanged
        );
    }
}
