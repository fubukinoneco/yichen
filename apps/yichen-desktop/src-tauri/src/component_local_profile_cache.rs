//! Owner of newly registered component browser profiles, not saved component files.
//! A release record is evidence of the original browser's exit, never of a view drop.

use std::path::{Component, PathBuf};

use serde::{Deserialize, Serialize};
use yichen_file_native::{NativeError, ObjectIdentity, ObjectSnapshot};

const MANAGED_DIRECTORY: &str = "managed-v1";
const REGISTRATION_SUFFIX: &str = ".registration-v1.json";
const RELEASE_SUFFIX: &str = ".release-v1.json";
const REGISTRATION_FORMAT: &str = "yichen.component-profile-registration.v1";
const RELEASE_FORMAT: &str = "yichen.component-profile-release.v1";
const RECORD_BYTE_LIMIT: usize = 4_096;
const MANAGED_ENTRY_LIMIT: usize = 4_096;
const MANIFEST_ENTRY_LIMIT: usize = 2_048;
const MANIFEST_DEPTH_LIMIT: usize = 24;
const MANIFEST_NAME_BYTE_LIMIT: usize = 4 * 1024 * 1024;
const REMOVAL_LIMIT: usize = 256;
const RETENTION_MS: u64 = yichen_transfer::DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS;
const UNSAFE_ATTRIBUTES: u32 = 0x1 | 0x400 | 0x1000 | 0x40000 | 0x400000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProfileCacheError {
    InvalidPath,
    InvalidProfile,
    Duplicate,
    ForeignRegistration,
    InvalidRecord,
    ClockBackwards,
    LimitExceeded,
    Unsupported,
    Unavailable,
    Native(NativeError),
    #[cfg(windows)]
    PurgeRefused(yichen_file_native::NativePurgeRefusal),
}

impl std::fmt::Display for ProfileCacheError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "component.profile_cache.{self:?}")
    }
}

impl std::error::Error for ProfileCacheError {}

