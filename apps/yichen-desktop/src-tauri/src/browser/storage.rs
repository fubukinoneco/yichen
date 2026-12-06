use std::path::{Path, PathBuf};

use super::BrowserContext;

#[derive(Clone)]
pub(crate) struct BrowserDirectory {
    path: PathBuf,
    #[cfg(windows)]
    _directory: yichen_file_native::NativeDirectory,
}

#[cfg(all(test, windows))]
mod tests {
    use std::fs;

    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let nonce = crate::ipc::random_hex(12).expect("fixture nonce");
            let path = std::env::temp_dir().join(format!("yichen-browser-storage-{nonce}"));
            fs::create_dir(&path).expect("fixture");
            Self(path)
        }

        fn owner(&self, digit: char) -> BrowserContext {
            let person_id = digit.to_string().repeat(64);
            let directory = self.0.join(&person_id);
            fs::create_dir(&directory).expect("identity fixture");
            BrowserContext {
                person_id,
                device_id: "fixture-device".to_owned(),
                identity_directory: fs::canonicalize(directory).expect("identity path"),
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove owned fixture");
        }
    }

    #[test]
    fn browser_leaves_are_lazy_stable_and_never_use_legacy_paths() {
        let root = Fixture::new();
        let owner = root.owner('a');
        for old in ["browser-profile", "browser-service"] {
            fs::write(owner.identity_directory.join(old), b"must remain untouched")
                .expect("block old browser path");
        }

        let profile_path = owner.identity_directory.join("browser-module-v2/profile");
        assert!(!profile_path.exists());
        let service = open_service_storage(&owner).expect("service storage");
        assert!(!profile_path.exists());
        let service_path = service.path().to_path_buf();
        assert_eq!(
            service_path,
            owner
                .identity_directory
                .join("browser-module-v2/browser-service")
        );
        fs::write(service.path().join("service-fixture"), b"same store").expect("service fixture");
        drop(service);

        let first_profile = open_profile(&owner).expect("new profile");
        assert_eq!(first_profile.path(), profile_path);
        fs::write(
            first_profile.path().join("profile-fixture"),
            b"same profile",
        )
        .expect("profile fixture");
        drop(first_profile);
        assert_eq!(
            fs::read(
                open_profile(&owner)
                    .expect("reopen profile")
                    .path()
                    .join("profile-fixture")
            )
            .unwrap(),
            b"same profile",
        );
        assert_eq!(
            fs::read(
                open_service_storage(&owner)
                    .expect("reopen service")
                    .path()
                    .join("service-fixture")
            )
            .unwrap(),
            b"same store",
        );
        for old in ["browser-profile", "browser-service"] {
            assert_eq!(
                fs::read(owner.identity_directory.join(old)).expect("unchanged legacy path"),
                b"must remain untouched",
            );
        }
    }

    #[test]
    fn browser_service_owner_markers_survive_recovery_but_cannot_cross_identities() {
        let original_root = Fixture::new();
        let owner = original_root.owner('a');
        let service = open_service_storage(&owner).expect("owned service");
        let module = service.path().parent().expect("module root");
        let restored_root = Fixture::new();
        let restored_owner = restored_root.owner('a');
        let other_owner = restored_root.owner('b');
        for target in [&restored_owner, &other_owner] {
            let target_module = target.identity_directory.join("browser-module-v2");
            fs::create_dir_all(target_module.join("browser-service")).expect("restored directory");
            fs::copy(
                module.join("browser-owner-v1.json"),
                target_module.join("browser-owner-v1.json"),
            )
            .expect("restore module marker");
            fs::copy(
                service.path().join("browser-owner-v1.json"),
                target_module.join("browser-service/browser-owner-v1.json"),
            )
            .expect("restore service marker");
        }
        assert!(open_service_storage(&restored_owner).is_ok());
        assert_eq!(
            open_service_storage(&other_owner)
                .err()
                .expect("wrong owner rejected")
                .code,
            "browser.storage_owner_invalid"
        );
    }

    #[test]
    fn browser_profile_replacement_cannot_reuse_the_original_native_proof() {
        let root = Fixture::new();
        let owner = root.owner('a');
        let first = open_profile(&owner).expect("owned profile");
        let profile = first.path().to_path_buf();
        let displaced = profile.with_file_name("test-displaced-profile");
        drop(first);
        fs::rename(&profile, &displaced).expect("displace test profile");
        fs::create_dir(&profile).expect("replacement directory");
        fs::copy(
            displaced.join("browser-owner-v1.json"),
            profile.join("browser-owner-v1.json"),
        )
        .expect("copied marker");
        assert_eq!(
            open_profile(&owner)
                .err()
                .expect("replaced profile rejected")
                .code,
            "browser.storage_owner_invalid"
        );
        assert!(open_service_storage(&owner).is_ok());
    }

    #[test]
    fn live_profile_binding_rejects_other_udfs_and_named_profiles() {
        let fixture = Fixture::new();
        let owner = fixture.owner('a');
        let other = fixture.owner('b');
        let profile = open_profile(&owner).expect("owned browser UDF");
        let ordinary = profile.path().join("EBWebView").join("Default");
        fs::create_dir_all(&ordinary).expect("ordinary engine profile fixture");
        assert!(profile.require_live_profile(profile.path(), &ordinary).is_ok());
        let loader = profile.webview_loader_path().expect("ordinary SDK path");
        assert!(matches!(loader.components().next(), Some(std::path::Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_))));
        assert!(profile.require_live_profile(&loader, &loader.join("EBWebView/Default")).is_ok());
        let wrong_udf = other.identity_directory.join("browser-module-v2/profile");
        let wrong_profile = ordinary.with_file_name("Profile 1");
        for (udf, directory) in [(wrong_udf.as_path(), ordinary.as_path()), (profile.path(), wrong_profile.as_path())] {
            assert_eq!(profile.require_live_profile(udf, directory).unwrap_err().code, "browser.profile_binding_mismatch");
        }
        assert!(!wrong_udf.exists(), "the attestor does not create or adopt an override");
    }

    #[test]
    fn browser_refuses_unowned_directory_or_junction_instead_of_adopting_it() {
        let root = Fixture::new();
        let owner = root.owner('a');
        let module = owner.identity_directory.join("browser-module-v2");
        fs::create_dir(&module).expect("unowned directory");
        assert_eq!(
            open_profile(&owner)
                .err()
                .expect("unowned directory rejected")
                .code,
            "browser.storage_owner_invalid"
        );
        assert_eq!(fs::read_dir(&module).unwrap().count(), 0);
        fs::remove_dir(&module).expect("remove empty fixture");
        let outside = root.0.join("unrelated-fixture");
        fs::create_dir(&outside).expect("unrelated directory");
        let junction = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(root.0.join(&owner.person_id).join("browser-module-v2"))
            .arg(&outside)
            .output()
            .expect("junction fixture");
        assert!(junction.status.success(), "{junction:?}");
        assert_eq!(
            open_profile(&owner).err().expect("junction rejected").code,
            "browser.storage_path_unsafe"
        );
        assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
        fs::remove_dir(module).expect("remove fixture junction without following it");
    }
}

