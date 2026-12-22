use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::data_scope::{BackupDataScope, RetainedWebviewMembers};
use crate::MaintenanceResult;

pub(crate) const WRITER_LOCK: &str = "system/data-root-writer.lock";
pub(crate) const RESOURCE_DATA_DIRECTORY: &str = "resource-data";

pub(crate) fn is_resource_data_name(name: &str) -> bool {
    name.trim_end_matches(['.', ' ']).eq_ignore_ascii_case(RESOURCE_DATA_DIRECTORY)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct TreeFile {
    pub path: String,
    pub size_bytes: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct TreeInventory {
    pub files: Vec<TreeFile>,
    pub directories: Vec<String>,
}

fn metadata(path: &Path) -> MaintenanceResult<fs::Metadata> {
    let metadata = fs::symlink_metadata(path).map_err(|_| "maintenance.path_unavailable")?;
    non_reparse(metadata)
}

fn non_reparse(metadata: fs::Metadata) -> MaintenanceResult<fs::Metadata> {
    if metadata.file_type().is_symlink() {
        return Err("maintenance.link_not_supported".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err("maintenance.link_not_supported".into());
        }
    }
    Ok(metadata)
}

pub(crate) fn safe_file(path: &Path) -> MaintenanceResult<()> {
    plain_file(path)?;
    #[cfg(windows)]
    {
        let file = File::open(path).map_err(open_error)?;
        let information = winapi_util::file::information(&file)
            .map_err(|_| "maintenance.file_identity_unavailable")?;
        if information.number_of_links() != 1 {
            return Err("maintenance.hard_link_not_supported".into());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata(path)?.nlink() != 1 {
            return Err("maintenance.hard_link_not_supported".into());
        }
    }
    Ok(())
}

pub(crate) fn open_error(error: std::io::Error) -> String {
    if matches!(error.raw_os_error(), Some(32 | 33)) {
        "maintenance.file_in_use".into()
    } else { "maintenance.file_unreadable".into() }
}

pub(crate) fn plain_file(path: &Path) -> MaintenanceResult<()> {
    if !metadata(path)?.is_file() { return Err("maintenance.file_expected".into()); }
    Ok(())
}

pub(crate) fn safe_directory(path: &Path) -> MaintenanceResult<()> {
    if !metadata(path)?.is_dir() {
        return Err("maintenance.directory_expected".into());
    }
    Ok(())
}

pub(crate) fn canonical_root(path: &Path) -> MaintenanceResult<PathBuf> {
    if !path.is_absolute()
        || path.components().any(|part| matches!(part, Component::CurDir | Component::ParentDir))
        || path.parent().is_none()
    {
        return Err("maintenance.root_invalid".into());
    }
    for ancestor in path.ancestors() {
        safe_directory(ancestor)?;
    }
    let root = path.canonicalize().map_err(|_| "maintenance.root_unavailable")?;
    if root.parent().is_none() {
        return Err("maintenance.volume_root_not_supported".into());
    }
    Ok(root)
}

// A source/staging container may be a disk root; a managed installation/data root may not.
pub(crate) fn canonical_container(path: &Path) -> MaintenanceResult<PathBuf> {
    #[cfg(windows)]
    {
        use std::path::Prefix;
        if path.parent().is_some() { return canonical_root(path); }
        let mut components = path.components();
        if !matches!(components.next(), Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            || components.next() != Some(Component::RootDir) || components.next().is_some()
        {
            return Err("maintenance.root_invalid".into());
        }
        safe_directory(path)?;
        path.canonicalize().map_err(|_| "maintenance.root_unavailable".into())
    }
    #[cfg(not(windows))]
    { canonical_root(path) }
}

fn identity(path: &Path) -> MaintenanceResult<(u64, u64)> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let handle = OpenOptions::new().read(true).custom_flags(0x0200_0000)
            .open(path).map_err(|_| "maintenance.root_identity_unavailable")?;
        let information = winapi_util::file::information(&handle)
            .map_err(|_| "maintenance.root_identity_unavailable")?;
        Ok((information.volume_serial_number(), information.file_index()))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = fs::metadata(path).map_err(|_| "maintenance.root_identity_unavailable")?;
        Ok((metadata.dev(), metadata.ino()))
    }
    #[cfg(not(any(windows, unix)))]
    { let _ = path; Err("maintenance.platform_not_supported".into()) }
}

pub(crate) fn overlaps(left: &Path, right: &Path) -> MaintenanceResult<bool> {
    let left_id = identity(left)?;
    let right_id = identity(right)?;
    for ancestor in left.ancestors() {
        if identity(ancestor)? == right_id { return Ok(true); }
    }
    for ancestor in right.ancestors() {
        if identity(ancestor)? == left_id { return Ok(true); }
    }
    Ok(false)
}

pub(crate) fn inventory(root: &Path, data: bool) -> MaintenanceResult<TreeInventory> {
    inventory_scoped(root, data, false, false)
}

pub(crate) fn payload_inventory(root: &Path) -> MaintenanceResult<TreeInventory> {
    inventory_scoped(root, false, true, true)
}

pub(crate) fn installed_program_inventory(root: &Path, installation: &Path, shape_only: bool) -> MaintenanceResult<TreeInventory> {
    inventory_with_file_checks(root, false, true, true, shape_only, root == installation, |path, _| {
        if shape_only { Ok(()) } else { safe_file(path) }
    })
}

// A shape check, not file identity or content evidence. Only use alongside
// authenticated archive materialization or an admitted installed predecessor.
pub(crate) fn program_shape(root: &Path, installed: bool) -> MaintenanceResult<TreeInventory> {
    inventory_with_file_checks(root, false, installed, installed, true, false, |_, _| Ok(()))
}

pub(crate) fn reject_resource_payload(root: &Path) -> MaintenanceResult<()> {
    reject_resource_payload_scoped(root, false)
}

pub(crate) fn reject_resource_payload_scoped(root: &Path, allow_model_root: bool) -> MaintenanceResult<()> {
    safe_directory(root)?;
    for entry in fs::read_dir(root).map_err(|_| "maintenance.directory_unreadable")? {
        let entry = entry.map_err(|_| "maintenance.directory_unreadable")?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if is_resource_data_name(&name)
            || name.eq_ignore_ascii_case(crate::automatic_backup::DIRECTORY)
            || crate::builtin_models::root_member(&name) && (!allow_model_root || name != crate::builtin_models::ROOT) {
            return Err("maintenance.package_contains_user_resources".into());
        }
        if name.trim_end_matches(['.', ' ']).eq_ignore_ascii_case(crate::activation::SHORT_RELEASES_DIRECTORY) {
            return Err("maintenance.package_contains_activation_slots".into());
        }
    }
    Ok(())
}

fn inventory_scoped(root: &Path, data: bool, installed_payload: bool, skip_automatic_backup: bool) -> MaintenanceResult<TreeInventory> {
    inventory_with_file_checks(root, data, installed_payload, skip_automatic_backup, false, false, |path, _| safe_file(path))
}

fn inventory_with_file_checks(root: &Path, data: bool, installed_payload: bool, skip_automatic_backup: bool,
    enumerated_metadata: bool, skip_model_root: bool,
    check: impl FnMut(&Path, &Path) -> MaintenanceResult<()>) -> MaintenanceResult<TreeInventory> {
    inventory_with_evidence(root, data, installed_payload, skip_automatic_backup, enumerated_metadata, skip_model_root, None, check)
        .map(|(contents, _)| contents)
}

pub(crate) fn live_data_inventory(root: &Path, scope: BackupDataScope) -> MaintenanceResult<(TreeInventory, RetainedWebviewMembers)> {
    live_data_file_inventory(root, scope, false)
}

pub(crate) fn live_cold_data_inventory(root: &Path, scope: BackupDataScope) -> MaintenanceResult<(TreeInventory, RetainedWebviewMembers)> {
    live_data_file_inventory(root, scope, true)
}

fn live_data_file_inventory(root: &Path, scope: BackupDataScope, exclusive: bool) -> MaintenanceResult<(TreeInventory, RetainedWebviewMembers)> {
    #[cfg(not(windows))]
    let _ = exclusive;
    inventory_live_data(root, scope, |_path, relative| {
        #[cfg(windows)]
        { crate::cold::probe_data_member(root, relative, exclusive) }
        #[cfg(not(windows))]
        { safe_file(_path).map_err(|error| crate::cold::probe_error(&error, "data", relative, "file_identity", None)) }
    })
}

pub(crate) fn live_data_shape(root: &Path, scope: BackupDataScope) -> MaintenanceResult<TreeInventory> {
    inventory_live_data(root, scope, |_, _| Ok(())).map(|(contents, _)| contents)
}

pub(crate) fn snapshot_data_inventory(root: &Path, scope: BackupDataScope) -> MaintenanceResult<TreeInventory> {
    let scope = scope.snapshot_scope();
    if !scope.has_opaque_browser_roots() { return inventory(root, true); }
    let (contents, retained) = live_data_inventory(root, scope)?;
    if !retained.is_empty() {
        return Err(if scope == BackupDataScope::IdentityWebviewProfileRetainedV1 {
            "maintenance.snapshot_contains_retained_browser_profile".into()
        } else { "maintenance.snapshot_contains_retained_browser_root".into() });
    }
    Ok(contents)
}

fn inventory_live_data(root: &Path, scope: BackupDataScope,
    check: impl FnMut(&Path, &Path) -> MaintenanceResult<()>) -> MaintenanceResult<(TreeInventory, RetainedWebviewMembers)> {
    inventory_with_evidence(root, true, false, false, true, false, Some(scope), check)
}

fn inventory_with_evidence(root: &Path, data: bool, installed_payload: bool, skip_automatic_backup: bool,
    enumerated_metadata: bool, skip_model_root: bool, data_scope: Option<BackupDataScope>,
    mut check: impl FnMut(&Path, &Path) -> MaintenanceResult<()>) -> MaintenanceResult<(TreeInventory, RetainedWebviewMembers)> {
    let error_at = |code: &str, relative: &Path, operation: &str, error: Option<&std::io::Error>| {
        if data_scope.is_some() { crate::cold::probe_error(code, "data", relative, operation, error) }
        else { code.into() }
    };
    let mut retained = RetainedWebviewMembers::default();
    let mut files = Vec::new();
    let mut directories = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    let mut seen = BTreeSet::new();
    while let Some(directory) = pending.pop() {
        let directory_name = directory.strip_prefix(root).map_err(|_| "maintenance.path_escaped_root")?;
        let directory_meta = fs::symlink_metadata(&directory)
            .map_err(|error| error_at("maintenance.path_unavailable", directory_name, "metadata", Some(&error)))?;
        if !non_reparse(directory_meta).map_err(|error| error_at(&error, directory_name, "metadata", None))?.is_dir() {
            return Err(error_at("maintenance.directory_expected", directory_name, "metadata", None));
        }
        for entry in fs::read_dir(&directory)
            .map_err(|error| error_at("maintenance.directory_unreadable", directory_name, "read_directory", Some(&error)))? {
            let entry = entry.map_err(|error| error_at("maintenance.directory_unreadable", directory_name, "next_entry", Some(&error)))?;
            let path = entry.path();
            let relative = path.strip_prefix(root).map_err(|_| "maintenance.path_escaped_root")?;
            let name = relative.to_str().ok_or_else(|| error_at("maintenance.path_encoding_not_supported", relative, "enumerate", None))?
                .replace('\\', "/");
            if !data && relative.components().next().is_some_and(|part| {
                let name = part.as_os_str().to_string_lossy();
                name.eq_ignore_ascii_case("data") || is_resource_data_name(&name)
            }) { continue; }
            if installed_payload && relative.components().next().is_some_and(|part| {
                let name = part.as_os_str().to_string_lossy();
                name.eq_ignore_ascii_case(crate::activation::ACTIVE_RELEASE_FILE)
                    || name.eq_ignore_ascii_case(crate::activation::RELEASES_DIRECTORY)
                    || name.eq_ignore_ascii_case(crate::activation::SHORT_RELEASES_DIRECTORY)
            }) { continue; }
            if skip_automatic_backup && relative.components().next().is_some_and(|part| part.as_os_str() == crate::automatic_backup::DIRECTORY) {
                crate::automatic_backup::validate_namespace(root)?;
                continue;
            }
            // This is not release material, even when flat and installed
            // below the same directory. Never audit or follow its contents.
            if skip_model_root && name == crate::builtin_models::ROOT { continue; }
            if data && name.eq_ignore_ascii_case(WRITER_LOCK) { continue; }
            if !seen.insert(name.to_lowercase()) {
                return Err(error_at("maintenance.case_alias_not_supported", relative, "enumerate", None));
            }
            if data_scope.is_some_and(|scope| scope.retains_retired_browser_entry(relative)) {
                // Only the parent's listing qualifies this abandoned name. It
                // may be malformed or a reparse point; never open the leaf.
                let kind = entry.file_type()
                    .map_err(|error| error_at("maintenance.path_unavailable", relative, "enumerate_type", Some(&error)))?;
                if kind.is_dir() { retained.directories.push(name); } else { retained.files.push(name); }
                continue;
            }
            let information = if enumerated_metadata { entry.metadata() } else { fs::symlink_metadata(&path) }
                .map_err(|error| error_at("maintenance.path_unavailable", relative, "metadata", Some(&error)))?;
            let information = non_reparse(information).map_err(|error| error_at(&error, relative, "metadata", None))?;
            if let Some(scope) = data_scope {
                scope.validate_entry(relative, information.is_dir())
                    .map_err(|error| error_at(error, relative, "metadata", None))?;
            }
            if information.is_dir() {
                if data_scope.is_some_and(|scope| scope.excludes_directory(relative)
                    || scope.retains_live_component_webview(root, relative)) {
                    retained.directories.push(name);
                    continue;
                }
                directories.push(name);
                pending.push(path);
            } else {
                if !information.is_file() { return Err(error_at("maintenance.file_expected", relative, "metadata", None)); }
                // Retained AppContainer objects are qualified by the parent's
                // listing, never opened or added to the snapshot/DACL plan.
                if data_scope.is_some_and(|scope| scope.excludes_file(relative)) {
                    retained.files.push(name);
                    continue;
                }
                check(&path, relative)?;
                files.push(TreeFile { path: name, size_bytes: information.len() });
            }
        }
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    directories.sort();
    retained.directories.sort();
    retained.files.sort();
    Ok((TreeInventory { files, directories }, retained))
}

#[cfg(windows)]
fn check_post_dat_batch(paths: &[PathBuf]) -> MaintenanceResult<()> {
    let serial = || paths.iter().try_for_each(|path| safe_file(path));
    let lanes = 4.min(paths.len());
    if lanes < 2 { return serial(); }
    let checked = std::thread::scope(|scope| {
        let mut jobs = Vec::with_capacity(lanes);
        let mut complete = true;
        for lane in 0..lanes {
            match std::thread::Builder::new().spawn_scoped(scope, move || {
                paths.iter().enumerate().skip(lane).step_by(lanes).find_map(|(index, path)| {
                    safe_file(path).err().map(|error| (index, error))
                })
            }) {
                Ok(job) => jobs.push(job),
                Err(_) => { complete = false; break; }
            }
        }
        let mut first = None;
        for job in jobs {
            match job.join() {
                Ok(Some((index, error))) if first.as_ref().is_none_or(|(earlier, _)| index < *earlier) => {
                    first = Some((index, error));
                }
                Ok(_) => {}
                Err(_) => complete = false,
            }
        }
        complete.then_some(first)
    });
    match checked {
        Some(Some((_, error))) => Err(error),
        Some(None) => Ok(()),
        // All successful spawns have joined. The checks are read-only.
        None => serial(),
    }
}

#[cfg(windows)]
pub(crate) fn inventory_after_dat(target: &Path, data: bool, program_target_was_empty: bool) -> MaintenanceResult<TreeInventory> {
    if data || !program_target_was_empty { return inventory(target, data); }
    const BATCH: usize = 64;
    let mut pending = Vec::with_capacity(BATCH);
    let walked = inventory_with_file_checks(target, false, false, false, false, false, |path, _| {
        pending.push(path.to_path_buf());
        if pending.len() < BATCH { return Ok(()); }
        let result = check_post_dat_batch(&pending);
        pending.clear();
        result
    });
    // Queued files precede any later walk error in the original traversal.
    check_post_dat_batch(&pending)?;
    walked
}

#[cfg(windows)]
pub(crate) fn robocopy_path(path: &Path) -> MaintenanceResult<PathBuf> {
    use std::path::Prefix;
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err("maintenance.copy_path_not_supported".into());
    };
    let mut argument = match prefix.kind() {
        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
            PathBuf::from(format!("{}:\\", char::from(drive)))
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            let mut root = std::ffi::OsString::from("\\\\");
            root.push(server); root.push("\\"); root.push(share); root.push("\\");
            PathBuf::from(root)
        }
        _ => return Err("maintenance.copy_path_not_supported".into()),
    };
    if parts.next() != Some(Component::RootDir) {
        return Err("maintenance.copy_path_not_supported".into());
    }
    for part in parts {
        let Component::Normal(name) = part else {
            return Err("maintenance.copy_path_not_supported".into());
        };
        argument.push(name);
    }
    let normalized = std::path::absolute(&argument)
        .map_err(|_| "maintenance.copy_path_not_supported")?;
    if normalized.as_os_str() != argument.as_os_str() {
        return Err("maintenance.copy_path_not_supported".into());
    }
    Ok(argument)
}

#[cfg(windows)]
fn checked_robocopy_root(path: &Path) -> MaintenanceResult<PathBuf> {
    let canonical = canonical_root(path)?;
    // Robocopy does not accept our verbatim namespace; adapt only its argv, not the safety boundary.
    let argument = robocopy_path(&canonical)?;
    let adapted = canonical_root(&argument)?;
    if identity(&canonical)? != identity(&adapted)? {
        return Err("maintenance.copy_root_identity_changed".into());
    }
    Ok(argument)
}

pub(crate) fn copy_tree(source: &Path, target: &Path, data: bool) -> MaintenanceResult<()> {
    copy_tree_scoped(source, CopyTarget::Existing(target), data, false, false, None).map(|_| ())
}

pub(crate) fn copy_payload_tree(source: &Path, target: &Path) -> MaintenanceResult<()> {
    copy_tree_scoped(source, CopyTarget::Existing(target), false, true, false, None).map(|_| ())
}

#[cfg(windows)]
pub(crate) use yichen_file_native::NativePrivateCopyDirectory;

#[cfg(windows)]
pub(crate) fn create_private_copy_target(path: &Path) -> MaintenanceResult<NativePrivateCopyDirectory> {
    let name = path.file_name().and_then(std::ffi::OsStr::to_str).ok_or("maintenance.copy_member_invalid")?;
    let parent = yichen_file_native::NativeDirectory::open_trusted(path.parent().ok_or("maintenance.copy_member_invalid")?)
        .map_err(|error| format!("maintenance.copy_failed:private_parent:{error}"))?;
    parent.create_private_copy_directory(name).map_err(|error| format!("maintenance.copy_failed:private_create:{error}"))
}

#[cfg(windows)]
pub(crate) fn copy_cold_data(source: &Path, target: &Path, private: &NativePrivateCopyDirectory) -> MaintenanceResult<()> {
    copy_tree_scoped(source, CopyTarget::NewPrivate(target, private), true, false, false, None).map(|_| ())
}

#[cfg(windows)]
pub(crate) fn copy_cold_data_for_p17(source: &Path, target: &Path, private: &NativePrivateCopyDirectory) -> MaintenanceResult<String> {
    copy_tree_scoped(source, CopyTarget::NewPrivate(target, private), true, false, true, None)?
        .ok_or_else(|| "maintenance.p17_recovery_dacl_unproved".into())
}

#[cfg(windows)]
pub(crate) fn copy_scoped_cold_data(source: &Path, target: &Path, private: &NativePrivateCopyDirectory,
    scope: BackupDataScope) -> MaintenanceResult<String> {
    copy_tree_scoped(source, CopyTarget::NewPrivate(target, private), true, false, true, Some(scope))?
        .ok_or_else(|| "maintenance.p17_recovery_dacl_unproved".into())
}

#[cfg(windows)]
pub(crate) fn p17_data_dacl_sha256(root: &Path, inventory: &TreeInventory) -> MaintenanceResult<String> {
    Ok(crate::copy_security::CopySecurityPlan::capture(root, root, inventory)?.member_dacl_sha256())
}

#[cfg(all(test, windows))]
#[derive(Default)]
pub(crate) struct CopyInventoryTrace {
    pub(crate) source: Option<TreeInventory>,
    pub(crate) dat_target: Option<TreeInventory>,
    pub(crate) timings: Vec<CopyPhaseTiming>,
}

#[cfg(all(test, windows))]
#[derive(Serialize)]
pub(crate) struct CopyPhaseTiming {
    phase: &'static str,
    elapsed_us: u128,
}

#[cfg(all(test, windows))]
thread_local! {
    static COPY_INVENTORY_TRACE: std::cell::RefCell<Option<CopyInventoryTrace>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(all(test, windows))]
pub(crate) fn with_copy_inventory_trace<T>(run: impl FnOnce() -> T) -> (T, CopyInventoryTrace) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            COPY_INVENTORY_TRACE.with(|trace| { trace.borrow_mut().take(); });
        }
    }
    COPY_INVENTORY_TRACE.with(|trace| {
        let mut trace = trace.borrow_mut();
        assert!(trace.is_none(), "nested copy inventory trace");
        *trace = Some(CopyInventoryTrace::default());
    });
    let _reset = Reset;
    let result = run();
    let trace = COPY_INVENTORY_TRACE.with(|trace| trace.borrow_mut().take().expect("copy inventory trace"));
    (result, trace)
}

