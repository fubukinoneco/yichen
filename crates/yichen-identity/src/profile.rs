use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::atomic_file::{AtomicFileErrorKind, commit_new_file_no_replace};
use crate::encoding::hex;
use crate::{IdentityCrypto, PersonId};

const PROFILE_SCHEMA_VERSION: u16 = 1;
const PROFILE_FILE_NAME: &str = "profile.json";
const MAX_PROFILE_BYTES: u64 = 65_536;
const OPAQUE_ID_LENGTH: usize = 32;

#[derive(Clone, PartialEq, Eq)]
pub struct IdentityLocalProfile {
    person_id: PersonId,
    personal_workspace_id: String,
    workspace_database_key: String,
    paths: IdentityProfilePaths,
}

impl IdentityLocalProfile {
    #[must_use]
    pub const fn person_id(&self) -> &PersonId {
        &self.person_id
    }

    #[must_use]
    pub fn personal_workspace_id(&self) -> &str {
        &self.personal_workspace_id
    }

    #[must_use]
    pub fn workspace_database_key(&self) -> &str {
        &self.workspace_database_key
    }

    #[must_use]
    pub const fn paths(&self) -> &IdentityProfilePaths {
        &self.paths
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdentityProfilePaths {
    identity_directory: PathBuf,
    browser_profile_directory: PathBuf,
    layout_directory: PathBuf,
    personal_workspace_directory: PathBuf,
}

impl IdentityProfilePaths {
    #[must_use]
    pub fn identity_directory(&self) -> &Path {
        &self.identity_directory
    }

    #[must_use]
    pub fn browser_profile_directory(&self) -> &Path {
        &self.browser_profile_directory
    }

    #[must_use]
    pub fn layout_directory(&self) -> &Path {
        &self.layout_directory
    }

    #[must_use]
    pub fn personal_workspace_directory(&self) -> &Path {
        &self.personal_workspace_directory
    }
}

pub struct IdentityProfileService {
    crypto: IdentityCrypto,
}

impl IdentityProfileService {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            crypto: IdentityCrypto::new(),
        }
    }

    pub fn open_or_create(
        &self,
        identities_root: &Path,
        workspaces_root: &Path,
        person_id: &PersonId,
    ) -> Result<IdentityLocalProfile, IdentityProfileError> {
        self.open_or_create_provisioned(identities_root, workspaces_root, person_id)
            .map(ProvisionedIdentityProfile::commit)
    }

    pub fn open_or_create_provisioned(
        &self,
        identities_root: &Path,
        workspaces_root: &Path,
        person_id: &PersonId,
    ) -> Result<ProvisionedIdentityProfile, IdentityProfileError> {
        let identities_root = existing_directory(identities_root)?;
        let workspaces_root = existing_directory(workspaces_root)?;
        let mut created_artifacts = Vec::new();
        let result = (|| {
            let identity_directory = ensure_descendant_owned(
                &identities_root,
                person_id.as_str(),
                &mut created_artifacts,
            )?;
            let profile_path = identity_directory.join(PROFILE_FILE_NAME);

            let wire = if profile_path.exists() {
                read_profile(&profile_path)?
            } else {
                let wire = IdentityLocalProfileWire {
                    schema_version: PROFILE_SCHEMA_VERSION,
                    person_id: person_id.as_str().to_owned(),
                    personal_workspace_id: self.random_opaque_id()?,
                    workspace_database_key: self.random_opaque_id()?,
                };
                write_new_profile(&profile_path, &wire, &self.crypto)?;
                created_artifacts.push(CreatedProfileArtifact::File(profile_path.clone()));
                read_profile(&profile_path)?
            };

            validate_wire(&wire, person_id)?;
            let browser_profile_directory = ensure_descendant_owned(
                &identity_directory,
                "browser-profile",
                &mut created_artifacts,
            )?;
            let layout_directory =
                ensure_descendant_owned(&identity_directory, "layouts", &mut created_artifacts)?;
            let personal_workspace_directory = ensure_descendant_owned(
                &workspaces_root,
                &wire.personal_workspace_id,
                &mut created_artifacts,
            )?;

            Ok(IdentityLocalProfile {
                person_id: person_id.clone(),
                personal_workspace_id: wire.personal_workspace_id,
                workspace_database_key: wire.workspace_database_key,
                paths: IdentityProfilePaths {
                    identity_directory,
                    browser_profile_directory,
                    layout_directory,
                    personal_workspace_directory,
                },
            })
        })();
        match result {
            Ok(profile) => Ok(ProvisionedIdentityProfile {
                profile: Some(profile),
                created_artifacts,
            }),
            Err(error) => {
                if rollback_profile_artifacts(&created_artifacts).is_err() {
                    Err(IdentityProfileError::new(
                        IdentityProfileErrorKind::RollbackFailed,
                    ))
                } else {
                    Err(error)
                }
            }
        }
    }

