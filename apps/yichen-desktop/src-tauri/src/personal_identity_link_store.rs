use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use yichen_contracts::{
    PersonalDeviceLinkCredential, PersonalDeviceLinkCredentialPair, PersonalDeviceLinkEndpoint,
    PersonalDeviceLinkInvitationPublic, PersonalDeviceLinkReceipt, PersonalDeviceLinkRole,
    PersonalWorkspaceDescriptor,
};
use yichen_identity::IdentityLocalProfile;

const STORE_SCHEMA_VERSION: u16 = 1;
const SLOT_A: &str = "personal-links-a.json";
const SLOT_B: &str = "personal-links-b.json";
const MAX_SLOT_BYTES: u64 = 2 * 1024 * 1024;
pub(crate) const MAX_INVITATIONS: usize = 32;
const MAX_LINKS: usize = 128;

static STORE_MUTEX: Mutex<()> = Mutex::new(());
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum PersonalLinkInvitationStatus {
    Active,
    Consumed {
        peer: PersonalDeviceLinkEndpoint,
        consumed_at_unix_ms: u64,
    },
    Revoked {
        revoked_at_unix_ms: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersonalLinkInvitationRecord {
    pub(crate) invitation: PersonalDeviceLinkInvitationPublic,
    pub(crate) status: PersonalLinkInvitationStatus,
    pub(crate) updated_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersonalIdentityLinkRecord {
    pub(crate) link_id: String,
    pub(crate) invitation_id: String,
    pub(crate) enrollment_proof_sha256: String,
    pub(crate) local_role: PersonalDeviceLinkRole,
    pub(crate) local: PersonalDeviceLinkEndpoint,
    pub(crate) peer: PersonalDeviceLinkEndpoint,
    pub(crate) invitation: PersonalDeviceLinkInvitationPublic,
    pub(crate) host_device_license_base64: String,
    pub(crate) joining_device_license_base64: String,
    pub(crate) host_workspace_descriptor: PersonalWorkspaceDescriptor,
    pub(crate) joining_workspace_descriptor: PersonalWorkspaceDescriptor,
    pub(crate) host_credential: PersonalDeviceLinkCredential,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) joining_credential: Option<PersonalDeviceLinkCredential>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) local_receipt: Option<PersonalDeviceLinkReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) peer_receipt: Option<PersonalDeviceLinkReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) revoked_at_unix_ms: Option<u64>,
    pub(crate) created_at_unix_ms: u64,
    pub(crate) updated_at_unix_ms: u64,
}

impl PersonalIdentityLinkRecord {
    pub(crate) fn ready(&self) -> bool {
        self.revoked_at_unix_ms.is_none()
            && self.joining_credential.is_some()
            && self.local_receipt.is_some()
            && self.peer_receipt.is_some()
    }

    pub(crate) fn credential_pair(&self) -> Option<PersonalDeviceLinkCredentialPair> {
        Some(PersonalDeviceLinkCredentialPair {
            link_id: self.link_id.clone(),
            host_device_license_base64: self.host_device_license_base64.clone(),
            joining_device_license_base64: self.joining_device_license_base64.clone(),
            host_credential: self.host_credential.clone(),
            joining_credential: self.joining_credential.clone()?,
        })
    }