#[cfg(all(test, windows))]
fn copy_phase_start() -> Option<std::time::Instant> {
    COPY_INVENTORY_TRACE.with(|trace| trace.borrow().as_ref().map(|_| std::time::Instant::now()))
}

#[cfg(all(test, windows))]
fn copy_phase_finish(phase: &'static str, start: Option<std::time::Instant>) {
    let Some(start) = start else { return; };
    let elapsed_us = start.elapsed().as_micros();
    COPY_INVENTORY_TRACE.with(|trace| {
        if let Some(trace) = trace.borrow_mut().as_mut() {
            trace.timings.push(CopyPhaseTiming { phase, elapsed_us });
        }
    });
}

enum CopyTarget<'a> {
    Existing(&'a Path),
    #[cfg(windows)]
    NewPrivate(&'a Path, &'a NativePrivateCopyDirectory),
}

fn copy_tree_scoped(source: &Path, destination: CopyTarget<'_>, data: bool, installed_payload: bool,
    p17_durable_data: bool, live_data_scope: Option<BackupDataScope>) -> MaintenanceResult<Option<String>> {
    use crate::installer_upgrade::progress;
    let target = match destination {
        CopyTarget::Existing(path) => path,
        #[cfg(windows)]
        CopyTarget::NewPrivate(path, _) => path,
    };
    progress::activity("counting");
    #[cfg(all(test, windows))]
    let source_inventory_started = copy_phase_start();
    let (contents, retained) = match live_data_scope {
        #[cfg(windows)]
        Some(scope) => live_cold_data_inventory(source, scope)?,
        #[cfg(not(windows))]
        Some(_) => return Err("maintenance.p17_recovery_platform_unsupported".into()),
        None => (inventory_scoped(source, data, installed_payload, installed_payload)?, RetainedWebviewMembers::default()),
    };
    #[cfg(not(windows))]
    let _ = retained;
    #[cfg(all(test, windows))]
    copy_phase_finish("source_inventory", source_inventory_started);
    if p17_durable_data && contents.files.iter().any(|file| file.path.eq_ignore_ascii_case(crate::PENDING_FILE)
        || file.path.eq_ignore_ascii_case("system/maintenance-pending.next.json")) {
        return Err("maintenance.p17_recovery_snapshot_has_pending".into());
    }
    #[cfg(all(test, windows))]
    COPY_INVENTORY_TRACE.with(|trace| {
        if let Some(trace) = trace.borrow_mut().as_mut() { trace.source = Some(contents.clone()); }
    });
    #[cfg(all(test, windows))]
    let admission_started = copy_phase_start();
    let bytes = contents.files.iter().try_fold(0u64, |sum, file| sum.checked_add(file.size_bytes));
    safe_directory(target)?;
    if overlaps(source, target)? && !(installed_payload && crate::automatic_backup::is_snapshot_target(source, target)?) {
        return Err("maintenance.copy_roots_overlap".into());
    }
    #[cfg(windows)]
    let dacl_sha256 = {
        let robocopy = PathBuf::from(std::env::var_os("SystemRoot")
            .ok_or("maintenance.system_directory_unavailable")?).join("System32/robocopy.exe");
        if !metadata(&robocopy)?.is_file() { return Err("maintenance.copy_tool_unavailable".into()); }
        let source_argument = checked_robocopy_root(source)?;
        let target_argument = checked_robocopy_root(target)?;
        #[cfg(test)]
        copy_phase_finish("path_admission", admission_started);
        #[cfg(test)]
        let capture_started = copy_phase_start();
        let private = match destination { CopyTarget::NewPrivate(_, private) => Some(private), _ => None };
        let mut security = crate::copy_security::CopySecurityPlan::capture(source,
            if private.is_some() { &target_argument } else { target }, &contents)?;
        #[cfg(test)]
        copy_phase_finish("acl_capture", capture_started);
        let dacl_sha256 = p17_durable_data.then(|| security.member_dacl_sha256());
        let mut command = std::process::Command::new(robocopy);
        command.args([source_argument.as_os_str(), target_argument.as_os_str()])
            .args(["/E", "/COPY:DAT", "/DCOPY:DAT", "/MT:4", "/R:0", "/W:0", "/XJ", "/NFL", "/NDL", "/NJH", "/NJS", "/NP"]);
        let exclusion = robocopy_path(&source_argument.join(if data { WRITER_LOCK } else { "data" }))?;
        command.arg(if data { "/XF" } else { "/XD" }).arg(&exclusion);
        if data {
            if let Some(scope) = live_data_scope.filter(|scope| scope.has_opaque_browser_roots()) {
                for parent in &contents.directories {
                    for name in scope.retired_browser_names_below(Path::new(parent)) {
                        command.arg(robocopy_path(&source_argument.join(parent).join(name))?);
                    }
                }
                // Exact paths only, including opaque leaves absent at admission.
                let browser = contents.directories.iter().flat_map(|parent| {
                    scope.opaque_directory_names_below(Path::new(parent)).iter().map(move |name| Path::new(parent).join(name))
                });
                // Component exclusions come only from the verified live walk,
                // never from a directory name, a wildcard, or the snapshot.
                let component = retained.directories.iter().filter(|name| scope.component_webview_leaf(Path::new(name)).is_some())
                    .map(PathBuf::from);
                for (index, path) in browser.chain(component).enumerate() {
                    if index == 0 { command.arg("/XD"); }
                    command.arg(robocopy_path(&source_argument.join(path))?);
                }
            } else {
                for name in &retained.files { command.arg(robocopy_path(&source_argument.join(name))?); }
                if !retained.directories.is_empty() {
                    command.arg("/XD");
                    for name in &retained.directories { command.arg(robocopy_path(&source_argument.join(name))?); }
                }
            }
        } else {
            let resources = robocopy_path(&source_argument.join(RESOURCE_DATA_DIRECTORY))?;
            command.arg(&resources);
            if installed_payload {
                command.arg(robocopy_path(&source_argument.join(crate::activation::RELEASES_DIRECTORY))?);
                command.arg(robocopy_path(&source_argument.join(crate::activation::SHORT_RELEASES_DIRECTORY))?);
                command.arg(robocopy_path(&source_argument.join(crate::automatic_backup::DIRECTORY))?);
            }
            // Preserve even a conflicting ordinary file at the reserved user-resource root.
            command.arg("/XF").arg(&resources);
            if installed_payload {
                command.arg(robocopy_path(&source_argument.join(crate::activation::ACTIVE_RELEASE_FILE))?);
            }
        }
        use std::os::windows::process::CommandExt;
        use std::process::Stdio;
        // Even a quiet Robocopy writes CRLF. Only the maintenance process may
        // consume confirmations or write protocol, progress and result records.
        command.creation_flags(0x0800_0000)
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let program_target_was_empty = !data && fs::read_dir(target)
            .is_ok_and(|mut entries| entries.next().is_none());
        if let Some(private) = private {
            security.bind_private_target(private)?;
            private.verify_for_inheritance().map_err(|error| format!("maintenance.copy_failed:dacl_private_root:{error}"))?;
            if !fs::read_dir(&target_argument).is_ok_and(|mut entries| entries.next().is_none()) {
                return Err("maintenance.copy_failed:dacl_private_target_not_empty".into());
            }
        }
        progress::activity("system_copy");
        #[cfg(test)]
        let dat_started = copy_phase_start();
        let status = command.status().map_err(|error|
            format!("maintenance.copy_failed:dat_spawn:kind={:?}:os={:?}", error.kind(), error.raw_os_error()))?;
        #[cfg(test)]
        copy_phase_finish("robocopy_dat", dat_started);
        if !status.code().is_some_and(|code| (0..8).contains(&code)) {
            return Err(format!("maintenance.copy_failed:dat_tool:exit={:?}:source={source_argument:?}:target={target_argument:?}:excluded={exclusion:?}", status.code()));
        }
        progress::activity("checking_copy");
        #[cfg(test)]
        let target_inventory_started = copy_phase_start();
        let copied = if let Some(scope) = live_data_scope { snapshot_data_inventory(target, scope)? }
            else { inventory_after_dat(target, data, program_target_was_empty)? };
        #[cfg(test)]
        copy_phase_finish("target_inventory", target_inventory_started);
        #[cfg(test)]
        COPY_INVENTORY_TRACE.with(|trace| {
            if let Some(trace) = trace.borrow_mut().as_mut() { trace.dat_target = Some(copied.clone()); }
        });
        #[cfg(test)]
        let match_started = copy_phase_start();
        if serde_json::to_value(&contents).ok() != serde_json::to_value(&copied).ok() {
            return Err("maintenance.copy_inventory_mismatch".into());
        }
        #[cfg(test)]
        copy_phase_finish("inventory_match", match_started);
        #[cfg(test)]
        let apply_started = copy_phase_start();
        if let Some(private) = private {
            private.verify().map_err(|error| format!("maintenance.copy_failed:dacl_private_root:{error}"))?;
        }
        security.apply_and_verify(p17_durable_data, private)?;
        if let Some(private) = private {
            private.verify().map_err(|error| format!("maintenance.copy_failed:dacl_private_root:{error}"))?;
        }
        #[cfg(test)]
        copy_phase_finish("acl_apply_verify", apply_started);
        dacl_sha256
    };
    #[cfg(not(windows))]
    {
        for directory in &contents.directories {
            fs::create_dir_all(target.join(directory)).map_err(|_| "maintenance.copy_failed")?;
        }
        for entry in &contents.files {
            fs::copy(source.join(&entry.path), target.join(&entry.path))
                .map_err(|_| "maintenance.copy_failed")?;
        }
    }
    #[cfg(not(windows))]
    {
        let copied = inventory(target, data)?;
        if serde_json::to_value(&contents).ok() != serde_json::to_value(&copied).ok() {
            return Err("maintenance.copy_inventory_mismatch".into());
        }
    }
    crate::automatic_backup::record_copy(target, &contents)?;
    // Robocopy provides no trustworthy per-file completion feed in this mode.
    // Report the complete tree only after inventory, security and owner checks.
    if let Some(bytes) = bytes {
        progress::work(contents.files.len() as u64, bytes);
        progress::advance(contents.files.len() as u64, bytes);
    }
    #[cfg(not(windows))]
    let dacl_sha256 = None;
    Ok(dacl_sha256)
}

