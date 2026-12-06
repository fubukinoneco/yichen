//! Layout and startup readback for a program admitted from a bound archive.
//! These checks do not establish the content integrity of an arbitrary tree.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

use super::{HELPER_PATH, MAX_MANIFEST_BYTES, PortableRelease, RELEASE_MANIFEST, ReleaseFile};
use crate::activation::ROOT_SCRIPTS;
use crate::managed::deps::LOCK_FILE;
use crate::{MaintenanceResult, builtin_models, tree};

pub(crate) const STARTUP_MEMBERS: [&str; 6] = [
    "yichen.exe", HELPER_PATH,
    "runtime/beichen-sidecar/beichen-sidecar.exe",
    "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe",
    "runtime/file-worker/yichen-file-worker.exe",
    "runtime/postgresql/bin/postgres.exe",
];

pub(crate) const BROWSER_RUNTIME_MEMBERS: [&str; 2] = [
    "runtime/webview2/msedgewebview2.exe", "runtime/webview2/msedge.dll",
];

pub(crate) fn durable_member(path: &str) -> bool {
    path.eq_ignore_ascii_case(RELEASE_MANIFEST) || critical_member(path)
}

fn critical_member(path: &str) -> bool {
    STARTUP_MEMBERS.iter().chain(&BROWSER_RUNTIME_MEMBERS).chain(&ROOT_SCRIPTS).chain([&LOCK_FILE])
        .any(|name| path.eq_ignore_ascii_case(name))
        || path == builtin_models::CATALOG
}

// The handle used for authentication also supplies the data. On Windows it
// denies writers/deleters and refuses a link or reparse point at the final name.
pub(crate) fn open_bound_file(path: &Path) -> MaintenanceResult<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    let (path, _parent) = {
        use std::os::windows::fs::OpenOptionsExt;
        use yichen_file_native::NativeDirectory;
        let parent = tree::canonical_container(path.parent().ok_or("maintenance.file_unreadable")?)?;
        let directory = NativeDirectory::open_trusted(&parent).map_err(|_| "maintenance.file_unreadable")?;
        // FILE_SHARE_READ, FILE_FLAG_OPEN_REPARSE_POINT.
        options.share_mode(1).custom_flags(0x0020_0000);
        (parent.join(path.file_name().ok_or("maintenance.file_unreadable")?), directory)
    };
    #[cfg(not(windows))]
    tree::safe_file(path)?;
    let file = options.open(path).map_err(tree::open_error)?;
    let metadata = file.metadata().map_err(|_| "maintenance.file_unreadable")?;
    if !metadata.is_file() { return Err("maintenance.file_expected".into()); }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err("maintenance.link_not_supported".into());
        }
        if winapi_util::file::information(&file).map_err(|_| "maintenance.file_identity_unavailable")?
            .number_of_links() != 1 {
            return Err("maintenance.hard_link_not_supported".into());
        }
    }
    Ok(file)
}

pub(crate) fn reject_candidate_data(root: &Path) -> MaintenanceResult<()> {
    reject_install_input_data(root, false)
}

pub(crate) fn reject_fresh_install_data(root: &Path) -> MaintenanceResult<()> {
    reject_install_input_data(root, true)
}

fn reject_install_input_data(root: &Path, allow_model_root: bool) -> MaintenanceResult<()> {
    tree::reject_resource_payload_scoped(root, allow_model_root)?;
    for entry in std::fs::read_dir(root).map_err(|_| "maintenance.directory_unreadable")? {
        let name = entry.map_err(|_| "maintenance.directory_unreadable")?.file_name();
        let name = name.to_string_lossy();
        if name.trim_end_matches(['.', ' ']).eq_ignore_ascii_case("data") {
            return Err("installer.source_data_not_allowed".into());
        }
    }
    Ok(())
}

pub(crate) fn validate_layout(release: &PortableRelease, inventory: &tree::TreeInventory,
    previous: bool) -> MaintenanceResult<()> {
    validate_layout_with_models(release, inventory, previous, &[], false)
}

pub(crate) fn validate_installer_layout(release: &PortableRelease, inventory: &tree::TreeInventory,
    stock_models: &[ReleaseFile]) -> MaintenanceResult<()> {
    validate_layout_with_models(release, inventory, false, stock_models, false)
}