    pub(crate) fn peer_workspace_descriptor(&self) -> &PersonalWorkspaceDescriptor {
        match self.local_role {
            PersonalDeviceLinkRole::InvitationHost => &self.joining_workspace_descriptor,
            PersonalDeviceLinkRole::JoiningDevice => &self.host_workspace_descriptor,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PersonalIdentityLinkState {
    pub(crate) generation: u64,
    pub(crate) invitations: Vec<PersonalLinkInvitationRecord>,
    pub(crate) links: Vec<PersonalIdentityLinkRecord>,
}

impl PersonalIdentityLinkState {
    pub(crate) fn invitation(&self, invitation_id: &str) -> Option<&PersonalLinkInvitationRecord> {
        self.invitations
            .iter()
            .find(|record| record.invitation.claims.invitation_id == invitation_id)
    }

    pub(crate) fn link(&self, link_id: &str) -> Option<&PersonalIdentityLinkRecord> {
        self.links.iter().find(|record| record.link_id == link_id)
    }

    pub(crate) fn link_mut(&mut self, link_id: &str) -> Option<&mut PersonalIdentityLinkRecord> {
        self.links
            .iter_mut()
            .find(|record| record.link_id == link_id)
    }
}

pub(crate) struct PersonalIdentityLinkStore;

impl PersonalIdentityLinkStore {
    pub(crate) fn load(
        profile: &IdentityLocalProfile,
    ) -> Result<PersonalIdentityLinkState, &'static str> {
        with_store_read_lock(profile, load_locked)
    }

    pub(crate) fn update<T>(
        profile: &IdentityLocalProfile,
        operation: impl FnOnce(&mut PersonalIdentityLinkState) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        with_store_lock(profile, |directory, owner| {
            let mut state = load_locked(directory, owner)?;
            let result = operation(&mut state)?;
            persist_locked(directory, owner, &mut state)?;
            Ok(result)
        })
    }
}

fn with_store_read_lock<T>(
    profile: &IdentityLocalProfile,
    operation: impl FnOnce(&Path, &str) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let _guard = STORE_MUTEX.try_lock().map_err(|error| match error {
        std::sync::TryLockError::WouldBlock => "personal.link_store_busy",
        std::sync::TryLockError::Poisoned(_) => "personal.link_store_unavailable",
    })?;
    let identity_directory = profile.paths().identity_directory();
    let directory = identity_directory
        .join("interconnect")
        .join("personal-links");
    if !directory.starts_with(identity_directory) {
        return Err("personal.link_store_invalid");
    }
    let metadata = match fs::symlink_metadata(&directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return operation(&directory, profile.person_id().as_str());
        }
        Err(_) => return Err("personal.link_store_unavailable"),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("personal.link_store_invalid");
    }
    let directory = directory
        .canonicalize()
        .map_err(|_| "personal.link_store_unavailable")?;
    if !directory.starts_with(identity_directory) {
        return Err("personal.link_store_invalid");
    }
    operation(&directory, profile.person_id().as_str())
}

fn with_store_lock<T>(
    profile: &IdentityLocalProfile,
    operation: impl FnOnce(&Path, &str) -> Result<T, &'static str>,
) -> Result<T, &'static str> {
    let _guard = STORE_MUTEX.lock().map_err(|_| "personal.link_store_busy")?;
    let identity_directory = profile.paths().identity_directory();
    let directory = identity_directory
        .join("interconnect")
        .join("personal-links");
    if !directory.starts_with(identity_directory) {
        return Err("personal.link_store_invalid");
    }
    fs::create_dir_all(&directory).map_err(|_| "personal.link_store_unavailable")?;
    let directory = directory
        .canonicalize()
        .map_err(|_| "personal.link_store_unavailable")?;
    if !directory.starts_with(identity_directory) {
        return Err("personal.link_store_invalid");
    }
    operation(&directory, profile.person_id().as_str())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedPersonalLinkSlot {
    schema_version: u16,
    owner_person_id: String,
    generation: u64,
    invitations: Vec<PersonalLinkInvitationRecord>,
    links: Vec<PersonalIdentityLinkRecord>,
    payload_sha256: String,
}

#[derive(Serialize)]
struct ChecksumPayload<'a> {
    schema_version: u16,
    owner_person_id: &'a str,
    generation: u64,
    invitations: &'a [PersonalLinkInvitationRecord],
    links: &'a [PersonalIdentityLinkRecord],
}

impl PersistedPersonalLinkSlot {
    fn checksum(&self) -> Result<String, &'static str> {
        let bytes = serde_json::to_vec(&ChecksumPayload {
            schema_version: self.schema_version,
            owner_person_id: &self.owner_person_id,
            generation: self.generation,
            invitations: &self.invitations,
            links: &self.links,
        })
        .map_err(|_| "personal.link_store_invalid")?;
        Ok(format!("{:x}", Sha256::digest(bytes)))
    }

    fn validate(&self, expected_owner: &str) -> Result<(), &'static str> {
        if self.schema_version != STORE_SCHEMA_VERSION
            || self.owner_person_id != expected_owner
            || self.generation == 0
            || self.payload_sha256 != self.checksum()?
        {
            return Err("personal.link_store_invalid");
        }
        validate_state(expected_owner, &self.invitations, &self.links)
    }

    fn state(&self) -> PersonalIdentityLinkState {
        PersonalIdentityLinkState {
            generation: self.generation,
            invitations: self.invitations.clone(),
            links: self.links.clone(),
        }
    }
}