impl From<NativeError> for ProfileCacheError {
    fn from(error: NativeError) -> Self {
        Self::Native(error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProfileMaintenanceDisposition {
    Removed,
    Active,
    Unregistered,
    Unreleased,
    NotExpired,
    MissingProfile,
    Deferred,
    Retained(ProfileCacheError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProfileMaintenanceEntry {
    pub profile_leaf: String,
    pub disposition: ProfileMaintenanceDisposition,
}

#[derive(Debug, Default)]
pub(crate) struct ProfileMaintenance {
    pub scanned_entries: usize,
    pub scanned_profile_entries: usize,
    pub unknown_entries: usize,
    pub removed_profiles: usize,
    pub removed_entries: usize,
    pub scan_incomplete: bool,
    pub entries: Vec<ProfileMaintenanceEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scheme", deny_unknown_fields)]
enum StoredIdentity {
    #[serde(rename = "windows_file_id128")]
    Id128 { volume: u64, file_id: [u8; 16] },
    #[serde(rename = "windows_file_index64")]
    Index64 { volume: u32, file_index: u64 },
}

impl StoredIdentity {
    fn native(&self) -> Result<ObjectIdentity, ProfileCacheError> {
        match *self {
            Self::Id128 { volume, file_id } if volume != 0 && file_id != [0; 16] => {
                Ok(ObjectIdentity::WindowsFileId128 { volume, file_id })
            }
            Self::Index64 { volume, file_index } if volume != 0 && file_index != 0 => {
                Ok(ObjectIdentity::WindowsFileIndex64 { volume, file_index })
            }
            _ => Err(ProfileCacheError::InvalidRecord),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EntityBinding {
    identity: StoredIdentity,
    creation_time_100ns: i64,
}

impl EntityBinding {
    fn from_snapshot(snapshot: ObjectSnapshot) -> Result<Self, ProfileCacheError> {
        let identity = match snapshot.identity {
            ObjectIdentity::WindowsFileId128 { volume, file_id } => {
                StoredIdentity::Id128 { volume, file_id }
            }
            ObjectIdentity::WindowsFileIndex64 { volume, file_index } => {
                StoredIdentity::Index64 { volume, file_index }
            }
        };
        let binding = Self {
            identity,
            creation_time_100ns: snapshot.creation_time,
        };
        binding.validate()?;
        Ok(binding)
    }

    fn validate(&self) -> Result<(), ProfileCacheError> {
        self.identity.native()?;
        if self.creation_time_100ns <= 0 {
            return Err(ProfileCacheError::InvalidRecord);
        }
        Ok(())
    }

    fn matches(&self, snapshot: ObjectSnapshot) -> Result<(), ProfileCacheError> {
        self.validate()?;
        if self.identity.native()? != snapshot.identity
            || self.creation_time_100ns != snapshot.creation_time
        {
            return Err(NativeError::VersionConflict.into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistrationRecord {
    format: String,
    profile_leaf: String,
    owner_directory: EntityBinding,
    managed_directory: EntityBinding,
    profile_directory: EntityBinding,
    registered_at_unix_ms: u64,
}

impl RegistrationRecord {
    fn validate(
        &self,
        leaf: &str,
        owner: &EntityBinding,
        managed: &EntityBinding,
    ) -> Result<(), ProfileCacheError> {
        self.owner_directory.validate()?;
        self.managed_directory.validate()?;
        self.profile_directory.validate()?;
        if self.format != REGISTRATION_FORMAT
            || !valid_profile_leaf(leaf)
            || self.profile_leaf != leaf
            || &self.owner_directory != owner
            || &self.managed_directory != managed
            || self.registered_at_unix_ms == 0
        {
            return Err(ProfileCacheError::InvalidRecord);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReleaseRecord {
    format: String,
    profile_leaf: String,
    registration_file: EntityBinding,
    registration_sha256: String,
    exited_at_unix_ms: u64,
}

fn release_expired(
    registration: &RegistrationRecord,
    registration_file: &EntityBinding,
    registration_sha256: &str,
    release: &ReleaseRecord,
    now: u64,
) -> Result<bool, ProfileCacheError> {
    release.registration_file.validate()?;
    if release.format != RELEASE_FORMAT
        || release.profile_leaf != registration.profile_leaf
        || &release.registration_file != registration_file
        || release.registration_sha256 != registration_sha256
        || !valid_lower_hex(&release.registration_sha256, 64)
        || release.exited_at_unix_ms == 0
    {
        return Err(ProfileCacheError::InvalidRecord);
    }
    if release.exited_at_unix_ms < registration.registered_at_unix_ms
        || now < release.exited_at_unix_ms
        || now < registration.registered_at_unix_ms
    {
        return Err(ProfileCacheError::ClockBackwards);
    }
    let expires = release
        .exited_at_unix_ms
        .checked_add(RETENTION_MS)
        .ok_or(ProfileCacheError::InvalidRecord)?;
    Ok(now >= expires)
}

fn valid_lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_profile_leaf(leaf: &str) -> bool {
    leaf.strip_prefix("local-")
        .is_some_and(|suffix| valid_lower_hex(suffix, 48))
}

fn decode_record<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, ProfileCacheError> {
    if bytes.is_empty() || bytes.len() > RECORD_BYTE_LIMIT {
        return Err(ProfileCacheError::InvalidRecord);
    }
    serde_json::from_slice(bytes).map_err(|_| ProfileCacheError::InvalidRecord)
}

pub(crate) struct ProfileCache {
    root: PathBuf,
    #[cfg(windows)]
    owner: std::sync::Arc<()>,
    #[cfg(windows)]
    state: std::sync::Mutex<CacheState>,
}

#[derive(Clone)]
pub(crate) struct ProfileRegistration {
    #[cfg(windows)]
    inner: std::sync::Arc<RegisteredProfile>,
}

impl std::fmt::Debug for ProfileRegistration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = formatter.debug_struct("ProfileRegistration");
        #[cfg(windows)]
        debug.field("profile_leaf", &self.inner.record.profile_leaf);
        debug.finish_non_exhaustive()
    }
}

impl ProfileCache {
    /// Configuration only. Existing profiles are not scanned at application startup.
    pub(crate) fn open(root: PathBuf) -> Result<Self, ProfileCacheError> {
        if !root.is_absolute()
            || root.file_name().is_none()
            || root
                .components()
                .any(|part| matches!(part, Component::CurDir | Component::ParentDir))
        {
            return Err(ProfileCacheError::InvalidPath);
        }
        Ok(Self {
            root,
            #[cfg(windows)]
            owner: std::sync::Arc::new(()),
            #[cfg(windows)]
            state: std::sync::Mutex::new(CacheState::default()),
        })
    }

    pub(crate) fn new_profile_path(
        &self,
        profile_leaf: &str,
    ) -> Result<PathBuf, ProfileCacheError> {
        if !valid_profile_leaf(profile_leaf) {
            return Err(ProfileCacheError::InvalidProfile);
        }
        #[cfg(windows)]
        {
            self.reserve_profile(profile_leaf)
        }
        #[cfg(not(windows))]
        {
            let _ = &self.root;
            Err(ProfileCacheError::Unsupported)
        }
    }

    /// Call only after the original WindowsRealm::create confirms fresh creation.
    pub(crate) fn register_created(
        &self,
        profile_leaf: &str,
        now: u64,
    ) -> Result<ProfileRegistration, ProfileCacheError> {
        #[cfg(windows)]
        {
            self.register_profile(profile_leaf, now)
        }
        #[cfg(not(windows))]
        {
            let _ = (profile_leaf, now);
            Err(ProfileCacheError::Unsupported)
        }
    }

    /// `now` is the first matching browser-exit observation, not the later sweep time.
    pub(crate) fn mark_released(
        &self,
        registration: &ProfileRegistration,
        now: u64,
    ) -> Result<(), ProfileCacheError> {
        #[cfg(windows)]
        {
            self.release_profile(registration, now)
        }
        #[cfg(not(windows))]
        {
            let _ = (registration, now);
            Err(ProfileCacheError::Unsupported)
        }
    }

    pub(crate) fn maintain(&self, now: u64) -> Result<ProfileMaintenance, ProfileCacheError> {
        #[cfg(windows)]
        {
            self.maintain_profiles(now)
        }
        #[cfg(not(windows))]
        {
            let _ = now;
            Err(ProfileCacheError::Unsupported)
        }
    }

    /// Forget only an unconfirmed in-memory responsibility. This is not an exit.
    pub(crate) fn abandon_unconfirmed(
        &self,
        registration: &ProfileRegistration,
    ) -> Result<(), ProfileCacheError> {
        #[cfg(windows)]
        {
            let proof = &registration.inner;
            if !Weak::ptr_eq(&proof.owner, &Arc::downgrade(&self.owner)) {
                return Err(ProfileCacheError::ForeignRegistration);
            }
            let mut state = self
                .state
                .lock()
                .map_err(|_| ProfileCacheError::Unavailable)?;
            let leaf = &proof.record.profile_leaf;
            if let Some(active) = state.active.get(leaf)
                && !Arc::ptr_eq(&active.registration, proof)
            {
                return Err(ProfileCacheError::ForeignRegistration);
            }
            state.active.remove(leaf);
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = registration;
            Err(ProfileCacheError::Unsupported)
        }
    }

    /// A failed/abandoned create has no profile ownership or release authority.
    pub(crate) fn abandon_pending(&self, profile_leaf: &str) -> Result<(), ProfileCacheError> {
        if !valid_profile_leaf(profile_leaf) {
            return Err(ProfileCacheError::InvalidProfile);
        }
        #[cfg(windows)]
        {
            let mut state = self
                .state
                .lock()
                .map_err(|_| ProfileCacheError::Unavailable)?;
            if state.active.contains_key(profile_leaf) {
                return Err(ProfileCacheError::Duplicate);
            }
            state.pending.remove(profile_leaf);
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(ProfileCacheError::Unsupported)
        }
    }
}

#[cfg(windows)]
use {
    sha2::{Digest, Sha256},
    std::{
        collections::{BTreeMap, BTreeSet},
        ffi::{OsStr, OsString},
        sync::{
            Arc, Weak,
            atomic::{AtomicU64, Ordering},
        },
    },
    yichen_file_native::{
        NativeDirectory, NativePrivateControlSecurity, NativePrivateDirectory, NativePurgeEntry,
        NativePurgeRemoval,
    },
};

#[cfg(windows)]
struct ManagedRoot {
    directory: NativeDirectory,
    private: NativePrivateDirectory,
    owner_binding: EntityBinding,
    binding: EntityBinding,
}

#[cfg(windows)]
#[derive(Default)]
struct CacheState {
    managed: Option<ManagedRoot>,
    pending: BTreeSet<String>,
    active: BTreeMap<String, ActiveProfile>,
}

#[cfg(windows)]
struct ActiveProfile {
    registration: Arc<RegisteredProfile>,
    directory: NativeDirectory,
}

#[cfg(windows)]
struct RegisteredProfile {
    owner: Weak<()>,
    record: RegistrationRecord,
    registration_file: EntityBinding,
    registration_sha256: String,
    released_at: AtomicU64,
}

#[cfg(windows)]
impl CacheState {
    fn managed(&mut self, root: &std::path::Path) -> Result<&ManagedRoot, ProfileCacheError> {
        if self.managed.is_none() {
            let directory = match NativeDirectory::open_trusted(root) {
                Ok(directory) => directory,
                Err(NativeError::NotFound) => {
                    let parent = root.parent().ok_or(ProfileCacheError::InvalidPath)?;
                    let name = root
                        .file_name()
                        .and_then(OsStr::to_str)
                        .ok_or(ProfileCacheError::InvalidPath)?;
                    let parent = NativeDirectory::open_trusted(parent)?;
                    match parent.create_directory(name) {
                        Ok(directory) => directory,
                        Err(NativeError::Conflict) => parent.open_directory(OsStr::new(name))?,
                        Err(error) => return Err(error.into()),
                    }
                }
                Err(error) => return Err(error.into()),
            };
            let owner_binding = EntityBinding::from_snapshot(directory.snapshot()?)?;
            let (managed, private) = match directory.open_directory(OsStr::new(MANAGED_DIRECTORY)) {
                Ok(managed) => {
                    let private = directory.open_private_directory(
                        OsStr::new(MANAGED_DIRECTORY),
                        managed.snapshot()?.identity,
                    )?;
                    (managed, private)
                }
                Err(NativeError::NotFound) => {
                    let private = directory.create_private_directory(MANAGED_DIRECTORY)?;
                    let managed = directory.open_directory(OsStr::new(MANAGED_DIRECTORY))?;
                    if private.identity()? != managed.snapshot()?.identity {
                        return Err(NativeError::VersionConflict.into());
                    }
                    (managed, private)
                }
                Err(error) => return Err(error.into()),
            };
            if private.control_security()? != NativePrivateControlSecurity::LocalOwnerOnly {
                return Err(ProfileCacheError::Unsupported);
            }
            let binding = EntityBinding::from_snapshot(managed.snapshot()?)?;
            self.managed = Some(ManagedRoot {
                directory: managed,
                private,
                owner_binding,
                binding,
            });
        }
        self.managed.as_ref().ok_or(ProfileCacheError::Unavailable)
    }
}

#[cfg(windows)]
impl ProfileCache {
    fn reserve_profile(&self, leaf: &str) -> Result<PathBuf, ProfileCacheError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ProfileCacheError::Unavailable)?;
        if state.pending.contains(leaf) || state.active.contains_key(leaf) {
            return Err(ProfileCacheError::Duplicate);
        }
        if state.pending.len() + state.active.len() >= MANAGED_ENTRY_LIMIT {
            return Err(ProfileCacheError::LimitExceeded);
        }
        let managed = state.managed(&self.root)?;
        for name in [
            leaf.to_owned(),
            format!("{leaf}{REGISTRATION_SUFFIX}"),
            format!("{leaf}{RELEASE_SUFFIX}"),
        ] {
            match managed.directory.metadata(OsStr::new(&name)) {
                Err(NativeError::NotFound) => {}
                Ok(_) => return Err(ProfileCacheError::Duplicate),
                Err(error) => return Err(error.into()),
            }
        }
        state.pending.insert(leaf.to_owned());
        Ok(self.root.join(MANAGED_DIRECTORY).join(leaf))
    }

    fn register_profile(
        &self,
        leaf: &str,
        now: u64,
    ) -> Result<ProfileRegistration, ProfileCacheError> {
        if !valid_profile_leaf(leaf) || now == 0 {
            return Err(ProfileCacheError::InvalidProfile);
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| ProfileCacheError::Unavailable)?;
        if !state.pending.contains(leaf) || state.active.contains_key(leaf) {
            return Err(ProfileCacheError::Duplicate);
        }
        let managed = state.managed(&self.root)?;
        let directory = managed.directory.open_directory(OsStr::new(leaf))?;
        let snapshot = directory.snapshot()?;
        ordinary_snapshot(snapshot, true)?;
        let record = RegistrationRecord {
            format: REGISTRATION_FORMAT.to_owned(),
            profile_leaf: leaf.to_owned(),
            owner_directory: managed.owner_binding.clone(),
            managed_directory: managed.binding.clone(),
            profile_directory: EntityBinding::from_snapshot(snapshot)?,
            registered_at_unix_ms: now,
        };
        let registration_name = format!("{leaf}{REGISTRATION_SUFFIX}");
        let (registration_file, registration_sha256) =
            match write_record(&managed.private, &registration_name, &record) {
                Ok(written) => written,
                Err(ProfileCacheError::Native(NativeError::Conflict)) => {
                    let (existing, file, digest): (RegistrationRecord, _, _) =
                        read_record(&managed.private, &registration_name)?;
                    if existing != record {
                        return Err(ProfileCacheError::InvalidRecord);
                    }
                    (file, digest)
                }
                Err(error) => return Err(error),
            };
        let registration = Arc::new(RegisteredProfile {
            owner: Arc::downgrade(&self.owner),
            record,
            registration_file: EntityBinding::from_snapshot(registration_file)?,
            registration_sha256,
            released_at: AtomicU64::new(0),
        });
        state.pending.remove(leaf);
        state.active.insert(
            leaf.to_owned(),
            ActiveProfile {
                registration: Arc::clone(&registration),
                directory,
            },
        );
        Ok(ProfileRegistration {
            inner: registration,
        })
    }

    fn release_profile(
        &self,
        registration: &ProfileRegistration,
        now: u64,
    ) -> Result<(), ProfileCacheError> {
        let proof = &registration.inner;
        if !Weak::ptr_eq(&proof.owner, &Arc::downgrade(&self.owner)) {
            return Err(ProfileCacheError::ForeignRegistration);
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| ProfileCacheError::Unavailable)?;
        let released_at = proof.released_at.load(Ordering::Acquire);
        if now < proof.record.registered_at_unix_ms || (released_at != 0 && now < released_at) {
            return Err(ProfileCacheError::ClockBackwards);
        }
        if released_at != 0 {
            return Ok(());
        }
        let active = state
            .active
            .get(&proof.record.profile_leaf)
            .ok_or(ProfileCacheError::ForeignRegistration)?;
        if !Arc::ptr_eq(&active.registration, proof) {
            return Err(ProfileCacheError::ForeignRegistration);
        }
        proof
            .record
            .profile_directory
            .matches(active.directory.snapshot()?)?;
        let managed = state.managed(&self.root)?;
        let leaf = &proof.record.profile_leaf;
        let (stored, file, digest): (RegistrationRecord, _, _) =
            read_record(&managed.private, &format!("{leaf}{REGISTRATION_SUFFIX}"))?;
        if stored != proof.record || digest != proof.registration_sha256 {
            return Err(ProfileCacheError::InvalidRecord);
        }
        proof.registration_file.matches(file)?;
        let release = ReleaseRecord {
            format: RELEASE_FORMAT.to_owned(),
            profile_leaf: leaf.clone(),
            registration_file: proof.registration_file.clone(),
            registration_sha256: digest,
            exited_at_unix_ms: now,
        };
        release_expired(
            &stored,
            &proof.registration_file,
            &proof.registration_sha256,
            &release,
            now,
        )?;
        let release_name = format!("{leaf}{RELEASE_SUFFIX}");
        match write_record(&managed.private, &release_name, &release) {
            Ok(_) => {}
            Err(ProfileCacheError::Native(NativeError::Conflict)) => {
                // Recover a completed first write, but never overwrite or renew a release.
                let (existing, _, _): (ReleaseRecord, _, _) =
                    read_record(&managed.private, &release_name)?;
                if existing != release {
                    return Err(ProfileCacheError::InvalidRecord);
                }
            }
            Err(error) => return Err(error),
        }
        proof.released_at.store(now, Ordering::Release);
        state.active.remove(leaf);
        Ok(())
    }

    fn maintain_profiles(&self, now: u64) -> Result<ProfileMaintenance, ProfileCacheError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ProfileCacheError::Unavailable)?;
        let managed = state.managed(&self.root)?;
        let (names, more) = managed.directory.list_page(0, MANAGED_ENTRY_LIMIT)?;
        let mut report = ProfileMaintenance {
            scanned_entries: names.len(),
            scan_incomplete: more,
            ..ProfileMaintenance::default()
        };
        if more {
            return Ok(report);
        }
        let names: BTreeSet<OsString> = names.into_iter().collect();
        if names.len() != report.scanned_entries {
            return Err(NativeError::VersionConflict.into());
        }
        let mut profiles = BTreeSet::new();
        for name in &names {
            let Some(name) = name.to_str() else {
                report.unknown_entries += 1;
                continue;
            };
            let leaf = name
                .strip_suffix(REGISTRATION_SUFFIX)
                .or_else(|| name.strip_suffix(RELEASE_SUFFIX))
                .unwrap_or(name);
            if valid_profile_leaf(leaf) {
                profiles.insert(leaf.to_owned());
            } else {
                report.unknown_entries += 1;
            }
        }
        for leaf in profiles {
            let disposition = if state.active.contains_key(&leaf) || state.pending.contains(&leaf) {
                ProfileMaintenanceDisposition::Active
            } else if report.removed_entries >= REMOVAL_LIMIT
                || report.scanned_profile_entries >= MANIFEST_ENTRY_LIMIT
            {
                ProfileMaintenanceDisposition::Deferred
            } else {
                let managed = state.managed(&self.root)?;
                match maintain_profile(managed, &leaf, &names, now, &mut report) {
                    Ok(disposition) => disposition,
                    Err(error) => ProfileMaintenanceDisposition::Retained(error),
                }
            };
            report.entries.push(ProfileMaintenanceEntry {
                profile_leaf: leaf,
                disposition,
            });
        }
        Ok(report)
    }
}

#[cfg(windows)]
fn ordinary_snapshot(snapshot: ObjectSnapshot, directory: bool) -> Result<(), ProfileCacheError> {
    if snapshot.directory != directory || snapshot.attributes & UNSAFE_ATTRIBUTES != 0 {
        return Err(NativeError::UnsafeObject.into());
    }
    EntityBinding::from_snapshot(snapshot)?;
    Ok(())
}

#[cfg(windows)]
fn write_record<T: Serialize>(
    private: &NativePrivateDirectory,
    name: &str,
    record: &T,
) -> Result<(ObjectSnapshot, String), ProfileCacheError> {
    let bytes = serde_json::to_vec(record).map_err(|_| ProfileCacheError::InvalidRecord)?;
    if bytes.is_empty() || bytes.len() > RECORD_BYTE_LIMIT {
        return Err(ProfileCacheError::InvalidRecord);
    }
    let mut file = private.create_staging(name)?;
    file.write_range(0, &bytes)?;
    let snapshot = file.snapshot()?;
    ordinary_snapshot(snapshot, false)?;
    if snapshot.length != bytes.len() as u64 {
        return Err(NativeError::EffectUncertain.into());
    }
    Ok((snapshot, hex::encode(Sha256::digest(&bytes))))
}

#[cfg(windows)]
fn read_record<T: serde::de::DeserializeOwned>(
    private: &NativePrivateDirectory,
    name: &str,
) -> Result<(T, ObjectSnapshot, String), ProfileCacheError> {
    let mut file = private.open_staging(OsStr::new(name))?;
    let snapshot = file.snapshot()?;
    ordinary_snapshot(snapshot, false)?;
    if snapshot.length == 0 || snapshot.length > RECORD_BYTE_LIMIT as u64 {
        return Err(ProfileCacheError::InvalidRecord);
    }
    let bytes = file.read_range(snapshot, 0, snapshot.length as u32)?;
    Ok((
        decode_record(&bytes)?,
        snapshot,
        hex::encode(Sha256::digest(&bytes)),
    ))
}

#[cfg(windows)]
fn maintain_profile(
    managed: &ManagedRoot,
    leaf: &str,
    names: &BTreeSet<OsString>,
    now: u64,
    report: &mut ProfileMaintenance,
) -> Result<ProfileMaintenanceDisposition, ProfileCacheError> {
    let registration_name = format!("{leaf}{REGISTRATION_SUFFIX}");
    let release_name = format!("{leaf}{RELEASE_SUFFIX}");
    if !names.contains(OsStr::new(&registration_name)) {
        return Ok(ProfileMaintenanceDisposition::Unregistered);
    }
    let (registration, registration_file, digest): (RegistrationRecord, _, _) =
        read_record(&managed.private, &registration_name)?;
    registration.validate(leaf, &managed.owner_binding, &managed.binding)?;
    if !names.contains(OsStr::new(&release_name)) {
        return Ok(ProfileMaintenanceDisposition::Unreleased);
    }
    let (release, release_file, _): (ReleaseRecord, _, _) =
        read_record(&managed.private, &release_name)?;
    let file_binding = EntityBinding::from_snapshot(registration_file)?;
    if !release_expired(&registration, &file_binding, &digest, &release, now)? {
        return Ok(ProfileMaintenanceDisposition::NotExpired);
    }
    if !names.contains(OsStr::new(leaf)) {
        return Ok(ProfileMaintenanceDisposition::MissingProfile);
    }
    let directory = managed.directory.open_directory(OsStr::new(leaf))?;
    let snapshot = directory.snapshot()?;
    ordinary_snapshot(snapshot, true)?;
    registration.profile_directory.matches(snapshot)?;
    let mut manifest = PurgeManifest {
        scanned_entries: 1,
        entry_limit: MANIFEST_ENTRY_LIMIT - report.scanned_profile_entries,
        ..PurgeManifest::default()
    };
    let scanned = collect_manifest(
        &managed.private,
        leaf,
        snapshot,
        directory,
        &mut Vec::new(),
        &mut manifest,
    );
    report.scanned_profile_entries += manifest.scanned_entries;
    scanned?;
    // No cursor or profile/descendant directory handle survives this preflight.
    // In particular the final [] removal is a kernel-empty delete, not recursion.
    for relative in manifest.entries {
        let needed = if relative.is_empty() { 3 } else { 1 };
        if report.removed_entries + needed > REMOVAL_LIMIT {
            return Ok(ProfileMaintenanceDisposition::Deferred);
        }
        match managed
            .private
            .purge_recycle_entry(OsStr::new(leaf), snapshot, &relative)?
        {
            NativePurgeRemoval::Removed { remaining_root } => {
                report.removed_entries += 1;
                if !relative.is_empty() {
                    let remaining_root = remaining_root.ok_or(NativeError::EffectUncertain)?;
                    registration.profile_directory.matches(remaining_root)?;
                }
                if relative.is_empty() {
                    if remaining_root.is_some() {
                        return Err(NativeError::EffectUncertain.into());
                    }
                    report.removed_profiles += 1;
                    // The immutable evidence survives every refusal/partial purge.
                    // Only an exact confirmed root removal authorizes marker removal.
                    for (name, expected) in [
                        (&release_name, release_file),
                        (&registration_name, registration_file),
                    ] {
                        match managed.private.purge_recycle_entry(
                            OsStr::new(name),
                            expected,
                            &[],
                        )? {
                            NativePurgeRemoval::Removed {
                                remaining_root: None,
                            } => {
                                report.removed_entries += 1;
                            }
                            NativePurgeRemoval::Refused { reason, .. } => {
                                return Err(ProfileCacheError::PurgeRefused(reason));
                            }
                            _ => return Err(NativeError::EffectUncertain.into()),
                        }
                    }
                    return Ok(ProfileMaintenanceDisposition::Removed);
                }
            }
            NativePurgeRemoval::Refused { reason, .. } => {
                return Err(ProfileCacheError::PurgeRefused(reason));
            }
        }
    }
    Err(NativeError::EffectUncertain.into())
}

#[cfg(windows)]
struct PurgeManifest {
    entries: Vec<Vec<NativePurgeEntry>>,
    scanned_entries: usize,
    name_bytes: usize,
    entry_limit: usize,
}

#[cfg(windows)]
impl Default for PurgeManifest {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            scanned_entries: 0,
            name_bytes: 0,
            entry_limit: MANIFEST_ENTRY_LIMIT,
        }
    }
}

#[cfg(windows)]
fn collect_manifest(
    private: &NativePrivateDirectory,
    leaf: &str,
    root: ObjectSnapshot,
    directory: NativeDirectory,
    relative: &mut Vec<NativePurgeEntry>,
    manifest: &mut PurgeManifest,
) -> Result<(), ProfileCacheError> {
    if relative.len() > MANIFEST_DEPTH_LIMIT {
        return Err(ProfileCacheError::LimitExceeded);
    }
    let cursor = private.open_recycle_purge_cursor(OsStr::new(leaf), root, relative)?;
    let expected_directory = cursor.directory_snapshot();
    let mut children = Vec::new();
    loop {
        let page_limit = manifest
            .entry_limit
            .saturating_sub(manifest.scanned_entries)
            .saturating_add(1)
            .min(yichen_file_native::PURGE_PAGE_LIMIT);
        let page = cursor.next_page(page_limit)?;
        manifest.scanned_entries += page.entries.len();
        if manifest.scanned_entries > manifest.entry_limit {
            return Err(ProfileCacheError::LimitExceeded);
        }
        children.extend(page.entries);
        if page.complete {
            break;
        }
    }
    drop(cursor);
    let mut child_names = BTreeSet::new();
    for entry in children {
        if !child_names.insert(entry.name.clone()) {
            return Err(NativeError::VersionConflict.into());
        }
        ordinary_snapshot(entry.snapshot, entry.snapshot.directory)?;
        if entry.reparse_tag != 0 {
            return Err(NativeError::UnsafeObject.into());
        }
        relative.push(entry);
        let entry = relative.last().ok_or(ProfileCacheError::Unavailable)?;
        if entry.snapshot.directory {
            let child = directory.open_directory(&entry.name)?;
            if child.snapshot()? != entry.snapshot {
                return Err(NativeError::VersionConflict.into());
            }
            collect_manifest(private, leaf, root, child, relative, manifest)?;
        } else {
            let file = directory.open_file(&entry.name, false)?;
            if file.snapshot()? != entry.snapshot {
                return Err(NativeError::VersionConflict.into());
            }
            push_manifest(relative, manifest)?;
        }
        relative.pop();
    }
    if directory.snapshot()? != expected_directory {
        return Err(NativeError::VersionConflict.into());
    }
    push_manifest(relative, manifest)
}

#[cfg(windows)]
fn push_manifest(
    relative: &[NativePurgeEntry],
    manifest: &mut PurgeManifest,
) -> Result<(), ProfileCacheError> {
    use std::os::windows::ffi::OsStrExt;
    let bytes = relative
        .iter()
        .map(|entry| entry.name.encode_wide().count() * 2)
        .sum::<usize>();
    manifest.name_bytes = manifest
        .name_bytes
        .checked_add(bytes)
        .ok_or(ProfileCacheError::LimitExceeded)?;
    if manifest.entries.len() >= MANIFEST_ENTRY_LIMIT
        || manifest.name_bytes > MANIFEST_NAME_BYTE_LIMIT
    {
        return Err(ProfileCacheError::LimitExceeded);
    }
    manifest.entries.push(relative.to_vec());
    Ok(())
}

#[cfg(test)]
#[path = "component_local_profile_cache_tests.rs"]
mod tests;
