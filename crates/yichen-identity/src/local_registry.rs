use std::error::Error;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const REGISTRY_VERSION: u16 = 1;
const REGISTRY_FILE_NAME: &str = "catalog.json";
const MAX_REGISTRY_BYTES: u64 = 1_048_576;
const MAX_IDENTITIES: usize = 64;
const MAX_ACCOUNT_NAME_CHARS: usize = 64;
const MAX_DISPLAY_NAME_CHARS: usize = 128;
const MAX_DEVICE_NAME_CHARS: usize = 128;

pub struct LocalIdentityRegistryService {
    registry_path: PathBuf,
}

impl LocalIdentityRegistryService {
    pub fn new(identity_root: &Path) -> Result<Self, LocalIdentityRegistryError> {
        if !identity_root.is_absolute() || !identity_root.is_dir() {
            return Err(LocalIdentityRegistryError::new(
                LocalIdentityRegistryErrorKind::InvalidRoot,
            ));
        }
        let identity_root = identity_root
            .canonicalize()
            .map_err(|_| LocalIdentityRegistryError::io())?;
        Ok(Self {
            registry_path: identity_root.join(REGISTRY_FILE_NAME),
        })
    }

    pub fn load(&self) -> Result<LocalIdentityRegistry, LocalIdentityRegistryError> {
        let _mutation_lock = RegistryMutationLock::acquire(&self.registry_path)?;
        self.load_unlocked()
    }

    pub fn register(
        &self,
        record: LocalIdentityRecord,
    ) -> Result<LocalIdentityRegistry, LocalIdentityRegistryError> {
        let mut prepared = self.prepare_register(record)?;
        self.commit_prepared(&mut prepared)
    }

    pub fn prepare_register(
        &self,
        record: LocalIdentityRecord,
    ) -> Result<PreparedLocalIdentityRegistration, LocalIdentityRegistryError> {
        let mutation_lock = RegistryMutationLock::acquire(&self.registry_path)?;
        record.validate()?;
        let (expected_snapshot, mut registry) = self.load_snapshot()?;
        if registry.identities.iter().any(|entry| {
            entry.account_name == record.account_name && entry.person_id != record.person_id
        }) {
            return Err(LocalIdentityRegistryError::new(
                LocalIdentityRegistryErrorKind::AccountConflict,
            ));
        }
        if let Some(existing) = registry
            .identities
            .iter_mut()
            .find(|entry| entry.person_id == record.person_id)
        {
            if existing.account_name != record.account_name {
                return Err(LocalIdentityRegistryError::new(
                    LocalIdentityRegistryErrorKind::IdentityMismatch,
                ));
            }
            let backup_confirmed = existing.backup_confirmed || record.backup_confirmed;
            *existing = record;
            existing.backup_confirmed = backup_confirmed;
        } else {
            if registry.identities.len() >= MAX_IDENTITIES {
                return Err(LocalIdentityRegistryError::new(
                    LocalIdentityRegistryErrorKind::CapacityExceeded,
                ));
            }
            registry.identities.push(record);
        }
        if registry.default_person_id.is_none() {
            registry.default_person_id = registry
                .identities
                .first()
                .map(|entry| entry.person_id.clone());
        }
        registry.validate()?;
        Ok(PreparedLocalIdentityRegistration {
            registry_path: self.registry_path.clone(),
            expected_snapshot,
            projected_registry: registry,
            _mutation_lock: mutation_lock,
        })
    }

    pub fn commit_prepared(
        &self,
        prepared: &mut PreparedLocalIdentityRegistration,
    ) -> Result<LocalIdentityRegistry, LocalIdentityRegistryError> {
        if prepared.registry_path != self.registry_path {
            return Err(LocalIdentityRegistryError::new(
                LocalIdentityRegistryErrorKind::PreparedMutationMismatch,
            ));
        }
        let actual_snapshot = self.read_snapshot_bytes()?;
        if actual_snapshot != prepared.expected_snapshot {
            return Err(LocalIdentityRegistryError::new(
                LocalIdentityRegistryErrorKind::ConcurrentModification,
            ));
        }
        self.write(&prepared.projected_registry)?;
        Ok(prepared.projected_registry.clone())
    }