enum SlotObservation {
    Missing,
    Invalid,
    Valid(PersistedPersonalLinkSlot),
}

fn load_locked(directory: &Path, owner: &str) -> Result<PersonalIdentityLinkState, &'static str> {
    let a = read_slot(&directory.join(SLOT_A), owner)?;
    let b = read_slot(&directory.join(SLOT_B), owner)?;
    match (&a, &b) {
        (SlotObservation::Missing, SlotObservation::Missing) => {
            Ok(PersonalIdentityLinkState::default())
        }
        (SlotObservation::Valid(a), SlotObservation::Valid(b)) if a == b => Ok(a.state()),
        _ => Err("personal.link_store_invalid"),
    }
}

fn persist_locked(
    directory: &Path,
    owner: &str,
    state: &mut PersonalIdentityLinkState,
) -> Result<(), &'static str> {
    normalize_state(state);
    validate_state(owner, &state.invitations, &state.links)?;
    let a_path = directory.join(SLOT_A);
    let b_path = directory.join(SLOT_B);
    let a = read_slot(&a_path, owner)?;
    let b = read_slot(&b_path, owner)?;
    let previous_generation = match (&a, &b) {
        (SlotObservation::Missing, SlotObservation::Missing) => 0,
        (SlotObservation::Valid(a), SlotObservation::Valid(b)) if a == b => a.generation,
        _ => return Err("personal.link_store_invalid"),
    };
    let generation = previous_generation
        .checked_add(1)
        .ok_or("personal.link_store_generation_exhausted")?;
    let mut slot = PersistedPersonalLinkSlot {
        schema_version: STORE_SCHEMA_VERSION,
        owner_person_id: owner.to_owned(),
        generation,
        invitations: state.invitations.clone(),
        links: state.links.clone(),
        payload_sha256: String::new(),
    };
    slot.payload_sha256 = slot.checksum()?;
    let bytes = serde_json::to_vec(&slot).map_err(|_| "personal.link_store_invalid")?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_SLOT_BYTES {
        return Err("personal.link_store_too_large");
    }
    // Authorization state is mirrored, not alternated. If a crash interrupts the second write,
    // the next load observes disagreement and fails closed instead of reviving an older active
    // invitation or credential.
    persist_slot(directory, &a_path, &bytes)?;
    persist_slot(directory, &b_path, &bytes)?;
    state.generation = generation;
    Ok(())
}

fn read_slot(path: &Path, owner: &str) -> Result<SlotObservation, &'static str> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SlotObservation::Missing);
        }
        Err(_) => return Err("personal.link_store_unavailable"),
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() == 0
        || metadata.len() > MAX_SLOT_BYTES
    {
        return Ok(SlotObservation::Invalid);
    }
    let bytes = fs::read(path).map_err(|_| "personal.link_store_unavailable")?;
    let Ok(slot) = serde_json::from_slice::<PersistedPersonalLinkSlot>(&bytes) else {
        return Ok(SlotObservation::Invalid);
    };
    if slot.validate(owner).is_err() {
        return Ok(SlotObservation::Invalid);
    }
    Ok(SlotObservation::Valid(slot))
}