    fn random_opaque_id(&self) -> Result<String, IdentityProfileError> {
        self.crypto
            .random_identifier::<16>()
            .map(|bytes| hex(&bytes))
            .map_err(|_| IdentityProfileError::new(IdentityProfileErrorKind::RandomUnavailable))
    }
}

pub struct ProvisionedIdentityProfile {
    profile: Option<IdentityLocalProfile>,
    created_artifacts: Vec<CreatedProfileArtifact>,
}

impl ProvisionedIdentityProfile {
    #[must_use]
    pub fn profile(&self) -> &IdentityLocalProfile {
        self.profile
            .as_ref()
            .expect("provisioned profile is active")
    }

    #[must_use]
    pub fn created_anything(&self) -> bool {
        !self.created_artifacts.is_empty()
    }

    pub fn rollback(mut self) -> Result<(), IdentityProfileError> {
        rollback_profile_artifacts(&self.created_artifacts)?;
        self.created_artifacts.clear();
        self.profile.take();
        Ok(())
    }

    #[must_use]
    pub fn commit(mut self) -> IdentityLocalProfile {
        self.created_artifacts.clear();
        self.profile.take().expect("provisioned profile is active")
    }
}

impl Drop for ProvisionedIdentityProfile {
    fn drop(&mut self) {
        let _ = rollback_profile_artifacts(&self.created_artifacts);
    }
}

#[derive(Clone)]
enum CreatedProfileArtifact {
    File(PathBuf),
    Directory(PathBuf),
}

impl Default for IdentityProfileService {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Serialize, Deserialize)]
struct IdentityLocalProfileWire {
    schema_version: u16,
    person_id: String,
    personal_workspace_id: String,
    workspace_database_key: String,
}

fn validate_wire(
    wire: &IdentityLocalProfileWire,
    person_id: &PersonId,
) -> Result<(), IdentityProfileError> {
    if wire.schema_version != PROFILE_SCHEMA_VERSION {
        return Err(IdentityProfileError::new(
            IdentityProfileErrorKind::UnsupportedVersion,
        ));
    }
    if wire.person_id != person_id.as_str() {
        return Err(IdentityProfileError::new(
            IdentityProfileErrorKind::IdentityMismatch,
        ));
    }
    if !is_opaque_id(&wire.personal_workspace_id) || !is_opaque_id(&wire.workspace_database_key) {
        return Err(IdentityProfileError::new(
            IdentityProfileErrorKind::MalformedProfile,
        ));
    }
    Ok(())
}