    pub fn confirm_backup(
        &self,
        person_id: &str,
    ) -> Result<LocalIdentityRegistry, LocalIdentityRegistryError> {
        let mut prepared = self.prepare_confirm_backup(person_id)?;
        self.commit_prepared(&mut prepared)
    }

    pub fn prepare_confirm_backup(
        &self,
        person_id: &str,
    ) -> Result<PreparedLocalIdentityRegistration, LocalIdentityRegistryError> {
        let mutation_lock = RegistryMutationLock::acquire(&self.registry_path)?;
        let (expected_snapshot, mut registry) = self.load_snapshot()?;
        let record = registry
            .identities
            .iter_mut()
            .find(|entry| entry.person_id == person_id)
            .ok_or_else(|| {
                LocalIdentityRegistryError::new(LocalIdentityRegistryErrorKind::IdentityNotFound)
            })?;
        record.backup_confirmed = true;
        registry.validate()?;
        Ok(PreparedLocalIdentityRegistration {
            registry_path: self.registry_path.clone(),
            expected_snapshot,
            projected_registry: registry,
            _mutation_lock: mutation_lock,
        })
    }

    pub fn select_default_identity(
        &self,
        person_id: &str,
    ) -> Result<LocalIdentityRegistry, LocalIdentityRegistryError> {
        let mut prepared = self.prepare_select_default_identity(person_id)?;
        self.commit_prepared(&mut prepared)
    }

    pub fn prepare_select_default_identity(
        &self,
        person_id: &str,
    ) -> Result<PreparedLocalIdentityRegistration, LocalIdentityRegistryError> {
        let mutation_lock = RegistryMutationLock::acquire(&self.registry_path)?;
        let (expected_snapshot, mut registry) = self.load_snapshot()?;
        registry
            .identities
            .iter()
            .find(|entry| entry.person_id == person_id)
            .ok_or_else(|| {
                LocalIdentityRegistryError::new(LocalIdentityRegistryErrorKind::IdentityNotFound)
            })?;
        registry.default_person_id = Some(person_id.to_owned());
        registry.validate()?;
        Ok(PreparedLocalIdentityRegistration {
            registry_path: self.registry_path.clone(),
            expected_snapshot,
            projected_registry: registry,
            _mutation_lock: mutation_lock,
        })
    }

    pub fn prepare_login_by_account(
        &self,
        account_name: &str,
    ) -> Result<PreparedLocalIdentityRegistration, LocalIdentityRegistryError> {
        let mutation_lock = RegistryMutationLock::acquire(&self.registry_path)?;
        let (expected_snapshot, mut registry) = self.load_snapshot()?;
        let person_id = registry
            .identity_by_account(account_name)
            .map(|record| record.person_id.clone())
            .ok_or_else(|| {
                LocalIdentityRegistryError::new(LocalIdentityRegistryErrorKind::IdentityNotFound)
            })?;
        registry.default_person_id = Some(person_id);
        registry.validate()?;
        Ok(PreparedLocalIdentityRegistration {
            registry_path: self.registry_path.clone(),
            expected_snapshot,
            projected_registry: registry,
            _mutation_lock: mutation_lock,
        })
    }

