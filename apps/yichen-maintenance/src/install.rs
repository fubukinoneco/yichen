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
    use crate::{MaintenanceResult, manifest::{PortableRelease, RELEASE_MANIFEST, sha256_file}, tree};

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
        let required = inventory.files.iter().try_fold(0u64, |sum, entry|
            sum.checked_add(entry.size_bytes).ok_or("installer.space_budget_overflow"))?
            .checked_add(64 * 1024 * 1024).ok_or("installer.space_budget_overflow")?;
        if available < required { return Err("installer.insufficient_target_space".into()); }
        Ok(())
    }

    fn native_failure(stage: &str, error: NativeError) -> String {
        format!("installer.{stage}:{error}")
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
        for member in &inventory.files {
            let relative = Path::new(&member.path);
            let parent = relative.parent().ok_or("installer.copy_member_invalid")?;
            let source_parent = NativeDirectory::open_trusted(&source.join(parent))
                .map_err(|error| native_failure("copy_source_unsafe", error))?;
            let name = relative.file_name().ok_or("installer.copy_member_invalid")?;
            let mut input = source_parent.open_file(name, false)
                .map_err(|error| native_failure("copy_source_unavailable", error))?;
            let original = input.snapshot().map_err(|error| native_failure("copy_source_changed", error))?;
            if original.directory || original.length != member.size_bytes {
                return Err("installer.copy_source_changed".into());
            }
            let output_parent = if parent.as_os_str().is_empty() { stage_owner }
                else { private.get(parent).ok_or("installer.copy_parent_missing")? };
            let mut output = output_parent.create_private_staging(name.to_str()
                .ok_or("installer.copy_member_invalid")?, original.length.max(1))
                .map_err(|error| native_failure("copy_file_create_failed", error))?;
            let mut offset = 0;
            while offset < original.length {
                let count = (original.length - offset).min(1_048_576) as u32;
                let bytes = input.read_range(original, offset, count)
                    .map_err(|error| native_failure("copy_source_changed", error))?;
                output.write_all(&bytes).map_err(|_| "installer.copy_write_failed")?;
                offset += u64::from(count);
            }
            output.sync().map_err(|error| native_failure("copy_sync_failed", error))?;
            if input.snapshot().map_err(|error| native_failure("copy_source_changed", error))? != original
                || output.snapshot().map_err(|error| native_failure("copy_target_changed", error))?.length != original.length
            {
                return Err("installer.copy_changed".into());
            }
            #[cfg(test)]
            if super::FAIL_COPY.with(|flag| flag.replace(false)) {
                return Err("installer.copy_failed:injected_test_failure".into());
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn copy_private_program_fixture(source: &Path, stage: &Path, stage_owner: &NativePrivateDirectory,
        inventory: &tree::TreeInventory) -> MaintenanceResult<()> {
        copy_private_program(source, stage, stage_owner, inventory)
    }

    pub(super) fn install(request: &FreshInstallRequest) -> MaintenanceResult<FreshInstallReceipt> {
        local_absolute_path(&request.target_root)?;
        absent_target(&request.target_root)?;
        reject_data_target(&request.target_root)?;
        local_absolute_path(&request.source_root)?;
        let source = tree::canonical_root(&request.source_root)?;
        let parent = canonical_install_parent(request.target_root.parent().ok_or("installer.path_invalid")?)?;
        let target_name = request.target_root.file_name().and_then(|name| name.to_str())
            .ok_or("installer.path_invalid")?;
        let target = parent.join(target_name);
        reject_data_target(&target)?;
        absent_target(&target)?;
        // Native capabilities pin the complete no-reparse ancestor chains
        // through validation/copy and the final same-parent publication.
        let source_owner = NativeDirectory::open_trusted(&source)
            .map_err(|error| native_failure("source_unsafe", error))?;
        let parent_owner = NativeDirectory::open_trusted(&parent)
            .map_err(|error| native_failure("parent_unsafe", error))?;
        let source_identity = source_owner.snapshot()
            .map_err(|error| native_failure("source_unsafe", error))?.identity;
        // A common ancestor is normal for LocalAppData/Temp extraction. Only
        // placing our stage inside the payload is overlap; an existing target
        // (including an ancestor of source) was already refused above.
        for ancestor in parent.ancestors() {
            let directory = NativeDirectory::open_trusted(ancestor)
                .map_err(|error| native_failure("parent_unsafe", error))?;
            if directory.snapshot().map_err(|error| native_failure("parent_unsafe", error))?.identity == source_identity {
                return Err("installer.roots_overlap".into());
            }
        }
        no_source_data(&source)?;
        let release = PortableRelease::read(&source)?;
        let manifest_hash = sha256_file(&source.join(RELEASE_MANIFEST))?;
        release.verify_program(&source)?;
        let original_inventory = tree::inventory(&source, false)?;
        // TEMP's payload remains resident. Observe the pinned parent again
        // before staging, including all copied files and metadata headroom.
        let space = parent_owner.available_to_caller_space().map_err(|_| "installer.target_space_unproved")?;
        if !matches!(&space.namespace, WindowsCapacityNamespace::LocalVolume { .. }) {
            return Err("installer.local_path_required".into());
        }
        let available = space.available_to_caller;
        #[cfg(test)]
        let available = super::AVAILABLE_SPACE.with(|value| value.get()).unwrap_or(available);
        require_install_space(&original_inventory, available)?;
        let build_id = release.build_id.clone().ok_or("installer.sealed_release_required")?;
        absent_target(&target)?;
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)
            .map_err(|_| "installer.clock_unavailable")?.as_nanos();
        let stage_name = format!(".yichen-install-stage-{}-{nanos:x}-{:x}", std::process::id(),
            STAGE_NONCE.fetch_add(1, Ordering::Relaxed));
        let stage_owner = parent_owner.create_private_directory(&stage_name)
            .map_err(|error| native_failure("staging_create_failed", error))?;
        if stage_owner.control_security().map_err(|error| native_failure("staging_security_failed", error))?
            != NativePrivateControlSecurity::LocalOwnerOnly
        {
            return Err("installer.private_staging_required".into());
        }
        let stage = parent.join(&stage_name);
        // A fresh installation creates new owner-private objects. It does not
        // import NSIS TEMP inheritance/ACLs or use the upgrade/data copier.
        copy_private_program(&source, &stage, &stage_owner, &original_inventory)?;
        no_source_data(&source)?;
        no_source_data(&stage)?;
        release.verify_program(&source)?;
        let copied_release = PortableRelease::read(&stage)?;
        copied_release.verify_program(&stage)?;
        if sha256_file(&source.join(RELEASE_MANIFEST))? != manifest_hash
            || sha256_file(&stage.join(RELEASE_MANIFEST))? != manifest_hash
            || serde_json::to_value(&release).ok() != serde_json::to_value(&copied_release).ok()
            || serde_json::to_value(&original_inventory).ok()
                != serde_json::to_value(tree::inventory(&stage, false)?).ok()
        {
            return Err("installer.payload_changed".into());
        }
        crate::webview2_acl::prepare_managed_runtime(&stage, &copied_release)?;
        source_owner.snapshot().map_err(|error| native_failure("source_changed", error))?;
        let staged = stage_owner.snapshot().map_err(|error| native_failure("staging_changed", error))?;
        // This handle intentionally denies DELETE while the tree is being
        // checked. Publication reopens that exact identity through its parent.
        drop(stage_owner);
        #[cfg(test)]
        super::run_before_activation();
        absent_target(&target)?;
        parent_owner.rename_child_directory(std::ffi::OsStr::new(&stage_name), staged, target_name)
            .map_err(|error| {
                if fs::symlink_metadata(&target).is_ok() && error != NativeError::EffectUncertain {
                    "installer.target_exists".into()
                } else { native_failure("activation_failed", error) }
            })?;
        let installed_owner = parent_owner.open_private_directory(std::ffi::OsStr::new(target_name), staged.identity)
            .map_err(|error| native_failure("activation_readback_failed", error))?;
        if installed_owner.control_security().map_err(|error| native_failure("activation_security_failed", error))?
            != NativePrivateControlSecurity::LocalOwnerOnly
        {
            return Err("installer.activation_security_failed".into());
        }
        let installed = PortableRelease::read(&target)?;
        installed.verify_program(&target)?;
        if sha256_file(&target.join(RELEASE_MANIFEST))? != manifest_hash
            || serde_json::to_value(&release).ok() != serde_json::to_value(&installed).ok()
        {
            return Err("installer.activation_manifest_changed".into());
        }
        Ok(FreshInstallReceipt {
            schema_version: 1, status: "installed".into(), build_id, version: release.version,
            target_root: PathBuf::from(&target), manifest_sha256: manifest_hash,
            program_file_count: release.program_files.len() as u64,
            data_created: false, application_started: false, overwrote_existing: false,
        })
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