pub(crate) fn clear_tree(root: &Path, data: bool) -> MaintenanceResult<()> {
    let contents = inventory(root, data)?;
    for entry in &contents.files {
        let path = root.join(&entry.path);
        safe_file(&path)?;
        fs::remove_file(path).map_err(|_| "maintenance.remove_failed")?;
    }
    let mut directories = contents.directories;
    directories.sort_by_key(|directory| std::cmp::Reverse(directory.matches('/').count()));
    for directory in directories {
        let path = root.join(directory);
        safe_directory(&path)?;
        if data && path == root.join("system") { continue; }
        fs::remove_dir(path).map_err(|_| "maintenance.remove_failed")?;
    }
    Ok(())
}

pub(crate) fn journal_io_error(stage: &str, error: &std::io::Error) -> String {
    format!("maintenance.journal_write_failed:{stage}:kind={:?}:os={:?}",
        error.kind(), error.raw_os_error())
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> MaintenanceResult<()> {
    safe_directory(path.parent().ok_or("maintenance.path_invalid")?)?;
    if path.exists() { safe_file(path)?; }
    let mut file = OpenOptions::new().write(true).create(true).truncate(true)
        .open(path).map_err(|error| journal_io_error("open", &error))?;
    serde_json::to_writer_pretty(&mut file, value)
        .map_err(|error| format!("maintenance.journal_write_failed:serialize:{error}"))?;
    file.sync_all().map_err(|error| journal_io_error("sync", &error))
}

pub(crate) fn atomic_write_json(path: &Path, value: &impl Serialize) -> MaintenanceResult<()> {
    write_atomic(path, false, |file| serde_json::to_writer_pretty(file, value)
        .map_err(|error| format!("maintenance.journal_write_failed:serialize:{error}")))
}

pub(crate) fn durable_write_json(path: &Path, value: &impl Serialize) -> MaintenanceResult<()> {
    write_atomic(path, true, |file| serde_json::to_writer_pretty(file, value)
        .map_err(|error| format!("maintenance.journal_write_failed:serialize:{error}")))
}

pub(crate) fn durable_write_bytes(path: &Path, bytes: &[u8]) -> MaintenanceResult<()> {
    write_atomic(path, true, |file| file.write_all(bytes).map_err(|error| journal_io_error("write_next", &error)))
}

fn write_atomic(path: &Path, durable: bool, write: impl FnOnce(&mut File) -> MaintenanceResult<()>) -> MaintenanceResult<()> {
    safe_directory(path.parent().ok_or("maintenance.path_invalid")?)?;
    match fs::symlink_metadata(path) {
        Ok(_) => safe_file(path)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(journal_io_error("inspect_target", &error)),
    }
    let next = path.with_extension("next.json");
    let mut file = OpenOptions::new().write(true).create_new(true).open(&next)
        .map_err(|error| journal_io_error("create_next", &error))?;
    write(&mut file)?;
    file.sync_all().map_err(|error| journal_io_error("sync_next", &error))?;
    drop(file);
    // One same-directory OS rename replaces the pointer. There is no delete-first gap.
    #[cfg(windows)]
    if durable { return yichen_webview_native::durable_move(&next, path, true)
        .map_err(|error| journal_io_error("atomic_replace", &error)); }
    #[cfg(not(windows))]
    let _ = durable;
    fs::rename(&next, path).map_err(|error| journal_io_error("atomic_replace", &error))
}