    fn write(&self, registry: &LocalIdentityRegistry) -> Result<(), LocalIdentityRegistryError> {
        registry.validate()?;
        let bytes = serde_json::to_vec(&registry.to_wire())
            .map_err(|_| LocalIdentityRegistryError::malformed())?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_REGISTRY_BYTES {
            return Err(LocalIdentityRegistryError::new(
                LocalIdentityRegistryErrorKind::CapacityExceeded,
            ));
        }
        let temporary = self
            .registry_path
            .with_extension(format!("json.{}.tmp", std::process::id()));
        let backup = self.registry_path.with_extension("json.previous");
        let _ = fs::remove_file(&temporary);
        if self.registry_path.exists()
            && let Err(error) = fs::remove_file(&backup)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(LocalIdentityRegistryError::io());
        }
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|_| LocalIdentityRegistryError::io())?;
        if file.write_all(&bytes).is_err() || file.sync_all().is_err() {
            let _ = fs::remove_file(&temporary);
            return Err(LocalIdentityRegistryError::io());
        }
        drop(file);
        let had_previous = self.registry_path.exists();
        if had_previous && fs::rename(&self.registry_path, &backup).is_err() {
            let _ = fs::remove_file(&temporary);
            return Err(LocalIdentityRegistryError::io());
        }
        if fs::rename(&temporary, &self.registry_path).is_err() {
            let _ = fs::remove_file(&temporary);
            if had_previous && fs::rename(&backup, &self.registry_path).is_err() {
                return Err(LocalIdentityRegistryError::new(
                    LocalIdentityRegistryErrorKind::RecoveryFailed,
                ));
            }
            return Err(LocalIdentityRegistryError::io());
        }
        if had_previous {
            let _ = fs::remove_file(backup);
        }
        Ok(())
    }

    fn load_snapshot(
        &self,
    ) -> Result<(Option<Vec<u8>>, LocalIdentityRegistry), LocalIdentityRegistryError> {
        let snapshot = self.read_snapshot_bytes()?;
        let registry = match snapshot.as_deref() {
            None => LocalIdentityRegistry::empty(),
            Some(bytes) => {
                let wire: LocalIdentityRegistryWire = serde_json::from_slice(bytes)
                    .map_err(|_| LocalIdentityRegistryError::malformed())?;
                LocalIdentityRegistry::from_wire(wire)?
            }
        };
        Ok((snapshot, registry))
    }

    fn load_unlocked(&self) -> Result<LocalIdentityRegistry, LocalIdentityRegistryError> {
        self.load_snapshot().map(|(_, registry)| registry)
    }

    fn read_snapshot_bytes(&self) -> Result<Option<Vec<u8>>, LocalIdentityRegistryError> {
        if !self.registry_path.exists() {
            let backup = self.registry_path.with_extension("json.previous");
            if !backup.exists() {
                return Ok(None);
            }
            let bytes = read_valid_registry_bytes(&backup).map_err(|_| {
                LocalIdentityRegistryError::new(LocalIdentityRegistryErrorKind::RecoveryFailed)
            })?;
            fs::rename(&backup, &self.registry_path).map_err(|_| {
                LocalIdentityRegistryError::new(LocalIdentityRegistryErrorKind::RecoveryFailed)
            })?;
            return Ok(Some(bytes));
        }
        read_valid_registry_bytes(&self.registry_path).map(Some)
    }
}

fn read_valid_registry_bytes(path: &Path) -> Result<Vec<u8>, LocalIdentityRegistryError> {
    let metadata = fs::metadata(path).map_err(|_| LocalIdentityRegistryError::io())?;
    if !metadata.is_file() || metadata.len() > MAX_REGISTRY_BYTES {
        return Err(LocalIdentityRegistryError::malformed());
    }
    let bytes = fs::read(path).map_err(|_| LocalIdentityRegistryError::io())?;
    let wire: LocalIdentityRegistryWire =
        serde_json::from_slice(&bytes).map_err(|_| LocalIdentityRegistryError::malformed())?;
    LocalIdentityRegistry::from_wire(wire)?;
    Ok(bytes)
}

pub struct PreparedLocalIdentityRegistration {
    registry_path: PathBuf,
    expected_snapshot: Option<Vec<u8>>,
    projected_registry: LocalIdentityRegistry,
    _mutation_lock: RegistryMutationLock,
}

impl PreparedLocalIdentityRegistration {
    #[must_use]
    pub const fn registry(&self) -> &LocalIdentityRegistry {
        &self.projected_registry
    }
}

struct RegistryMutationLock {
    #[cfg(windows)]
    _file: File,
    #[cfg(not(windows))]
    path: PathBuf,
}