fn is_opaque_id(value: &str) -> bool {
    value.len() == OPAQUE_ID_LENGTH
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn existing_directory(path: &Path) -> Result<PathBuf, IdentityProfileError> {
    if !path.is_absolute() || !path.is_dir() {
        return Err(IdentityProfileError::new(
            IdentityProfileErrorKind::InvalidRoot,
        ));
    }
    path.canonicalize()
        .map_err(|_| IdentityProfileError::new(IdentityProfileErrorKind::IoFailure))
}

fn ensure_descendant_owned(
    parent: &Path,
    name: &str,
    created_artifacts: &mut Vec<CreatedProfileArtifact>,
) -> Result<PathBuf, IdentityProfileError> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(IdentityProfileError::new(
            IdentityProfileErrorKind::MalformedProfile,
        ));
    }
    let candidate = parent.join(name);
    match fs::create_dir(&candidate) {
        Ok(()) => created_artifacts.push(CreatedProfileArtifact::Directory(candidate.clone())),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => {
            return Err(IdentityProfileError::new(
                IdentityProfileErrorKind::IoFailure,
            ));
        }
    }
    let canonical = candidate
        .canonicalize()
        .map_err(|_| IdentityProfileError::new(IdentityProfileErrorKind::IoFailure))?;
    if path_is_link_like(&candidate)?
        || canonical.parent() != Some(parent)
        || canonical.file_name() != Some(std::ffi::OsStr::new(name))
        || !canonical.is_dir()
    {
        return Err(IdentityProfileError::new(
            IdentityProfileErrorKind::InvalidRoot,
        ));
    }
    Ok(canonical)
}

fn path_is_link_like(path: &Path) -> Result<bool, IdentityProfileError> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| IdentityProfileError::new(IdentityProfileErrorKind::IoFailure))?;
    if metadata.file_type().is_symlink() {
        return Ok(true);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;

        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn rollback_profile_artifacts(
    artifacts: &[CreatedProfileArtifact],
) -> Result<(), IdentityProfileError> {
    let mut failed = false;
    for artifact in artifacts.iter().rev() {
        let result = match artifact {
            CreatedProfileArtifact::File(path) => fs::remove_file(path),
            CreatedProfileArtifact::Directory(path) => fs::remove_dir(path),
        };
        if let Err(error) = result
            && error.kind() != std::io::ErrorKind::NotFound
        {
            failed = true;
        }
    }
    if failed {
        Err(IdentityProfileError::new(
            IdentityProfileErrorKind::RollbackFailed,
        ))
    } else {
        Ok(())
    }
}

fn read_profile(path: &Path) -> Result<IdentityLocalProfileWire, IdentityProfileError> {
    let metadata = fs::metadata(path)
        .map_err(|_| IdentityProfileError::new(IdentityProfileErrorKind::IoFailure))?;
    if !metadata.is_file() || metadata.len() > MAX_PROFILE_BYTES {
        return Err(IdentityProfileError::new(
            IdentityProfileErrorKind::MalformedProfile,
        ));
    }
    let bytes = fs::read(path)
        .map_err(|_| IdentityProfileError::new(IdentityProfileErrorKind::IoFailure))?;
    serde_json::from_slice(&bytes)
        .map_err(|_| IdentityProfileError::new(IdentityProfileErrorKind::MalformedProfile))
}

fn write_new_profile(
    target: &Path,
    wire: &IdentityLocalProfileWire,
    crypto: &IdentityCrypto,
) -> Result<(), IdentityProfileError> {
    let bytes = serde_json::to_vec(wire)
        .map_err(|_| IdentityProfileError::new(IdentityProfileErrorKind::MalformedProfile))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_PROFILE_BYTES {
        return Err(IdentityProfileError::new(
            IdentityProfileErrorKind::MalformedProfile,
        ));
    }
    let random = crypto
        .random_identifier::<16>()
        .map_err(|_| IdentityProfileError::new(IdentityProfileErrorKind::RandomUnavailable))?;
    let mut temporary_name = OsString::from(".profile.");
    temporary_name.push(hex(&random));
    temporary_name.push(".tmp");
    let temporary_path = target
        .parent()
        .ok_or_else(|| IdentityProfileError::new(IdentityProfileErrorKind::InvalidRoot))?
        .join(temporary_name);
    let staged = StagedProfile::create(temporary_path)?;
    if let Err(error) = staged.write(&bytes) {
        staged.abort()?;
        return Err(error);
    }
    staged.commit(target)
}

struct StagedProfile {
    path: PathBuf,
    committed: bool,
    #[cfg(test)]
    fail_cleanup: bool,
}

impl StagedProfile {
    fn create(path: PathBuf) -> Result<Self, IdentityProfileError> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|_| IdentityProfileError::new(IdentityProfileErrorKind::IoFailure))?;
        Ok(Self {
            path,
            committed: false,
            #[cfg(test)]
            fail_cleanup: false,
        })
    }

    fn write(&self, bytes: &[u8]) -> Result<(), IdentityProfileError> {
        let mut file = OpenOptions::new()
            .write(true)
            .open(&self.path)
            .map_err(|_| IdentityProfileError::new(IdentityProfileErrorKind::IoFailure))?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| IdentityProfileError::new(IdentityProfileErrorKind::IoFailure))
    }

    fn commit(mut self, target: &Path) -> Result<(), IdentityProfileError> {
        if let Err(error) = commit_new_file_no_replace(&self.path, target) {
            self.cleanup()?;
            return Err(IdentityProfileError::new(match error {
                AtomicFileErrorKind::TargetExists => IdentityProfileErrorKind::ProfileAlreadyExists,
                AtomicFileErrorKind::RollbackFailed => IdentityProfileErrorKind::RollbackFailed,
                AtomicFileErrorKind::InvalidPath
                | AtomicFileErrorKind::TooLarge
                | AtomicFileErrorKind::IoFailure
                | AtomicFileErrorKind::RandomUnavailable => IdentityProfileErrorKind::IoFailure,
            }));
        }
        self.committed = true;
        Ok(())
    }

    fn abort(mut self) -> Result<(), IdentityProfileError> {
        self.cleanup()
    }

    fn cleanup(&mut self) -> Result<(), IdentityProfileError> {
        #[cfg(test)]
        if self.fail_cleanup {
            return Err(IdentityProfileError::new(
                IdentityProfileErrorKind::RollbackFailed,
            ));
        }
        match fs::remove_file(&self.path) {
            Ok(()) => self.committed = true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => self.committed = true,
            Err(_) => {
                return Err(IdentityProfileError::new(
                    IdentityProfileErrorKind::RollbackFailed,
                ));
            }
        }
        Ok(())
    }
}