fn persist_slot(directory: &Path, target: &Path, bytes: &[u8]) -> Result<(), &'static str> {
    let temporary = directory.join(format!(
        ".personal-link-{}-{}.tmp",
        std::process::id(),
        TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|_| "personal.link_store_unavailable")?;
    if file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .is_err()
    {
        let _ = fs::remove_file(&temporary);
        return Err("personal.link_store_unavailable");
    }
    drop(file);
    if target.exists() {
        let backup = target.with_extension(format!(
            "json.{}.bak",
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::rename(target, &backup).map_err(|_| {
            let _ = fs::remove_file(&temporary);
            "personal.link_store_unavailable"
        })?;
        if fs::rename(&temporary, target).is_err() {
            let _ = fs::rename(&backup, target);
            let _ = fs::remove_file(&temporary);
            return Err("personal.link_store_unavailable");
        }
        let _ = fs::remove_file(backup);
    } else {
        fs::rename(&temporary, target).map_err(|_| {
            let _ = fs::remove_file(&temporary);
            "personal.link_store_unavailable"
        })?;
    }
    if let Ok(directory_handle) = File::open(directory) {
        let _ = directory_handle.sync_all();
    }
    Ok(())
}

fn normalize_state(state: &mut PersonalIdentityLinkState) {
    state.invitations.sort_by(|left, right| {
        left.invitation
            .claims
            .invitation_id
            .cmp(&right.invitation.claims.invitation_id)
    });
    state
        .links
        .sort_by(|left, right| left.link_id.cmp(&right.link_id));
}

fn validate_state(
    owner: &str,
    invitations: &[PersonalLinkInvitationRecord],
    links: &[PersonalIdentityLinkRecord],
) -> Result<(), &'static str> {
    if invitations.len() > MAX_INVITATIONS
        || links.len() > MAX_LINKS
        || invitations.windows(2).any(|pair| {
            pair[0].invitation.claims.invitation_id >= pair[1].invitation.claims.invitation_id
        })
        || links
            .windows(2)
            .any(|pair| pair[0].link_id >= pair[1].link_id)
    {
        return Err("personal.link_store_invalid");
    }
    for record in invitations {
        record
            .invitation
            .validate()
            .map_err(|_| "personal.link_store_invalid")?;
        if record.invitation.claims.host_person_id != owner || record.updated_at_unix_ms == 0 {
            return Err("personal.link_store_invalid");
        }
        match &record.status {
            PersonalLinkInvitationStatus::Active => {}
            PersonalLinkInvitationStatus::Consumed {
                peer,
                consumed_at_unix_ms,
            } => {
                peer.validate().map_err(|_| "personal.link_store_invalid")?;
                if *consumed_at_unix_ms == 0 {
                    return Err("personal.link_store_invalid");
                }
            }
            PersonalLinkInvitationStatus::Revoked { revoked_at_unix_ms } => {
                if *revoked_at_unix_ms == 0 {
                    return Err("personal.link_store_invalid");
                }
            }
        }
    }
    for record in links {
        validate_link_record(owner, record)?;
    }
    Ok(())
}

fn validate_link_record(
    owner: &str,
    record: &PersonalIdentityLinkRecord,
) -> Result<(), &'static str> {
    record
        .local
        .validate()
        .map_err(|_| "personal.link_store_invalid")?;
    record
        .peer
        .validate()
        .map_err(|_| "personal.link_store_invalid")?;
    record
        .invitation
        .validate()
        .map_err(|_| "personal.link_store_invalid")?;
    record
        .host_workspace_descriptor
        .validate()
        .map_err(|_| "personal.link_store_invalid")?;
    record
        .joining_workspace_descriptor
        .validate()
        .map_err(|_| "personal.link_store_invalid")?;
    record
        .host_credential
        .validate()
        .map_err(|_| "personal.link_store_invalid")?;
    if record.local.person_id != owner
        || record.link_id != record.invitation.claims.link_id
        || record.invitation_id != record.invitation.claims.invitation_id
        || !is_lower_hex(&record.enrollment_proof_sha256, 64)
        || record.host_device_license_base64.is_empty()
        || record.joining_device_license_base64.is_empty()
        || record.created_at_unix_ms == 0
        || record.updated_at_unix_ms < record.created_at_unix_ms
        || record.host_workspace_descriptor.claims.person_id
            != record.invitation.claims.host_person_id
        || record.host_workspace_descriptor.claims.owner_device_id
            != record.invitation.claims.host_device_id
        || record
            .joining_workspace_descriptor
            .claims
            .person_id
            .as_str()
            != match record.local_role {
                PersonalDeviceLinkRole::InvitationHost => record.peer.person_id.as_str(),
                PersonalDeviceLinkRole::JoiningDevice => record.local.person_id.as_str(),
            }
    {
        return Err("personal.link_store_invalid");
    }
    let (host, joining) = match record.local_role {
        PersonalDeviceLinkRole::InvitationHost => (&record.local, &record.peer),
        PersonalDeviceLinkRole::JoiningDevice => (&record.peer, &record.local),
    };
    if record.host_credential.claims.issuer != *host
        || record.host_credential.claims.peer != *joining
    {
        return Err("personal.link_store_invalid");
    }
    if let Some(joining_credential) = &record.joining_credential {
        joining_credential
            .validate()
            .map_err(|_| "personal.link_store_invalid")?;
        let pair = PersonalDeviceLinkCredentialPair {
            link_id: record.link_id.clone(),
            host_device_license_base64: record.host_device_license_base64.clone(),
            joining_device_license_base64: record.joining_device_license_base64.clone(),
            host_credential: record.host_credential.clone(),
            joining_credential: joining_credential.clone(),
        };
        pair.validate().map_err(|_| "personal.link_store_invalid")?;
    } else if record.local_receipt.is_some() || record.peer_receipt.is_some() {
        return Err("personal.link_store_invalid");
    }
    validate_receipt(
        record.local_receipt.as_ref(),
        record.local_role,
        &record.local,
        &record.peer,
    )?;
    let peer_role = match record.local_role {
        PersonalDeviceLinkRole::InvitationHost => PersonalDeviceLinkRole::JoiningDevice,
        PersonalDeviceLinkRole::JoiningDevice => PersonalDeviceLinkRole::InvitationHost,
    };
    validate_receipt(
        record.peer_receipt.as_ref(),
        peer_role,
        &record.peer,
        &record.local,
    )?;
    if record.revoked_at_unix_ms == Some(0) {
        return Err("personal.link_store_invalid");
    }
    Ok(())
}