impl RegistryMutationLock {
    fn acquire(registry_path: &Path) -> Result<Self, LocalIdentityRegistryError> {
        let path = registry_path.with_extension("json.mutation.lock");
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;

            let mut options = OpenOptions::new();
            options.read(true).write(true).create(true).share_mode(0);
            let file = options.open(path).map_err(|_| {
                LocalIdentityRegistryError::new(
                    LocalIdentityRegistryErrorKind::ConcurrentModification,
                )
            })?;
            Ok(Self { _file: file })
        }
        #[cfg(not(windows))]
        {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|_| {
                    LocalIdentityRegistryError::new(
                        LocalIdentityRegistryErrorKind::ConcurrentModification,
                    )
                })?;
            Ok(Self { path })
        }
    }
}

#[cfg(not(windows))]
impl Drop for RegistryMutationLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct LocalIdentityRegistry {
    default_person_id: Option<String>,
    identities: Vec<LocalIdentityRecord>,
}

impl LocalIdentityRegistry {
    fn empty() -> Self {
        Self {
            default_person_id: None,
            identities: Vec::new(),
        }
    }

    fn from_wire(wire: LocalIdentityRegistryWire) -> Result<Self, LocalIdentityRegistryError> {
        if wire.registry_version != REGISTRY_VERSION {
            return Err(LocalIdentityRegistryError::new(
                LocalIdentityRegistryErrorKind::UnsupportedVersion,
            ));
        }
        let registry = Self {
            default_person_id: wire.default_person_id,
            identities: wire
                .identities
                .into_iter()
                .map(LocalIdentityRecord::from_wire)
                .collect::<Result<Vec<_>, _>>()?,
        };
        registry.validate()?;
        Ok(registry)
    }

    fn to_wire(&self) -> LocalIdentityRegistryWire {
        LocalIdentityRegistryWire {
            registry_version: REGISTRY_VERSION,
            default_person_id: self.default_person_id.clone(),
            identities: self
                .identities
                .iter()
                .map(LocalIdentityRecord::to_wire)
                .collect(),
        }
    }

    fn validate(&self) -> Result<(), LocalIdentityRegistryError> {
        if self.identities.len() > MAX_IDENTITIES
            || self
                .identities
                .iter()
                .any(|entry| entry.validate().is_err())
            || self.identities.iter().enumerate().any(|(index, entry)| {
                self.identities[index + 1..].iter().any(|other| {
                    other.person_id == entry.person_id || other.account_name == entry.account_name
                })
            })
            || self.default_person_id.as_ref().is_some_and(|default| {
                !self
                    .identities
                    .iter()
                    .any(|entry| &entry.person_id == default)
            })
            || (self.identities.is_empty() != self.default_person_id.is_none())
        {
            return Err(LocalIdentityRegistryError::malformed());
        }
        Ok(())
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.identities.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.identities.len()
    }

    #[must_use]
    pub fn default_identity(&self) -> Option<&LocalIdentityRecord> {
        let default = self.default_person_id.as_deref()?;
        self.identity(default)
    }

    #[must_use]
    pub fn identity(&self, person_id: &str) -> Option<&LocalIdentityRecord> {
        self.identities
            .iter()
            .find(|entry| entry.person_id == person_id)
    }

    #[must_use]
    pub fn identity_by_account(&self, account_name: &str) -> Option<&LocalIdentityRecord> {
        self.identities
            .iter()
            .find(|entry| entry.account_name == account_name)
    }