impl Drop for StagedProfile {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.cleanup();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityProfileErrorKind {
    InvalidRoot,
    IoFailure,
    MalformedProfile,
    UnsupportedVersion,
    IdentityMismatch,
    ProfileAlreadyExists,
    RandomUnavailable,
    RollbackFailed,
}

pub struct IdentityProfileError {
    kind: IdentityProfileErrorKind,
}

impl IdentityProfileError {
    const fn new(kind: IdentityProfileErrorKind) -> Self {
        Self { kind }
    }

    #[must_use]
    pub const fn kind(&self) -> IdentityProfileErrorKind {
        self.kind
    }
}

impl fmt::Debug for IdentityProfileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IdentityProfileError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for IdentityProfileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "identity profile operation failed: {:?}",
            self.kind
        )
    }
}

impl Error for IdentityProfileError {}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    struct TestRoot(PathBuf);

    impl TestRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "yichen-identity-profile-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(path.join("identities")).expect("identity root");
            fs::create_dir_all(path.join("workspaces")).expect("workspace root");
            Self(path.canonicalize().expect("canonical test root"))
        }

        fn identities(&self) -> PathBuf {
            self.0.join("identities")
        }

        fn workspaces(&self) -> PathBuf {
            self.0.join("workspaces")
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove test root");
        }
    }

    fn person(value: char) -> PersonId {
        PersonId::parse(value.to_string().repeat(64)).expect("person id")
    }

    #[test]
    fn profile_reopens_with_stable_local_bindings() {
        let root = TestRoot::new();
        let service = IdentityProfileService::new();
        let first = service
            .open_or_create(&root.identities(), &root.workspaces(), &person('a'))
            .expect("create profile");
        let reopened = service
            .open_or_create(&root.identities(), &root.workspaces(), &person('a'))
            .expect("reopen profile");

        assert!(first == reopened);
        assert!(first.paths().browser_profile_directory().is_dir());
        assert!(first.paths().layout_directory().is_dir());
        assert!(first.paths().personal_workspace_directory().is_dir());
        let manifest =
            fs::read_to_string(first.paths().identity_directory().join(PROFILE_FILE_NAME))
                .expect("profile manifest");
        assert!(!manifest.contains(&root.0.to_string_lossy().to_string()));
    }

    #[test]
    fn different_people_receive_separate_browser_layout_workspace_and_database_bindings() {
        let root = TestRoot::new();
        let service = IdentityProfileService::new();
        let first = service
            .open_or_create(&root.identities(), &root.workspaces(), &person('a'))
            .expect("first profile");
        let second = service
            .open_or_create(&root.identities(), &root.workspaces(), &person('b'))
            .expect("second profile");

        assert_ne!(
            first.personal_workspace_id(),
            second.personal_workspace_id()
        );
        assert_ne!(
            first.workspace_database_key(),
            second.workspace_database_key()
        );
        assert_ne!(
            first.paths().identity_directory(),
            second.paths().identity_directory()
        );
        assert_ne!(
            first.paths().browser_profile_directory(),
            second.paths().browser_profile_directory()
        );
        assert_ne!(
            first.paths().layout_directory(),
            second.paths().layout_directory()
        );
        assert_ne!(
            first.paths().personal_workspace_directory(),
            second.paths().personal_workspace_directory()
        );
    }

    #[test]
    fn malformed_profile_is_not_silently_replaced() {
        let root = TestRoot::new();
        let identity_directory = root.identities().join("a".repeat(64));
        fs::create_dir_all(&identity_directory).expect("identity directory");
        fs::write(identity_directory.join(PROFILE_FILE_NAME), b"not-json")
            .expect("malformed profile");

        let Err(error) = IdentityProfileService::new().open_or_create(
            &root.identities(),
            &root.workspaces(),
            &person('a'),
        ) else {
            panic!("malformed profile must fail");
        };
        assert_eq!(error.kind(), IdentityProfileErrorKind::MalformedProfile);
        assert_eq!(
            fs::read(identity_directory.join(PROFILE_FILE_NAME)).expect("unchanged profile"),
            b"not-json"
        );
    }

    #[test]
    fn provisioned_profile_rolls_back_only_new_artifacts() {
        let root = TestRoot::new();
        let service = IdentityProfileService::new();
        let person = person('c');
        let provisioned = service
            .open_or_create_provisioned(&root.identities(), &root.workspaces(), &person)
            .expect("provision profile");
        let paths = provisioned.profile().paths().clone();
        assert!(provisioned.created_anything());
        provisioned.rollback().expect("rollback profile");

        assert!(!paths.identity_directory().exists());
        assert!(!paths.personal_workspace_directory().exists());
    }

    #[test]
    fn rolling_back_reopened_profile_preserves_existing_assets() {
        let root = TestRoot::new();
        let service = IdentityProfileService::new();
        let person = person('d');
        let existing = service
            .open_or_create(&root.identities(), &root.workspaces(), &person)
            .expect("existing profile");
        let profile_bytes = fs::read(
            existing
                .paths()
                .identity_directory()
                .join(PROFILE_FILE_NAME),
        )
        .expect("profile bytes");
        let provisioned = service
            .open_or_create_provisioned(&root.identities(), &root.workspaces(), &person)
            .expect("reopen profile");
        assert!(!provisioned.created_anything());
        provisioned.rollback().expect("rollback reopened profile");

        assert_eq!(
            fs::read(
                existing
                    .paths()
                    .identity_directory()
                    .join(PROFILE_FILE_NAME)
            )
            .expect("preserved profile"),
            profile_bytes
        );
        assert!(existing.paths().browser_profile_directory().is_dir());
        assert!(existing.paths().layout_directory().is_dir());
        assert!(existing.paths().personal_workspace_directory().is_dir());
    }

    #[test]
    fn existing_file_cannot_masquerade_as_a_profile_directory() {
        let root = TestRoot::new();
        let service = IdentityProfileService::new();
        let person = person('e');
        let existing = service
            .open_or_create(&root.identities(), &root.workspaces(), &person)
            .expect("existing profile");
        let browser_path = existing.paths().browser_profile_directory().to_path_buf();
        fs::remove_dir(&browser_path).expect("remove browser directory");
        fs::write(&browser_path, b"existing-user-file").expect("replacement file");

        let Err(error) =
            service.open_or_create_provisioned(&root.identities(), &root.workspaces(), &person)
        else {
            panic!("regular file must not satisfy a profile directory");
        };
        assert_eq!(error.kind(), IdentityProfileErrorKind::InvalidRoot);
        assert_eq!(
            fs::read(&browser_path).expect("preserved existing file"),
            b"existing-user-file"
        );
        assert!(
            existing
                .paths()
                .identity_directory()
                .join(PROFILE_FILE_NAME)
                .is_file()
        );
    }

    #[test]
    fn staged_profile_reports_plaintext_temp_cleanup_failure() {
        let root = TestRoot::new();
        let temporary = root.identities().join(".profile.cleanup.tmp");
        let target = root.identities().join(PROFILE_FILE_NAME);
        fs::write(&target, b"existing-profile").expect("existing target");
        let mut staged = StagedProfile::create(temporary.clone()).expect("staged profile");
        staged
            .write(b"plaintext-workspace-database-key")
            .expect("write staged profile");
        staged.fail_cleanup = true;

        let Err(error) = staged.commit(&target) else {
            panic!("cleanup failure must override target conflict");
        };
        assert_eq!(error.kind(), IdentityProfileErrorKind::RollbackFailed);
        assert_eq!(
            fs::read(&temporary).expect("diagnostic staged plaintext"),
            b"plaintext-workspace-database-key"
        );
        assert_eq!(
            fs::read(&target).expect("preserved target"),
            b"existing-profile"
        );
        fs::remove_file(temporary).expect("test cleanup");
    }

    #[test]
    fn staged_profile_never_replaces_or_removes_a_racing_target() {
        let root = TestRoot::new();
        let temporary = root.identities().join(".profile.race.tmp");
        let target = root.identities().join(PROFILE_FILE_NAME);
        let staged = StagedProfile::create(temporary.clone()).expect("staged profile");
        staged
            .write(b"new-workspace-database-key")
            .expect("write staged profile");
        fs::write(&target, b"competing-profile").expect("racing target");

        let Err(error) = staged.commit(&target) else {
            panic!("racing target must reject profile commit");
        };
        assert_eq!(error.kind(), IdentityProfileErrorKind::ProfileAlreadyExists);
        assert_eq!(
            fs::read(&target).expect("preserved racing target"),
            b"competing-profile"
        );
        assert!(!temporary.exists());
    }

    #[test]
    fn same_root_sibling_link_is_rejected_without_touching_its_target() {
        let root = TestRoot::new();
        let target = root.identities().join("sibling-target");
        fs::create_dir(&target).expect("sibling target");
        fs::write(target.join("owned.txt"), b"preserve-me").expect("target marker");
        let link = root.identities().join("f".repeat(64));
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(&target, &link).is_ok();
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&target, &link).is_ok();
        #[cfg(not(any(windows, unix)))]
        let linked = false;
        if !linked {
            return;
        }

        let Err(error) = IdentityProfileService::new().open_or_create_provisioned(
            &root.identities(),
            &root.workspaces(),
            &person('f'),
        ) else {
            panic!("same-root sibling link must be rejected");
        };
        assert_eq!(error.kind(), IdentityProfileErrorKind::InvalidRoot);
        assert_eq!(
            fs::read(target.join("owned.txt")).expect("preserved target marker"),
            b"preserve-me"
        );
        assert!(!target.join(PROFILE_FILE_NAME).exists());
        #[cfg(windows)]
        fs::remove_dir(&link).expect("remove test link");
        #[cfg(unix)]
        fs::remove_file(&link).expect("remove test link");
    }
}