fn validate_layout_with_models(release: &PortableRelease, inventory: &tree::TreeInventory,
    previous: bool, models: &[ReleaseFile], detach_legacy: bool) -> MaintenanceResult<()> {
    if previous { release.validate_previous_package()?; } else { release.validate_update_package()?; }
    release.validate_program_directories(&inventory.directories)?;
    let optional = |path: &str| previous && builtin_models::optional_installed_member(release, path, detach_legacy);
    let expected = release.program_files.iter().chain(models).filter(|file| !optional(&file.path))
        .map(|file| (file.path.to_lowercase(), file.size_bytes))
        .collect::<BTreeMap<_, _>>();
    let actual = inventory.files.iter().filter(|file| !optional(&file.path))
        .map(|file| (file.path.to_lowercase(), file.size_bytes))
        .filter(|(name, _)| !matches!(name.as_str(), RELEASE_MANIFEST | "sha256sums.txt"))
        .collect::<BTreeMap<_, _>>();
    if expected.keys().ne(actual.keys()) { return Err("maintenance.program_tree_not_exact".into()); }
    if expected != actual {
        let changed = release.program_files.iter().chain(models).filter(|file| !optional(&file.path)).find(|file|
            actual.get(&file.path.to_lowercase()) != Some(&file.size_bytes))
            .ok_or("maintenance.program_tree_not_exact")?;
        return Err(format!("maintenance.program_file_changed:{}", changed.path));
    }
    Ok(())
}

pub(crate) fn verify_manifest(release: &PortableRelease, root: &Path) -> MaintenanceResult<()> {
    let mut file = open_bound_file(&root.join(RELEASE_MANIFEST))?;
    if file.metadata().map_err(|_| "maintenance.manifest_unreadable")?.len() > MAX_MANIFEST_BYTES {
        return Err("maintenance.manifest_too_large".into());
    }
    let digest = hash_read(&mut file)?;
    if release.manifest_sha256() != Some(digest.as_str()) {
        return Err("maintenance.selected_build_changed".into());
    }
    Ok(())
}

fn hash_read(file: &mut File) -> MaintenanceResult<String> {
    let mut hash = Sha256::new();
    let mut bytes = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut bytes).map_err(|_| "maintenance.file_unreadable")?;
        if read == 0 { break; }
        hash.update(&bytes[..read]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub(crate) fn verify_member(release: &PortableRelease, root: &Path, name: &str) -> MaintenanceResult<()> {
    bind_member(release, root, name).map(drop)
}

pub(crate) fn bind_member(release: &PortableRelease, root: &Path, name: &str) -> MaintenanceResult<File> {
    let member = release.program_files.iter().find(|member| member.path.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("maintenance.package_incomplete:{name}"))?;
    let mut file = open_bound_file(&root.join(&member.path))?;
    if file.metadata().map_err(|_| "maintenance.program_file_unreadable")?.len() != member.size_bytes
        || hash_read(&mut file)? != member.sha256 {
        return Err(format!("maintenance.program_file_changed:{}", member.path));
    }
    Ok(file)
}

pub(crate) fn verify_critical_program(release: &PortableRelease, root: &Path) -> MaintenanceResult<()> {
    verify_manifest(release, root)?;
    for member in release.program_files.iter().filter(|file| critical_member(&file.path)) {
        verify_member(release, root, &member.path)?;
    }
    Ok(())
}

pub(crate) fn verify_previous_critical_program(release: &PortableRelease, root: &Path) -> MaintenanceResult<()> {
    validate_layout_with_models(release, &tree::program_shape(root, true)?, true, &[], false)?;
    verify_critical_program(release, root)
}

pub(crate) fn verify_previous_critical_program_for_update(release: &PortableRelease, root: &Path, installation: &Path,
    detach_legacy_models: bool) -> MaintenanceResult<()> {
    crate::installer_upgrade::progress::activity("counting");
    validate_layout_with_models(release, &tree::installed_program_inventory(root, installation, true)?, true, &[], detach_legacy_models)?;
    verify_critical_program(release, root)
}