impl BrowserDirectory {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn webview_loader_path(&self) -> Result<PathBuf, BrowserStorageError> {
        #[cfg(windows)]
        return native::webview_loader_path(self);
        #[cfg(not(windows))]
        Err(BrowserStorageError::new("browser.storage_platform_unsupported"))
    }

    #[cfg(windows)]
    pub(crate) fn require_live_profile(
        &self,
        user_data_folder: &Path,
        profile_directory: &Path,
    ) -> Result<(), BrowserStorageError> {
        native::require_live_profile(self, user_data_folder, profile_directory)
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct BrowserStorageError {
    pub(crate) code: &'static str,
    pub(crate) native_code: Option<&'static str>,
    pub(crate) raw_os_error: Option<i32>,
}

impl BrowserStorageError {
    const fn new(code: &'static str) -> Self {
        Self {
            code,
            native_code: None,
            raw_os_error: None,
        }
    }
}

pub(crate) fn open_profile(
    owner: &BrowserContext,
) -> Result<BrowserDirectory, BrowserStorageError> {
    #[cfg(windows)]
    return native::open_leaf(owner, native::BrowserDirectoryRole::Profile);
    #[cfg(not(windows))]
    {
        let _ = owner;
        Err(BrowserStorageError::new(
            "browser.storage_platform_unsupported",
        ))
    }
}

pub(crate) fn open_service_storage(
    owner: &BrowserContext,
) -> Result<BrowserDirectory, BrowserStorageError> {
    #[cfg(windows)]
    return native::open_leaf(owner, native::BrowserDirectoryRole::Service);
    #[cfg(not(windows))]
    {
        let _ = owner;
        Err(BrowserStorageError::new(
            "browser.storage_platform_unsupported",
        ))
    }
}

#[cfg(windows)]
mod native {
    use std::ffi::OsStr;
    use std::fs;
    use std::path::{Component, Components, Prefix};
    use std::sync::Mutex;

    use serde::{Deserialize, Serialize};
    use yichen_file_native::{NativeDirectory, NativeError, ObjectSnapshot};

    use super::*;
    use crate::ipc;

    const OWNER_MARKER_NAME: &str = "browser-owner-v1.json";
    const OWNER_MARKER_MAX_BYTES: u32 = 512;
    const OWNER_MARKER_SCHEMA_VERSION: u16 = 1;
    static PROVISION: Mutex<()> = Mutex::new(());

    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub(super) enum BrowserDirectoryRole {
        Module,
        Profile,
        Service,
    }

    impl BrowserDirectoryRole {
        const fn name(self) -> &'static str {
            match self {
                Self::Module => "browser-module-v2",
                Self::Profile => "profile",
                Self::Service => "browser-service",
            }
        }

        const fn stage_name(self) -> &'static str {
            match self {
                Self::Module => "module",
                Self::Profile => "profile",
                Self::Service => "service",
            }
        }
    }

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct BrowserDirectoryOwnerMarker {
        schema_version: u16,
        person_id: String,
        role: BrowserDirectoryRole,
        #[serde(skip_serializing_if = "Option::is_none")]
        native_directory: Option<BrowserNativeDirectoryIdentity>,
    }