    pub fn identities(&self) -> impl Iterator<Item = &LocalIdentityRecord> {
        self.identities.iter()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct LocalIdentityRecord {
    person_id: String,
    account_name: String,
    display_name: String,
    package_path: PathBuf,
    device_name: String,
    backup_confirmed: bool,
}

impl LocalIdentityRecord {
    pub fn new(
        person_id: String,
        account_name: String,
        display_name: String,
        package_path: PathBuf,
        device_name: String,
        backup_confirmed: bool,
    ) -> Result<Self, LocalIdentityRegistryError> {
        let record = Self {
            person_id,
            account_name,
            display_name,
            package_path,
            device_name,
            backup_confirmed,
        };
        record.validate()?;
        Ok(record)
    }

    fn from_wire(wire: LocalIdentityRecordWire) -> Result<Self, LocalIdentityRegistryError> {
        Self::new(
            wire.person_id,
            wire.account_name,
            wire.display_name,
            PathBuf::from(wire.package_path),
            wire.device_name,
            wire.backup_confirmed,
        )
    }

    fn to_wire(&self) -> LocalIdentityRecordWire {
        LocalIdentityRecordWire {
            person_id: self.person_id.clone(),
            account_name: self.account_name.clone(),
            display_name: self.display_name.clone(),
            package_path: self.package_path.to_string_lossy().into_owned(),
            device_name: self.device_name.clone(),
            backup_confirmed: self.backup_confirmed,
        }
    }

    fn validate(&self) -> Result<(), LocalIdentityRegistryError> {
        if self.person_id.len() != 64
            || !self
                .person_id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            || !valid_text(&self.account_name, MAX_ACCOUNT_NAME_CHARS, true)
            || !valid_text(&self.display_name, MAX_DISPLAY_NAME_CHARS, false)
            || !valid_text(&self.device_name, MAX_DEVICE_NAME_CHARS, false)
        {
            return Err(LocalIdentityRegistryError::malformed());
        }
        validate_package_path(&self.package_path)
    }

    #[must_use]
    pub fn person_id(&self) -> &str {
        &self.person_id
    }

    #[must_use]
    pub fn account_name(&self) -> &str {
        &self.account_name
    }

    #[must_use]
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    #[must_use]
    pub fn package_path(&self) -> &Path {
        &self.package_path
    }

    #[must_use]
    pub fn device_name(&self) -> &str {
        &self.device_name
    }

    #[must_use]
    pub const fn backup_confirmed(&self) -> bool {
        self.backup_confirmed
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalIdentityRegistryWire {
    registry_version: u16,
    default_person_id: Option<String>,
    identities: Vec<LocalIdentityRecordWire>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalIdentityRecordWire {
    person_id: String,
    account_name: String,
    display_name: String,
    package_path: String,
    device_name: String,
    backup_confirmed: bool,
}

fn valid_text(value: &str, max_chars: usize, exact_trim: bool) -> bool {
    !value.is_empty()
        && value.chars().count() <= max_chars
        && !value.chars().any(char::is_control)
        && (!exact_trim || value.trim() == value)
        && (exact_trim || !value.trim().is_empty())
}

fn validate_package_path(path: &Path) -> Result<(), LocalIdentityRegistryError> {
    if !path.is_absolute()
        || path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_none_or(|extension| !extension.eq_ignore_ascii_case("yid"))
    {
        return Err(LocalIdentityRegistryError::malformed());
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalIdentityRegistryErrorKind {
    InvalidRoot,
    IoFailure,
    MalformedRegistry,
    UnsupportedVersion,
    AccountConflict,
    IdentityMismatch,
    IdentityNotFound,
    CapacityExceeded,
    ConcurrentModification,
    PreparedMutationMismatch,
    RecoveryFailed,
}

pub struct LocalIdentityRegistryError {
    kind: LocalIdentityRegistryErrorKind,
}

impl LocalIdentityRegistryError {
    const fn new(kind: LocalIdentityRegistryErrorKind) -> Self {
        Self { kind }
    }

    const fn io() -> Self {
        Self::new(LocalIdentityRegistryErrorKind::IoFailure)
    }

    const fn malformed() -> Self {
        Self::new(LocalIdentityRegistryErrorKind::MalformedRegistry)
    }

    #[must_use]
    pub const fn kind(&self) -> LocalIdentityRegistryErrorKind {
        self.kind
    }
}

impl fmt::Debug for LocalIdentityRegistryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LocalIdentityRegistryError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for LocalIdentityRegistryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "local identity registry failed: {:?}", self.kind)
    }
}

impl Error for LocalIdentityRegistryError {}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-local-identity-registry-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("create test root");
            Self(path.canonicalize().expect("canonical root"))
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove test root");
        }
    }

    fn record(root: &TestRoot, person: char, account: &str) -> LocalIdentityRecord {
        LocalIdentityRecord::new(
            person.to_string().repeat(64),
            account.to_owned(),
            format!("{account} display"),
            root.0.join(format!("{account}.yid")),
            "Windows device".to_owned(),
            false,
        )
        .expect("record")
    }

    #[test]
    fn first_registered_identity_remains_default_until_explicit_selection() {
        let root = TestRoot::new();
        let service = LocalIdentityRegistryService::new(&root.0).expect("service");
        let first = service
            .register(record(&root, 'a', "first"))
            .expect("first");
        assert_eq!(
            first.default_identity().expect("default").account_name(),
            "first"
        );
        let second = service
            .register(record(&root, 'b', "second"))
            .expect("second");
        assert_eq!(
            second.default_identity().expect("default").account_name(),
            "first"
        );

        let selected = service
            .select_default_identity(&"b".repeat(64))
            .expect("select second");
        assert_eq!(
            selected.default_identity().expect("default").account_name(),
            "second"
        );
        let reloaded = service.load().expect("reload");
        assert_eq!(
            reloaded.default_identity().expect("default").person_id(),
            selected.default_identity().expect("default").person_id()
        );
        assert_eq!(
            reloaded
                .identity_by_account("first")
                .expect("first account")
                .person_id(),
            "a".repeat(64)
        );
        assert_eq!(reloaded.identities().count(), 2);
    }

    #[test]
    fn backup_confirmation_is_persisted_and_account_names_are_unique() {
        let root = TestRoot::new();
        let service = LocalIdentityRegistryService::new(&root.0).expect("service");
        service
            .register(record(&root, 'a', "person"))
            .expect("register");
        let confirmed = service.confirm_backup(&"a".repeat(64)).expect("confirm");
        assert!(
            confirmed
                .default_identity()
                .expect("default")
                .backup_confirmed()
        );

        let Err(conflict) = service.register(record(&root, 'b', "person")) else {
            panic!("account must be unique");
        };
        assert_eq!(
            conflict.kind(),
            LocalIdentityRegistryErrorKind::AccountConflict
        );
    }

    #[test]
    fn prepared_registration_rejects_exact_snapshot_drift() {
        let root = TestRoot::new();
        let service = LocalIdentityRegistryService::new(&root.0).expect("service");
        service
            .register(record(&root, 'a', "first"))
            .expect("initial registry");
        let mut prepared = service
            .prepare_register(record(&root, 'b', "second"))
            .expect("prepare registration");
        let mut concurrent = fs::read(&service.registry_path).expect("registry snapshot");
        concurrent.push(b' ');
        fs::write(&service.registry_path, &concurrent).expect("external registry update");

        let Err(error) = service.commit_prepared(&mut prepared) else {
            panic!("snapshot drift must reject commit");
        };
        assert_eq!(
            error.kind(),
            LocalIdentityRegistryErrorKind::ConcurrentModification
        );
        assert_eq!(
            fs::read(&service.registry_path).expect("preserved external registry"),
            concurrent
        );
        drop(prepared);
        assert!(
            service
                .load()
                .expect("load external registry")
                .identity_by_account("second")
                .is_none()
        );
    }

    #[test]
    fn prepared_registration_holds_the_writer_lock_until_finished() {
        let root = TestRoot::new();
        let service = LocalIdentityRegistryService::new(&root.0).expect("service");
        let prepared = service
            .prepare_register(record(&root, 'a', "first"))
            .expect("first prepared writer");
        let Err(error) = service.prepare_register(record(&root, 'b', "second")) else {
            panic!("second writer must be rejected while prepared mutation is live");
        };
        assert_eq!(
            error.kind(),
            LocalIdentityRegistryErrorKind::ConcurrentModification
        );
        drop(prepared);
        let retry = service
            .prepare_register(record(&root, 'b', "second"))
            .expect("writer lock released with prepared mutation");
        drop(retry);
    }

    #[test]
    fn prepared_registration_cannot_commit_to_another_registry_root() {
        let first_root = TestRoot::new();
        let second_root = TestRoot::new();
        let first = LocalIdentityRegistryService::new(&first_root.0).expect("first service");
        let second = LocalIdentityRegistryService::new(&second_root.0).expect("second service");
        let mut prepared = first
            .prepare_register(record(&first_root, 'a', "first"))
            .expect("prepared first registration");

        let Err(error) = second.commit_prepared(&mut prepared) else {
            panic!("prepared mutation must remain bound to its registry root");
        };
        assert_eq!(
            error.kind(),
            LocalIdentityRegistryErrorKind::PreparedMutationMismatch
        );
        assert!(second.load().expect("second registry").is_empty());
    }

    #[test]
    fn load_recovers_a_valid_previous_registry_when_catalog_is_missing() {
        let root = TestRoot::new();
        let service = LocalIdentityRegistryService::new(&root.0).expect("service");
        service
            .register(record(&root, 'a', "first"))
            .expect("registry");
        let previous = service.registry_path.with_extension("json.previous");
        fs::rename(&service.registry_path, &previous).expect("simulate interrupted replacement");

        let recovered = service.load().expect("recover previous registry");
        assert!(recovered.identity_by_account("first").is_some());
        assert!(service.registry_path.is_file());
        assert!(!previous.exists());
    }

    #[test]
    fn load_fails_closed_when_only_previous_registry_is_invalid() {
        let root = TestRoot::new();
        let service = LocalIdentityRegistryService::new(&root.0).expect("service");
        let previous = service.registry_path.with_extension("json.previous");
        fs::write(&previous, b"not-a-registry").expect("invalid previous registry");

        let Err(error) = service.load() else {
            panic!("invalid recovery source must fail closed");
        };
        assert_eq!(error.kind(), LocalIdentityRegistryErrorKind::RecoveryFailed);
        assert_eq!(
            fs::read(previous).expect("preserved evidence"),
            b"not-a-registry"
        );
        assert!(!service.registry_path.exists());
    }

    #[test]
    fn prepared_login_holds_the_registry_snapshot_even_when_default_is_unchanged() {
        let root = TestRoot::new();
        let service = LocalIdentityRegistryService::new(&root.0).expect("service");
        service
            .register(record(&root, 'a', "first"))
            .expect("first identity");
        let mut prepared = service
            .prepare_login_by_account("first")
            .expect("prepare existing default login");
        let Err(error) = service.prepare_confirm_backup(&"a".repeat(64)) else {
            panic!("second writer must not pass a prepared login");
        };
        assert_eq!(
            error.kind(),
            LocalIdentityRegistryErrorKind::ConcurrentModification
        );
        let committed = service
            .commit_prepared(&mut prepared)
            .expect("commit prepared login");
        assert_eq!(
            committed
                .default_identity()
                .expect("default")
                .account_name(),
            "first"
        );
    }

    #[test]
    fn failed_prepared_commit_keeps_writer_lock_until_caller_finishes_rollback() {
        let root = TestRoot::new();
        let service = LocalIdentityRegistryService::new(&root.0).expect("service");
        let mut prepared = service
            .prepare_register(record(&root, 'a', "first"))
            .expect("prepared writer");
        fs::create_dir(&service.registry_path).expect("inject commit failure");
        let Err(error) = service.commit_prepared(&mut prepared) else {
            panic!("invalid target must fail commit");
        };
        assert_eq!(
            error.kind(),
            LocalIdentityRegistryErrorKind::MalformedRegistry
        );
        let Err(blocked) = service.prepare_register(record(&root, 'b', "second")) else {
            panic!("writer lock must remain held after failed commit");
        };
        assert_eq!(
            blocked.kind(),
            LocalIdentityRegistryErrorKind::ConcurrentModification
        );
        fs::remove_dir(&service.registry_path).expect("remove injected target");
        drop(prepared);
        let retry = service
            .prepare_register(record(&root, 'b', "second"))
            .expect("writer proceeds only after caller releases failed receipt");
        drop(retry);
    }
}