fn is_lower_hex(value: &str, expected_length: usize) -> bool {
    value.len() == expected_length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        && !value.bytes().all(|byte| byte == b'0')
}

fn validate_receipt(
    receipt: Option<&PersonalDeviceLinkReceipt>,
    expected_role: PersonalDeviceLinkRole,
    expected_local: &PersonalDeviceLinkEndpoint,
    expected_peer: &PersonalDeviceLinkEndpoint,
) -> Result<(), &'static str> {
    let Some(receipt) = receipt else {
        return Ok(());
    };
    receipt
        .validate()
        .map_err(|_| "personal.link_store_invalid")?;
    if receipt.claims.local_role != expected_role
        || receipt.claims.local != *expected_local
        || receipt.claims.peer != *expected_peer
    {
        return Err("personal.link_store_invalid");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::MutexGuard;
    use std::sync::atomic::{AtomicU64, Ordering};

    use yichen_contracts::{
        PERSONAL_DEVICE_LINK_INVITATION_SCHEMA_VERSION, PersonalDeviceLinkInvitationClaims,
        PersonalDeviceLinkPurpose,
    };
    use yichen_identity::{IdentityProfileService, PersonId};

    use super::*;

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);
    static TEST_FIXTURE_MUTEX: Mutex<()> = Mutex::new(());

    struct TestProfile {
        root: PathBuf,
        profile: IdentityLocalProfile,
        _serial_guard: MutexGuard<'static, ()>,
    }

    impl TestProfile {
        fn new() -> Self {
            // Isolate filesystem assertions from other tests sharing the nonblocking store lock.
            let serial_guard = TEST_FIXTURE_MUTEX
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "yichen-personal-link-store-{}-{sequence}",
                std::process::id()
            ));
            let identities = root.join("identities");
            let workspaces = root.join("workspaces");
            fs::create_dir_all(&identities).expect("identities");
            fs::create_dir_all(&workspaces).expect("workspaces");
            let root = root.canonicalize().expect("root");
            let person_id = PersonId::parse(format!("{sequence:064x}")).expect("person");
            let profile = IdentityProfileService::new()
                .open_or_create(&identities, &workspaces, &person_id)
                .expect("profile");
            Self {
                root,
                profile,
                _serial_guard: serial_guard,
            }
        }

        fn store_directory(&self) -> PathBuf {
            self.profile
                .paths()
                .identity_directory()
                .join("interconnect")
                .join("personal-links")
        }
    }

    impl Drop for TestProfile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn invitation(
        owner_person_id: &str,
        invitation_digit: char,
        link_digit: char,
        updated_at_unix_ms: u64,
    ) -> PersonalLinkInvitationRecord {
        PersonalLinkInvitationRecord {
            invitation: PersonalDeviceLinkInvitationPublic {
                claims: PersonalDeviceLinkInvitationClaims {
                    schema_version: PERSONAL_DEVICE_LINK_INVITATION_SCHEMA_VERSION,
                    purpose: PersonalDeviceLinkPurpose::SameHumanPersonalDevice,
                    invitation_id: invitation_digit.to_string().repeat(32),
                    link_id: link_digit.to_string().repeat(64),
                    host_person_id: owner_person_id.to_owned(),
                    host_identity_public_key: "a".repeat(64),
                    host_device_id: "b".repeat(32),
                    host_device_public_key: "c".repeat(64),
                    host_workspace_id: "workspace-host".to_owned(),
                    display_name: "host".to_owned(),
                    candidate_addresses: vec!["https://127.0.0.1:28451".to_owned()],
                    tls_certificate_der_base64: "AA".to_owned(),
                    tls_certificate_sha256: "d".repeat(64),
                    host_device_license_base64: "AA".to_owned(),
                    invitation_secret_sha256: "e".repeat(64),
                    issued_at_unix_ms: 1,
                    expires_at_unix_ms: 10_000,
                },
                host_device_signature: "f".repeat(128),
            },
            status: PersonalLinkInvitationStatus::Active,
            updated_at_unix_ms,
        }
    }

    #[test]
    fn read_only_missing_store_does_not_create_directories() {
        let fixture = TestProfile::new();
        let directory = fixture.store_directory();
        assert!(!directory.exists());
        let state = PersonalIdentityLinkStore::load(&fixture.profile).expect("empty state");
        assert_eq!(state, PersonalIdentityLinkState::default());
        assert!(!directory.exists());
    }

    #[test]
    fn read_only_load_reports_busy_without_waiting_or_creating_directories() {
        let fixture = TestProfile::new();
        let _write_guard = STORE_MUTEX.lock().expect("exclusive writer");
        assert_eq!(
            PersonalIdentityLinkStore::load(&fixture.profile),
            Err("personal.link_store_busy")
        );
        assert!(!fixture.store_directory().exists());
    }

    #[test]
    fn mirrored_authorization_state_fails_closed_when_one_slot_disappears() {
        let fixture = TestProfile::new();
        PersonalIdentityLinkStore::update(&fixture.profile, |_| Ok(())).expect("initialize");
        let directory = fixture.store_directory();
        let a = fs::read(directory.join(SLOT_A)).expect("slot a");
        let b = fs::read(directory.join(SLOT_B)).expect("slot b");
        assert_eq!(a, b);
        fs::remove_file(directory.join(SLOT_B)).expect("remove mirror");
        assert_eq!(
            PersonalIdentityLinkStore::load(&fixture.profile),
            Err("personal.link_store_invalid")
        );
    }

    #[test]
    fn mirrored_authorization_state_rejects_generation_disagreement() {
        let fixture = TestProfile::new();
        PersonalIdentityLinkStore::update(&fixture.profile, |_| Ok(())).expect("generation one");
        let directory = fixture.store_directory();
        let mut slot: PersistedPersonalLinkSlot =
            serde_json::from_slice(&fs::read(directory.join(SLOT_B)).expect("slot b"))
                .expect("decode");
        slot.generation = slot.generation.checked_add(1).expect("generation");
        slot.payload_sha256 = slot.checksum().expect("checksum");
        fs::write(
            directory.join(SLOT_B),
            serde_json::to_vec(&slot).expect("encode"),
        )
        .expect("write disagreement");
        assert_eq!(
            PersonalIdentityLinkStore::load(&fixture.profile),
            Err("personal.link_store_invalid")
        );
    }

    #[test]
    fn mirrored_authorization_state_rejects_one_invalid_slot() {
        let fixture = TestProfile::new();
        PersonalIdentityLinkStore::update(&fixture.profile, |_| Ok(())).expect("initialize");
        let directory = fixture.store_directory();
        fs::write(directory.join(SLOT_B), b"not-json").expect("corrupt mirror");
        assert_eq!(
            PersonalIdentityLinkStore::load(&fixture.profile),
            Err("personal.link_store_invalid")
        );
    }

    #[test]
    fn mirrored_authorization_state_rejects_same_generation_content_disagreement() {
        let fixture = TestProfile::new();
        let owner = fixture.profile.person_id().as_str().to_owned();
        PersonalIdentityLinkStore::update(&fixture.profile, |state| {
            state.invitations.push(invitation(&owner, '1', '2', 1));
            Ok(())
        })
        .expect("initialize invitation");
        let directory = fixture.store_directory();
        let mut slot: PersistedPersonalLinkSlot =
            serde_json::from_slice(&fs::read(directory.join(SLOT_B)).expect("slot b"))
                .expect("decode");
        slot.invitations[0].updated_at_unix_ms = 2;
        slot.payload_sha256 = slot.checksum().expect("checksum");
        fs::write(
            directory.join(SLOT_B),
            serde_json::to_vec(&slot).expect("encode"),
        )
        .expect("write disagreement");
        assert_eq!(
            PersonalIdentityLinkStore::load(&fixture.profile),
            Err("personal.link_store_invalid")
        );
    }
}