    #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct BrowserNativeDirectoryIdentity {
        volume: u64,
        file_id: [u8; 16],
        creation_time: i64,
    }

    impl BrowserDirectoryOwnerMarker {
        fn for_directory(
            person_id: &str,
            role: BrowserDirectoryRole,
            snapshot: ObjectSnapshot,
        ) -> Result<Self, BrowserStorageError> {
            let native_directory = if role == BrowserDirectoryRole::Profile {
                let (volume, file_id) = snapshot
                    .identity
                    .id128_parts()
                    .filter(|(volume, file_id)| *volume != 0 && *file_id != [0; 16])
                    .ok_or_else(|| {
                        BrowserStorageError::new("browser.storage_identity_unavailable")
                    })?;
                if snapshot.creation_time <= 0 {
                    return Err(BrowserStorageError::new(
                        "browser.storage_identity_unavailable",
                    ));
                }
                Some(BrowserNativeDirectoryIdentity {
                    volume,
                    file_id,
                    creation_time: snapshot.creation_time,
                })
            } else {
                None
            };
            Ok(Self {
                schema_version: OWNER_MARKER_SCHEMA_VERSION,
                person_id: person_id.to_owned(),
                role,
                native_directory,
            })
        }
    }

    impl From<NativeError> for BrowserStorageError {
        fn from(error: NativeError) -> Self {
            let (code, native_code) = match error {
                NativeError::InvalidName => ("browser.storage_path_unsafe", "invalid_name"),
                NativeError::UnsafeObject => ("browser.storage_path_unsafe", "unsafe_object"),
                NativeError::VersionConflict => ("browser.storage_path_unsafe", "version_conflict"),
                NativeError::Unavailable => ("browser.storage_unavailable", "unavailable"),
                NativeError::SourceUnsupported => {
                    ("browser.storage_unavailable", "source_unsupported")
                }
                NativeError::SourceUnavailable => {
                    ("browser.storage_unavailable", "source_unavailable")
                }
                NativeError::Conflict => ("browser.storage_unavailable", "conflict"),
                NativeError::NotFound => ("browser.storage_unavailable", "not_found"),
                NativeError::AccessDenied => ("browser.storage_unavailable", "access_denied"),
                NativeError::EffectUncertain => ("browser.storage_unavailable", "effect_uncertain"),
                NativeError::UnsupportedIdentityProfile => (
                    "browser.storage_unavailable",
                    "unsupported_identity_profile",
                ),
                NativeError::LimitExceeded => ("browser.storage_unavailable", "limit_exceeded"),
            };
            Self {
                code,
                native_code: Some(native_code),
                raw_os_error: None,
            }
        }
    }

    pub(super) fn open_leaf(
        owner: &BrowserContext,
        role: BrowserDirectoryRole,
    ) -> Result<BrowserDirectory, BrowserStorageError> {
        let identity_path = &owner.identity_directory;
        if identity_path.file_name() != Some(OsStr::new(&owner.person_id)) {
            return Err(BrowserStorageError::new("browser.storage_path_unsafe"));
        }
        let identity = NativeDirectory::open_trusted(identity_path)?;
        require_canonical_path(identity_path)?;
        let _provision = PROVISION
            .lock()
            .map_err(|_| BrowserStorageError::new("browser.storage_unavailable"))?;
        let module_path = identity_path.join(BrowserDirectoryRole::Module.name());
        let module = open_owned_child(
            &identity,
            &module_path,
            &owner.person_id,
            BrowserDirectoryRole::Module,
        )?;
        let path = module_path.join(role.name());
        let directory = open_owned_child(&module, &path, &owner.person_id, role)?;
        Ok(BrowserDirectory {
            path,
            _directory: directory,
        })
    }

    fn open_owned_child(
        parent: &NativeDirectory,
        path: &Path,
        person_id: &str,
        role: BrowserDirectoryRole,
    ) -> Result<NativeDirectory, BrowserStorageError> {
        let name = OsStr::new(role.name());
        let directory = match parent.open_directory(name) {
            Ok(existing) => existing,
            Err(NativeError::NotFound) => publish_owned_child(parent, person_id, role)?,
            Err(error) => return Err(error.into()),
        };
        require_canonical_path(path)?;
        validate_owner_marker(&directory, person_id, role)?;
        Ok(directory)
    }

    fn publish_owned_child(
        parent: &NativeDirectory,
        person_id: &str,
        role: BrowserDirectoryRole,
    ) -> Result<NativeDirectory, BrowserStorageError> {
        // Publish only a directory that already contains its owner proof. An
        // interrupted write leaves an unpublished stage, not an adoptable leaf.
        let nonce = ipc::random_hex(12).map_err(BrowserStorageError::new)?;
        let stage_name = format!(".browser-{}-init-{nonce}", role.stage_name());
        let stage = parent.create_directory(&stage_name)?;
        let marker =
            BrowserDirectoryOwnerMarker::for_directory(person_id, role, stage.snapshot()?)?;
        let bytes = serde_json::to_vec(&marker)
            .map_err(|_| BrowserStorageError::new("browser.storage_owner_invalid"))?;
        stage
            .create_file(OWNER_MARKER_NAME)?
            .write_range(0, &bytes)?;
        let before = stage.snapshot()?;
        drop(stage);
        let published =
            parent.rename_child_directory(OsStr::new(&stage_name), before, role.name())?;
        let directory = parent.open_directory(OsStr::new(role.name()))?;
        let actual = directory.snapshot()?;
        if actual.identity != published.identity || actual.creation_time != published.creation_time
        {
            return Err(NativeError::VersionConflict.into());
        }
        Ok(directory)
    }

    fn validate_owner_marker(
        directory: &NativeDirectory,
        person_id: &str,
        role: BrowserDirectoryRole,
    ) -> Result<(), BrowserStorageError> {
        let invalid = || BrowserStorageError::new("browser.storage_owner_invalid");
        let mut marker_file = directory
            .open_file(OsStr::new(OWNER_MARKER_NAME), false)
            .map_err(|error| {
                if error == NativeError::NotFound {
                    invalid()
                } else {
                    error.into()
                }
            })?;
        let snapshot = marker_file.snapshot()?;
        let length = u32::try_from(snapshot.length)
            .ok()
            .filter(|length| (1..=OWNER_MARKER_MAX_BYTES).contains(length))
            .ok_or_else(invalid)?;
        let bytes = marker_file.read_range(snapshot, 0, length)?;
        let observed =
            serde_json::from_slice::<BrowserDirectoryOwnerMarker>(&bytes).map_err(|_| invalid())?;
        let expected =
            BrowserDirectoryOwnerMarker::for_directory(person_id, role, directory.snapshot()?)?;
        if observed != expected {
            return Err(invalid());
        }
        Ok(())
    }

    fn require_canonical_path(path: &Path) -> Result<(), BrowserStorageError> {
        let actual = fs::canonicalize(path).map_err(|error| BrowserStorageError {
            raw_os_error: error.raw_os_error(),
            ..BrowserStorageError::new("browser.storage_unavailable")
        })?;
        if actual != path {
            return Err(BrowserStorageError::new("browser.storage_path_unsafe"));
        }
        Ok(())
    }

    pub(super) fn require_live_profile(
        profile: &BrowserDirectory,
        user_data_folder: &Path,
        profile_directory: &Path,
    ) -> Result<(), BrowserStorageError> {
        let mismatch = || BrowserStorageError::new("browser.profile_binding_mismatch");
        // The browser requests the runtime's ordinary unnamed profile, not
        // a caller-selected named profile. Never open an alternate UDF path.
        let expected_profile = profile.path().join("EBWebView").join("Default");
        if !same_local_absolute_path(profile.path(), user_data_folder)
            || !same_local_absolute_path(&expected_profile, profile_directory)
        {
            return Err(mismatch());
        }
        let observed_udf = NativeDirectory::open_trusted(user_data_folder)?.snapshot()?;
        let expected_udf = profile._directory.snapshot()?;
        let expected_profile = profile
            ._directory
            .open_directory(OsStr::new("EBWebView"))?
            .open_directory(OsStr::new("Default"))?
            .snapshot()?;
        let observed_profile = NativeDirectory::open_trusted(profile_directory)?.snapshot()?;
        if observed_udf.identity != expected_udf.identity
            || observed_udf.creation_time != expected_udf.creation_time
            || observed_profile.identity != expected_profile.identity
            || observed_profile.creation_time != expected_profile.creation_time
        {
            return Err(mismatch());
        }
        Ok(())
    }

    pub(super) fn webview_loader_path(profile: &BrowserDirectory) -> Result<PathBuf, BrowserStorageError> {
        let unsupported = || BrowserStorageError::new("browser.profile_loader_path_unsupported");
        let (drive, parts) = local_absolute_components(profile.path()).ok_or_else(unsupported)?;
        let mut ordinary = PathBuf::from(format!("{}:\\", char::from(drive)));
        for part in parts {
            let Component::Normal(name) = part else { return Err(unsupported()); };
            let name = name.to_str().ok_or_else(unsupported)?;
            // A verbatim NTFS path can express names ordinary Win32 APIs
            // normalize. In that case there is no safe SDK spelling here.
            yichen_file_native::validate_new_name(name).map_err(|_| unsupported())?;
            ordinary.push(name);
        }
        let resolved = fs::canonicalize(&ordinary).map_err(|error| BrowserStorageError {
            raw_os_error: error.raw_os_error(),
            ..unsupported()
        })?;
        if resolved != profile.path() {
            return Err(unsupported());
        }
        let observed = NativeDirectory::open_trusted(&ordinary)?.snapshot()?;
        let expected = profile._directory.snapshot()?;
        if observed.identity != expected.identity || observed.creation_time != expected.creation_time {
            return Err(unsupported());
        }
        Ok(ordinary)
    }

    fn local_absolute_components(path: &Path) -> Option<(u8, Components<'_>)> {
        let mut parts = path.components();
        let Component::Prefix(prefix) = parts.next()? else { return None; };
        let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
            return None;
        };
        (parts.next() == Some(Component::RootDir)).then_some((drive.to_ascii_uppercase(), parts))
    }

    fn same_local_absolute_path(expected: &Path, observed: &Path) -> bool {
        let Some((expected_drive, mut expected)) = local_absolute_components(expected) else {
            return false;
        };
        let Some((observed_drive, mut observed)) = local_absolute_components(observed) else {
            return false;
        };
        if expected_drive != observed_drive {
            return false;
        }
        loop {
            match (expected.next(), observed.next()) {
                (Some(Component::Normal(left)), Some(Component::Normal(right)))
                    if left.eq_ignore_ascii_case(right) => {}
                (None, None) => return true,
                _ => return false,
            }
        }
    }
}
