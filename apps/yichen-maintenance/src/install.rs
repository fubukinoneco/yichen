use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::MaintenanceResult;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreshInstallRequest {
    pub source_root: PathBuf,
    pub target_root: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FreshInstallReceipt {
    pub schema_version: u32,
    pub status: String,
    pub build_id: String,
    pub version: String,
    pub target_root: PathBuf,
    pub manifest_sha256: String,
    pub program_file_count: u64,
    pub data_created: bool,
    pub application_started: bool,
    pub overwrote_existing: bool,
}

/// Publishes a sealed program tree only to a new local installation root.
/// Existing installations and all data ownership stay with maintenance/startup.
pub fn install_fresh(request: &FreshInstallRequest) -> MaintenanceResult<FreshInstallReceipt> {
    #[cfg(windows)]
    { windows::install(request) }
    #[cfg(not(windows))]
    { let _ = request; Err("installer.platform_not_supported".into()) }
}

pub(crate) fn install_fresh_archive(target: &std::path::Path, staging: &std::path::Path,
    observed: bool, open: impl FnOnce() -> MaintenanceResult<crate::managed::archive::VerifiedProgramArchive>)
    -> MaintenanceResult<FreshInstallReceipt> {
    #[cfg(windows)]
    { windows::install_archive(target, staging, observed, open) }
    #[cfg(not(windows))]
    { let _ = (target, staging, observed, open); Err("installer.platform_not_supported".into()) }
}

pub(crate) fn local_windows_absolute_path(path: &std::path::Path) -> MaintenanceResult<()> {
    #[cfg(windows)]
    { windows::local_absolute_path(path) }
    #[cfg(not(windows))]
    { let _ = path; Err("installer.platform_not_supported".into()) }
}

#[cfg(all(test, windows))]
pub(crate) use windows::copy_private_program_fixture;

#[cfg(windows)]
mod windows {
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::{ErrorKind, Write};
    use std::path::{Component, Path, PathBuf, Prefix};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use yichen_file_native::{
        LogicalDrive, NativeDirectory, NativeError, NativePrivateControlSecurity, NativePrivateDirectory,
        WindowsCapacityNamespace, resolve_logical_drive, validate_new_name,
    };

    use super::{FreshInstallReceipt, FreshInstallRequest};
    use crate::{MaintenanceResult, managed::archive::VerifiedProgramArchive,
        manifest::{PortableRelease, RELEASE_MANIFEST, fast_program, sha256_file}, tree};
    use crate::installer_upgrade::progress;

    static STAGE_NONCE: AtomicU64 = AtomicU64::new(0);

    pub(super) fn local_absolute_path(path: &Path) -> MaintenanceResult<()> {
        if !path.is_absolute() || path.file_name().is_none() {
            return Err("installer.path_invalid".into());
        }
        let mut components = path.components();
        if !matches!(components.next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            || components.next() != Some(Component::RootDir)
        {
            return Err("installer.local_path_required".into());
        }
        for component in components {
            let Component::Normal(name) = component else {
                return Err("installer.path_invalid".into());
            };
            validate_new_name(name.to_str().ok_or("installer.path_invalid")?)
                .map_err(|_| "installer.path_invalid")?;
        }
        let drive = LogicalDrive::from_path(path).ok_or("installer.local_path_required")?;
        let source = resolve_logical_drive(drive).map_err(|_| "installer.local_drive_unavailable")?;
        if source.network { return Err("installer.local_path_required".into()); }
        Ok(())
    }

    fn absent_target(path: &Path) -> MaintenanceResult<()> {
        match fs::symlink_metadata(path) {
            Ok(_) => Err("installer.target_exists".into()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(_) => Err("installer.target_unavailable".into()),
        }
    }

    fn reject_data_target(path: &Path) -> MaintenanceResult<()> {
        if path.components().any(|component| matches!(component, Component::Normal(name)
            if name.to_string_lossy().eq_ignore_ascii_case("data")
                || tree::is_resource_data_name(&name.to_string_lossy())))
        {
            return Err("installer.data_target_not_allowed".into());
        }
        Ok(())
    }

    fn no_source_data(root: &Path) -> MaintenanceResult<()> {
        for entry in fs::read_dir(root).map_err(|_| "installer.source_data_unavailable")? {
            if entry.map_err(|_| "installer.source_data_unavailable")?.file_name()
                .to_string_lossy().eq_ignore_ascii_case("data")
            {
                return Err("installer.source_data_not_allowed".into());
            }
        }
        Ok(())
    }

    pub(super) fn canonical_install_parent(parent: &Path) -> MaintenanceResult<PathBuf> {
        tree::canonical_container(parent)
    }

    pub(super) fn require_install_space(inventory: &tree::TreeInventory, available: u64) -> MaintenanceResult<()> {
        let bytes = inventory.files.iter().try_fold(0u64, |sum, entry|
            sum.checked_add(entry.size_bytes).ok_or("installer.space_budget_overflow"))?;
        require_install_bytes(bytes, available)
    }

    fn require_install_bytes(bytes: u64, available: u64) -> MaintenanceResult<()> {
        let required = bytes.checked_add(64 * 1024 * 1024).ok_or("installer.space_budget_overflow")?;
        if available < required { return Err("installer.insufficient_target_space".into()); }
        Ok(())
    }

    fn native_failure(stage: &str, error: NativeError) -> String {
        format!("installer.{stage}:{error}")
    }

    struct Destination {
        target: PathBuf,
        parent: PathBuf,
        owner: NativeDirectory,
        target_name: String,
    }

    struct Stage {
        name: String,
        path: PathBuf,
        owner: NativePrivateDirectory,
    }

    impl Destination {
        fn open(target: &Path) -> MaintenanceResult<Self> {
            local_absolute_path(target)?;
            absent_target(target)?;
            reject_data_target(target)?;
            let parent = canonical_install_parent(target.parent().ok_or("installer.path_invalid")?)?;
            let target_name = target.file_name().and_then(|name| name.to_str())
                .ok_or("installer.path_invalid")?.to_owned();
            let target = parent.join(&target_name);
            reject_data_target(&target)?;
            absent_target(&target)?;
            let owner = NativeDirectory::open_trusted(&parent)
                .map_err(|error| native_failure("parent_unsafe", error))?;
            Ok(Self { target, parent, owner, target_name })
        }

        fn exclude_source_ancestor(&self, source: &NativeDirectory) -> MaintenanceResult<()> {
            let source_identity = source.snapshot().map_err(|error| native_failure("source_unsafe", error))?.identity;
            // A common ancestor is normal for LocalAppData/Temp extraction,
            // but the destination must not be a descendant of the source.
            for ancestor in self.parent.ancestors() {
                let directory = NativeDirectory::open_trusted(ancestor)
                    .map_err(|error| native_failure("parent_unsafe", error))?;
                if directory.snapshot().map_err(|error| native_failure("parent_unsafe", error))?.identity == source_identity {
                    return Err("installer.roots_overlap".into());
                }
            }
            Ok(())
        }

        fn available_space(&self) -> MaintenanceResult<u64> {
            let space = self.owner.available_to_caller_space().map_err(|_| "installer.target_space_unproved")?;
            if !matches!(&space.namespace, WindowsCapacityNamespace::LocalVolume { .. }) {
                return Err("installer.local_path_required".into());
            }
            let available = space.available_to_caller;
            #[cfg(test)]
            let available = super::AVAILABLE_SPACE.with(|value| value.get()).unwrap_or(available);
            Ok(available)
        }

        fn create_stage(&self) -> MaintenanceResult<Stage> {
            absent_target(&self.target)?;
            let nanos = SystemTime::now().duration_since(UNIX_EPOCH)
                .map_err(|_| "installer.clock_unavailable")?.as_nanos();
            let name = format!(".yichen-install-stage-{}-{nanos:x}-{:x}", std::process::id(),
                STAGE_NONCE.fetch_add(1, Ordering::Relaxed));
            let owner = self.owner.create_private_directory(&name)
                .map_err(|error| native_failure("staging_create_failed", error))?;
            if owner.control_security().map_err(|error| native_failure("staging_security_failed", error))?
                != NativePrivateControlSecurity::LocalOwnerOnly {
                return Err("installer.private_staging_required".into());
            }
            let path = self.parent.join(&name);
            Ok(Stage { name, path, owner })
        }

        fn publish(&self, stage: Stage) -> MaintenanceResult<NativePrivateDirectory> {
            progress::range(85, 87);
            progress::stage("replacing_program");
            let staged = stage.owner.snapshot().map_err(|error| native_failure("staging_changed", error))?;
            // The stage capability denied DELETE while materializing and checking the
            // tree. Publication reopens that exact identity through the pinned parent.
            drop(stage.owner);
            #[cfg(test)]
            super::run_before_activation();
            absent_target(&self.target)?;
            self.owner.rename_child_directory(std::ffi::OsStr::new(&stage.name), staged, &self.target_name)
                .map_err(|error| {
                    if fs::symlink_metadata(&self.target).is_ok() && error != NativeError::EffectUncertain {
                        "installer.target_exists".into()
                    } else { native_failure("activation_failed", error) }
                })?;
            let installed = self.owner.open_private_directory(std::ffi::OsStr::new(&self.target_name), staged.identity)
                .map_err(|error| native_failure("activation_readback_failed", error))?;
            if installed.control_security().map_err(|error| native_failure("activation_security_failed", error))?
                != NativePrivateControlSecurity::LocalOwnerOnly {
                return Err("installer.activation_security_failed".into());
            }
            Ok(installed)
        }

        fn receipt(&self, release: &PortableRelease) -> MaintenanceResult<FreshInstallReceipt> {
            Ok(FreshInstallReceipt {
                schema_version: 1, status: "installed".into(),
                build_id: release.build_id.clone().ok_or("installer.sealed_release_required")?,
                version: release.version.clone(), target_root: self.target.clone(),
                manifest_sha256: release.manifest_sha256().ok_or("installer.sealed_release_required")?.into(),
                program_file_count: release.program_files.len() as u64,
                data_created: false, application_started: false, overwrote_existing: false,
            })
        }
    }

    fn copy_private_program(source: &Path, stage: &Path, stage_owner: &NativePrivateDirectory,
        inventory: &tree::TreeInventory) -> MaintenanceResult<()> {
        let mut directories = inventory.directories.iter().map(PathBuf::from).collect::<Vec<_>>();
        directories.sort_by_key(|path| path.components().count());
        let mut private = BTreeMap::new();
        for relative in directories {
            let parent = NativeDirectory::open_trusted(&stage.join(relative.parent()
                .ok_or("installer.copy_member_invalid")?))
                .map_err(|error| native_failure("copy_parent_unsafe", error))?;
            let directory = parent.create_private_directory(relative.file_name().and_then(|name| name.to_str())
                .ok_or("installer.copy_member_invalid")?)
                .map_err(|error| native_failure("copy_directory_failed", error))?;
            if directory.control_security().map_err(|error| native_failure("copy_security_failed", error))?
                != NativePrivateControlSecurity::LocalOwnerOnly
            {
                return Err("installer.private_staging_required".into());
            }
            private.insert(relative, directory);
        }
        let size = inventory.files.iter().try_fold(0u64, |sum, entry| sum.checked_add(entry.size_bytes));
        if let Some(size) = size { progress::work(inventory.files.len() as u64, size); }
        for member in &inventory.files {
            let relative = Path::new(&member.path);
            let parent = relative.parent().ok_or("installer.copy_member_invalid")?;
            #[cfg(test)]
            let source_started = progress::profile::stamp();
            let source_parent = NativeDirectory::open_trusted(&source.join(parent))
                .map_err(|error| native_failure("copy_source_unsafe", error))?;
            let name = relative.file_name().ok_or("installer.copy_member_invalid")?;
            let mut input = source_parent.open_file(name, false)
                .map_err(|error| native_failure("copy_source_unavailable", error))?;
            let original = input.snapshot().map_err(|error| native_failure("copy_source_changed", error))?;
            if original.directory || original.length != member.size_bytes {
                return Err("installer.copy_source_changed".into());
            }
            #[cfg(test)]
            progress::profile::span("fresh_source_open_snapshot", source_started);
            let output_parent = if parent.as_os_str().is_empty() { stage_owner }
                else { private.get(parent).ok_or("installer.copy_parent_missing")? };
            #[cfg(test)]
            let create_started = progress::profile::stamp();
            let mut output = output_parent.create_private_staging(name.to_str()
                .ok_or("installer.copy_member_invalid")?, original.length.max(1))
                .map_err(|error| native_failure("copy_file_create_failed", error))?;
            #[cfg(test)]
            progress::profile::span("fresh_file_create", create_started);
            let mut offset = 0;
            while offset < original.length {
                let count = (original.length - offset).min(1_048_576) as u32;
                let bytes = input.read_range(original, offset, count)
                    .map_err(|error| native_failure("copy_source_changed", error))?;
                output.write_all(&bytes).map_err(|_| "installer.copy_write_failed")?;
                offset += u64::from(count);
                progress::advance(0, u64::from(count));
            }
            #[cfg(test)]
            let sync_started = progress::profile::stamp();
            output.sync().map_err(|error| native_failure("copy_sync_failed", error))?;
            #[cfg(test)]
            progress::profile::span("fresh_file_sync", sync_started);
            if input.snapshot().map_err(|error| native_failure("copy_source_changed", error))? != original
                || output.snapshot().map_err(|error| native_failure("copy_target_changed", error))?.length != original.length
            {
                return Err("installer.copy_changed".into());
            }
            #[cfg(test)]
            if super::FAIL_COPY.with(|flag| flag.replace(false)) {
                return Err("installer.copy_failed:injected_test_failure".into());
            }
            progress::advance(1, 0);
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn copy_private_program_fixture(source: &Path, stage: &Path, stage_owner: &NativePrivateDirectory,
        inventory: &tree::TreeInventory) -> MaintenanceResult<()> {
        copy_private_program(source, stage, stage_owner, inventory)
    }

    pub(super) fn install(request: &FreshInstallRequest) -> MaintenanceResult<FreshInstallReceipt> {
        progress::range(49, 50);
        progress::stage("checking");
        let destination = Destination::open(&request.target_root)?;
        local_absolute_path(&request.source_root)?;
        let source = tree::canonical_root(&request.source_root)?;
        // Native capabilities pin the complete no-reparse ancestor chains
        // through validation/copy and the final same-parent publication.
        let source_owner = NativeDirectory::open_trusted(&source)
            .map_err(|error| native_failure("source_unsafe", error))?;
        destination.exclude_source_ancestor(&source_owner)?;
        no_source_data(&source)?;
        let release = PortableRelease::read(&source)?;
        if release.has_detached_builtin_models() {
            return Err("installer.verified_program_archive_required".into());
        }
        let manifest_hash = release.manifest_sha256().ok_or("installer.sealed_release_required")?;
        progress::range(50, 58);
        progress::stage("verifying_program");
        release.verify_program(&source)?;
        let original_inventory = tree::inventory(&source, false)?;
        // TEMP's payload remains resident. Observe the pinned parent again
        // before staging, including all copied files and metadata headroom.
        require_install_space(&original_inventory, destination.available_space()?)?;
        let stage = destination.create_stage()?;
        // A fresh installation creates new owner-private objects. It does not
        // import NSIS TEMP inheritance/ACLs or use the upgrade/data copier.
        progress::range(58, 75);
        progress::stage("copying_program");
        progress::activity("counting");
        copy_private_program(&source, &stage.path, &stage.owner, &original_inventory)?;
        no_source_data(&source)?;
        no_source_data(&stage.path)?;
        progress::range(75, 80);
        progress::stage("verifying_program");
        release.verify_program(&source)?;
        let copied_release = PortableRelease::read(&stage.path)?;
        progress::range(80, 85);
        progress::stage("verifying_copy");
        copied_release.verify_program(&stage.path)?;
        if sha256_file(&source.join(RELEASE_MANIFEST))? != manifest_hash
            || !release.same_manifest(&copied_release)
            || serde_json::to_value(&original_inventory).ok()
                != serde_json::to_value(tree::inventory(&stage.path, false)?).ok()
        {
            return Err("installer.payload_changed".into());
        }
        crate::webview2_acl::prepare_managed_runtime(&stage.path, &copied_release)?;
        source_owner.snapshot().map_err(|error| native_failure("source_changed", error))?;
        let _installed_owner = destination.publish(stage)?;
        let installed = PortableRelease::read(&destination.target)?;
        progress::range(87, 96);
        progress::stage("verifying_installation");
        installed.verify_program(&destination.target)?;
        if !release.same_manifest(&installed)
            || sha256_file(&destination.target.join(RELEASE_MANIFEST))? != manifest_hash
        {
            return Err("installer.activation_manifest_changed".into());
        }
        destination.receipt(&release)
    }

    pub(super) fn install_archive(target: &Path, staging: &Path, observed: bool,
        open: impl FnOnce() -> MaintenanceResult<VerifiedProgramArchive>) -> MaintenanceResult<FreshInstallReceipt> {
        let destination = Destination::open(target)?;
        let staging_owner = NativeDirectory::open_trusted(staging)
            .map_err(|error| native_failure("source_unsafe", error))?;
        destination.exclude_source_ancestor(&staging_owner)?;
        let progress_path = observed.then(|| staging.join("install-progress.ini"));
        let _progress = progress::begin(progress_path.as_deref());
        let mut archive = open()?;
        require_install_bytes(archive.expanded_size_bytes(), destination.available_space()?)?;
        let stage = destination.create_stage()?;
        progress::range(30, 80);
        archive.extract_fresh_into_private(&stage.path, &stage.owner)?;
        progress::range(80, 85);
        progress::stage("verifying_copy");
        archive.verify_extracted(&stage.path)?;
        crate::webview2_acl::prepare_managed_runtime(&stage.path, archive.release())?;
        let _installed_owner = destination.publish(stage)?;
        progress::range(87, 96);
        progress::stage("verifying_installation");
        if archive.release().has_detached_builtin_models() {
            fast_program::reject_fresh_install_data(&destination.target)?;
        } else { fast_program::reject_candidate_data(&destination.target)?; }
        fast_program::verify_critical_program(archive.release(), &destination.target)?;
        destination.receipt(archive.release())
    }
}

#[cfg(all(test, windows))]
std::thread_local! {
    static BEFORE_ACTIVATION: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    static FAIL_COPY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static AVAILABLE_SPACE: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

#[cfg(all(test, windows))]
fn run_before_activation() {
    BEFORE_ACTIVATION.with(|hook| {
        if let Some(run) = hook.borrow_mut().take() { run(); }
    });
}

#[cfg(all(test, windows))]
#[path = "install/tests.rs"]
mod tests;
